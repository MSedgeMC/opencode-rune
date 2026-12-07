//! Single-pass streaming lenient JSON wire decoder for `/api/session/:id/message` pages,
//! single-message reads (`/api/session/:id/message/:msg`), and fixture transcripts.
//!
//! Avoids building intermediate `serde_json::Value` trees and avoids nested `&RawValue` re-scans:
//! - Discarded encrypted `native.*` reasoning signatures (`interactionSignature`,
//!   `reasoningEncryptedContent`, `signature`), non-`phase` `native.*` text fields, and compacted
//!   `native.messages` histories are skipped on the first and only lex pass via `IgnoredAny` with
//!   zero heap allocations.
//! - Tool `state.input` and `state.metadata` are borrowed once at the leaf boundary into
//!   [`ToolPayload`] (`Raw`), with header scalars and `<= 10` flattened Code Mode summaries
//!   extracted in a single streaming pass.

use std::borrow::Cow;
use crate::model::tool::hash::KeyStr;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, value::RawValue};

use super::lenient::{
    CursorField, NonNullFlag, OptCowStr, OptF64, OptStr, WireCompactionNative, WireModel,
    WireMsgError, WireMsgTime, WirePartNative, WireRetry, WireSnapshotFiles, WireSourceUri,
    WireTokens, WireToolErrorStr, drain_map, drain_seq,
};
use crate::model::{
    Assistant, Attachment, Compaction, CompactionStatus, Message, ModelRef, Part, Retry, TextPhase,
    Tokens, ToolPayload, base64_decode, media_hash, shrink_string_slack,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStubKind {
    Assistant,
    /// A `user` or `shell` message: a turn's start (`leadingTurnNeedsParent`).
    Prompt,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageStub {
    pub id: String,
    pub kind: MessageStubKind,
    pub created: i64,
}

#[derive(Clone, Debug, Default)]
pub struct WireMessagePage {
    pub messages: Vec<Message>,
    pub stubs: Vec<MessageStub>,
    pub next_cursor: Option<String>,
}

/// Decodes a message page (or single-message `/message/:id` response) from raw UTF-8 JSON bytes.
pub fn parse_wire_page(bytes: &[u8]) -> Result<WireMessagePage, serde_json::Error> {
    crate::json::parse_utf8_with(bytes, parse_wire_page_str)
}

/// Convenience wrapper returning only the chronologically sorted [`Message`] list.
pub fn parse_messages_slice(bytes: &[u8]) -> Result<Vec<Message>, serde_json::Error> {
    parse_wire_page(bytes).map(|p| p.messages)
}

fn parse_wire_page_str(text: &str) -> Result<WireMessagePage, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    de.deserialize_any(PageVisitor)
}

enum ContentEntry {
    None,
    Text(String),
    File(Attachment),
}

impl<'de> de::Deserialize<'de> for ContentEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContentEntry;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_none<E: de::Error>(self) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<ContentEntry, E> { Ok(ContentEntry::None) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<ContentEntry, A::Error> {
                drain_seq(seq)?;
                Ok(ContentEntry::None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ContentEntry, A::Error> {
                let mut ty: Option<String> = None;
                let mut text: Option<String> = None;
                let mut mime: Option<String> = None;
                let mut name: Option<String> = None;
                let mut uri: Option<Cow<'de, str>> = None;
                let mut data: Option<Cow<'de, str>> = None;
                let mut source_uri: Option<String> = None;
                let mut has_mention = false;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "type" => ty = map.next_value::<OptStr>()?.0,
                        "text" => text = map.next_value::<OptStr>()?.0,
                        "mime" => mime = map.next_value::<OptStr>()?.0,
                        "name" => name = map.next_value::<OptStr>()?.0,
                        "uri" => uri = map.next_value::<OptCowStr<'de>>()?.0,
                        "data" => data = map.next_value::<OptCowStr<'de>>()?.0,
                        "source" => source_uri = map.next_value::<WireSourceUri>()?.0,
                        "mention" => has_mention = map.next_value::<NonNullFlag>()?.0,
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                match ty.as_deref() {
                    Some("text") => Ok(text.map_or(ContentEntry::None, ContentEntry::Text)),
                    None | Some("file") => {
                        if source_uri.as_deref().is_some_and(|u| u.starts_with("file:")) {
                            return Ok(ContentEntry::None);
                        }
                        if has_mention {
                            let m = mime.as_deref().unwrap_or("");
                            if !m.starts_with("image/") && m != "application/pdf" {
                                return Ok(ContentEntry::None);
                            }
                        }
                        let name_s = name.unwrap_or_default();
                        if let Some(hash) = uri.as_deref().and_then(media_hash) {
                            return Ok(ContentEntry::File(Attachment {
                                mime: mime.unwrap_or_default(),
                                name: name_s,
                                media: Some(hash.to_owned()),
                                ..Default::default()
                            }));
                        }
                        let decoded = match (data.as_deref(), uri.as_deref()) {
                            (Some(d_b64), _) => base64_decode(d_b64).map(|b| (mime.unwrap_or_default(), b)),
                            (None, Some(u)) => u.strip_prefix("data:").and_then(|rest| {
                                let (head, d_b64) = rest.split_once(',')?;
                                if !head.ends_with(";base64") {
                                    return None;
                                }
                                let head_mime = head.split(';').next().unwrap_or("");
                                let m = mime.unwrap_or_else(|| head_mime.to_owned());
                                base64_decode(d_b64).map(|b| (m, b))
                            }),
                            _ => None,
                        };
                        Ok(match decoded {
                            Some((m, bytes)) => ContentEntry::File(Attachment {
                                mime: m,
                                name: name_s,
                                bytes: bytes.into(),
                                media: None,
                            }),
                            None => ContentEntry::None,
                        })
                    }
                    _ => Ok(ContentEntry::None),
                }
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireToolContent {
    output: Option<Box<str>>,
    files: Vec<Attachment>,
}

impl<'de> de::Deserialize<'de> for WireToolContent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireToolContent;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_none<E: de::Error>(self) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<WireToolContent, E> { Ok(WireToolContent::default()) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireToolContent, A::Error> {
                drain_map(map)?;
                Ok(WireToolContent::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireToolContent, A::Error> {
                let mut texts: Vec<String> = Vec::new();
                let mut files: Vec<Attachment> = Vec::new();
                while let Some(entry) = seq.next_element::<ContentEntry>()? {
                    match entry {
                        ContentEntry::Text(t) => texts.push(t),
                        ContentEntry::File(f) => files.push(f),
                        ContentEntry::None => {}
                    }
                }
                files.shrink_to_fit();
                let output = match texts.len() {
                    0 => None,
                    1 => texts.pop().map(String::into_boxed_str),
                    _ => Some(texts.join("\n").into_boxed_str()),
                };
                Ok(WireToolContent { output, files })
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireToolState<'a> {
    status: Option<String>,
    input_raw: Option<&'a RawValue>,
    metadata_raw: Option<&'a RawValue>,
    error: Option<Box<str>>,
    content: WireToolContent,
}

struct WireToolStateSeed;

impl<'de> DeserializeSeed<'de> for WireToolStateSeed {
    type Value = WireToolState<'de>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireToolState<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(WireToolState::default()) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(WireToolState::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = WireToolState::default();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "status" => out.status = map.next_value::<OptStr>()?.0,
                        "input" => out.input_raw = Some(map.next_value::<&'de RawValue>()?),
                        "metadata" => out.metadata_raw = Some(map.next_value::<&'de RawValue>()?),
                        "error" => out.error = map.next_value::<WireToolErrorStr>()?.0,
                        "content" => out.content = map.next_value::<WireToolContent>()?,
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

struct PartItem(Option<(Part, Option<TextPhase>)>);

impl<'de> de::Deserialize<'de> for PartItem {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct PartVisitor;
        impl<'de> Visitor<'de> for PartVisitor {
            type Value = PartItem;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_none<E: de::Error>(self) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<PartItem, E> { Ok(PartItem(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<PartItem, A::Error> {
                drain_seq(seq)?;
                Ok(PartItem(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PartItem, A::Error> {
                let mut ty: Option<String> = None;
                let mut id: Option<String> = None;
                let mut name: Option<String> = None;
                let mut text: Option<String> = None;
                let mut time = WireMsgTime::default();
                let mut phase: Option<TextPhase> = None;
                let mut state: Option<WireToolState<'de>> = None;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "type" => ty = map.next_value::<OptStr>()?.0,
                        "id" => id = map.next_value::<OptStr>()?.0,
                        "name" => name = map.next_value::<OptStr>()?.0,
                        "text" => text = map.next_value::<OptStr>()?.0,
                        "time" => time = map.next_value::<WireMsgTime>()?,
                        "native" => {
                            if ty.as_deref() == Some("reasoning") || ty.as_deref() == Some("tool") {
                                map.next_value::<IgnoredAny>()?;
                            } else {
                                phase = map.next_value::<WirePartNative>()?.0;
                            }
                        }
                        "state" => {
                            if matches!(ty.as_deref(), Some("text" | "reasoning")) {
                                map.next_value::<IgnoredAny>()?;
                            } else {
                                state = Some(map.next_value_seed(WireToolStateSeed)?);
                            }
                        }
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                match ty.as_deref() {
                    Some("text") => Ok(PartItem(Some((Part::Text { text: text.unwrap_or_default() }, phase)))),
                    Some("reasoning") => Ok(PartItem(Some((
                        Part::Reasoning {
                            text: text.unwrap_or_default(),
                            started: time.created.lenient,
                            completed: time.completed,
                        },
                        None,
                    )))),
                    Some("tool") => {
                        let id = id.unwrap_or_default();
                        let name = name.unwrap_or_default();
                        let st = state.unwrap_or_default();
                        let status = super::tool_status_str(st.status.as_deref().unwrap_or(""));
                        let input_str = st.input_raw.map_or("null", RawValue::get);
                        let meta_str = st.metadata_raw.map_or("null", RawValue::get);
                        let ran = time.ran.or(time.created.strict_i64);
                        let (title, payload) = ToolPayload::from_wire(
                            &name,
                            &status,
                            input_str,
                            meta_str,
                            st.content.output,
                            st.error,
                            ran,
                        );
                        Ok(PartItem(Some((
                            Part::Tool { id, name, status, title, files: st.content.files, payload },
                            None,
                        ))))
                    }
                    _ => Ok(PartItem(None)),
                }
            }
        }
        d.deserialize_any(PartVisitor)
    }
}

struct AssistantContent(Vec<Part>, Vec<(usize, TextPhase)>);

impl<'de> de::Deserialize<'de> for AssistantContent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = AssistantContent;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_none<E: de::Error>(self) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<AssistantContent, E> { Ok(AssistantContent(Vec::new(), Vec::new())) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<AssistantContent, A::Error> {
                drain_map(map)?;
                Ok(AssistantContent(Vec::new(), Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<AssistantContent, A::Error> {
                let mut parts = Vec::new();
                let mut phases = Vec::new();
                while let Some(PartItem(item)) = seq.next_element()? {
                    if let Some((part, phase)) = item {
                        if let Some(p) = phase {
                            phases.push((parts.len(), p));
                        }
                        parts.push(part);
                    }
                }
                phases.shrink_to_fit();
                Ok(AssistantContent(parts, phases))
            }
        }
        d.deserialize_any(V)
    }
}

struct ParsedEnvelope {
    stub: MessageStub,
    sort_created: i64,
    sort_id: Option<String>,
    message: Option<Message>,
}

struct OptEnvelope(Option<ParsedEnvelope>);

impl<'de> de::Deserialize<'de> for OptEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnvVisitor)
    }
}

struct EnvVisitor;

impl<'de> Visitor<'de> for EnvVisitor {
    type Value = OptEnvelope;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
    fn visit_unit<E: de::Error>(self) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_none<E: de::Error>(self) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<OptEnvelope, E> { Ok(OptEnvelope(None)) }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptEnvelope, A::Error> {
        drain_seq(seq)?;
        Ok(OptEnvelope(None))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptEnvelope, A::Error> {
        let mut id_opt: Option<String> = None;
        let mut ty_opt: Option<String> = None;
        let mut time = WireMsgTime::default();
        let mut asst_content: Option<AssistantContent> = None;
        let mut cost: Option<f64> = None;
        let mut tokens: Option<Tokens> = None;
        let mut error: Option<WireMsgError> = None;
        let mut retry: Option<Retry> = None;
        let mut model: Option<ModelRef> = None;
        let mut agent: Option<String> = None;
        let mut changed: Vec<String> = Vec::new();
        let mut status_opt: Option<String> = None;
        let mut reason_opt: Option<String> = None;
        let mut summary_opt: Option<String> = None;
        let mut comp_native = false;
        let mut other_fields: Map<String, Value> = Map::new();

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match (ty_opt.as_deref(), k.as_ref()) {
                (_, "id") => id_opt = map.next_value::<OptStr>()?.0,
                (_, "type") => ty_opt = map.next_value::<OptStr>()?.0,
                (Some("assistant"), key) => match key {
                    "time" => time = map.next_value::<WireMsgTime>()?,
                    "content" => asst_content = Some(map.next_value::<AssistantContent>()?),
                    "cost" => cost = map.next_value::<OptF64>()?.0,
                    "tokens" => tokens = map.next_value::<WireTokens>()?.0,
                    "error" => error = Some(map.next_value::<WireMsgError>()?),
                    "retry" => retry = map.next_value::<WireRetry>()?.0,
                    "model" => model = map.next_value::<WireModel>()?.0,
                    "agent" => agent = map.next_value::<OptStr>()?.0,
                    "snapshot" => changed = map.next_value::<WireSnapshotFiles>()?.0,
                    _ => { map.next_value::<IgnoredAny>()?; }
                },
                (Some("compaction"), key) => match key {
                    "time" => time = map.next_value::<WireMsgTime>()?,
                    "status" => status_opt = map.next_value::<OptStr>()?.0,
                    "reason" => reason_opt = map.next_value::<OptStr>()?.0,
                    "summary" => summary_opt = map.next_value::<OptStr>()?.0,
                    "tokens" => tokens = map.next_value::<WireTokens>()?.0,
                    "native" => comp_native = map.next_value::<WireCompactionNative>()?.0,
                    "error" => error = Some(map.next_value::<WireMsgError>()?),
                    _ => { map.next_value::<IgnoredAny>()?; }
                },
                (_, "time") => {
                    let tv = map.next_value::<Value>()?;
                    time = WireMsgTime::from_value(&tv);
                    other_fields.insert("time".into(), tv);
                }
                (_, key) => {
                    other_fields.insert(key.to_owned(), map.next_value::<Value>()?);
                }
            }
        }

        let kind = match ty_opt.as_deref() {
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let stub = MessageStub {
            id: id_opt.clone().unwrap_or_default(),
            kind,
            created: time.created.strict_i64.unwrap_or(0),
        };
        let sort_created = time.created.lenient;
        let sort_id = id_opt.clone();

        let message = match ty_opt.as_deref() {
            None => None,
            Some("assistant") => {
                let settled = time.completed.is_some();
                let (mut parts, text_phases) = match asst_content {
                    Some(AssistantContent(p, tp)) => (p, tp),
                    None => match other_fields.remove("content") {
                        Some(cv) => {
                            let s = serde_json::to_string(&cv).unwrap_or_default();
                            let mut de = serde_json::Deserializer::from_str(&s);
                            <AssistantContent as de::Deserialize>::deserialize(&mut de)
                                .map(|AssistantContent(p, tp)| (p, tp))
                                .unwrap_or_default()
                        }
                        None => (Vec::new(), Vec::new()),
                    },
                };
                if settled {
                    for p in &mut parts {
                        match p {
                            Part::Text { text } | Part::Reasoning { text, .. } => shrink_string_slack(text),
                            Part::Tool { .. } => {}
                        }
                    }
                }
                if !other_fields.is_empty() {
                    if cost.is_none() { cost = other_fields.get("cost").and_then(Value::as_f64); }
                    if tokens.is_none() && other_fields.get("tokens").is_some_and(Value::is_object) {
                        tokens = Some(Tokens::parse(&other_fields["tokens"]));
                    }
                    if agent.is_none() {
                        agent = other_fields.get("agent").and_then(Value::as_str).map(str::to_owned);
                    }
                    if model.is_none() { model = crate::model::model_of(&other_fields.get("model").cloned().unwrap_or(Value::Null)); }
                    if retry.is_none() { retry = other_fields.get("retry").and_then(Retry::parse); }
                    if changed.is_empty() {
                        changed = other_fields.get("snapshot").map(|s| crate::model::strings(&s["files"])).unwrap_or_default();
                    }
                }
                let (mut err_msg, mut failure) = error.map_or((None, None), WireMsgError::into_step_error);
                if err_msg.is_none() && let Some(ev) = other_fields.get("error") {
                    err_msg = ev["message"].as_str().map(str::to_owned);
                    failure = crate::model::StepError::parse(ev);
                }
                Some(Message::Assistant(Assistant {
                    id: id_opt.unwrap_or_default(),
                    completed: time.completed,
                    parts: parts.into(),
                    text_phases,
                    cost: cost.unwrap_or(0.0),
                    tokens,
                    error: err_msg,
                    failure,
                    retry,
                    created: time.created.lenient,
                    first_token: time.first_token,
                    streamed: time.streamed,
                    model,
                    agent: agent.filter(|a| !a.is_empty()),
                    changed,
                }))
            }
            Some("compaction") => {
                if !other_fields.is_empty() {
                    if status_opt.is_none() { status_opt = other_fields.get("status").and_then(Value::as_str).map(str::to_owned); }
                    if reason_opt.is_none() { reason_opt = other_fields.get("reason").and_then(Value::as_str).map(str::to_owned); }
                    if summary_opt.is_none() { summary_opt = other_fields.get("summary").and_then(Value::as_str).map(str::to_owned); }
                    if tokens.is_none() && other_fields.get("tokens").is_some_and(Value::is_object) {
                        tokens = Some(Tokens::parse(&other_fields["tokens"]));
                    }
                    if !comp_native {
                        comp_native = other_fields.get("native").is_some_and(|n| !n["messages"].is_null());
                    }
                }
                let err_obj = error
                    .and_then(WireMsgError::into_compaction_error)
                    .or_else(|| {
                        let ev = other_fields.get("error")?.as_object()?;
                        Some((
                            ev.get("type").and_then(Value::as_str).unwrap_or("").to_owned(),
                            ev.get("message").and_then(Value::as_str).unwrap_or("").to_owned(),
                        ))
                    });
                Some(Message::Compaction(Compaction {
                    id: id_opt.unwrap_or_default(),
                    status: match status_opt.as_deref() {
                        Some("completed") => CompactionStatus::Completed,
                        Some("failed") => CompactionStatus::Failed,
                        _ => CompactionStatus::Running,
                    },
                    manual: reason_opt.as_deref() == Some("manual"),
                    summary: summary_opt.unwrap_or_default(),
                    tokens,
                    native: comp_native,
                    error: err_obj,
                    created: time.created.lenient,
                }))
            }
            Some(ty_str) => {
                other_fields.insert("type".into(), Value::String(ty_str.to_owned()));
                if let Some(id) = id_opt {
                    other_fields.insert("id".into(), Value::String(id));
                }
                super::parse_message_owned(Value::Object(other_fields))
            }
        };

        Ok(OptEnvelope(Some(ParsedEnvelope { stub, sort_created, sort_id, message })))
    }
}

struct DataField(Vec<Message>, Vec<MessageStub>);

impl<'de> de::Deserialize<'de> for DataField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = DataField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_none<E: de::Error>(self) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<DataField, E> { Ok(DataField(Vec::new(), Vec::new())) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<DataField, A::Error> {
                let (m, s) = decode_data_seq(seq)?;
                Ok(DataField(m, s))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<DataField, A::Error> {
                let OptEnvelope(env) = EnvVisitor.visit_map(map)?;
                let mut messages = Vec::new();
                let mut stubs = Vec::new();
                if let Some(env) = env {
                    stubs.push(env.stub);
                    if let Some(m) = env.message {
                        messages.push(m);
                    }
                }
                Ok(DataField(messages, stubs))
            }
        }
        d.deserialize_any(V)
    }
}

struct PageVisitor;

impl<'de> Visitor<'de> for PageVisitor {
    type Value = WireMessagePage;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("message page JSON")
    }

    fn visit_unit<E: de::Error>(self) -> Result<WireMessagePage, E> {
        Ok(WireMessagePage::default())
    }

    fn visit_none<E: de::Error>(self) -> Result<WireMessagePage, E> {
        Ok(WireMessagePage::default())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireMessagePage, A::Error> {
        let (messages, stubs) = decode_data_seq(seq)?;
        Ok(WireMessagePage { messages, stubs, next_cursor: None })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireMessagePage, A::Error> {
        let mut page = WireMessagePage::default();
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match k.as_ref() {
                "data" => {
                    let DataField(messages, stubs) = map.next_value()?;
                    page.messages = messages;
                    page.stubs = stubs;
                }
                "cursor" => page.next_cursor = map.next_value::<CursorField>()?.0,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(page)
    }
}

fn decode_data_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(Vec<Message>, Vec<MessageStub>), A::Error> {
    let mut stubs = Vec::new();
    let mut items: Vec<(i64, Option<String>, Message)> = Vec::new();
    while let Some(OptEnvelope(env)) = seq.next_element()? {
        if let Some(env) = env {
            stubs.push(env.stub);
            if let Some(m) = env.message {
                items.push((env.sort_created, env.sort_id, m));
            }
        } else {
            stubs.push(MessageStub { id: String::new(), kind: MessageStubKind::Other, created: 0 });
        }
    }
    stubs.shrink_to_fit();
    items.sort_by(|a, b| (a.0, a.1.as_deref()).cmp(&(b.0, b.1.as_deref())));
    let mut messages: Vec<Message> = items.into_iter().map(|(_, _, m)| m).collect();
    messages.shrink_to_fit();
    Ok((messages, stubs))
}

/// Streaming fixture loader: parses a fixture JSON object's `"messages"` map (`session_id -> [...]`)
/// directly into [`Message`] vectors (with lazy [`ToolPayload::Raw`] and `native.*` skipping)
/// without building intermediate `serde_json::Value` trees for message transcripts, returning the
/// remaining top-level fields as a [`Value::Object`].
pub type FixtureMessages = Vec<(String, Vec<Message>)>;

pub fn parse_fixture_json(src: &str) -> Result<(Value, FixtureMessages), serde_json::Error> {
    struct MessagesMap(Vec<(String, Vec<Message>)>);

    impl<'de> de::Deserialize<'de> for MessagesMap {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MessagesMap;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("fixture messages map or null")
                }
                fn visit_unit<E: de::Error>(self) -> Result<MessagesMap, E> {
                    Ok(MessagesMap(Vec::new()))
                }
                fn visit_none<E: de::Error>(self) -> Result<MessagesMap, E> {
                    Ok(MessagesMap(Vec::new()))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<MessagesMap, A::Error> {
                    let mut out = Vec::new();
                    while let Some(id) = map.next_key::<String>()? {
                        let DataField(msgs, _) = map.next_value()?;
                        out.push((id, msgs));
                    }
                    Ok(MessagesMap(out))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct FixtureVisitor;

    impl<'de> Visitor<'de> for FixtureVisitor {
        type Value = (Value, Vec<(String, Vec<Message>)>);

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fixture JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rest = Map::new();
            let mut transcripts = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if key == "messages" {
                    transcripts = map.next_value::<MessagesMap>()?.0;
                } else {
                    rest.insert(key, map.next_value::<Value>()?);
                }
            }
            Ok((Value::Object(rest), transcripts))
        }
    }

    crate::json::parse_utf8_with(src.as_bytes(), |clean| {
        let mut de = serde_json::Deserializer::from_str(clean);
        de.deserialize_any(FixtureVisitor)
    })
}
