//! Pictures for markdown in replies, as Desktop reads them: an image's file through the server
//! (`readLocalImage`: a relative path in the session's directory, an absolute one in its own),
//! a web image and an external link's favicon (`markdown.tsx`'s `markExternalLinkFavicons`)
//! from the web. Each is fetched on a bounded worker pool and decoded by Rune's image cache, and
//! local files revalidate cleanly via `If-None-Match` / `304 Not Modified` (matching official
//! `packages/server/src/handlers/fs.ts:124-137`) when invalidated by file edits, mutating tools,
//! reconnects, or session reopen.

mod slot;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Image, ImageCache, Pixels, Waker};

use super::cache::{FAVICON_MAX_PT, MD_MAX_PT, dimensions, display_scale, load_thumb, md_effective_pt, scaled_weight};
use slot::{
    FetchOutcome, Landed, Picture, Slot, SlotEffect, SlotEvent, Source, normalized_file_path, source_in_directory,
    source_matches_file, step_slot,
};

/// Maximum decoded CPU pixel bytes kept in `MdStore`.
pub(super) const MD_PIXEL_BUDGET: usize = 32 << 20;
/// Tighter decoded pixel budget kept when resting (leaves room for active viewport markdown images).
pub(super) const MD_REST_PIXEL_BUDGET: usize = 24 << 20;
/// Maximum encoded bytes kept in `MdStore` across active and `Held` slots.
pub(super) const MD_BYTES_BUDGET: usize = 24 << 20;
/// Maximum simultaneous markdown image fetch+decode worker tasks (bounds peak RAM).
const MAX_READERS: usize = 4;

/// Reads a file through the server: `(directory, path)` to its bytes.
pub type FileFetch = Arc<dyn Fn(&str, &str) -> Result<Vec<u8>, String> + Send + Sync>;

/// Outcome of a conditional file fetch (`If-None-Match`).
pub enum FileFetchResult {
    /// File has not changed (`304 Not Modified`); keep the cached bytes and decoded pixels.
    NotModified { etag: Option<String> },
    /// Fresh bytes from the server (with optional `ETag` for future conditional revalidation).
    Modified { bytes: Vec<u8>, etag: Option<String> },
}

/// Conditional file read: `(directory, path, if_none_match)` to `FileFetchResult`.
pub type ConditionalFileFetch = Arc<dyn Fn(&str, &str, Option<&str>) -> Result<FileFetchResult, String> + Send + Sync>;
/// Fetches a URL from the web.
pub type WebFetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

fn source_mime(source: &Source) -> &'static str {
    let name = match source {
        Source::File { path, .. } => path.as_str(),
        Source::Web(url) => url.split(['?', '#']).next().unwrap_or(""),
    };
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("apng") => "image/apng",
        Some("svg") => "image/svg+xml",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "image/png",
    }
}

/// Where a site's favicon stands (`site-icon.tsx`'s `loading | loaded | failed`).
pub enum SiteIcon {
    Loading,
    Loaded(Pixels),
    Failed,
}

/// Where pictures are fetched from: the live server's file reads and the web.
#[derive(Clone)]
struct Fetches {
    files: ConditionalFileFetch,
    web: WebFetch,
}

/// Whether markdown can fetch pictures yet. A window draws a restored session from its saved
/// copy before it connects, so images wait for the host's waker and fetches; the worker starts
/// with the first image asked for, and a new fetch (a reconnect, another server) or waker
/// starts a new one, the old one finishing what it was asked first.
struct ReadWork {
    source: Source,
    attempt: u64,
    etag: Option<String>,
    max_pt: f32,
    scale: f32,
}

type ReadPool = Arc<Mutex<(VecDeque<ReadWork>, usize)>>;

enum Enqueue {
    /// Fetcher has no waker or fetch callback yet; leave slot ready to retry once wired.
    Unready,
    Queued,
    Failed,
}

enum Fetcher {
    Unset { waker: Option<Waker>, fetch: Option<Fetches> },
    Ready { waker: Waker, fetch: Fetches },
    Running { waker: Waker, fetch: Fetches, pool: ReadPool },
}

