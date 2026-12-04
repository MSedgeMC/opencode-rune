//! The storybook's Background hint story (Timeline › Background hint): Working, then a shell
//! call long enough for "Move to background ⌃B" to show beside the words, the call returning,
//! and the hint leaving. Each variant plays the same run with one way for the hint to come and
//! go ([`HintMotion`]), so they can be compared side by side. Recorded headless with
//! `--playground 'Timeline/Background hint' --variant NAME --video out.mp4`.

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::shell::appearance::background::HintMotion;
use crate::stories::{Story, Trigger, replay, sid};

pub const VARIANTS: &[(&str, usize)] = &[
    ("Current", 0),
    ("A Reserved fade", 1),
    ("B Slide", 2),
    ("C Words then keys", 3),
    ("D Wipe", 4),
];

const KEYS: &[Trigger] = &[replay(open)];

const STEP: &str = "msg_zzzzbghint_a";

/// When the shell call starts and how long it runs, in seconds from the run's start: long
/// enough for the hint to show and sit a while.
const CALL: (f64, f64) = (1.0, 3.2);

/// How long the run lasts.
const RUN: f64 = 6.6;

fn on(more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": STEP });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

fn events() -> Vec<(f64, &'static str, Value)> {
    let tool = json!({ "id": "call_zzzzbghint_1", "name": "shell", "input": { "command": "cargo test -p opencode-kit reconnect" } });
    vec![
        (0.0, "session.execution.started", on(json!({}))),
        (0.05, "session.step.started", on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))),
        (CALL.0, "session.tool.input.started", on(tool.clone())),
        (CALL.0 + 0.02, "session.tool.called", on(tool.clone())),
        (CALL.0 + CALL.1, "session.tool.success", on(tool)),
        (RUN, "session.step.ended", on(json!({ "finish": "stop" }))),
        (RUN, "session.execution.succeeded", json!({})),
    ]
}

fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    s.appearance_state.background.motion = HintMotion::from_index(*s.fixture_run.variant);
    let id = sid(s);
    s.running.insert(id.clone());
    let at = *s.clock + 0.3;
    for (t, ty, mut d) in events() {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Background hint", KEYS).variants(VARIANTS),
]);
