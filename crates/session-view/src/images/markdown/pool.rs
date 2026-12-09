//! Bounded background reader pool (`MAX_READERS = 4`) for Markdown image and lightbox fetches.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune::Waker;

use super::slot::{Landed, LightboxRead};
use super::source::{Source, source_mime};
use super::{FileFetch, MdStore, WebFetch};
use crate::images::cache::{dimensions, load_thumb, md_effective_pt, scaled_weight};

const MAX_READERS: usize = 4;

#[derive(Clone)]
pub(super) struct Fetches {
    pub(super) files: FileFetch,
    pub(super) web: WebFetch,
}

pub(super) enum WorkTarget {
    Inline { attempt: u64, max_pt: f32, scale: f32 },
    Lightbox { attempt: u64 },
}

pub(super) type ReadWork = (Source, WorkTarget);
pub(super) type ReadPool = Arc<Mutex<(VecDeque<ReadWork>, usize)>>;

pub(super) enum Enqueue {
    Unready,
    Queued,
    Failed,
}

pub(super) enum Fetcher {
    Unset { waker: Option<Waker>, fetch: Option<Fetches> },
    Ready { waker: Waker, fetch: Fetches },
    Running { waker: Waker, fetch: Fetches, pool: ReadPool },
}

impl Default for Fetcher {
    fn default() -> Self {
        Self::Unset { waker: None, fetch: None }
    }
}

pub(super) enum FetcherEvent {
    Waker(Waker),
    Fetch(Fetches),
    Start(ReadPool),
}

pub(super) fn step_fetcher(state: Fetcher, event: FetcherEvent) -> Fetcher {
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

pub(super) enum CompletedWork {
    Inline { source: Source, attempt: u64, result: Result<Landed, String> },
    Lightbox { source: Source, attempt: u64, result: LightboxRead },
}

impl MdStore {
    pub(super) fn enqueue(&self, source: Source, target: WorkTarget) -> Enqueue {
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
        let key_for_rollback = source.clone();
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.0.push_back((source, target));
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
                let (source, target) = next;
                let raw = match &source {
                    Source::File { directory, path } => (fetch.files)(directory, path),
                    Source::Web(url) => (fetch.web)(url),
                };
                let done = match target {
                    WorkTarget::Inline { attempt, max_pt, scale } => {
                        let result = raw.map(|bytes| {
                            let bytes: Arc<[u8]> = bytes.into();
                            let size = dimensions(&bytes);
                            let eff_pt = md_effective_pt(size, max_pt);
                            let (image, max_px) = load_thumb(&cache, bytes.clone(), source_mime(&source), size, eff_pt, scale);
                            let weight = scaled_weight(size, max_px);
                            Landed { image, bytes, size, weight }
                        });
                        CompletedWork::Inline { source, attempt, result }
                    }
                    WorkTarget::Lightbox { attempt } => {
                        let result = raw.map(|bytes| {
                            let bytes: Arc<[u8]> = bytes.into();
                            let size = dimensions(&bytes);
                            (bytes, size)
                        });
                        CompletedWork::Lightbox { source, attempt, result }
                    }
                };
                fetched.lock().unwrap_or_else(|e| e.into_inner()).push(done);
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
            if let Some(pos) = p.0.iter().rposition(|(s, _)| *s == key_for_rollback) {
                p.0.remove(pos);
            }
            Enqueue::Failed
        } else {
            Enqueue::Queued
        }
    }
}