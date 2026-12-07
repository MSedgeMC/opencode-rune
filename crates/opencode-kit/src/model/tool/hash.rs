//! Canonical 64-bit semantic JSON hashing shared across `serde_json::Value`, raw wire JSON
//! slices, and `preview` binary trees.
//!
//! Object entries combine order-independently so virtual `opencode-kit.*` metadata keys and map
//! removals produce the exact same hash across all three representations without allocating
//! intermediate `Value` maps.

use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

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
pub(crate) fn hash_null() -> u64 {
    fmix64(0x6e75_6c6c_0000_0000)
}

#[inline]
pub(crate) fn hash_bool(b: bool) -> u64 {
    fmix64(if b { 0x626f_6f6c_0000_0002 } else { 0x626f_6f6c_0000_0001 })
}

#[inline]
pub(crate) fn hash_i64(i: i64) -> u64 {
    fmix64(mix(0x6936_3400_0000_0003, i as u64))
}

#[inline]
pub(crate) fn hash_f64(f: f64) -> u64 {
    if !f.is_finite() {
        return hash_null();
    }
    let bits = if f == 0.0 { 0 } else { f.to_bits() };
    fmix64(mix(0x6636_3400_0000_0004, bits))
}

#[inline]
pub(crate) fn hash_u64_num(u: u64) -> u64 {
    match i64::try_from(u) {
        Ok(i) => hash_i64(i),
        Err(_) => hash_f64(u as f64),
    }
}

#[inline]
pub(crate) fn hash_str(s: &str) -> u64 {
    hash_bytes(0x7374_7200_0000_0005, s.as_bytes())
}

pub(crate) struct ArrayHasher {
    h: u64,
    len: u64,
}

impl ArrayHasher {
    #[inline]
    pub(crate) fn new() -> Self {
        Self { h: 0x6172_7200_0000_0006, len: 0 }
    }

    #[inline]
    pub(crate) fn push(&mut self, item_hash: u64) {
        self.h = mix(self.h, item_hash);
        self.len += 1;
    }

    #[inline]
    pub(crate) fn finish(self) -> u64 {
        fmix64(mix(self.h, self.len))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ObjectHasher {
    count: u64,
    sum: u64,
    xor: u64,
}

impl ObjectHasher {
    #[inline]
    pub(crate) fn new() -> Self {
        Self { count: 0, sum: 0, xor: 0 }
    }

    #[inline]
    pub(crate) fn insert(&mut self, key: &str, value_hash: u64) {
        let entry = fmix64(mix(hash_bytes(0x6b65_7900_0000_0008, key.as_bytes()), value_hash));
        self.count += 1;
        self.sum = self.sum.wrapping_add(entry);
        self.xor ^= entry.rotate_left(17);
    }

    #[inline]
    pub(crate) fn finish(self) -> u64 {
        let h = mix(0x6f62_6a00_0000_0007, self.count);
        let h = mix(h, self.sum);
        fmix64(mix(h, self.xor))
    }
}

pub(crate) fn hash_value(v: &Value) -> u64 {
    match v {
        Value::Null => hash_null(),
        Value::Bool(b) => hash_bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                hash_i64(i)
            } else if let Some(u) = n.as_u64() {
                hash_u64_num(u)
            } else if let Some(f) = n.as_f64() {
                hash_f64(f)
            } else {
                hash_null()
            }
        }
        Value::String(s) => hash_str(s),
        Value::Array(a) => {
            let mut ah = ArrayHasher::new();
            for item in a {
                ah.push(hash_value(item));
            }
            ah.finish()
        }
        Value::Object(m) => {
            let mut oh = ObjectHasher::new();
            for (k, val) in m {
                oh.insert(k, hash_value(val));
            }
            oh.finish()
        }
    }
}

pub(crate) struct HashSeed(pub(crate) u64);

impl<'de> de::Deserialize<'de> for HashSeed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(HashVisitor)
    }
}

struct HashVisitor;

