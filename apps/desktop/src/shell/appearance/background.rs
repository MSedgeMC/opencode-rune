//! Moving a run's blocking work to the background, as OpenCode Desktop does
//! (`session/requests/steer-background.ts`, `requests/model.ts`, `timeline/message-timeline.tsx`).
//!
//! A steer moves the run's blocking shells and subagents to the background, so the agent reads
//! it at its next step. The move follows admission: the steer already waits in the inbox when
//! the moved work ends the step. It reads the blocking work once admitted, so work that started
//! meanwhile moves too, and makes no call when nothing blocks. Nothing is claimed: the server
//! moves each job once and ignores repeats. A steer's move drops its errors; ⌃B and the "Move
//! to background" hint beside Working report theirs.

use std::collections::HashSet;

use rune::{El, KeyEvent, Tx, row, text};

use opencode_kit::client::Write;
use opencode_kit::model::{Part, ToolStatus};

use crate::palette::Pal;
use crate::view::UI_MED;
use crate::{App, Route, Source};

/// The hint's accessible label: "Press ⌃B to move running work to the background".
pub fn hint_label() -> String {
    opencode_i18n::t!("session.background.moveInline", keybind = crate::keymap::Bind::Background.label())
}
const HINT_H: f32 = 24.0;
/// How long the latest blocking call runs before the hint shows, counted from when the call
/// started, so a quick command never flashes it and one already running shows it at once.
/// Official waits 300 (`message-timeline.tsx`'s `started + 300 - Date.now()`); here the hint
/// fades in over [`FADE_IN`], and a call that ends between 300 and 1000 would flash it for a
/// frame or two half drawn, so it waits 1000.
const HINT_DELAY_MS: i64 = 1000;
/// The hint's fade in and out, in seconds.
const FADE_IN: f32 = 0.18;
const FADE_OUT: f32 = 0.14;

pub struct Background {
    /// Steers sent while their session worked, by session and inbox id, until the server admits
    /// them.
    awaiting: HashSet<(String, String)>,
    /// The sessions the fixture's server moved work for, in order (`served.rs`).
    pub fixture_moves: Vec<String>,
    hint: Hint,
    /// The hint's opacity: 1 while [`Hint::Shown`]. Its own track eases it, as the call that
    /// shows or hides it lands in a commit no input caused, which mounts and unmounts at once.
    opacity: rune::Live<f32>,
    /// How the hint comes and goes. Only the storybook's Background hint story changes it, to
    /// compare options; the app keeps [`HintMotion::Current`].
    pub motion: HintMotion,
    /// [`HintMotion::Slide`]'s offset: [`SLIDE_IN`] to the left while hidden, none shown.
    shift: rune::Live<[f32; 2]>,
    /// [`HintMotion::Wipe`]'s window and the counter-offset that keeps the hint still inside it.
    wipe: rune::Live<[f32; 2]>,
    unwipe: rune::Live<[f32; 2]>,
}

/// How far [`HintMotion::Slide`] travels.
const SLIDE_IN: f32 = 8.0;
/// How far [`HintMotion::Wipe`]'s window travels: past the hint's width and its soft edge.
const WIPE_SPAN: f32 = 220.0;
/// [`HintMotion::Wipe`]'s soft edge.
const WIPE_FEATHER: f32 = 16.0;
/// [`HintMotion::Staggered`]: the keys follow the words in by this much.
const KEYS_AFTER: f32 = 0.12;
/// [`HintMotion::Staggered`]'s quick fade out.
const QUICK_OUT: f32 = 0.10;
/// [`HintMotion::Reserved`]'s fade, in and out.
const CALM_FADE: f32 = 0.22;

/// The options' spring: critically damped, as the status line's own glides.
const HINT_SPRING: rune::Spring = rune::Spring::new(0.36, 0.0);

/// Ways for the hint to come and go, compared in the storybook (Timeline › Background hint).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HintMotion {
    #[default]
    Current,
    /// A: the gap is there from the start; the hint fades in and out in place, then the gap closes.
    Reserved,
    /// B: the hint slides in a few points from the left as it fades, and back out as it goes.
    Slide,
    /// C: the words fade in, the keys a beat later; a quick fade out as the gap glides shut.
    Staggered,
    /// D: the hint is uncovered from the left behind a soft edge, and covered back the same way.
    Wipe,
}

