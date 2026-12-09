//! Pictures for markdown in replies, as Desktop reads them: an image's file through the server
//! (`readLocalImage`: a relative path in the session's directory, an absolute one in its own, a
//! machine's file, `lnx:/home/user/a.png`, by its machine path with no directory),
//! a web image and an external link's favicon (`markdown.tsx`'s `markExternalLinkFavicons`)
//! from the web. Each is fetched on a bounded worker pool, retried with backoff (`1 s`, `3 s`,
//! `10 s`) plus scroll-back, window-refocus, and click-to-retry, and decoded by Rune's cache.

mod frame;
mod pool;
mod slot;
mod source;
mod trim;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use rune::{Image, ImageCache, Pixels, Tx, WakeKey, Waker};

use super::FullLoad;
use super::budget::{self, GLOBAL_MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET, PeerScope, Residency};
use super::cache::{
    FAVICON_MAX_PT, MD_MAX_PT, display_scale, load_thumb, md_effective_pt, scaled_weight,
};

pub use frame::{MD_STAGE_H, markdown_pictures};
pub use source::collect_image_srcs;
pub(super) use trim::{MD_BYTES_BUDGET, MD_PIXEL_BUDGET};

use frame::MdInlineState;
use pool::{CompletedWork, Enqueue, Fetcher, FetcherEvent, Fetches, WorkTarget, step_fetcher};
use slot::{
    LightboxEvent, LightboxSlot, RetryCause, Slot, SlotEffects, SlotEvent, SlotKind, log_failure,
    log_lightbox_failure, step_lightbox, step_slot,
};
use source::{Source, encode, favicon_host, image_source, source_mime};

const MD_RETRY_WAKE_BASE: u64 = 0x6d64_5f72_6574_7279;

/// Reads a file through the server: `(directory, path)` to its bytes.
pub type FileFetch = Arc<dyn Fn(&str, &str) -> Result<Vec<u8>, String> + Send + Sync>;
/// Fetches a URL from the web.
pub type WebFetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// Where a site's favicon stands (`site-icon.tsx`'s `loading | loaded | failed`).
pub enum SiteIcon {
    Loading,
    Loaded(Pixels),
    Failed,
}

/// The pictures markdown in replies shows, shared by every reply's view (`Rc`, so a view's
/// closures can hold it).
pub struct MdStore {
    pub(super) id: u64,
    pub(super) residency: Cell<Residency>,
    last_active: Cell<u64>,
    next_attempt: Cell<u64>,
    wake_armed: Cell<bool>,
    fetcher: RefCell<Fetcher>,
    cache: RefCell<Option<Arc<ImageCache>>>,
    #[cfg(target_arch = "wasm32")]
    stand_in: RefCell<Option<Image>>,
    frame: Cell<u64>,
    slots: RefCell<HashMap<Source, Slot>>,
    lightbox: RefCell<Option<(Source, LightboxSlot)>>,
    retryable_images: AtomicUsize,
    fetched: Arc<Mutex<Vec<CompletedWork>>>,
    pub(super) landed: Arc<AtomicBool>,
    pub(super) version: Arc<AtomicU64>,
}

impl Default for MdStore {
    fn default() -> Self {
        Self {
            id: budget::next_store_id(),
            residency: Cell::new(Residency::Active),
            last_active: Cell::new(0),
            next_attempt: Cell::new(0),
            wake_armed: Cell::new(false),
            fetcher: RefCell::default(),
            cache: RefCell::default(),
            #[cfg(target_arch = "wasm32")]
            stand_in: RefCell::default(),
            frame: Cell::new(0),
            slots: RefCell::default(),
            lightbox: RefCell::default(),
            retryable_images: AtomicUsize::new(0),
            fetched: Arc::default(),
            landed: Arc::default(),
            version: Arc::default(),
        }
    }
}

impl MdStore {
    fn issue_attempt(&self) -> u64 {
        let next = self.next_attempt.get().wrapping_add(1).max(1);
        self.next_attempt.set(next);
        next
    }

    fn wake_key(&self) -> WakeKey {
        WakeKey::new(MD_RETRY_WAKE_BASE ^ self.id)
    }

    pub fn set_waker(&self, waker: Waker) {
        self.send(FetcherEvent::Waker(waker));
        self.changed();
    }

