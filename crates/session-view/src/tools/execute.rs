//! Execute: flat `Execute` block under `full_codemode` (`anomalyco/opencode#66509`, `#67434`,
//! `tool-renderer.tsx:2110-2460`, `message-part.css:1213-1240`, `timeline-next.css:71-81`) and
//! shared helpers for `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

use std::cell::RefCell;
use std::rc::Rc;

use opencode_kit::model::{ToolPayload, ToolStatus};
use rune::{El, Tx, col, el, icon, row, text};
use serde_json::{Value, value::RawValue};

use super::console::{capped, console};
use super::plain::{linked, one_line_prefix, strip_ansi};
use super::{Call, Ctx, Display, Fold, Press, Trigger, body, output, sub_key, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, UI, readable};

/// `--execute-line-trim`: `(var(--line-height-base) - var(--line-height-compact)) / 2`
/// = `(20 - 16) / 2 = 2 pt` (`timeline-next.css:74-77`, `opencode#67434`).
const LINE_TRIM: f32 = 2.0;

fn clean_script_output_cow(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.trim().is_empty() {
        return std::borrow::Cow::Borrowed("");
    }
    match super::plain::clean(raw) {
        std::borrow::Cow::Borrowed(s) => {
            let trimmed = s.trim();
            if trimmed == "undefined" { std::borrow::Cow::Borrowed("") } else { std::borrow::Cow::Borrowed(trimmed) }
        }
        std::borrow::Cow::Owned(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "undefined" {
                std::borrow::Cow::Borrowed("")
            } else if trimmed.len() == s.len() {
                std::borrow::Cow::Owned(s)
            } else {
                std::borrow::Cow::Owned(trimmed.to_owned())
            }
        }
    }
}

fn script_output_cow<'a>(c: &Call<'a>) -> std::borrow::Cow<'a, str> {
    if has_error(c) {
        return std::borrow::Cow::Borrowed("");
    }
    clean_script_output_cow(output(c))
}

pub fn script_output_text_payload(status: &ToolStatus, payload: &ToolPayload) -> String {
    if *status == ToolStatus::Error || payload.summary().meta_error == Some(true) {
        return String::new();
    }
    clean_script_output_cow(payload.output(status).unwrap_or("")).into_owned()
}

/// What a script returned, shown as its Output row (`scriptOutputText`, `tool-renderer.tsx:1071`).
/// A failure shows on its failing row instead.
pub fn script_output_text(c: &Call) -> String {
    script_output_cow(c).into_owned()
}

/// Whether a flat `execute` block under `full_codemode` renders rows below its title line.
pub(super) fn shows_flat_body(c: &Call, after_changes: bool) -> bool {
    let any_calls = c.summary().execute.as_deref().is_some_and(|e| e.has_any_tool_str);
    let has_err = has_error(c);
    let has_out = !has_err && !after_changes && !script_output_cow(c).is_empty();
    any_calls || has_err || has_out
}

