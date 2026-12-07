//! Single-pass streaming scanner for Code Mode `metadata.toolCalls` and inner call `input` JSON.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::codemode::{
    ExecuteSummary, ExecuteSummaryBuilder, InnerInputMeta, first_trimmed_line, inner_status,
    normalize_codemode_tool_name,
};
use super::hash::{KeyStr, 
    ArrayHasher, Atom, HashAndStrFlag, HashSeed, HashedAtom, ObjectHasher, hash_bool, hash_f64,
    hash_i64, hash_null, hash_str, hash_u64_num,
};
use super::summary::{InputScanResult, truncate_line};

struct InnerInputVisitor<'a> {
    raw_tool: &'a str,
}

impl<'de> Visitor<'de> for InnerInputVisitor<'_> {
    type Value = (u64, InnerInputMeta);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok((hash_null(), InnerInputMeta::default())) }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok((hash_null(), InnerInputMeta::default())) }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok((hash_bool(v), InnerInputMeta::default())) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok((hash_i64(v), InnerInputMeta::default())) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok((hash_u64_num(v), InnerInputMeta::default())) }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok((hash_f64(v), InnerInputMeta::default())) }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok((hash_str(v), InnerInputMeta::default())) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut ah = ArrayHasher::new();
        while let Some(HashSeed(h)) = seq.next_element()? {
            ah.push(h);
        }
        Ok((ah.finish(), InnerInputMeta::default()))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let need_agent = self.raw_tool == "agent";
        let is_edit = matches!(self.raw_tool, "edit" | "multiedit" | "apply_patch" | "patch");
        let maybe_write = matches!(self.raw_tool, "write" | "Bun");
        let is_exec = self.raw_tool == "execute";

        let mut meta = InnerInputMeta { is_object: true, ..Default::default() };
        let mut scan = InputScanResult { empty_input: true, ..Default::default() };
        let mut oh = ObjectHasher::new();
        let mut without_desc = need_agent.then(ObjectHasher::new);
        let mut old_str: Option<Cow<'de, str>> = None;
        let mut new_str: Option<Cow<'de, str>> = None;
        let mut has_write_content = false;

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            scan.empty_input = false;
            let vh = match k.as_ref() {
                "method" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    meta.has_method_key = true;
                    meta.method_hash = a.hash;
                    meta.method = a.val.into_boxed_str();
                    a.hash
                }
                "filePath" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.file_path = a.val.into_boxed_str();
                    a.hash
                }
                "path" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    meta.has_path_key = true;
                    meta.path_non_null = !a.val.is_null();
                    meta.path_hash = a.hash;
                    let b = a.val.into_boxed_str();
                    meta.path_str = b.clone();
                    scan.raw_path = b;
                    a.hash
                }
                "pattern" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    meta.has_pattern_key = true;
                    meta.pattern_non_null = !a.val.is_null();
                    meta.pattern_hash = a.hash;
                    let b = a.val.into_boxed_str();
                    meta.pattern_str = b.clone();
                    scan.pattern = b;
                    a.hash
                }
                "command" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.command = a.val.into_boxed_str();
                    a.hash
                }
                "description" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.description = a.val.into_boxed_str();
                    a.hash
                }
                "prompt" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    if let Some(p) = a.val.as_str() {
                        let line = p.lines().next().unwrap_or("").trim();
                        scan.prompt_title_line = Some(truncate_line(line).into_boxed_str());
                        if need_agent {
                            meta.prompt_first_line = first_trimmed_line(p);
                        }
                    }
                    a.hash
                }
                "label" if need_agent => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    if let Some(s) = a.val.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            meta.label_trimmed = Some(t.into());
                        }
                    }
                    a.hash
                }
                "url" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    meta.has_url_key = true;
                    meta.url_hash = a.hash;
                    scan.url = a.val.into_boxed_str();
                    a.hash
                }
                "name" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.input_name = a.val.into_boxed_str();
                    a.hash
                }
                "id" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.input_id = a.val.into_boxed_str();
                    a.hash
                }
                "agent" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.raw_agent = a.val.into_boxed_str();
                    a.hash
                }
                "subagent_type" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.raw_subagent_type = a.val.into_boxed_str();
                    a.hash
                }
                "sessionID" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.input_session_id = a.val.into_boxed_str().filter(|x| !x.is_empty());
                    a.hash
                }
                "background" => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    scan.input_background = a.val.as_bool();
                    a.hash
                }
                "code" if is_exec => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    if let Some(code) = a.val.as_str() {
                        scan.has_code = !code.trim_end().is_empty();
                        scan.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                    }
                    a.hash
                }
                "oldString" if is_edit => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    if let Atom::Str(s) = a.val {
                        old_str = Some(s);
                    }
                    a.hash
                }
                "newString" if is_edit => {
                    let a = map.next_value::<HashedAtom<'de>>()?;
                    if let Atom::Str(s) = a.val {
                        new_str = Some(s);
                    }
                    a.hash
                }
                "content" if maybe_write => {
                    let f = map.next_value::<HashAndStrFlag>()?;
                    has_write_content = f.non_empty_str;
                    if self.raw_tool == "write" {
                        scan.write_lines = f.write_lines;
                    }
                    f.hash
                }
                _ => map.next_value::<HashSeed>()?.0,
            };
            oh.insert(&k, vh);
            if let Some(wo) = &mut without_desc && k.as_ref() != "description" {
                wo.insert(&k, vh);
            }
        }
        let h = oh.finish();
        scan.input_hash = h;
        let norm_tool = normalize_codemode_tool_name(self.raw_tool, meta.method.as_deref());
        if scan.path().is_some() {
            scan.input_draws_card = match norm_tool.as_ref() {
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

fn inspect_inner_input_json(raw_tool: &str, raw_input: Option<&str>) -> (u64, InnerInputMeta) {
    let Some(raw) = raw_input else {
        return (hash_null(), InnerInputMeta::default());
    };
    let mut de = serde_json::Deserializer::from_str(raw);
    de.deserialize_any(InnerInputVisitor { raw_tool })
        .unwrap_or_else(|_| (hash_null(), InnerInputMeta::default()))
}


pub(crate) struct ToolCallsScan(pub(crate) u64, pub(crate) Option<ExecuteSummary>);

pub(crate) struct ToolCallsSeed<'a>(pub(crate) &'a std::sync::Arc<str>);

impl<'de> de::DeserializeSeed<'de> for ToolCallsSeed<'_> {
    type Value = ToolCallsScan;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<ToolCallsScan, D::Error> {
        struct CallsVisitor<'a>(&'a std::sync::Arc<str>);
        impl<'de> Visitor<'de> for CallsVisitor<'_> {
            type Value = ToolCallsScan;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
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
                while let Some(h) = seq.next_element_seed(CallItemSeed { builder: &mut builder, parent_buf: self.0 })? {
                    ah.push(h);
                }
                Ok(ToolCallsScan(ah.finish(), Some(builder.finish())))
            }
        }
        d.deserialize_any(CallsVisitor(self.0))
    }
}

