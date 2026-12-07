//! Lenient streaming `serde` leaf visitors for OpenCode message parts and discarded `native.*`
//! histories: unexpected field value types drain cleanly via `IgnoredAny` without aborting page
//! decoding, while syntax errors still fail with `serde_json::Error`.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::model::TextPhase;
use crate::model::tool::hash::KeyStr;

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
struct OptI64(Option<i64>);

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

#[derive(Clone, Copy, Default)]
pub(super) struct CreatedTime {
    pub(super) strict_i64: Option<i64>,
    pub(super) lenient: i64,
}

impl<'de> de::Deserialize<'de> for CreatedTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_primitives!(CreatedTime, CreatedTime::default(),
                fn visit_i64<E: de::Error>(self, v: i64) -> Result<CreatedTime, E> {
                    Ok(CreatedTime { strict_i64: Some(v), lenient: v })
                }
                fn visit_u64<E: de::Error>(self, v: u64) -> Result<CreatedTime, E> {
                    let strict = i64::try_from(v).ok();
                    Ok(CreatedTime { strict_i64: strict, lenient: strict.unwrap_or((v as f64) as i64) })
                }
                fn visit_f64<E: de::Error>(self, v: f64) -> Result<CreatedTime, E> {
                    Ok(CreatedTime { strict_i64: None, lenient: v as i64 })
                }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<CreatedTime, E> { Ok(CreatedTime::default()) }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<CreatedTime, A::Error> { drain_seq(seq)?; Ok(CreatedTime::default()) }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<CreatedTime, A::Error> { drain_map(map)?; Ok(CreatedTime::default()) }
            );
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
pub(super) struct WirePartTime {
    pub(super) created: CreatedTime,
    pub(super) completed: Option<i64>,
    pub(super) ran: Option<i64>,
}

impl<'de> de::Deserialize<'de> for WirePartTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WirePartTime, WirePartTime::default(), |map| {
            let mut out = WirePartTime::default();
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match k.as_ref() {
                    "created" => out.created = map.next_value::<CreatedTime>()?,
                    "completed" => out.completed = map.next_value::<OptI64>()?.0,
                    "ran" => out.ran = map.next_value::<OptI64>()?.0,
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(out)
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

#[derive(Default)]
pub(super) struct WireCompactionNative(pub(super) bool);

impl<'de> de::Deserialize<'de> for WireCompactionNative {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        map_only_visitor!(WireCompactionNative, WireCompactionNative(false), |map| {
            let mut has = false;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if k.as_ref() == "messages" {
                    has = map.next_value::<NonNullFlag>()?.0;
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