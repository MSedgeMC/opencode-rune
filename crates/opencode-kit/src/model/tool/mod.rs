//! Tool-call payload storage (`ToolPayload`: lazy raw JSON / preview binary + pre-extracted
//! [`ToolSummary`] vs parsed `serde_json::Value` trees) and OpenCode metadata conventions
//! (`opencode-kit.error`, `opencode-kit.ran`, `opencode-kit.output`, `opencode-kit.shellMessage`).

pub(crate) mod calls_scan;
pub mod codemode;
pub(crate) mod hash;
pub mod summary;
pub(crate) mod wire_scan;

use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value, json};

use super::ToolStatus;
pub use codemode::{
    CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallSummary, ExecuteGroupFacts,
    ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, RawJsonSlice, current_tool_name,
    normalize_codemode_tool_name, normalize_execute_input_str, normalize_execute_input_value,
    split_tool_namespace,
};
pub use summary::{FileChangeStatus, ToolFileSummary, ToolSummary};

/// Where a failed tool call's error message is kept in its `metadata`.
pub(super) const TOOL_ERROR: &str = "opencode-kit.error";

/// Where a tool call's start, in Unix milliseconds, is kept in its `metadata`.
pub(super) const TOOL_RAN: &str = "opencode-kit.ran";

/// Where a finished tool call's text result is kept in its `metadata`.
pub(super) const TOOL_OUTPUT: &str = "opencode-kit.output";

/// Where a composer shell command's call is marked in its `metadata` (see [`shell_message`]).
pub(super) const SHELL_MESSAGE: &str = "opencode-kit.shellMessage";

pub(super) enum RawSource {
    Json {
        input: Box<str>,
        metadata: Arc<str>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    },
    Binary {
        input: Box<[u8]>,
        metadata: Box<[u8]>,
    },
    Synthetic {
        raw_tool: Box<str>,
        raw_input: RawJsonSlice,
        parent_id: Box<str>,
        count: u64,
        is_completed_subagent: bool,
        call_error: Option<Box<str>>,
    },
    SyntheticScriptError {
        parent_id: Box<str>,
        error: Box<str>,
    },
}

pub(super) struct RawToolPayload {
    pub(super) source: RawSource,
    pub(super) content_output: Option<Box<str>>,
    pub(super) meta_output: Option<Box<str>>,
    pub(super) parsed_input: OnceLock<Value>,
    pub(super) parsed_metadata: OnceLock<Value>,
}

impl RawToolPayload {
    fn materialize_input(&self) -> Value {
        match &self.source {
            RawSource::Json { input, .. } => crate::json::from_str(input).unwrap_or(Value::Null),
            RawSource::Binary { input, .. } => super::preview::decode_value(input).unwrap_or(Value::Null),
            RawSource::Synthetic { raw_tool, raw_input, .. } => normalize_execute_input_str(raw_tool, raw_input.as_str()),
            RawSource::SyntheticScriptError { .. } => Value::Object(Map::new()),
        }
    }

    fn materialize_metadata(&self) -> Value {
        match &self.source {
            RawSource::Json { metadata, error, ran, .. } => {
                let mut m = crate::json::from_str(metadata).unwrap_or(Value::Null);
                if let Some(err) = error.as_deref() {
                    object(&mut m)[TOOL_ERROR] = Value::String(err.to_owned());
                }
                if let Some(out) = self.content_output.as_deref() {
                    let obj = object(&mut m);
                    obj[TOOL_OUTPUT] = Value::String(out.to_owned());
                    if let Some(map) = obj.as_object_mut() {
                        map.remove("output");
                    }
                }
                if let Some(ran) = *ran {
                    object(&mut m)[TOOL_RAN] = Value::from(ran);
                }
                m
            }
            RawSource::Binary { metadata, .. } => super::preview::decode_value(metadata).unwrap_or(Value::Null),
            RawSource::Synthetic { parent_id, count, is_completed_subagent, call_error, .. } => {
                let mut m = match call_error.as_deref() {
                    Some(err) => tool_error_metadata(err),
                    None => Value::Object(Map::new()),
                };
                if let Some(obj) = m.as_object_mut() {
                    obj.insert("fromExecute".into(), Value::Bool(true));
                    obj.insert("sourceCallID".into(), Value::String(parent_id.to_string()));
                    if *count > 1 {
                        obj.insert("repeatCount".into(), Value::Number((*count).into()));
                    }
                    if *is_completed_subagent {
                        obj.insert("status".into(), Value::String("completed".into()));
                    }
                }
                m
            }
            RawSource::SyntheticScriptError { parent_id, error } => {
                let mut m = tool_error_metadata(error);
                if let Some(obj) = m.as_object_mut() {
                    obj.insert("fromExecute".into(), Value::Bool(true));
                    obj.insert("sourceCallID".into(), Value::String(parent_id.to_string()));
                    obj.insert("scriptError".into(), Value::Bool(true));
                }
                m
            }
        }
    }

