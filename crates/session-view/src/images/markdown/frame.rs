//! Fixed-stage inline Markdown image framing: zero layout shift from initial placeholder through
//! retry/broken state to decoded picture, quiet click-to-retry affordance, and independent lightbox
//! launch (`packages/session-ui/src/components/image-preview.tsx`, `tool-result-images.tsx`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rune::{Color, El, Image, col, el, text};

use super::MdMedia;
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::images::{Dragged, OUTLINE_PHOTO, SMALL, bento, draggable, menu, viewer};
use crate::palette::Pal;

/// Reserved vertical stage height (logical points) for every fetchable inline Markdown image so
/// loading, broken/retry, and decoded arrival keep identical row geometry with zero layout shift.
pub const MD_STAGE_H: f32 = 240.0;

pub(super) enum MdInlineState {
    Unreadable,
    Loading,
    Broken,
    Ready {
        image: Image,
        size: Option<[u32; 2]>,
        live: Option<Arc<()>>,
    },
}

fn stage_ring(name: &'static str, color: Color) -> El {
    el().key(name)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(bento::RADIUS)
        .box_shadow(Pal::ring_in(color))
        .inert()
        .a11y_hidden()
}

fn bordered_stage(p: &Pal, e: El, interactive: bool) -> El {
    if interactive {
        e.hover_group()
            .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
            .child(stage_ring("border", p.border).group_opacity(1.0, 0.0))
            .child(stage_ring("hover-border", p.q.border_strong).group_opacity(0.0, 1.0))
    } else {
        e.child(stage_ring("border", p.border))
    }
}

/// Fitted maximum width inside [`MD_STAGE_H`] that preserves `nw:nh` without upscaling small images.
fn fitted_max_width(dims: Option<[u32; 2]>) -> Option<f32> {
    let [nw, nh] = dims?;
    if nw == 0 || nh == 0 {
        return None;
    }
    let scale = (MD_STAGE_H / (nh as f32)).min(1.0);
    Some(((nw as f32) * scale).max(1.0))
}