impl<'de> Visitor<'de> for HashVisitor {
    type Value = HashSeed;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_null()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_null()))
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_bool(v)))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_i64(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_u64_num(v)))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_f64(v)))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(HashSeed(hash_str(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut ah = ArrayHasher::new();
        while let Some(HashSeed(item)) = seq.next_element()? {
            ah.push(item);
        }
        Ok(HashSeed(ah.finish()))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut oh = ObjectHasher::new();
        while let Some((k, HashSeed(v))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
            oh.insert(&k, v);
        }
        Ok(HashSeed(oh.finish()))
    }
}

pub(crate) fn hash_json_str(raw: &str) -> u64 {
    let mut de = serde_json::Deserializer::from_str(raw);
    de::Deserialize::deserialize(&mut de).map_or_else(|_| hash_null(), |HashSeed(h)| h)
}

pub(crate) fn hash_synthetic_metadata(
    parent_id: &str,
    count: u64,
    is_completed_subagent: bool,
    call_error: Option<&str>,
) -> u64 {
    let mut oh = ObjectHasher::new();
    if let Some(err) = call_error {
        oh.insert(super::TOOL_ERROR, hash_str(err));
    }
    oh.insert("fromExecute", hash_bool(true));
    oh.insert("sourceCallID", hash_str(parent_id));
    if count > 1 {
        oh.insert("repeatCount", hash_u64_num(count));
    }
    if is_completed_subagent {
        oh.insert("status", hash_str("completed"));
    }
    oh.finish()
}

pub(crate) enum Atom<'de> {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(std::borrow::Cow<'de, str>),
    Compound,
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
    pub(crate) fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

pub(crate) struct HashedAtom<'de> {
    pub(crate) hash: u64,
    pub(crate) val: Atom<'de>,
}

impl<'de> de::Deserialize<'de> for HashedAtom<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HashedAtom<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_null(), val: Atom::Null })
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_null(), val: Atom::Null })
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_bool(v), val: Atom::Bool(v) })
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_i64(v), val: Atom::I64(v) })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_u64_num(v), val: Atom::U64(v) })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_f64(v), val: Atom::F64(v) })
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_str(v), val: Atom::Str(std::borrow::Cow::Borrowed(v)) })
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_str(v), val: Atom::Str(std::borrow::Cow::Owned(v.to_owned())) })
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(HashedAtom { hash: hash_str(&v), val: Atom::Str(std::borrow::Cow::Owned(v)) })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                while let Some(HashSeed(item)) = seq.next_element()? {
                    ah.push(item);
                }
                Ok(HashedAtom { hash: ah.finish(), val: Atom::Compound })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(v))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, v);
                }
                Ok(HashedAtom { hash: oh.finish(), val: Atom::Compound })
            }
        }
        deserializer.deserialize_any(V)
    }
}

pub(crate) struct HashAndStrFlag {
    pub(crate) hash: u64,
    pub(crate) is_str: bool,
    pub(crate) non_empty_str: bool,
    pub(crate) write_lines: Option<u64>,
}

impl<'de> de::Deserialize<'de> for HashAndStrFlag {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HashAndStrFlag;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_null(), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_null(), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_bool(v), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_i64(v), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_u64_num(v), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_f64(v), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(HashAndStrFlag { hash: hash_str(v), is_str: true, non_empty_str: !v.is_empty(), write_lines: super::summary::count_write_lines(v) })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                while let Some(HashSeed(item)) = seq.next_element()? {
                    ah.push(item);
                }
                Ok(HashAndStrFlag { hash: ah.finish(), is_str: false, non_empty_str: false, write_lines: None })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                while let Some((k, HashSeed(v))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    oh.insert(&k, v);
                }
                Ok(HashAndStrFlag { hash: oh.finish(), is_str: false, non_empty_str: false, write_lines: None })
            }
        }
        deserializer.deserialize_any(V)
    }
}

pub(in crate::model) struct KeyStr<'a>(pub(in crate::model) std::borrow::Cow<'a, str>);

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
                Ok(KeyStr(std::borrow::Cow::Borrowed(v)))
            }
            #[inline]
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyStr(std::borrow::Cow::Owned(v.to_owned())))
            }
            #[inline]
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyStr(std::borrow::Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

pub(crate) struct NonEmptyObjScan {
    pub(crate) hash: u64,
    pub(crate) non_empty_obj: bool,
}

impl<'de> de::Deserialize<'de> for NonEmptyObjScan {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NonEmptyObjScan;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_null(), non_empty_obj: false })
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_null(), non_empty_obj: false })
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_bool(v), non_empty_obj: false })
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_i64(v), non_empty_obj: false })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_u64_num(v), non_empty_obj: false })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_f64(v), non_empty_obj: false })
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(NonEmptyObjScan { hash: hash_str(v), non_empty_obj: false })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut ah = ArrayHasher::new();
                while let Some(HashSeed(item)) = seq.next_element()? {
                    ah.push(item);
                }
                Ok(NonEmptyObjScan { hash: ah.finish(), non_empty_obj: false })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut oh = ObjectHasher::new();
                let mut any = false;
                while let Some((k, HashSeed(v))) = map.next_entry::<KeyStr<'de>, HashSeed>()? {
                    any = true;
                    oh.insert(&k, v);
                }
                Ok(NonEmptyObjScan { hash: oh.finish(), non_empty_obj: any })
            }
        }
        deserializer.deserialize_any(V)
    }
}
