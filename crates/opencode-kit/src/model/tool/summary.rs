//! Pre-extracted header and timeline-projection summary for [`super::ToolPayload`], built in one
//! streaming pass so collapsed rows, turn folding, activity labels, structural hashes, and
//! background scans never expand raw `input` or `metadata` JSON into `serde_json::Value` trees.

use std::borrow::Cow;

use serde_json::Value;

use super::codemode::{CollapsedCallSummary, ExecuteSummary, ExecuteSummaryBuilder};
use super::hash::{hash_synthetic_metadata, hash_value};
use super::{SHELL_MESSAGE, TOOL_ERROR, TOOL_RAN, ToolStatus};

pub(crate) fn count_write_lines(content: &str) -> Option<u64> {
    if content.is_empty() {
        return None;
    }
    let newlines = content.bytes().filter(|&b| b == b'\n').count();
    Some((newlines + 1 - usize::from(content.ends_with('\n'))) as u64)
}

pub(crate) fn truncate_line(line: &str) -> String {
    if line.chars().count() > 120 {
        line.chars().take(119).collect::<String>() + "…"
    } else {
        line.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileChangeStatus {
    Added,
    Deleted,
    Modified,
}

impl FileChangeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Modified => "modified",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        match s {
            "added" => Some(Self::Added),
            "deleted" => Some(Self::Deleted),
            "modified" => Some(Self::Modified),
            _ => None,
        }
    }
}

/// Compact summary of one entry in `metadata.files` without its `patch` diff text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFileSummary {
    pub raw_index: usize,
    pub file: Box<str>,
    pub additions: u64,
    pub deletions: u64,
    pub status: Option<FileChangeStatus>,
    pub has_patch: bool,
    /// Matches `activity::rules::decodes(f)` for Code Mode `script_changes`.
    pub script_valid: bool,
    /// Matches `tools::files::changed(c, f)` for `draws_card`.
    pub patch_card: bool,
}

impl ToolFileSummary {
    pub fn is_card(&self) -> bool {
        self.has_patch && (self.additions > 0 || self.deletions > 0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputScanResult {
    pub input_hash: u64,
    pub empty_input: bool,
    pub file_path: Option<Box<str>>,
    pub raw_path: Option<Box<str>>,
    pub command: Option<Box<str>>,
    pub description: Option<Box<str>>,
    pub pattern: Option<Box<str>>,
    pub prompt_title_line: Option<Box<str>>,
    pub url: Option<Box<str>>,
    pub input_name: Option<Box<str>>,
    pub input_id: Option<Box<str>>,
    pub raw_agent: Option<Box<str>>,
    pub raw_subagent_type: Option<Box<str>>,
    pub input_session_id: Option<Box<str>>,
    pub input_background: Option<bool>,
    pub has_code: bool,
    pub code_first_line: Option<Box<str>>,
    pub input_draws_card: bool,
    pub write_lines: Option<u64>,
}

impl InputScanResult {
    /// Non-empty `filePath`, else non-empty `path` (`tools::path`).
    pub fn path(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path.as_deref().filter(|s| !s.is_empty()))
    }

    /// Raw `filePath`, else raw `path` (preserving empty `"filePath": ""` for `tool_title` / `step_of`).
    pub fn raw_file_or_path(&self) -> Option<&str> {
        self.file_path.as_deref().or(self.raw_path.as_deref())
    }
}

/// Complete collapsed/projection summary for a [`super::ToolPayload`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolSummary {
    pub input_hash: u64,
    pub metadata_hash: u64,
    pub empty_input: bool,
    pub file_path: Option<Box<str>>,
    pub raw_path: Option<Box<str>>,
    pub command: Option<Box<str>>,
    pub description: Option<Box<str>>,
    pub pattern: Option<Box<str>>,
    pub url: Option<Box<str>>,
    pub input_name: Option<Box<str>>,
    pub input_id: Option<Box<str>>,
    pub raw_agent: Option<Box<str>>,
    pub raw_subagent_type: Option<Box<str>>,
    pub input_session_id: Option<Box<str>>,
    pub input_background: Option<bool>,
    pub has_code: bool,
    pub code_first_line: Option<Box<str>>,
    pub input_draws_card: bool,
    pub write_lines: Option<u64>,

    pub error: Option<Box<str>>,
    pub ran: Option<i64>,
    pub shell_message: bool,
    pub meta_session_id: Option<Box<str>>,
    pub shell_id: Option<Box<str>>,
    pub job_id: Option<Box<str>>,
    pub has_job_id_key: bool,
    pub job_id_non_null: bool,
    pub meta_status: Option<Box<str>>,
    pub meta_name: Option<Box<str>>,
    pub meta_command: Option<Box<str>>,
    pub exit: Option<i64>,
    pub timeout: bool,
    pub interrupted: bool,
    pub truncated: bool,
    pub has_diagnostics: bool,
    pub meta_error: Option<bool>,
    pub meta_background: Option<bool>,
    pub repeat_count: Option<u64>,
    pub from_execute: bool,
    pub source_call_id: Option<Box<str>>,
    pub script_error: bool,
    pub loaded_len: Option<usize>,
    pub has_loaded_str: bool,
    pub files_len: Option<usize>,
    pub files: Box<[ToolFileSummary]>,
    pub execute: Option<Box<ExecuteSummary>>,
}

impl ToolSummary {
    pub fn path(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path.as_deref().filter(|s| !s.is_empty()))
    }

