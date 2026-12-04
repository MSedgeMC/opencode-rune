//! The card directions: Stack (Sonner's stack on springs), Shelf (in from the side, depth by
//! focus) and Column (every toast open, pushed up from the foot, with its time left).
//!
//! Each toast is placed from the stack's foot by where it rests at its depth, and a leaving one
//! by where it goes from there. Everything moves on zero-bounce springs, so a burst of toasts or
//! a change of mind retargets from where each card is.

use rune::{Anim, Curve, Easing, Edge, Effect, El, LoopSpec, Spring, SpringPair, Transition, Tx, col, el, icon, row, text};

use super::LAB;
use super::model::{Direction, Event, Exit, Face, Hand, Lab, Phase, Pointer, Timer, Toast, VISIBLE, W, pull};
use super::parts::{DESC, Place, TITLE, action, close, drag, fire};
use crate::App;
use crate::palette::{Elevate as _, Pal, over};

/// How a direction moves and how its stack is spaced.
#[derive(Clone, Copy)]
struct Feel {
    enter: Spring,
    /// Cards re-flowing: the stack pushed along, expanding, closing a gap.
    flow: Spring,
    exit: Spring,
    /// Points between two toasts lying open.
    gap: f32,
    /// Points each toast behind the front one shows above it, collapsed.
    peek: f32,
    /// How much smaller each step behind draws.
    shrink: f32,
}

fn feel(dir: Direction) -> Feel {
    match dir {
        // Sonner: 400 ms for everything, 14 px apart, 5% a step. Springs of its length, the
        // exit a fifth shorter; the app's own 12 pt gap.
        Direction::Stack => Feel { enter: Spring::new(0.4, 0.0), flow: Spring::new(0.4, 0.0), exit: Spring::new(0.32, 0.0), gap: 12.0, peek: 12.0, shrink: 0.05 },
        // Calmer and longer, closer together.
        Direction::Shelf => Feel { enter: Spring::new(0.55, 0.0), flow: Spring::new(0.5, 0.0), exit: Spring::new(0.42, 0.0), gap: 10.0, peek: 9.0, shrink: 0.04 },
        // A toast in on .3, out on .25, the rest pushed along on .4.
        _ => Feel { enter: Spring::new(0.3, 0.0), flow: Spring::new(0.4, 0.0), exit: Spring::new(0.25, 0.0), gap: 8.0, peek: 0.0, shrink: 0.0 },
    }
}

/// A toast's contents fade as it goes behind the front one or comes out.
const CONTENT_FADE: Curve = Curve::tween(0.22, Easing::EASE_OUT);
/// Reduced motion: no travel, a short fade.
const PLAIN_FADE: Curve = Curve::tween(0.18, Easing::EASE_OUT);

/// Where a card is drawn, from its place at the stack's foot.
#[derive(Clone, Copy)]
struct Pose {
    dx: f32,
    dy: f32,
    scale: f32,
    opacity: f32,
    blur: f32,
    /// How far its surface falls back toward the ground behind it (0 to 1).
    shade: f32,
    content: f32,
    /// Its height while it stands behind the front toast: the front one's.
    h: Option<f32>,
    travel: Anim,
    fade: Anim,
}

/// A toast's own height: its contents', as last laid out, or what its lines come to.
fn height(t: &Toast) -> f32 {
    let lines = match (t.one_line(), t.spec.action.is_some()) {
        (true, true) => 40.0,
        (true, false) => 44.0,
        (false, _) => 68.0,
    };
    rune::memo::layout_size(&format!("td-body-{}", t.id)).map(|[_, h]| h).filter(|h| *h > 1.0).unwrap_or(lines)
}

