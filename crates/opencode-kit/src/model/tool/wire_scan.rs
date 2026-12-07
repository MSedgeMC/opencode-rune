//! Single-pass streaming raw-JSON metadata scanner, `"output"` byte-range splicer, and targeted
//! single-file `patch` reader for [`super::ToolPayload`].

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::calls_scan::{ToolCallsScan, scan_input_json};
use super::hash::{
    ArrayHasher, HashSeed, HashedAtom, KeyStr, ObjectHasher, hash_bool, hash_f64, hash_i64,
    hash_json_str, hash_null, hash_str, hash_u64_num,
};
use super::summary::{
    FileChangeStatus, InputScanResult, ToolDiagnosticSummary, ToolFileSummary, ToolSummary,
    is_chainable_patch, summarize_file_entry, tool_title_from_scan,
};
use super::{SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN};

macro_rules! non_compound_arms {
    ($ty:ty, |$h:ident| $wrap:expr) => {
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
        fn visit_unit<E: de::Error>(self) -> Result<$ty, E> { let $h = hash_null(); Ok($wrap) }
        fn visit_none<E: de::Error>(self) -> Result<$ty, E> { let $h = hash_null(); Ok($wrap) }
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<$ty, E> { let $h = hash_bool(v); Ok($wrap) }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<$ty, E> { let $h = hash_i64(v); Ok($wrap) }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<$ty, E> { let $h = hash_u64_num(v); Ok($wrap) }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<$ty, E> { let $h = hash_f64(v); Ok($wrap) }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<$ty, E> { let $h = hash_str(v); Ok($wrap) }
    };
}

macro_rules! hash_map_only {
    ($ty:ty, $fallback:expr, |$map:ident, $oh:ident| $body:block) => {
        impl<'de> de::Deserialize<'de> for $ty {
            fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $ty;
                    non_compound_arms!($ty, |h| ($fallback)(h));
                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<$ty, A::Error> {
                        let mut ah = ArrayHasher::new();
                        while let Some(HashSeed(h)) = seq.next_element()? { ah.push(h); }
                        Ok(($fallback)(ah.finish()))
                    }
                    fn visit_map<A: MapAccess<'de>>(self, mut $map: A) -> Result<$ty, A::Error> {
                        let mut $oh = ObjectHasher::new();
                        $body
                    }
                }
                d.deserialize_any(V)
            }
        }
    };
}

macro_rules! hash_seq_only {
    ($ty:ty, $fallback:expr, |$seq:ident, $ah:ident| $body:block) => {
        impl<'de> de::Deserialize<'de> for $ty {
            fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $ty;
                    non_compound_arms!($ty, |h| ($fallback)(h));
                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<$ty, A::Error> {
                        let mut oh = ObjectHasher::new();
                        while let Some((k, HashSeed(h))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                            oh.insert(&k, h);
                        }
                        Ok(($fallback)(oh.finish()))
                    }
                    fn visit_seq<A: SeqAccess<'de>>(self, mut $seq: A) -> Result<$ty, A::Error> {
                        let mut $ah = ArrayHasher::new();
                        $body
                    }
                }
                d.deserialize_any(V)
            }
        }
    };
}

macro_rules! skip_non_container {
    ($ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
        fn visit_unit<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_none<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> { Ok($default) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
    };
}

struct FileItemSeed {
    raw_index: usize,
}

impl<'de> DeserializeSeed<'de> for FileItemSeed {
    type Value = (u64, Option<ToolFileSummary>);
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(usize);
        impl<'de> Visitor<'de> for V {
            type Value = (u64, Option<ToolFileSummary>);
            non_compound_arms!((u64, Option<ToolFileSummary>), |h| (h, None));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                while let Some(HashSeed(h)) = seq.next_element()? { ah.push(h); }
                Ok((ah.finish(), None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                let mut file: Option<Box<str>> = None;
                let mut additions: Option<Option<u64>> = None;
                let mut deletions: Option<Option<u64>> = None;
                let mut status: Option<Option<FileChangeStatus>> = None;
                let mut patch_info: Option<(bool, bool)> = None;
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
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            patch_info = Some(match a.val.as_str() {
                                Some(p) => (true, is_chainable_patch(p)),
                                None => (false, false),
                            });
                        }
                        _ => {
                            let HashSeed(vh) = map.next_value()?;
                            oh.insert(&k, vh);
                        }
                    }
                }
                Ok((oh.finish(), summarize_file_entry(self.0, file, additions, deletions, status, patch_info)))
            }
        }
        d.deserialize_any(V(self.raw_index))
    }
}

