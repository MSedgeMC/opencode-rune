//! Single-pass streaming scanner for tool `input` JSON and Code Mode `metadata.toolCalls`.

use std::borrow::Cow;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::codemode::{
    CODEMODE_LLM_TOOL, ExecuteSummary, ExecuteSummaryBuilder, InnerQuickInput, inner_status,
};
use super::hash::{Atom, KeyStr, hash_str};
use super::summary::{
    CustomInputSummary, InputScanResult, count_write_lines, one_line_prefix, truncate_line,
};
use crate::model::parse::lenient::{drain_seq, lenient_arms, map_visitor, seq_visitor};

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
    atom: Atom<'de>,
    mcp_preview: Box<str>,
    mcp_complex: bool,
    generic_val: Option<Box<str>>,
}

impl<'de> CustomAtom<'de> {
    fn from_atom(atom: Atom<'de>) -> Self {
        let (mcp_preview, mcp_complex, generic_val) = match &atom {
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
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::Null)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::Null)) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::Bool(v))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::I64(v))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::U64(v))) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(CustomAtom::from_atom(Atom::F64(v))) }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(Atom::Str(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(Atom::Str(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(CustomAtom::from_atom(Atom::Str(Cow::Owned(v))))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut len = 0usize;
                let mut short_ok = true;
                let mut parts: Vec<String> = Vec::new();
                while len < 3 && short_ok {
                    let Some(item) = seq.next_element::<Atom<'de>>()? else { break };
                    len += 1;
                    match item {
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
                while seq.next_element::<IgnoredAny>()?.is_some() {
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
                Ok(CustomAtom { atom: Atom::Seq(len), mcp_preview, mcp_complex, generic_val: None })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut len = 0usize;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                    len += 1;
                }
                Ok(CustomAtom::from_atom(Atom::Map(len)))
            }
        }
        d.deserialize_any(V)
    }
}

struct RawInputVisitor<'a> {
    raw_tool: &'a str,
}

impl<'de> Visitor<'de> for RawInputVisitor<'_> {
    lenient_arms!(InputScanResult, InputScanResult { empty_input: true, ..Default::default() });
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(InputScanResult { empty_input: true, ..Default::default() })
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let is_edit = matches!(self.raw_tool, "edit" | "multiedit");
        let is_write = self.raw_tool == "write";
        let is_exec = self.raw_tool == "execute";
        let is_llm = matches!(self.raw_tool, "llm" | CODEMODE_LLM_TOOL);
        let is_question = self.raw_tool == "question";
        let mut custom = (!is_always_builtin(self.raw_tool)).then(CustomBuilder::default);

        let mut scan = InputScanResult { empty_input: true, ..Default::default() };
        let mut old_str: Option<Cow<'de, str>> = None;
        let mut new_str: Option<Cow<'de, str>> = None;
        let mut llm_label: Option<Box<str>> = None;
        let mut llm_model: Option<Box<str>> = None;
        let mut llm_prompt: Option<Box<str>> = None;

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            scan.empty_input = false;
            let next_atom = |map: &mut A, cb: &mut Option<CustomBuilder>, key: &str| -> Result<Atom<'de>, A::Error> {
                if let Some(cb) = cb {
                    let ca = map.next_value::<CustomAtom<'de>>()?;
                    cb.upsert(key, ca.mcp_preview, ca.mcp_complex, ca.generic_val);
                    Ok(ca.atom)
                } else {
                    map.next_value::<Atom<'de>>()
                }
            };
            match k.as_ref() {
                "filePath" => scan.file_path = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "path" => scan.raw_path = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "pattern" => scan.pattern = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "include" => scan.include = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "query" => scan.query = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "namespace" => scan.namespace = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "command" => scan.command = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "description" => scan.description = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "prompt" => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    if let Some(p) = a.as_str() {
                        let line = p.lines().next().unwrap_or("").trim();
                        scan.prompt_title_line = Some(truncate_line(line).into_boxed_str());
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
                }
                "label" if is_llm => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    llm_label = a.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                }
                "model" if is_llm => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    llm_model = a.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                }
                "url" => scan.url = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "name" => scan.input_name = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "id" => scan.input_id = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "agent" => scan.raw_agent = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "subagent_type" => scan.raw_subagent_type = next_atom(&mut map, &mut custom, &k)?.into_boxed_str(),
                "sessionID" => {
                    scan.input_session_id = next_atom(&mut map, &mut custom, &k)?.into_boxed_str().filter(|x| !x.is_empty());
                }
                "background" => scan.input_background = next_atom(&mut map, &mut custom, &k)?.as_bool(),
                "offset" => scan.offset = next_atom(&mut map, &mut custom, &k)?.as_i64(),
                "limit" => scan.limit = next_atom(&mut map, &mut custom, &k)?.as_i64(),
                "questions" if is_question => scan.questions_len = next_atom(&mut map, &mut custom, &k)?.seq_len(),
                "code" if is_exec => {
                    let a = next_atom(&mut map, &mut custom, &k)?;
                    if let Some(code) = a.as_str() {
                        scan.has_code = !code.trim_end().is_empty();
                        scan.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                    } else {
                        scan.has_code = false;
                        scan.code_first_line = None;
                    }
                }
                "oldString" if is_edit => {
                    old_str = match next_atom(&mut map, &mut custom, &k)? {
                        Atom::Str(s) => Some(s),
                        _ => None,
                    };
                }
                "newString" if is_edit => {
                    new_str = match next_atom(&mut map, &mut custom, &k)? {
                        Atom::Str(s) => Some(s),
                        _ => None,
                    };
                }
                "content" if is_write => {
                    scan.write_lines = next_atom(&mut map, &mut custom, &k)?.as_str().and_then(count_write_lines);
                }
                _ => {
                    if let Some(cb) = &mut custom {
                        let ca = map.next_value::<CustomAtom<'de>>()?;
                        cb.upsert(&k, ca.mcp_preview, ca.mcp_complex, ca.generic_val);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
        }
        if is_llm {
            scan.llm_subtitle = llm_label.or(llm_model).or(llm_prompt);
        }
        if let Some(cb) = custom {
            scan.custom = Some(Box::new(cb.finish()));
        }
        if scan.path().is_some() {
            scan.input_draws_card = if is_edit {
                old_str.zip(new_str).is_some_and(|(o, n)| o != n)
            } else if is_write {
                scan.write_lines.is_some()
            } else {
                false
            };
        }
        Ok(scan)
    }
}

