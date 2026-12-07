//! Streaming and `Value`-backed Code Mode `metadata.toolCalls` extraction: pre-collapses up to
//! [`FLATTEN_THRESHOLD`] distinct inner calls without materializing `serde_json::Value` trees for
//! larger fan-out scripts, while recording exact counts for collapsed `Script` rows and activity
//! group labels.

use std::borrow::Cow;
use std::collections::HashSet;

use serde_json::{Map, Value};

use super::ToolStatus;
use super::hash::{ObjectHasher, hash_str, hash_value};
use super::summary::{InputScanResult, scan_input_value, truncate_line};

/// Maximum distinct (post-dedup) inner calls flattened into synthetic timeline rows.
pub const FLATTEN_THRESHOLD: usize = 10;

pub const CODEMODE_SEARCH_TOOL: &str = "codemode_search";
pub const CODEMODE_LLM_TOOL: &str = "codemode_llm";

/// Canonical tool name after V1 rename normalization (`rules.ts` `renamed`).
pub fn current_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "task" => "subagent",
        "apply_patch" | "multiedit" => "patch",
        other => other,
    }
}

/// Splits a namespaced MCP/arbitrary tool name like `figma.get_frame` into `(namespace, method)`.
pub fn split_tool_namespace(name: &str) -> Option<(&str, &str)> {
    let dot = name.find('.')?;
    if dot == 0 || dot == name.len() - 1 {
        return None;
    }
    Some((&name[..dot], &name[dot + 1..]))
}

pub fn normalize_codemode_tool_name<'a>(raw_tool: &'a str, bun_method: Option<&str>) -> Cow<'a, str> {
    match raw_tool {
        "Bun" => match bun_method {
            Some("file") => Cow::Borrowed("read"),
            Some("write") => Cow::Borrowed("write"),
            Some("Glob" | "glob") => Cow::Borrowed("glob"),
            Some(m) => Cow::Owned(format!("Bun.{m}")),
            None => Cow::Borrowed("Bun"),
        },
        "fetch" => Cow::Borrowed("webfetch"),
        "search" => Cow::Borrowed(CODEMODE_SEARCH_TOOL),
        "agent" => Cow::Borrowed("subagent"),
        "llm" => Cow::Borrowed(CODEMODE_LLM_TOOL),
        other => Cow::Borrowed(current_tool_name(other)),
    }
}

pub(super) fn inner_status(s: &str) -> Option<ToolStatus> {
    match s {
        "running" => Some(ToolStatus::Running),
        "completed" => Some(ToolStatus::Completed),
        "error" => Some(ToolStatus::Error),
        _ => None,
    }
}

/// Subslice of an `Arc<str>` JSON buffer so collapsed inner calls share the parent tool's raw
/// `metadata` allocation without duplicating strings on parse or synthetic projection.
#[derive(Clone)]
pub struct RawJsonSlice {
    buf: std::sync::Arc<str>,
    start: usize,
    end: usize,
}

impl RawJsonSlice {
    pub(crate) fn empty_object() -> Self {
        static EMPTY: std::sync::OnceLock<std::sync::Arc<str>> = std::sync::OnceLock::new();
        let buf = std::sync::Arc::clone(EMPTY.get_or_init(|| std::sync::Arc::from("{}")));
        Self { buf, start: 0, end: 2 }
    }

    pub(crate) fn from_owned(s: &str) -> Self {
        if s == "{}" {
            return Self::empty_object();
        }
        let buf: std::sync::Arc<str> = std::sync::Arc::from(s);
        let end = buf.len();
        Self { buf, start: 0, end }
    }

    pub(crate) fn from_subslice(parent: &std::sync::Arc<str>, sub: &str) -> Self {
        if sub == "{}" {
            return Self::empty_object();
        }
        let base = parent.as_ptr() as usize;
        let sub_ptr = sub.as_ptr() as usize;
        if sub_ptr >= base {
            let start = sub_ptr - base;
            let end = start.saturating_add(sub.len());
            if parent.get(start..end) == Some(sub) {
                return Self { buf: std::sync::Arc::clone(parent), start, end };
            }
        }
        Self::from_owned(sub)
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.buf[self.start..self.end]
    }
}

impl std::fmt::Debug for RawJsonSlice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

