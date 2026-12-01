//! Invalidates cached local markdown images in `MdStore` when server events indicate a file on
//! disk changed: exact path invalidation on `filesystem.changed`, `file.edited`, `session.step.ended`
//! file lists, and file-targeted tool calls; conditional `ETag` revalidation on arbitrary mutating
//! commands (`bash`, `execute`, etc.) and reverts.

use opencode_kit::model::{Message, Part};
use serde_json::Value;

use crate::App;

impl App {
    /// Marks affected local markdown images stale in response to stream event `ty`.
    /// Returns `true` when at least one cached slot changed state.
    pub(crate) fn note_markdown_images_event(&self, ty: &str, data: &Value, sid: &str) -> bool {
        let md = &self.composer_ext.attach.markdown;
        let dir = data["eventLocation"]["directory"]
            .as_str()
            .filter(|d| !d.is_empty())
            .or_else(|| (!sid.is_empty()).then(|| self.session(sid).map(|i| i.directory.as_str())).flatten())
            .filter(|d| !d.is_empty());

        match ty {
            "filesystem.changed" | "file.edited" => {
                if let Some(file) = data["file"].as_str().filter(|f| !f.is_empty()) {
                    md.invalidate_file(dir, file)
                } else if let Some(dir) = dir {
                    md.invalidate_directory(dir)
                } else {
                    false
                }
            }
            "session.tool.success" => self.note_tool_success_images(data, sid, dir),
            "session.step.ended" => {
                let mut changed = false;
                if let Some(files) = data["files"].as_array() {
                    for file in files.iter().filter_map(Value::as_str) {
                        changed |= md.invalidate_file(dir, file);
                    }
                }
                changed
            }
            "session.revert.committed" => {
                if self.shows_transcript(sid) {
                    md.invalidate_all_files()
                } else if let Some(dir) = dir {
                    md.invalidate_directory(dir)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn note_tool_success_images(&self, data: &Value, sid: &str, dir: Option<&str>) -> bool {
        let md = &self.composer_ext.attach.markdown;
        let (tool_name, tool_input) = self.find_tool_call(sid, data);
        let name = tool_name.or_else(|| data["name"].as_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();

        if matches!(
            lower.as_str(),
            "glob" | "grep" | "list" | "ls" | "webfetch" | "websearch" | "todoread" | "skill" | "question"
        ) {
            return false;
        }

        let mut paths = Vec::new();
        collect_metadata_paths(&data["metadata"], &mut paths);
        if let Some(input) = tool_input {
            collect_input_paths(input, &mut paths);
        }

        if lower == "read" {
            return invalidate_paths(md, dir, &paths);
        }

        let exact_writer = matches!(
            lower.as_str(),
            "write" | "edit" | "apply_patch" | "patch" | "image_generate" | "image_edit" | "opencode_image_generate" | "opencode_image_edit"
        );
        if exact_writer && !paths.is_empty() {
            return invalidate_paths(md, dir, &paths);
        }

        // Arbitrary commands (`bash`, `execute`, MCP tools, etc.) may overwrite any file on disk;
        // mark cached local images stale with their `ETag` intact so unchanged files answer 304.
        if self.shows_transcript(sid) {
            md.invalidate_all_files()
        } else if let Some(dir) = dir {
            md.invalidate_directory(dir)
        } else {
            false
        }
    }

    fn find_tool_call<'a>(&'a self, sid: &str, data: &Value) -> (Option<&'a str>, Option<&'a Value>) {
        let Some(id) = data["id"].as_str().filter(|s| !s.is_empty()) else {
            return (None, None);
        };
        let Some(t) = self.transcripts.get(sid) else {
            return (None, None);
        };
        let mid = data["assistantMessageID"].as_str();
        for m in t.messages.iter().rev() {
            let Message::Assistant(a) = m else { continue };
            if let Some(mid) = mid
                && a.id != mid
            {
                continue;
            }
            for part in a.parts.iter().rev() {
                if let Part::Tool { id: tid, name, input, .. } = part
                    && tid == id
                {
                    return (Some(name.as_str()), Some(input));
                }
            }
            if mid.is_some() {
                break;
            }
        }
        (None, None)
    }
}

fn invalidate_paths(md: &session_view::images::markdown::MdStore, dir: Option<&str>, paths: &[&str]) -> bool {
    let mut changed = false;
    for path in paths {
        changed |= md.invalidate_file(dir, path);
    }
    changed
}

fn collect_metadata_paths<'a>(meta: &'a Value, out: &mut Vec<&'a str>) {
    if let Some(p) = meta["filediff"]["file"].as_str().filter(|s| !s.is_empty()) {
        out.push(p);
    }
    if let Some(p) = meta["path"].as_str().filter(|s| !s.is_empty()) {
        out.push(p);
    }
    if let Some(files) = meta["files"].as_array() {
        for item in files {
            if let Some(p) = item
                .as_str()
                .or_else(|| item["file"].as_str())
                .or_else(|| item["filePath"].as_str())
                .or_else(|| item["relativePath"].as_str())
                .filter(|s| !s.is_empty())
            {
                out.push(p);
            }
        }
    }
}

fn collect_input_paths<'a>(input: &'a Value, out: &mut Vec<&'a str>) {
    for key in ["filePath", "path", "file"] {
        if let Some(p) = input[key].as_str().filter(|s| !s.is_empty()) {
            out.push(p);
        }
    }
}