impl Default for Fetcher {
    fn default() -> Self {
        Fetcher::Unset { waker: None, fetch: None }
    }
}

enum FetcherEvent {
    Waker(Waker),
    Fetch(Fetches),
    /// An image asked for a fetch.
    Start(ReadPool),
}

fn step(state: Fetcher, event: FetcherEvent) -> Fetcher {
    use Fetcher::{Ready, Running, Unset};
    let ready = |waker: Option<Waker>, fetch: Option<Fetches>| match (waker, fetch) {
        (Some(waker), Some(fetch)) => Ready { waker, fetch },
        (waker, fetch) => Unset { waker, fetch },
    };
    match (state, event) {
        (Unset { fetch, .. }, FetcherEvent::Waker(waker)) => ready(Some(waker), fetch),
        (Ready { fetch, .. } | Running { fetch, .. }, FetcherEvent::Waker(waker)) => Ready { waker, fetch },
        (Unset { waker, .. }, FetcherEvent::Fetch(fetch)) => ready(waker, Some(fetch)),
        (Ready { waker, .. } | Running { waker, .. }, FetcherEvent::Fetch(fetch)) => Ready { waker, fetch },
        (Ready { waker, fetch }, FetcherEvent::Start(pool)) => Running { waker, fetch, pool },
        (state, FetcherEvent::Start(_)) => state,
    }
}

type FetchedEntry = (Source, u64, Result<FetchOutcome, String>);

/// The pictures markdown in replies shows, shared by every reply's view (`Rc`, so a view's
/// closures can hold it).
#[derive(Default)]
pub struct MdStore {
    fetcher: RefCell<Fetcher>,
    cache: RefCell<Option<Arc<ImageCache>>>,
    tick: Cell<u64>,
    frame: Cell<u64>,
    attempts: Cell<u64>,
    slots: RefCell<HashMap<Source, Slot>>,
    /// What the readers fetched, already decoding (or a failure), waiting for the view.
    fetched: Arc<Mutex<Vec<FetchedEntry>>>,
    /// A fetch or decode finished since the host last polled: the view must run again.
    landed: Arc<AtomicBool>,
    /// Counts fetches, decodes, and invalidations, for the rows that draw pictures to rebuild.
    version: Arc<AtomicU64>,
}

/// Image extensions Desktop reads (`runtime/server/image.ts`).
const IMAGE_TYPES: [&str; 9] = ["png", "jpeg", "jpg", "gif", "webp", "svg", "avif", "bmp", "ico"];

impl MdStore {
    pub fn set_waker(&self, waker: Waker) {
        self.send(FetcherEvent::Waker(waker));
        self.changed();
    }

    /// Where files and web pictures come from (the live server, the web); without them every
    /// image shows its alt text and every link its globe. Pictures that failed are asked for
    /// again, as the new server may have them, and cached local files revalidate on next view.
    pub fn set_fetch(&self, files: FileFetch, web: WebFetch) {
        let conditional: ConditionalFileFetch =
            Arc::new(move |dir, path, _etag| files(dir, path).map(|bytes| FileFetchResult::Modified { bytes, etag: None }));
        self.set_conditional_fetch(conditional, web);
    }

    /// Like [`Self::set_fetch`], but passes the cached `ETag` (`If-None-Match`) on revalidation
    /// so unchanged files return `304 Not Modified` without re-downloading bytes.
    pub fn set_conditional_fetch(&self, files: ConditionalFileFetch, web: WebFetch) {
        self.send(FetcherEvent::Fetch(Fetches { files, web }));
        self.slots.borrow_mut().retain(|_, slot| !matches!(slot, Slot::Failed(_)));
        self.invalidate_matching(|s| matches!(s, Source::File { .. }), true);
        self.changed();
    }

    /// Marks cached local markdown image(s) matching `path` (resolved against `directory` when
    /// relative) stale so the next render re-fetches fresh bytes without flashing blank. Returns
    /// `true` when at least one cached entry was invalidated.
    pub fn invalidate_file(&self, directory: Option<&str>, path: &str) -> bool {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let target = normalized_file_path(directory.unwrap_or(""), trimmed);
        self.invalidate_matching(|s| source_matches_file(s, &target), true)
    }

