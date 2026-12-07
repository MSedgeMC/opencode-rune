//! Unified single-pass streaming scanner for tool `input` JSON and Code Mode `metadata.toolCalls`.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::codemode::{
    CODEMODE_LLM_TOOL, ExecuteSummary, ExecuteSummaryBuilder, InnerInputMeta, first_trimmed_line,
    inner_status, normalize_codemode_tool_name,
};
use super::hash::{
    ArrayHasher, Atom, HashSeed, HashedAtom, KeyStr, ObjectHasher, hash_bool, hash_f64, hash_i64,
    hash_json_str, hash_null, hash_str, hash_u64_num,
};
use super::summary::{
    CustomInputSummary, InputScanResult, count_write_lines, one_line_prefix, truncate_line,
};

const GENERIC_LABELS: [&str; 6] = ["description", "query", "url", "path", "pattern", "name"];

fn is_always_builtin(raw_tool: &str) -> bool {
    matches!(
        raw_tool,
        "shell"
            | "bash"
            | "execute"
            | "codemode_search"
            | "search"
            | "codemode_llm"
            | "llm"
            | "edit"
            | "multiedit"
            | "write"
            | "patch"
            | "apply_patch"
            | "read"
            | "list"
            | "glob"
            | "grep"
            | "webfetch"
            | "fetch"
            | "websearch"
            | "skill"
            | "subagent"
            | "task"
            | "agent"
            | "question"
            | "todowrite"
    )
}

struct CustomEntry {
    key: Box<str>,
    mcp_preview: Box<str>,
    mcp_complex: bool,
    generic_val: Option<Box<str>>,
}

#[derive(Default)]
struct CustomBuilder {
    entries: Vec<CustomEntry>,
}

impl CustomBuilder {
    fn upsert(&mut self, key: &str, mcp_preview: Box<str>, mcp_complex: bool, generic_val: Option<Box<str>>) {
        if let Some(slot) = self.entries.iter_mut().find(|e| e.key.as_ref() == key) {
            slot.mcp_preview = mcp_preview;
            slot.mcp_complex = mcp_complex;
            slot.generic_val = generic_val;
            return;
        }
        self.entries.push(CustomEntry {
            key: key.into(),
            mcp_preview,
            mcp_complex,
            generic_val,
        });
    }

