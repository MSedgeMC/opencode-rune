//! Zero-`Value` preview binary encoding and decoding for [`ToolPayload`]:
//! - `preview::decode` scans length-prefixed binary `input` and `metadata` slices in place to
//!   populate [`ToolSummary`] while retaining compact `Box<[u8]>` slices for lazy expansion.
//! - `preview::encode` streams `RawSource::Json` directly into binary tags without allocating
//!   intermediate `serde_json::Value` maps, and copies `RawSource::Binary` verbatim.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use super::{R, W, read_value, value};
use crate::model::tool::codemode::ExecuteSummaryBuilder;
use crate::model::tool::hash::{KeyStr, 
    ArrayHasher, ObjectHasher, hash_bool, hash_f64, hash_i64, hash_null, hash_str,
};
use crate::model::tool::summary::{
    FileChangeStatus, InputScanResult, ToolFileSummary, ToolSummary, count_write_lines,
    summarize_file_entry, truncate_line,
};
use crate::model::tool::{
    PayloadBacking, RawSource, SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN, ToolPayload,
};

const MAX_DEPTH: usize = 128;

pub(in crate::model) fn decode_value(bytes: &[u8]) -> Option<Value> {
    let mut r = R { b: bytes, at: 0 };
    let v = read_value(&mut r, 0)?;
    (r.at == bytes.len()).then_some(v)
}

pub(super) fn write_tool_input(w: &mut W, payload: &ToolPayload) {
    match payload.backing() {
        PayloadBacking::Parsed { input, .. } => value(w, input),
        PayloadBacking::Raw(raw) => {
            if let Some(parsed) = raw.parsed_input.get() {
                value(w, parsed);
                return;
            }
            match &raw.source {
                RawSource::Binary { input, .. } => w.0.extend_from_slice(input),
                RawSource::Json { input, .. } => write_json_to_v4(w, input),
                RawSource::Synthetic { .. } | RawSource::SyntheticScriptError { .. } => {
                    value(w, payload.input());
                }
            }
        }
    }
}

pub(super) fn write_tool_metadata(w: &mut W, payload: &ToolPayload) {
    match payload.backing() {
        PayloadBacking::Parsed { metadata, .. } => value(w, metadata),
        PayloadBacking::Raw(raw) => {
            if let Some(parsed) = raw.parsed_metadata.get() {
                value(w, parsed);
                return;
            }
            match &raw.source {
                RawSource::Binary { metadata, .. } => w.0.extend_from_slice(metadata),
                RawSource::Json { metadata, error, ran, .. } => {
                    write_wire_metadata_to_v4(
                        w,
                        metadata,
                        raw.content_output.as_deref(),
                        error.as_deref(),
                        *ran,
                    );
                }
                RawSource::Synthetic { .. } | RawSource::SyntheticScriptError { .. } => {
                    value(w, payload.metadata());
                }
            }
        }
    }
}

#[inline]
fn patch_varint(buf: &mut Vec<u8>, pos: usize, mut v: usize) {
    if v < 0x80 {
        buf[pos] = v as u8;
        return;
    }
    let mut tmp = [0u8; 10];
    let mut len = 0;
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            tmp[len] = byte;
            len += 1;
            break;
        }
        tmp[len] = byte | 0x80;
        len += 1;
    }
    buf.splice(pos..=pos, tmp[..len].iter().copied());
}

struct V4Seed<'a>(&'a mut W);