fn poses(lab: &Lab, heights: &[f32], reduced: bool) -> (Vec<Pose>, Vec<Place>) {
    let f = feel(lab.dir);
    let expanded = lab.expanded();
    let hovered = lab.pointer == Pointer::Over;
    let front = lab.toasts.iter().rposition(Toast::present);
    let front_h = front.map_or(0.0, |i| heights[i]);
    let oldest = lab.toasts.iter().position(Toast::present);
    let (mut k, mut lift) = (0usize, 0.0f32);
    let mut out = Vec::with_capacity(lab.toasts.len());
    let mut places = Vec::with_capacity(lab.toasts.len());
    for (i, t) in lab.toasts.iter().enumerate().rev() {
        let own = heights[i];
        let step = k.min(VISIBLE - 1) as f32;
        let mut pose = Pose { dx: 0.0, dy: 0.0, scale: 1.0, opacity: 1.0, blur: 0.0, shade: 0.0, content: 1.0, h: None, travel: f.flow.into(), fade: f.flow.into() };
        // Where it rests at this depth.
        if expanded {
            pose.dy = -lift;
        } else if k > 0 {
            pose.dy = -f.peek * step;
            pose.scale = 1.0 - f.shrink * step;
            pose.content = 0.0;
            pose.h = Some(front_h);
            if lab.dir == Direction::Shelf {
                // Out of focus: softer and further into the ground, a step at a time.
                pose.blur = 1.1 * step;
                pose.shade = 0.16 * step;
            }
        }
        if lab.dir == Direction::Column && !hovered {
            // The newest reads first; the rest stay readable, a step quieter each.
            pose.content = [1.0, 0.66, 0.46][k.min(2)];
        }
        if k >= VISIBLE {
            pose.opacity = 0.0;
        }
        places.push(Place {
            id: t.id,
            front: Some(i) == front,
            top: pose.dy - pose.h.unwrap_or(own),
            w: W,
            h: pose.h.unwrap_or(own),
            close: if t.one_line() && t.spec.action.is_some() { [-18.0, 20.0] } else { [-22.0, 22.0] },
            action: -61.0,
        });
        match t.phase {
            Phase::Present { hand: Hand::Dragging { dx, .. }, .. } => {
                // The hand's own motion: 1:1, on the next frame.
                pose.dx = pull(dx);
                pose.travel = Anim::INSTANT;
            }
            Phase::Present { .. } => {}
            Phase::Leaving { how, .. } => {
                pose.opacity = 0.0;
                pose.fade = if reduced { PLAIN_FADE.into() } else { f.exit.into() };
                pose.travel = f.exit.into();
                let last = oldest.is_none_or(|o| i < o);
                match (how, lab.dir) {
                    _ if reduced => {}
                    // A throw carries on the way it was going, at the hand's speed.
                    (Exit::Swiped { dx, secs }, _) => {
                        pose.dx = dx + W + 48.0;
                        pose.travel = Curve::tween(secs, Easing::EASE_OUT).into();
                        pose.fade = Curve::tween(secs, Easing::EASE_IN).into();
                    }
                    // Back out through the edge it came in by.
                    (_, Direction::Shelf) => {
                        pose.dx = W + 48.0;
                        pose.fade = Curve::tween(f.exit.duration, Easing::EASE_IN).into();
                    }
                    // Sonner: the front one drops its own height, as one lying open does from
                    // where it lay; one behind a collapsed stack dips 40% and is gone.
                    (_, Direction::Stack) => pose.dy += if k == 0 || expanded { own } else { 0.4 * front_h },
                    // A column moves one way, up: the newest goes back down through the foot,
                    // the oldest carries on up, and one between them closes where it is as its
                    // neighbours meet over it.
                    _ if k == 0 => pose.dy += own,
                    _ if last => {
                        pose.dy -= 14.0;
                        pose.scale = 0.97;
                    }
                    _ => {
                        pose.scale = 0.96;
                        pose.fade = Curve::tween(0.15, Easing::EASE_OUT).into();
                    }
                }
            }
        }
        if t.present() {
            k += 1;
            lift += own + f.gap;
        }
        out.push(pose);
    }
    out.reverse();
    places.reverse();
    (out, places)
}

/// How a card arrives: from the foot by its own height, fading in; a shelf's from past the
/// window's right edge, whole. Its leaving is the stack's to place, so no exit plays here.
fn enter(dir: Direction, f: &Feel) -> Transition {
    let from = match dir {
        Direction::Shelf => Transition::move_edge(Edge::Trailing).combined(Transition::offset(48.0, 0.0)),
        _ => Transition::move_edge(Edge::Bottom).combined(Transition::opacity()),
    };
    // Whole by the time it's halfway in, so it never reads through the card it covers.
    let insertion = Effect { opacity_window: (0.0, 0.5), ..from.insertion };
    Transition { insertion, removal: Effect::IDENTITY, springs: SpringPair::new(f.enter, Spring::NONE), ..from }
}

/// Words that change in place soften across: a short blur, a fade, a little scale.
fn swap() -> Transition {
    Transition::blur_replace()
}

/// The time a toast has left, as a 2 pt line along its foot that empties to the left and holds
/// still while the stack is held.
fn time_left(t: &Toast, p: &Pal, held: bool) -> Option<El> {
    let Phase::Present { timer, face, .. } = t.phase else { return None };
    let total = match timer {
        Timer::Running { total, .. } | Timer::Paused { total, .. } => total,
        Timer::Forever => return None,
    };
    let line = el()
        .key(if face == Face::Confirmed { "td-time-done" } else { "td-time" })
        .w_full()
        .h(2.0)
        .radius(1.0)
        .fill(p.text.alpha(0.26))
        .looping(LoopSpec::slide(total, [0.0, 0.0], [-1.0, 0.0]).easing(Easing::LINEAR))
        .loop_times(1);
    Some(el().key("td-time-track").pin(Some(8.0), None, Some(8.0), Some(0.0)).h(2.0).clip_soft(0.0).time_scale(if held { 0.0 } else { 1.0 }).child(line))
}