/// Flat `Execute` block used in the New timeline when `full_codemode` is enabled
/// (`tool-display.tsx:84`, `tool-renderer.tsx:2155-2167`, `opencode#67434`): static muted
/// title locked open over flush-left calls in the UI sans face, with `Output` moving after the
/// script's file changes when `after_changes` is true.
pub fn execute<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, after_changes: bool) -> El {
    let any_calls = c.summary().execute.as_deref().is_some_and(|e| e.has_any_tool_str);
    let error = error(c);
    let out = if error.is_some() || after_changes { std::borrow::Cow::Borrowed("") } else { script_output_cow(c) };
    let output_here = !out.is_empty();
    let opens = any_calls || error.is_some() || output_here;
    let mut d = Display::of(s, cx, c, opens);
    d.fold = if opens { Fold::Expanded } else { Fold::Collapsed };
    let t = Trigger { title: opencode_i18n::t!("ui.tool.execute").into(), compact: true, ..Default::default() };
    let has_code = c.summary().input.has_code;
    let view_code = (has_code && *c.status != ToolStatus::Pending).then(|| view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let line = trigger(s, p, cx, c, d, t, Press::None, view_code);
    let root = col().w_full().hover_group_focus().hover_motion(INSTANT, INSTANT).child(line);
    if !opens {
        return root;
    }
    let mut list = col().key(calls_key(c.id)).w_full().gap(6.0).mb(-LINE_TRIM);
    if any_calls {
        let (presses, limit) = shown_calls(s, c.id);
        let plan = flat_calls_plan(c.id, c.payload, limit);
        let owner = error.as_ref().and_then(|_| plan.last_error);
        if plan.hidden > 0 {
            list = list.child(more_button::<S>(p, c.id, presses + 1, plan.hidden));
        }
        for (idx, fc) in plan.visible.iter().enumerate() {
            let n = plan.hidden + idx;
            let err = if Some(n) == owner { error.as_deref() } else { None };
            list = list.child(call_row(s, p, cx, c, n, Some(fc), err));
        }
        if let (true, Some(e)) = (owner.is_none_or(|o| o < plan.hidden), error.as_deref()) {
            list = list.child(call_row(s, p, cx, c, plan.total, None, Some(e)));
        }
    } else if let Some(e) = error.as_deref() {
        list = list.child(call_row(s, p, cx, c, 0, None, Some(e)));
    }
    if output_here {
        list = list.child(output_row(s, p, cx.session, c.id, &out, true));
    }
    // Flat: 6 pt trigger bottom overhang + 2 pt = 8 pt `--execute-title-gap` (`timeline-next.css:503`).
    root.child(body(list, false, 2.0))
}

struct FlatCall {
    tool: Box<str>,
    running: bool,
    failed: bool,
    has_entries: bool,
    args_summary: Option<Box<str>>,
}

#[derive(Default)]
struct FlatCallsPlan {
    total: usize,
    hidden: usize,
    last_error: Option<usize>,
    visible: Box<[FlatCall]>,
}

#[derive(Default)]
struct LenientStr(Option<String>);

impl<'de> serde::de::Deserialize<'de> for LenientStr {
    fn deserialize<D: serde::de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = LenientStr;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: serde::de::Error>(self) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_none<E: serde::de::Error>(self) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<LenientStr, E> { Ok(LenientStr(None)) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<LenientStr, E> { Ok(LenientStr(Some(v.to_owned()))) }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<LenientStr, E> { Ok(LenientStr(Some(v))) }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<LenientStr, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(LenientStr(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<LenientStr, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(LenientStr(None))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(serde::Deserialize)]
struct MetaToolCalls<'a> {
    #[serde(borrow, default, rename = "toolCalls")]
    tool_calls: Vec<&'a RawValue>,
}

#[derive(serde::Deserialize)]
struct CallHead {
    #[serde(default)]
    tool: LenientStr,
    #[serde(default)]
    status: LenientStr,
}

#[derive(serde::Deserialize)]
struct CallInputOnly {
    #[serde(default)]
    input: Value,
}

fn build_flat_calls_plan(raw_meta: &str, limit: usize) -> FlatCallsPlan {
    let Ok(meta) = serde_json::from_str::<MetaToolCalls<'_>>(raw_meta) else {
        return FlatCallsPlan::default();
    };
    let mut valid = Vec::with_capacity(meta.tool_calls.len());
    for rv in meta.tool_calls {
        let Ok(head) = serde_json::from_str::<CallHead>(rv.get()) else { continue };
        let Some(tool) = head.tool.0 else { continue };
        valid.push((rv, tool.into_boxed_str(), head.status.0));
    }
    let total = valid.len();
    let hidden = total.saturating_sub(limit);
    let last_error = valid.iter().rposition(|(_, _, st)| st.as_deref() == Some("error"));
    let mut visible = Vec::with_capacity(total - hidden);
    for (rv, tool, st) in valid.into_iter().skip(hidden) {
        let input = serde_json::from_str::<CallInputOnly>(rv.get()).map_or(Value::Null, |c| c.input);
        let has_entries = input.as_object().is_some_and(|e| !e.is_empty());
        let args_summary = call_args_summary(&input).map(String::into_boxed_str);
        visible.push(FlatCall {
            tool,
            running: st.as_deref() == Some("running"),
            failed: st.as_deref() == Some("error"),
            has_entries,
            args_summary,
        });
    }
    FlatCallsPlan { total, hidden, last_error, visible: visible.into_boxed_slice() }
}

fn flat_calls_plan(id: &str, payload: &ToolPayload, limit: usize) -> Rc<FlatCallsPlan> {
    type PlanCache = Vec<(Box<str>, u64, usize, Rc<FlatCallsPlan>)>;
    thread_local! {
        static CACHE: RefCell<PlanCache> = const { RefCell::new(Vec::new()) };
    }
    let hash = payload.summary().metadata_hash;
    CACHE.with_borrow_mut(|cache| {
        if let Some((_, _, _, plan)) = cache
            .iter()
            .find(|(cid, h, lim, _)| *h == hash && *lim == limit && cid.as_ref() == id)
        {
            return Rc::clone(plan);
        }
        let plan = Rc::new(build_flat_calls_plan(payload.raw_metadata(), limit));
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((id.into(), hash, limit, Rc::clone(&plan)));
        plan
    })
}

fn open_call_entries(id: &str, payload: &ToolPayload, n: usize) -> Rc<[(Box<str>, Box<str>)]> {
    type OpenCache = Vec<(Box<str>, u64, usize, Rc<[(Box<str>, Box<str>)]>)>;
    thread_local! {
        static OPEN_CACHE: RefCell<OpenCache> = const { RefCell::new(Vec::new()) };
    }
    let hash = payload.summary().metadata_hash;
    OPEN_CACHE.with_borrow_mut(|cache| {
        if let Some((_, _, _, entries)) = cache
            .iter()
            .find(|(cid, h, idx, _)| *h == hash && *idx == n && cid.as_ref() == id)
        {
            return Rc::clone(entries);
        }
        let mut out: Vec<(Box<str>, Box<str>)> = Vec::new();
        if let Ok(meta) = serde_json::from_str::<MetaToolCalls<'_>>(payload.raw_metadata())
            && let Some(rv) = meta
                .tool_calls
                .into_iter()
                .filter(|rv| serde_json::from_str::<CallHead>(rv.get()).ok().and_then(|h| h.tool.0).is_some())
                .nth(n)
            && let Ok(ci) = serde_json::from_str::<CallInputOnly>(rv.get())
            && let Some(obj) = ci.input.as_object()
        {
            out.reserve(obj.len());
            for (k, v) in obj {
                let formatted = v
                    .as_str()
                    .map_or_else(|| serde_json::to_string_pretty(v).unwrap_or_default(), str::to_owned);
                out.push((k.as_str().into(), formatted.into_boxed_str()));
            }
        }
        let rc: Rc<[(Box<str>, Box<str>)]> = out.into();
        if cache.len() >= 4 {
            cache.remove(0);
        }
        cache.push((id.into(), hash, n, Rc::clone(&rc)));
        rc
    })
}

/// How many of a script's latest calls show when it opens, and how many more each "+N more" adds.
const CALLS_SHOWN: usize = 10;
const CALLS_REVEALED: usize = 50;

/// How many "+N more" reveals are open on script `id`, and the resulting visible call count.
pub fn shown_calls<S: TimelineHost>(s: &S, id: &str) -> (usize, usize) {
    let presses = (1..).take_while(|k| s.expanded().contains(&sub_key(id, format!("more-{k}")))).count();
    (presses, CALLS_SHOWN + presses * CALLS_REVEALED)
}

/// Whether an `execute` call failed, without allocating or stripping ANSI.
pub fn has_error(c: &Call) -> bool {
    *c.status == ToolStatus::Error || c.summary().meta_error == Some(true)
}

fn calls_key(id: &str) -> String {
    format!("calls-{id}")
}

fn more_button<S: TimelineHost>(p: &Pal, id: &str, press: usize, hidden: usize) -> El {
    let label = opencode_i18n::plural!("ui.common.moreCount", hidden);
    let reveal = crate::disclosure::toggle::<S>(sub_key(id, format!("more-{press}")), format!("tool-{id}"));
    let (list, last) = (calls_key(id), hidden <= CALLS_REVEALED);
    row()
        .key("calls-more")
        .role("button")
        .label(label.clone())
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
            reveal(s, tx);
            if last {
                tx.focus(list.clone(), tx.focus_visible());
            }
        })
        .child(text(label).font(TOOL_CODE).color(p.faint).group_color(p.text))
}

