//! Streaming Code Mode `metadata.toolCalls` extraction: pre-collapses up to
//! [`FLATTEN_THRESHOLD`] distinct inner calls without materializing `serde_json::Value` trees for
//! larger fan-out scripts, while recording exact counts for collapsed `Script` rows and activity
//! group labels.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value};

use super::ToolStatus;
use super::calls_scan::scan_input_json;
use super::summary::{InputScanResult, truncate_line};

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

pub(crate) fn shared_raw_json(s: &str) -> Arc<str> {
    static EMPTY_OBJ: OnceLock<Arc<str>> = OnceLock::new();
    static NULL_STR: OnceLock<Arc<str>> = OnceLock::new();
    match s {
        "{}" => Arc::clone(EMPTY_OBJ.get_or_init(|| Arc::from("{}"))),
        "null" => Arc::clone(NULL_STR.get_or_init(|| Arc::from("null"))),
        _ => Arc::from(s),
    }
}

/// One collapsed inner call (`1..=FLATTEN_THRESHOLD` distinct calls) retained as normalized compact
/// JSON (`Arc<str>`, independent of the parent `execute` metadata buffer and discarding unpicked
/// fields such as `Bun.write` file bodies).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollapsedCallSummary {
    pub tool: Box<str>,
    pub status: ToolStatus,
    pub count: u64,
    pub norm_input: Arc<str>,
    pub input_summary: InputScanResult,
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
pub(super) struct InnerQuickInput {
    pub(super) is_object: bool,
    pub(super) method: Option<Box<str>>,
    pub(super) command: Option<Box<str>>,
    pub(super) file_path: Option<Box<str>>,
    pub(super) raw_path: Option<Box<str>>,
}

impl InnerQuickInput {
    fn path(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path.as_deref().filter(|s| !s.is_empty()))
    }
}

fn first_trimmed_line(text: &str) -> Option<String> {
    let line = text.trim().lines().next().unwrap_or("").trim();
    (!line.is_empty()).then(|| truncate_line(line))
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
    last_raw: Option<(Box<str>, Box<str>)>,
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
        quick: Option<InnerQuickInput>,
        raw_input_json: Option<&str>,
    ) {
        self.script.total += 1;
        if raw_status == Some("error") {
            self.has_error_call = true;
        }
        let Some(tool_str) = raw_tool else { return };
        self.has_any_tool_str = true;
        let Some(status) = raw_status.and_then(inner_status) else { return };
        let quick = quick.unwrap_or_default();
        if tool_str == "shell"
            && status == ToolStatus::Running
            && let Some(cmd) = quick.command.as_deref()
        {
            self.running_shell_commands.push(cmd.into());
        }
        let norm_tool = normalize_codemode_tool_name(tool_str, quick.method.as_deref());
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
        self.record_group_call(tool_str, quick.method.as_deref(), quick.path());

        let Some(list) = &mut self.collapsed else { return };
        let in_str = if quick.is_object { raw_input_json.unwrap_or("{}") } else { "{}" };
        let merge_status = |prev: &mut CollapsedCallSummary| {
            prev.count += 1;
            prev.status = if prev.status == ToolStatus::Running || status == ToolStatus::Running {
                ToolStatus::Running
            } else {
                status.clone()
            };
        };
        if let Some((lt, li)) = &self.last_raw
            && lt.as_ref() == tool_str
            && li.as_ref() == in_str
            && let Some(prev) = list.last_mut()
        {
            merge_status(prev);
            return;
        }
        let norm_val = normalize_execute_input_str(tool_str, in_str);
        if let Some(prev) = list.last_mut()
            && prev.tool.as_ref() == norm_tool.as_ref()
            && crate::json::from_str::<Value>(&prev.norm_input).ok().as_ref() == Some(&norm_val)
        {
            merge_status(prev);
            self.last_raw = (in_str.len() <= 1024).then(|| (tool_str.into(), in_str.into()));
            return;
        }
        if list.len() >= FLATTEN_THRESHOLD {
            self.collapsed = None;
            self.last_raw = None;
            return;
        }
        let norm_raw = serde_json::to_string(&norm_val).unwrap_or_else(|_| "{}".into());
        let input_summary = scan_input_json(&norm_tool, &norm_raw);
        self.last_raw = (in_str.len() <= 1024).then(|| (tool_str.into(), in_str.into()));
        list.push(CollapsedCallSummary {
            tool: norm_tool.into_owned().into_boxed_str(),
            status,
            count: 1,
            norm_input: shared_raw_json(&norm_raw),
            input_summary,
        });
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

fn normalize_execute_input_str(raw_tool: &str, raw_input: &str) -> Value {
    let parsed = crate::json::from_str::<Value>(raw_input).ok();
    normalize_execute_input_value(raw_tool, parsed.as_ref().filter(|v| v.is_object()))
}

fn normalize_execute_input_value(raw_tool: &str, raw_input: Option<&Value>) -> Value {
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
        let prompt = input["prompt"].as_str().and_then(first_trimmed_line);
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