    fn input(&self) -> &Value {
        self.parsed_input.get_or_init(|| self.materialize_input())
    }

    fn metadata(&self) -> &Value {
        self.parsed_metadata.get_or_init(|| self.materialize_metadata())
    }
}

pub(super) enum PayloadBacking {
    Raw(RawToolPayload),
    Parsed { input: Value, metadata: Value },
}

struct ToolPayloadInner {
    summary: ToolSummary,
    backing: PayloadBacking,
}

/// Shareable (`Arc`-backed) tool payload holding a pre-extracted [`ToolSummary`] alongside either
/// unexpanded raw JSON / preview binary slices (`Raw`) or live `serde_json::Value` trees (`Parsed`).
#[derive(Clone)]
pub struct ToolPayload(Arc<ToolPayloadInner>);

impl std::fmt::Debug for ToolPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0.backing {
            PayloadBacking::Raw(raw) => f
                .debug_struct("ToolPayload::Raw")
                .field("input_hash", &self.0.summary.input_hash)
                .field("metadata_hash", &self.0.summary.metadata_hash)
                .field("input_expanded", &raw.parsed_input.get().is_some())
                .field("metadata_expanded", &raw.parsed_metadata.get().is_some())
                .finish(),
            PayloadBacking::Parsed { input, metadata } => f
                .debug_struct("ToolPayload::Parsed")
                .field("input", input)
                .field("metadata", metadata)
                .finish(),
        }
    }
}

impl Default for ToolPayload {
    fn default() -> Self {
        static EMPTY: OnceLock<ToolPayload> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::new("", Value::Null, Value::Null))
            .clone()
    }
}

impl PartialEq for ToolPayload {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        if self.input_hash() != other.input_hash() || self.metadata_hash() != other.metadata_hash() {
            return false;
        }
        match (&self.0.backing, &other.0.backing) {
            (PayloadBacking::Raw(a), PayloadBacking::Raw(b)) => match (&a.source, &b.source) {
                (
                    RawSource::Json { input: ai, metadata: am, error: ae, ran: ar },
                    RawSource::Json { input: bi, metadata: bm, error: be, ran: br },
                ) => {
                    ai == bi
                        && am == bm
                        && ae == be
                        && ar == br
                        && a.content_output == b.content_output
                        && a.meta_output == b.meta_output
                }
                (
                    RawSource::Binary { input: ai, metadata: am },
                    RawSource::Binary { input: bi, metadata: bm },
                ) => ai == bi && am == bm,
                // Boot preview (`Binary`) superseded by live HTTP (`Json`) replaces without expanding.
                (RawSource::Binary { .. }, _) | (_, RawSource::Binary { .. }) => false,
                _ => a.input() == b.input() && a.metadata() == b.metadata(),
            },
            (PayloadBacking::Raw(r), _) | (_, PayloadBacking::Raw(r))
                if matches!(r.source, RawSource::Binary { .. }) =>
            {
                false
            }
            _ => self.input() == other.input() && self.metadata() == other.metadata(),
        }
    }
}

impl ToolPayload {
    pub fn new(name: &str, input: Value, metadata: Value) -> Self {
        let summary = summary::summarize_values(name, &input, &metadata);
        Self(Arc::new(ToolPayloadInner {
            summary,
            backing: PayloadBacking::Parsed { input, metadata },
        }))
    }