    pub fn set_fetch(&self, files: FileFetch, web: WebFetch) {
        self.send(FetcherEvent::Fetch(Fetches { files, web }));
        {
            let mut slots = self.slots.borrow_mut();
            slots.retain(|_, slot| !matches!(slot, Slot::Failed { .. } | Slot::Waiting { .. }));
            crate::images::cache::shrink_map(&mut slots, 0);
        }
        *self.lightbox.borrow_mut() = None;
        self.sync_retryable_count();
        self.changed();
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
        self.landed.store(true, Ordering::Release);
    }

    fn send(&self, event: FetcherEvent) {
        let mut fetcher = self.fetcher.borrow_mut();
        *fetcher = step_fetcher(std::mem::take(&mut *fetcher), event);
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn poll(&self) -> bool {
        self.landed.swap(false, Ordering::AcqRel)
    }

    pub fn has_retryable_images(&self) -> bool {
        self.retryable_images.load(Ordering::Acquire) > 0
    }

    pub(super) fn sync_retryable_count(&self) {
        if let Ok(slots) = self.slots.try_borrow() {
            let count = slots.values().filter(|s| s.is_retryable_image()).count();
            self.retryable_images.store(count, Ordering::Release);
        }
    }

    /// Advances automatic `1 s` / `3 s` / `10 s` retry deadlines on Rune's monotonic `f64` clock.
    pub(super) fn poll_retries(&self, now: f64, tx: &mut Tx) -> bool {
        let mut any_changed = self.land_and_check_decodes();
        let mut earliest_due = f64::INFINITY;
        let mut to_enqueue: Vec<(Source, u64)> = Vec::new();
        if let Ok(mut slots) = self.slots.try_borrow_mut() {
            for (source, slot) in slots.iter_mut() {
                if !matches!(slot, Slot::Waiting { .. }) {
                    continue;
                }
                let next_attempt = self.issue_attempt();
                let fx = step_slot(slot, SlotEvent::ClockTick { now, next_attempt });
                if let Some(due) = fx.wake_at {
                    earliest_due = earliest_due.min(due);
                }
                if let Some(attempt) = fx.enqueue {
                    to_enqueue.push((source.clone(), attempt));
                }
                any_changed |= fx.changed;
            }
        }
        for (source, attempt) in to_enqueue {
            self.dispatch_inline_enqueue(source, attempt, MD_MAX_PT);
        }
        if earliest_due.is_finite() {
            tx.wake_at_key(self.wake_key(), earliest_due);
            self.wake_armed.set(true);
        } else if self.wake_armed.replace(false) {
            tx.wake_at_key(self.wake_key(), f64::INFINITY);
        }
        self.sync_retryable_count();
        if any_changed {
            self.changed();
        }
        any_changed
    }

    pub fn retry_image(&self, directory: Option<&str>, src: &str) -> bool {
        let Some(source) = image_source(directory, src) else { return false };
        self.trigger_retry(&[source], RetryCause::Click)
    }

    pub fn retry_on_scroll(&self, directory: Option<&str>, srcs: &[String]) -> bool {
        if !self.has_retryable_images() || srcs.is_empty() {
            return false;
        }
        let sources: Vec<Source> = srcs.iter().filter_map(|s| image_source(directory, s)).collect();
        self.trigger_retry(&sources, RetryCause::ScrollIntoView)
    }

    pub fn on_window_focus(&self) -> bool {
        if !self.has_retryable_images() {
            return false;
        }
        let sources: Vec<Source> = self
            .slots
            .try_borrow()
            .map(|slots| slots.iter().filter(|(_, s)| s.is_retryable_image()).map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
        self.trigger_retry(&sources, RetryCause::WindowFocus)
    }

    fn trigger_retry(&self, sources: &[Source], cause: RetryCause) -> bool {
        if sources.is_empty() {
            return false;
        }
        let mut to_enqueue: Vec<(Source, u64)> = Vec::new();
        let mut changed = false;
        {
            let Ok(mut slots) = self.slots.try_borrow_mut() else { return false };
            for source in sources {
                let Some(slot) = slots.get_mut(source) else { continue };
                slot.promote_to_image();
                let next_attempt = self.issue_attempt();
                let fx = step_slot(slot, SlotEvent::RetryTriggered { cause, next_attempt });
                if let Some(attempt) = fx.enqueue {
                    to_enqueue.push((source.clone(), attempt));
                }
                changed |= fx.changed;
            }
        }
        for (source, attempt) in to_enqueue {
            self.dispatch_inline_enqueue(source, attempt, MD_MAX_PT);
        }
        self.sync_retryable_count();
        if changed {
            self.changed();
        }
        changed
    }

    fn dispatch_inline_enqueue(&self, source: Source, attempt: u64, max_pt: f32) {
        let scale = display_scale();
        match self.enqueue(source.clone(), WorkTarget::Inline { attempt, max_pt, scale }) {
            Enqueue::Queued => {}
            Enqueue::Unready => {
                if let Ok(mut slots) = self.slots.try_borrow_mut() {
                    slots.remove(&source);
                }
            }
            Enqueue::Failed => {
                if let Ok(mut slots) = self.slots.try_borrow_mut() {
                    let kind = slots.get(&source).map_or(SlotKind::Image, Slot::kind);
                    let mut slot = Slot::Loading { kind, attempt };
                    let fx = step_slot(
                        &mut slot,
                        SlotEvent::ReadLanded {
                            attempt,
                            result: Err("Image reader stopped".into()),
                            now_tick: 0,
                            cur_frame: 0,
                            next_attempt: self.issue_attempt(),
                        },
                    );
                    if let Some(fail) = &fx.log {
                        log_failure(kind, &source, fail);
                    }
                    slots.insert(source, slot);
                }
            }
        }
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    pub(super) fn last_active(&self) -> u64 {
        self.last_active.get()
    }

    pub(super) fn set_residency(&self, residency: Residency) {
        self.residency.set(residency);
    }

    pub(super) fn protect_frame(&self) -> Option<u64> {
        (self.residency.get() == Residency::Active && self.frame.get() > 0).then(|| self.frame.get())
    }

    fn next_tick(&self) -> u64 {
        let t = budget::next_tick();
        if self.residency.get() == Residency::Active {
            self.last_active.set(t);
        }
        t
    }

    pub(super) fn begin_frame(&self) {
        self.residency.set(Residency::Active);
        let next = self.frame.get().wrapping_add(1).max(1);
        self.frame.set(next);
        self.last_active.set(budget::next_tick());
    }

    fn stand_in(&self) -> Option<Image> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            static STAND_IN: OnceLock<Image> = OnceLock::new();
            Some(STAND_IN.get_or_init(|| ImageCache::new(Arc::new(|| {})).rgba(1, 1, vec![0u8; 4])).clone())
        }
        #[cfg(target_arch = "wasm32")]
        {
            if self.stand_in.borrow().is_none() {
                let img = self.cache()?.rgba(1, 1, vec![0u8; 4]);
                *self.stand_in.borrow_mut() = Some(img);
            }
            self.stand_in.borrow().clone()
        }
    }

    pub(super) fn is_loadable(&self, directory: Option<&str>, src: &str) -> bool {
        image_source(directory, src).is_some()
    }

    pub fn image(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        self.get(image_source(directory, src)?, SlotKind::Image, MD_MAX_PT)
            .filter(|img| img.is_ready() && img.error().is_none())
    }

    pub(super) fn inline_picture(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        let source = image_source(directory, src)?;
        match self.get(source, SlotKind::Image, MD_MAX_PT) {
            Some(img) if img.is_ready() && img.error().is_none() => Some(img),
            _ => self.stand_in(),
        }
    }

    fn inline_state(&self, directory: Option<&str>, src: &str) -> MdInlineState {
        let Some(source) = image_source(directory, src) else {
            return MdInlineState::Unreadable;
        };
        let _ = self.land_and_check_decodes();
        match self.slots.borrow().get(&source) {
            Some(Slot::Decoding { image, size, live, .. }) => {
                if image.error().is_some() {
                    MdInlineState::Broken
                } else if image.is_ready() {
                    MdInlineState::Ready { image: image.clone(), size: *size, live: Some(live.clone()) }
                } else {
                    MdInlineState::Loading
                }
            }
            Some(s) if s.is_broken_image() => MdInlineState::Broken,
            Some(Slot::Loading { .. } | Slot::Held { .. }) | None => MdInlineState::Loading,
            Some(_) => MdInlineState::Broken,
        }
    }

    pub(super) fn open_full_load(&self, directory: Option<&str>, src: &str) -> FullLoad {
        let _ = self.land_and_check_decodes();
        if let Some(bytes) = self.bytes(directory, src) {
            return self.cache().map_or(FullLoad::Unavailable, |c| FullLoad::Image(c.load(bytes)));
        }
        let Some(source) = image_source(directory, src) else { return FullLoad::Unavailable };
        match &*self.lightbox.borrow() {
            Some((cur, LightboxSlot::Ready { bytes, .. })) if cur == &source => {
                let bytes = bytes.clone();
                return self.cache().map_or(FullLoad::Unavailable, |c| FullLoad::Image(c.load(bytes)));
            }
            Some((cur, LightboxSlot::Fetching { .. })) if cur == &source => {
                return FullLoad::Fetching;
            }
            _ => {}
        }
        let attempt = self.issue_attempt();
        match self.enqueue(source.clone(), WorkTarget::Lightbox { attempt }) {
            Enqueue::Queued => {
                *self.lightbox.borrow_mut() = Some((source, LightboxSlot::Fetching { attempt }));
                FullLoad::Fetching
            }
            Enqueue::Unready | Enqueue::Failed => {
                *self.lightbox.borrow_mut() = None;
                FullLoad::Unavailable
            }
        }
    }

    pub(super) fn poll_full_load(&self, directory: Option<&str>, src: &str) -> FullLoad {
        let _ = self.land_and_check_decodes();
        if let Some(bytes) = self.bytes(directory, src) {
            return self.cache().map_or(FullLoad::Unavailable, |c| FullLoad::Image(c.load(bytes)));
        }
        let Some(source) = image_source(directory, src) else { return FullLoad::Unavailable };
        match &*self.lightbox.borrow() {
            Some((cur, LightboxSlot::Ready { bytes, .. })) if cur == &source => {
                let bytes = bytes.clone();
                self.cache().map_or(FullLoad::Unavailable, |c| FullLoad::Image(c.load(bytes)))
            }
            Some((cur, LightboxSlot::Fetching { .. })) if cur == &source => FullLoad::Fetching,
            _ => FullLoad::Unavailable,
        }
    }

    pub(super) fn clear_lightbox(&self) {
        *self.lightbox.borrow_mut() = None;
    }

    pub(super) fn natural_size(&self, directory: Option<&str>, src: &str) -> Option<[u32; 2]> {
        let source = image_source(directory, src)?;
        if let Some(sz) = match self.slots.borrow().get(&source) {
            Some(Slot::Decoding { size, .. } | Slot::Held { size, .. }) => *size,
            _ => None,
        } {
            return Some(sz);
        }
        match &*self.lightbox.borrow() {
            Some((cur, LightboxSlot::Ready { size, .. })) if cur == &source => *size,
            _ => None,
        }
    }

    pub fn bytes(&self, directory: Option<&str>, src: &str) -> Option<Arc<[u8]>> {
        let source = image_source(directory, src)?;
        if let Some(bytes) = match self.slots.borrow().get(&source) {
            Some(Slot::Decoding { image, bytes, .. }) if image.error().is_none() => Some(bytes.clone()),
            Some(Slot::Held { bytes, .. }) => Some(bytes.clone()),
            _ => None,
        } {
            return Some(bytes);
        }
        match &*self.lightbox.borrow() {
            Some((cur, LightboxSlot::Ready { bytes, .. })) if cur == &source => Some(bytes.clone()),
            _ => None,
        }
    }

    pub fn favicon(&self, url: &str) -> Option<Pixels> {
        let host = favicon_host(url)?;
        let image = self.get(
            Source::Web(format!("https://www.google.com/s2/favicons?domain={}&sz=32", encode(&host))),
            SlotKind::Favicon,
            FAVICON_MAX_PT,
        )?;
        (image.is_ready() && image.error().is_none() && image.size().is_some_and(|[w, _]| w > 0))
            .then(|| image.pixels().clone())
    }

    pub fn site_icon(&self, host: &str) -> SiteIcon {
        let source = Source::Web(format!("https://{host}/favicon.ico"));
        let image = self.get(source.clone(), SlotKind::Favicon, FAVICON_MAX_PT);
        if matches!(self.slots.borrow().get(&source), Some(Slot::Failed { .. })) {
            return SiteIcon::Failed;
        }
        match image {
            Some(image) if image.is_ready() => match (image.error(), image.size()) {
                (None, Some([w, h])) if w > 0 && h > 0 => SiteIcon::Loaded(image.pixels().clone()),
                _ => SiteIcon::Failed,
            },
            _ => SiteIcon::Loading,
        }
    }

    fn get(&self, source: Source, kind: SlotKind, max_pt: f32) -> Option<Image> {
        self.land();
        let now = self.next_tick();
        let cur_frame = self.protect_frame().unwrap_or(0);
        let held = match self.slots.borrow_mut().get_mut(&source) {
            Some(slot) => {
                if kind == SlotKind::Image {
                    slot.promote_to_image();
                }
                match slot {
                    Slot::Decoding { image, last_used, last_frame, .. } if image.error().is_none() => {
                        *last_used = now;
                        *last_frame = cur_frame;
                        return Some(image.clone());
                    }
                    Slot::Decoding { .. }
                    | Slot::Loading { .. }
                    | Slot::Waiting { .. }
                    | Slot::Retrying { .. }
                    | Slot::Failed { .. } => return None,
                    Slot::Held { attempt, bytes, size, live, .. } => {
                        Some((*attempt, bytes.clone(), *size, live.clone()))
                    }
                }
            }
            None => None,
        };
        if let Some((attempt, bytes, size, live)) = held {
            let scale = display_scale();
            let eff_pt = md_effective_pt(size, max_pt);
            let cache = self.cache()?;
            let (image, max_px) = load_thumb(&cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
            let weight = scaled_weight(size, max_px);
            self.slots.borrow_mut().insert(
                source.clone(),
                Slot::Decoding { kind, attempt, failures: 0, image: image.clone(), bytes, size, weight, last_used: now, last_frame: cur_frame, live },
            );
            self.trim_with_global(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, Some(&source), GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_BYTES_BUDGET, true, PeerScope::ParkedThenActive);
            return Some(image);
        }
        let attempt = self.issue_attempt();
        let scale = display_scale();
        match self.enqueue(source.clone(), WorkTarget::Inline { attempt, max_pt, scale }) {
            Enqueue::Unready => {}
            Enqueue::Queued => {
                self.slots.borrow_mut().insert(source, Slot::Loading { kind, attempt });
            }
            Enqueue::Failed => {
                let mut slot = Slot::Loading { kind, attempt };
                let fx = step_slot(
                    &mut slot,
                    SlotEvent::ReadLanded {
                        attempt,
                        result: Err("Image reader stopped".into()),
                        now_tick: now,
                        cur_frame,
                        next_attempt: self.issue_attempt(),
                    },
                );
                if let Some(fail) = &fx.log {
                    log_failure(kind, &source, fail);
                }
                self.slots.borrow_mut().insert(source, slot);
                self.sync_retryable_count();
            }
        }
        None
    }

    fn land_and_check_decodes(&self) -> bool {
        let mut changed = self.land_no_trim().is_some();
        if let Ok(mut slots) = self.slots.try_borrow_mut() {
            let broken: Vec<(Source, String)> = slots
                .iter()
                .filter_map(|(src, slot)| match slot {
                    Slot::Decoding { image, .. } => image.error().map(|e| (src.clone(), e.to_string())),
                    _ => None,
                })
                .collect();
            for (source, reason) in broken {
                if let Some(slot) = slots.get_mut(&source) {
                    let kind = slot.kind();
                    let fx = step_slot(slot, SlotEvent::DecodeFailed { reason, next_attempt: self.issue_attempt() });
                    if let Some(fail) = &fx.log {
                        log_failure(kind, &source, fail);
                    }
                    changed |= fx.changed;
                }
            }
        }
        if changed {
            self.sync_retryable_count();
        }
        changed
    }

    fn land_no_trim(&self) -> Option<Source> {
        let (Ok(mut slots), Ok(mut lightbox)) = (self.slots.try_borrow_mut(), self.lightbox.try_borrow_mut()) else {
            return None;
        };
        let completed = std::mem::take(&mut *self.fetched.lock().unwrap_or_else(|e| e.into_inner()));
        if completed.is_empty() {
            return None;
        }
        let now = budget::next_tick();
        if self.residency.get() == Residency::Active {
            self.last_active.set(now);
        }
        let cur_frame = self.protect_frame().unwrap_or(0);
        let mut last = None;
        let mut needs_wake = false;
        let cache = self.cache();
        for work in completed {
            match work {
                CompletedWork::Inline { source, attempt, result } => {
                    if let Some(slot) = slots.get_mut(&source) {
                        let kind = slot.kind();
                        let fx: SlotEffects = step_slot(
                            slot,
                            SlotEvent::ReadLanded {
                                attempt,
                                result,
                                now_tick: now,
                                cur_frame,
                                next_attempt: self.issue_attempt(),
                            },
                        );
                        if let Some(fail) = &fx.log {
                            log_failure(kind, &source, fail);
                        }
                        needs_wake |= fx.wake_at.is_some();
                        last = Some(source);
                    }
                }
                CompletedWork::Lightbox { source, attempt, result } => {
                    if let Some((cur, lb)) = lightbox.as_mut()
                        && cur == &source
                        && let Some(reason) = step_lightbox(lb, LightboxEvent::Landed { attempt, result: result.clone() })
                    {
                        log_lightbox_failure(&source, attempt, &reason);
                    }
                    if let (Ok((bytes, size)), Some(cache)) = (result, cache.as_ref()) {
                        let scale = display_scale();
                        let eff_pt = md_effective_pt(size, MD_MAX_PT);
                        let (image, max_px) = load_thumb(cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
                        let weight = scaled_weight(size, max_px);
                        let next_attempt = self.issue_attempt();
                        match slots.get_mut(&source) {
                            Some(slot) => {
                                let _ = step_slot(
                                    slot,
                                    SlotEvent::LightboxHealed { image, bytes, size, weight, now_tick: now, cur_frame, next_attempt },
                                );
                            }
                            None => {
                                slots.insert(
                                    source.clone(),
                                    Slot::Decoding { kind: SlotKind::Image, attempt: next_attempt, failures: 0, image, bytes, size, weight, last_used: now, last_frame: cur_frame, live: Arc::new(()) },
                                );
                            }
                        }
                    }
                    last = Some(source);
                }
            }
        }
        drop((slots, lightbox));
        self.sync_retryable_count();
        if needs_wake {
            self.landed.store(true, Ordering::Release);
            if let Fetcher::Ready { waker, .. } | Fetcher::Running { waker, .. } = &*self.fetcher.borrow() {
                waker();
            }
        }
        last
    }

    fn land(&self) {
        let Some(last) = self.land_no_trim() else { return };
        self.trim_with_global(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, Some(&last), GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_BYTES_BUDGET, true, PeerScope::ParkedThenActive);
    }

    pub(super) fn cache(&self) -> Option<Arc<ImageCache>> {
        if self.cache.borrow().is_none() {
            let waker = match &*self.fetcher.borrow() {
                Fetcher::Unset { waker, .. } => waker.clone()?,
                Fetcher::Ready { waker, .. } | Fetcher::Running { waker, .. } => waker.clone(),
            };
            let (landed, version) = (self.landed.clone(), self.version.clone());
            *self.cache.borrow_mut() = Some(Arc::new(ImageCache::new(Arc::new(move || {
                version.fetch_add(1, Ordering::AcqRel);
                landed.store(true, Ordering::Release);
                waker();
            }))));
        }
        self.cache.borrow().clone()
    }
}

/// What a reply's markdown needs to show pictures: the store and the session's directory.
#[derive(Clone)]
pub struct MdMedia {
    pub store: Rc<MdStore>,
    pub directory: Option<Rc<str>>,
    /// The image the viewer shows now (its matched id), so its place in the reply holds empty
    /// while it flies.
    pub viewing: Option<String>,
    pub flight: rune::Spring,
    /// The message the markdown is, whose items follow an image's in its right-click menu.
    pub message: Option<Rc<str>>,
    /// Where the markdown shows (its row's key), which scopes its images' shared-element ids.
    pub scope: Option<Rc<str>>,
}