impl<'de> DeserializeSeed<'de> for V4Seed<'_> {
    type Value = ();
    fn deserialize<D: serde::de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for V4Seed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.0.0.push(0);
        Ok(())
    }
    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        self.0.0.push(0);
        Ok(())
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<(), E> {
        self.0.0.push(if v { 2 } else { 1 });
        Ok(())
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> {
        self.0.0.push(3);
        self.0.i(v);
        Ok(())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> {
        match i64::try_from(v) {
            Ok(i) => {
                self.0.0.push(3);
                self.0.i(i);
            }
            Err(_) => {
                self.0.0.push(4);
                self.0.f(v as f64);
            }
        }
        Ok(())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<(), E> {
        if v.is_finite() {
            self.0.0.push(4);
            self.0.f(v);
        } else {
            self.0.0.push(0);
        }
        Ok(())
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        self.0.0.push(5);
        self.0.s(v);
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.0.0.push(6);
        let pos = self.0.0.len();
        self.0.0.push(0);
        let mut count = 0usize;
        while seq.next_element_seed(V4Seed(self.0))?.is_some() {
            count += 1;
        }
        patch_varint(&mut self.0.0, pos, count);
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.0.0.push(7);
        let pos = self.0.0.len();
        self.0.0.push(0);
        let mut count = 0usize;
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            self.0.s(&k);
            map.next_value_seed(V4Seed(self.0))?;
            count += 1;
        }
        patch_varint(&mut self.0.0, pos, count);
        Ok(())
    }
}

fn write_json_to_v4(w: &mut W, raw_json: &str) {
    let start = w.0.len();
    let mut de = serde_json::Deserializer::from_str(raw_json);
    if V4Seed(w).deserialize(&mut de).is_err() {
        w.0.truncate(start);
        w.0.push(0);
    }
}

fn write_wire_metadata_to_v4(
    w: &mut W,
    raw_meta: &str,
    content_output: Option<&str>,
    error: Option<&str>,
    ran: Option<i64>,
) {
    let extra = usize::from(error.is_some())
        + usize::from(content_output.is_some())
        + usize::from(ran.is_some());
    if extra == 0 {
        write_json_to_v4(w, raw_meta);
        return;
    }

    struct TopMetaWriter<'a> {
        w: &'a mut W,
        content_output: Option<&'a str>,
        error: Option<&'a str>,
        ran: Option<i64>,
        extra: usize,
    }

    impl<'de> Visitor<'de> for TopMetaWriter<'_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_unit<E: de::Error>(self) -> Result<(), E> {
            self.w.0.push(7);
            self.w.n(self.extra);
            write_virtual_meta_entries(self.w, self.content_output, self.error, self.ran);
            Ok(())
        }
        fn visit_none<E: de::Error>(self) -> Result<(), E> { self.visit_unit() }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> { self.visit_unit() }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> { self.visit_unit() }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> { self.visit_unit() }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> { self.visit_unit() }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> { self.visit_unit() }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            self.visit_unit()
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let has_out = self.content_output.is_some();
            let has_err = self.error.is_some();
            let has_ran = self.ran.is_some();
            self.w.0.push(7);
            let pos = self.w.0.len();
            self.w.0.push(0);
            let mut count = 0usize;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                let skip = (has_err && k.as_ref() == TOOL_ERROR)
                    || (has_out && (k.as_ref() == TOOL_OUTPUT || k.as_ref() == "output"))
                    || (has_ran && k.as_ref() == TOOL_RAN);
                if skip {
                    map.next_value::<IgnoredAny>()?;
                } else {
                    self.w.s(&k);
                    map.next_value_seed(V4Seed(self.w))?;
                    count += 1;
                }
            }
            write_virtual_meta_entries(self.w, self.content_output, self.error, self.ran);
            patch_varint(&mut self.w.0, pos, count + self.extra);
            Ok(())
        }
    }

    let start = w.0.len();
    let mut de = serde_json::Deserializer::from_str(raw_meta);
    if de.deserialize_any(TopMetaWriter { w, content_output, error, ran, extra }).is_err() {
        w.0.truncate(start);
        w.0.push(7);
        w.n(extra);
        write_virtual_meta_entries(w, content_output, error, ran);
    }
}

fn write_virtual_meta_entries(
    w: &mut W,
    content_output: Option<&str>,
    error: Option<&str>,
    ran: Option<i64>,
) {
    if let Some(err) = error {
        w.s(TOOL_ERROR);
        w.0.push(5);
        w.s(err);
    }
    if let Some(out) = content_output {
        w.s(TOOL_OUTPUT);
        w.0.push(5);
        w.s(out);
    }
    if let Some(r) = ran {
        w.s(TOOL_RAN);
        w.0.push(3);
        w.i(r);
    }
}

#[derive(Clone, Copy)]
enum BinAtom<'a> {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Str(&'a str),
    Compound,
}

impl<'a> BinAtom<'a> {
    fn as_str(self) -> Option<&'a str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    fn as_i64(self) -> Option<i64> {
        match self {
            Self::I64(i) => Some(i),
            _ => None,
        }
    }

    fn as_u64_count(self) -> Option<u64> {
        match self {
            Self::I64(i) => Some(if i >= 0 { i as u64 } else { 0 }),
            Self::F64(f) if f.is_finite() => Some(if f >= 0.0 { f as u64 } else { 0 }),
            _ => None,
        }
    }
}