    fn finish(self) -> CustomInputSummary {
        let arg_count = self.entries.len();
        let has_complex_arg = arg_count > 3 || self.entries.iter().any(|e| e.mcp_complex);
        let mcp_args = self
            .entries
            .iter()
            .take(3)
            .map(|e| (e.key.clone(), e.mcp_preview.clone()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let generic_args = self
            .entries
            .into_iter()
            .filter(|e| !GENERIC_LABELS.contains(&e.key.as_ref()))
            .filter_map(|e| e.generic_val.map(|v| format!("{}={v}", e.key).into_boxed_str()))
            .take(3)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        CustomInputSummary { arg_count, has_complex_arg, mcp_args, generic_args }
    }
}

struct CustomAtom<'de> {
    atom: HashedAtom<'de>,
    mcp_preview: Box<str>,
    mcp_complex: bool,
    generic_val: Option<Box<str>>,
}

impl<'de> CustomAtom<'de> {
    fn from_atom(atom: HashedAtom<'de>) -> Self {
        let (mcp_preview, mcp_complex, generic_val) = match &atom.val {
            Atom::Null => ("null".into(), false, None),
            Atom::Bool(b) => {
                let s: Box<str> = b.to_string().into();
                (s.clone(), false, Some(s))
            }
            Atom::I64(i) => {
                let s: Box<str> = i.to_string().into();
                (s.clone(), false, Some(s))
            }
            Atom::U64(u) => {
                let s: Box<str> = u.to_string().into();
                (s.clone(), false, Some(s))
            }
            Atom::F64(f) => match serde_json::Number::from_f64(*f) {
                Some(n) => {
                    let s: Box<str> = n.to_string().into();
                    (s.clone(), false, Some(s))
                }
                None => ("null".into(), false, None),
            },
            Atom::Str(s) => {
                let (mut clipped, over) = one_line_prefix(s, 32);
                if over {
                    clipped.pop();
                    clipped.push('\u{2026}');
                }
                let expand = over || s.contains('\n');
                let quoted = serde_json::to_string(&clipped).unwrap_or(clipped).into_boxed_str();
                let gen_v: Box<str> = if s.len() <= 512 {
                    s.as_ref().into()
                } else {
                    one_line_prefix(s, 512).0.into_boxed_str()
                };
                (quoted, expand, Some(gen_v))
            }
            Atom::Seq(n) => (
                if *n == 0 { "[]".into() } else { format!("[\u{2026}{n}]").into() },
                *n > 0,
                None,
            ),
            Atom::Map(n) => (
                if *n == 0 { "{}".into() } else { "{\u{2026}}".into() },
                *n > 0,
                None,
            ),
        };
        Self { atom, mcp_preview, mcp_complex, generic_val }
    }
}

impl<'de> de::Deserialize<'de> for CustomAtom<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CustomAtom<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_null(), val: Atom::Null }))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_null(), val: Atom::Null }))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_bool(v), val: Atom::Bool(v) }))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_i64(v), val: Atom::I64(v) }))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_u64_num(v), val: Atom::U64(v) }))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_f64(v), val: Atom::F64(v) }))
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_str(v), val: Atom::Str(Cow::Borrowed(v)) }))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_str(v), val: Atom::Str(Cow::Owned(v.to_owned())) }))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(HashedAtom { hash: hash_str(&v), val: Atom::Str(Cow::Owned(v)) }))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                let mut len = 0usize;
                let mut short_ok = true;
                let mut parts: Vec<String> = Vec::new();
                while len < 3 && short_ok {
                    let Some(item) = seq.next_element::<HashedAtom<'de>>()? else { break };
                    ah.push(item.hash);
                    len += 1;
                    match item.val {
                        Atom::Null => parts.push("null".into()),
                        Atom::Bool(b) => parts.push(b.to_string()),
                        Atom::I64(i) => parts.push(i.to_string()),
                        Atom::U64(u) => parts.push(u.to_string()),
                        Atom::F64(f) => match serde_json::Number::from_f64(f) {
                            Some(n) => parts.push(n.to_string()),
                            None => parts.push("null".into()),
                        },
                        Atom::Str(s) if !s.contains('\n') && s.chars().count() <= 32 => {
                            parts.push(serde_json::to_string(&*s).unwrap_or_else(|_| s.into_owned()));
                        }
                        _ => short_ok = false,
                    }
                }
                while let Some(HashSeed(h)) = seq.next_element()? {
                    ah.push(h);
                    len += 1;
                    short_ok = false;
                }
                let (mcp_preview, mcp_complex) = if len == 0 {
                    ("[]".into(), false)
                } else if short_ok && len <= 3 {
                    let joined = parts.join(", ");
                    if joined.len() <= 30 {
                        (format!("[{joined}]").into(), false)
                    } else {
                        (format!("[\u{2026}{len}]").into(), true)
                    }
                } else {
                    (format!("[\u{2026}{len}]").into(), true)
                };
                Ok(CustomAtom {
                    atom: HashedAtom { hash: ah.finish(), val: Atom::Seq(len) },
                    mcp_preview,
                    mcp_complex,
                    generic_val: None,
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                let mut m = map;
                let mut len = 0usize;
                while let Some((k, HashSeed(v))) = m.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, v);
                    len += 1;
                }
                Ok(CustomAtom::from_atom(HashedAtom { hash: oh.finish(), val: Atom::Map(len) }))
            }
        }
        d.deserialize_any(V)
    }
}

struct RawInputVisitor<'a> {
    raw_tool: &'a str,
    inner_codemode: bool,
}