    pub fn raw_file_or_path(&self) -> Option<&str> {
        self.file_path.as_deref().or(self.raw_path.as_deref())
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn pattern(&self) -> Option<&str> {
        self.pattern.as_deref()
    }

    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub fn input_name(&self) -> Option<&str> {
        self.input_name.as_deref()
    }

    pub fn input_id(&self) -> Option<&str> {
        self.input_id.as_deref()
    }

    /// Non-empty `input["agent"]`, else non-empty `input["subagent_type"]` (`events::tool_event`).
    pub fn agent_non_empty(&self) -> Option<&str> {
        self.raw_agent
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_subagent_type.as_deref().filter(|s| !s.is_empty()))
    }

    /// `input["agent"].as_str().or(input["subagent_type"].as_str()).unwrap_or("")` (`subagents::cache`).
    pub fn agent_or_subagent_type(&self) -> &str {
        self.raw_agent.as_deref().or(self.raw_subagent_type.as_deref()).unwrap_or("")
    }

    pub fn input_session_id(&self) -> Option<&str> {
        self.input_session_id.as_deref().filter(|s| !s.is_empty())
    }

    pub fn subagent_session(&self) -> Option<&str> {
        self.meta_session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input_session_id())
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn shell_id(&self) -> Option<&str> {
        self.shell_id.as_deref()
    }

    pub fn job_id(&self) -> Option<&str> {
        self.job_id.as_deref()
    }

    pub fn meta_status(&self) -> Option<&str> {
        self.meta_status.as_deref()
    }

    pub fn meta_command(&self) -> Option<&str> {
        self.meta_command.as_deref().filter(|s| !s.is_empty())
    }

    /// `skill_name`: non-empty `metadata.name`, else `input.id`, else `input.name`.
    pub fn skill_name(&self) -> Option<&str> {
        self.meta_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input_id.as_deref().filter(|s| !s.is_empty()))
            .or_else(|| self.input_name.as_deref().filter(|s| !s.is_empty()))
    }

    pub fn source_call_id(&self) -> Option<&str> {
        self.from_execute
            .then(|| self.source_call_id.as_deref().filter(|s| !s.is_empty()))
            .flatten()
    }

    /// Matches `tools::files::draws_card`.
    pub fn draws_card(&self) -> bool {
        if self.files_len.is_some_and(|n| n > 0) {
            return self.files.iter().any(|f| f.patch_card);
        }
        self.input_draws_card
    }

    pub fn execute_has_error_call(&self) -> bool {
        self.execute.as_ref().is_some_and(|e| e.has_error_call)
    }

    pub(crate) fn apply_input_scan(&mut self, scan: InputScanResult) {
        self.input_hash = scan.input_hash;
        self.empty_input = scan.empty_input;
        self.file_path = scan.file_path;
        self.raw_path = scan.raw_path;
        self.command = scan.command;
        self.description = scan.description;
        self.pattern = scan.pattern;
        self.url = scan.url;
        self.input_name = scan.input_name;
        self.input_id = scan.input_id;
        self.raw_agent = scan.raw_agent;
        self.raw_subagent_type = scan.raw_subagent_type;
        self.input_session_id = scan.input_session_id;
        self.input_background = scan.input_background;
        self.has_code = scan.has_code;
        self.code_first_line = scan.code_first_line;
        self.input_draws_card = scan.input_draws_card;
        self.write_lines = scan.write_lines;
    }
}

