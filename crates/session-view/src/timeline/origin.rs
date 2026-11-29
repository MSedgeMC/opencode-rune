//! Provenance rendering for user messages with `Origin` metadata:
//! - `Origin::Voice`: keeps the user's right-aligned bubble, adding a quiet muted footer label
//!   and an optional expandable raw transcript beneath it.
//! - `Origin::Session`, `Origin::Automation`, `Origin::External`: renders as a quiet
//!   left-aligned incoming card (`layer1`, 0.5 pt border hairline, 10 pt radius) with a muted
//!   12 pt provenance header so automated or forwarded prompts never impersonate the user.

use opencode_kit::model::Origin;
use rune::{Direction, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::{BUBBLE_MAX, INSTANT, readable};

use super::parts::{PROMPT_META, Place, corner_menu, prompt_body};

/// Disclosure key prefix for expanded Voice transcripts in `TimelineHost::expanded`.
pub const TRANSCRIPT_PREFIX: &str = "origin-transcript:";

/// Raw transcript text style: quiet 12/18 muted copy inside the expanded disclosure box.
const TRANSCRIPT_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);

/// Disclosure key for message `id`'s Voice transcript.
pub fn transcript_key(id: &str) -> String {
    format!("{TRANSCRIPT_PREFIX}{id}")
}

/// Shortens an opaque id (`ses_…`, `auto_…`) when no human title is loaded yet.
pub fn short_id(id: &str) -> String {
    if id.chars().count() > 14 {
        let head: String = id.chars().take(12).collect();
        format!("{head}…")
    } else {
        id.to_owned()
    }
}

/// Live host-resolved display label for `origin`, also hashed into the user row's memo key so
/// async session title / automation name updates invalidate the cached row.
pub fn resolved_label<S: TimelineHost>(s: &S, origin: &Origin) -> Option<String> {
    match origin {
        Origin::Session { session_id } => s
            .session_title(session_id)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| s.session_ref(session_id).map(|r| r.label(session_id).to_owned())),
        Origin::Automation { automation_id, name, .. } => s
            .automation_name(automation_id)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| name.clone()),
        Origin::Voice { .. } | Origin::External { .. } => None,
    }
}

/// Quiet muted footer under a `Origin::Voice` bubble: `Voice` (or `Voice · <label>`) plus an
/// optional subtle `Transcript` toggle that expands/collapses the raw transcript.
pub fn voice_footer<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    label: Option<&str>,
    transcript: Option<&str>,
) -> El {
    let tag = match label {
        Some(lbl) => opencode_i18n::t!("rune.origin.voiceLabel", label = lbl),
        None => opencode_i18n::t!("rune.origin.voice").to_owned(),
    };
    let raw = transcript.map(str::trim).filter(|t| !t.is_empty());
    let key = transcript_key(id);
    let open = raw.is_some() && s.expanded().contains(&key);

    let mut line = row()
        .key("voice-meta")
        .h(20.0)
        .mt(8.0)
        .gap(6.0)
        .center_y()
        .child(text(tag).key("voice-label").font(PROMPT_META).color(p.faint));

    if raw.is_some() {
        let toggle_key = key.clone();
        let row_key = format!("u-{id}");
        let toggle_label = opencode_i18n::t!("rune.origin.transcript");
        let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
            .color(p.icon_faint)
            .group_color(p.icon_muted)
            .rotate(if open { std::f32::consts::PI } else { 0.0 })
            .rotate_motion(INSTANT);
        let toggle = row()
            .key("voice-transcript-toggle")
            .role("button")
            .label(toggle_label)
            .expanded(open)
            .focusable(true)
            .h(20.0)
            .gap(2.0)
            .center_y()
            .px(4.0)
            .mx(-4.0)
            .radius(4.0)
            .focus_inset(p)
            .hover_group_focus()
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .instant_changes()
            .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                crate::disclosure::toggle_expanded(s, &toggle_key);
                tx.keep_on_screen(row_key.clone());
            })
            .child(text(toggle_label).font(PROMPT_META).color(p.faint).group_color(p.muted))
            .child(chevron);
        line = line
            .child(text("·").key("voice-sep").font(PROMPT_META).color(p.faint).a11y_hidden())
            .child(toggle);
    }

    let mut wrap = col().key("voice-footer").w_full().items_end().child(line);
    if open && let Some(raw) = raw {
        let body = readable(
            p,
            text(raw.to_owned())
                .key(format!("transcript-{id}"))
                .font(TRANSCRIPT_TEXT)
                .color(p.muted)
                .wrap_anywhere(),
        )
        .dir_by_paragraph();
        let box_el = col()
            .key("voice-transcript")
            .max_w(BUBBLE_MAX)
            .shrink()
            .mt(6.0)
            .mb(10.0)
            .px(12.0)
            .py(8.0)
            .corners([8.0; 4])
            .fill(p.layer1)
            .box_shadow(Pal::ring_in(p.border))
            .child(body);
        wrap = wrap.child(box_el);
    }
    row().w_full().justify_end().child(row().w_frac(0.82).justify_end().child(wrap))
}