/// The card's contents (`.toast-v2`): 12 in, the words and the close button 12 apart; a title
/// with one action is a single 40 pt line, the action beside the words.
fn body(lab: &Lab, t: &Toast, p: &Pal, content: f32) -> El {
    let id = t.id;
    let confirmed = t.confirmed();
    let title = match t.spec.action {
        Some((_, done)) if confirmed => done,
        _ => t.spec.title,
    };
    let tick = (t.spec.tick || confirmed).then(|| {
        el().key("td-tick").w(16.0).h(20.0).center().transition(swap()).child(icon(&rune_theme_opencode::icons::CIRCLE_CHECK, 16.0).color(p.icon))
    });
    let words = text(title).key(if confirmed { "td-done" } else { "td-title" }).font(TITLE).color(p.text).truncate().transition(swap());
    let button = t.spec.action.filter(|_| !confirmed).map(|(label, _)| action(lab, p, id, label));
    let head = if t.one_line() && t.spec.action.is_some() {
        row()
            .w_full()
            .min_h(40.0)
            .center_y()
            .gap(8.0)
            .py(8.0)
            .pl(14.0)
            .pr(8.0)
            .children(tick.map(|tick| tick.mr(4.0)))
            .child(words.grow(1.0).shrink().min_w(0.0))
            .children(button)
            .child(close(lab, p, id))
    } else {
        let desc = t.spec.desc.map(|d| text(d).key("td-desc").font(DESC).color(p.muted).truncate().w_full());
        row()
            .w_full()
            .gap(12.0)
            .padding(12.0)
            .children(tick)
            .child(col().key("td-words").grow(1.0).shrink().min_w(0.0).gap(4.0).child(words.w_full()).children(desc))
            .child(close(lab, p, id))
    };
    head.key(format!("td-body-{id}")).opacity(content).opacity_motion(CONTENT_FADE)
}

/// The stack, its foot `bottom` up from the frame's and `right` in; and where each toast is,
/// for the story's pointer.
pub(super) fn layer(lab: &Lab, p: &Pal, reduced: bool, right: f32, bottom: f32) -> (Option<El>, Vec<Place>) {
    let f = feel(lab.dir);
    let heights: Vec<f32> = lab.toasts.iter().map(height).collect();
    let (poses, places) = poses(lab, &heights, reduced);
    let held = lab.held();
    let mut reach = 0.0f32;
    // The cards hang from a foot that never changes size, so the stack's own box (what the
    // pointer is over) can grow and shrink without moving them.
    let mut foot = el().key("td-foot").size(W, 0.0).pin(None, None, Some(0.0), Some(0.0)).frame_motion(Anim::INSTANT);
    for (i, (t, pose)) in lab.toasts.iter().zip(&poses).enumerate() {
        let id = t.id;
        if t.present() && pose.opacity > 0.0 {
            reach = reach.max(-pose.dy + pose.h.unwrap_or(heights[i]));
        }
        let mut card = col()
            .key(format!("td-{id}"))
            .role("group")
            .label_static(t.spec.title)
            .w(W)
            .pin(None, None, Some(0.0), Some(0.0))
            .paint_order(i as i16)
            .radius(8.0)
            .fill(over(p.layer1, p.bg_deep, pose.shade))
            .elevate(p.floating)
            // Its height behind the front toast and its shade move with the stack.
            .motion(f.flow)
            .child(body(lab, t, p, pose.content))
            .children((lab.dir == Direction::Column).then(|| time_left(t, p, held)).flatten());
        if let Some(h) = pose.h {
            card = card.h(h).clip_soft(0.0);
        }
        foot = foot.child(
            card.offset(pose.dx, pose.dy)
                .offset_motion(pose.travel)
                .origin(0.5, 0.0)
                .scale(pose.scale)
                .scale_motion(f.flow)
                .opacity(pose.opacity)
                .opacity_motion(pose.fade)
                .blur(pose.blur)
                .blur_motion(f.flow)
                .transition(enter(lab.dir, &f))
                .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| drag(s, id, d, tx)),
        );
    }
    let stack = el()
        .key("td-stack")
        .role("region")
        .label_static("Notifications")
        .size(W, reach.max(1.0))
        .pin(None, None, Some(right), Some(bottom))
        .frame_motion(Anim::INSTANT)
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            if (s.kernel.slots.get(&LAB).pointer == Pointer::Over) != inside {
                fire(s, tx, Event::Hover(inside));
            }
        })
        .child(foot);
    (Some(stack), places)
}