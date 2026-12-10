//! The storybook's Working relabel story (Timeline › Working relabel): a run whose status line
//! changes words over and over, Working to "Waiting for shell" and back as shell calls come and
//! go, so the sweep of light can be watched crossing every change. The `Pass edge` variant
//! relabels right at shimmer phases `0.997` and `0.003` (including shared-stem `Waiting for
//! subagent` <-> `Waiting for subagents` extensions) to verify zero mid-word band teleports.
//! Recorded headless with `--playground 'Timeline/Working relabel' --video out.mp4` (add
//! `--reduced-motion` for the still label).

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, emit, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];
const VARIANTS: &[(&str, usize)] = &[("Shell calls", 0), ("Pass edge", 1)];

const STEP: &str = "msg_zzzzrelabel_a";

/// Shell calls as (start, how long), in seconds from the run's start: some short, some long,
/// with Working between them for longer than the line's settle (`working::Steady`).
const CALLS: &[(f64, f64)] = &[(1.2, 1.1), (3.1, 0.7), (4.6, 1.6), (7.0, 0.5), (8.3, 1.3)];

/// How long the run lasts.
const RUN: f64 = 11.0;

fn on(more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": STEP });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

fn events() -> Vec<(f64, &'static str, Value)> {
    let mut v = vec![
        (0.0, "session.execution.started", on(json!({}))),
        (0.05, "session.step.started", on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))),
    ];
    for (i, &(at, dur)) in CALLS.iter().enumerate() {
        let tool = json!({ "id": format!("call_zzzzrelabel_{i}"), "name": "shell", "input": { "command": "cargo test -p session-view" } });
        v.push((at, "session.tool.input.started", on(tool.clone())));
        v.push((at + 0.02, "session.tool.called", on(tool.clone())));
        v.push((at + dur, "session.tool.success", on(tool)));
    }
    v.push((RUN, "session.step.ended", on(json!({ "finish": "stop" }))));
    v.push((RUN, "session.execution.succeeded", json!({})));
    v
}

fn set_label(label: &'static str) -> rune::Step<App> {
    match label {
        "Waiting for subagent" => |s, _| s.timeline_fx.working.relabel("Waiting for subagent", *s.clock),
        "Waiting for subagents" => |s, _| s.timeline_fx.working.relabel("Waiting for subagents", *s.clock),
        _ => |s, _| s.timeline_fx.working.relabel("Working", *s.clock),
    }
}

fn finish_edge(s: &mut App, tx: &mut Play<App>) {
    emit(s, "session.step.ended", on(json!({ "finish": "stop" })), tx);
    emit(s, "session.execution.succeeded", json!({}), tx);
}

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let id = sid(s);
    s.running.insert(id.clone());
    if *s.fixture_run.variant == 1 {
        s.timeline_fx.working.relabel("Working", *s.clock);
        emit(s, "session.execution.started", on(json!({})), tx);
        emit(s, "session.step.started", on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } })), tx);
        let period = |w: &str| session_view::working::band(s, session_view::working::width(w)).period;
        let (pw, ps1, ps2) = (period("Working"), period("Waiting for subagent"), period("Waiting for subagents"));
        let t1 = pw * 0.997;
        let t2 = t1 + ps1 * 1.003;
        let t3 = t2 + ps2 * 0.997;
        let t4 = t3 + ps1 * 1.003;
        tx.after(t1, set_label("Waiting for subagent"));
        tx.after(t2, set_label("Waiting for subagents"));
        tx.after(t3, set_label("Waiting for subagent"));
        tx.after(t4, set_label("Working"));
        tx.after(t4 + pw * 1.2, finish_edge);
        return;
    }
    let at = *s.clock + 0.3;
    for (t, ty, mut d) in events() {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Working relabel", KEYS).variants(VARIANTS),
]);
