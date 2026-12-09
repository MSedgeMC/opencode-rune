//! LRU pixel/byte budget enforcement and cross-store peer eviction for `MdStore`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::MdStore;
use super::slot::{LightboxSlot, MD_MAX_FAILED_ENTRIES, Slot};
use super::source::{Source, image_source};
use crate::images::budget::{
    self, GLOBAL_MD_BYTES_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET, GLOBAL_MD_REST_PIXEL_BUDGET,
    PeerScope, Residency,
};
use crate::images::cache::{is_recent_frame, live_weight, shrink_map};

/// Maximum decoded CPU pixel bytes kept in `MdStore` (recent-frame images are always pinned).
pub(in crate::images) const MD_PIXEL_BUDGET: usize = 16 << 20;
/// Tighter decoded pixel budget kept when resting (recent-frame images remain pinned).
pub(in crate::images) const MD_REST_PIXEL_BUDGET: usize = 8 << 20;
/// Maximum encoded bytes kept in `MdStore` across `Decoding` and `Held` slots while active.
/// Every `Source` is either `File` or public HTTP(S) `Web` (`image_source` rejects `data:` URIs),
/// so evicted offscreen bytes cleanly refetch on scroll-back or lightbox `full_load`.
pub(in crate::images) const MD_BYTES_BUDGET: usize = 24 << 20;
/// Tighter encoded bytes kept in `MdStore` at idle rest (`trim_rest`, keeping recent-frame and
/// open lightbox entries pinned) and on 0-tab/parked servers (`MdStore::rest`).
pub(in crate::images) const MD_REST_BYTES_BUDGET: usize = 6 << 20;

impl MdStore {
    /// Drops all decoded CPU pixels, keeping encoded bytes within `MD_REST_BYTES_BUDGET`.
    pub fn rest(&self) {
        let _ = self.land_no_trim();
        for slot in self.slots.borrow_mut().values_mut() {
            if let Slot::Decoding { kind, attempt, image, bytes, size, last_used, live, .. } = slot
                && image.error().is_none()
            {
                let sz = (*size).or_else(|| image.size());
                *slot = Slot::Held {
                    kind: *kind,
                    attempt: *attempt,
                    bytes: bytes.clone(),
                    size: sz,
                    last_used: *last_used,
                    live: live.clone(),
                };
            }
        }
        self.trim_with_global(
            0,
            MD_REST_BYTES_BUDGET,
            None,
            GLOBAL_MD_REST_PIXEL_BUDGET,
            GLOBAL_MD_REST_BYTES_BUDGET,
            false,
            PeerScope::ParkedOnly,
        );
        *self.lightbox.borrow_mut() = None;
        shrink_map(&mut self.slots.borrow_mut(), 0);
    }

    /// Trims decoded pixels and offscreen encoded bytes down to rest ceilings while preserving
    /// recent-frame entries, mounted memoized rows (`live`), and any open lightbox image (`pin`).
    pub(in crate::images) fn trim_rest(&self, pin: Option<(Option<&str>, &str)>) {
        let pin_src = pin.and_then(|(dir, src)| image_source(dir, src));
        self.trim_with_global(
            MD_REST_PIXEL_BUDGET,
            MD_REST_BYTES_BUDGET,
            pin_src.as_ref(),
            GLOBAL_MD_REST_PIXEL_BUDGET,
            GLOBAL_MD_REST_BYTES_BUDGET,
            true,
            PeerScope::ParkedOnly,
        );
    }

    pub(in crate::images) fn trim(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        global_pixel_budget: usize,
        pin: Option<(Option<&str>, &str)>,
        pixel_scope: PeerScope,
    ) {
        let pin_src = pin.and_then(|(dir, src)| image_source(dir, src));
        self.trim_with_global(
            pixel_budget,
            bytes_budget,
            pin_src.as_ref(),
            global_pixel_budget,
            GLOBAL_MD_BYTES_BUDGET,
            true,
            pixel_scope,
        );
    }

