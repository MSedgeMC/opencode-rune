//! Lenient streaming `serde` field visitors for OpenCode message JSON: unexpected field value types
//! drain cleanly via `IgnoredAny` and fall back to defaults without aborting page decoding, while
//! syntax errors still fail with `serde_json::Error`.

use std::borrow::Cow;
use crate::model::tool::hash::KeyStr;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::model::{ModelRef, Retry, StepError, TextPhase, Tokens};

pub(super) fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

pub(super) fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient_primitives {
    ($self_ty:ty, $default:expr $(, $($extra:tt)*)?) => {
        type Value = $self_ty;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
        fn visit_unit<E: de::Error>(self) -> Result<$self_ty, E> { Ok($default) }
        fn visit_none<E: de::Error>(self) -> Result<$self_ty, E> { Ok($default) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$self_ty, E> { Ok($default) }
        $($($extra)*)?
    };
}

#[derive(Default)]
pub(super) struct OptStr(pub(super) Option<String>);

impl<'de> de::Deserialize<'de> for OptStr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(OptStr, OptStr(None),
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<OptStr, E> { Ok(OptStr(None)) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<OptStr, E> { Ok(OptStr(None)) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<OptStr, E> { Ok(OptStr(None)) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<OptStr, E> { Ok(OptStr(Some(v.to_owned()))) }
                fn visit_string<E: de::Error>(self, v: String) -> Result<OptStr, E> { Ok(OptStr(Some(v))) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptStr, A::Error> { drain_seq(seq)?; Ok(OptStr(None)) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptStr, A::Error> { drain_map(map)?; Ok(OptStr(None)) }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct OptI64(pub(super) Option<i64>);

impl<'de> de::Deserialize<'de> for OptI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(OptI64, OptI64(None),
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<OptI64, E> { Ok(OptI64(Some(v))) }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<OptI64, E> { Ok(OptI64(i64::try_from(v).ok())) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<OptI64, E> { Ok(OptI64(None)) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<OptI64, E> { Ok(OptI64(None)) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptI64, A::Error> { drain_seq(seq)?; Ok(OptI64(None)) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptI64, A::Error> { drain_map(map)?; Ok(OptI64(None)) }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct OptU64(pub(super) Option<u64>);

impl<'de> de::Deserialize<'de> for OptU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(OptU64, OptU64(None),
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<OptU64, E> { Ok(OptU64(u64::try_from(v).ok())) }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<OptU64, E> { Ok(OptU64(Some(v))) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<OptU64, E> { Ok(OptU64(None)) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<OptU64, E> { Ok(OptU64(None)) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptU64, A::Error> { drain_seq(seq)?; Ok(OptU64(None)) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptU64, A::Error> { drain_map(map)?; Ok(OptU64(None)) }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct OptF64(pub(super) Option<f64>);

impl<'de> de::Deserialize<'de> for OptF64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(OptF64, OptF64(None),
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<OptF64, E> { Ok(OptF64(Some(v as f64))) }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<OptF64, E> { Ok(OptF64(Some(v as f64))) }
                fn visit_f64<E: de::Error>(self, v: f64) -> Result<OptF64, E> { Ok(OptF64(Some(v))) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<OptF64, E> { Ok(OptF64(None)) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptF64, A::Error> { drain_seq(seq)?; Ok(OptF64(None)) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptF64, A::Error> { drain_map(map)?; Ok(OptF64(None)) }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct DualTime {
    pub(super) strict_i64: Option<i64>,
    pub(super) lenient: i64,
    pub(super) round_i64: Option<i64>,
}

impl<'de> de::Deserialize<'de> for DualTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(DualTime, DualTime::default(),
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<DualTime, E> {
                    Ok(DualTime { strict_i64: Some(v), lenient: v, round_i64: Some(v) })
                }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<DualTime, E> {
                    let strict = i64::try_from(v).ok();
                    let lenient = strict.unwrap_or((v as f64) as i64);
                    Ok(DualTime { strict_i64: strict, lenient, round_i64: strict.or(Some(lenient)) })
                }
                fn visit_f64<E: de::Error>(self, v: f64) -> Result<DualTime, E> {
                    Ok(DualTime {
                        strict_i64: None,
                        lenient: v as i64,
                        round_i64: v.is_finite().then(|| v.round() as i64),
                    })
                }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<DualTime, E> { Ok(DualTime::default()) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<DualTime, A::Error> { drain_seq(seq)?; Ok(DualTime::default()) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<DualTime, A::Error> { drain_map(map)?; Ok(DualTime::default()) }
            );
        }
        d.deserialize_any(V)
    }
}

macro_rules! map_only_visitor {
    ($ty:ty, $default:expr, |$map:ident| $body:block) => {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!($ty, $default,
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<$ty, A::Error> { drain_seq(seq)?; Ok($default) }
                fn visit_map<A: MapAccess<'de>>(self, mut $map: A) -> Result<$ty, A::Error> $body
            );
        }
    };
}

#[derive(Default)]
pub(super) struct WireMsgTime {
    pub(super) created: DualTime,
    pub(super) completed: Option<i64>,
    pub(super) first_token: Option<i64>,
    pub(super) streamed: Option<i64>,
    pub(super) ran: Option<i64>,
}

impl<'de> de::Deserialize<'de> for WireMsgTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WireMsgTime, WireMsgTime::default(), |map| {
            let mut out = WireMsgTime::default();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "created" => out.created = map.next_value::<DualTime>()?,
                    "completed" => out.completed = map.next_value::<OptI64>()?.0,
                    "firstToken" => out.first_token = map.next_value::<OptI64>()?.0,
                    "streamed" => out.streamed = map.next_value::<OptI64>()?.0,
                    "ran" => out.ran = map.next_value::<OptI64>()?.0,
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(out)
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireTokens(pub(super) Option<Tokens>);

impl<'de> de::Deserialize<'de> for WireTokens {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct CachePair(u64, u64);
        impl<'de> de::Deserialize<'de> for CachePair {
            fn deserialize<D2: Deserializer<'de>>(d2: D2) -> Result<Self, D2::Error> {
                map_only_visitor!(CachePair, CachePair(0, 0), |map| {
                    let (mut r, mut w) = (0u64, 0u64);
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        match k.as_ref() {
                            "read" => r = map.next_value::<OptU64>()?.0.unwrap_or(0),
                            "write" => w = map.next_value::<OptU64>()?.0.unwrap_or(0),
                            _ => { map.next_value::<IgnoredAny>()?; }
                        }
                    }
                    Ok(CachePair(r, w))
                });
                d2.deserialize_any(V)
            }
        }
        map_only_visitor!(WireTokens, WireTokens(None), |map| {
            let mut t = Tokens::default();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "input" => t.input = map.next_value::<OptU64>()?.0.unwrap_or(0),
                    "output" => t.output = map.next_value::<OptU64>()?.0.unwrap_or(0),
                    "reasoning" => t.reasoning = map.next_value::<OptU64>()?.0.unwrap_or(0),
                    "cache" => {
                        let CachePair(r, w) = map.next_value()?;
                        t.cache_read = r;
                        t.cache_write = w;
                    }
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(WireTokens(Some(t)))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireMsgError {
    is_object: bool,
    kind: String,
    pub(super) message: Option<String>,
    status: Option<u16>,
    retry_after_ms: Option<i64>,
    body: Option<String>,
}

impl WireMsgError {
    pub(super) fn into_step_error(self) -> (Option<String>, Option<StepError>) {
        let Some(msg) = self.message else { return (None, None) };
        let step = StepError {
            kind: self.kind,
            message: msg.clone(),
            status: self.status,
            retry_after_ms: self.retry_after_ms,
            body: self.body,
        };
        (Some(msg), Some(step))
    }

    pub(super) fn into_compaction_error(self) -> Option<(String, String)> {
        self.is_object.then(|| (self.kind, self.message.unwrap_or_default()))
    }
}

impl<'de> de::Deserialize<'de> for WireMsgError {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct RespBody(Option<String>);
        impl<'de> de::Deserialize<'de> for RespBody {
            fn deserialize<D2: Deserializer<'de>>(d2: D2) -> Result<Self, D2::Error> {
                map_only_visitor!(RespBody, RespBody(None), |map| {
                    let mut body = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        if k.as_ref() == "body" {
                            body = map.next_value::<OptStr>()?.0;
                        } else {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(RespBody(body))
                });
                d2.deserialize_any(V)
            }
        }
        map_only_visitor!(WireMsgError, WireMsgError::default(), |map| {
            let mut out = WireMsgError { is_object: true, ..Default::default() };
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "type" => out.kind = map.next_value::<OptStr>()?.0.unwrap_or_default(),
                    "message" => out.message = map.next_value::<OptStr>()?.0,
                    "status" => {
                        out.status = map
                            .next_value::<OptU64>()?
                            .0
                            .filter(|n| (100..=599).contains(n))
                            .map(|n| n as u16);
                    }
                    "retryAfterMs" => out.retry_after_ms = map.next_value::<OptI64>()?.0,
                    "response" => out.body = map.next_value::<RespBody>()?.0,
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(out)
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireRetry(pub(super) Option<Retry>);

impl<'de> de::Deserialize<'de> for WireRetry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WireRetry, WireRetry(None), |map| {
            let mut attempt: Option<u32> = None;
            let mut at: i64 = 0;
            let mut message = String::new();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "attempt" => attempt = map.next_value::<OptU64>()?.0.map(|n| n as u32),
                    "at" => at = map.next_value::<DualTime>()?.round_i64.unwrap_or(0),
                    "error" => message = map.next_value::<WireMsgError>()?.message.unwrap_or_default(),
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(WireRetry(attempt.map(|attempt| Retry { attempt, at, message })))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireModel(pub(super) Option<ModelRef>);

impl<'de> de::Deserialize<'de> for WireModel {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WireModel, WireModel(None), |map| {
            let mut m = ModelRef::default();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "id" => m.id = map.next_value::<OptStr>()?.0.unwrap_or_default(),
                    "providerID" => m.provider = map.next_value::<OptStr>()?.0.unwrap_or_default(),
                    "variant" => m.variant = map.next_value::<OptStr>()?.0.unwrap_or_default(),
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(WireModel((!m.id.is_empty() || !m.provider.is_empty()).then_some(m)))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireSnapshotFiles(pub(super) Vec<String>);

impl<'de> de::Deserialize<'de> for WireSnapshotFiles {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct StrVec(Vec<String>);
        impl<'de> de::Deserialize<'de> for StrVec {
            fn deserialize<D2: Deserializer<'de>>(d2: D2) -> Result<Self, D2::Error> {
                struct SV;
                impl<'de> Visitor<'de> for SV {
                    lenient_primitives!(StrVec, StrVec(Vec::new()),
                        fn visit_i64<E: de::Error>(self, _: i64) -> Result<StrVec, E> { Ok(StrVec(Vec::new())) }
                        fn visit_u64<E: de::Error>(self, _: u64) -> Result<StrVec, E> { Ok(StrVec(Vec::new())) }
                        fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrVec, E> { Ok(StrVec(Vec::new())) }
                        fn visit_str<E: de::Error>(self, _: &str) -> Result<StrVec, E> { Ok(StrVec(Vec::new())) }
                        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrVec, A::Error> { drain_map(map)?; Ok(StrVec(Vec::new())) }
                        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrVec, A::Error> {
                            let mut out = Vec::new();
                            while let Some(OptStr(item)) = seq.next_element()? {
                                if let Some(s) = item { out.push(s); }
                            }
                            out.shrink_to_fit();
                            Ok(StrVec(out))
                        }
                    );
                }
                d2.deserialize_any(SV)
            }
        }
        map_only_visitor!(WireSnapshotFiles, WireSnapshotFiles(Vec::new()), |map| {
            let mut files = Vec::new();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "files" {
                    files = map.next_value::<StrVec>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(WireSnapshotFiles(files))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireCompactionNative(pub(super) bool);

impl<'de> de::Deserialize<'de> for WireCompactionNative {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct NonNull(bool);
        impl<'de> de::Deserialize<'de> for NonNull {
            fn deserialize<D2: Deserializer<'de>>(d2: D2) -> Result<Self, D2::Error> {
                struct NV;
                impl<'de> Visitor<'de> for NV {
                    type Value = NonNull;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
                    fn visit_unit<E: de::Error>(self) -> Result<NonNull, E> { Ok(NonNull(false)) }
                    fn visit_none<E: de::Error>(self) -> Result<NonNull, E> { Ok(NonNull(false)) }
                    fn visit_bool<E: de::Error>(self, _: bool) -> Result<NonNull, E> { Ok(NonNull(true)) }
                    fn visit_i64<E: de::Error>(self, _: i64) -> Result<NonNull, E> { Ok(NonNull(true)) }
                    fn visit_u64<E: de::Error>(self, _: u64) -> Result<NonNull, E> { Ok(NonNull(true)) }
                    fn visit_f64<E: de::Error>(self, _: f64) -> Result<NonNull, E> { Ok(NonNull(true)) }
                    fn visit_str<E: de::Error>(self, _: &str) -> Result<NonNull, E> { Ok(NonNull(true)) }
                    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<NonNull, A::Error> { drain_seq(seq)?; Ok(NonNull(true)) }
                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<NonNull, A::Error> { drain_map(map)?; Ok(NonNull(true)) }
                }
                d2.deserialize_any(NV)
            }
        }
        map_only_visitor!(WireCompactionNative, WireCompactionNative(false), |map| {
            let mut has = false;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "messages" {
                    has = map.next_value::<NonNull>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(WireCompactionNative(has))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WirePartNative(pub(super) Option<TextPhase>);

impl<'de> de::Deserialize<'de> for WirePartNative {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WirePartNative, WirePartNative(None), |map| {
            let mut phase = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "phase" {
                    if let Some(p) = map.next_value::<OptStr>()?.0 {
                        phase = match p.as_str() {
                            "commentary" => Some(TextPhase::Commentary),
                            "final_answer" => Some(TextPhase::FinalAnswer),
                            _ => None,
                        };
                    }
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(WirePartNative(phase))
        });
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WireToolErrorStr(pub(super) Option<Box<str>>);

impl<'de> de::Deserialize<'de> for WireToolErrorStr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(WireToolErrorStr, WireToolErrorStr(None),
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireToolErrorStr, E> { Ok(WireToolErrorStr(None)) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireToolErrorStr, E> { Ok(WireToolErrorStr(None)) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireToolErrorStr, E> { Ok(WireToolErrorStr(None)) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<WireToolErrorStr, E> { Ok(WireToolErrorStr(Some(v.into()))) }
                fn visit_string<E: de::Error>(self, v: String) -> Result<WireToolErrorStr, E> { Ok(WireToolErrorStr(Some(v.into_boxed_str()))) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireToolErrorStr, A::Error> { drain_seq(seq)?; Ok(WireToolErrorStr(None)) }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireToolErrorStr, A::Error> {
                    let mut msg = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        if k.as_ref() == "message" {
                            msg = map.next_value::<OptStr>()?.0.map(String::into_boxed_str);
                        } else {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(WireToolErrorStr(msg))
                }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct CursorField(pub(super) Option<String>);

impl<'de> de::Deserialize<'de> for CursorField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(CursorField, CursorField(None), |map| {
            let mut next = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "next" {
                    next = map.next_value::<OptStr>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(CursorField(next))
        });
        d.deserialize_any(V)
    }
}

pub(super) struct WireSourceUri(pub(super) Option<String>);

impl<'de> de::Deserialize<'de> for WireSourceUri {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WireSourceUri, WireSourceUri(None), |map| {
            let mut uri = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "uri" {
                    uri = map.next_value::<OptStr>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(WireSourceUri(uri))
        });
        d.deserialize_any(V)
    }
}

pub(super) struct NonNullFlag(pub(super) bool);

impl<'de> de::Deserialize<'de> for NonNullFlag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NonNullFlag;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<NonNullFlag, E> { Ok(NonNullFlag(false)) }
            fn visit_none<E: de::Error>(self) -> Result<NonNullFlag, E> { Ok(NonNullFlag(false)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<NonNullFlag, E> { Ok(NonNullFlag(true)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<NonNullFlag, E> { Ok(NonNullFlag(true)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<NonNullFlag, E> { Ok(NonNullFlag(true)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<NonNullFlag, E> { Ok(NonNullFlag(true)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<NonNullFlag, E> { Ok(NonNullFlag(true)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<NonNullFlag, A::Error> { drain_seq(seq)?; Ok(NonNullFlag(true)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<NonNullFlag, A::Error> { drain_map(map)?; Ok(NonNullFlag(true)) }
        }
        d.deserialize_any(V)
    }
}

pub(super) struct OptCowStr<'a>(pub(super) Option<Cow<'a, str>>);

impl<'de> de::Deserialize<'de> for OptCowStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(OptCowStr<'de>, OptCowStr(None),
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(None)) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(None)) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(None)) }
                fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Borrowed(v)))) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Owned(v.to_owned())))) }
                fn visit_string<E: de::Error>(self, v: String) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Owned(v)))) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptCowStr<'de>, A::Error> { drain_seq(seq)?; Ok(OptCowStr(None)) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptCowStr<'de>, A::Error> { drain_map(map)?; Ok(OptCowStr(None)) }
            );
        }
        d.deserialize_any(V)
    }
}

impl WireMsgTime {
    pub(super) fn from_value(v: &serde_json::Value) -> Self {
        let created_val = &v["created"];
        Self {
            created: DualTime {
                strict_i64: created_val.as_i64(),
                lenient: crate::model::i(created_val),
                round_i64: None,
            },
            completed: v["completed"].as_i64(),
            first_token: v["firstToken"].as_i64(),
            streamed: v["streamed"].as_i64(),
            ran: v["ran"].as_i64(),
        }
    }
}
