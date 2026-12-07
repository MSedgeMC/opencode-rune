//! Fast 64-bit raw-slice byte hashing and zero-allocation streaming JSON scalar/key visitors for
//! [`super::ToolPayload`].

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

const K: u64 = 0x517cc1b727220a95;

#[inline]
pub(crate) fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58476d1ce4e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

#[inline]
fn mix(h: u64, v: u64) -> u64 {
    (h.rotate_left(5) ^ v).wrapping_mul(K)
}

pub(crate) fn hash_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = mix(seed, bytes.len() as u64);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = mix(h, u64::from_le_bytes(chunk));
    }
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        h = mix(h, tail);
    }
    fmix64(h)
}

#[inline]
pub(crate) fn hash_str(s: &str) -> u64 {
    hash_bytes(0x7374_7200_0000_0005, s.as_bytes())
}

#[inline]
fn hash_opt_str(s: Option<&str>) -> u64 {
    match s {
        Some(v) => mix(1, hash_str(v)),
        None => 0,
    }
}

pub(crate) fn hash_metadata(
    metadata_raw: &str,
    content_out: Option<&str>,
    meta_out: Option<&str>,
    err: Option<&str>,
    ran: Option<i64>,
) -> u64 {
    let mut h = hash_bytes(0x6d65_7461_0000_0001, metadata_raw.as_bytes());
    h = mix(h, hash_opt_str(content_out));
    h = mix(h, hash_opt_str(meta_out));
    h = mix(h, hash_opt_str(err));
    h = mix(
        h,
        match ran {
            Some(r) => mix(1, fmix64(r as u64)),
            None => 0,
        },
    );
    fmix64(h)
}

pub(crate) enum Atom<'de> {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(Cow<'de, str>),
    Seq(usize),
    Map(usize),
}

impl<'de> Atom<'de> {
    #[inline]
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn into_boxed_str(self) -> Option<Box<str>> {
        match self {
            Self::Str(s) => Some(s.into_owned().into_boxed_str()),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I64(i) => Some(i),
            Self::U64(u) => i64::try_from(u).ok(),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => u64::try_from(i).ok(),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn as_count(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => Some(if i >= 0 { i as u64 } else { 0 }),
            Self::F64(f) => Some(if f.is_finite() && f >= 0.0 { f as u64 } else { 0 }),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn seq_len(&self) -> Option<usize> {
        match *self {
            Self::Seq(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

impl<'de> de::Deserialize<'de> for Atom<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Atom<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(Atom::Null) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(Atom::Null) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(Atom::Bool(v)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(Atom::I64(v)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(Atom::U64(v)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(Atom::F64(v)) }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Owned(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut len = 0usize;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    len += 1;
                }
                Ok(Atom::Seq(len))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut len = 0usize;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                    len += 1;
                }
                Ok(Atom::Map(len))
            }
        }
        deserializer.deserialize_any(V)
    }
}

pub(in crate::model) struct KeyStr<'a>(pub(in crate::model) Cow<'a, str>);

impl std::ops::Deref for KeyStr<'_> {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for KeyStr<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> de::Deserialize<'de> for KeyStr<'de> {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = KeyStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string key")
            }
            #[inline]
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Borrowed(v)))
            }
            #[inline]
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v.to_owned())))
            }
            #[inline]
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}