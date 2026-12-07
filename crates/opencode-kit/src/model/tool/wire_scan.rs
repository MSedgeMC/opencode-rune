//! Single-pass streaming raw-JSON metadata scanner, `"output"` byte-range splicer, and targeted
//! single-file `patch` reader for [`super::ToolPayload`].

use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::calls_scan::{ToolCallsScan, scan_input_json};
use super::summary::{
    FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary, ToolFileSummary,
    ToolSummary, is_chainable_patch, summarize_file_entry, tool_title_from_scan,
};
use super::{SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN};
use crate::model::parse::lenient::{
    Atom, KeyStr, drain_map, drain_seq, fx_hash, lenient_arms, map_visitor, seq_visitor,
};

struct FileItemSeed {
    raw_index: usize,
}

impl<'de> DeserializeSeed<'de> for FileItemSeed {
    type Value = Option<ToolFileSummary>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(usize);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(Option<ToolFileSummary>, None);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut file: Option<Box<str>> = None;
                let mut additions: Option<Option<u64>> = None;
                let mut deletions: Option<Option<u64>> = None;
                let mut status: Option<Option<FileChangeStatus>> = None;
                let mut patch_info: Option<(bool, bool)> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "file" => file = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                        "additions" => additions = Some(map.next_value::<Atom<'de>>()?.as_count()),
                        "deletions" => deletions = Some(map.next_value::<Atom<'de>>()?.as_count()),
                        "status" => {
                            status = Some(map.next_value::<Atom<'de>>()?.as_str().and_then(FileChangeStatus::parse));
                        }
                        "patch" => {
                            let a = map.next_value::<Atom<'de>>()?;
                            patch_info = Some(match a.as_str() {
                                Some(p) => (true, is_chainable_patch(p)),
                                None => (false, false),
                            });
                        }
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                Ok(summarize_file_entry(self.0, file, additions, deletions, status, patch_info))
            }
        }
        d.deserialize_any(V(self.raw_index))
    }
}

struct FilesScan(Option<usize>, Box<[ToolFileSummary]>);
seq_visitor!('de, FilesScan, FilesScan(None, Box::new([])), |seq| {
    let mut summaries = Vec::new();
    let mut idx = 0usize;
    while let Some(sum) = seq.next_element_seed(FileItemSeed { raw_index: idx })? {
        if let Some(s) = sum {
            summaries.push(s);
        }
        idx += 1;
    }
    Ok(FilesScan(Some(idx), summaries.into_boxed_slice()))
});

struct LoadedScan(Option<usize>, Box<[Box<str>]>);
seq_visitor!('de, LoadedScan, LoadedScan(None, Box::new([])), |seq| {
    let mut len = 0usize;
    let mut paths = Vec::new();
    while let Some(item) = seq.next_element::<Atom<'de>>()? {
        if let Some(s) = item.into_boxed_str() {
            paths.push(s);
        }
        len += 1;
    }
    Ok(LoadedScan(Some(len), paths.into_boxed_slice()))
});

struct DiagPos(u64, u64);
map_visitor!('de, DiagPos, DiagPos(0, 0), |map| {
    let (mut line, mut ch) = (0u64, 0u64);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match k.as_ref() {
            "line" => line = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "character" => ch = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(DiagPos(line, ch))
});

struct DiagRange(u64, u64);
map_visitor!('de, DiagRange, DiagRange(0, 0), |map| {
    let mut start = (0u64, 0u64);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if k.as_ref() == "start" {
            let DiagPos(l, c) = map.next_value()?;
            start = (l, c);
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(DiagRange(start.0, start.1))
});

struct DiagItem(Option<(u64, u64, Box<str>)>);
map_visitor!('de, DiagItem, DiagItem(None), |map| {
    let mut sev_one = false;
    let mut pos = (0u64, 0u64);
    let mut msg: Option<Box<str>> = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match k.as_ref() {
            "severity" => sev_one = map.next_value::<Atom<'de>>()?.as_i64() == Some(1),
            "range" => {
                let DiagRange(l, c) = map.next_value()?;
                pos = (l, c);
            }
            "message" => msg = map.next_value::<Atom<'de>>()?.into_boxed_str(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(DiagItem(sev_one.then(|| (pos.0, pos.1, msg.unwrap_or_default()))))
});

struct FileDiagSeed<'a> {
    file: &'a str,
    out: &'a mut Vec<ToolDiagnosticSummary>,
}

impl<'de> DeserializeSeed<'de> for FileDiagSeed<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        struct V<'a>(&'a str, &'a mut Vec<ToolDiagnosticSummary>);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!((), ());
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
                drain_map(map)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let start_len = self.1.len();
                while self.1.len() - start_len < 3 {
                    let Some(DiagItem(item)) = seq.next_element()? else {
                        return Ok(());
                    };
                    if let Some((line, character, message)) = item {
                        self.1.push(ToolDiagnosticSummary { file: self.0.into(), line, character, message });
                    }
                }
                drain_seq(seq)
            }
        }
        d.deserialize_any(V(self.file, self.out))
    }
}

