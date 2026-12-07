//! Single-pass streaming raw-JSON summary scanners for [`super::ToolSummary`] and
//! [`super::InputScanResult`].

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::calls_scan::{ToolCallsScan, ToolCallsSeed};
use super::hash::{
    ArrayHasher, HashAndStrFlag, HashSeed, HashedAtom, KeyStr, NonEmptyObjScan, ObjectHasher,
    hash_bool, hash_f64, hash_i64, hash_json_str, hash_null, hash_str, hash_u64_num,
};
use super::summary::{
    FileChangeStatus, InputScanResult, ToolFileSummary, ToolSummary, summarize_file_entry,
    tool_title_from_scan, truncate_line,
};
use super::{SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN, ToolStatus};

pub(crate) fn scan_input_json(tool_name: &str, raw: &str) -> InputScanResult {
    struct InputVisitor<'a> {
        tool_name: &'a str,
    }
    impl<'de> Visitor<'de> for InputVisitor<'_> {
        type Value = InputScanResult;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_null(), empty_input: true, ..Default::default() })
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_null(), empty_input: true, ..Default::default() })
        }
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_bool(v), empty_input: true, ..Default::default() })
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_i64(v), empty_input: true, ..Default::default() })
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_u64_num(v), empty_input: true, ..Default::default() })
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_f64(v), empty_input: true, ..Default::default() })
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(InputScanResult { input_hash: hash_str(v), empty_input: true, ..Default::default() })
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut ah = ArrayHasher::new();
            while let Some(HashSeed(h)) = seq.next_element()? {
                ah.push(h);
            }
            Ok(InputScanResult { input_hash: ah.finish(), empty_input: true, ..Default::default() })
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut oh = ObjectHasher::new();
            let mut out = InputScanResult { empty_input: true, ..Default::default() };
            let is_edit = matches!(self.tool_name, "edit" | "multiedit");
            let is_write = self.tool_name == "write";
            let is_exec = self.tool_name == "execute";
            let mut old_str: Option<Cow<'de, str>> = None;
            let mut new_str: Option<Cow<'de, str>> = None;
            let mut has_write_content = false;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                out.empty_input = false;
                match k.as_ref() {
                    "filePath" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.file_path = a.val.into_boxed_str();
                    }
                    "path" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.raw_path = a.val.into_boxed_str();
                    }
                    "command" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.command = a.val.into_boxed_str();
                    }
                    "description" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.description = a.val.into_boxed_str();
                    }
                    "pattern" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.pattern = a.val.into_boxed_str();
                    }
                    "prompt" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if let Some(p) = a.val.as_str() {
                            let line = p.lines().next().unwrap_or("").trim();
                            out.prompt_title_line = Some(truncate_line(line).into_boxed_str());
                        }
                    }
                    "url" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.url = a.val.into_boxed_str();
                    }
                    "name" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.input_name = a.val.into_boxed_str();
                    }
                    "id" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.input_id = a.val.into_boxed_str();
                    }
                    "agent" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.raw_agent = a.val.into_boxed_str();
                    }
                    "subagent_type" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.raw_subagent_type = a.val.into_boxed_str();
                    }
                    "sessionID" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.input_session_id = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "background" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        out.input_background = a.val.as_bool();
                    }
                    "code" if is_exec => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if let Some(code) = a.val.as_str() {
                            out.has_code = !code.trim_end().is_empty();
                            out.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                        }
                    }
                    "oldString" if is_edit => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if let super::hash::Atom::Str(s) = a.val {
                            old_str = Some(s);
                        }
                    }
                    "newString" if is_edit => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if let super::hash::Atom::Str(s) = a.val {
                            new_str = Some(s);
                        }
                    }
                    "content" if is_write => {
                        let f = map.next_value::<HashAndStrFlag>()?;
                        oh.insert(&k, f.hash);
                        has_write_content = f.non_empty_str;
                        out.write_lines = f.write_lines;
                    }
                    _ => {
                        let HashSeed(vh) = map.next_value()?;
                        oh.insert(&k, vh);
                    }
                }
            }
            out.input_hash = oh.finish();
            if out.path().is_some() {
                out.input_draws_card = if is_edit {
                    old_str.zip(new_str).is_some_and(|(o, n)| o != n)
                } else if is_write {
                    has_write_content
                } else {
                    false
                };
            }
            Ok(out)
        }
    }
    let mut de = serde_json::Deserializer::from_str(raw);
    de.deserialize_any(InputVisitor { tool_name }).unwrap_or_else(|_| InputScanResult {
        input_hash: hash_null(),
        empty_input: true,
        ..Default::default()
    })
}

struct FileItemSeed {
    raw_index: usize,
}

