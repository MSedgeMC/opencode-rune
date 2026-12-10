//! Headless preview scenes for the OpenCode Go usage-limit & subscription-standing tray.

use serde_json::{Value, json};

use crate::{App, Route};

use super::GO_LIMIT;

fn seed_scene(s: &mut App, go_notices: bool, error: Value) {
    s.kernel.slots.get_mut(&GO_LIMIT).handled.clear();
    crate::scenes::open_scene(s);
    s.finish_stream();
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let dir = s.session(&id).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "go_notices", go_notices);
    let now = *s.now_ms;
    s.apply_event(
        "session.prompted",
        &json!({ "sessionID": id, "messageID": "msg_go_scene_user", "text": "Refactor the parser", "eventCreated": now }),
    );
    s.apply_event(
        "session.step.started",
        &json!({ "sessionID": id, "assistantMessageID": "msg_go_scene", "eventCreated": now + 1 }),
    );
    s.apply_event(
        "session.step.failed",
        &json!({
            "sessionID": id,
            "assistantMessageID": "msg_go_scene",
            "eventCreated": now + 2,
            "error": error,
        }),
    );
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("go-limit", |s| {
        let body = json!({ "metadata": { "workspace": "wrk_go", "limitName": "5 hour" } }).to_string();
        seed_scene(s, false, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go 5 hour usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-ended", |s| {
        let body = json!({
            "error": { "type": "permission_error", "message": "An active OpenCode Go subscription is required." },
            "metadata": {
                "workspace": "wrk_go",
                "reason": "ended",
                "action": { "kind": "renew", "url": "https://opencode.ai/console/wrk_go/go?comeback=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-access",
            "message": "An active OpenCode Go subscription is required.",
            "status": 403,
            "response": { "body": body },
        }));
    }),
    ("go-notices-limit", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "GoUsageLimitError", "message": "OpenCode Go usage limit reached" },
            "metadata": {
                "workspace": "wrk_go",
                "limitName": "5 hour",
                "product": "go",
                "action": { "kind": "extra_usage", "url": "https://opencode.ai/console/wrk_go/go?use_balance=1" },
                "secondary": { "kind": "upgrade", "url": "https://opencode.ai/console/wrk_go/go?upgrade=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go 5 hour usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-lapsed", |s| {
        let body = json!({
            "error": { "type": "permission_error", "message": "An active OpenCode Go subscription is required." },
            "metadata": {
                "workspace": "wrk_go",
                "reason": "lapsed",
                "action": { "kind": "pay", "url": "https://opencode.ai/console/wrk_go/go?pay=next-month" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-access",
            "message": "An active OpenCode Go subscription is required.",
            "status": 403,
            "response": { "body": body },
        }));
    }),
    ("go-notices-member", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "GoUsageLimitError", "message": "OpenCode Go usage limit reached" },
            "metadata": { "workspace": "wrk_go", "limitName": "monthly", "product": "go" },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go monthly usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-balance", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "CreditsError", "message": "Your OpenCode Go limit is used up." },
            "metadata": {
                "workspace": "wrk_go",
                "source": "go_balance",
                "action": { "kind": "add_balance", "url": "https://opencode.ai/console/wrk_go/billing?credits=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.quota",
            "message": "Your OpenCode Go limit is used up.",
            "status": 402,
            "response": { "body": body },
        }));
    }),
]);