impl<'de> Visitor<'de> for RawInputVisitor<'_> {
    type Value = (u64, InnerInputMeta);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(non_obj_input(hash_null())) }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(non_obj_input(hash_null())) }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(non_obj_input(hash_bool(v))) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(non_obj_input(hash_i64(v))) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(non_obj_input(hash_u64_num(v))) }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(non_obj_input(hash_f64(v))) }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(non_obj_input(hash_str(v))) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut ah = ArrayHasher::new();
        while let Some(HashSeed(h)) = seq.next_element()? {
            ah.push(h);
        }
        Ok(non_obj_input(ah.finish()))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let need_agent = self.inner_codemode && self.raw_tool == "agent";
        let is_edit = if self.inner_codemode {
            matches!(self.raw_tool, "edit" | "multiedit" | "apply_patch" | "patch")
        } else {
            matches!(self.raw_tool, "edit" | "multiedit")
        };
        let maybe_write = if self.inner_codemode {
            matches!(self.raw_tool, "write" | "Bun")
        } else {
            self.raw_tool == "write"
        };
        let is_exec = self.raw_tool == "execute";
        let is_llm = matches!(self.raw_tool, "llm" | CODEMODE_LLM_TOOL);
        let is_question = self.raw_tool == "question";
        let mut custom = (!is_always_builtin(self.raw_tool)).then(CustomBuilder::default);

        let mut meta = InnerInputMeta { is_object: true, ..Default::default() };
        let mut scan = InputScanResult { empty_input: true, ..Default::default() };
        let mut oh = ObjectHasher::new();
        let mut without_desc = need_agent.then(ObjectHasher::new);
        let mut old_str: Option<Cow<'de, str>> = None;
        let mut new_str: Option<Cow<'de, str>> = None;
        let mut has_write_content = false;
        let mut llm_label: Option<Box<str>> = None;
        let mut llm_model: Option<Box<str>> = None;
        let mut llm_prompt: Option<Box<str>> = None;

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            scan.empty_input = false;
            let next_atom = |map: &mut A, cb: &mut Option<CustomBuilder>, key: &str| -> Result<HashedAtom<'de>, A::Error> {
                if let Some(cb) = cb {
                    let ca = map.next_value::<CustomAtom<'de>>()?;
                    cb.upsert(key, ca.mcp_preview, ca.mcp_complex, ca.generic_val);
                    Ok(ca.atom)
                } else {
                    map.next_value::<HashedAtom<'de>>()
                }
            };
            let vh = match k.as_ref() {
                "method" if self.inner_codemode || custom.is_some() => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    meta.has_method_key = true;
                    meta.method_hash = a.hash;
                    meta.method = a.val.into_boxed_str();
                    a.hash
                }
                "filePath" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.file_path = a.val.into_boxed_str();
                    a.hash
                }
                "path" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    meta.has_path_key = true;
                    meta.path_non_null = !a.val.is_null();
                    meta.path_hash = a.hash;
                    let b = a.val.into_boxed_str();
                    meta.path_str = b.clone();
                    scan.raw_path = b;
                    a.hash
                }
                "pattern" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    meta.has_pattern_key = true;
                    meta.pattern_non_null = !a.val.is_null();
                    meta.pattern_hash = a.hash;
                    let b = a.val.into_boxed_str();
                    meta.pattern_str = b.clone();
                    scan.pattern = b;
                    a.hash
                }
                "include" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.include = a.val.into_boxed_str();
                    a.hash
                }
                "query" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.query = a.val.into_boxed_str();
                    a.hash
                }
                "namespace" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.namespace = a.val.into_boxed_str();
                    a.hash
                }
                "command" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.command = a.val.into_boxed_str();
                    a.hash
                }
                "description" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.description = a.val.into_boxed_str();
                    a.hash
                }
                "prompt" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    if let Some(p) = a.val.as_str() {
                        let line = p.lines().next().unwrap_or("").trim();
                        scan.prompt_title_line = Some(truncate_line(line).into_boxed_str());
                        if need_agent {
                            meta.prompt_first_line = first_trimmed_line(p);
                        }
                        if is_llm {
                            let l = p.trim().lines().next().unwrap_or("").trim();
                            llm_prompt = (!l.is_empty()).then(|| {
                                if l.chars().count() > 100 {
                                    let prefix: String = l.chars().take(99).collect();
                                    format!("{prefix}\u{2026}").into_boxed_str()
                                } else {
                                    l.into()
                                }
                            });
                        }
                    } else if is_llm {
                        llm_prompt = None;
                    }
                    a.hash
                }
                "label" if need_agent || is_llm => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    let trimmed = a.val.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                    if need_agent && trimmed.is_some() {
                        meta.label_trimmed = trimmed.clone();
                    }
                    if is_llm {
                        llm_label = trimmed;
                    }
                    a.hash
                }
                "model" if is_llm => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    llm_model = a.val.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                    a.hash
                }
                "url" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    meta.has_url_key = true;
                    meta.url_hash = a.hash;
                    scan.url = a.val.into_boxed_str();
                    a.hash
                }
                "name" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.input_name = a.val.into_boxed_str();
                    a.hash
                }
                "id" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.input_id = a.val.into_boxed_str();
                    a.hash
                }
                "agent" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.raw_agent = a.val.into_boxed_str();
                    a.hash
                }
                "subagent_type" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.raw_subagent_type = a.val.into_boxed_str();
                    a.hash
                }
                "sessionID" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.input_session_id = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    a.hash
                }
                "background" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.input_background = a.val.as_bool();
                    a.hash
                }
                "offset" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.offset = a.val.as_i64();
                    a.hash
                }
                "limit" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.limit = a.val.as_i64();
                    a.hash
                }
                "questions" if is_question => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    scan.questions_len = a.val.seq_len();
                    a.hash
                }
                "code" if is_exec => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    if let Some(code) = a.val.as_str() {
                        scan.has_code = !code.trim_end().is_empty();
                        scan.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                    } else {
                        scan.has_code = false;
                        scan.code_first_line = None;
                    }
                    a.hash
                }
                "oldString" if is_edit => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    old_str = match a.val { Atom::Str(s) => Some(s), _ => None };
                    a.hash
                }
                "newString" if is_edit => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    new_str = match a.val { Atom::Str(s) => Some(s), _ => None };
                    a.hash
                }
                "content" if maybe_write => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    let lines = a.val.as_str().and_then(count_write_lines);
                    has_write_content = lines.is_some();
                    if self.raw_tool == "write" {
                        scan.write_lines = lines;
                    }
                    a.hash
                }
                _ => {
                    if let Some(cb) = &mut custom {
                        let ca = map.next_value::<CustomAtom<'de>>()?;
                        cb.upsert(&k, ca.mcp_preview, ca.mcp_complex, ca.generic_val);
                        ca.atom.hash
                    } else {
                        map.next_value::<HashSeed>()?.0
                    }
                }
            };
            oh.insert(&k, vh);
            if let Some(wo) = &mut without_desc && k.as_ref() != "description" {
                wo.insert(&k, vh);
            }
        }
        let h = oh.finish();
        scan.input_hash = h;
        if is_llm {
            scan.llm_subtitle = llm_label.or(llm_model).or(llm_prompt);
        }
        if let Some(cb) = custom {
            scan.custom = Some(Box::new(cb.finish()));
        }
        let effective_tool = if self.inner_codemode {
            normalize_codemode_tool_name(self.raw_tool, meta.method.as_deref())
        } else {
            Cow::Borrowed(self.raw_tool)
        };
        if scan.path().is_some() {
            scan.input_draws_card = match effective_tool.as_ref() {
                "edit" | "multiedit" => old_str.zip(new_str).is_some_and(|(o, n)| o != n),
                "write" => has_write_content,
                _ => false,
            };
        }
        meta.obj_without_desc = without_desc;
        meta.scan = scan;
        Ok((h, meta))
    }
}