impl<'de> de::DeserializeSeed<'de> for FileItemSeed {
    type Value = (u64, Option<ToolFileSummary>);
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(usize);
        impl<'de> Visitor<'de> for V {
            type Value = (u64, Option<ToolFileSummary>);
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("file item") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok((hash_null(), None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok((hash_null(), None)) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok((hash_bool(v), None)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok((hash_i64(v), None)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok((hash_u64_num(v), None)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok((hash_f64(v), None)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok((hash_str(v), None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                while let Some(HashSeed(h)) = seq.next_element()? {
                    ah.push(h);
                }
                Ok((ah.finish(), None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                let mut file: Option<Box<str>> = None;
                let mut additions: Option<Option<u64>> = None;
                let mut deletions: Option<Option<u64>> = None;
                let mut status: Option<Option<FileChangeStatus>> = None;
                let mut patch_is_str: Option<bool> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "file" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            file = a.val.into_boxed_str();
                        }
                        "additions" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            additions = Some(a.val.as_count());
                        }
                        "deletions" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            deletions = Some(a.val.as_count());
                        }
                        "status" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            status = Some(a.val.as_str().and_then(FileChangeStatus::parse));
                        }
                        "patch" => {
                            let f = map.next_value::<HashAndStrFlag>()?;
                            oh.insert(&k, f.hash);
                            patch_is_str = Some(f.is_str);
                        }
                        _ => {
                            let HashSeed(vh) = map.next_value()?;
                            oh.insert(&k, vh);
                        }
                    }
                }
                Ok((oh.finish(), summarize_file_entry(self.0, file, additions, deletions, status, patch_is_str)))
            }
        }
        d.deserialize_any(V(self.raw_index))
    }
}

struct FilesScan(u64, Option<usize>, Box<[ToolFileSummary]>);

impl<'de> de::Deserialize<'de> for FilesScan {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FilesScan;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<FilesScan, E> { Ok(FilesScan(hash_null(), None, Box::new([]))) }
            fn visit_none<E: de::Error>(self) -> Result<FilesScan, E> { Ok(FilesScan(hash_null(), None, Box::new([]))) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<FilesScan, E> { Ok(FilesScan(hash_bool(v), None, Box::new([]))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<FilesScan, E> { Ok(FilesScan(hash_i64(v), None, Box::new([]))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<FilesScan, E> { Ok(FilesScan(hash_u64_num(v), None, Box::new([]))) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<FilesScan, E> { Ok(FilesScan(hash_f64(v), None, Box::new([]))) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<FilesScan, E> { Ok(FilesScan(hash_str(v), None, Box::new([]))) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FilesScan, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(h))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, h);
                }
                Ok(FilesScan(oh.finish(), None, Box::new([])))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FilesScan, A::Error> {
                let mut ah = ArrayHasher::new();
                let mut summaries = Vec::new();
                let mut idx = 0usize;
                while let Some((h, sum)) = seq.next_element_seed(FileItemSeed { raw_index: idx })? {
                    ah.push(h);
                    if let Some(s) = sum {
                        summaries.push(s);
                    }
                    idx += 1;
                }
                Ok(FilesScan(ah.finish(), Some(idx), summaries.into_boxed_slice()))
            }
        }
        d.deserialize_any(V)
    }
}

struct LoadedScan(u64, Option<usize>, bool);

impl<'de> de::Deserialize<'de> for LoadedScan {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LoadedScan;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_null(), None, false)) }
            fn visit_none<E: de::Error>(self) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_null(), None, false)) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_bool(v), None, false)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_i64(v), None, false)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_u64_num(v), None, false)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_f64(v), None, false)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<LoadedScan, E> { Ok(LoadedScan(hash_str(v), None, false)) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<LoadedScan, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(h))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, h);
                }
                Ok(LoadedScan(oh.finish(), None, false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<LoadedScan, A::Error> {
                let mut ah = ArrayHasher::new();
                let mut len = 0usize;
                let mut any_str = false;
                while let Some(item) = seq.next_element::<HashAndStrFlag>()? {
                    any_str |= item.is_str;
                    ah.push(item.hash);
                    len += 1;
                }
                Ok(LoadedScan(ah.finish(), Some(len), any_str))
            }
        }
        d.deserialize_any(V)
    }
}

