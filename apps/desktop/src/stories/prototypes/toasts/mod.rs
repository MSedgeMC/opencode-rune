//! `Toasts/Directions`: four ways the app's toasts could move, and today's for comparison, as
//! variants that play one script: one toast; three in a row; the pointer over the stack; the
//! middle one dismissed; one thrown away; and "3 sessions archived" with its Undo pressed.
//!
//! - **Current**: `opencode_ui::toast` as it is, on the app's own stack.
//! - **Stack**: Sonner's stack on springs. In from the foot, the rest scaled back behind the
//!   front one, open under the pointer.
//! - **Shelf**: calmer. In from the window's right edge and out by it, the ones behind out of
//!   focus until the pointer brings them forward.
//! - **Island**: one pill whose words roll and whose width follows them; open, it lists.
//! - **Column**: every toast open, pushed up from the foot, each with the time it has left.
//!
//! The directions share one machine ([`model`]); a direction only draws its states. The
//! pointer in the clips is the story's own, moved by the script, so a capture shows the hand.

mod cards;
mod island;
pub mod model;
mod parts;

use rune::{El, Play, Tx, col, el, row, text};

use self::model::{Cursor, Direction, Event, Lab, Spec, Spot, W};
use self::parts::{DESC, Place, TITLE, fire, pointer};
use crate::App;
use crate::palette::Pal;
use crate::status_toast::{DesktopToastAction, Entry, ToastAction, ToastHost as _};
use crate::stories::{Story, Trigger, replay};

pub static LAB: opencode_kernel::Slot<Lab> = opencode_kernel::Slot::new();

const VARIANTS: &[(&str, usize)] = &[("Current", 0), ("Stack", 1), ("Shelf", 2), ("Island", 3), ("Column", 4)];

const COPIED: Spec = Spec { title: "Copied session link", desc: None, tick: true, action: None };
const EXPORT: Spec = Spec { title: "Export saved", desc: Some("~/Desktop/reconnect-jitter.md"), tick: false, action: None };
const MODEL: Spec = Spec { title: "Model set to Fable 5.2", desc: None, tick: false, action: None };
const WORKTREE: Spec = Spec { title: "Worktree created", desc: Some("toast-motion from origin/dev"), tick: true, action: None };
const ARCHIVED: Spec = Spec { title: "3 sessions archived", desc: None, tick: false, action: Some(("Undo", "3 sessions restored")) };

const KEYS: &[Trigger] = &[
    replay(play),
    Trigger { key: 's', label: "Show a toast", run: |s, tx| another(s, tx) },
    Trigger { key: 'a', label: "Show one with Undo", run: |s, tx| show(s, tx, ARCHIVED, 6.0) },
    Trigger { key: 'd', label: "Dismiss the front one", run: |s, tx| dismiss_front(s, tx) },
];

fn lab(s: &mut App) -> &mut Lab {
    s.kernel.slots.get_mut(&LAB)
}

fn current(s: &App) -> bool {
    s.kernel.slots.get(&LAB).dir == Direction::Current
}

/// The story owns the toasts on its stage: the app's toast overlay stays out of its way.
pub fn on_stage(s: &App) -> bool {
    s.kernel.slots.get(&LAB).on_stage
}

/// Closes toasts whose time ran out and unmounts those that have left; wakes for the next.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let Some(due) = s.kernel.slots.get(&LAB).next_due() else { return false };
    if now + 1e-3 < due {
        tx.wake_at(due);
        return false;
    }
    fire(s, tx, Event::Tick);
    true
}

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    crate::stories::watch(s, stage);
    lab(s).on_stage = true;
}

// The script.

/// Shows `spec` for `secs`, on the app's stack when the story plays Current.
fn show(s: &mut App, tx: &mut Tx, spec: Spec, secs: f64) {
    let id = if current(s) {
        let mut entry = Entry::new(spec.title, spec.desc.map(str::to_owned), false);
        entry.icon = spec.tick.then_some(&rune_theme_opencode::icons::CIRCLE_CHECK);
        entry.action = spec.action.map(|_| ToastAction::Custom(DesktopToastAction::Undo));
        // As a press shows one: the commit moves.
        tx.animated();
        Some(crate::status_toast::show(s, entry, Some(secs)))
    } else {
        fire(s, tx, Event::Show { spec, secs: Some(secs) })
    };
    lab(s).ids.extend(id);
}

/// The id of the script's `nth` toast.
fn nth(s: &App, nth: usize) -> Option<u64> {
    s.kernel.slots.get(&LAB).ids.get(nth).copied()
}

fn beat(s: &mut App, words: &'static str) {
    lab(s).beat = words;
}

fn hand(s: &mut App, tx: &mut Tx, cursor: Cursor) {
    tx.animated();
    lab(s).cursor = cursor;
}