fn non_obj_input(hash: u64) -> (u64, InnerInputMeta) {
    (
        hash,
        InnerInputMeta {
            scan: InputScanResult { input_hash: hash, empty_input: true, ..Default::default() },
            ..Default::default()
        },
    )
}

pub(crate) fn scan_input_json(tool_name: &str, raw: &str) -> InputScanResult {
    let mut de = serde_json::Deserializer::from_str(raw);
    de.deserialize_any(RawInputVisitor { raw_tool: tool_name, inner_codemode: false })
        .and_then(|res| {
            de.end()?;
            Ok(res.1.scan)
        })
        .unwrap_or_else(|_| InputScanResult {
            input_hash: hash_null(),
            empty_input: true,
            ..Default::default()
        })
}

fn inspect_inner_input_json(raw_tool: &str, raw_input: Option<&str>) -> (u64, InnerInputMeta) {
    let Some(raw) = raw_input else {
        return non_obj_input(hash_null());
    };
    let mut de = serde_json::Deserializer::from_str(raw);
    de.deserialize_any(RawInputVisitor { raw_tool, inner_codemode: true })
        .and_then(|res| {
            de.end()?;
            Ok(res)
        })
        .unwrap_or_else(|_| non_obj_input(hash_null()))
}

pub(crate) struct ToolCallsScan(pub(crate) u64, pub(crate) Option<ExecuteSummary>);