impl PartialEq for RawJsonSlice {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for RawJsonSlice {}
/// One collapsed inner call (`1..=FLATTEN_THRESHOLD` distinct calls) retained in raw JSON form so
/// collapsed turns project and group flattened Code Mode calls without allocating `Value` maps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollapsedCallSummary {
    pub tool: Box<str>,
    pub raw_tool: Box<str>,
    pub status: ToolStatus,
    pub count: u64,
    pub norm_input_hash: u64,
    pub raw_input: RawJsonSlice,
    pub input_summary: InputScanResult,
}

impl CollapsedCallSummary {
    pub fn materialize_input(&self) -> Value {
        normalize_execute_input_str(&self.raw_tool, self.raw_input.as_str())
    }
}

/// Counts for `ScriptTool`'s collapsed subtitle (`script_summary` in `session-view`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteScriptCounts {
    pub total: usize,
    pub valid: usize,
    pub reads: usize,
    pub searches: usize,
    pub commands: usize,
    pub model_calls: usize,
    pub subagents: usize,
    pub edits: usize,
    pub namespaces: Box<[Box<str>]>,
}

/// Pre-aggregated facts for `activity::label`'s `record_script_calls` under `full_codemode`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteGroupFacts {
    pub any: bool,
    pub has_edit: bool,
    pub has_explore: bool,
    pub runs: usize,
    pub model_calls: usize,
    pub reads: Box<[Box<str>]>,
    pub searches: usize,
    pub web_searches: usize,
    pub pages: usize,
    pub skills: usize,
    pub tools: Box<[Box<str>]>,
}

/// Pre-extracted summary of an `execute` call's `metadata.toolCalls`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteSummary {
    /// True when `metadata.toolCalls` is a JSON array (even if empty).
    pub has_tool_calls_array: bool,
    pub has_any_tool_str: bool,
    pub has_error_call: bool,
    pub has_running_shell: bool,
    pub running_shell_commands: Box<[Box<str>]>,
    pub script: ExecuteScriptCounts,
    pub group: ExecuteGroupFacts,
    /// Present when distinct collapsed calls `<= FLATTEN_THRESHOLD`; `None` once exceeded.
    pub collapsed: Option<Box<[CollapsedCallSummary]>>,
}

#[derive(Default)]
pub(super) struct InnerInputMeta {
    pub(super) is_object: bool,
    pub(super) method: Option<Box<str>>,
    pub(super) has_method_key: bool,
    pub(super) method_hash: u64,
    pub(super) has_path_key: bool,
    pub(super) path_non_null: bool,
    pub(super) path_hash: u64,
    pub(super) path_str: Option<Box<str>>,
    pub(super) has_pattern_key: bool,
    pub(super) pattern_non_null: bool,
    pub(super) pattern_hash: u64,
    pub(super) pattern_str: Option<Box<str>>,
    pub(super) has_url_key: bool,
    pub(super) url_hash: u64,
    pub(super) label_trimmed: Option<Box<str>>,
    pub(super) prompt_first_line: Option<Box<str>>,
    pub(super) obj_without_desc: Option<ObjectHasher>,
    pub(super) scan: InputScanResult,
}

pub(super) fn first_trimmed_line(text: &str) -> Option<Box<str>> {
    let line = text.trim().lines().next().unwrap_or("").trim();
    (!line.is_empty()).then(|| truncate_line(line).into_boxed_str())
}

