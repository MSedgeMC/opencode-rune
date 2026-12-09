//! Explicit per-source lifecycle state machines for Markdown images, favicons, and independent
//! full-resolution lightbox loads (`packages/session-ui/src/components/markdown-image-machine.ts`).

use std::sync::Arc;

use rune::Image;

use super::source::{Source, redact_reason, redact_source};

/// Automatic retry backoff schedule (seconds on Rune's monotonic `f64` clock) for failed
/// Markdown image fetches and decodes (`1 s`, `3 s`, `10 s`).
pub(super) const RETRY_DELAYS: [f64; 3] = [1.0, 3.0, 10.0];

/// Cap on cached terminal `Slot::Failed` records (e.g. dead favicons / permanently missing paths).
pub(super) const MD_MAX_FAILED_ENTRIES: usize = 256;

/// Whether a slot serves a Markdown image (with retry backoff and manual/scroll/focus recovery)
/// or a link/site favicon (`site-icon.tsx`, which stays failed until fetches change).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlotKind {
    Image,
    Favicon,
}

/// Monotonic retry timer state while a failed Markdown image is backing off (`Slot::Waiting`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RetryDeadline {
    /// Waiting to anchor against Rune's `f64` frame clock on the next `images::poll`.
    Unscheduled { delay: f64 },
    /// Armed at absolute deadline `due` seconds on Rune's `f64` frame clock.
    DueAt(f64),
}

/// External user or viewport signal requesting an immediate retry of failed/waiting images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryCause {
    Click,
    ScrollIntoView,
    WindowFocus,
}

pub(super) struct Landed {
    pub(super) image: Image,
    pub(super) bytes: Arc<[u8]>,
    pub(super) size: Option<[u32; 2]>,
    pub(super) weight: usize,
}

/// Explicit state of one source in `MdStore` (no boolean or optional-field state encoding).
pub(super) enum Slot {
    /// Initial worker fetch in flight before any failure.
    Loading {
        kind: SlotKind,
        attempt: u64,
    },
    /// Previous attempt failed; backing off before the next automatic retry while showing the
    /// quiet broken/click-to-retry state.
    Waiting {
        kind: SlotKind,
        attempt: u64,
        failures: u8,
        wait: RetryDeadline,
    },
    /// Follow-up retry fetch in flight after a failure; keeps the broken state steady until
    /// bytes arrive so retries never flash blank.
    Retrying {
        kind: SlotKind,
        attempt: u64,
        failures: u8,
    },
    /// Scaled image handle decoding/decoded in `ImageCache` alongside retained encoded bytes.
    Decoding {
        kind: SlotKind,
        attempt: u64,
        failures: u8,
        image: Image,
        bytes: Arc<[u8]>,
        size: Option<[u32; 2]>,
        weight: usize,
        last_used: u64,
        last_frame: u64,
        live: Arc<()>,
    },
    /// Encoded bytes retained after decoded CPU pixels were dropped (`rest` / LRU).
    Held {
        kind: SlotKind,
        attempt: u64,
        bytes: Arc<[u8]>,
        size: Option<[u32; 2]>,
        last_used: u64,
        live: Arc<()>,
    },
    /// All automatic backoff retries exhausted (or non-retried favicon failure); eligible for
    /// click-to-retry, scroll-back retry, or window-refocus retry when `kind == SlotKind::Image`.
    Failed {
        kind: SlotKind,
        attempt: u64,
    },
}

impl Slot {
    pub(super) fn kind(&self) -> SlotKind {
        match self {
            Self::Loading { kind, .. }
            | Self::Waiting { kind, .. }
            | Self::Retrying { kind, .. }
            | Self::Decoding { kind, .. }
            | Self::Held { kind, .. }
            | Self::Failed { kind, .. } => *kind,
        }
    }

    pub(super) fn attempt(&self) -> u64 {
        match self {
            Self::Loading { attempt, .. }
            | Self::Waiting { attempt, .. }
            | Self::Retrying { attempt, .. }
            | Self::Decoding { attempt, .. }
            | Self::Held { attempt, .. }
            | Self::Failed { attempt, .. } => *attempt,
        }
    }

    fn failures(&self) -> u8 {
        match self {
            Self::Loading { .. } | Self::Held { .. } => 0,
            Self::Waiting { failures, .. }
            | Self::Retrying { failures, .. }
            | Self::Decoding { failures, .. } => *failures,
            Self::Failed { .. } => RETRY_DELAYS.len() as u8,
        }
    }