    pub(super) fn from_wire(
        name: &str,
        status: &ToolStatus,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> (String, Self) {
        let metadata_arc: Arc<str> = Arc::from(metadata_raw);
        let (title, summary, content_out, meta_out) = summary::summarize_wire_json(
            name,
            status,
            input_raw,
            &metadata_arc,
            content_output,
            error,
            ran,
        );
        let err_copy = summary.error.clone();
        let ran_copy = summary.ran;
        let payload = Self(Arc::new(ToolPayloadInner {
            summary,
            backing: PayloadBacking::Raw(RawToolPayload {
                source: RawSource::Json {
                    input: input_raw.into(),
                    metadata: metadata_arc,
                    error: err_copy,
                    ran: ran_copy,
                },
                content_output: content_out,
                meta_output: meta_out,
                parsed_input: OnceLock::new(),
                parsed_metadata: OnceLock::new(),
            }),
        }));
        (title, payload)
    }

    pub(super) fn from_binary(
        summary: ToolSummary,
        input: Box<[u8]>,
        metadata: Box<[u8]>,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
    ) -> Self {
        Self(Arc::new(ToolPayloadInner {
            summary,
            backing: PayloadBacking::Raw(RawToolPayload {
                source: RawSource::Binary { input, metadata },
                content_output,
                meta_output,
                parsed_input: OnceLock::new(),
                parsed_metadata: OnceLock::new(),
            }),
        }))
    }

    pub fn from_synthetic(
        call: &CollapsedCallSummary,
        parent_id: &str,
        call_error: Option<String>,
    ) -> Self {
        let err_box = call_error.map(String::into_boxed_str);
        let summary = summary::summarize_synthetic(call, parent_id, err_box.as_deref());
        let is_completed_subagent = call.tool.as_ref() == "subagent" && call.status == ToolStatus::Completed;
        Self(Arc::new(ToolPayloadInner {
            summary,
            backing: PayloadBacking::Raw(RawToolPayload {
                source: RawSource::Synthetic {
                    raw_tool: call.raw_tool.clone(),
                    raw_input: call.raw_input.clone(),
                    parent_id: parent_id.into(),
                    count: call.count,
                    is_completed_subagent,
                    call_error: err_box,
                },
                content_output: None,
                meta_output: None,
                parsed_input: OnceLock::new(),
                parsed_metadata: OnceLock::new(),
            }),
        }))
    }

    pub fn from_synthetic_script_error(parent_id: &str, error: &str) -> Self {
        let mut oh = hash::ObjectHasher::new();
        oh.insert(TOOL_ERROR, hash::hash_str(error));
        oh.insert("fromExecute", hash::hash_bool(true));
        oh.insert("sourceCallID", hash::hash_str(parent_id));
        oh.insert("scriptError", hash::hash_bool(true));
        let empty_obj_hash = hash::ObjectHasher::new().finish();
        let summary = ToolSummary {
            input_hash: empty_obj_hash,
            metadata_hash: oh.finish(),
            empty_input: true,
            error: Some(error.into()),
            from_execute: true,
            source_call_id: (!parent_id.is_empty()).then(|| parent_id.into()),
            script_error: true,
            ..Default::default()
        };
        Self(Arc::new(ToolPayloadInner {
            summary,
            backing: PayloadBacking::Raw(RawToolPayload {
                source: RawSource::SyntheticScriptError {
                    parent_id: parent_id.into(),
                    error: error.into(),
                },
                content_output: None,
                meta_output: None,
                parsed_input: OnceLock::new(),
                parsed_metadata: OnceLock::new(),
            }),
        }))
    }

    #[inline]
    pub fn summary(&self) -> &ToolSummary {
        &self.0.summary
    }

    #[inline]
    pub fn input_hash(&self) -> u64 {
        self.0.summary.input_hash
    }

    #[inline]
    pub fn metadata_hash(&self) -> u64 {
        self.0.summary.metadata_hash
    }

    pub fn output(&self, status: &ToolStatus) -> Option<&str> {
        match &self.0.backing {
            PayloadBacking::Parsed { metadata, .. } => tool_output(status, metadata),
            PayloadBacking::Raw(raw) => match status {
                ToolStatus::Running => raw.meta_output.as_deref(),
                _ => raw.content_output.as_deref().or(raw.meta_output.as_deref()),
            },
        }
    }

    #[inline]
    pub fn error(&self) -> Option<&str> {
        self.0.summary.error()
    }

    #[inline]
    pub fn ran(&self) -> Option<i64> {
        self.0.summary.ran
    }

    #[inline]
    pub fn is_shell_message(&self) -> bool {
        self.0.summary.shell_message
    }

    #[inline]
    pub fn subagent_session(&self) -> Option<&str> {
        self.0.summary.subagent_session()
    }

    pub fn input(&self) -> &Value {
        match &self.0.backing {
            PayloadBacking::Parsed { input, .. } => input,
            PayloadBacking::Raw(raw) => raw.input(),
        }
    }

    pub fn metadata(&self) -> &Value {
        match &self.0.backing {
            PayloadBacking::Parsed { metadata, .. } => metadata,
            PayloadBacking::Raw(raw) => raw.metadata(),
        }
    }

    pub(super) fn backing(&self) -> &PayloadBacking {
        &self.0.backing
    }

    /// Mutates `(input, metadata)` in place (promoting `Raw` to `Parsed` if needed) and refreshes
    /// `summary`.
    pub fn update(&mut self, name: &str, f: impl FnOnce(&mut Value, &mut Value)) {
        let mut promoted = None;
        if let PayloadBacking::Raw(raw) = &self.0.backing {
            let inp = raw.parsed_input.get().cloned().unwrap_or_else(|| raw.materialize_input());
            let meta = raw.parsed_metadata.get().cloned().unwrap_or_else(|| raw.materialize_metadata());
            promoted = Some((inp, meta));
        }
        if let Some((mut inp, mut meta)) = promoted {
            f(&mut inp, &mut meta);
            *self = Self::new(name, inp, meta);
            return;
        }
        if let Some(inner) = Arc::get_mut(&mut self.0)
            && let PayloadBacking::Parsed { input, metadata } = &mut inner.backing
        {
            f(input, metadata);
            inner.summary = summary::summarize_values(name, input, metadata);
            return;
        }
        let mut inp = self.input().clone();
        let mut meta = self.metadata().clone();
        f(&mut inp, &mut meta);
        *self = Self::new(name, inp, meta);
    }

    pub fn update_metadata(&mut self, name: &str, f: impl FnOnce(&mut Value)) {
        self.update(name, |_, meta| f(meta));
    }

    pub(super) fn set_called(&mut self, name: &str, new_input: Value, now: i64) {
        self.update(name, |inp, meta| {
            *inp = new_input;
            object(meta)[TOOL_RAN] = Value::from(now);
        });
    }

    pub(super) fn replace_metadata(&mut self, name: &str, new_meta: &Value) {
        self.update_metadata(name, |meta| replace_tool_metadata(meta, new_meta));
    }

    pub(super) fn finish_call(
        &mut self,
        name: &str,
        new_meta: Option<&Value>,
        err: Option<&Value>,
        content: &Value,
    ) {
        self.update_metadata(name, |meta| {
            if let Some(nm) = new_meta {
                replace_tool_metadata(meta, nm);
            }
            if let Some(e) = err {
                keep_tool_error(meta, e);
            }
            keep_tool_output(meta, content);
        });
    }
}

/// A failed tool call's error message, from its `metadata`.
pub fn tool_error(metadata: &Value) -> Option<&str> {
    metadata[TOOL_ERROR].as_str()
}

/// The `metadata` of a call that failed with `message`, for a failed call made up to show an
/// error card.
pub fn tool_error_metadata(message: &str) -> Value {
    json!({ TOOL_ERROR: message })
}

/// Keeps `error`'s message (an `{ message }` object or a string) in `metadata`.
pub(super) fn keep_tool_error(metadata: &mut Value, error: &Value) {
    let Some(message) = error["message"].as_str().or(error.as_str()) else { return };
    object(metadata)[TOOL_ERROR] = message.into();
}

/// When a tool call began running (`time.ran`, else `time.created`), once a read has said.
pub fn tool_ran(metadata: &Value) -> Option<i64> {
    metadata[TOOL_RAN].as_i64()
}

pub(super) fn keep_tool_ran(metadata: &mut Value, time: &Value) {
    let Some(ran) = time["ran"].as_i64().or(time["created"].as_i64()) else { return };
    object(metadata)[TOOL_RAN] = ran.into();
}

/// A tool call's text result: what a running call has streamed so far (`metadata.output`), or
/// the text items of what a finished one returned, else what it streamed before it ended.
pub fn tool_output<'a>(status: &ToolStatus, metadata: &'a Value) -> Option<&'a str> {
    match status {
        ToolStatus::Running => metadata["output"].as_str(),
        _ => metadata[TOOL_OUTPUT].as_str().or_else(|| metadata["output"].as_str()),
    }
}

