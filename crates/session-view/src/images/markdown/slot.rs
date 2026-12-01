//! Explicit per-source lifecycle state machine and normalized path matching for `MdStore`.
//!
//! Keeping the previous ready `Picture` inside `Stale`, `Reloading`, `ReloadingDirty`, and
//! `Promoting` lets inline markdown images revalidate and decode fresh bytes in the background
//! without ever flashing the broken-image placeholder or shifting row height.

use std::sync::Arc;

use rune::Image;

use super::super::cache::live_weight;

/// What a markdown picture is fetched from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Source {
    File { directory: String, path: String },
    Web(String),
}

/// Decoded picture handle, its encoded bytes, header dimensions, optional server `ETag`, and
/// LRU/frame bookkeeping.
pub(super) struct Picture {
    pub(super) image: Image,
    pub(super) bytes: Arc<[u8]>,
    pub(super) size: Option<[u32; 2]>,
    pub(super) etag: Option<String>,
    pub(super) weight: usize,
    pub(super) last_used: u64,
    pub(super) last_frame: u64,
}

impl Picture {
    pub(super) fn from_landed(l: Landed, now: u64, cur_frame: u64) -> Self {
        Self {
            image: l.image,
            bytes: l.bytes,
            size: l.size,
            etag: l.etag,
            weight: l.weight,
            last_used: now,
            last_frame: cur_frame,
        }
    }

    pub(super) fn pixel_weight(&self) -> usize {
        live_weight(&self.image, self.weight)
    }

    pub(super) fn is_ready_ok(&self) -> bool {
        self.image.is_ready() && self.image.error().is_none()
    }
}

pub(super) struct Landed {
    pub(super) image: Image,
    pub(super) bytes: Arc<[u8]>,
    pub(super) size: Option<[u32; 2]>,
    pub(super) etag: Option<String>,
    pub(super) weight: usize,
}

pub(super) enum FetchOutcome {
    NotModified { etag: Option<String> },
    Modified(Landed),
}

/// Explicit lifecycle state of one cached markdown picture.
pub(super) enum Slot {
    /// Initial fetch in flight; nothing decoded yet.
    Fetching { attempt: u64 },
    /// Initial fetch was invalidated while in flight; re-fetch once it settles.
    FetchingDirty { attempt: u64 },
    /// Decoding or decoded picture in memory.
    Decoding(Picture),
    /// Encoded bytes kept without decoded CPU pixels (`rest` / LRU).
    /// The next ask decodes them again with no fetch.
    Held { bytes: Arc<[u8]>, size: Option<[u32; 2]>, etag: Option<String>, last_used: u64 },
    /// Marked stale after a file change or reopen; keeps showing the previous picture until the
    /// next visible render triggers a background reload.
    Stale(Picture),
    /// Background revalidation/reload in flight while keeping `previous` visible.
    Reloading { previous: Picture, attempt: u64 },
    /// Reload was invalidated again while in flight; will re-fetch once this attempt settles.
    ReloadingDirty { previous: Picture, attempt: u64 },
    /// New bytes landed and are decoding; keeps `previous` visible until `next.image.is_ready()`.
    Promoting { previous: Picture, next: Picture },
    /// Last read or decode failed.
    Failed(String),
}

pub(super) enum SlotEvent {
    Invalidate { clear_etag: bool },
    Access { now: u64, cur_frame: u64, next_attempt: u64 },
    Landed { attempt: u64, result: Result<FetchOutcome, String>, now: u64, cur_frame: u64, next_attempt: u64 },
}

pub(super) enum SlotEffect {
    None,
    Changed,
    Show(Image),
    ShowAndEnqueue { image: Image, attempt: u64, etag: Option<String> },
    DecodeHeld { bytes: Arc<[u8]>, size: Option<[u32; 2]>, etag: Option<String> },
    Enqueue { attempt: u64, etag: Option<String> },
}