    pub(super) fn promote_to_image(&mut self) {
        match self {
            Self::Loading { kind, .. }
            | Self::Waiting { kind, .. }
            | Self::Retrying { kind, .. }
            | Self::Decoding { kind, .. }
            | Self::Held { kind, .. }
            | Self::Failed { kind, .. } => *kind = SlotKind::Image,
        }
    }

    pub(super) fn is_retryable_image(&self) -> bool {
        matches!(
            self,
            Self::Waiting { kind: SlotKind::Image, .. } | Self::Failed { kind: SlotKind::Image, .. }
        )
    }

    pub(super) fn is_broken_image(&self) -> bool {
        matches!(
            self,
            Self::Waiting { kind: SlotKind::Image, .. }
                | Self::Retrying { kind: SlotKind::Image, .. }
                | Self::Failed { kind: SlotKind::Image, .. }
        )
    }
}

pub(super) enum SlotEvent {
    ReadLanded {
        attempt: u64,
        result: Result<Landed, String>,
        now_tick: u64,
        cur_frame: u64,
        next_attempt: u64,
    },
    DecodeFailed {
        reason: String,
        next_attempt: u64,
    },
    ClockTick {
        now: f64,
        next_attempt: u64,
    },
    RetryTriggered {
        cause: RetryCause,
        next_attempt: u64,
    },
    LightboxHealed {
        image: Image,
        bytes: Arc<[u8]>,
        size: Option<[u32; 2]>,
        weight: usize,
        now_tick: u64,
        cur_frame: u64,
        next_attempt: u64,
    },
}

pub(super) struct FailureLog {
    pub(super) attempt: u64,
    pub(super) failures: u8,
    pub(super) reason: Arc<str>,
    pub(super) next_delay: Option<f64>,
}

#[derive(Default)]
pub(super) struct SlotEffects {
    pub(super) log: Option<FailureLog>,
    pub(super) wake_at: Option<f64>,
    pub(super) enqueue: Option<u64>,
    pub(super) changed: bool,
}

fn transition_to_failure(slot: &mut Slot, reason: String, next_attempt: u64) -> SlotEffects {
    let kind = slot.kind();
    let prev_attempt = slot.attempt();
    let failures = slot.failures().saturating_add(1);
    let reason: Arc<str> = Arc::from(reason);
    let next_delay = (kind == SlotKind::Image)
        .then(|| RETRY_DELAYS.get(usize::from(failures - 1)).copied())
        .flatten();
    match next_delay {
        Some(delay) => {
            *slot = Slot::Waiting {
                kind,
                attempt: next_attempt,
                failures,
                wait: RetryDeadline::Unscheduled { delay },
            };
            SlotEffects {
                log: Some(FailureLog { attempt: prev_attempt, failures, reason, next_delay: Some(delay) }),
                wake_at: Some(0.0),
                enqueue: None,
                changed: true,
            }
        }
        None => {
            *slot = Slot::Failed { kind, attempt: next_attempt };
            SlotEffects {
                log: Some(FailureLog { attempt: prev_attempt, failures, reason, next_delay: None }),
                wake_at: None,
                enqueue: None,
                changed: true,
            }
        }
    }
}

