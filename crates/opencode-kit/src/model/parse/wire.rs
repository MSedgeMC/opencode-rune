//! Single-pass streaming lenient JSON wire decoder for `/api/session/:id/message` pages,
//! single-message reads (`/api/session/:id/message/:msg`), and fixture transcripts.
//!
//! Avoids building intermediate `serde_json::Value` trees for message bodies and tool payloads:
//! - Discarded encrypted `native.*` reasoning signatures (`interactionSignature`,
//!   `reasoningEncryptedContent`, `signature`), non-`phase` `native.*` text fields, and compacted
//!   `native.messages` histories are skipped on the first and only lex pass via `IgnoredAny` with
//!   zero heap allocations.
//! - Tool `state.input` and `state.metadata` are borrowed once at the leaf boundary into
//!   [`ToolPayload`], with header scalars, `"output"` splicing, and `<= 10` flattened Code Mode
//!   summaries extracted in a single streaming pass.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json, value::RawValue};

use super::lenient::{
    CursorField, NonNullFlag, OptCowStr, OptStr, WireCompactionNative, WirePartNative,
    WirePartTime, WireSourceUri, WireToolErrorStr, drain_map, drain_seq,
};
use crate::model::tool::hash::KeyStr;
use crate::model::{
    Assistant, Attachment, Message, Part, Retry, StepError, TextPhase, Tokens, ToolPayload,
    base64_decode, i, media_hash, model_of, s, shrink_string_slack, strings,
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

macro_rules! non_container_default {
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

enum ContentEntry {
    None,
    Text(String),
    File(Attachment),
}

impl<'de> de::Deserialize<'de> for ContentEntry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            non_container_default!(ContentEntry, ContentEntry::None);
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
            non_container_default!(WireToolContent, WireToolContent::default());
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
            non_container_default!(WireToolState<'de>, WireToolState::default());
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
            non_container_default!(PartItem, PartItem(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<PartItem, A::Error> {
                drain_seq(seq)?;
                Ok(PartItem(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PartItem, A::Error> {
                let mut ty: Option<String> = None;
                let mut id: Option<String> = None;
                let mut name: Option<String> = None;
                let mut text: Option<String> = None;
                let mut time = WirePartTime::default();
                let mut phase: Option<TextPhase> = None;
                let mut state: Option<WireToolState<'de>> = None;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match k.as_ref() {
                        "type" => ty = map.next_value::<OptStr>()?.0,
                        "id" => id = map.next_value::<OptStr>()?.0,
                        "name" => name = map.next_value::<OptStr>()?.0,
                        "text" => text = map.next_value::<OptStr>()?.0,
                        "time" => time = map.next_value::<WirePartTime>()?,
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
            non_container_default!(AssistantContent, AssistantContent(Vec::new(), Vec::new()));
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
    non_container_default!(OptEnvelope, OptEnvelope(None));
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptEnvelope, A::Error> {
        drain_seq(seq)?;
        Ok(OptEnvelope(None))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptEnvelope, A::Error> {
        let mut asst_content: Option<AssistantContent> = None;
        let mut comp_native = false;
        let mut fields: Map<String, Value> = Map::new();

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match k.as_ref() {
                "content" => asst_content = Some(map.next_value::<AssistantContent>()?),
                "native" => comp_native = map.next_value::<WireCompactionNative>()?.0,
                key => {
                    fields.insert(key.to_owned(), map.next_value::<Value>()?);
                }
            }
        }

        let m = Value::Object(fields);
        let ty_opt = m["type"].as_str();
        let kind = match ty_opt {
            Some("assistant") => MessageStubKind::Assistant,
            Some("user" | "shell") => MessageStubKind::Prompt,
            _ => MessageStubKind::Other,
        };
        let sort_id = m["id"].as_str().map(str::to_owned);
        let stub = MessageStub {
            id: sort_id.clone().unwrap_or_default(),
            kind,
            created: m["time"]["created"].as_i64().unwrap_or(0),
        };
        let sort_created = i(&m["time"]["created"]);

        let message = match ty_opt {
            None => None,
            Some("assistant") => {
                let completed = m["time"]["completed"].as_i64();
                let (mut parts, text_phases) =
                    asst_content.map_or_else(|| (Vec::new(), Vec::new()), |AssistantContent(p, tp)| (p, tp));
                if completed.is_some() {
                    for p in &mut parts {
                        match p {
                            Part::Text { text } | Part::Reasoning { text, .. } => shrink_string_slack(text),
                            Part::Tool { .. } => {}
                        }
                    }
                }
                Some(Message::Assistant(Assistant {
                    id: s(&m["id"]),
                    completed,
                    parts: parts.into(),
                    text_phases,
                    cost: m["cost"].as_f64().unwrap_or(0.0),
                    tokens: m["tokens"].is_object().then(|| Tokens::parse(&m["tokens"])),
                    error: m["error"]["message"].as_str().map(str::to_owned),
                    failure: StepError::parse(&m["error"]),
                    retry: Retry::parse(&m["retry"]),
                    created: sort_created,
                    first_token: m["time"]["firstToken"].as_i64(),
                    streamed: m["time"]["streamed"].as_i64(),
                    model: model_of(&m["model"]),
                    agent: m["agent"].as_str().filter(|a| !a.is_empty()).map(str::to_owned),
                    changed: strings(&m["snapshot"]["files"]),
                }))
            }
            Some("compaction") => {
                let mut m = m;
                if comp_native && let Some(obj) = m.as_object_mut() {
                    obj.insert("native".into(), json!({ "messages": true }));
                }
                super::parse_message_owned(m)
            }
            Some(_) => super::parse_message_owned(m),
        };

        Ok(OptEnvelope(Some(ParsedEnvelope { stub, sort_created, sort_id, message })))
    }
}

struct DataField(Vec<Message>, Vec<MessageStub>);

impl<'de> de::Deserialize<'de> for DataField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            non_container_default!(DataField, DataField(Vec::new(), Vec::new()));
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
/// directly into [`Message`] vectors (with lazy [`ToolPayload`] and `native.*` skipping) without
/// building intermediate `serde_json::Value` trees for message transcripts, returning the remaining
/// top-level fields as a [`Value::Object`].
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
        de.deserialize_map(FixtureVisitor)
    })
}