/// A runtime failure's message, without its "Error:" prefix; "Failed" when it says nothing.
pub fn error(c: &Call) -> Option<String> {
    has_error(c).then(|| {
        let raw = c
            .summary()
            .error
            .as_deref()
            .filter(|e| !e.is_empty() && *c.status == ToolStatus::Error)
            .unwrap_or(output(c));
        let text = strip_ansi(raw);
        let text = text.trim_start().strip_prefix("Error:").unwrap_or(&text).trim().to_owned();
        if text.is_empty() { opencode_i18n::t!("ui.toolErrorCard.failed").to_owned() } else { text }
    })
}

/// Single-line non-selectable `[k=v, ...]` preview cap (512 chars > 4× the widest timeline column),
/// preventing huge inline arguments (e.g. `write.content`) from being copied and Parley-shaped on
/// a `.truncate_fade()` trigger line.
const CALL_ARGS_MAX_CHARS: usize = 512;

fn call_args_summary(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    let mut out = String::new();
    let mut used = 0usize;
    for (k, v) in obj {
        let val = match v {
            Value::String(s) => {
                let rem = CALL_ARGS_MAX_CHARS.saturating_sub(used + k.len() + 4).max(16);
                let (p, _) = one_line_prefix(s, rem.min(256));
                p
            }
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if out.is_empty() {
            out.push('[');
        } else {
            out.push_str(", ");
            used += 2;
        }
        out.push_str(k);
        out.push('=');
        out.push_str(&val);
        used += k.len() + 1 + val.chars().count();
        if used >= CALL_ARGS_MAX_CHARS {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        out.push(']');
        Some(out)
    }
}

fn chevron(p: &Pal, open: bool) -> El {
    let glyph = if open { &rune_theme_opencode::icons::CHEVRON_DOWN } else { &rune_theme_opencode::icons::CHEVRON_RIGHT };
    icon(glyph, 12.0).color(p.icon_muted).group_color(p.text)
}

fn call_row<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, n: usize, call: Option<&FlatCall>, error: Option<&str>) -> El {
    let id = c.id;
    let failed = call.is_none_or(|fc| fc.failed);
    let has_entries = call.is_some_and(|fc| fc.has_entries);
    let opens = has_entries || error.is_some();
    let k = sub_key(id, format!("call-{n}"));
    let open = opens && s.expanded().contains(&k);
    let warn_icon = || icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger).offset(0.0, 1.0);
    let mut line = row().key(format!("call-{n}")).w_full().gap(6.0).center_y();
    if let Some(fc) = call {
        let name = &*fc.tool;
        let name_font = UI.lh(20.0);
        let shown = if fc.running && cx.live {
            crate::working::shimmer(s, p, name, name_font)
        } else {
            text(name.to_owned()).font(name_font).color(p.text)
        };
        line = line.child(shown.key("name"));
    }
    if failed {
        line = line.child(el().key("warn").w(14.0).center().child(warn_icon()));
    }
    if !open {
        let summary = match call {
            Some(fc) => fc.args_summary.as_deref().map(str::to_owned),
            None => error.and_then(|e| e.lines().next()).map(str::to_owned),
        };
        if let Some(sum) = summary {
            let args = text(sum).key("args").font(TOOL_CODE).color(if call.is_some() { p.muted } else { p.danger }).truncate_fade().shrink().min_w(0.0);
            line = line.child(if opens && call.is_some() { args.group_color(p.text) } else { args });
        }
    }
    if error.is_some() {
        line = line.child(chevron(p, open));
    }
    if opens {
        line = line
            .role("button")
            .expanded(open)
            .radius(4.0)
            .cursor(rune::Cursor::Pointer)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(INSTANT, INSTANT)
            .on_press_tx(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    }
    let mut item = col().key(format!("call-item-{n}")).w_full().child(line);
    if !open {
        return item;
    }
    if has_entries {
        let entries = open_call_entries(id, c.payload, n);
        if !entries.is_empty() {
            let mut list = col().key("input").w_full().gap(2.0).pl(13.0);
            for (key, value) in entries.iter() {
                list = list.child(
                    row().w_full().gap(6.0).child(text(format!("{key}:")).font(TOOL_CODE).color(p.muted))
                        .child(readable(p, text(value.to_string()).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)),
                );
            }
            item = item.child(crate::disclosure::reveal(
                s.knobs(),
                row().key("input-box").w_full().mt(4.0).mb(2.0)
                    .child(el().key("rule").w(0.5).self_stretch().fill(p.border))
                    .child(capped(list).grow(1.0).min_w(0.0)),
            ));
        }
    }
    if let Some(e) = error {
        item = item.child(crate::disclosure::reveal(
            s.knobs(),
            capped(col().key("error").w_full().mt(4.0).child(readable(p, linked::<S>(p, e, TOOL_CODE, p.danger)))),
        ));
    }
    item
}

/// Script output row (`ExecuteOutputRow`).
pub(crate) fn output_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str, flat: bool) -> El {
    let k = sub_key(id, "output");
    // Shutting, the chevron and the row flip at once, while the output stays mounted under the
    // row's clip: its height drops now so the fold springs from the press.
    let open = s.expanded().contains(&k);
    let shutting = crate::disclosure::is_shutting(s, &k);
    let lines = out.split('\n').count();
    let mut line = row()
        .key(if flat { format!("output-row-{id}") } else { "output-row".into() })
        .w_full()
        .gap(6.0)
        .center_y()
        .role("button")
        .expanded(open)
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press_tx(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    if !flat {
        line = line.child(el().w(14.0).center().child(chevron(p, open)));
    }
    let name_font = if flat { UI.lh(20.0) } else { TOOL_CODE };
    let name_color = if flat { p.muted } else { p.text };
    line = line
        .child(text(opencode_i18n::t!("ui.tool.execute.output")).key("name").font(name_font).color(name_color))
        .child(text(opencode_i18n::plural!("ui.tool.execute.lines", lines)).key("args").font(TOOL_CODE).color(p.muted).group_color(p.text));
    let c = col().key(if flat { format!("script-output-{id}") } else { "output-item".into() }).w_full().child(line);
    if !open && !shutting {
        return c;
    }
    let body = crate::disclosure::reveal(
        s.knobs(),
        col().key("output").w_full().pl(if flat { 0.0 } else { 20.0 }).mt(4.0).child(console(s, p, session, id, None, out)),
    );
    c.child(if shutting { crate::disclosure::closing_holder(body) } else { body })
}

/// View code: a 20 pt ghost icon button (`timeline-next.css:557`, `script.tsx:66-76`) revealed
/// whenever the enclosing `Script` / `Execute` row is hovered, with top tooltip placement.
pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    let open = super::details::key(session, id);
    crate::style::hover_reveal(
        row()
            .key("view-code")
            .role("button")
            .label_static(opencode_i18n::t!("ui.tool.execute.viewCode"))
            .help(opencode_i18n::t!("ui.tool.execute.viewCode"))
            .help_above()
            .size(20.0, 20.0)
            .center()
            .radius(5.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .on_press_tx(move |s: &mut S, _: &mut Tx| {
                let expanded = s.expanded_mut();
                expanded.retain(|k| !k.starts_with("execute-details:"));
                expanded.insert(open.clone());
            })
            .child(icon(&rune_theme_opencode::icons::CODE_SLASH, 14.0).color(p.text)),
    )
}