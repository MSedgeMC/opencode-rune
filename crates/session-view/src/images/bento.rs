//! Where a gallery's tiles go: one image in its own shape; several in a bento block as wide as
//! the timeline's column, rows justified so each picture keeps close to its shape, three as a
//! hero and a pair. Completed 3-tile rows pack at the top with remainder pairs at the bottom so
//! live-appended galleries never scramble already-completed upper rows, while a bounded TLS
//! `Live` slot cache glides tile `[x, y, w, h]` and decoded-pixel fades on `SLIDE`.

use std::cell::RefCell;
use std::collections::HashMap;

use opencode_ui::roll::SLIDE;
use rune::{El, Image, Live, Spring, SpringPair, SurfaceFit, Transition, el};

/// The width the block's row heights are drawn for; a wider block scales them up to `MAX_ROW`.
pub const BASE: f32 = 360.0;
/// The tallest a row grows in a wide column, so a pair doesn't fill the window.
const MAX_ROW: f32 = 420.0;
pub const GAP: f32 = 4.0;
pub const RADIUS: f32 = 10.0;

const MAX_TILE_SLOTS: usize = 256;
const MAX_BLOCK_SLOTS: usize = 64;

/// A tile's `[x, y, w, h]` in the block.
pub type Tile = [f32; 4];

struct TileSlot {
    rect: Live<Tile>,
    w: Live<f32>,
    h: Live<f32>,
    pix_op: Live<f32>,
    was_ready: bool,
    used: u64,
}

struct BlockSlot {
    w: Live<f32>,
    h: Live<f32>,
    count: usize,
    prev_count: Option<usize>,
    col_w: f32,
    resized_only: bool,
    used: u64,
}

#[derive(Default)]
struct BentoCache {
    tiles: HashMap<String, TileSlot>,
    blocks: HashMap<String, BlockSlot>,
    tick: u64,
}

fn evict_lru<V>(map: &mut HashMap<String, V>, max: usize, keep: &str, used: impl Fn(&V) -> u64) {
    if map.len() <= max {
        return;
    }
    let mut order: Vec<(u64, String)> = map
        .iter()
        .filter(|(k, _)| k.as_str() != keep)
        .map(|(k, v)| (used(v), k.clone()))
        .collect();
    order.sort_unstable();
    let target = max * 3 / 4;
    for (_, k) in order {
        if map.len() <= target {
            break;
        }
        map.remove(&k);
    }
}

impl BentoCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }
}

thread_local! {
    static CACHE: RefCell<BentoCache> = RefCell::new(BentoCache::default());
}

/// Owned UI-thread heap bytes retained in [`CACHE`], included in `timeline::tls_cache_bytes`.
pub(crate) fn cache_bytes() -> usize {
    CACHE.with_borrow(|c| {
        let tiles = c.tiles.capacity().saturating_mul(std::mem::size_of::<(String, TileSlot)>() + 8)
            + c.tiles.keys().fold(0usize, |a, k| a.saturating_add(k.capacity()));
        let blocks = c.blocks.capacity().saturating_mul(std::mem::size_of::<(String, BlockSlot)>() + 8)
            + c.blocks.keys().fold(0usize, |a, k| a.saturating_add(k.capacity()));
        tiles.saturating_add(blocks)
    })
}

/// Evicts and shrinks [`CACHE`] during timeline rest/maintenance sweeps.
pub(crate) fn rest_trim(full_rest: bool) {
    CACHE.with_borrow_mut(|c| {
        if full_rest {
            c.tiles.clear();
            c.tiles.shrink_to_fit();
            c.blocks.clear();
            c.blocks.shrink_to_fit();
        } else {
            c.tiles.shrink_to(MAX_TILE_SLOTS);
            c.blocks.shrink_to(MAX_BLOCK_SLOTS);
        }
    });
}