/// Pure transition function for one `MdStore` slot.
pub(super) fn step_slot(slot: Slot, event: SlotEvent) -> (Option<Slot>, SlotEffect) {
    match event {
        SlotEvent::Invalidate { clear_etag } => match slot {
            Slot::Fetching { attempt } => (Some(Slot::FetchingDirty { attempt }), SlotEffect::Changed),
            Slot::FetchingDirty { attempt } => (Some(Slot::FetchingDirty { attempt }), SlotEffect::None),
            Slot::Decoding(mut pic) => {
                if pic.is_ready_ok() {
                    if clear_etag {
                        pic.etag = None;
                    }
                    (Some(Slot::Stale(pic)), SlotEffect::Changed)
                } else {
                    (None, SlotEffect::Changed)
                }
            }
            Slot::Held { .. } | Slot::Failed(_) => (None, SlotEffect::Changed),
            Slot::Stale(mut pic) => {
                let cleared = clear_etag && pic.etag.take().is_some();
                (Some(Slot::Stale(pic)), if cleared { SlotEffect::Changed } else { SlotEffect::None })
            }
            Slot::Reloading { mut previous, attempt } => {
                if clear_etag {
                    previous.etag = None;
                }
                (Some(Slot::ReloadingDirty { previous, attempt }), SlotEffect::Changed)
            }
            Slot::ReloadingDirty { mut previous, attempt } => {
                let cleared = clear_etag && previous.etag.take().is_some();
                (Some(Slot::ReloadingDirty { previous, attempt }), if cleared { SlotEffect::Changed } else { SlotEffect::None })
            }
            Slot::Promoting { previous, next } => {
                let mut keep = if next.is_ready_ok() { next } else { previous };
                if clear_etag {
                    keep.etag = None;
                }
                (Some(Slot::Stale(keep)), SlotEffect::Changed)
            }
        },
        SlotEvent::Access { now, cur_frame, next_attempt } => match slot {
            Slot::Decoding(mut pic) => {
                pic.last_used = now;
                pic.last_frame = cur_frame;
                let image = pic.image.clone();
                (Some(Slot::Decoding(pic)), SlotEffect::Show(image))
            }
            Slot::Held { bytes, size, etag, last_used } => (
                Some(Slot::Held { bytes: bytes.clone(), size, etag: etag.clone(), last_used }),
                SlotEffect::DecodeHeld { bytes, size, etag },
            ),
            Slot::Stale(mut pic) => {
                pic.last_used = now;
                pic.last_frame = cur_frame;
                let image = pic.image.clone();
                let etag = pic.etag.clone();
                (
                    Some(Slot::Reloading { previous: pic, attempt: next_attempt }),
                    SlotEffect::ShowAndEnqueue { image, attempt: next_attempt, etag },
                )
            }
            Slot::Reloading { mut previous, attempt } => {
                previous.last_used = now;
                previous.last_frame = cur_frame;
                let image = previous.image.clone();
                (Some(Slot::Reloading { previous, attempt }), SlotEffect::Show(image))
            }
            Slot::ReloadingDirty { mut previous, attempt } => {
                previous.last_used = now;
                previous.last_frame = cur_frame;
                let image = previous.image.clone();
                (Some(Slot::ReloadingDirty { previous, attempt }), SlotEffect::Show(image))
            }
            Slot::Promoting { mut previous, mut next } => {
                if next.image.is_ready() {
                    if let Some(err) = next.image.error() {
                        (Some(Slot::Failed(err.to_string())), SlotEffect::None)
                    } else {
                        next.last_used = now;
                        next.last_frame = cur_frame;
                        let image = next.image.clone();
                        (Some(Slot::Decoding(next)), SlotEffect::Show(image))
                    }
                } else {
                    previous.last_used = now;
                    previous.last_frame = cur_frame;
                    let image = previous.image.clone();
                    (Some(Slot::Promoting { previous, next }), SlotEffect::Show(image))
                }
            }
            other @ (Slot::Fetching { .. } | Slot::FetchingDirty { .. } | Slot::Failed(_)) => (Some(other), SlotEffect::None),
        },
        SlotEvent::Landed { attempt, result, now, cur_frame, next_attempt } => match slot {
            Slot::Fetching { attempt: expected } if expected == attempt => match result {
                Ok(FetchOutcome::Modified(l)) => (Some(Slot::Decoding(Picture::from_landed(l, now, cur_frame))), SlotEffect::None),
                Ok(FetchOutcome::NotModified { .. }) => (Some(Slot::Failed("Unexpected 304 without cached image".into())), SlotEffect::None),
                Err(reason) => (Some(Slot::Failed(reason)), SlotEffect::None),
            },
            Slot::FetchingDirty { attempt: expected } if expected == attempt => match result {
                Ok(FetchOutcome::Modified(l)) if l.image.is_ready() && l.image.error().is_none() => (
                    Some(Slot::Reloading { previous: Picture::from_landed(l, now, cur_frame), attempt: next_attempt }),
                    SlotEffect::Enqueue { attempt: next_attempt, etag: None },
                ),
                _ => (
                    Some(Slot::Fetching { attempt: next_attempt }),
                    SlotEffect::Enqueue { attempt: next_attempt, etag: None },
                ),
            },
            Slot::Reloading { mut previous, attempt: expected } if expected == attempt => match result {
                Ok(FetchOutcome::NotModified { etag }) => {
                    if etag.is_some() {
                        previous.etag = etag;
                    }
                    previous.last_used = now;
                    previous.last_frame = cur_frame;
                    (Some(Slot::Decoding(previous)), SlotEffect::None)
                }
                Ok(FetchOutcome::Modified(l)) => {
                    if l.bytes == previous.bytes {
                        if l.etag.is_some() {
                            previous.etag = l.etag;
                        }
                        previous.last_used = now;
                        previous.last_frame = cur_frame;
                        (Some(Slot::Decoding(previous)), SlotEffect::None)
                    } else if l.image.is_ready() {
                        if let Some(err) = l.image.error() {
                            (Some(Slot::Failed(err.to_string())), SlotEffect::None)
                        } else {
                            (Some(Slot::Decoding(Picture::from_landed(l, now, cur_frame))), SlotEffect::None)
                        }
                    } else {
                        let next = Picture::from_landed(l, now, cur_frame);
                        (Some(Slot::Promoting { previous, next }), SlotEffect::None)
                    }
                }
                Err(reason) => (Some(Slot::Failed(reason)), SlotEffect::None),
            },
            Slot::ReloadingDirty { previous, attempt: expected } if expected == attempt => {
                let prev = match result {
                    Ok(FetchOutcome::Modified(l)) if l.image.is_ready() && l.image.error().is_none() => {
                        Picture::from_landed(l, now, cur_frame)
                    }
                    _ => previous,
                };
                (
                    Some(Slot::Reloading { previous: prev, attempt: next_attempt }),
                    SlotEffect::Enqueue { attempt: next_attempt, etag: None },
                )
            }
            // Superseded attempt from before an invalidation or reset: ignore.
            other => (Some(other), SlotEffect::None),
        },
    }
}