fn normalized_summary_and_hash(raw_tool: &str, m: &InnerInputMeta) -> (InputScanResult, u64) {
    if !m.is_object {
        let oh = ObjectHasher::new();
        return (
            InputScanResult { input_hash: oh.finish(), empty_input: true, ..Default::default() },
            oh.finish(),
        );
    }
    match raw_tool {
        "Bun" => match m.method.as_deref() {
            Some("file" | "write") => {
                let mut oh = ObjectHasher::new();
                if m.has_path_key {
                    oh.insert("path", m.path_hash);
                }
                let h = oh.finish();
                let out = InputScanResult {
                    input_hash: h,
                    empty_input: !m.has_path_key,
                    raw_path: m.path_str.clone(),
                    ..Default::default()
                };
                (out, h)
            }
            Some("Glob" | "glob") => {
                let mut oh = ObjectHasher::new();
                let (has_pat, pat_hash, pat_str) = if m.pattern_non_null {
                    (true, m.pattern_hash, m.pattern_str.clone())
                } else if m.path_non_null {
                    (true, m.path_hash, m.path_str.clone())
                } else {
                    (false, 0, None)
                };
                if has_pat {
                    oh.insert("pattern", pat_hash);
                }
                let h = oh.finish();
                let out = InputScanResult {
                    input_hash: h,
                    empty_input: !has_pat,
                    pattern: pat_str,
                    ..Default::default()
                };
                (out, h)
            }
            _ => (m.scan.clone(), m.scan.input_hash),
        },
        "fetch" => {
            let mut oh = ObjectHasher::new();
            if m.has_url_key {
                oh.insert("url", m.url_hash);
            }
            if m.has_method_key {
                oh.insert("method", m.method_hash);
            }
            let h = oh.finish();
            let out = InputScanResult {
                input_hash: h,
                empty_input: !m.has_url_key && !m.has_method_key,
                url: m.scan.url.clone(),
                ..Default::default()
            };
            (out, h)
        }
        "agent" => {
            let override_desc = m.label_trimmed.clone().or_else(|| m.prompt_first_line.clone());
            if let (Some(desc), Some(mut oh)) = (override_desc, m.obj_without_desc) {
                oh.insert("description", hash_str(&desc));
                let h = oh.finish();
                let mut out = m.scan.clone();
                out.input_hash = h;
                out.empty_input = false;
                out.description = Some(desc);
                (out, h)
            } else {
                (m.scan.clone(), m.scan.input_hash)
            }
        }
        _ => (m.scan.clone(), m.scan.input_hash),
    }
}

fn inspect_inner_input_value(raw_tool: &str, raw_input: Option<&Value>) -> InnerInputMeta {
    let Some(obj) = raw_input.and_then(Value::as_object) else {
        return InnerInputMeta::default();
    };
    let val = raw_input.unwrap_or(&Value::Null);
    let mut meta = InnerInputMeta { is_object: true, ..Default::default() };
    if let Some(v) = obj.get("method") {
        meta.has_method_key = true;
        meta.method_hash = hash_value(v);
        meta.method = v.as_str().map(Box::from);
    }
    if let Some(v) = obj.get("path") {
        meta.has_path_key = true;
        meta.path_non_null = !v.is_null();
        meta.path_hash = hash_value(v);
        meta.path_str = v.as_str().map(Box::from);
    }
    if let Some(v) = obj.get("pattern") {
        meta.has_pattern_key = true;
        meta.pattern_non_null = !v.is_null();
        meta.pattern_hash = hash_value(v);
        meta.pattern_str = v.as_str().map(Box::from);
    }
    if let Some(v) = obj.get("url") {
        meta.has_url_key = true;
        meta.url_hash = hash_value(v);
    }
    if raw_tool == "agent" {
        let mut oh = ObjectHasher::new();
        for (k, v) in obj {
            if k != "description" {
                oh.insert(k, hash_value(v));
            }
        }
        meta.obj_without_desc = Some(oh);
        meta.label_trimmed = obj.get("label").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
        meta.prompt_first_line = obj.get("prompt").and_then(Value::as_str).and_then(first_trimmed_line);
    }
    let norm_tool = normalize_codemode_tool_name(raw_tool, meta.method.as_deref());
    meta.scan = scan_input_value(&norm_tool, val);
    meta
}

#[derive(Default)]
pub(crate) struct ExecuteSummaryBuilder {
    has_any_tool_str: bool,
    has_error_call: bool,
    has_running_shell: bool,
    running_shell_commands: Vec<Box<str>>,
    pub(crate) script: ExecuteScriptCounts,
    namespaces: Vec<Box<str>>,
    group_any: bool,
    group_has_edit: bool,
    group_has_explore: bool,
    group_runs: usize,
    group_model_calls: usize,
    group_reads: Vec<Box<str>>,
    seen_group_reads: HashSet<Box<str>>,
    group_searches: usize,
    group_web_searches: usize,
    group_pages: usize,
    group_skills: usize,
    group_tools: Vec<Box<str>>,
    seen_group_tools: HashSet<Box<str>>,
    pub(super) collapsed: Option<Vec<CollapsedCallSummary>>,
}