pub(crate) fn scan_input_json(tool_name: &str, raw: &str) -> InputScanResult {
    let mut de = serde_json::Deserializer::from_str(raw);
    let mut scan = de
        .deserialize_any(RawInputVisitor { raw_tool: tool_name })
        .and_then(|res| {
            de.end()?;
            Ok(res)
        })
        .unwrap_or_else(|_| InputScanResult { empty_input: true, ..Default::default() });
    scan.input_hash = hash_str(raw);
    scan
}

map_visitor!('de, InnerQuickInput, InnerQuickInput::default(), |map| {
    let mut out = InnerQuickInput { is_object: true, ..Default::default() };
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match k.as_ref() {
            "method" => out.method = map.next_value::<Atom<'de>>()?.into_boxed_str(),
            "command" => out.command = map.next_value::<Atom<'de>>()?.into_boxed_str(),
            "filePath" => out.file_path = map.next_value::<Atom<'de>>()?.into_boxed_str(),
            "path" => out.raw_path = map.next_value::<Atom<'de>>()?.into_boxed_str(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

pub(crate) struct ToolCallsScan(pub(crate) Option<ExecuteSummary>);

seq_visitor!('de, ToolCallsScan, ToolCallsScan(None), |seq| {
    let mut builder = ExecuteSummaryBuilder::new();
    while seq.next_element_seed(CallItemSeed(&mut builder))?.is_some() {}
    Ok(ToolCallsScan(Some(builder.finish())))
});

struct CallItemSeed<'a>(&'a mut ExecuteSummaryBuilder);

impl<'de> de::DeserializeSeed<'de> for CallItemSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        struct ItemVisitor<'a>(&'a mut ExecuteSummaryBuilder);
        impl<'de> Visitor<'de> for ItemVisitor<'_> {
            lenient_arms!(bool, false);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
                drain_seq(seq)?;
                Ok(false)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let keep_raw = self.0.collapsed.is_some();
                let mut raw_tool: Option<Cow<'de, str>> = None;
                let mut raw_status: Option<Cow<'de, str>> = None;
                let mut input_raw: Option<&'de str> = None;
                let mut quick: Option<InnerQuickInput> = None;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "tool" => {
                            raw_tool = match map.next_value::<Atom<'de>>()? {
                                Atom::Str(s) => Some(s),
                                _ => None,
                            };
                        }
                        "status" => {
                            raw_status = match map.next_value::<Atom<'de>>()? {
                                Atom::Str(s) => Some(s),
                                _ => None,
                            };
                        }
                        "input" if keep_raw => {
                            input_raw = Some(map.next_value::<&'de RawValue>()?.get());
                        }
                        "input" => {
                            quick = Some(map.next_value::<InnerQuickInput>()?);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let valid = raw_tool.is_some() && raw_status.as_deref().and_then(inner_status).is_some();
                let quick = if !valid {
                    None
                } else if quick.is_some() {
                    quick
                } else {
                    input_raw.and_then(|r| serde_json::from_str::<InnerQuickInput>(r).ok())
                };
                self.0.push_call(raw_tool.as_deref(), raw_status.as_deref(), quick, input_raw);
                Ok(true)
            }
        }
        let builder = self.0;
        if !d.deserialize_any(ItemVisitor(builder))? {
            builder.script.total += 1;
        }
        Ok(())
    }
}