impl Slot {
    /// The picture currently represented by this slot (matching what `Access` draws).
    pub(super) fn shown_picture(&self) -> Option<&Picture> {
        match self {
            Slot::Decoding(pic)
            | Slot::Stale(pic)
            | Slot::Reloading { previous: pic, .. }
            | Slot::ReloadingDirty { previous: pic, .. } => Some(pic),
            Slot::Promoting { previous, next } => {
                if next.is_ready_ok() { Some(next) } else { Some(previous) }
            }
            Slot::Fetching { .. } | Slot::FetchingDirty { .. } | Slot::Held { .. } | Slot::Failed(_) => None,
        }
    }

    pub(super) fn natural_size(&self) -> Option<[u32; 2]> {
        match self {
            Slot::Held { size, .. } => *size,
            _ => self.shown_picture().and_then(|p| p.size.or_else(|| p.image.size())),
        }
    }

    pub(super) fn bytes(&self) -> Option<Arc<[u8]>> {
        match self {
            Slot::Held { bytes, .. } => Some(bytes.clone()),
            _ => self.shown_picture().map(|p| p.bytes.clone()),
        }
    }

    pub(super) fn failure(&self) -> Option<String> {
        match self {
            Slot::Failed(reason) => Some(reason.clone()),
            Slot::Decoding(pic) => pic.image.error().map(|e| e.to_string()),
            Slot::Promoting { next, .. } if next.image.is_ready() => next.image.error().map(|e| e.to_string()),
            _ => None,
        }
    }