/// `md` showing its images and link favicons from `m`, an image opening the viewer on a press
/// as Desktop's markdown images do (`image-preview.tsx`): a button named by its alt text that
/// flies into the viewer and back. Unreadable local images keep their inline alt text without
/// appending an error line below the reply (`markdown-image.ts:81-86`).
pub fn markdown_pictures<S: TimelineHost>(p: &Pal, md: rune_kit::Markdown, m: MdMedia) -> rune_kit::Markdown {
    let pal = *p;
    let (images, favicons) = (m.clone(), m.store.clone());
    let seen = RefCell::new(HashMap::<String, usize>::new());
    md.missing_image(rune_kit::MissingImage::AltText)
        .images(move |src| images.store.inline_picture(images.directory.as_deref(), src))
        .link_favicon(move |url| favicons.favicon(url))
        .image_frame(move |_, f| {
            let place = format!("{}:{}:{}", m.scope.as_deref().or(m.message.as_deref()).unwrap_or(""), f.src, f.alt);
            let nth = {
                let mut seen = seen.borrow_mut();
                let n = seen.entry(place.clone()).or_insert(0);
                *n += 1;
                *n - 1
            };
            let id = format!("md-image:{place}:{nth}");
            let dir = m.directory.as_deref().map(str::to_owned);
            let src = f.src.to_owned();
            let name = if f.alt.is_empty() {
                opencode_i18n::t!("ui.imagePreview.alt").to_owned()
            } else {
                f.alt.to_owned()
            };

            match m.store.inline_state(dir.as_deref(), &src) {
                MdInlineState::Ready { image, size, live } => {
                    let dims = size.or_else(|| image.size());
                    let max_w = fitted_max_width(dims);
                    // Keep the `.pixels(..)` node a pure leaf so Rune's `Picture::Measured`
                    // computes its aspect-locked height under `w_full().max_w(..)`.
                    let mut pixels = el()
                        .key("pixels")
                        .w_full()
                        .pixels(image.pixels())
                        .radius(bento::RADIUS)
                        .inert()
                        .a11y_hidden();
                    let mut card = col().w_full().radius(bento::RADIUS);
                    if let Some(w) = max_w {
                        pixels = pixels.max_w(w);
                        card = card.max_w(w);
                    }
                    let stage = col().w_full().h(MD_STAGE_H).center();
                    if m.viewing.as_deref() == Some(id.as_str()) {
                        return stage.child(card.key(viewer::HELD).opacity(0.0).child(pixels));
                    }
                    let card = card.child(pixels.matched(id.clone()).token_motion(m.flight));
                    let picture = bordered_stage(&pal, card, true);
                    let dragged = Dragged::Markdown { directory: dir.clone(), src: src.clone() };
                    let picture = menu::on_image::<S>(
                        draggable::<S>(picture, dragged.clone()),
                        dragged.clone(),
                        m.message.as_deref(),
                    );
                    let fallback = image.clone();
                    // `markdown.css:604` (`img { cursor: zoom-in }`).
                    stage.child(
                        picture
                            .key("img")
                            .role("button")
                            .label(name.clone())
                            .focusable(true)
                            .focus_default(&pal)
                            .cursor(rune::Cursor::ZoomIn)
                            .on_press_tx(move |s: &mut S, tx: &mut rune::Tx| {
                                let _ = &live;
                                let strip = viewer::reply_strip(s, &id);
                                let md = &s.media_store().markdown;
                                let load = md.open_full_load(dir.as_deref(), &src);
                                let natural = md.natural_size(dir.as_deref(), &src);
                                viewer::open(
                                    s,
                                    viewer::Viewing {
                                        id: id.clone(),
                                        name: name.clone(),
                                        resolution: viewer::Resolution::from_load(load, Some(fallback.clone())),
                                        natural,
                                        dragged: dragged.clone(),
                                        strip,
                                    },
                                    tx,
                                );
                            }),
                    )
                }
                MdInlineState::Loading => {
                    let loading_label = opencode_i18n::t!(
                        "ui.fileMedia.state.loading",
                        kind = opencode_i18n::t!("ui.fileMedia.kind.image"),
                    );
                    bordered_stage(
                        &pal,
                        el().key("img-loading")
                            .w_full()
                            .h(MD_STAGE_H)
                            .radius(bento::RADIUS)
                            .fill(pal.layer2)
                            .role("img")
                            .label(loading_label),
                        false,
                    )
                }
                MdInlineState::Broken => {
                    let err_label = opencode_i18n::t!(
                        "ui.fileMedia.state.error",
                        kind = opencode_i18n::t!("ui.fileMedia.kind.image"),
                    );
                    let retry_word = opencode_i18n::t!("common.retry");
                    let caption = if f.alt.is_empty() { err_label.clone() } else { f.alt.to_owned() };
                    let a11y_label = format!("{err_label} {retry_word}");
                    let content = col()
                        .gap(6.0)
                        .items_center()
                        .max_w(420.0)
                        .px(16.0)
                        .inert()
                        .a11y_hidden()
                        .child(rune::icon(&OUTLINE_PHOTO, 20.0).color(pal.icon_faint))
                        .child(text(caption).font(SMALL).color(pal.muted).truncate().max_w(380.0))
                        .child(text(retry_word).font(SMALL).color(pal.faint));
                    // `[data-slot="tool-result-image"][data-retry] { cursor: pointer }` (`message-part.css:821`).
                    let tile = bordered_stage(
                        &pal,
                        el().key("img-failed")
                            .w_full()
                            .h(MD_STAGE_H)
                            .radius(bento::RADIUS)
                            .fill(pal.layer2)
                            .center()
                            .child(content),
                        true,
                    )
                    .role("button")
                    .label(a11y_label)
                    .focusable(true)
                    .focus_default(&pal)
                    .cursor(rune::Cursor::Pointer)
                    .on_press_tx(move |s: &mut S, tx: &mut rune::Tx| {
                        tx.instant();
                        if s.media_store().markdown.retry_image(dir.as_deref(), &src) {
                            let _ = s.media_store_mut();
                        }
                    });
                    match m.message.as_deref() {
                        Some(msg) => menu::on_message::<S>(tile, "", msg),
                        None => tile,
                    }
                }
                MdInlineState::Unreadable => el().w_full().h(0.0),
            }
        })
}