/// Binds a gallery block's outer `(bw, bh)` dimensions so live growth and placeholder->decoded
/// aspect changes glide smoothly on `SLIDE`, while pure column-width resizes snap immediately.
pub(crate) fn bind_block(
    gallery_key: &str,
    ready: &[bool],
    col_w: f32,
    bw: f32,
    bh: f32,
    animate: bool,
    block: El,
) -> El {
    let count = ready.len();
    let col_w = col_w.max(BASE);
    if !animate {
        CACHE.with_borrow_mut(|c| {
            if let Some(slot) = c.blocks.get_mut(gallery_key) {
                let prev = slot.count;
                for stale in count..prev {
                    c.tiles.remove(&format!("{gallery_key}:{stale}"));
                }
                slot.prev_count = Some(prev);
                slot.count = count;
                slot.col_w = col_w;
                slot.resized_only = false;
                slot.w.snap(bw);
                slot.h.snap(bh);
            }
        });
        return block.size(bw, bh);
    }
    let (w, h) = CACHE.with_borrow_mut(|c| {
        let tick = c.next_tick();
        let ready_changed = ready.iter().enumerate().any(|(idx, &r)| {
            c.tiles.get(&format!("{gallery_key}:{idx}")).is_some_and(|t| t.was_ready != r)
        });
        if let Some(slot) = c.blocks.get_mut(gallery_key) {
            let prev = slot.count;
            let resized_only = (slot.col_w - col_w).abs() > 1e-3 && count == prev && !ready_changed;
            slot.used = tick;
            slot.prev_count = Some(prev);
            slot.count = count;
            slot.col_w = col_w;
            slot.resized_only = resized_only;
            if resized_only {
                slot.w.snap(bw);
                slot.h.snap(bh);
            } else {
                slot.w.set(bw);
                slot.h.set(bh);
            }
            let pair = (slot.w.clone(), slot.h.clone());
            for stale in count..prev {
                c.tiles.remove(&format!("{gallery_key}:{stale}"));
            }
            return pair;
        }
        let slot = BlockSlot {
            w: Live::new(bw),
            h: Live::new(bh),
            count,
            prev_count: None,
            col_w,
            resized_only: false,
            used: tick,
        };
        let pair = (slot.w.clone(), slot.h.clone());
        c.blocks.insert(gallery_key.to_owned(), slot);
        evict_lru(&mut c.blocks, MAX_BLOCK_SLOTS, gallery_key, |v| v.used);
        pair
    });
    block.size(bw, bh).live_width(w.smooth_with(SLIDE)).live_height(h.smooth_with(SLIDE))
}

/// Binds tile `idx` in `gallery_key` (and its hairline rings / decoded pixel layer) to persistent
/// `Live` geometry and opacity tracks so `Loading -> Ready` and `1 -> N` appends glide in lockstep.
pub(crate) fn bind_tile(
    gallery_key: &str,
    idx: usize,
    target: Tile,
    img: Option<&Image>,
    borders: (rune::Color, Option<rune::Color>),
    animate: bool,
    mut tile: El,
) -> El {
    let [x, y, w, h] = target;
    let (border_c, hover_c) = borders;
    let slot_key = format!("{gallery_key}:{idx}");
    let ready = img.is_some();
    let ring = |name: &'static str, c: rune::Color, wl: Option<&Live<f32>>, hl: Option<&Live<f32>>| {
        let r = el()
            .key(name)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(RADIUS)
            .box_shadow(crate::palette::Pal::ring_in(c))
            .inert()
            .a11y_hidden();
        match (wl, hl) {
            (Some(wl), Some(hl)) => r.live_width(wl.smooth_with(SLIDE)).live_height(hl.smooth_with(SLIDE)),
            _ => r,
        }
    };
    let decorate = |e: El, wl: Option<&Live<f32>>, hl: Option<&Live<f32>>| match hover_c {
        Some(hc) => e
            .hover_group()
            .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
            .child(ring("border", border_c, wl, hl).group_opacity(1.0, 0.0))
            .child(ring("hover-border", hc, wl, hl).group_opacity(0.0, 1.0)),
        None => e.child(ring("border", border_c, wl, hl)),
    };
    if !animate {
        CACHE.with_borrow_mut(|c| {
            if let Some(s) = c.tiles.get_mut(&slot_key) {
                s.rect.snap(target);
                s.w.snap(w);
                s.h.snap(h);
                s.pix_op.snap(if ready { 1.0 } else { 0.0 });
                s.was_ready = ready;
            }
        });
        if let Some(img) = img {
            tile = tile.pixels_fit(img.pixels(), SurfaceFit::Fill);
        }
        return decorate(tile, None, None).size(w, h).absolute(x, y);
    }
    let (rect_live, w_live, h_live, pix_live, appended) = CACHE.with_borrow_mut(|c| {
        let tick = c.next_tick();
        let (prev_count, resized_only) = c
            .blocks
            .get(gallery_key)
            .map_or((None, false), |b| (b.prev_count, b.resized_only));
        if let Some(s) = c.tiles.get_mut(&slot_key) {
            s.used = tick;
            if resized_only {
                s.rect.snap(target);
                s.w.snap(w);
                s.h.snap(h);
            } else {
                s.rect.set(target);
                s.w.set(w);
                s.h.set(h);
            }
            if ready && !s.was_ready {
                s.pix_op.set(1.0);
                s.was_ready = true;
            } else if !ready && s.was_ready {
                s.pix_op.snap(0.0);
                s.was_ready = false;
            }
            return (s.rect.clone(), s.w.clone(), s.h.clone(), s.pix_op.clone(), false);
        }
        let appended = prev_count.is_some_and(|prev| idx >= prev);
        let s = TileSlot {
            rect: Live::new(target),
            w: Live::new(w),
            h: Live::new(h),
            pix_op: Live::new(if ready { 1.0 } else { 0.0 }),
            was_ready: ready,
            used: tick,
        };
        let out = (s.rect.clone(), s.w.clone(), s.h.clone(), s.pix_op.clone(), appended);
        c.tiles.insert(slot_key.clone(), s);
        evict_lru(&mut c.tiles, MAX_TILE_SLOTS, &slot_key, |v| v.used);
        out
    });
    if let Some(img) = img {
        let pix = el()
            .key("pixels")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(RADIUS)
            .pixels_fit(img.pixels(), SurfaceFit::Fill)
            .live_width(w_live.smooth_with(SLIDE))
            .live_height(h_live.smooth_with(SLIDE))
            .live_opacity(pix_live.smooth_with(Spring::new(0.18, 0.0)))
            .inert()
            .a11y_hidden();
        tile = tile.child(pix);
    }
    tile = decorate(tile, Some(&w_live), Some(&h_live));
    if appended {
        tile = tile.transition(Transition::opacity().springs(SpringPair::new(SLIDE, SLIDE)));
    }
    tile.clip_soft(0.0).size(w, h).absolute(x, y).live_rect(rect_live.smooth_with(SLIDE))
}