    pub(in crate::images) fn measure_bytes(&self) -> (usize, usize) {
        let Ok(slots) = self.slots.try_borrow() else { return (0, 0) };
        let (px, mut bytes_total) = slot_totals(&slots);
        if let Ok(lb) = self.lightbox.try_borrow()
            && let Some((src, LightboxSlot::Ready { bytes, .. })) = &*lb
        {
            let shared = match slots.get(src) {
                Some(Slot::Decoding { bytes: sb, .. } | Slot::Held { bytes: sb, .. }) => {
                    Arc::ptr_eq(sb, bytes)
                }
                _ => false,
            };
            if !shared {
                bytes_total = bytes_total.saturating_add(bytes.len());
            }
        }
        (px, bytes_total)
    }

    pub(in crate::images) fn drain_and_measure(&self) -> (usize, usize) {
        let _ = self.land_no_trim();
        self.measure_bytes()
    }

    /// Evicts up to `px_excess` pixels and (only when `Parked`) `byte_excess` encoded bytes.
    pub(in crate::images) fn evict_as_peer(&self, px_excess: usize, byte_excess: usize) -> (usize, usize) {
        let Ok(mut slots) = self.slots.try_borrow_mut() else { return (0, 0) };
        let parked = self.residency.get() == Residency::Parked;
        let (before_px, before_bytes) = slot_totals(&slots);
        let bytes_target = if parked { before_bytes.saturating_sub(byte_excess) } else { usize::MAX };
        let (after_px, after_bytes, dropped) = trim_slots(
            &mut slots,
            before_px.saturating_sub(px_excess),
            bytes_target,
            None,
            self.protect_frame(),
            if parked { 0 } else { 16 },
        );
        drop(slots);
        self.sync_retryable_count();
        if dropped && parked {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
        (before_px.saturating_sub(after_px), before_bytes.saturating_sub(after_bytes))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trim_with_global(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        pin: Option<&Source>,
        global_px: usize,
        global_bytes: usize,
        protect_frame: bool,
        pixel_scope: PeerScope,
    ) {
        let _ = self.land_no_trim();
        if let Ok(mut lb) = self.lightbox.try_borrow_mut()
            && lb.as_ref().is_some_and(|(src, _)| Some(src) != pin)
        {
            *lb = None;
        }
        let parked = self.residency.get() == Residency::Parked;
        let cur_frame = protect_frame.then(|| self.protect_frame()).flatten();
        let floor = if parked { 0 } else { 16 };
        let (self_px, self_bytes, mut dropped) =
            trim_slots(&mut self.slots.borrow_mut(), pixel_budget, bytes_budget, pin, cur_frame, floor);
        let (px_ex, byte_ex) =
            budget::markdown_excess(self.id, self_px, self_bytes, global_px, global_bytes, pixel_scope);
        if px_ex > 0 || byte_ex > 0 {
            if parked {
                let (ap, ab, d2) = trim_slots(
                    &mut self.slots.borrow_mut(),
                    self_px.saturating_sub(px_ex),
                    self_bytes.saturating_sub(byte_ex),
                    pin,
                    cur_frame,
                    0,
                );
                dropped |= d2;
                let (rp, rb) = (
                    px_ex.saturating_sub(self_px.saturating_sub(ap)),
                    byte_ex.saturating_sub(self_bytes.saturating_sub(ab)),
                );
                if rp > 0 || rb > 0 {
                    let _ = budget::trim_peer_markdown(self.id, rp, rb, PeerScope::ParkedOnly);
                }
            } else {
                let (rp, rb) = budget::trim_peer_markdown(self.id, px_ex, byte_ex, pixel_scope);
                if rp > 0 || rb > 0 {
                    let (_, _, d2) = trim_slots(
                        &mut self.slots.borrow_mut(),
                        self_px.saturating_sub(rp),
                        self_bytes.saturating_sub(rb),
                        pin,
                        cur_frame,
                        floor,
                    );
                    dropped |= d2;
                }
            }
        }
        self.sync_retryable_count();
        if dropped && parked {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
    }
}

pub(super) fn slot_totals(slots: &HashMap<Source, Slot>) -> (usize, usize) {
    let (mut pixels, mut bytes_total) = (0usize, 0usize);
    for s in slots.values() {
        match s {
            Slot::Decoding { image, bytes, weight, .. } => {
                pixels = pixels.saturating_add(live_weight(image, *weight));
                bytes_total = bytes_total.saturating_add(bytes.len());
            }
            Slot::Held { bytes, .. } => bytes_total = bytes_total.saturating_add(bytes.len()),
            Slot::Loading { .. } | Slot::Waiting { .. } | Slot::Retrying { .. } | Slot::Failed { .. } => {}
        }
    }
    (pixels, bytes_total)
}

pub(super) fn trim_slots(
    slots: &mut HashMap<Source, Slot>,
    pixel_budget: usize,
    bytes_budget: usize,
    pin: Option<&Source>,
    cur_frame: Option<u64>,
    shrink_floor: usize,
) -> (usize, usize, bool) {
    let (mut pixels, mut bytes_total) = slot_totals(slots);
    let mut dropped_bytes = false;
    while pixels > pixel_budget {
        let oldest = slots
            .iter()
            .filter(|(k, _)| pin != Some(*k))
            .filter_map(|(k, s)| match s {
                Slot::Decoding { image, last_used, last_frame, .. }
                    if image.error().is_none() && !is_recent_frame(*last_frame, cur_frame) =>
                {
                    Some((k.clone(), *last_used))
                }
                _ => None,
            })
            .min_by_key(|(_, t)| *t)
            .map(|(k, _)| k);
        let Some(k) = oldest else { break };
        if let Some(slot) = slots.get_mut(&k)
            && let Slot::Decoding { kind, attempt, image, bytes, size, weight, last_used, live, .. } = slot
        {
            pixels = pixels.saturating_sub(live_weight(image, *weight));
            let sz = (*size).or_else(|| image.size());
            *slot = Slot::Held {
                kind: *kind,
                attempt: *attempt,
                bytes: bytes.clone(),
                size: sz,
                last_used: *last_used,
                live: live.clone(),
            };
        }
    }
    let protect_live = cur_frame.is_some();
    while bytes_total > bytes_budget {
        let oldest = slots
            .iter()
            .filter(|(k, _)| pin != Some(*k))
            .filter_map(|(k, s)| match s {
                Slot::Held { last_used, live, .. } if !(protect_live && Arc::strong_count(live) > 1) => {
                    Some((k.clone(), false, *last_used))
                }
                Slot::Decoding { last_used, last_frame, live, .. }
                    if !is_recent_frame(*last_frame, cur_frame)
                        && !(protect_live && Arc::strong_count(live) > 1) =>
                {
                    Some((k.clone(), true, *last_used))
                }
                _ => None,
            })
            .min_by_key(|(_, active, t)| (*active, *t))
            .map(|(k, _, _)| k);
        let Some(k) = oldest else { break };
        if let Some(removed) = slots.remove(&k) {
            match removed {
                Slot::Decoding { image, bytes, weight, .. } => {
                    pixels = pixels.saturating_sub(live_weight(&image, weight));
                    bytes_total = bytes_total.saturating_sub(bytes.len());
                    dropped_bytes = true;
                }
                Slot::Held { bytes, .. } => {
                    bytes_total = bytes_total.saturating_sub(bytes.len());
                    dropped_bytes = true;
                }
                Slot::Loading { .. } | Slot::Waiting { .. } | Slot::Retrying { .. } | Slot::Failed { .. } => {}
            }
        }
    }
    let failed = slots.values().filter(|s| matches!(s, Slot::Failed { .. })).count();
    if failed > MD_MAX_FAILED_ENTRIES {
        slots.retain(|_, s| !matches!(s, Slot::Failed { .. }));
    }
    shrink_map(slots, shrink_floor);
    (pixels, bytes_total, dropped_bytes)
}