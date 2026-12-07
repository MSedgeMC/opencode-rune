//! Tool-call payload storage (`ToolPayload`: compact raw JSON + pre-extracted [`ToolSummary`],
//! materializing `serde_json::Value` on demand without retaining parsed `Value` caches) and
//! OpenCode metadata conventions (`opencode-kit.error`, `opencode-kit.ran`, `opencode-kit.output`,
//! `opencode-kit.shellMessage`).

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
    ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, current_tool_name,
    normalize_codemode_tool_name, normalize_execute_input_str, normalize_execute_input_value,
    split_tool_namespace,
};
pub use summary::{
    CustomInputSummary, FileChangeStatus, InputScanResult, ToolDiagnosticSummary, ToolFileSummary,
    ToolSummary,
};

/// Where a failed tool call's error message is kept in its `metadata`.
pub(super) const TOOL_ERROR: &str = "opencode-kit.error";

/// Where a tool call's start, in Unix milliseconds, is kept in its `metadata`.
pub(super) const TOOL_RAN: &str = "opencode-kit.ran";

/// Where a finished tool call's text result is kept in its `metadata`.
pub(super) const TOOL_OUTPUT: &str = "opencode-kit.output";

/// Where a composer shell command's call is marked in its `metadata` (see [`shell_message`]).
pub(super) const SHELL_MESSAGE: &str = "opencode-kit.shellMessage";

pub(super) enum RawInput {
    Json(Box<str>),
    Synthetic {
        raw_tool: Box<str>,
        raw_input: Arc<str>,
    },
}

impl PartialEq for RawInput {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Json(a), Self::Json(b)) => a == b,
            (
                Self::Synthetic { raw_tool: at, raw_input: ai },
                Self::Synthetic { raw_tool: bt, raw_input: bi },
            ) => at == bt && ai == bi,
            _ => false,
        }
    }
}

struct ToolPayloadInner {
    summary: ToolSummary,
    input: RawInput,
    metadata: Box<str>,
    content_output: Option<Box<str>>,
    meta_output: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
}

impl ToolPayloadInner {
    fn materialize_input(&self) -> Value {
        match &self.input {
            RawInput::Json(raw) => crate::json::from_str(raw).unwrap_or(Value::Null),
            RawInput::Synthetic { raw_tool, raw_input } => {
                normalize_execute_input_str(raw_tool, raw_input)
            }
        }
    }

    fn materialize_metadata(&self) -> Value {
        let mut m = crate::json::from_str(&self.metadata).unwrap_or(Value::Null);
        if let Some(err) = self.wire_error.as_deref() {
            object(&mut m)[TOOL_ERROR] = Value::String(err.to_owned());
        }
        if let Some(out) = self.content_output.as_deref() {
            let obj = object(&mut m);
            obj[TOOL_OUTPUT] = Value::String(out.to_owned());
            if let Some(map) = obj.as_object_mut() {
                map.remove("output");
            }
        } else if let Some(out) = self.meta_output.as_deref() {
            object(&mut m)["output"] = Value::String(out.to_owned());
        }
        if let Some(ran) = self.wire_ran {
            object(&mut m)[TOOL_RAN] = Value::from(ran);
        }
        m
    }
}

/// Shareable (`Arc`-backed) tool payload holding a pre-extracted [`ToolSummary`] alongside compact
/// raw JSON slices (`"output"` stored once and spliced out of `metadata`).
#[derive(Clone)]
pub struct ToolPayload(Arc<ToolPayloadInner>);

impl std::fmt::Debug for ToolPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolPayload")
            .field("input_hash", &self.0.summary.input_hash())
            .field("metadata_hash", &self.0.summary.metadata_hash)
            .finish()
    }
}

impl Default for ToolPayload {
    fn default() -> Self {
        static EMPTY: OnceLock<ToolPayload> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::from_wire("", "null", "null", None, None, None).1)
            .clone()
    }
}