fn read_bin_str<'a>(r: &mut R<'a>) -> Option<&'a str> {
    std::str::from_utf8(r.raw()?).ok()
}

fn scan_bin_any<'a>(r: &mut R<'a>, depth: usize) -> Option<(u64, BinAtom<'a>)> {
    if depth > MAX_DEPTH {
        return None;
    }
    Some(match r.u8()? {
        0 => (hash_null(), BinAtom::Null),
        1 => (hash_bool(false), BinAtom::Bool(false)),
        2 => (hash_bool(true), BinAtom::Bool(true)),
        3 => {
            let i = r.i()?;
            (hash_i64(i), BinAtom::I64(i))
        }
        4 => {
            let f = r.f()?;
            if f.is_finite() {
                (hash_f64(f), BinAtom::F64(f))
            } else {
                (hash_null(), BinAtom::Null)
            }
        }
        5 => {
            let s = read_bin_str(r)?;
            (hash_str(s), BinAtom::Str(s))
        }
        6 => {
            let n = r.n()?;
            let mut ah = ArrayHasher::new();
            for _ in 0..n {
                let (ih, _) = scan_bin_any(r, depth + 1)?;
                ah.push(ih);
            }
            (ah.finish(), BinAtom::Compound)
        }
        7 => {
            let n = r.n()?;
            let mut oh = ObjectHasher::new();
            for _ in 0..n {
                let k = read_bin_str(r)?;
                let (vh, _) = scan_bin_any(r, depth + 1)?;
                oh.insert(k, vh);
            }
            (oh.finish(), BinAtom::Compound)
        }
        _ => return None,
    })
}

pub(super) fn read_binary_input(r: &mut R<'_>, tool_name: &str) -> Option<(InputScanResult, Box<[u8]>)> {
    let start = r.at;
    let tag = *r.b.get(r.at)?;
    if tag != 7 {
        let (h, _) = scan_bin_any(r, 0)?;
        let bytes: Box<[u8]> = r.b.get(start..r.at)?.into();
        return Some((InputScanResult { input_hash: h, empty_input: true, ..Default::default() }, bytes));
    }
    r.at += 1;
    let n = r.n()?;
    let mut oh = ObjectHasher::new();
    let mut out = InputScanResult { empty_input: n == 0, ..Default::default() };
    let is_edit = matches!(tool_name, "edit" | "multiedit");
    let is_write = tool_name == "write";
    let is_exec = tool_name == "execute";
    let mut old_s: Option<&str> = None;
    let mut new_s: Option<&str> = None;
    let mut write_non_empty = false;
    for _ in 0..n {
        let k = read_bin_str(r)?;
        let (vh, atom) = scan_bin_any(r, 1)?;
        oh.insert(k, vh);
        match k {
            "filePath" => out.file_path = atom.as_str().map(Box::from),
            "path" => out.raw_path = atom.as_str().map(Box::from),
            "command" => out.command = atom.as_str().map(Box::from),
            "description" => out.description = atom.as_str().map(Box::from),
            "pattern" => out.pattern = atom.as_str().map(Box::from),
            "prompt" => {
                if let Some(p) = atom.as_str() {
                    out.prompt_title_line = Some(truncate_line(p.lines().next().unwrap_or("").trim()).into_boxed_str());
                }
            }
            "url" => out.url = atom.as_str().map(Box::from),
            "name" => out.input_name = atom.as_str().map(Box::from),
            "id" => out.input_id = atom.as_str().map(Box::from),
            "agent" => out.raw_agent = atom.as_str().map(Box::from),
            "subagent_type" => out.raw_subagent_type = atom.as_str().map(Box::from),
            "sessionID" => out.input_session_id = atom.as_str().filter(|s| !s.is_empty()).map(Box::from),
            "background" => out.input_background = atom.as_bool(),
            "code" if is_exec => {
                if let Some(code) = atom.as_str() {
                    out.has_code = !code.trim_end().is_empty();
                    out.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                }
            }
            "oldString" if is_edit => old_s = atom.as_str(),
            "newString" if is_edit => new_s = atom.as_str(),
            "content" if is_write => {
                out.write_lines = atom.as_str().and_then(count_write_lines);
                write_non_empty = out.write_lines.is_some();
            }
            _ => {}
        }
    }
    out.input_hash = oh.finish();
    if out.path().is_some() {
        out.input_draws_card = if is_edit {
            old_s.zip(new_s).is_some_and(|(o, nw)| o != nw)
        } else if is_write {
            write_non_empty
        } else {
            false
        };
    }
    let bytes: Box<[u8]> = r.b.get(start..r.at)?.into();
    Some((out, bytes))
}