impl HintMotion {
    pub fn from_index(i: usize) -> Self {
        [Self::Current, Self::Reserved, Self::Slide, Self::Staggered, Self::Wipe].get(i).copied().unwrap_or_default()
    }
    /// How long the hint takes to leave, in seconds: it stays mounted until then.
    fn exit_secs(self) -> f32 {
        match self {
            Self::Current => FADE_OUT,
            Self::Reserved | Self::Slide => CALM_FADE,
            Self::Staggered => QUICK_OUT,
            Self::Wipe => 0.36,
        }
    }
}

impl Default for Background {
    fn default() -> Self {
        Self {
            awaiting: HashSet::default(),
            fixture_moves: Vec::new(),
            hint: Hint::default(),
            opacity: rune::Live::new(0.0),
            motion: HintMotion::default(),
            shift: rune::Live::new([-SLIDE_IN, 0.0]),
            wipe: rune::Live::new([-WIPE_SPAN, 0.0]),
            unwipe: rune::Live::new([WIPE_SPAN, 0.0]),
        }
    }
}

/// Whether the hint shows for the open session's latest blocking call, as Desktop's
/// `settledBlockingPartID` (`message-timeline.tsx`): it waits for the call to have run
/// [`HINT_DELAY_MS`], then shows until another call is the latest or none blocks. It is
/// mounted, unseen, while it waits, so it fades in, and stays mounted while it fades out.
#[derive(Clone, Default, PartialEq)]
enum Hint {
    #[default]
    Hidden,
    Waiting { session: String, part: String, until: i64 },
    Shown { session: String, part: String },
    /// No call blocks any more: the hint fades out until `until`, then goes.
    Fading { session: String, until: i64 },
}

impl Hint {
    fn session(&self) -> Option<&str> {
        match self {
            Hint::Hidden => None,
            Hint::Waiting { session, .. } | Hint::Shown { session, .. } | Hint::Fading { session, .. } => Some(session),
        }
    }
    fn opacity(&self) -> f32 {
        if matches!(self, Hint::Shown { .. }) { 1.0 } else { 0.0 }
    }
}

/// What a poll saw: the open session (`active`) and its latest blocking call, with when it
/// started when a read said, at `now`. The wake [`step`] asks for comes back as the next
/// poll's `Seen`.
enum HintEvent {
    Seen { active: Option<String>, latest: Option<(String, String, Option<i64>)>, now: i64, exit: f32 },
}

#[derive(Default)]
struct HintEffects {
    changed: bool,
    wake_ms: Option<i64>,
    /// The opacity to publish, and whether it lands at once (the hint is another session's).
    opacity: Option<(f32, bool)>,
}

fn step(state: &mut Hint, event: HintEvent) -> HintEffects {
    let HintEvent::Seen { active, latest, now, exit } = event;
    let next = match (&*state, latest) {
        (Hint::Hidden, None) => return HintEffects::default(),
        // A call that ended before its hint showed, or a hint another session left: nothing
        // shows to fade out.
        (Hint::Waiting { .. }, None) => Hint::Hidden,
        (hint, None) if hint.session() != active.as_deref() => Hint::Hidden,
        (Hint::Fading { until, .. }, None) if now < *until => return HintEffects { wake_ms: Some(until - now), ..HintEffects::default() },
        (Hint::Fading { .. }, None) => Hint::Hidden,
        (Hint::Shown { session, .. }, None) => {
            Hint::Fading { session: session.clone(), until: now + (f64::from(exit) * 1000.0).ceil() as i64 }
        }
        (Hint::Shown { session, part }, Some((s, p, _))) if *session == s && *part == p => return HintEffects::default(),
        (Hint::Waiting { session, part, until }, Some((s, p, _))) if *session == s && *part == p => {
            if now < *until {
                return HintEffects { wake_ms: Some(until - now), ..HintEffects::default() };
            }
            Hint::Shown { session: s, part: p }
        }
        (_, Some((session, part, started))) => {
            let until = started.unwrap_or(now) + HINT_DELAY_MS;
            if now < until { Hint::Waiting { session, part, until } } else { Hint::Shown { session, part } }
        }
    };
    let wake_ms = match &next {
        Hint::Waiting { until, .. } | Hint::Fading { until, .. } => Some(until - now),
        _ => None,
    };
    let snap = next.session() != state.session();
    let opacity = (snap || next.opacity() != state.opacity()).then_some((next.opacity(), snap));
    let changed = next != *state;
    *state = next;
    HintEffects { changed, wake_ms, opacity }
}