pub(crate) fn tool_title_from_scan(name: &str, scan: &InputScanResult) -> String {
    let short = |p: &str| {
        if p.split(crate::path::SEPARATORS).count() > 3 {
            crate::path::tail(p, 2).to_owned()
        } else {
            p.to_owned()
        }
    };
    let t: Option<Cow<'_, str>> = match name {
        "shell" | "bash" => scan.description.as_deref().or(scan.command.as_deref()).map(Cow::Borrowed),
        "read" | "write" | "edit" => scan.raw_file_or_path().map(|p| Cow::Owned(short(p))),
        "grep" | "glob" => scan.pattern.as_deref().map(Cow::Borrowed),
        "task" | "subagent" => scan.description.as_deref().or(scan.prompt_title_line.as_deref()).map(Cow::Borrowed),
        "webfetch" => scan.url.as_deref().map(Cow::Borrowed),
        "skill" => scan.input_name.as_deref().or(scan.input_id.as_deref()).map(Cow::Borrowed),
        _ => None,
    };
    let t = t.as_deref().unwrap_or("");
    let line = t.lines().next().unwrap_or("").trim();
    truncate_line(line)
}

pub(crate) use super::wire_scan::summarize_wire_json;

pub(crate) fn scan_input_value(tool_name: &str, input: &Value) -> InputScanResult {
    let input_hash = hash_value(input);
    let Some(obj) = input.as_object() else {
        return InputScanResult { input_hash, empty_input: true, ..Default::default() };
    };
    let get = |k: &str| obj.get(k).and_then(Value::as_str).map(Box::from);
    let code = (tool_name == "execute").then(|| obj.get("code").and_then(Value::as_str)).flatten();
    let mut out = InputScanResult {
        input_hash,
        empty_input: obj.is_empty(),
        file_path: get("filePath"),
        raw_path: get("path"),
        command: get("command"),
        description: get("description"),
        pattern: get("pattern"),
        prompt_title_line: obj
            .get("prompt")
            .and_then(Value::as_str)
            .map(|p| truncate_line(p.lines().next().unwrap_or("").trim()).into_boxed_str()),
        url: get("url"),
        input_name: get("name"),
        input_id: get("id"),
        raw_agent: get("agent"),
        raw_subagent_type: get("subagent_type"),
        input_session_id: get("sessionID").filter(|s| !s.is_empty()),
        input_background: obj.get("background").and_then(Value::as_bool),
        has_code: code.is_some_and(|c| !c.trim_end().is_empty()),
        code_first_line: code.and_then(|c| c.lines().map(str::trim).find(|l| !l.is_empty())).map(Box::from),
        input_draws_card: false,
        write_lines: (tool_name == "write")
            .then(|| obj.get("content").and_then(Value::as_str).and_then(count_write_lines))
            .flatten(),
    };
    if out.path().is_some() {
        out.input_draws_card = match tool_name {
            "edit" | "multiedit" => obj
                .get("oldString")
                .and_then(Value::as_str)
                .zip(obj.get("newString").and_then(Value::as_str))
                .is_some_and(|(o, n)| o != n),
            "write" => out.write_lines.is_some(),
            _ => false,
        };
    }
    out
}

fn num_count(v: &Value) -> Option<u64> {
    if !v.is_number() {
        return None;
    }
    Some(
        v.as_u64()
            .or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64))
            .unwrap_or(0),
    )
}

pub(crate) fn summarize_file_entry(
    raw_index: usize,
    file: Option<Box<str>>,
    additions: Option<Option<u64>>,
    deletions: Option<Option<u64>>,
    status: Option<Option<FileChangeStatus>>,
    patch_is_str: Option<bool>,
) -> Option<ToolFileSummary> {
    let file = file?;
    let add_ok = additions.is_none_or(|a| a.is_some());
    let del_ok = deletions.is_none_or(|d| d.is_some());
    let st_ok = status.is_none_or(|s| s.is_some());
    let patch_ok = patch_is_str.is_none_or(|b| b);
    let script_valid = !file.is_empty() && add_ok && del_ok && st_ok && patch_ok;
    let add_val = additions.flatten().unwrap_or(0);
    let del_val = deletions.flatten().unwrap_or(0);
    let has_patch = patch_is_str == Some(true);
    let st_val = status.flatten();
    let patch_card = has_patch
        && matches!(additions, Some(Some(_)))
        && matches!(deletions, Some(Some(_)))
        && st_val.is_some()
        && (add_val > 0 || del_val > 0);
    Some(ToolFileSummary {
        raw_index,
        file,
        additions: add_val,
        deletions: del_val,
        status: st_val,
        has_patch,
        script_valid,
        patch_card,
    })
}

