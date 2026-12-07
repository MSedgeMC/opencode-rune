//! Code Mode `execute` flattening for the New timeline
//! (`packages/session-ui/src/timeline-next/codemode.ts`, `opencode#67341`): collapses consecutive
//! identical inner tool calls into a single entry with a `count`, flattens 1..=10 collapsed calls
//! into synthetic timeline tool parts (attaching script images to the last completed flattened part
//! and surfacing uncaught script runtime errors as a script error card), and keeps 0-call,
//! streaming, or >10-call scripts as a single `Script` row.

mod cache;

pub(super) use cache::flatten as shared_execute_parts;

use std::borrow::Cow;
use std::rc::Rc;

pub use opencode_kit::model::{CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, FLATTEN_THRESHOLD, split_tool_namespace};
use opencode_kit::model::{Attachment, ToolPayload, ToolStatus};
use serde_json::Value;

use crate::activity::rules;
use crate::tools::strip_ansi;

/// One synthetic timeline tool part flattened out of a Code Mode `execute` call.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticTool {
    pub id: String,
    pub name: String,
    pub status: ToolStatus,
    pub payload: ToolPayload,
    pub files: Vec<Attachment>,
}

/// Reads the repeat count from a flattened tool's metadata, if > 1.
pub fn repeat_count_of(metadata: &Value) -> Option<u64> {
    metadata["repeatCount"].as_u64().filter(|&n| n > 1)
}

/// Returns the normalized timeline tool name and status of one raw `metadata.toolCalls` entry
/// without cloning its input JSON.
pub fn normalized_tool_name(raw: &Value) -> Option<(Cow<'_, str>, ToolStatus)> {
    let obj = raw.as_object()?;
    let tool = obj.get("tool")?.as_str()?;
    let status = match obj.get("status")?.as_str()? {
        "running" => ToolStatus::Running,
        "completed" => ToolStatus::Completed,
        "error" => ToolStatus::Error,
        _ => return None,
    };
    let method = obj
        .get("input")
        .and_then(Value::as_object)
        .and_then(|m| m.get("method"))
        .and_then(Value::as_str);
    Some((opencode_kit::model::normalize_codemode_tool_name(tool, method), status))
}

/// Flattens an `execute` part into synthetic timeline tool parts when 1..=K collapsed calls are
/// present (`flattenExecuteParts`, `opencode#67434`), using [`ToolPayload`]'s pre-extracted
/// [`opencode_kit::model::ExecuteSummary`] so neither parent nor synthetic payloads expand `Value`.
pub fn flatten_execute_parts(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    files: &[Attachment],
    script_diffs: bool,
    execute_block: bool,
) -> Option<Vec<SyntheticTool>> {
    if execute_block || *status == ToolStatus::Pending {
        return None;
    }
    let summary = payload.summary();
    let collapsed = summary.execute.as_deref()?.collapsed.as_deref()?;
    if collapsed.is_empty() || collapsed.len() > FLATTEN_THRESHOLD {
        return None;
    }
    let has_script_files = script_diffs
        && rules::script_change_summaries("execute", status, summary).next().is_some();
    let error_text = script_runtime_error_payload(status, payload);
    let collapsed_len = collapsed.len();
    let last_call_failed = collapsed.last().is_some_and(|c| c.status == ToolStatus::Error);
    let images: Vec<Attachment> = files.iter().filter(|f| f.mime.starts_with("image/")).cloned().collect();
    let mut parts: Vec<SyntheticTool> = Vec::with_capacity(collapsed_len + 1);
    for (index, call) in collapsed.iter().enumerate() {
        if has_script_files && is_edit_tool(&call.tool) && call.status != ToolStatus::Error {
            continue;
        }
        let part_id = format!("{parent_id}:call:{index}");
        let call_error = (call.status == ToolStatus::Error).then(|| {
            if index + 1 == collapsed_len
                && let Some(err) = &error_text
            {
                err.clone()
            } else {
                format!("{} failed", call.tool)
            }
        });
        parts.push(SyntheticTool {
            id: part_id,
            name: call.tool.to_string(),
            status: call.status.clone(),
            payload: ToolPayload::from_synthetic(call, parent_id, call_error),
            files: Vec::new(),
        });
    }
    if !images.is_empty()
        && let Some(target) = parts.iter_mut().rev().find(|p| p.status == ToolStatus::Completed)
    {
        target.files = images;
    }
    if let Some(err) = error_text
        && !last_call_failed
    {
        parts.push(SyntheticTool {
            id: format!("{parent_id}:error"),
            name: "execute".into(),
            status: ToolStatus::Error,
            payload: ToolPayload::from_synthetic_script_error(parent_id, &err),
            files: Vec::new(),
        });
    }
    Some(parts)
}

