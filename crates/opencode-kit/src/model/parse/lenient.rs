//! Lenient streaming `serde` leaf visitors and shared non-container visitor macros for OpenCode
//! message parts, tool scanners, and discarded `native.*` histories: unexpected field value types
//! drain cleanly via `IgnoredAny` without aborting page decoding, while syntax errors still fail
//! with `serde_json::Error`.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::model::TextPhase;
use crate::model::tool::hash::KeyStr;

pub(in crate::model) fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

pub(in crate::model) fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient_arms {
    (no_str $ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("any JSON")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_none<E: serde::de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<$ty, E> { Ok($default) }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
    };
    ($ty:ty, $default:expr) => {
        $crate::model::parse::lenient::lenient_arms!(no_str $ty, $default);
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
    };
}
pub(in crate::model) use lenient_arms;

macro_rules! map_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: serde::de::Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> serde::de::Visitor<$lt> for V {
                    $crate::model::parse::lenient::lenient_arms!($ty, $default);
                    fn visit_seq<A: serde::de::SeqAccess<$lt>>(self, seq: A) -> Result<$ty, A::Error> {
                        $crate::model::parse::lenient::drain_seq(seq)?;
                        Ok($default)
                    }
                    fn visit_map<A: serde::de::MapAccess<$lt>>(self, mut $map: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
    ($ty:ty, $default:expr, |$map:ident| $body:block) => {
        $crate::model::parse::lenient::map_visitor!('de, $ty, $default, |$map| $body);
    };
}
pub(in crate::model) use map_visitor;

macro_rules! seq_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$seq:ident| $body:block) => {
        impl<$lt> serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: serde::de::Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> serde::de::Visitor<$lt> for V {
                    $crate::model::parse::lenient::lenient_arms!($ty, $default);
                    fn visit_map<A: serde::de::MapAccess<$lt>>(self, map: A) -> Result<$ty, A::Error> {
                        $crate::model::parse::lenient::drain_map(map)?;
                        Ok($default)
                    }
                    fn visit_seq<A: serde::de::SeqAccess<$lt>>(self, mut $seq: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
    ($ty:ty, $default:expr, |$seq:ident| $body:block) => {
        $crate::model::parse::lenient::seq_visitor!('de, $ty, $default, |$seq| $body);
    };
}
pub(in crate::model) use seq_visitor;

#[derive(Default)]
pub(in crate::model) struct OptStr(pub(in crate::model) Option<String>);

impl<'de> de::Deserialize<'de> for OptStr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(no_str OptStr, OptStr(None));
            fn visit_str<E: de::Error>(self, v: &str) -> Result<OptStr, E> { Ok(OptStr(Some(v.to_owned()))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<OptStr, E> { Ok(OptStr(Some(v))) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptStr, A::Error> { drain_seq(seq)?; Ok(OptStr(None)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptStr, A::Error> { drain_map(map)?; Ok(OptStr(None)) }
        }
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
map_visitor!('de, WireCompactionNative, WireCompactionNative(false), |map| {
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

#[derive(Default)]
pub(super) struct WirePartNative(pub(super) Option<TextPhase>);
map_visitor!('de, WirePartNative, WirePartNative(None), |map| {
    let mut phase = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if k.as_ref() == "phase" {
            phase = map.next_value::<OptStr>()?.0.as_deref().and_then(TextPhase::from_str);
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WirePartNative(phase))
});

#[derive(Default)]
pub(super) struct WireToolErrorStr(pub(super) Option<Box<str>>);

impl<'de> de::Deserialize<'de> for WireToolErrorStr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(no_str WireToolErrorStr, WireToolErrorStr(None));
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
        }
        d.deserialize_any(V)
    }
}

pub(super) struct OptCowStr<'a>(pub(super) Option<Cow<'a, str>>);

impl<'de> de::Deserialize<'de> for OptCowStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(no_str OptCowStr<'de>, OptCowStr(None));
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Borrowed(v)))) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Owned(v.to_owned())))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<OptCowStr<'de>, E> { Ok(OptCowStr(Some(Cow::Owned(v)))) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<OptCowStr<'de>, A::Error> { drain_seq(seq)?; Ok(OptCowStr(None)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OptCowStr<'de>, A::Error> { drain_map(map)?; Ok(OptCowStr(None)) }
        }
        d.deserialize_any(V)
    }
}