fn hover(s: &mut App, tx: &mut Tx, inside: bool) {
    if current(s) {
        tx.animated();
        opencode_ui::toast::hover(s, inside, tx);
    } else {
        fire(s, tx, Event::Hover(inside));
    }
}

/// The pointer presses toast `n`'s close button, as a hand would: down, then up.
fn press_close(tx: &mut Play<App>, at: f64, n: usize) {
    tx.after(at, move |s, tx| {
        if let Some(id) = nth(s, n) {
            hand(s, tx, Cursor::Pressing(Spot::Close(id)));
        }
    });
    tx.after(at + 0.12, move |s, tx| {
        let Some(id) = nth(s, n) else { return };
        hand(s, tx, Cursor::At(Spot::Close(id)));
        if current(s) {
            // Today's close button: `tx.instant()`, then the toast is gone.
            tx.instant();
            crate::status_toast::dismiss_id(s, id);
        } else {
            fire(s, tx, Event::Dismiss(id));
        }
    });
}

/// The pointer presses toast `n` and throws it right: 96 pt in 200 ms, still speeding up as it
/// lets go (960 pt/s), sampled 240 times a second so a slowed capture has every frame.
fn throw(tx: &mut Play<App>, at: f64, n: usize) {
    const STEPS: usize = 48;
    const SECS: f64 = 0.2;
    const REACH: f32 = 96.0;
    tx.after(at, move |s, tx| {
        let Some(id) = nth(s, n) else { return };
        hand(s, tx, Cursor::Pulling { id, dx: 0.0 });
        if !current(s) {
            fire(s, tx, Event::Grab(id));
        }
    });
    for i in 1..=STEPS {
        let u = i as f32 / STEPS as f32;
        tx.after(at + SECS * f64::from(u), move |s, tx| {
            let Some(id) = nth(s, n) else { return };
            let dx = REACH * u * u;
            hand(s, tx, Cursor::Pulling { id, dx });
            if !current(s) {
                fire(s, tx, Event::Drag(id, dx));
            }
        });
    }
    tx.after(at + SECS + 0.004, move |s, tx| {
        let Some(id) = nth(s, n) else { return };
        hand(s, tx, Cursor::LetGo { id, dx: REACH });
        if !current(s) {
            fire(s, tx, Event::Release(id));
        }
    });
}

/// The script every variant plays. Current has no swipe, so its throw moves nothing and the
/// close button does the work after it.
fn play(s: &mut App, tx: &mut Play<App>) {
    let dir = Direction::of(*s.fixture_run.variant);
    *lab(s) = Lab::staged(dir);
    while crate::status_toast::dismiss(s) {}
    tx.instant();
    let today = dir == Direction::Current;
    // The pointer is over the stack from 4.95 s to `away`, and no timer runs meanwhile.
    let away = if today { 9.25 } else { 8.75 };

    tx.after(0.4, |s, tx| {
        beat(s, "1 · One toast");
        show(s, tx, COPIED, 1.9);
    });

    // Three, 300 ms apart: each arrives while the last is still settling. The first of them
    // outlasts the rest of the script and leaves by its timer at 12.4 s.
    tx.after(3.0, move |s, tx| {
        beat(s, "2 · Three in a row");
        show(s, tx, EXPORT, 12.4 - 3.0 - (away - 4.95) - 0.8);
    });
    tx.after(3.3, |s, tx| show(s, tx, MODEL, 8.0));
    tx.after(3.6, |s, tx| show(s, tx, WORKTREE, 8.0));

    tx.after(4.5, |s, tx| {
        beat(s, "3 · Hover");
        hand(s, tx, Cursor::At(Spot::Stack));
    });
    tx.after(4.95, |s, tx| hover(s, tx, true));

    tx.after(6.0, |s, tx| {
        beat(s, "4 · Dismiss the middle one");
        if let Some(id) = nth(s, 2) {
            hand(s, tx, Cursor::At(Spot::Close(id)));
        }
    });
    press_close(tx, 6.5, 2);
    tx.after(6.95, |s, tx| hand(s, tx, Cursor::At(Spot::Stack)));

    tx.after(7.5, move |s, tx| {
        beat(s, if today { "5 · Swipe (nothing today), then close" } else { "5 · Swipe away" });
        if let Some(id) = nth(s, 3) {
            hand(s, tx, Cursor::At(Spot::Body(id)));
        }
    });
    throw(tx, 7.95, 3);
    if today {
        tx.after(8.35, |s, tx| {
            if let Some(id) = nth(s, 3) {
                hand(s, tx, Cursor::At(Spot::Close(id)));
            }
        });
        press_close(tx, 8.8, 3);
    }
    tx.after(away - 0.25, |s, tx| hand(s, tx, Cursor::At(Spot::Rest)));
    tx.after(away, |s, tx| hover(s, tx, false));

    tx.after(9.7, |s, tx| {
        beat(s, "6 · Undo");
        show(s, tx, ARCHIVED, 6.0);
    });
    tx.after(10.4, |s, tx| {
        if let Some(id) = nth(s, 4) {
            hand(s, tx, Cursor::At(Spot::Action(id)));
        }
    });
    tx.after(10.8, |s, tx| hover(s, tx, true));
    tx.after(10.95, |s, tx| {
        if let Some(id) = nth(s, 4) {
            hand(s, tx, Cursor::Pressing(Spot::Action(id)));
        }
    });
    tx.after(11.07, |s, tx| {
        let Some(id) = nth(s, 4) else { return };
        hand(s, tx, Cursor::At(Spot::Action(id)));
        if current(s) {
            // Today's Undo: the offer is taken and the toast closed, in the press's commit.
            tx.animated();
            crate::status_toast::dismiss_id(s, id);
        } else {
            fire(s, tx, Event::Act(id));
        }
    });
    tx.after(11.4, |s, tx| hand(s, tx, Cursor::At(Spot::Rest)));
    tx.after(11.6, |s, tx| hover(s, tx, false));
    tx.after(13.4, |s, _| beat(s, ""));
}