struct FilesScan(u64, Option<usize>, Box<[ToolFileSummary]>);
hash_seq_only!(FilesScan, |h| FilesScan(h, None, Box::new([])), |seq, ah| {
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
});

struct LoadedScan(u64, Option<usize>, Box<[Box<str>]>);
hash_seq_only!(LoadedScan, |h| LoadedScan(h, None, Box::new([])), |seq, ah| {
    let mut len = 0usize;
    let mut paths = Vec::new();
    while let Some(item) = seq.next_element::<HashedAtom<'de>>()? {
        ah.push(item.hash);
        if let Some(s) = item.val.into_boxed_str() {
            paths.push(s);
        }
        len += 1;
    }
    Ok(LoadedScan(ah.finish(), Some(len), paths.into_boxed_slice()))
});

struct DiagPos(u64, (u64, u64));
hash_map_only!(DiagPos, |h| DiagPos(h, (0, 0)), |map, oh| {
    let (mut line, mut ch) = (0u64, 0u64);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match k.as_ref() {
            "line" => {
                let a = map.next_value::<HashedAtom<'de>>()?;
                oh.insert(&k, a.hash);
                line = a.val.as_u64().unwrap_or(0);
            }
            "character" => {
                let a = map.next_value::<HashedAtom<'de>>()?;
                oh.insert(&k, a.hash);
                ch = a.val.as_u64().unwrap_or(0);
            }
            _ => {
                let HashSeed(h) = map.next_value()?;
                oh.insert(&k, h);
            }
        }
    }
    Ok(DiagPos(oh.finish(), (line, ch)))
});

struct DiagRange(u64, (u64, u64));
hash_map_only!(DiagRange, |h| DiagRange(h, (0, 0)), |map, oh| {
    let mut start = (0u64, 0u64);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if k.as_ref() == "start" {
            let DiagPos(h, pos) = map.next_value()?;
            oh.insert(&k, h);
            start = pos;
        } else {
            let HashSeed(h) = map.next_value()?;
            oh.insert(&k, h);
        }
    }
    Ok(DiagRange(oh.finish(), start))
});

struct DiagItem(u64, Option<(u64, u64, Box<str>)>);
hash_map_only!(DiagItem, |h| DiagItem(h, None), |map, oh| {
    let mut sev_one = false;
    let mut pos = (0u64, 0u64);
    let mut msg: Option<Box<str>> = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match k.as_ref() {
            "severity" => {
                let a = map.next_value::<HashedAtom<'de>>()?;
                oh.insert(&k, a.hash);
                sev_one = a.val.as_i64() == Some(1);
            }
            "range" => {
                let DiagRange(h, p) = map.next_value()?;
                oh.insert(&k, h);
                pos = p;
            }
            "message" => {
                let a = map.next_value::<HashedAtom<'de>>()?;
                oh.insert(&k, a.hash);
                msg = a.val.into_boxed_str();
            }
            _ => {
                let HashSeed(h) = map.next_value()?;
                oh.insert(&k, h);
            }
        }
    }
    Ok(DiagItem(oh.finish(), sev_one.then(|| (pos.0, pos.1, msg.unwrap_or_default()))))
});

struct FileDiagSeed<'a> {
    file: &'a str,
    out: &'a mut Vec<ToolDiagnosticSummary>,
}