fn scan_bin_files(r: &mut R<'_>) -> Option<(u64, Option<usize>, Box<[ToolFileSummary]>)> {
    if *r.b.get(r.at)? != 6 {
        let (h, _) = scan_bin_any(r, 1)?;
        return Some((h, None, Box::new([])));
    }
    r.at += 1;
    let count = r.n()?;
    let mut ah = ArrayHasher::new();
    let mut list = Vec::new();
    for idx in 0..count {
        if *r.b.get(r.at)? != 7 {
            let (ih, _) = scan_bin_any(r, 2)?;
            ah.push(ih);
            continue;
        }
        r.at += 1;
        let fields = r.n()?;
        let mut oh = ObjectHasher::new();
        let mut file: Option<Box<str>> = None;
        let mut additions: Option<Option<u64>> = None;
        let mut deletions: Option<Option<u64>> = None;
        let mut status: Option<Option<FileChangeStatus>> = None;
        let mut patch_is_str: Option<bool> = None;
        for _ in 0..fields {
            let k = read_bin_str(r)?;
            let (vh, atom) = scan_bin_any(r, 3)?;
            oh.insert(k, vh);
            match k {
                "file" => file = atom.as_str().map(Box::from),
                "additions" => additions = Some(atom.as_u64_count()),
                "deletions" => deletions = Some(atom.as_u64_count()),
                "status" => {
                    status = Some(atom.as_str().and_then(|s| match s {
                        "added" => Some(FileChangeStatus::Added),
                        "deleted" => Some(FileChangeStatus::Deleted),
                        "modified" => Some(FileChangeStatus::Modified),
                        _ => None,
                    }));
                }
                "patch" => patch_is_str = Some(atom.as_str().is_some()),
                _ => {}
            }
        }
        ah.push(oh.finish());
        if let Some(fsum) = summarize_file_entry(idx, file, additions, deletions, status, patch_is_str) {
            list.push(fsum);
        }
    }
    Some((ah.finish(), Some(count), list.into_boxed_slice()))
}

fn scan_bin_loaded(r: &mut R<'_>) -> Option<(u64, Option<usize>, bool)> {
    if *r.b.get(r.at)? != 6 {
        let (h, _) = scan_bin_any(r, 1)?;
        return Some((h, None, false));
    }
    r.at += 1;
    let count = r.n()?;
    let mut ah = ArrayHasher::new();
    let mut any_str = false;
    for _ in 0..count {
        let (ih, atom) = scan_bin_any(r, 2)?;
        if atom.as_str().is_some() {
            any_str = true;
        }
        ah.push(ih);
    }
    Some((ah.finish(), Some(count), any_str))
}