impl<'de> de::Deserialize<'de> for ToolCallsScan {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct CallsVisitor;
        impl<'de> Visitor<'de> for CallsVisitor {
            type Value = ToolCallsScan;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON value") }
            fn visit_unit<E: de::Error>(self) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_null(), None)) }
            fn visit_none<E: de::Error>(self) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_null(), None)) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_bool(v), None)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_i64(v), None)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_u64_num(v), None)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_f64(v), None)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<ToolCallsScan, E> { Ok(ToolCallsScan(hash_str(v), None)) }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ToolCallsScan, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(v))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, v);
                }
                Ok(ToolCallsScan(oh.finish(), None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ToolCallsScan, A::Error> {
                let mut ah = ArrayHasher::new();
                let mut builder = ExecuteSummaryBuilder::new();
                while let Some(h) = seq.next_element_seed(CallItemSeed(&mut builder))? {
                    ah.push(h);
                }
                Ok(ToolCallsScan(ah.finish(), Some(builder.finish())))
            }
        }
        d.deserialize_any(CallsVisitor)
    }
}

struct CallItemSeed<'a>(&'a mut ExecuteSummaryBuilder);

impl<'de> de::DeserializeSeed<'de> for CallItemSeed<'_> {
    type Value = u64;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<u64, D::Error> {
        struct ItemVisitor<'a>(&'a mut ExecuteSummaryBuilder);
        impl<'de> Visitor<'de> for ItemVisitor<'_> {
            type Value = u64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("toolCalls item") }
            fn visit_unit<E: de::Error>(self) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_null()) }
            fn visit_none<E: de::Error>(self) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_null()) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_bool(v)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_i64(v)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_u64_num(v)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_f64(v)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> { self.0.script.total += 1; Ok(hash_str(v)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
                self.0.script.total += 1;
                let mut sub = ArrayHasher::new();
                while let Some(HashSeed(h)) = seq.next_element()? {
                    sub.push(h);
                }
                Ok(sub.finish())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u64, A::Error> {
                struct InlineInputSeed<'a>(&'a str);
                impl<'de> de::DeserializeSeed<'de> for InlineInputSeed<'_> {
                    type Value = (u64, InnerInputMeta);
                    fn deserialize<D2: Deserializer<'de>>(self, d2: D2) -> Result<Self::Value, D2::Error> {
                        d2.deserialize_any(RawInputVisitor { raw_tool: self.0, inner_codemode: true })
                    }
                }

                let keep_raw = self.0.collapsed.is_some();
                let mut oh = ObjectHasher::new();
                let mut raw_tool: Option<Cow<'de, str>> = None;
                let mut raw_status: Option<Cow<'de, str>> = None;
                let mut input_raw: Option<&'de str> = None;
                let mut inline_meta: Option<InnerInputMeta> = None;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "tool" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            raw_tool = match a.val { Atom::Str(s) => Some(s), _ => None };
                        }
                        "status" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            raw_status = match a.val { Atom::Str(s) => Some(s), _ => None };
                        }
                        "input" => {
                            if !keep_raw && let Some(t) = raw_tool.as_deref() {
                                let (ih, m) = map.next_value_seed(InlineInputSeed(t))?;
                                oh.insert(&k, ih);
                                inline_meta = Some(m);
                            } else {
                                let rv = map.next_value::<&'de RawValue>()?;
                                input_raw = Some(rv.get());
                                inline_meta = None;
                            }
                        }
                        _ => {
                            let HashSeed(vh) = map.next_value()?;
                            oh.insert(&k, vh);
                        }
                    }
                }
                let meta = match inline_meta {
                    Some(m) => {
                        let valid = raw_tool.is_some() && raw_status.as_deref().and_then(inner_status).is_some();
                        valid.then_some(m)
                    }
                    None => match (raw_tool.as_deref(), raw_status.as_deref()) {
                        (Some(t), Some(st)) if inner_status(st).is_some() => {
                            let (ih, m) = inspect_inner_input_json(t, input_raw);
                            if input_raw.is_some() {
                                oh.insert("input", ih);
                            }
                            Some(m)
                        }
                        _ => {
                            if let Some(ir) = input_raw {
                                oh.insert("input", hash_json_str(ir));
                            }
                            None
                        }
                    },
                };
                self.0.push_call(raw_tool.as_deref(), raw_status.as_deref(), meta, input_raw);
                Ok(oh.finish())
            }
        }
        d.deserialize_any(ItemVisitor(self.0))
    }
}