/// Keeps the text items of a tool result's `content` in `metadata`, dropping any duplicate
/// streamed `metadata["output"]` now superseded by the finished result (`tool_output` reads
/// `TOOL_OUTPUT` first for completed calls).
pub(super) fn keep_tool_output(metadata: &mut Value, content: &Value) {
    let texts: Vec<&str> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "text")
        .filter_map(|c| c["text"].as_str())
        .collect();
    if texts.is_empty() {
        return;
    }
    let m = object(metadata);
    m[TOOL_OUTPUT] = texts.join("\n").into();
    if let Some(obj) = m.as_object_mut() {
        obj.remove("output");
    }
}

/// Owned variant of [`keep_tool_output`]: moves a single text item's `String` buffer out of
/// `content` with zero copy, or joins multiple items into an exact-capacity `String`.
pub(super) fn keep_tool_output_owned(metadata: &mut Value, content: &mut Value) {
    let Some(items) = content.as_array_mut() else { return };
    let mut count = 0usize;
    let mut total_bytes = 0usize;
    let mut single_idx = 0usize;
    for (idx, c) in items.iter().enumerate() {
        if c["type"] == "text" && let Some(t) = c["text"].as_str() {
            count += 1;
            total_bytes = total_bytes.saturating_add(t.len());
            single_idx = idx;
        }
    }
    if count == 0 {
        return;
    }
    let joined = if count == 1 {
        match items[single_idx].get_mut("text").map(Value::take) {
            Some(Value::String(s)) => s,
            _ => return,
        }
    } else {
        let mut out = String::with_capacity(total_bytes.saturating_add(count - 1));
        let mut first = true;
        for c in items.iter() {
            if c["type"] == "text" && let Some(t) = c["text"].as_str() {
                if !first {
                    out.push('\n');
                }
                first = false;
                out.push_str(t);
            }
        }
        out
    };
    let m = object(metadata);
    m[TOOL_OUTPUT] = Value::String(joined);
    if let Some(obj) = m.as_object_mut() {
        obj.remove("output");
    }
}