/// Scans wire `input` + `metadata` JSON slices in a single streaming pass without constructing
/// `Value` trees, returning `(title, ToolSummary, effective_content_output, meta_output)`.
pub(crate) fn summarize_wire_json(
    tool_name: &str,
    status: &ToolStatus,
    input_raw: &str,
    metadata_raw: &std::sync::Arc<str>,
    content_output: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
) -> (String, ToolSummary, Option<Box<str>>, Option<Box<str>>) {
    let in_scan = scan_input_json(tool_name, input_raw);
    let title = tool_title_from_scan(tool_name, &in_scan);
    let mut summary = ToolSummary::default();
    summary.apply_input_scan(in_scan);
    summary.error = wire_error;
    summary.ran = wire_ran;

    let mut content_out = content_output;
    let mut meta_out: Option<Box<str>> = None;

    struct MetaVisitor<'a> {
        meta_buf: &'a std::sync::Arc<str>,
        status: &'a ToolStatus,
        summary: &'a mut ToolSummary,
        content_out: &'a mut Option<Box<str>>,
        meta_out: &'a mut Option<Box<str>>,
    }

    impl<'de> Visitor<'de> for MetaVisitor<'_> {
        type Value = Option<ObjectHasher>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut oh = ObjectHasher::new();
            let has_content_text = self.content_out.is_some();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    TOOL_ERROR => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        if self.summary.error.is_none() {
                            self.summary.error = a.val.into_boxed_str();
                        }
                    }
                    TOOL_RAN => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        if self.summary.ran.is_none() {
                            self.summary.ran = a.val.as_i64();
                        }
                    }
                    TOOL_OUTPUT => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        if self.content_out.is_none() {
                            *self.content_out = a.val.into_boxed_str();
                        }
                    }
                    "output" if has_content_text => {
                        map.next_value::<IgnoredAny>()?;
                    }
                    "output" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if *self.status == ToolStatus::Running || self.content_out.is_none() {
                            *self.meta_out = a.val.into_boxed_str();
                        }
                    }
                    "files" => {
                        let FilesScan(fh, flen, fitems) = map.next_value()?;
                        oh.insert(&k, fh);
                        self.summary.files_len = flen;
                        self.summary.files = fitems;
                    }
                    "toolCalls" => {
                        let ToolCallsScan(ch, exec) = map.next_value_seed(ToolCallsSeed(self.meta_buf))?;
                        oh.insert(&k, ch);
                        self.summary.execute = exec.map(Box::new);
                    }
                    "loaded" => {
                        let LoadedScan(lh, llen, lstr) = map.next_value()?;
                        oh.insert(&k, lh);
                        self.summary.loaded_len = llen;
                        self.summary.has_loaded_str = lstr;
                    }
                    SHELL_MESSAGE => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.shell_message = a.val.as_bool() == Some(true);
                    }
                    "sessionID" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_session_id = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "shellID" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.shell_id = a.val.into_boxed_str();
                    }
                    "jobID" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.has_job_id_key = true;
                        self.summary.job_id_non_null = !a.val.is_null();
                        self.summary.job_id = a.val.into_boxed_str();
                    }
                    "status" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_status = a.val.into_boxed_str();
                    }
                    "name" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_name = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "command" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_command = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "exit" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.exit = a.val.as_i64();
                    }
                    "timeout" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.timeout = a.val.as_bool() == Some(true);
                    }
                    "interrupted" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.interrupted = a.val.as_bool() == Some(true);
                    }
                    "truncated" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.truncated = a.val.as_bool() == Some(true);
                    }
                    "diagnostics" => {
                        let d = map.next_value::<NonEmptyObjScan>()?;
                        oh.insert(&k, d.hash);
                        self.summary.has_diagnostics = d.non_empty_obj;
                    }
                    "error" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_error = a.val.as_bool();
                    }
                    "background" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_background = a.val.as_bool();
                    }
                    "repeatCount" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.repeat_count = a.val.as_u64().filter(|&n| n > 1);
                    }
                    "fromExecute" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.from_execute = a.val.as_bool() == Some(true);
                    }
                    "sourceCallID" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.source_call_id = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "scriptError" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.script_error = a.val.as_bool() == Some(true);
                    }
                    _ => {
                        let HashSeed(vh) = map.next_value()?;
                        oh.insert(&k, vh);
                    }
                }
            }
            Ok(Some(oh))
        }
    }

    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    let obj_hasher = de
        .deserialize_any(MetaVisitor {
            meta_buf: metadata_raw,
            status,
            summary: &mut summary,
            content_out: &mut content_out,
            meta_out: &mut meta_out,
        })
        .ok()
        .flatten();

    let has_virtual = summary.error.is_some() || content_out.is_some() || summary.ran.is_some();
    summary.metadata_hash = match (obj_hasher, has_virtual) {
        (Some(mut oh), _) => {
            if let Some(err) = summary.error.as_deref() {
                oh.insert(TOOL_ERROR, hash_str(err));
            }
            if let Some(out) = content_out.as_deref() {
                oh.insert(TOOL_OUTPUT, hash_str(out));
            }
            if let Some(ran) = summary.ran {
                oh.insert(TOOL_RAN, hash_i64(ran));
            }
            oh.finish()
        }
        (None, true) => {
            let mut oh = ObjectHasher::new();
            if let Some(err) = summary.error.as_deref() {
                oh.insert(TOOL_ERROR, hash_str(err));
            }
            if let Some(out) = content_out.as_deref() {
                oh.insert(TOOL_OUTPUT, hash_str(out));
            }
            if let Some(ran) = summary.ran {
                oh.insert(TOOL_RAN, hash_i64(ran));
            }
            oh.finish()
        }
        (None, false) => hash_json_str(metadata_raw),
    };

    (title, summary, content_out, meta_out)
}