pub(super) fn resolve_shared_part(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    files: &[Attachment],
    call_index: Option<u32>,
    _script_diffs: bool,
) -> Option<Rc<SyntheticTool>> {
    let target_id = match call_index {
        Some(idx) => format!("{parent_id}:call:{idx}"),
        None => format!("{parent_id}:error"),
    };
    shared_execute_parts(parent_id, status, payload, files, true, false)
        .and_then(|parts| parts.iter().find(|p| p.id == target_id).cloned())
        .or_else(|| {
            shared_execute_parts(parent_id, status, payload, files, false, false)?
                .iter()
                .find(|p| p.id == target_id)
                .cloned()
        })
}

/// Allocation-free O(1) structural signature hash for `projection::shape` over [`ToolPayload`].
pub(crate) fn hash_execute_flattened_signature(
    parent_id: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    script_diffs: bool,
    execute_block: bool,
    h: &mut impl std::hash::Hasher,
) {
    use std::hash::Hash;
    if execute_block || *status == ToolStatus::Pending {
        0u8.hash(h);
        return;
    }
    let summary = payload.summary();
    let Some(collapsed) = summary.execute.as_deref().and_then(|e| e.collapsed.as_deref()) else {
        0u8.hash(h);
        return;
    };
    if collapsed.is_empty() || collapsed.len() > FLATTEN_THRESHOLD {
        0u8.hash(h);
        return;
    }
    1u8.hash(h);
    let has_script_files = script_diffs
        && rules::script_change_summaries("execute", status, summary).next().is_some();
    let last_call_failed = collapsed.last().is_some_and(|c| c.status == ToolStatus::Error);
    let has_error = !last_call_failed && script_runtime_error_payload(status, payload).is_some();
    for (index, call) in collapsed.iter().enumerate() {
        if has_script_files && is_edit_tool(&call.tool) && call.status != ToolStatus::Error {
            continue;
        }
        (0u8, parent_id, index, call.tool.as_ref(), std::mem::discriminant(&call.status)).hash(h);
    }
    if has_error {
        (1u8, parent_id).hash(h);
    }
}

/// Extracts a concise script-level runtime error message from [`ToolPayload`] without expanding `Value`.
pub fn script_runtime_error_payload(status: &ToolStatus, payload: &ToolPayload) -> Option<String> {
    let summary = payload.summary();
    if rules::stopped_summary(status, summary) {
        return None;
    }
    if *status != ToolStatus::Error && summary.meta_error != Some(true) {
        return None;
    }
    let raw = (*status == ToolStatus::Error)
        .then(|| payload.error())
        .flatten()
        .or_else(|| payload.output(status))?;
    clean_runtime_error(raw)
}

/// Extracts a concise script-level runtime error message if the execute call failed (not user-stopped).
pub fn script_runtime_error(status: &ToolStatus, metadata: &Value) -> Option<String> {
    if rules::stopped(status, metadata) {
        return None;
    }
    if *status != ToolStatus::Error && metadata["error"].as_bool() != Some(true) {
        return None;
    }
    let raw = (*status == ToolStatus::Error)
        .then(|| opencode_kit::model::tool_error(metadata))
        .flatten()
        .or_else(|| opencode_kit::model::tool_output(status, metadata))?;
    clean_runtime_error(raw)
}