    /// Marks every cached local markdown image inside `directory` stale, preserving `ETag`s so
    /// unchanged files revalidate with `304 Not Modified`. Returns `true` if any entry changed.
    pub fn invalidate_directory(&self, directory: &str) -> bool {
        let trimmed = directory.trim();
        if trimmed.is_empty() {
            return false;
        }
        let dir = normalized_file_path(trimmed, "");
        self.invalidate_matching(|s| source_in_directory(s, &dir), false)
    }

    /// Marks every cached local markdown image stale (never web images or favicons), preserving
    /// `ETag`s so unchanged files revalidate with `304 Not Modified`.
    pub fn invalidate_all_files(&self) -> bool {
        self.invalidate_matching(|s| matches!(s, Source::File { .. }), false)
    }

    fn invalidate_matching(&self, predicate: impl Fn(&Source) -> bool, clear_etag: bool) -> bool {
        self.land();
        let keys: Vec<Source> = self.slots.borrow().keys().filter(|k| predicate(k)).cloned().collect();
        if keys.is_empty() {
            return false;
        }
        let mut any_changed = false;
        let mut slots = self.slots.borrow_mut();
        for key in keys {
            let Some(slot) = slots.remove(&key) else { continue };
            let (next, effect) = step_slot(slot, SlotEvent::Invalidate { clear_etag });
            if matches!(effect, SlotEffect::Changed) {
                any_changed = true;
            }
            if let Some(next) = next {
                slots.insert(key, next);
            }
        }
        drop(slots);
        if any_changed {
            self.changed();
            self.wake();
        }
        any_changed
    }

    fn wake(&self) {
        let waker = match &*self.fetcher.borrow() {
            Fetcher::Unset { waker, .. } => waker.clone(),
            Fetcher::Ready { waker, .. } | Fetcher::Running { waker, .. } => Some(waker.clone()),
        };
        if let Some(w) = waker {
            w();
        }
    }

