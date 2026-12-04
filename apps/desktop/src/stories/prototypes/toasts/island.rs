//! Island: one pill. Its messages are rows on a strip behind a rounded window one row tall, the
//! newest at the foot: a new one pushes the strip up a row, the front one leaving lets it back
//! down, and the pill's width follows what it shows, a little ahead of the words. Under the
//! pointer the window opens upward over the same rows, so nothing is redrawn to list them.

use rune::{Anim, Curve, Easing, Edge, Effect, El, Spring, SpringPair, TextStyle, Transition, Tx, el, icon, row, text};

use super::LAB;
use super::model::{Event, Exit, Hand, Lab, Phase, Pointer, Toast, VISIBLE, W, pull};
use super::parts::{DESC, Place, TITLE, action, close, drag, fire};
use crate::App;
use crate::palette::{Elevate as _, Pal};

/// A row's height, and so the pill's.
const ROW: f32 = 36.0;
const COUNT: TextStyle = TextStyle::new(11.0, 530.0).lh(16.0);
/// The strip rolls on .45; the pill's shape leads it on .38.
const ROLL: Spring = Spring::new(0.45, 0.0);
const SHAPE: Spring = Spring::new(0.38, 0.0);
/// The pill in on .3, out on .25, by the edge it came from.
const ENTER: Spring = Spring::new(0.3, 0.0);
const EXIT: Spring = Spring::new(0.25, 0.0);

/// A row's words begin this far in, and end this far from the pill's edge when nothing follows.
const PAD: f32 = 14.0;
/// What follows the words in an open row: a gap, the close button, and its margin.
const CLOSE: f32 = 36.0;
/// And in the front row of a closed pill with more behind it: a gap and the count.
const COUNT_W: f32 = 29.5;
/// The action's width, as `button-v2` small draws "Undo".
const ACTION: f32 = 49.0;

/// The width of a row's words (tick, title, description, action): as last laid out, or about
/// what they come to.
fn said(t: &Toast) -> f32 {
    let letters = if t.confirmed() { t.spec.action.map_or(0, |a| a.1.len()) } else { t.spec.title.len() + t.spec.desc.map_or(0, |d| d.len() + 1) };
    let about = letters as f32 * 6.7 + if t.spec.tick { 24.0 } else { 0.0 } + if t.spec.action.is_some() { ACTION + 8.0 } else { 0.0 };
    rune::memo::layout_size(&format!("ti-said-{}", t.id)).map(|[w, _]| w).filter(|w| *w > 1.0).unwrap_or(about).min(W + 32.0)
}

/// A message's row: its tick, its words, its action, and at the end how many wait behind it or,
/// lying open, its close button.
fn line(lab: &Lab, t: &Toast, p: &Pal, front: bool, expanded: bool) -> El {
    // Everything in a row keeps its place in the pill as the pill changes shape.
    let held = |e: El| e.frame_motion(SHAPE);
    let id = t.id;
    let confirmed = t.confirmed();
    let title = match t.spec.action {
        Some((_, done)) if confirmed => done,
        _ => t.spec.title,
    };
    let tick = (t.spec.tick || confirmed)
        .then(|| el().key("ti-tick").size(16.0, 16.0).center().transition(Transition::blur_replace()).child(icon(&rune_theme_opencode::icons::CIRCLE_CHECK, 16.0).color(p.icon)));
    let words = text(title).key(if confirmed { "ti-done" } else { "ti-title" }).font(TITLE).color(p.text).transition(Transition::blur_replace());
    let desc = t.spec.desc.filter(|_| !confirmed).map(|d| text(d).key("ti-desc").font(DESC).color(p.muted));
    let button = t.spec.action.filter(|_| !confirmed).map(|(label, _)| action(lab, p, id, label));
    let waiting = lab.present().saturating_sub(1);
    let count = (front && !expanded && waiting > 0).then(|| {
        el().key("ti-count").h(18.0).min_w(18.0).px(5.0).radius(9.0).center().fill(p.hover).transition(Transition::opacity()).child(text(format!("+{waiting}")).font(COUNT).color(p.muted))
    });
    let x = expanded.then(|| close(lab, p, id).transition(Transition::opacity()));
    let said = row().key(format!("ti-said-{id}")).gap(8.0).center_y().children(tick.map(held)).child(held(words)).children(desc.map(held)).children(button.map(held));
    // The row is as wide as the pill: its words from the left edge, the rest at the right.
    row()
        .key(format!("ti-row-{id}"))
        .h(ROW)
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .frame_motion(SHAPE)
        .pl(PAD)
        .pr(if expanded { 8.0 } else { PAD })
        .gap(8.0)
        .center_y()
        .justify_between()
        .child(held(said))
        .children(count.map(held))
        .children(x.map(held))
}