impl ExecuteSummaryBuilder {
    pub(crate) fn new() -> Self {
        Self { collapsed: Some(Vec::new()), ..Default::default() }
    }

    fn record_group_call(&mut self, raw_tool: &str, method: Option<&str>, path: Option<&str>) {
        let mapped = if raw_tool == "Bun" {
            match method {
                Some("write") => "edit",
                Some("file") => "read",
                _ => return,
            }
        } else {
            raw_tool
        };
        self.group_any = true;
        let current = current_tool_name(mapped);
        match current {
            "edit" | "write" | "patch" => self.group_has_edit = true,
            "shell" | "execute" => self.group_runs += 1,
            "read" => {
                self.group_has_explore = true;
                if let Some(p) = path.filter(|s| !s.is_empty()) && !self.seen_group_reads.contains(p) {
                    let b: Box<str> = p.into();
                    self.seen_group_reads.insert(b.clone());
                    self.group_reads.push(b);
                }
            }
            "list" | "glob" | "grep" | CODEMODE_SEARCH_TOOL => {
                self.group_has_explore = true;
                self.group_searches += 1;
            }
            "websearch" => {
                self.group_has_explore = true;
                self.group_web_searches += 1;
            }
            "webfetch" => {
                self.group_has_explore = true;
                self.group_pages += 1;
            }
            "skill" => {
                self.group_has_explore = true;
                self.group_skills += 1;
            }
            CODEMODE_LLM_TOOL => self.group_model_calls += 1,
            other => {
                if !self.seen_group_tools.contains(other) {
                    let b: Box<str> = other.into();
                    self.seen_group_tools.insert(b.clone());
                    self.group_tools.push(b);
                }
            }
        }
    }

    pub(super) fn push_call(
        &mut self,
        raw_tool: Option<&str>,
        raw_status: Option<&str>,
        meta: Option<InnerInputMeta>,
        raw_input_json: Option<&str>,
        parent_buf: Option<&std::sync::Arc<str>>,
    ) {
        self.script.total += 1;
        if raw_status == Some("error") {
            self.has_error_call = true;
        }
        let Some(tool_str) = raw_tool else { return };
        self.has_any_tool_str = true;
        let Some(status) = raw_status.and_then(inner_status) else { return };
        let meta = meta.unwrap_or_default();
        if tool_str == "shell" && status == ToolStatus::Running && let Some(cmd) = meta.scan.command.as_deref() {
            self.running_shell_commands.push(cmd.into());
        }
        let norm_tool = normalize_codemode_tool_name(tool_str, meta.method.as_deref());
        if norm_tool == "shell" && status == ToolStatus::Running {
            self.has_running_shell = true;
        }
        self.script.valid += 1;
        match norm_tool.as_ref() {
            "read" => self.script.reads += 1,
            "glob" | "grep" | "list" | CODEMODE_SEARCH_TOOL => self.script.searches += 1,
            "shell" => self.script.commands += 1,
            CODEMODE_LLM_TOOL => self.script.model_calls += 1,
            "subagent" => self.script.subagents += 1,
            "edit" | "write" | "patch" => self.script.edits += 1,
            other => {
                if let Some((ns, _)) = split_tool_namespace(other)
                    && !self.namespaces.iter().any(|s| s.as_ref() == ns)
                {
                    self.namespaces.push(ns.into());
                }
            }
        }
        self.record_group_call(tool_str, meta.method.as_deref(), meta.scan.path());

        let Some(list) = &mut self.collapsed else { return };
        let (norm_scan, norm_hash) = normalized_summary_and_hash(tool_str, &meta);
        let in_str = if meta.is_object { raw_input_json.unwrap_or("{}") } else { "{}" };
        if let Some(prev) = list.last_mut()
            && prev.tool.as_ref() == norm_tool.as_ref()
            && prev.norm_input_hash == norm_hash
            && ((prev.raw_tool.as_ref() == tool_str && prev.raw_input.as_str() == in_str)
                || prev.materialize_input() == normalize_execute_input_str(tool_str, in_str))
        {
            prev.count += 1;
            prev.status = if prev.status == ToolStatus::Running || status == ToolStatus::Running {
                ToolStatus::Running
            } else {
                status
            };
            return;
        }
        if list.len() >= FLATTEN_THRESHOLD {
            self.collapsed = None;
            return;
        }
        let slice = match parent_buf {
            Some(buf) => RawJsonSlice::from_subslice(buf, in_str),
            None => RawJsonSlice::from_owned(in_str),
        };
        list.push(CollapsedCallSummary {
            tool: norm_tool.into_owned().into_boxed_str(),
            raw_tool: tool_str.into(),
            status,
            count: 1,
            norm_input_hash: norm_hash,
            raw_input: slice,
            input_summary: norm_scan,
        });
    }