    /// Rows that showed alt text or stale pictures build again.
    fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
        self.landed.store(true, Ordering::Release);
    }

    fn send(&self, event: FetcherEvent) {
        let mut fetcher = self.fetcher.borrow_mut();
        *fetcher = step(std::mem::take(&mut *fetcher), event);
    }

    /// Changes whenever a picture lands, decodes, or invalidates: a memoized row keys on it.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Whether a picture landed since the last call; the host's `poll` returns it.
    pub fn poll(&self) -> bool {
        self.landed.swap(false, Ordering::AcqRel)
    }

    fn next_tick(&self) -> u64 {
        let t = self.tick.get().wrapping_add(1);
        self.tick.set(t);
        t
    }

    fn next_attempt(&self) -> u64 {
        let a = self.attempts.get().wrapping_add(1).max(1);
        self.attempts.set(a);
        a
    }

    pub(super) fn begin_frame(&self) {
        let next = self.frame.get().wrapping_add(1).max(1);
        self.frame.set(next);
    }

    /// The picture for markdown image `src` in a reply of a session in `directory`, once it is
    /// fetching or decoding; `None` when there is none to show (an unknown type, a failed read).
    pub fn image(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        self.get(image_source(directory, src)?, MD_MAX_PT)
    }

    /// Full-resolution image decoded on demand for the lightbox viewer without entering the
    /// markdown thumbnail LRU cache.
    pub(super) fn image_full(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        let bytes = self.bytes(directory, src)?;
        Some(self.cache()?.load(bytes))
    }

    /// Header natural dimensions of markdown image `src`, if known.
    pub(super) fn natural_size(&self, directory: Option<&str>, src: &str) -> Option<[u32; 2]> {
        self.land();
        self.slots.borrow().get(&image_source(directory, src)?)?.natural_size()
    }

    fn failure(&self, source: &Source) -> Option<String> {
        self.slots.borrow().get(source)?.failure()
    }

    pub(super) fn read_image(&self, directory: Option<&str>, src: &str) -> Result<Option<Image>, String> {
        let Some(source) = image_source(directory, src) else { return Ok(None) };
        let image = self.get(source.clone(), MD_MAX_PT);
        match self.failure(&source) {
            Some(reason) => Err(reason),
            None => Ok(image),
        }
    }

    /// Markdown image `src`'s encoded bytes, once they've landed.
    pub fn bytes(&self, directory: Option<&str>, src: &str) -> Option<Arc<[u8]>> {
        self.land();
        self.slots.borrow().get(&image_source(directory, src)?)?.bytes()
    }

    /// The favicon to draw before a link to `url`, once it has decoded: Google's favicon
    /// service for a public host, as Desktop asks; `None` for GitHub (its mark), private and
    /// local hosts, and until it loads.
    pub fn favicon(&self, url: &str) -> Option<Pixels> {
        let host = favicon_host(url)?;
        let image = self.get(Source::Web(format!("https://www.google.com/s2/favicons?domain={}&sz=32", encode(&host))), FAVICON_MAX_PT)?;
        (image.is_ready() && image.error().is_none() && image.size().is_some_and(|[w, _]| w > 0)).then(|| image.pixels().clone())
    }

    /// Site `host`'s own favicon, as the Sources experiment's site icons ask the site for it
    /// (`site-icon.tsx`: `https://<host>/favicon.ico`), and where it stands. A favicon that failed
    /// stays failed until the fetches change, so later tiles of its host show the letter at once.
    pub fn site_icon(&self, host: &str) -> SiteIcon {
        let source = Source::Web(format!("https://{host}/favicon.ico"));
        let image = self.get(source.clone(), FAVICON_MAX_PT);
        if matches!(self.slots.borrow().get(&source), Some(Slot::Failed(_))) {
            return SiteIcon::Failed;
        }
        match image {
            Some(image) if image.is_ready() => match (image.error(), image.size()) {
                // As Desktop checks `naturalWidth > 0`.
                (None, Some([w, h])) if w > 0 && h > 0 => SiteIcon::Loaded(image.pixels().clone()),
                _ => SiteIcon::Failed,
            },
            _ => SiteIcon::Loading,
        }
    }

    fn get(&self, source: Source, max_pt: f32) -> Option<Image> {
        self.land();
        let now = self.next_tick();
        let cur_frame = self.frame.get();
        let existing = self.slots.borrow_mut().remove(&source);
        if let Some(slot) = existing {
            let attempt = self.next_attempt();
            let (next, effect) = step_slot(slot, SlotEvent::Access { now, cur_frame, next_attempt: attempt });
            match effect {
                SlotEffect::Show(image) => {
                    if let Some(next) = next {
                        self.slots.borrow_mut().insert(source, next);
                    }
                    return Some(image);
                }
                SlotEffect::ShowAndEnqueue { image, attempt, etag } => {
                    let scale = display_scale();
                    let next = match self.enqueue(source.clone(), attempt, etag, max_pt, scale) {
                        Enqueue::Queued => next,
                        Enqueue::Unready | Enqueue::Failed => next.map(|s| match s {
                            Slot::Reloading { previous, .. } => Slot::Stale(previous),
                            other => other,
                        }),
                    };
                    if let Some(next) = next {
                        self.slots.borrow_mut().insert(source, next);
                    }
                    return Some(image);
                }
                SlotEffect::DecodeHeld { bytes, size, etag } => {
                    let scale = display_scale();
                    let eff_pt = md_effective_pt(size, max_pt);
                    let Some(cache) = self.cache() else {
                        if let Some(next) = next {
                            self.slots.borrow_mut().insert(source, next);
                        }
                        return None;
                    };
                    let (image, max_px) = load_thumb(&cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
                    let weight = scaled_weight(size, max_px);
                    self.slots.borrow_mut().insert(
                        source.clone(),
                        Slot::Decoding(Picture { image: image.clone(), bytes, size, etag, weight, last_used: now, last_frame: cur_frame }),
                    );
                    self.trim_pinned(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, Some(&source));
                    return Some(image);
                }
                SlotEffect::None | SlotEffect::Changed | SlotEffect::Enqueue { .. } => {
                    if let Some(next) = next {
                        self.slots.borrow_mut().insert(source, next);
                    }
                    return None;
                }
            }
        }
        let scale = display_scale();
        let attempt = self.next_attempt();
        match self.enqueue(source.clone(), attempt, None, max_pt, scale) {
            Enqueue::Unready => {}
            Enqueue::Queued => {
                self.slots.borrow_mut().insert(source, Slot::Fetching { attempt });
            }
            Enqueue::Failed => {
                self.slots.borrow_mut().insert(source, Slot::Failed("Image reader stopped".into()));
            }
        }
        None
    }

    /// Drops all decoded CPU pixels, keeping non-stale encoded bytes within `MD_BYTES_BUDGET`.
    pub fn rest(&self) {
        self.land();
        let mut slots = self.slots.borrow_mut();
        slots.retain(|_, s| !matches!(s, Slot::Stale(_)));
        for slot in slots.values_mut() {
            if let Slot::Decoding(p) = slot {
                let sz = p.size.or_else(|| p.image.size());
                *slot = Slot::Held { bytes: p.bytes.clone(), size: sz, etag: p.etag.clone(), last_used: p.last_used };
            }
        }
        drop(slots);
        self.trim_pinned(0, MD_BYTES_BUDGET, None);
    }

    pub(super) fn trim(&self, pixel_budget: usize, bytes_budget: usize) {
        self.trim_pinned(pixel_budget, bytes_budget, None);
    }

    /// Enforces LRU budgets on decoded CPU pixels and retained encoded bytes, never evicting
    /// `pin` or entries touched in the current render frame.
    fn trim_pinned(&self, pixel_budget: usize, bytes_budget: usize, pin: Option<&Source>) {
        let mut slots = self.slots.borrow_mut();
        let mut pixels: usize = slots.values().map(Slot::pixel_weight).sum();
        let cur_frame = (self.frame.get() > 0).then(|| self.frame.get());
        while pixels > pixel_budget {
            let oldest = slots
                .iter()
                .filter(|(k, _)| pin != Some(*k))
                .filter_map(|(k, s)| s.evictable_pixels(cur_frame).map(|t| (k.clone(), t)))
                .min_by_key(|(_, t)| *t)
                .map(|(k, _)| k);
            let Some(k) = oldest else { break };
            match slots.remove(&k) {
                Some(Slot::Decoding(p)) => {
                    pixels = pixels.saturating_sub(p.pixel_weight());
                    let sz = p.size.or_else(|| p.image.size());
                    slots.insert(k, Slot::Held { bytes: p.bytes, size: sz, etag: p.etag, last_used: p.last_used });
                }
                Some(Slot::Stale(p)) => {
                    // Never demote stale bytes into Held: drop them so the next view fetches fresh.
                    pixels = pixels.saturating_sub(p.pixel_weight());
                }
                Some(other) => {
                    slots.insert(k, other);
                    break;
                }
                None => break,
            }
        }
        let mut bytes_total: usize = slots.values().map(Slot::encoded_bytes).sum();
        while bytes_total > bytes_budget {
            let oldest = slots
                .iter()
                .filter(|(k, _)| pin != Some(*k))
                .filter_map(|(k, s)| s.evictable_bytes(cur_frame).map(|(active, t)| (k.clone(), active, t)))
                .min_by_key(|(_, active, t)| (*active, *t))
                .map(|(k, _, _)| k);
            let Some(k) = oldest else { break };
            if let Some(removed) = slots.remove(&k) {
                bytes_total = bytes_total.saturating_sub(removed.encoded_bytes());
            }
        }
    }

    /// Takes what the readers fetched: each picture already decoding, or `304 Not Modified`.
    fn land(&self) {
        let fetched = std::mem::take(&mut *self.fetched.lock().unwrap_or_else(|e| e.into_inner()));
        if fetched.is_empty() {
            return;
        }
        let now = self.next_tick();
        let cur_frame = self.frame.get();
        let scale = display_scale();
        let mut last = None;
        for (source, attempt, read) in fetched {
            let Some(existing) = self.slots.borrow_mut().remove(&source) else { continue };
            let next_attempt = self.next_attempt();
            let (next, effect) = step_slot(
                existing,
                SlotEvent::Landed { attempt, result: read, now, cur_frame, next_attempt },
            );
            let next = match effect {
                SlotEffect::Enqueue { attempt, etag } => {
                    let max_pt = match source {
                        Source::Web(ref url) if url.contains("/favicons") || url.ends_with("/favicon.ico") => FAVICON_MAX_PT,
                        _ => MD_MAX_PT,
                    };
                    match self.enqueue(source.clone(), attempt, etag, max_pt, scale) {
                        Enqueue::Queued => next,
                        Enqueue::Unready | Enqueue::Failed => next.and_then(|s| match s {
                            Slot::Reloading { previous, .. } => Some(Slot::Stale(previous)),
                            Slot::Fetching { .. } => None,
                            other => Some(other),
                        }),
                    }
                }
                _ => next,
            };
            last = Some(source.clone());
            if let Some(next) = next {
                self.slots.borrow_mut().insert(source, next);
            }
        }
        self.trim_pinned(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, last.as_ref());
    }

    fn cache(&self) -> Option<Arc<ImageCache>> {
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

    /// Queues `source` into a bounded worker pool (`MAX_READERS` concurrent fetches/decodes) so
    /// replies with dozens of markdown images never spike RAM with unbounded parallel reads.
    fn enqueue(&self, source: Source, attempt: u64, etag: Option<String>, max_pt: f32, scale: f32) -> Enqueue {
        let state = match &*self.fetcher.borrow() {
            Fetcher::Running { fetch, waker, pool } => Some((fetch.clone(), waker.clone(), Some(pool.clone()))),
            Fetcher::Ready { fetch, waker } => Some((fetch.clone(), waker.clone(), None)),
            Fetcher::Unset { .. } => None,
        };
        let Some((fetch, waker, existing)) = state else { return Enqueue::Unready };
        let pool = match existing {
            Some(pool) => pool,
            None => {
                let pool = Arc::new(Mutex::new((VecDeque::new(), 0usize)));
                self.send(FetcherEvent::Start(pool.clone()));
                pool
            }
        };
        struct ActiveGuard {
            pool: ReadPool,
            armed: bool,
        }
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                if self.armed {
                    let mut g = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 = g.1.saturating_sub(1);
                }
            }
        }
        let Some(cache) = self.cache() else { return Enqueue::Unready };
        let key_for_rollback = (source.clone(), attempt);
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.0.push_back(ReadWork { source, attempt, etag, max_pt, scale });
        if p.1 >= MAX_READERS {
            return Enqueue::Queued;
        }
        p.1 += 1;
        drop(p);
        let (fetched, landed, version) = (self.fetched.clone(), self.landed.clone(), self.version.clone());
        let pool_w = pool.clone();
        if rune::task::spawn("markdown-media-read", move || {
            let mut active = ActiveGuard { pool: pool_w.clone(), armed: true };
            loop {
                let next = {
                    let mut guard = pool_w.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.0.pop_front() {
                        Some(item) => item,
                        None => {
                            guard.1 = guard.1.saturating_sub(1);
                            active.armed = false;
                            return;
                        }
                    }
                };
                let ReadWork { source, attempt, etag, max_pt, scale } = next;
                let read = match &source {
                    Source::File { directory, path } => (fetch.files)(directory, path, etag.as_deref()).map(|res| match res {
                        FileFetchResult::NotModified { etag } => FetchOutcome::NotModified { etag },
                        FileFetchResult::Modified { bytes, etag } => {
                            let bytes: Arc<[u8]> = bytes.into();
                            let size = dimensions(&bytes);
                            let eff_pt = md_effective_pt(size, max_pt);
                            let (image, max_px) = load_thumb(&cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
                            let weight = scaled_weight(size, max_px);
                            FetchOutcome::Modified(Landed { image, bytes, size, etag, weight })
                        }
                    }),
                    Source::Web(url) => (fetch.web)(url).map(|bytes| {
                        let bytes: Arc<[u8]> = bytes.into();
                        let size = dimensions(&bytes);
                        let eff_pt = md_effective_pt(size, max_pt);
                        let (image, max_px) = load_thumb(&cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
                        let weight = scaled_weight(size, max_px);
                        FetchOutcome::Modified(Landed { image, bytes, size, etag: None, weight })
                    }),
                };
                fetched.lock().unwrap_or_else(|e| e.into_inner()).push((source, attempt, read));
                version.fetch_add(1, Ordering::AcqRel);
                landed.store(true, Ordering::Release);
                waker();
            }
        })
        .is_ok()
        {
            return Enqueue::Queued;
        }
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.1 = p.1.saturating_sub(1);
        if p.1 == 0 {
            if let Some(pos) = p.0.iter().rposition(|w| w.source == key_for_rollback.0 && w.attempt == key_for_rollback.1) {
                p.0.remove(pos);
            }
            Enqueue::Failed
        } else {
            Enqueue::Queued
        }
    }
}

/// What image `src` reads: a public web URL as is; a verified local path (or `file:` URL)
/// through the server, in its own directory when absolute, else in the session's. Refuses raw
/// UNC/device paths and non-public web URLs before enqueuing any zero-click fetch.
fn image_source(directory: Option<&str>, src: &str) -> Option<Source> {
    let raw = src.trim();
    if raw.is_empty() || browser_policy::is_raw_unc_href(raw) {
        return None;
    }
    let value = raw.replace(['\\'], "/").replace("%5C", "/").replace("%5c", "/");
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return browser_policy::is_public_http_url(raw).then(|| Source::Web(raw.to_owned()));
    }
    if value.is_empty() || value.starts_with("//") || value.chars().any(char::is_control) {
        return None;
    }
    let path = match lower.strip_prefix("file://") {
        Some(_) => {
            let rest = &value[7..];
            let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return None;
            }
            let path = format!("/{path}");
            // `file:///C:/x` names a drive.
            if path.len() > 3 && path.as_bytes()[2] == b':' { path[1..].to_owned() } else { path }
        }
        None => value,
    };
    let path = decode(&path)?;
    if browser_policy::is_raw_unc_href(&path) || browser_policy::is_unc_or_device_path(&path) {
        return None;
    }
    let drive = path.len() > 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() && matches!(path.as_bytes()[2], b'/' | b'\\');
    if !drive && path.split_once(':').is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))) {
        return None;
    }
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    if !IMAGE_TYPES.contains(&ext.as_str()) {
        return None;
    }
    if drive || path.starts_with('/') {
        let (dir, name) = path.rsplit_once('/')?;
        let dir = if dir.is_empty() || dir.ends_with(':') { format!("{dir}/") } else { dir.to_owned() };
        return Some(Source::File { directory: dir, path: name.to_owned() });
    }
    Some(Source::File { directory: directory?.to_owned(), path })
}

/// The host to ask a favicon for: a public name, not GitHub's (it keeps its mark), nor a
/// reserved, local, credentialed, or private one (`publicFaviconHost`, `privateFaviconSuffix`).
fn favicon_host(url: &str) -> Option<String> {
    if !browser_policy::is_public_http_url(url) {
        return None;
    }
    let rest = url.split_once("://").filter(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.split(':').next()?.to_ascii_lowercase();
    if host == "github.com" || host == "home.arpa" || host.ends_with(".home.arpa") {
        return None;
    }
    const PRIVATE: [&str; 9] = [".alt", ".example", ".internal", ".invalid", ".local", ".localhost", ".onion", ".test", ".ts.net"];
    if PRIVATE.iter().any(|s| host.ends_with(s)) {
        return None;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels.last()?;
    let public = labels.len() >= 2
        && (2..=63).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_lowercase())
        && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    // Desktop asks with the URL's host, port included.
    public.then(|| authority.to_ascii_lowercase())
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let v = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16).ok()?;
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok().filter(|p| !p.chars().any(char::is_control) && !p.starts_with("//"))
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