/// After the frame's events: moves the hint's machine on for the open session. True when the
/// hint's visibility changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let active = match &*s.route {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    let latest = active.as_ref().and_then(|id| last_blocking(s, id).map(|(part, started)| (id.clone(), part.to_owned(), started)));
    let mut hint = s.appearance_state.background.hint.clone();
    let fx = step(&mut hint, HintEvent::Seen { active, latest, now: *s.now_ms, exit: s.appearance_state.background.motion.exit_secs() });
    if let Some(ms) = fx.wake_ms {
        tx.wake_after(std::time::Duration::from_millis(ms.max(0) as u64));
    }
    if let Some((to, other)) = fx.opacity {
        let bg = &s.appearance_state.background;
        let land = other || *s.appearance_state.reduced_motion;
        let hidden = 1.0 - to;
        let _ = if land { bg.opacity.snap(to) } else { bg.opacity.set(to) };
        for (track, value) in [(&bg.shift, [-SLIDE_IN * hidden, 0.0]), (&bg.wipe, [-WIPE_SPAN * hidden, 0.0]), (&bg.unwipe, [WIPE_SPAN * hidden, 0.0])] {
            let _ = if land { track.snap(value) } else { track.set(value) };
        }
    }
    if fx.changed {
        s.appearance_state.background.hint = hint;
    }
    fx.changed
}

/// The session's blocking work: the running shell calls and backgroundable Code Mode scripts
/// (`metadata.background == true`) of its latest unfinished reply, by part id
/// (`requests/background.ts`'s `blocking`, anomalyco/opencode#63391, #64790). Subagents always
/// run in the background, and a subagent's own session has no blocking moves.
pub fn blocking(s: &App, session: &str) -> Vec<String> {
    if s.root_of(session) != session || s.stops.has(session) || !s.session_busy(session) {
        return Vec::new();
    }
    let Some(reply) = s.transcripts.get(session).and_then(|t| t.open_reply()) else { return Vec::new() };
    reply.parts.iter().filter_map(|p| match p {
        Part::Tool { id, name, status: ToolStatus::Running, metadata, .. }
            if name == "shell" || (name == "execute" && metadata["background"] == true) =>
        {
            Some(id.clone())
        }
        _ => None,
    }).collect()
}

/// The session's latest blocking call and when it started running, with no heap allocation.
/// A stopped run, or one that isn't running, blocks on nothing: its aborted shells can still read
/// as running while the stop waits for the server to confirm it.
fn last_blocking<'a>(s: &'a App, session: &str) -> Option<(&'a str, Option<i64>)> {
    if s.root_of(session) != session || s.stops.has(session) || !s.session_busy(session) {
        return None;
    }
    s.transcripts.get(session)?.open_reply()?.parts.iter().rev().find_map(|p| match p {
        Part::Tool { id, name, status: ToolStatus::Running, metadata, .. }
            if name == "shell" || (name == "execute" && metadata["background"] == true) =>
        {
            Some((id.as_str(), opencode_kit::model::tool_ran(metadata)))
        }
        _ => None,
    })
}

impl App {
    /// Steer `id` went to `session` while it worked: once the server admits it, it moves the
    /// blocking work. The fixture admits at once.
    pub fn steered(&mut self, session: &str, id: &str) {
        match *self.source {
            Source::Fixture => {
                self.move_blocking(session, true);
            }
            Source::Live { .. } => {
                self.appearance_state.background.awaiting.insert((session.to_owned(), id.to_owned()));
            }
        }
    }

    /// ⌃B and the hint: moves the open session's blocking work, reporting a failure.
    pub fn move_to_background(&mut self, tx: &mut Tx) -> bool {
        let Route::Session { id, .. } = (*self.route).clone() else { return false };
        tx.instant();
        self.move_blocking(&id, false)
    }

    fn move_blocking(&mut self, session: &str, quiet: bool) -> bool {
        let parts = blocking(self, session);
        if parts.is_empty() {
            return false;
        }
        match *self.source {
            Source::Fixture => {
                self.fixture_background(session, &parts);
                true
            }
            Source::Live { .. } => self.write(Write::Background { session: session.to_owned(), quiet }),
        }
    }
}

/// `session.inbox.*`: the server admitted a steer this app sent (`enqueued`, or a queued prompt
/// turned into a steer), so its move runs now.
pub fn admitted(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) {
    let Some(id) = data["inboxID"].as_str() else { return };
    let key = (sid.to_owned(), id.to_owned());
    match ty {
        "session.inbox.enqueued" | "session.inbox.delivery.changed" if data["delivery"].as_str() != Some("queue") && data["item"]["delivery"].as_str() != Some("queue") => {
            if s.appearance_state.background.awaiting.remove(&key) {
                s.move_blocking(sid, true);
            }
        }
        "session.inbox.delivered" | "session.inbox.cancelled" => {
            s.appearance_state.background.awaiting.remove(&key);
        }
        _ => {}
    }
}