    pub(crate) fn push_decoded_call(
        &mut self,
        raw_tool: Option<&str>,
        raw_status: Option<&str>,
        raw_in: Option<&Value>,
    ) {
        if raw_tool.is_none() || raw_status.and_then(inner_status).is_none() {
            self.push_call(raw_tool, raw_status, None, None, None);
            return;
        }
        let raw_in = raw_in.filter(|v| v.is_object());
        let meta = inspect_inner_input_value(raw_tool.unwrap_or(""), raw_in);
        let raw_json = if self.collapsed.is_some() {
            raw_in.and_then(|v| serde_json::to_string(v).ok())
        } else {
            None
        };
        self.push_call(raw_tool, raw_status, Some(meta), raw_json.as_deref(), None);
    }

    pub(crate) fn push_value_item(&mut self, item: &Value) {
        let Some(obj) = item.as_object() else {
            self.script.total += 1;
            return;
        };
        self.push_decoded_call(
            obj.get("tool").and_then(Value::as_str),
            obj.get("status").and_then(Value::as_str),
            obj.get("input"),
        );
    }

    pub(crate) fn finish(mut self) -> ExecuteSummary {
        self.script.namespaces = self.namespaces.into_boxed_slice();
        ExecuteSummary {
            has_tool_calls_array: true,
            has_any_tool_str: self.has_any_tool_str,
            has_error_call: self.has_error_call,
            has_running_shell: self.has_running_shell,
            running_shell_commands: self.running_shell_commands.into_boxed_slice(),
            script: self.script,
            group: ExecuteGroupFacts {
                any: self.group_any,
                has_edit: self.group_has_edit,
                has_explore: self.group_has_explore,
                runs: self.group_runs,
                model_calls: self.group_model_calls,
                reads: self.group_reads.into_boxed_slice(),
                searches: self.group_searches,
                web_searches: self.group_web_searches,
                pages: self.group_pages,
                skills: self.group_skills,
                tools: self.group_tools.into_boxed_slice(),
            },
            collapsed: self.collapsed.map(Vec::into_boxed_slice),
        }
    }
}

pub fn normalize_execute_input_str(raw_tool: &str, raw_input: &str) -> Value {
    let parsed = crate::json::from_str::<Value>(raw_input).ok();
    normalize_execute_input_value(raw_tool, parsed.as_ref().filter(|v| v.is_object()))
}

pub fn normalize_execute_input_value(raw_tool: &str, raw_input: Option<&Value>) -> Value {
    let Some(input) = raw_input.filter(|v| v.is_object()) else {
        return Value::Object(Map::new());
    };
    if raw_tool == "Bun" {
        return match input["method"].as_str() {
            Some("file" | "write") => pick_json(input, &["path"]),
            Some("Glob" | "glob") => {
                let mut m = Map::new();
                if let Some(pat) = input.get("pattern").or_else(|| input.get("path")).filter(|v| !v.is_null()) {
                    m.insert("pattern".into(), pat.clone());
                }
                Value::Object(m)
            }
            _ => input.clone(),
        };
    }
    if raw_tool == "fetch" {
        return pick_json(input, &["url", "method"]);
    }
    if raw_tool == "agent" {
        let label = input["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let prompt = input["prompt"].as_str().and_then(|t| first_trimmed_line(t).map(String::from));
        let mut agent_input = input.clone();
        if let Some(desc) = label.or(prompt)
            && let Some(m) = agent_input.as_object_mut()
        {
            m.insert("description".into(), Value::String(desc));
        }
        return agent_input;
    }
    input.clone()
}

fn pick_json(input: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    if let Some(obj) = input.as_object() {
        for &k in keys {
            if let Some(v) = obj.get(k) {
                out.insert(k.to_owned(), v.clone());
            }
        }
    }
    Value::Object(out)
}