/// The pill, its bottom-right corner `right` and `bottom` in from the frame's; and where each
/// row is, for the story's pointer.
pub(super) fn layer(lab: &Lab, p: &Pal, reduced: bool, right: f32, bottom: f32) -> (Option<El>, Vec<Place>) {
    if lab.toasts.is_empty() {
        return (None, Vec::new());
    }
    let present = lab.present();
    let front = lab.toasts.iter().rposition(Toast::present);
    // With nothing left to show, the pill itself goes and carries its rows as they are: still
    // open if the pointer had it open.
    let all_leaving = present == 0;
    let held = if all_leaving { lab.toasts.len() } else { present };
    let expanded = lab.expanded() || (all_leaving && lab.pointer == Pointer::Over && held > 1);
    let said: Vec<f32> = lab.toasts.iter().map(said).collect();
    let widest = lab.toasts.iter().zip(&said).filter(|(t, _)| all_leaving || t.present()).map(|(_, w)| *w).fold(0.0, f32::max);
    let w = PAD
        + if expanded {
            widest + CLOSE
        } else if let Some(i) = front {
            said[i] + PAD + if present > 1 { COUNT_W } else { 0.0 }
        } else {
            widest + PAD
        };
    let h = ROW * if expanded { held.clamp(1, VISIBLE) as f32 } else { 1.0 };

    let mut rows = Vec::with_capacity(lab.toasts.len());
    let mut places = Vec::with_capacity(lab.toasts.len());
    let mut k = 0usize;
    for (i, t) in lab.toasts.iter().enumerate().rev() {
        let is_front = Some(i) == front;
        let dy = -ROW * k as f32;
        let (mut y, mut opacity, mut scale, mut fade): (f32, f32, f32, Anim) = (dy, 1.0, 1.0, ROLL.into());
        if let (Phase::Leaving { .. }, false) = (t.phase, all_leaving) {
            if reduced {
                (opacity, fade) = (0.0, Curve::tween(0.18, Easing::EASE_OUT).into());
            } else if k == 0 {
                // The front message goes back down under the pill's foot.
                y += ROW;
            } else {
                // One taken from the open list closes where it is.
                (opacity, scale, fade) = (0.0, 0.96, Curve::tween(0.15, Easing::EASE_OUT).into());
            }
        }
        // Its action, from the pill's right edge: the last of its words, which start at the left.
        let action = -(w - PAD - said[i] + ACTION / 2.0);
        places.push(Place {
            id: t.id,
            front: is_front,
            top: dy - ROW,
            w,
            h: ROW,
            close: [-18.0, ROW / 2.0],
            action,
        });
        // A row arriving in a pill already showing rolls in from under its foot; the pill's
        // first row arrives with it.
        let arrive = if lab.toasts.len() > 1 { Transition::move_edge(Edge::Bottom) } else { Transition::identity() };
        rows.push(
            line(lab, t, p, is_front, expanded)
                .offset(0.0, y)
                .offset_motion(ROLL)
                .opacity(opacity)
                .opacity_motion(fade)
                .scale(scale)
                .scale_motion(ROLL)
                .transition(Transition { removal: Effect::IDENTITY, springs: SpringPair::new(ROLL, Spring::NONE), ..arrive }),
        );
        if t.present() || all_leaving {
            k += 1;
        }
    }
    rows.reverse();
    places.reverse();

    // The pill as a whole: under a hand, thrown, or sinking back through the foot.
    let dragged = lab.toasts.iter().find_map(|t| match t.phase {
        Phase::Present { hand: Hand::Dragging { dx, .. }, .. } => Some(dx),
        _ => None,
    });
    let last = lab.toasts.last().map(|t| t.phase);
    let (dx, dy, opacity, travel, fade): (f32, f32, f32, Anim, Anim) = match (dragged, last) {
        (Some(dx), _) => (pull(dx), 0.0, 1.0, Anim::INSTANT, EXIT.into()),
        (None, Some(Phase::Leaving { .. })) if all_leaving && reduced => (0.0, 0.0, 0.0, EXIT.into(), Curve::tween(0.18, Easing::EASE_OUT).into()),
        (None, Some(Phase::Leaving { how: Exit::Swiped { dx, secs }, .. })) if all_leaving => {
            (dx + W + 48.0, 0.0, 0.0, Curve::tween(secs, Easing::EASE_OUT).into(), Curve::tween(secs, Easing::EASE_IN).into())
        }
        (None, Some(Phase::Leaving { .. })) if all_leaving => (0.0, ROW + 16.0, 0.0, EXIT.into(), EXIT.into()),
        _ => (0.0, 0.0, 1.0, SHAPE.into(), EXIT.into()),
    };
    let grab = front.map(|i| lab.toasts[i].id);
    let window = el().key("ti-window").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).clip_rounded(ROW / 2.0).frame_motion(SHAPE).children(rows);
    let arrive = Transition::offset(0.0, ROW + 16.0).combined(Transition::opacity());
    let pill = el()
        .key("ti-pill")
        .role("region")
        .label_static("Notifications")
        .w(w)
        .h(h)
        .pin(None, None, Some(right), Some(bottom))
        .radius(ROW / 2.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .frame_motion(SHAPE)
        .offset(dx, dy)
        .offset_motion(travel)
        .opacity(opacity)
        .opacity_motion(fade)
        .transition(Transition { removal: Effect::IDENTITY, springs: SpringPair::new(ENTER, Spring::NONE), ..arrive })
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            if (s.kernel.slots.get(&LAB).pointer == Pointer::Over) != inside {
                fire(s, tx, Event::Hover(inside));
            }
        })
        .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| {
            if let Some(id) = grab {
                drag(s, id, d, tx);
            }
        })
        .child(window);
    (Some(pill), places)
}