/// Pure transition function for [`Slot`]; returns I/O, wake, and logging effects for the caller.
pub(super) fn step_slot(slot: &mut Slot, event: SlotEvent) -> SlotEffects {
    match event {
        SlotEvent::ReadLanded { attempt, result, now_tick, cur_frame, next_attempt } => {
            if !matches!(slot, Slot::Loading { .. } | Slot::Retrying { .. }) || slot.attempt() != attempt {
                return SlotEffects::default();
            }
            match result {
                Ok(l) => {
                    if let Some(err) = l.image.error() {
                        return transition_to_failure(slot, err.to_string(), next_attempt);
                    }
                    let kind = slot.kind();
                    let failures = slot.failures();
                    *slot = Slot::Decoding {
                        kind,
                        attempt,
                        failures,
                        image: l.image,
                        bytes: l.bytes,
                        size: l.size,
                        weight: l.weight,
                        last_used: now_tick,
                        last_frame: cur_frame,
                        live: Arc::new(()),
                    };
                    SlotEffects { changed: true, ..Default::default() }
                }
                Err(reason) => transition_to_failure(slot, reason, next_attempt),
            }
        }
        SlotEvent::DecodeFailed { reason, next_attempt } => {
            if !matches!(slot, Slot::Decoding { .. }) {
                return SlotEffects::default();
            }
            transition_to_failure(slot, reason, next_attempt)
        }
        SlotEvent::ClockTick { now, next_attempt } => {
            let Slot::Waiting { kind, failures, wait, .. } = slot else {
                return SlotEffects::default();
            };
            let base = if now.is_finite() { now.max(0.0) } else { 0.0 };
            match wait {
                RetryDeadline::Unscheduled { delay } => {
                    let due = base + *delay;
                    *wait = RetryDeadline::DueAt(due);
                    SlotEffects { wake_at: Some(due), ..Default::default() }
                }
                RetryDeadline::DueAt(due) => {
                    if base + 1e-6 >= *due {
                        let (kind, failures) = (*kind, *failures);
                        *slot = Slot::Retrying { kind, attempt: next_attempt, failures };
                        SlotEffects { enqueue: Some(next_attempt), changed: true, ..Default::default() }
                    } else {
                        SlotEffects { wake_at: Some(*due), ..Default::default() }
                    }
                }
            }
        }
        SlotEvent::RetryTriggered { cause, next_attempt } => {
            let _ = cause;
            match slot {
                Slot::Waiting { kind: SlotKind::Image, .. }
                | Slot::Failed { kind: SlotKind::Image, .. } => {
                    *slot = Slot::Retrying {
                        kind: SlotKind::Image,
                        attempt: next_attempt,
                        failures: 0,
                    };
                    SlotEffects { enqueue: Some(next_attempt), changed: true, ..Default::default() }
                }
                _ => SlotEffects::default(),
            }
        }
        SlotEvent::LightboxHealed { image, bytes, size, weight, now_tick, cur_frame, next_attempt } => {
            if matches!(slot, Slot::Decoding { image, .. } if image.error().is_none()) || matches!(slot, Slot::Held { .. }) {
                return SlotEffects::default();
            }
            *slot = Slot::Decoding {
                kind: SlotKind::Image,
                attempt: next_attempt,
                failures: 0,
                image,
                bytes,
                size,
                weight,
                last_used: now_tick,
                last_frame: cur_frame,
                live: Arc::new(()),
            };
            SlotEffects { changed: true, ..Default::default() }
        }
    }
}

pub(super) type LightboxPayload = (Arc<[u8]>, Option<[u32; 2]>);
pub(super) type LightboxRead = Result<LightboxPayload, String>;

/// Independent full-resolution load state for the lightbox viewer, decoupled from inline `Slot`.
pub(super) enum LightboxSlot {
    Fetching { attempt: u64 },
    Ready { bytes: Arc<[u8]>, size: Option<[u32; 2]> },
    Failed,
}

pub(super) enum LightboxEvent {
    Landed { attempt: u64, result: LightboxRead },
}

pub(super) fn step_lightbox(slot: &mut LightboxSlot, event: LightboxEvent) -> Option<Arc<str>> {
    match (slot, event) {
        (cur @ LightboxSlot::Fetching { .. }, LightboxEvent::Landed { attempt, result }) => {
            let LightboxSlot::Fetching { attempt: expected } = *cur else { return None };
            if expected != attempt {
                return None;
            }
            match result {
                Ok((bytes, size)) => {
                    *cur = LightboxSlot::Ready { bytes, size };
                    None
                }
                Err(why) => {
                    let reason: Arc<str> = Arc::from(why);
                    *cur = LightboxSlot::Failed;
                    Some(reason)
                }
            }
        }
        _ => None,
    }
}

/// Emits a debug-level log line for a failed Markdown image or favicon load.
pub(super) fn log_failure(kind: SlotKind, source: &Source, failure: &FailureLog) {
    let target_kind = match kind {
        SlotKind::Image => "markdown image",
        SlotKind::Favicon => "markdown favicon",
    };
    let src = redact_source(source);
    let reason = redact_reason(&failure.reason);
    match failure.next_delay {
        Some(delay) => log::debug!(
            target: "session_view::images",
            "{target_kind} load failed (attempt {}, failure {}, retrying in {delay:.0}s): {src} — {reason}",
            failure.attempt,
            failure.failures,
        ),
        None => log::debug!(
            target: "session_view::images",
            "{target_kind} load failed (attempt {}, failure {}, retries exhausted): {src} — {reason}",
            failure.attempt,
            failure.failures,
        ),
    }
}

pub(super) fn log_lightbox_failure(source: &Source, attempt: u64, reason: &str) {
    log::debug!(
        target: "session_view::images",
        "markdown lightbox load failed (attempt {attempt}): {} — {}",
        redact_source(source),
        redact_reason(reason),
    );
}