/// Whether a `shell` call is a shell command run from the composer (a `shell` message).
pub fn shell_message(metadata: &Value) -> bool {
    metadata[SHELL_MESSAGE] == true
}

/// A `shell` message (`SessionMessageShell`) as the one-call step Desktop's
/// `SessionShellMessage` renders.
pub(super) fn shell_step(id: &str, m: &Value) -> super::Assistant {
    let status_str = m["status"].as_str().unwrap_or("running");
    let mut metadata = json!({
        "shellID": m["shellID"],
        "status": status_str,
        "exit": m["exit"],
        "truncated": m["output"]["truncated"],
        "output": m["output"]["output"].as_str().unwrap_or(""),
        SHELL_MESSAGE: true,
    });
    if status_str == "timeout" {
        metadata["timeout"] = true.into();
    }
    let input = json!({ "command": m["command"].as_str().unwrap_or("") });
    let title = super::tool_title("shell", &input);
    let status = if status_str == "running" { ToolStatus::Running } else { ToolStatus::Completed };
    let payload = ToolPayload::new("shell", input, metadata);
    super::Assistant {
        id: id.to_owned(),
        completed: m["time"]["completed"].as_i64(),
        created: m["time"]["created"].as_i64().unwrap_or(0),
        parts: vec![super::Part::Tool {
            id: id.to_owned(),
            name: "shell".into(),
            status,
            title,
            files: Vec::new(),
            payload,
        }]
        .into(),
        ..Default::default()
    }
}

/// Swaps in the server's newer `metadata`, keeping `TOOL_RAN`, `TOOL_OUTPUT`, and `TOOL_ERROR`.
pub(super) fn replace_tool_metadata(metadata: &mut Value, new: &Value) {
    let mut kept: [Option<(&str, Value)>; 3] = [None, None, None];
    let mut any = false;
    if let Some(obj) = metadata.as_object_mut() {
        for (slot, k) in kept.iter_mut().zip([TOOL_RAN, TOOL_OUTPUT, TOOL_ERROR]) {
            if let Some(v) = obj.remove(k) && !v.is_null() {
                *slot = Some((k, v));
                any = true;
            }
        }
    }
    *metadata = new.clone();
    if !any {
        return;
    }
    let m = object(metadata);
    for (k, v) in kept.into_iter().flatten() {
        m[k] = v;
    }
}

fn object(metadata: &mut Value) -> &mut Value {
    if !metadata.is_object() {
        *metadata = Value::Object(Default::default());
    }
    metadata
}