struct DiagnosticsScan(Box<[ToolDiagnosticSummary]>);
map_visitor!('de, DiagnosticsScan, DiagnosticsScan(Box::new([])), |map| {
    let mut out = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        out.retain(|d: &ToolDiagnosticSummary| d.file.as_ref() != k.as_ref());
        map.next_value_seed(FileDiagSeed { file: &k, out: &mut out })?;
    }
    Ok(DiagnosticsScan(out.into_boxed_slice()))
});

fn find_member_range(src: &str, val_raw: &str) -> Option<(usize, usize)> {
    let base = src.as_ptr() as usize;
    let sub = val_raw.as_ptr() as usize;
    let val_start = sub.checked_sub(base)?;
    let val_end = val_start.checked_add(val_raw.len())?;
    if src.get(val_start..val_end) != Some(val_raw) {
        return None;
    }
    let b = src.as_bytes();
    let mut i = val_start;
    while i > 0 && b[i - 1].is_ascii_whitespace() { i -= 1; }
    if i == 0 || b[i - 1] != b':' { return None; }
    i -= 1;
    while i > 0 && b[i - 1].is_ascii_whitespace() { i -= 1; }
    if i == 0 || b[i - 1] != b'"' { return None; }
    i -= 1;
    while i > 0 {
        i -= 1;
        if b[i] == b'"' {
            let mut bs = 0usize;
            let mut k = i;
            while k > 0 && b[k - 1] == b'\\' { bs += 1; k -= 1; }
            if bs.is_multiple_of(2) {
                return Some((i, val_end));
            }
        }
    }
    None
}

fn single_cut_range(src: &str, m_start: usize, m_end: usize) -> (usize, usize) {
    let b = src.as_bytes();
    let mut after = m_end;
    while after < b.len() && b[after].is_ascii_whitespace() { after += 1; }
    if b.get(after) == Some(&b',') {
        let mut cut_end = after + 1;
        while cut_end < b.len() && b[cut_end].is_ascii_whitespace() { cut_end += 1; }
        return (m_start, cut_end);
    }
    let mut before = m_start;
    while before > 0 && b[before - 1].is_ascii_whitespace() { before -= 1; }
    if before > 0 && b[before - 1] == b',' { ((before - 1), m_end) } else { (m_start, m_end) }
}

fn splice_out_members(src: &str, members: &[(usize, usize)]) -> Box<str> {
    if let &[(m_start, m_end)] = members {
        let (cut_start, cut_end) = single_cut_range(src, m_start, m_end);
        let mut out = String::with_capacity(src.len().saturating_sub(cut_end - cut_start));
        out.push_str(&src[..cut_start]);
        out.push_str(&src[cut_end..]);
        return out.into_boxed_str();
    }
    let mut buf = src.to_owned();
    for &(m_start, m_end) in members.iter().rev() {
        let (cut_start, cut_end) = single_cut_range(&buf, m_start, m_end);
        buf.replace_range(cut_start..cut_end, "");
    }
    buf.into_boxed_str()
}

pub(crate) struct ScannedMetadata {
    pub(crate) summary: ToolSummary,
    pub(crate) metadata_raw: Box<str>,
    pub(crate) content_output: Option<Box<str>>,
    pub(crate) meta_output: Option<Box<str>>,
}

