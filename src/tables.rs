//! Lookup tables tuned for the interpreter.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::value::Value;

/// Hasher for keys that come from program text: names of classes, functions and constants, and
/// internal identifiers. It is fast but not resistant to chosen collisions, so tables whose keys
/// can come from a request keep the standard hasher.
#[derive(Default)]
pub struct NameHasher(u64);

const MIX: u64 = 0x517c_c1b7_2722_0a95;

impl NameHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(MIX);
    }
}

impl Hasher for NameHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.add(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last) ^ ((rest.len() as u64) << 56));
        }
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        // The multiplication leaves the low bits weak, and the table uses those.
        self.0.rotate_left(26)
    }
}

pub type NameMap<K, V> = HashMap<K, V, BuildHasherDefault<NameHasher>>;

/// Objects with more properties than this get an index.
const LINEAR: usize = 16;

/// Property values by name, in no particular order.
#[derive(Debug, Clone, Default)]
pub struct PropMap {
    entries: Vec<(Vec<u8>, Value)>,
    /// Position of each name, once there are too many to compare one by one.
    index: Option<HashMap<Vec<u8>, usize>>,
}

impl PropMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(n: usize) -> Self {
        Self {
            entries: Vec::with_capacity(n),
            index: None,
        }
    }

    fn position(&self, name: &[u8]) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(name).copied(),
            None => self.entries.iter().position(|(n, _)| n == name),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key(&self, name: &[u8]) -> bool {
        self.position(name).is_some()
    }

    pub fn get(&self, name: &[u8]) -> Option<&Value> {
        self.position(name).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, name: &[u8]) -> Option<&mut Value> {
        self.position(name).map(|i| &mut self.entries[i].1)
    }

    pub fn insert(&mut self, name: Vec<u8>, val: Value) -> Option<Value> {
        if let Some(i) = self.position(&name) {
            return Some(std::mem::replace(&mut self.entries[i].1, val));
        }
        let at = self.entries.len();
        if let Some(index) = &mut self.index {
            index.insert(name.clone(), at);
        } else if at == LINEAR {
            let names = self.entries.iter().map(|(n, _)| n).chain([&name]);
            self.index = Some(names.cloned().zip(0..).collect());
        }
        self.entries.push((name, val));
        None
    }

    pub fn remove(&mut self, name: &[u8]) -> Option<Value> {
        let at = self.position(name)?;
        let (_, val) = self.entries.swap_remove(at);
        if let Some(index) = &mut self.index {
            index.remove(name);
            if let Some((moved, _)) = self.entries.get(at) {
                index.insert(moved.clone(), at);
            }
        }
        Some(val)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Vec<u8>, &Value)> {
        self.entries.iter().map(|(n, v)| (n, v))
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(_, v)| v)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.entries.iter_mut().map(|(_, v)| v)
    }

    pub fn into_values(self) -> impl Iterator<Item = Value> {
        self.entries.into_iter().map(|(_, v)| v)
    }
}

impl FromIterator<(Vec<u8>, Value)> for PropMap {
    fn from_iter<I: IntoIterator<Item = (Vec<u8>, Value)>>(items: I) -> Self {
        let mut map = Self::new();
        for (name, val) in items {
            map.insert(name, val);
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_survive_growth_and_removal() {
        let mut map = PropMap::new();
        let name = |i: i64| format!("p{i}").into_bytes();
        for i in 0..40 {
            assert!(map.insert(name(i), Value::Int(i)).is_none());
        }
        assert!(matches!(
            map.insert(name(3), Value::Int(-3)),
            Some(Value::Int(3))
        ));
        for i in (0..40).step_by(2) {
            assert!(matches!(map.remove(&name(i)), Some(Value::Int(n)) if n == i));
        }
        assert_eq!(map.len(), 20);
        for i in 0..40 {
            let want = if i == 3 { -3 } else { i };
            match map.get(&name(i)) {
                Some(Value::Int(n)) => assert!(i % 2 == 1 && *n == want),
                _ => assert!(i % 2 == 0),
            }
        }
    }
}