fn scan_bin_tool_calls(
    r: &mut R<'_>,
) -> Option<(u64, crate::model::tool::ExecuteSummary)> {
    r.at += 1;
    let count = r.n()?;
    let mut ah = ArrayHasher::new();
    let mut builder = ExecuteSummaryBuilder::new();
    for _ in 0..count {
        if *r.b.get(r.at)? != 7 {
            let (ih, _) = scan_bin_any(r, 2)?;
            ah.push(ih);
            builder.script.total += 1;
            continue;
        }
        r.at += 1;
        let fields = r.n()?;
        let mut item_oh = ObjectHasher::new();
        let mut raw_tool: Option<&str> = None;
        let mut raw_status: Option<&str> = None;
        let mut input_val: Option<Value> = None;
        for _ in 0..fields {
            let fk = read_bin_str(r)?;
            if fk == "input" && *r.b.get(r.at)? == 7 {
                let v = read_value(r, 3)?;
                item_oh.insert(fk, crate::model::tool::hash::hash_value(&v));
                input_val = Some(v);
                continue;
            }
            let (vh, atom) = scan_bin_any(r, 3)?;
            item_oh.insert(fk, vh);
            match fk {
                "tool" => raw_tool = atom.as_str(),
                "status" => raw_status = atom.as_str(),
                _ => {}
            }
        }
        ah.push(item_oh.finish());
        builder.push_decoded_call(raw_tool, raw_status, input_val.as_ref());
    }
    Some((ah.finish(), builder.finish()))
}
pub(super) fn read_binary_metadata(
    r: &mut R<'_>,
    in_scan: InputScanResult,
    in_bytes: Box<[u8]>,
) -> Option<ToolPayload> {
    let start = r.at;
    let mut summary = ToolSummary::default();
    summary.apply_input_scan(in_scan);
    if *r.b.get(r.at)? != 7 {
        let (mh, _) = scan_bin_any(r, 0)?;
        summary.metadata_hash = mh;
        let meta_bytes: Box<[u8]> = r.b.get(start..r.at)?.into();
        return Some(ToolPayload::from_binary(summary, in_bytes, meta_bytes, None, None));
    }
    r.at += 1;
    let n = r.n()?;
    let mut oh = ObjectHasher::new();
    let mut content_output: Option<Box<str>> = None;
    let mut meta_output: Option<Box<str>> = None;
    for _ in 0..n {
        let k = read_bin_str(r)?;
        match k {
            "files" => {
                let (fh, flen, fitems) = scan_bin_files(r)?;
                oh.insert(k, fh);
                summary.files_len = flen;
                summary.files = fitems;
                continue;
            }
            "loaded" => {
                let (lh, llen, lstr) = scan_bin_loaded(r)?;
                oh.insert(k, lh);
                summary.loaded_len = llen;
                summary.has_loaded_str = lstr;
                continue;
            }
            "toolCalls" if *r.b.get(r.at)? == 6 => {
                let (ch, exec) = scan_bin_tool_calls(r)?;
                oh.insert(k, ch);
                summary.execute = Some(Box::new(exec));
                continue;
            }
            _ => {}
        }
        let is_non_empty_obj = *r.b.get(r.at)? == 7 && r.b.get(r.at + 1).copied().unwrap_or(0) != 0;
        let (vh, atom) = scan_bin_any(r, 1)?;
        oh.insert(k, vh);
        match k {
            TOOL_ERROR => summary.error = atom.as_str().map(Box::from),
            TOOL_RAN => summary.ran = atom.as_i64(),
            TOOL_OUTPUT => content_output = atom.as_str().map(Box::from),
            "output" => meta_output = atom.as_str().map(Box::from),
            SHELL_MESSAGE => summary.shell_message = atom.as_bool() == Some(true),
            "sessionID" => summary.meta_session_id = atom.as_str().filter(|s| !s.is_empty()).map(Box::from),
            "shellID" => summary.shell_id = atom.as_str().map(Box::from),
            "jobID" => {
                summary.has_job_id_key = true;
                summary.job_id_non_null = !matches!(atom, BinAtom::Null);
                summary.job_id = atom.as_str().map(Box::from);
            }
            "status" => summary.meta_status = atom.as_str().map(Box::from),
            "name" => summary.meta_name = atom.as_str().filter(|s| !s.is_empty()).map(Box::from),
            "command" => summary.meta_command = atom.as_str().filter(|s| !s.is_empty()).map(Box::from),
            "exit" => summary.exit = atom.as_i64(),
            "timeout" => summary.timeout = atom.as_bool() == Some(true),
            "interrupted" => summary.interrupted = atom.as_bool() == Some(true),
            "truncated" => summary.truncated = atom.as_bool() == Some(true),
            "diagnostics" => summary.has_diagnostics = is_non_empty_obj,
            "error" => summary.meta_error = atom.as_bool(),
            "background" => summary.meta_background = atom.as_bool(),
            "repeatCount" => {
                summary.repeat_count = atom.as_i64().and_then(|v| u64::try_from(v).ok()).filter(|&v| v > 1);
            }
            "fromExecute" => summary.from_execute = atom.as_bool() == Some(true),
            "sourceCallID" => summary.source_call_id = atom.as_str().filter(|s| !s.is_empty()).map(Box::from),
            "scriptError" => summary.script_error = atom.as_bool() == Some(true),
            _ => {}
        }
    }
    summary.metadata_hash = oh.finish();
    let meta_bytes: Box<[u8]> = r.b.get(start..r.at)?.into();
    Some(ToolPayload::from_binary(summary, in_bytes, meta_bytes, content_output, meta_output))
}