/// Subtle left-aligned incoming/triggered card for `Origin::Session`, `Origin::Automation`,
/// and `Origin::External` messages.
#[allow(clippy::too_many_arguments)]
pub fn incoming_card<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    body: &str,
    origin: &Origin,
    place: Place,
    glow: f32,
    quotes: Option<El>,
    meta: &[(String, bool)],
) -> El {
    let menu = s.user_menu(p, session, id, body, false);
    let open = s.user_menu_open_on(id);
    let fill = p.layer1;
    let mut card = col()
        .key("bubble")
        .w_full()
        .max_w(BUBBLE_MAX)
        .px(12.0)
        .pt(8.0)
        .pb(10.0)
        .corners([10.0; 4])
        .fill(fill)
        .box_shadow(Pal::ring_in(p.border))
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT);

    if glow > 0.0 {
        card = card.child(
            el().key("glow")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .corners([10.0; 4])
                .fill(p.lift.alpha(0.1))
                .opacity(glow)
                .opacity_motion(INSTANT),
        );
    }

    let header = provenance_header(s, p, origin);
    let (shown, body_els) = prompt_body(s, p, id, body, false, place.fold, quotes);
    card = card.child(header).children(body_els);

    if let Some(button) = menu {
        let rtl = shown.lines().next().and_then(Direction::of) == Some(Direction::Rtl);
        card = card.child(corner_menu(fill, rtl, button, open));
    }

    let mut face = crate::images::menu::on_message::<S>(card, session, id);
    let status = s.user_status(p, id);
    if status.is_none() && !place.below && !meta.is_empty() {
        let mut line = row()
            .key("meta")
            .pin(Some(0.0), None, None, Some(-28.0))
            .h(20.0)
            .gap(4.0)
            .center_y()
            .a11y_hidden();
        for (k, (label, variant)) in meta.iter().enumerate() {
            if k > 0 && !variant {
                line = line.child(text("·").key(format!("sep{k}")).font(PROMPT_META).color(p.faint));
            }
            line = line.child(text(label.clone()).key(format!("item{k}")).font(PROMPT_META).color(p.faint));
        }
        face = face.child(if open {
            line.opacity(1.0).opacity_motion(INSTANT)
        } else {
            line.group_opacity(0.0, 1.0)
        });
    }

    let c = col().w_full().pt(place.top).child(row().w_full().justify_start().child(face));
    match status {
        Some(status) => c.child(row().key("actions").w_full().h(20.0).mt(8.0).justify_start().child(status)),
        None => c.child(el().key("meta-room").w_full().h(if place.below { 0.0 } else { 28.0 })),
    }
}

/// Clean 12 pt muted provenance header at the top of an incoming card.
fn provenance_header<S: TimelineHost>(s: &S, p: &Pal, origin: &Origin) -> El {
    let content = match origin {
        Origin::Session { session_id } => {
            let name = resolved_label(s, origin).unwrap_or_else(|| short_id(session_id));
            let label = opencode_i18n::t!("rune.origin.fromSession", session = name);
            if s.can_open_session() {
                let sid = session_id.clone();
                header_link::<S>(p, label, None, move |s, tx| s.open_session(&sid, tx))
            } else {
                header_plain(p, label)
            }
        }
        Origin::Automation { automation_id, run, .. } => {
            let name = resolved_label(s, origin).unwrap_or_else(|| short_id(automation_id));
            let label = match run {
                Some(n) => opencode_i18n::t!(
                    "rune.origin.automationRun",
                    name = name,
                    run = opencode_i18n::integer(*n as i64)
                ),
                None => opencode_i18n::t!("rune.origin.automation", name = name),
            };
            if s.can_open_automation() {
                let aid = automation_id.clone();
                header_link::<S>(p, label, None, move |s, tx| s.open_automation(&aid, tx))
            } else {
                header_plain(p, label)
            }
        }
        Origin::External { label, url } => match url {
            Some(href) => {
                let target = href.clone();
                header_link::<S>(p, label.clone(), Some(href.clone()), move |s, tx| {
                    s.open_link(&target, tx);
                })
            }
            None => header_plain(p, label.clone()),
        },
        Origin::Voice { .. } => header_plain(p, opencode_i18n::t!("rune.origin.voice").to_owned()),
    };
    row()
        .key("origin-header")
        .w_full()
        .min_h(18.0)
        .mb(4.0)
        .pr(24.0)
        .center_y()
        .child(content)
}

fn header_plain(p: &Pal, label: String) -> El {
    text(label)
        .key("origin-label")
        .font(PROMPT_META)
        .color(p.faint)
        .truncate()
        .dir(Direction::Auto)
}

fn header_link<S: TimelineHost>(
    p: &Pal,
    label: String,
    tooltip: Option<String>,
    on_open: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key("origin-link")
        .role("button")
        .label(label.clone())
        .focusable(true)
        .min_w(0.0)
        .shrink()
        .h(18.0)
        .gap(3.0)
        .center_y()
        .px(4.0)
        .mx(-4.0)
        .radius(4.0)
        .focus_inset(p)
        .hover_group_focus()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
            if crate::plain_click(tx) {
                on_open(s, tx);
            }
        })
        .child(
            text(label)
                .font(PROMPT_META)
                .color(p.muted)
                .group_color(p.text)
                .truncate()
                .dir(Direction::Auto),
        )
        .child(icon(&ic::OUTLINE_ARROW_UP_RIGHT, 12.0).color(p.icon_faint).group_color(p.icon_muted));
    if let Some(tip) = tooltip {
        btn = btn.help(tip);
    }
    btn
}