pub(crate) fn summarize_values(tool_name: &str, input: &Value, metadata: &Value) -> ToolSummary {
    let in_scan = scan_input_value(tool_name, input);
    let mut summary = ToolSummary::default();
    summary.apply_input_scan(in_scan);
    summary.metadata_hash = hash_value(metadata);
    let Some(obj) = metadata.as_object() else {
        return summary;
    };
    let get = |k: &str| obj.get(k).and_then(Value::as_str).map(Box::from);
    summary.error = get(TOOL_ERROR);
    summary.ran = obj.get(TOOL_RAN).and_then(Value::as_i64);
    summary.shell_message = obj.get(SHELL_MESSAGE).and_then(Value::as_bool) == Some(true);
    summary.meta_session_id = get("sessionID").filter(|s| !s.is_empty());
    summary.shell_id = get("shellID");
    if let Some(jv) = obj.get("jobID") {
        summary.has_job_id_key = true;
        summary.job_id_non_null = !jv.is_null();
        summary.job_id = jv.as_str().map(Box::from);
    }
    summary.meta_status = get("status");
    summary.meta_name = get("name").filter(|s| !s.is_empty());
    summary.meta_command = get("command").filter(|s| !s.is_empty());
    summary.exit = obj.get("exit").and_then(Value::as_i64);
    summary.timeout = obj.get("timeout").and_then(Value::as_bool) == Some(true);
    summary.interrupted = obj.get("interrupted").and_then(Value::as_bool) == Some(true);
    summary.truncated = obj.get("truncated").and_then(Value::as_bool) == Some(true);
    summary.has_diagnostics = obj.get("diagnostics").and_then(Value::as_object).is_some_and(|m| !m.is_empty());
    summary.meta_error = obj.get("error").and_then(Value::as_bool);
    summary.meta_background = obj.get("background").and_then(Value::as_bool);
    summary.repeat_count = obj.get("repeatCount").and_then(Value::as_u64).filter(|&n| n > 1);
    summary.from_execute = obj.get("fromExecute").and_then(Value::as_bool) == Some(true);
    summary.source_call_id = get("sourceCallID").filter(|s| !s.is_empty());
    summary.script_error = obj.get("scriptError").and_then(Value::as_bool) == Some(true);
    if let Some(loaded) = obj.get("loaded").and_then(Value::as_array) {
        summary.loaded_len = Some(loaded.len());
        summary.has_loaded_str = loaded.iter().any(Value::is_string);
    }
    if let Some(files) = obj.get("files").and_then(Value::as_array) {
        summary.files_len = Some(files.len());
        let mut list = Vec::new();
        for (idx, item) in files.iter().enumerate() {
            let Some(fo) = item.as_object() else { continue };
            let file = fo.get("file").and_then(Value::as_str).map(Box::from);
            let additions = fo.get("additions").map(num_count);
            let deletions = fo.get("deletions").map(num_count);
            let status = fo.get("status").map(|v| v.as_str().and_then(FileChangeStatus::parse));
            let patch_is_str = fo.get("patch").map(Value::is_string);
            if let Some(fsum) = summarize_file_entry(idx, file, additions, deletions, status, patch_is_str) {
                list.push(fsum);
            }
        }
        summary.files = list.into_boxed_slice();
    }
    if let Some(calls) = obj.get("toolCalls").and_then(Value::as_array) {
        let mut builder = ExecuteSummaryBuilder::new();
        for item in calls {
            builder.push_value_item(item);
        }
        summary.execute = Some(Box::new(builder.finish()));
    }
    summary
}

pub(crate) fn summarize_synthetic(
    call: &CollapsedCallSummary,
    parent_id: &str,
    call_error: Option<&str>,
) -> ToolSummary {
    let mut summary = ToolSummary::default();
    summary.apply_input_scan(call.input_summary.clone());
    let is_completed_subagent = call.tool.as_ref() == "subagent" && call.status == ToolStatus::Completed;
    summary.metadata_hash = hash_synthetic_metadata(parent_id, call.count, is_completed_subagent, call_error);
    summary.error = call_error.map(Box::from);
    summary.from_execute = true;
    summary.source_call_id = (!parent_id.is_empty()).then(|| parent_id.into());
    summary.repeat_count = (call.count > 1).then_some(call.count);
    if is_completed_subagent {
        summary.meta_status = Some("completed".into());
    }
    summary
}