/// ⌃B, Desktop's `session.background` keybind, while the open session has blocking work. With
/// none it passes on, so a text field's ⌃B still moves the caret back.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !crate::keymap::Bind::Background.matches_tx(ev, tx) {
        return false;
    }
    let Route::Session { id, .. } = (*s.route).clone() else { return false };
    if last_blocking(s, &id).is_none() {
        return false;
    }
    s.move_to_background(tx);
    true
}

/// "Move to background ⌃B" beside Working once the open run's latest blocking call has run a
/// moment ([`Hint`]), fading in and out as Desktop's does, on its own track. `lane`: the lane
/// is the run's, or the open session's last (where a hint fades out once the run ends). The lane's row places it, 8 after
/// Working's words and centred on them, or at its start while a thought stands in for them
/// (`session_view::timeline::tail::status_row`). Desktop's small ghost-faint
/// `Button` (`message-timeline.tsx:57-68`, `button.css:6-26,46-50,304-322`): 24 tall, 9 a side,
/// 4 corners, 6 between its words and keys, 13 px at 530 in `text-faint`, `overlay-hover` under
/// the pointer and `overlay-pressed` held, with no fade; its keys the neutral `Keybind`.
pub fn hint(s: &App, p: &Pal, session: &str, lane: bool) -> Option<El> {
    let bg = &s.appearance_state.background;
    let mounted = match &bg.hint {
        Hint::Waiting { session: at, part, .. } | Hint::Shown { session: at, part } => at == session && last_blocking(s, session).is_some_and(|(id, _)| id == part),
        Hint::Fading { session: at, .. } => at == session,
        Hint::Hidden => false,
    };
    if !lane || !mounted {
        return None;
    }
    let fade = |enter: f32, exit: f32| {
        bg.opacity.smooth_with(rune::Curve::tween(enter, rune::Easing::EASE_OUT)).rest_with(rune::Curve::tween(exit, rune::Easing::EASE_IN))
    };
    let words = text(opencode_i18n::t!("session.background.moveRunning")).font(UI_MED).color(p.faint);
    let keys = crate::keymap::keycaps(p, crate::keymap::Bind::Background);
    let (words, keys) = match bg.motion {
        // C: the keys follow the words in a beat later; both leave together, quickly.
        HintMotion::Staggered => {
            let late = rune::AnimExt::delay(rune::Anim::from(rune::Curve::tween(FADE_IN, rune::Easing::EASE_OUT)), KEYS_AFTER);
            let out = rune::Curve::tween(QUICK_OUT, rune::Easing::EASE_IN);
            (
                row().key("words").child(words).live_opacity(fade(FADE_IN, QUICK_OUT)),
                row().key("keys").child(keys).live_opacity(bg.opacity.smooth_with(late).rest_with(out)),
            )
        }
        _ => (row().key("words").child(words), row().key("keys").child(keys)),
    };
    let hint = row()
        .key("background-hint")
        .role("button")
        .label(hint_label())
        .h(HINT_H)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .on_press_tx(|s: &mut App, tx: &mut Tx| {
            s.move_to_background(tx);
        })
        .child(words)
        .child(keys);
    let hint = match bg.motion {
        HintMotion::Current => hint.live_opacity(fade(FADE_IN, FADE_OUT)),
        // A: a slower, even fade in place; the lane keeps it where it was as the words narrow.
        HintMotion::Reserved => hint.live_opacity(fade(CALM_FADE, CALM_FADE)),
        // B: in from a few points to the left as it fades in, and back out the same way.
        HintMotion::Slide => hint.live_opacity(fade(CALM_FADE, CALM_FADE)).live_offset(bg.shift.smooth(HINT_SPRING)),
        HintMotion::Staggered => hint,
        // D: a soft-edged window slides over the still hint, uncovering it from the left.
        HintMotion::Wipe => row()
            .key("background-hint-wipe")
            .pr(WIPE_FEATHER)
            .mr(-WIPE_FEATHER)
            .clip_fade_linear(0.0, 0.0, WIPE_FEATHER, 0.0)
            .live_offset(bg.wipe.smooth(HINT_SPRING))
            .child(hint.live_offset(bg.unwipe.smooth(HINT_SPRING))),
    };
    Some(if matches!(bg.hint, Hint::Shown { .. }) { hint } else { hint.inert().a11y_hidden() })
}