/// Tiles for images whose own sizes (points, already fit) are `sizes`, in a block `width` wide,
/// and the block's size.
pub fn tiles(sizes: &[(f32, f32)], width: f32) -> ((f32, f32), Vec<Tile>) {
    let aspect = |&(w, h): &(f32, f32)| (w / h.max(1.0)).clamp(0.4, 2.5);
    let aspects: Vec<f32> = sizes.iter().map(aspect).collect();
    let b = Block { width: width.max(BASE) };
    match sizes {
        [] => ((0.0, 0.0), Vec::new()),
        [(w, h)] => ((*w, *h), vec![[0.0, 0.0, *w, *h]]),
        [_, _, _] => b.hero(&aspects),
        _ => {
            let mut tiles = Vec::new();
            let mut y = 0.0;
            for (start, n) in rows(aspects.len()) {
                let h = b.justified(&aspects[start..start + n], y, &mut tiles);
                y += h + GAP;
            }
            ((b.width, y - GAP), tiles)
        }
    }
}

/// Row lengths for `n` images: completed 3-tile rows first, with trailing pair(s) at the bottom
/// so appending new images never scrambles already-completed upper rows and no row sits alone.
fn rows(n: usize) -> Vec<(usize, usize)> {
    let pairs = match n % 3 { _ if n <= 2 => 1, 0 => 0, 1 => 2, _ => 1 }.min(n / 2);
    let threes_end = n.saturating_sub(pairs * 2);
    let mut out = Vec::new();
    let mut at = 0;
    while at < threes_end {
        let take = (threes_end - at).min(3);
        out.push((at, take));
        at += take;
    }
    while at < n {
        let take = (n - at).min(2);
        out.push((at, take));
        at += take;
    }
    out
}

/// The block, never narrower than `BASE`.
struct Block {
    width: f32,
}

impl Block {
    /// A height drawn for `BASE`, at this width.
    fn h(&self, at_base: f32) -> f32 {
        (at_base * self.width / BASE).min(MAX_ROW)
    }

    /// One row the block's width, its tiles one height and as wide as their shapes ask, so a
    /// tile crops only when the row's height hits its floor or ceiling.
    fn justified(&self, aspects: &[f32], y: f32, out: &mut Vec<Tile>) -> f32 {
        let room = self.width - GAP * (aspects.len() - 1) as f32;
        let sum: f32 = aspects.iter().sum();
        let ceiling = self.h(if aspects.len() == 2 { 240.0 } else { 170.0 });
        let h = (room / sum).clamp(self.h(96.0), ceiling).round();
        let mut x = 0.0;
        for (i, a) in aspects.iter().enumerate() {
            let w = if i + 1 == aspects.len() { self.width - x } else { (room * a / sum).round() };
            out.push([x, y, w, h]);
            x += w + GAP;
        }
        h
    }

    /// Three: the first image large, the other two stacked beside it (a tall hero) or side by
    /// side under it (a wide one).
    fn hero(&self, a: &[f32]) -> ((f32, f32), Vec<Tile>) {
        let width = self.width;
        if a[0] < 1.0 {
            let h = self.h(280.0).round();
            let big = (h * a[0]).clamp(width * 0.5, width * 0.62).round();
            let (x, w, half) = (big + GAP, width - big - GAP, ((h - GAP) / 2.0).round());
            ((width, h), vec![[0.0, 0.0, big, h], [x, 0.0, w, half], [x, half + GAP, w, h - half - GAP]])
        } else {
            let top = (width / a[0]).clamp(self.h(150.0), self.h(220.0)).round();
            let mut tiles = vec![[0.0, 0.0, width, top]];
            let below = self.justified(&a[1..], top + GAP, &mut tiles);
            ((width, top + GAP + below), tiles)
        }
    }
}