    pub(super) fn pixel_weight(&self) -> usize {
        match self {
            Slot::Decoding(p)
            | Slot::Stale(p)
            | Slot::Reloading { previous: p, .. }
            | Slot::ReloadingDirty { previous: p, .. } => p.pixel_weight(),
            Slot::Promoting { previous, next } => previous.pixel_weight().saturating_add(next.pixel_weight()),
            Slot::Fetching { .. } | Slot::FetchingDirty { .. } | Slot::Held { .. } | Slot::Failed(_) => 0,
        }
    }

    pub(super) fn encoded_bytes(&self) -> usize {
        match self {
            Slot::Decoding(p)
            | Slot::Stale(p)
            | Slot::Reloading { previous: p, .. }
            | Slot::ReloadingDirty { previous: p, .. } => p.bytes.len(),
            Slot::Promoting { previous, next } => previous.bytes.len().saturating_add(next.bytes.len()),
            Slot::Held { bytes, .. } => bytes.len(),
            Slot::Fetching { .. } | Slot::FetchingDirty { .. } | Slot::Failed(_) => 0,
        }
    }

    /// Eligible for pixel demotion/eviction when not touched in `cur_frame`.
    pub(super) fn evictable_pixels(&self, cur_frame: Option<u64>) -> Option<u64> {
        match self {
            Slot::Decoding(p) | Slot::Stale(p) if cur_frame != Some(p.last_frame) => Some(p.last_used),
            _ => None,
        }
    }

    /// Eligible for byte eviction when not touched in `cur_frame`. Returns `(active, last_used)`
    /// so `Held` entries evict before active decoded entries.
    pub(super) fn evictable_bytes(&self, cur_frame: Option<u64>) -> Option<(bool, u64)> {
        match self {
            Slot::Held { last_used, .. } => Some((false, *last_used)),
            Slot::Decoding(p) | Slot::Stale(p) if cur_frame != Some(p.last_frame) => Some((true, p.last_used)),
            _ => None,
        }
    }
}

/// Joins `directory` and `path`, collapses `.`/`..`, and normalizes separators to `/`.
pub(super) fn normalized_file_path(directory: &str, path: &str) -> String {
    let joined = if path.is_empty() {
        directory.to_owned()
    } else if directory.is_empty() {
        path.to_owned()
    } else {
        opencode_kit::path::absolute(directory, path)
    };
    let slash = joined.replace('\\', "/");
    let mut prefix = String::new();
    let rest = if slash.len() >= 2 && slash.as_bytes()[0].is_ascii_alphabetic() && slash.as_bytes()[1] == b':' {
        prefix.push(slash.as_bytes()[0].to_ascii_lowercase() as char);
        prefix.push(':');
        if slash.as_bytes().get(2) == Some(&b'/') {
            prefix.push('/');
            &slash[3..]
        } else {
            &slash[2..]
        }
    } else if let Some(r) = slash.strip_prefix('/') {
        prefix.push('/');
        r
    } else {
        slash.as_str()
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("{prefix}{}", parts.join("/"))
}

fn paths_equal(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Whether `source` names the file at `target` (already normalized via `normalized_file_path`).
pub(super) fn source_matches_file(source: &Source, target: &str) -> bool {
    let Source::File { directory, path } = source else { return false };
    let full = normalized_file_path(directory, path);
    paths_equal(&full, target)
}

/// Whether `source` is a local file inside `dir` (already normalized via `normalized_file_path`).
pub(super) fn source_in_directory(source: &Source, dir: &str) -> bool {
    let Source::File { directory, path } = source else { return false };
    if dir.is_empty() {
        return false;
    }
    let full = normalized_file_path(directory, path);
    if paths_equal(&full, dir) {
        return true;
    }
    let prefix = if dir.ends_with('/') { dir.to_owned() } else { format!("{dir}/") };
    if cfg!(windows) {
        full.len() > prefix.len() && full[..prefix.len()].eq_ignore_ascii_case(&prefix)
    } else {
        full.starts_with(&prefix)
    }
}