impl PartialEq for ToolPayload {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (&*self.0, &*other.0);
        if a.summary.input_hash() != b.summary.input_hash()
            || a.summary.metadata_hash != b.summary.metadata_hash
        {
            return false;
        }
        if a.input == b.input
            && a.metadata == b.metadata
            && a.wire_error == b.wire_error
            && a.wire_ran == b.wire_ran
            && a.content_output == b.content_output
            && a.meta_output == b.meta_output
        {
            return true;
        }
        a.materialize_input() == b.materialize_input()
            && a.materialize_metadata() == b.materialize_metadata()
    }
}

impl ToolPayload {
    pub fn new(name: &str, input: Value, metadata: Value) -> Self {
        let input_raw = serde_json::to_string(&input).unwrap_or_else(|_| "null".into());
        let vm = split_virtual_metadata(metadata);
        Self::from_preview(name, &input_raw, &vm.meta_raw, vm.content_out, vm.meta_out, vm.err, vm.ran).1
    }

    pub(super) fn from_wire(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> (String, Self) {
        Self::from_preview(name, input_raw, metadata_raw, content_output, None, error, ran)
    }

    pub(super) fn from_preview(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> (String, Self) {
        let (title, scanned) = wire_scan::summarize_wire_json(
            name,
            input_raw,
            metadata_raw,
            content_output,
            meta_output,
            error.clone(),
            ran,
        );
        let payload = Self(Arc::new(ToolPayloadInner {
            summary: scanned.summary,
            input: RawInput::Json(input_raw.into()),
            metadata: scanned.metadata_raw,
            content_output: scanned.content_output,
            meta_output: scanned.meta_output,
            wire_error: error,
            wire_ran: ran,
        }));
        (title, payload)
    }

    pub fn from_synthetic(
        call: &CollapsedCallSummary,
        parent_id: &str,
        call_error: Option<String>,
    ) -> Self {
        let is_completed_subagent =
            call.tool.as_ref() == "subagent" && call.status == ToolStatus::Completed;
        let mut meta = Map::with_capacity(4);
        meta.insert("fromExecute".into(), Value::Bool(true));
        meta.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
        if call.count > 1 {
            meta.insert("repeatCount".into(), Value::Number(call.count.into()));
        }
        if is_completed_subagent {
            meta.insert("status".into(), Value::String("completed".into()));
        }
        let meta_raw = serde_json::to_string(&Value::Object(meta)).unwrap_or_else(|_| "{}".into());
        let err_box = call_error.map(String::into_boxed_str);
        let scanned = wire_scan::scan_metadata_with_input(
            call.input_summary.clone(),
            &meta_raw,
            None,
            None,
            err_box.clone(),
            None,
        );
        Self(Arc::new(ToolPayloadInner {
            summary: scanned.summary,
            input: RawInput::Synthetic {
                raw_tool: call.raw_tool.clone(),
                raw_input: Arc::clone(&call.raw_input),
            },
            metadata: scanned.metadata_raw,
            content_output: None,
            meta_output: None,
            wire_error: err_box,
            wire_ran: None,
        }))
    }

    pub fn from_synthetic_script_error(parent_id: &str, error: &str) -> Self {
        let mut meta = tool_error_metadata(error);
        meta["fromExecute"] = Value::Bool(true);
        meta["sourceCallID"] = Value::String(parent_id.to_owned());
        meta["scriptError"] = Value::Bool(true);
        Self::new("execute", json!({}), meta)
    }

    pub fn title(&self, name: &str) -> String {
        summary::tool_title_from_scan(name, &self.0.summary.input)
    }

    #[inline]
    pub fn summary(&self) -> &ToolSummary {
        &self.0.summary
    }

    #[inline]
    pub fn input_hash(&self) -> u64 {
        self.0.summary.input_hash()
    }

    #[inline]
    pub fn metadata_hash(&self) -> u64 {
        self.0.summary.metadata_hash
    }

    pub fn output(&self, status: &ToolStatus) -> Option<&str> {
        match status {
            ToolStatus::Running => self.0.meta_output.as_deref(),
            _ => self.0.content_output.as_deref().or(self.0.meta_output.as_deref()),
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

    /// Materializes `input` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn input(&self) -> Value {
        self.0.materialize_input()
    }

    /// Materializes `metadata` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn metadata(&self) -> Value {
        self.0.materialize_metadata()
    }

    /// Targeted streaming extraction of `metadata.files[raw_index].patch` without building `Value`.
    pub fn file_patch(&self, raw_index: usize) -> Option<String> {
        wire_scan::extract_file_patch(&self.0.metadata, raw_index)
    }

    pub(super) fn write_preview(&self, w: &mut super::preview::W) {
        match &self.0.input {
            RawInput::Json(s) => w.s(s),
            RawInput::Synthetic { .. } => {
                let s = serde_json::to_string(&self.0.materialize_input()).unwrap_or_else(|_| "{}".into());
                w.s(&s);
            }
        }
        w.s(&self.0.metadata);
        w.os(self.0.content_output.as_deref());
        w.os(self.0.meta_output.as_deref());
        w.os(self.0.wire_error.as_deref());
        w.oi(self.0.wire_ran);
    }

    fn rebuild_metadata(
        &mut self,
        meta_raw: &str,
        content_out: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) {
        self.rebuild_metadata_full(meta_raw, content_out, None, error, ran);
    }

    fn rebuild_metadata_full(
        &mut self,
        meta_raw: &str,
        content_out: Option<Box<str>>,
        meta_out: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) {
        let scanned = wire_scan::scan_metadata_with_input(
            self.0.summary.input.clone(),
            meta_raw,
            content_out,
            meta_out,
            error.clone(),
            ran,
        );
        let input = match &self.0.input {
            RawInput::Json(s) => RawInput::Json(s.clone()),
            RawInput::Synthetic { raw_tool, raw_input } => RawInput::Synthetic {
                raw_tool: raw_tool.clone(),
                raw_input: Arc::clone(raw_input),
            },
        };
        *self = Self(Arc::new(ToolPayloadInner {
            summary: scanned.summary,
            input,
            metadata: scanned.metadata_raw,
            content_output: scanned.content_output,
            meta_output: scanned.meta_output,
            wire_error: error,
            wire_ran: ran,
        }));
    }

    /// Mutates `(input, metadata)` and refreshes `summary`.
    pub fn update(&mut self, name: &str, f: impl FnOnce(&mut Value, &mut Value)) {
        let mut inp = self.input();
        let mut meta = self.metadata();
        f(&mut inp, &mut meta);
        *self = Self::new(name, inp, meta);
    }

    /// Mutates `metadata` without re-parsing or re-scanning `input`.
    pub fn update_metadata(&mut self, _name: &str, f: impl FnOnce(&mut Value)) {
        let mut meta = self.metadata();
        f(&mut meta);
        let vm = split_virtual_metadata(meta);
        self.rebuild_metadata_full(&vm.meta_raw, vm.content_out, vm.meta_out, vm.err, vm.ran);
    }

    pub(super) fn set_called(&mut self, name: &str, new_input: Value, now: i64) -> String {
        let input_raw = serde_json::to_string(&new_input).unwrap_or_else(|_| "null".into());
        let (title, next) = Self::from_preview(
            name,
            &input_raw,
            &self.0.metadata,
            self.0.content_output.clone(),
            self.0.meta_output.clone(),
            self.0.wire_error.clone(),
            Some(now),
        );
        *self = next;
        title
    }

    /// SSE `session.tool.progress` hot path: scans only the incoming `new_meta`, reusing the
    /// existing `input` slice, `InputScanResult`, and `opencode-kit.*` virtual fields.
    pub(super) fn replace_metadata(&mut self, new_meta: &Value) {
        let meta_raw = serde_json::to_string(new_meta).unwrap_or_else(|_| "null".into());
        let content_out = self.0.content_output.clone();
        let err = self.0.summary.error.clone();
        let ran = self.0.summary.ran;
        self.rebuild_metadata(&meta_raw, content_out, err, ran);
    }

    pub(super) fn finish_call(
        &mut self,
        new_meta: Option<&Value>,
        err: Option<&Value>,
        content: &Value,
    ) {
        let err_box = err
            .and_then(|e| e["message"].as_str().or_else(|| e.as_str()))
            .map(Box::from)
            .or_else(|| self.0.summary.error.clone());
        let content_out = extract_tool_output(content).or_else(|| self.0.content_output.clone());
        let ran = self.0.summary.ran;
        match new_meta {
            Some(nm) => {
                let meta_raw = serde_json::to_string(nm).unwrap_or_else(|_| "null".into());
                self.rebuild_metadata(&meta_raw, content_out, err_box, ran);
            }
            None => {
                let prev_meta = self.0.metadata.clone();
                let scanned = wire_scan::scan_metadata_with_input(
                    self.0.summary.input.clone(),
                    &prev_meta,
                    content_out,
                    self.0.meta_output.clone(),
                    err_box.clone(),
                    ran,
                );
                let input = match &self.0.input {
                    RawInput::Json(s) => RawInput::Json(s.clone()),
                    RawInput::Synthetic { raw_tool, raw_input } => RawInput::Synthetic {
                        raw_tool: raw_tool.clone(),
                        raw_input: Arc::clone(raw_input),
                    },
                };
                *self = Self(Arc::new(ToolPayloadInner {
                    summary: scanned.summary,
                    input,
                    metadata: scanned.metadata_raw,
                    content_output: scanned.content_output,
                    meta_output: scanned.meta_output,
                    wire_error: err_box,
                    wire_ran: ran,
                }));
            }
        }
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

fn extract_tool_output(content: &Value) -> Option<Box<str>> {
    let texts: Vec<&str> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "text")
        .filter_map(|c| c["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n").into_boxed_str())
}

/// Keeps the text items of a tool result's `content` in `metadata`, dropping any duplicate
/// streamed `metadata["output"]` now superseded by the finished result (`tool_output` reads
/// `TOOL_OUTPUT` first for completed calls).
pub(super) fn keep_tool_output(metadata: &mut Value, content: &Value) {
    let Some(joined) = extract_tool_output(content) else { return };
    let m = object(metadata);
    m[TOOL_OUTPUT] = Value::String(joined.into_string());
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
    let status = if status_str == "running" { ToolStatus::Running } else { ToolStatus::Completed };
    let payload = ToolPayload::new("shell", input, metadata);
    let title = payload.title("shell");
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

fn object(metadata: &mut Value) -> &mut Value {
    if !metadata.is_object() {
        *metadata = Value::Object(Default::default());
    }
    metadata
}
struct VirtualMetadata {
    meta_raw: String,
    content_out: Option<Box<str>>,
    meta_out: Option<Box<str>>,
    err: Option<Box<str>>,
    ran: Option<i64>,
}

fn split_virtual_metadata(mut metadata: Value) -> VirtualMetadata {
    let mut content_out = None;
    let mut meta_out = None;
    let mut err = None;
    let mut ran = None;
    if let Some(obj) = metadata.as_object_mut() {
        if let Some(v) = obj.remove(TOOL_OUTPUT) {
            match v {
                Value::String(s) => content_out = Some(s.into_boxed_str()),
                other => {
                    obj.insert(TOOL_OUTPUT.into(), other);
                }
            }
        }
        if content_out.is_some() {
            obj.remove("output");
        } else if let Some(v) = obj.remove("output") {
            match v {
                Value::String(s) => meta_out = Some(s.into_boxed_str()),
                other => {
                    obj.insert("output".into(), other);
                }
            }
        }
        if let Some(v) = obj.remove(TOOL_ERROR) {
            match v {
                Value::String(s) => err = Some(s.into_boxed_str()),
                other => {
                    obj.insert(TOOL_ERROR.into(), other);
                }
            }
        }
        if let Some(v) = obj.remove(TOOL_RAN) {
            match v.as_i64() {
                Some(r) => ran = Some(r),
                None => {
                    obj.insert(TOOL_RAN.into(), v);
                }
            }
        }
    }
    let meta_raw = serde_json::to_string(&metadata).unwrap_or_else(|_| "null".into());
    VirtualMetadata { meta_raw, content_out, meta_out, err, ran }
}