impl<'de> DeserializeSeed<'de> for FileDiagSeed<'_> {
    type Value = u64;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<u64, D::Error> {
        struct V<'a>(&'a str, &'a mut Vec<ToolDiagnosticSummary>);
        impl<'de> Visitor<'de> for V<'_> {
            type Value = u64;
            non_compound_arms!(u64, |h| h);
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u64, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(h))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, h);
                }
                Ok(oh.finish())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
                let mut ah = ArrayHasher::new();
                let start_len = self.1.len();
                while self.1.len() - start_len < 3 {
                    let Some(DiagItem(h, item)) = seq.next_element()? else {
                        return Ok(ah.finish());
                    };
                    ah.push(h);
                    if let Some((line, character, message)) = item {
                        self.1.push(ToolDiagnosticSummary { file: self.0.into(), line, character, message });
                    }
                }
                while let Some(HashSeed(h)) = seq.next_element()? {
                    ah.push(h);
                }
                Ok(ah.finish())
            }
        }
        d.deserialize_any(V(self.file, self.out))
    }
}

struct DiagnosticsScan(u64, Box<[ToolDiagnosticSummary]>);
hash_map_only!(DiagnosticsScan, |h| DiagnosticsScan(h, Box::new([])), |map, oh| {
    let mut out = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        out.retain(|d: &ToolDiagnosticSummary| d.file.as_ref() != k.as_ref());
        let h = map.next_value_seed(FileDiagSeed { file: &k, out: &mut out })?;
        oh.insert(&k, h);
    }
    Ok(DiagnosticsScan(oh.finish(), out.into_boxed_slice()))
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
/// [`InputScanResult`] and splicing string `"output"` (or any `"output"` superseded by
/// `content_output`) out of the retained raw slice so tool output text is stored at most once.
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
        skip_non_container!(Option<ObjectHasher>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut oh = ObjectHasher::new();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    TOOL_ERROR => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if self.summary.error.is_none() {
                            self.summary.error = a.val.into_boxed_str();
                        }
                    }
                    TOOL_RAN => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if self.summary.ran.is_none() {
                            self.summary.ran = a.val.as_i64();
                        }
                    }
                    TOOL_OUTPUT => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        if !self.wire_has_content {
                            *self.content_out = a.val.into_boxed_str();
                        }
                    }
                    "output" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                            self.output_members.push(m);
                        }
                        if !self.wire_has_content {
                            let mut sub_de = serde_json::Deserializer::from_str(rv.get());
                            let a: HashedAtom<'_> = de::Deserialize::deserialize(&mut sub_de).map_err(de::Error::custom)?;
                            oh.insert(&k, a.hash);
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
                        let ToolCallsScan(ch, exec) = map.next_value()?;
                        oh.insert(&k, ch);
                        self.summary.execute = exec.map(Box::new);
                    }
                    "loaded" => {
                        let LoadedScan(lh, llen, litems) = map.next_value()?;
                        oh.insert(&k, lh);
                        self.summary.loaded_len = llen;
                        self.summary.loaded = litems;
                    }
                    "diagnostics" => {
                        let DiagnosticsScan(dh, diags) = map.next_value()?;
                        oh.insert(&k, dh);
                        self.summary.diagnostics = diags;
                    }
                    "count" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_count = a.val.as_u64();
                    }
                    "matches" => {
                        let a = map.next_value::<HashedAtom<'de>>()?;
                        oh.insert(&k, a.hash);
                        self.summary.meta_matches = a.val.as_u64();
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
    let parsed = de
        .deserialize_any(MetaVisitor {
            raw_src: metadata_raw,
            wire_has_content,
            summary: &mut summary,
            content_out: &mut content_out,
            meta_out: &mut meta_out,
            output_members: &mut output_members,
        })
        .and_then(|res| {
            de.end()?;
            Ok(res)
        });

    let (valid_json, obj_hasher) = match parsed {
        Ok(oh) => (true, oh),
        Err(_) => {
            let input_kept = std::mem::take(&mut summary.input);
            summary = ToolSummary {
                input: input_kept,
                error: wire_error.clone(),
                ran: wire_ran,
                ..Default::default()
            };
            content_out = wire_content_out.clone();
            meta_out = preset_meta_out;
            output_members.clear();
            (false, None)
        }
    };

    if content_out.is_some() {
        meta_out = None;
    }

    let has_virtual = wire_error.is_some()
        || content_out.is_some()
        || meta_out.is_some()
        || wire_ran.is_some();

    summary.metadata_hash = match (obj_hasher, has_virtual) {
        (Some(mut oh), _) => {
            if let Some(err) = wire_error.as_deref() {
                oh.insert(TOOL_ERROR, hash_str(err));
            }
            if let Some(out) = content_out.as_deref() {
                oh.remove("output");
                oh.insert(TOOL_OUTPUT, hash_str(out));
            } else if let Some(mo) = meta_out.as_deref() {
                oh.insert("output", hash_str(mo));
            }
            if let Some(ran) = wire_ran {
                oh.insert(TOOL_RAN, hash_i64(ran));
            }
            oh.finish()
        }
        (None, true) => {
            let mut oh = ObjectHasher::new();
            if let Some(err) = wire_error.as_deref() {
                oh.insert(TOOL_ERROR, hash_str(err));
            }
            if let Some(out) = content_out.as_deref() {
                oh.insert(TOOL_OUTPUT, hash_str(out));
            } else if let Some(mo) = meta_out.as_deref() {
                oh.insert("output", hash_str(mo));
            }
            if let Some(ran) = wire_ran {
                oh.insert(TOOL_RAN, hash_i64(ran));
            }
            oh.finish()
        }
        (None, false) => {
            if valid_json { hash_json_str(metadata_raw) } else { hash_null() }
        }
    };

    let cleaned_meta = if !output_members.is_empty() && (content_out.is_some() || meta_out.is_some()) {
        splice_out_members(metadata_raw, &output_members)
    } else {
        metadata_raw.into()
    };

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

/// Extracts ONLY `metadata.files[target_index].patch` in one streaming pass via `IgnoredAny`,
/// skipping sibling patches and `filediff` before/after file texts without building a `Value` tree.
pub(crate) fn extract_file_patch(metadata_raw: &str, target_index: usize) -> Option<String> {
    struct PatchObj(Option<String>);
    impl<'de> de::Deserialize<'de> for PatchObj {
        fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                skip_non_container!(PatchObj, PatchObj(None));
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PatchObj, A::Error> {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(PatchObj(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PatchObj, A::Error> {
                    let mut patch = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        if k.as_ref() == "patch" {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            patch = a.val.as_str().map(str::to_owned);
                        } else {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(PatchObj(patch))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct FilesAtSeed(usize);
    impl<'de> DeserializeSeed<'de> for FilesAtSeed {
        type Value = Option<String>;
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Option<String>, D::Error> {
            struct V(usize);
            impl<'de> Visitor<'de> for V {
                skip_non_container!(Option<String>, None);
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<String>, A::Error> {
                    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                    Ok(None)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<String>, A::Error> {
                    for _ in 0..self.0 {
                        if seq.next_element::<IgnoredAny>()?.is_none() {
                            return Ok(None);
                        }
                    }
                    let found = seq.next_element::<PatchObj>()?.and_then(|p| p.0);
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(found)
                }
            }
            d.deserialize_any(V(self.0))
        }
    }

    struct TopVisitor(usize);
    impl<'de> Visitor<'de> for TopVisitor {
        skip_non_container!(Option<String>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<String>, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<String>, A::Error> {
            let mut found = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "files" {
                    found = map.next_value_seed(FilesAtSeed(self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }

    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    de.deserialize_any(TopVisitor(target_index))
        .and_then(|res| {
            de.end()?;
            Ok(res)
        })
        .ok()
        .flatten()
}