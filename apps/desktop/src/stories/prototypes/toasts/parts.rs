//! What the directions' views share: type, the close and action buttons, the story's own
//! pointer, and the one way an event reaches the stack.

use rune::{Anim, Color, Drag, El, Icon, Phase as DragPhase, Spring, TextStyle, Transition, Tx, el, icon, row, text};

use super::LAB;
use super::model::{Cursor, Event, Lab, Spot, W};
use crate::App;
use crate::palette::{Elevate as _, Pal};

pub(super) const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
pub(super) const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// A press answers on a short spring with a little life in it.
const PRESS: Spring = Spring::new(0.2, 0.1);
/// The pointer crosses to its next place as a hand does: unhurried, no overshoot.
const GLIDE: Spring = Spring::new(0.5, 0.0);

/// Sonner's close glyph, as `opencode_ui::toast` draws it.
static CLOSE: Icon = Icon {
    name: "toast-lab-close",
    view: 24.0,
    body: r#"<path d="M18 6L6 18M6 6L18 18" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// The story's pointer: an arrow with its tip at (5, 3) of 24.
static ARROW: Icon = Icon {
    name: "toast-lab-arrow",
    view: 24.0,
    body: r##"<path d="M5 3L5 19.5L9.4 15.6L12.3 21.9L14.9 20.7L12.1 14.6L18 14.6Z" fill="#ffffff" stroke="#111111" stroke-width="1.3" stroke-linejoin="round"/>"##,
};

/// Where a toast is drawn, from the stack's bottom-right corner (x leftward is negative, y up
/// is negative), for the pointer to find its parts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Place {
    pub id: u64,
    pub front: bool,
    pub top: f32,
    pub w: f32,
    pub h: f32,
    /// Its close button's centre, from its right edge and its top.
    pub close: [f32; 2],
    /// Its action's centre, from its right edge.
    pub action: f32,
}

/// Steps the stack with `event`, in a commit that moves, and wakes for its next timer.
pub(super) fn fire(s: &mut App, tx: &mut Tx, event: Event) -> Option<u64> {
    let now = tx.clock();
    // A toast is shown by polls and server events as often as by a press: it moves either way.
    tx.animated();
    let lab = s.kernel.slots.get_mut(&LAB);
    let shown = lab.step(event, now);
    if let Some(due) = lab.next_due() {
        tx.wake_at(due);
    }
    shown
}

/// A drag on a toast: it follows the hand, and the release decides.
pub(super) fn drag(s: &mut App, id: u64, d: &mut Drag, tx: &mut Tx) {
    match d.phase {
        DragPhase::Down => fire(s, tx, Event::Grab(id)),
        DragPhase::Move => fire(s, tx, Event::Drag(id, d.dx)),
        DragPhase::Up => {
            if d.cancelled() {
                fire(s, tx, Event::Drag(id, 0.0));
            }
            fire(s, tx, Event::Release(id))
        }
    };
}

pub(super) fn close(lab: &Lab, p: &Pal, id: u64) -> El {
    let pressed = lab.cursor == Cursor::Pressing(Spot::Close(id));
    row()
        .key("td-close")
        .role("button")
        .label_static("Dismiss")
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .fill(if pressed { p.pressed } else { Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            fire(s, tx, Event::Dismiss(id));
        })
        .child(icon(&CLOSE, 16.0).color(p.icon_muted))
}

/// `button-v2` neutral at size small, as the toast's own action is.
pub(super) fn action(lab: &Lab, p: &Pal, id: u64, label: &'static str) -> El {
    let pressed = lab.cursor == Cursor::Pressing(Spot::Action(id));
    let fill = if p.dark && p.theme == 0 { Color::WHITE.alpha(0.06) } else { p.q.neutral };
    row()
        .key("td-action")
        .role("button")
        .label_static(label)
        .h(24.0)
        .px(9.0)
        .radius(4.0)
        .center()
        .fill(if pressed { p.pressed } else { fill })
        .elevate(opencode_ui::toast::neutral_lift(p))
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_scale(0.97)
        // The story's pointer presses it as a hand does.
        .scale(if pressed { 0.97 } else { 1.0 })
        .scale_motion(PRESS)
        .transition(Transition::opacity())
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            fire(s, tx, Event::Act(id));
        })
        .child(text(label).font(TITLE).color(p.text))
}

/// The story's pointer, at the place the script names, over a stack whose bottom-right corner
/// is `right` and `bottom` in from the frame's.
pub(super) fn pointer(lab: &Lab, places: &[Place], right: f32, bottom: f32) -> El {
    let (spot, down, pulled) = match lab.cursor {
        Cursor::At(spot) => (spot, false, None),
        Cursor::Pressing(spot) => (spot, true, None),
        Cursor::Pulling { id, dx } => (Spot::Body(id), true, Some(dx)),
        Cursor::LetGo { id, dx } => (Spot::Body(id), false, Some(dx)),
    };
    let rest = [-(W + 72.0), 44.0];
    let find = |id: u64| places.iter().find(|pl| pl.id == id);
    let at = match spot {
        Spot::Rest => rest,
        Spot::Stack => places.iter().find(|pl| pl.front).map_or(rest, |pl| [-pl.w * 0.42, pl.top + pl.h * 0.62]),
        Spot::Close(id) => find(id).map_or(rest, |pl| [pl.close[0], pl.top + pl.close[1]]),
        Spot::Body(id) => find(id).map_or(rest, |pl| [-pl.w * 0.6 + pulled.unwrap_or(0.0), pl.top + pl.h * 0.5]),
        Spot::Action(id) => find(id).map_or(rest, |pl| [pl.action, pl.top + pl.h * 0.5]),
    };
    let travel: Anim = if pulled.is_some() { Anim::INSTANT } else { GLIDE.into() };
    el().key("td-hand").size(0.0, 0.0).pin(None, None, Some(right), Some(bottom)).raise().child(
        icon(&ARROW, 22.0)
            .key("td-arrow")
            .absolute(-4.6, -2.75)
            .offset(at[0], at[1])
            .offset_motion(travel)
            .origin(0.2, 0.12)
            .scale(if down { 0.86 } else { 1.0 })
            .scale_motion(PRESS),
    )
}