/// The next of the script's toasts, for five seconds.
fn another(s: &mut App, tx: &mut Tx) {
    let n = s.kernel.slots.get(&LAB).ids.len();
    show(s, tx, [COPIED, EXPORT, MODEL, WORKTREE][n % 4], 5.0);
}

fn dismiss_front(s: &mut App, tx: &mut Tx) {
    if current(s) {
        tx.instant();
        crate::status_toast::dismiss(s);
    } else if let Some(id) = s.kernel.slots.get(&LAB).front().map(|t| t.id) {
        fire(s, tx, Event::Dismiss(id));
    }
}

// The stage.

/// Points from the frame's foot to the stack's: 8 above the composer, as the app lifts it.
fn foot() -> f32 {
    match (rune::memo::layout("story-toasts"), rune::memo::layout("composer")) {
        (Some([_, y, _, h]), Some([_, top, _, _])) => (y + h - top + 8.0).max(16.0),
        _ => 124.0,
    }
}

/// Today's stack, the app's own view of it, on the directions' foot; and where its toasts are.
fn today(s: &App, p: &Pal, bottom: f32) -> (Option<El>, Vec<Place>) {
    let stack = &s.toast().stack;
    let height = |id: u64| rune::memo::layout_size(&format!("status-toast-{id}")).map_or(0.0, |[_, h]| h);
    let front = stack.front().map(|f| f.id);
    let places = stack
        .entries()
        .iter()
        .filter_map(|e| {
            let at = stack.place(e.id, height)?;
            let close = if at.height <= 41.0 { [-18.0, 20.0] } else { [-22.0, 22.0] };
            Some(Place { id: e.id, front: Some(e.id) == front, top: -at.lift - at.height, w: W, h: at.height, close, action: -61.0 })
        })
        .collect();
    // The app pins its stack 32 in and 48 up from its parent's corner: a parent whose foot is
    // that much lower than the directions' puts it where theirs is.
    let view = crate::status_toast::view(s, p).map(|view| el().key("td-today").pin(Some(0.0), Some(0.0), Some(0.0), Some(bottom - 48.0)).child(view));
    (view, places)
}

/// The session as the toasts' ground, the direction's stack over its corner, and under the
/// frame the direction's name and the script's beat.
fn stage(s: &App, p: &Pal) -> El {
    let lab = s.kernel.slots.get(&LAB);
    let reduced = *s.appearance_state.reduced_motion;
    let (right, bottom) = (32.0, foot());
    let (layer, places) = match lab.dir {
        Direction::Current => today(s, p, bottom),
        Direction::Island => island::layer(lab, p, reduced, right, bottom),
        _ => cards::layer(lab, p, reduced, right, bottom),
    };
    let over = el().key("td-over").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).children(layer).child(pointer(lab, &places, right, bottom));
    let frame = crate::stories::frame(p, "story-toasts").grow(1.0).min_h(0.0).child(crate::view::story_session(s, p)).child(over);
    let caption = row()
        .key("td-caption")
        .w_full()
        .h(20.0)
        .justify_end()
        .center_y()
        .gap(10.0)
        // Words under the stage: they change, they don't move.
        .instant_changes()
        .child(text(lab.beat).key("td-beat").font(DESC).color(p.faint))
        .child(text(lab.dir.name()).key("td-name").font(TITLE).color(p.muted));
    col().key("td-page").w_full().max_w(820.0).h_full().max_h(712.0).gap(10.0).child(frame).child(caption)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Toasts/Directions", scene: setup, knobs: &[], keys: KEYS, variants: VARIANTS },
]);