/// Scans `metadata_raw` JSON without building a `Value` tree, combining it with a pre-scanned
/// [`InputScanResult`] and splicing string `"output"` / `"opencode-kit.output"` (or any `"output"`
/// superseded by `content_output`) out of the retained raw slice so tool output text is stored once.
pub(crate) fn scan_metadata_with_input(
    input: InputScanResult,
    metadata_raw: &str,
    wire_content_out: Option<Box<str>>,
    preset_meta_out: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
) -> ScannedMetadata {
    let wire_has_content = wire_content_out.is_some();
    let mut summary = ToolSummary {
        input,
        error: wire_error.clone(),
        ran: wire_ran,
        ..Default::default()
    };
    let mut content_out = wire_content_out.clone();
    let mut meta_out = preset_meta_out.clone();
    let mut output_members: Vec<(usize, usize)> = Vec::new();

    struct MetaVisitor<'a> {
        raw_src: &'a str,
        wire_has_content: bool,
        summary: &'a mut ToolSummary,
        content_out: &'a mut Option<Box<str>>,
        meta_out: &'a mut Option<Box<str>>,
        output_members: &'a mut Vec<(usize, usize)>,
    }

    impl<'de> Visitor<'de> for MetaVisitor<'_> {
        lenient_arms!((), ());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
            drain_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    TOOL_ERROR => {
                        let a = map.next_value::<Atom<'de>>()?;
                        if self.summary.error.is_none() {
                            self.summary.error = a.into_boxed_str();
                        }
                    }
                    TOOL_RAN => {
                        let a = map.next_value::<Atom<'de>>()?;
                        if self.summary.ran.is_none() {
                            self.summary.ran = a.as_i64();
                        }
                    }
                    TOOL_OUTPUT => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        if self.wire_has_content {
                            if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                self.output_members.push(m);
                            }
                        } else {
                            let a: Atom<'_> = serde_json::from_str(rv.get()).map_err(de::Error::custom)?;
                            if let Some(s) = a.into_boxed_str() {
                                if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                    self.output_members.push(m);
                                }
                                *self.content_out = Some(s);
                            }
                        }
                    }
                    "output" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                            self.output_members.push(m);
                        }
                        if !self.wire_has_content {
                            let a: Atom<'_> = serde_json::from_str(rv.get()).map_err(de::Error::custom)?;
                            *self.meta_out = a.into_boxed_str();
                        }
                    }
                    "files" => {
                        let FilesScan(flen, fitems) = map.next_value()?;
                        self.summary.files_len = flen;
                        self.summary.files = fitems;
                    }
                    "toolCalls" => {
                        let ToolCallsScan(exec) = map.next_value()?;
                        self.summary.execute = exec.map(Box::new);
                    }
                    "loaded" => {
                        let LoadedScan(llen, litems) = map.next_value()?;
                        self.summary.loaded_len = llen;
                        self.summary.loaded = litems;
                    }
                    "diagnostics" => {
                        let DiagnosticsScan(diags) = map.next_value()?;
                        self.summary.diagnostics = diags;
                    }
                    "count" => self.summary.meta_count = map.next_value::<Atom<'de>>()?.as_u64(),
                    "matches" => self.summary.meta_matches = map.next_value::<Atom<'de>>()?.as_u64(),
                    SHELL_MESSAGE => self.summary.shell_message = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "sessionID" => {
                        self.summary.meta_session_id = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "shellID" => self.summary.shell_id = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                    "jobID" => {
                        let a = map.next_value::<Atom<'de>>()?;
                        self.summary.job_id = if a.is_null() {
                            JobIdField::Null
                        } else {
                            JobIdField::NonNull(a.into_boxed_str())
                        };
                    }
                    "status" => self.summary.meta_status = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                    "name" => self.summary.meta_name = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty()),
                    "command" => {
                        self.summary.meta_command = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "exit" => self.summary.exit = map.next_value::<Atom<'de>>()?.as_i64(),
                    "timeout" => self.summary.timeout = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "interrupted" => self.summary.interrupted = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "truncated" => self.summary.truncated = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "error" => self.summary.meta_error = map.next_value::<Atom<'de>>()?.as_bool(),
                    "background" => self.summary.meta_background = map.next_value::<Atom<'de>>()?.as_bool(),
                    "repeatCount" => {
                        self.summary.repeat_count = map.next_value::<Atom<'de>>()?.as_u64().filter(|&n| n > 1);
                    }
                    "fromExecute" => self.summary.from_execute = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "sourceCallID" => {
                        self.summary.source_call_id = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "scriptError" => self.summary.script_error = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(())
        }
    }

    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    let parsed = de
        .deserialize_any(MetaVisitor {
            raw_src: metadata_raw,
            wire_has_content,
            summary: &mut summary,
            content_out: &mut content_out,
            meta_out: &mut meta_out,
            output_members: &mut output_members,
        })
        .and_then(|()| de.end());

    if parsed.is_err() {
        let input_kept = std::mem::take(&mut summary.input);
        summary = ToolSummary {
            input: input_kept,
            error: wire_error.clone(),
            ran: wire_ran,
            ..Default::default()
        };
        content_out = wire_content_out;
        meta_out = preset_meta_out;
        output_members.clear();
    }

    if content_out.is_some() {
        meta_out = None;
    }

    let cleaned_meta = if !output_members.is_empty() && (content_out.is_some() || meta_out.is_some()) {
        splice_out_members(metadata_raw, &output_members)
    } else {
        metadata_raw.into()
    };

    summary.metadata_hash = fx_hash((
        &*cleaned_meta,
        content_out.as_deref(),
        meta_out.as_deref(),
        wire_error.as_deref(),
        wire_ran,
    ));

    ScannedMetadata {
        summary,
        metadata_raw: cleaned_meta,
        content_output: content_out,
        meta_output: meta_out,
    }
}

pub(crate) fn summarize_wire_json(
    tool_name: &str,
    input_raw: &str,
    metadata_raw: &str,
    content_output: Option<Box<str>>,
    preset_meta_output: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
) -> (String, ScannedMetadata) {
    let in_scan = scan_input_json(tool_name, input_raw);
    let title = tool_title_from_scan(tool_name, &in_scan);
    let scanned = scan_metadata_with_input(
        in_scan,
        metadata_raw,
        content_output,
        preset_meta_output,
        wire_error,
        wire_ran,
    );
    (title, scanned)
}

/// Extracts ONLY `metadata.files[target_index].patch` via `RawValue` + `IgnoredAny`, skipping
/// sibling patches and `filediff` before/after file texts without building a `Value` tree.
pub(crate) fn extract_file_patch(metadata_raw: &str, target_index: usize) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default)]
        files: Vec<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct FilePatch {
        #[serde(default)]
        patch: serde_json::Value,
    }
    let meta = serde_json::from_str::<Meta<'_>>(metadata_raw).ok()?;
    match serde_json::from_str::<FilePatch>(meta.files.get(target_index)?.get()).ok()?.patch {
        serde_json::Value::String(s) => Some(s),
        _ => None,
    }
}