fn clean_runtime_error(raw: &str) -> Option<String> {
    let clean = strip_ansi(raw);
    let trimmed = clean.trim_start().strip_prefix("Error:").unwrap_or(&clean).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_edit_tool(name: &str) -> bool {
    matches!(name, "edit" | "write" | "patch")
}

/// Computes in-group Output placement for flat `execute` calls under `full_codemode`
/// (`packages/session-ui/src/timeline/script-output.ts:57-65`, `opencode#67434`).
pub fn script_output_for_steps<'a>(steps: &[super::Step<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if !flat {
        return out;
    }
    for (i, st) in steps.iter().enumerate() {
        let super::Step::Tool { id, name: "execute", status, payload, .. } = st else { continue };
        let mut last: Option<(&str, &str, usize)> = None;
        for next in &steps[i + 1..] {
            match next {
                super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
                _ => break,
            }
        }
        if let Some((msg, script, index)) = last {
            out.after_changes.insert(*id);
            out.output_after.insert(
                crate::tools::script::change_id(msg, script, index),
                (*id, crate::tools::script_output_text_payload(status, payload)),
            );
        }
    }
    out
}

/// Computes cross-block Output placement across top-level `blocks` in the New timeline
/// (`changesAfter`, `packages/session-ui/src/timeline/script-output.ts:75-95`, `opencode#67434`).
pub fn script_output_for_blocks<'a>(blocks: &[super::Block<'a>], flat: bool) -> crate::tools::script::OutputPlacement<'a> {
    let mut out = crate::tools::script::OutputPlacement::default();
    if !flat {
        return out;
    }
    for (i, b) in blocks.iter().enumerate() {
        let super::Block::Calls { kind: super::Calls::One, steps, .. } = b else { continue };
        let Some(super::Step::Tool { id, name: "execute", status, payload, .. }) = steps.first() else { continue };
        let Some(super::Block::Calls { kind: super::Calls::Files, steps: next_steps, .. }) = blocks.get(i + 1) else { continue };
        let mut last: Option<(&str, &str, usize)> = None;
        for next in next_steps {
            match next {
                super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
                _ => break,
            }
        }
        if let Some((msg, script, index)) = last {
            out.after_changes.insert(*id);
            out.output_after.insert(
                crate::tools::script::change_id(msg, script, index),
                (*id, crate::tools::script_output_text_payload(status, payload)),
            );
        }
    }
    out
}

/// Precomputes cross-block script output links `(after_changes, preceding_execute_loc)` per block
/// during projection so standalone `Block::Calls` rows render from `Loc` without re-folding the turn.
pub fn script_placement_locs(blocks: &[super::Block<'_>]) -> Vec<(bool, Option<super::Loc>)> {
    let mut out = vec![(false, None); blocks.len()];
    for i in 0..blocks.len() {
        let super::Block::Calls { kind: super::Calls::One, steps, at, .. } = &blocks[i] else { continue };
        let Some(super::Step::Tool { id, name: "execute", .. }) = steps.first() else { continue };
        let Some(exec_loc) = at.first().copied() else { continue };
        let Some(super::Block::Calls { kind: super::Calls::Files, steps: next_steps, .. }) = blocks.get(i + 1) else { continue };
        if matches!(next_steps.first(), Some(super::Step::Change { script, .. }) if *script == *id) {
            out[i].0 = true;
            out[i + 1].1 = Some(exec_loc);
        }
    }
    out
}

/// Reconstructs the 1-entry `output_after` map for a `Calls::Files` row from its preceding
/// `execute` step without folding the turn.
pub fn output_after_from_script<'a>(
    script_step: &'a super::Step<'a>,
    steps: &[super::Step<'a>],
) -> std::collections::HashMap<String, (&'a str, String)> {
    let mut out = std::collections::HashMap::new();
    let super::Step::Tool { id, name: "execute", status, payload, .. } = script_step else {
        return out;
    };
    let mut last: Option<(&str, &str, usize)> = None;
    for next in steps {
        match next {
            super::Step::Change { msg, script, index, .. } if *script == *id => last = Some((*msg, *script, *index)),
            _ => break,
        }
    }
    if let Some((msg, script, index)) = last {
        out.insert(
            crate::tools::script::change_id(msg, script, index),
            (*id, crate::tools::script_output_text_payload(status, payload)),
        );
    }
    out
}