struct CallItemSeed<'a> {
    builder: &'a mut ExecuteSummaryBuilder,
    parent_buf: &'a std::sync::Arc<str>,
}

impl<'de> de::DeserializeSeed<'de> for CallItemSeed<'_> {
    type Value = u64;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<u64, D::Error> {
        struct ItemVisitor<'a> {
            builder: &'a mut ExecuteSummaryBuilder,
            parent_buf: &'a std::sync::Arc<str>,
        }
        impl<'de> Visitor<'de> for ItemVisitor<'_> {
            type Value = u64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("toolCalls item")
            }
            fn visit_unit<E: de::Error>(self) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_null()) }
            fn visit_none<E: de::Error>(self) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_null()) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_bool(v)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_i64(v)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_u64_num(v)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_f64(v)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> { self.builder.script.total += 1; Ok(hash_str(v)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
                self.builder.script.total += 1;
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
                        d2.deserialize_any(InnerInputVisitor { raw_tool: self.0 })
                    }
                }

                let keep_raw = self.builder.collapsed.is_some();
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
                            if let Atom::Str(s) = a.val {
                                raw_tool = Some(s);
                            }
                        }
                        "status" => {
                            let a = map.next_value::<HashedAtom<'de>>()?;
                            oh.insert(&k, a.hash);
                            if let Atom::Str(s) = a.val {
                                raw_status = Some(s);
                            }
                        }
                        "input" => {
                            if !keep_raw && let Some(t) = raw_tool.as_deref() {
                                let (ih, m) = map.next_value_seed(InlineInputSeed(t))?;
                                oh.insert(&k, ih);
                                inline_meta = Some(m);
                            } else {
                                let rv = map.next_value::<&'de RawValue>()?;
                                input_raw = Some(rv.get());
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
                                oh.insert("input", super::hash::hash_json_str(ir));
                            }
                            None
                        }
                    },
                };
                self.builder.push_call(raw_tool.as_deref(), raw_status.as_deref(), meta, input_raw, Some(self.parent_buf));
                Ok(oh.finish())
            }
        }
        d.deserialize_any(ItemVisitor { builder: self.builder, parent_buf: self.parent_buf })
    }
}

