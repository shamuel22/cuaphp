use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use crate::budget::{WORK_INTERVAL, time_is_up};
use crate::bytecode::{ClassKind, ConstId, FuncRef, TypeHint, UnitId, Visibility};
use crate::tables::{NameMap, PropMap};
use crate::value::{PhpStr, Value};

/// Generational handle to a copy-on-write PHP ordered array on the VM heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArrayId {
    pub index: u32,
    pub generation: u32,
}

/// Generational handle to a shared mutable PHP reference cell (`&`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RefId {
    pub index: u32,
    pub generation: u32,
}

/// Generational handle to a closure instance with captured variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClosureId {
    pub index: u32,
    pub generation: u32,
}

/// Generational handle to a PHP object instance (reference-identity semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectId {
    pub index: u32,
    pub generation: u32,
}

/// Generational handle to a PHP generator instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeneratorId {
    pub index: u32,
    pub generation: u32,
}

/// Compact per-VM class identifier (`ClassId::NONE` means no registered `ClassDef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClassId(pub u32);

impl ClassId {
    pub const NONE: Self = Self(u32::MAX);
}

/// Generational handle to a `WeakReference` pointing to an `ObjectId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WeakRefId {
    pub index: u32,
    pub generation: u32,
}

/// Canonical PHP array key (`int` or raw byte string).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArrayKey {
    Int(i64),
    Bytes(PhpStr),
}

impl ArrayKey {
    #[inline]
    pub fn bytes(s: impl Into<PhpStr>) -> Self {
        Self::Bytes(s.into())
    }

    pub fn from_value(val: &Value) -> Self {
        match val {
            Value::Undefined | Value::Null => Self::Bytes(PhpStr::empty()),
            Value::Bool(b) => Self::Int(i64::from(*b)),
            Value::Int(n) => Self::Int(*n),
            Value::Float(f) => {
                if f.is_nan() || f.is_infinite() {
                    Self::Int(0)
                } else {
                    Self::Int(*f as i64)
                }
            }
            Value::Bytes(b) => {
                parse_canonical_array_int_key(b).map_or_else(|| Self::Bytes(b.clone()), Self::Int)
            }
            _ => Self::Bytes(PhpStr::empty()),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Int(n) => Value::Int(*n),
            Self::Bytes(b) => Value::Bytes(b.clone()),
        }
    }
}

pub fn parse_canonical_array_int_key(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return None;
    }
    if bytes == b"0" {
        return Some(0);
    }
    let digits = if bytes[0] == b'-' {
        if bytes.len() < 2 || bytes[1] == b'0' {
            return None;
        }
        &bytes[1..]
    } else {
        if bytes[0] == b'0' {
            return None;
        }
        bytes
    };
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let s = std::str::from_utf8(bytes).ok()?;
    s.parse::<i64>().ok()
}

/// Where the keys of a mixed [`PhpArray`] are indexed.
#[derive(Debug, Clone)]
enum KeyIndex {
    /// Few enough entries to compare one by one.
    Scan,
    Hash(HashMap<ArrayKey, usize>),
}

/// Arrays with more entries than this get a hash index, unless they are packed lists.
const SCAN_LIMIT: usize = 8;

/// Backing storage of a [`PhpArray`].
#[derive(Debug, Clone)]
enum Storage {
    /// Dense integer-indexed list with keys `0..items.len()` and no tombstones (16 bytes/elem,
    /// O(1) push/pop/shift/unshift).
    Packed(VecDeque<Value>),
    /// General ordered hash map preserving arbitrary keys, tombstones, and insertion order.
    Mixed {
        entries: Vec<Option<(ArrayKey, Value)>>,
        index: KeyIndex,
    },
}

/// Ordered PHP array with packed `VecDeque` list storage and automatic fallback to an ordered
/// hash map preserving insertion order, tombstones, and `next_int_key`.
#[derive(Debug, Clone)]
pub struct PhpArray {
    storage: Storage,
    next_int_key: i64,
    len: usize,
    /// Position of the element `current()` returns, or of the first one after it.
    cursor: usize,
}

impl Default for PhpArray {
    fn default() -> Self {
        Self::new()
    }
}

/// Double-ended iterator over live `(ArrayKey, &Value)` pairs of a [`PhpArray`].
pub enum PhpArrayIter<'a> {
    Packed {
        items: &'a VecDeque<Value>,
        front: usize,
        back: usize,
    },
    Mixed(std::slice::Iter<'a, Option<(ArrayKey, Value)>>),
}

impl<'a> Iterator for PhpArrayIter<'a> {
    type Item = (ArrayKey, &'a Value);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Packed { items, front, back } => {
                if *front >= *back {
                    return None;
                }
                let i = *front;
                *front += 1;
                Some((ArrayKey::Int(i as i64), &items[i]))
            }
            Self::Mixed(iter) => loop {
                match iter.next() {
                    Some(Some((k, v))) => return Some((k.clone(), v)),
                    Some(None) => continue,
                    None => return None,
                }
            },
        }
    }
}

impl<'a> DoubleEndedIterator for PhpArrayIter<'a> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Packed { items, front, back } => {
                if *front >= *back {
                    return None;
                }
                *back -= 1;
                let i = *back;
                Some((ArrayKey::Int(i as i64), &items[i]))
            }
            Self::Mixed(iter) => loop {
                match iter.next_back() {
                    Some(Some((k, v))) => return Some((k.clone(), v)),
                    Some(None) => continue,
                    None => return None,
                }
            },
        }
    }
}

/// Double-ended iterator over live `&Value` elements of a [`PhpArray`].
pub enum PhpArrayValues<'a> {
    Packed(std::collections::vec_deque::Iter<'a, Value>),
    Mixed(std::slice::Iter<'a, Option<(ArrayKey, Value)>>),
}

impl<'a> Iterator for PhpArrayValues<'a> {
    type Item = &'a Value;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Packed(iter) => iter.next(),
            Self::Mixed(iter) => loop {
                match iter.next() {
                    Some(Some((_, v))) => return Some(v),
                    Some(None) => continue,
                    None => return None,
                }
            },
        }
    }
}

impl<'a> DoubleEndedIterator for PhpArrayValues<'a> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Packed(iter) => iter.next_back(),
            Self::Mixed(iter) => loop {
                match iter.next_back() {
                    Some(Some((_, v))) => return Some(v),
                    Some(None) => continue,
                    None => return None,
                }
            },
        }
    }
}

impl PhpArray {
    pub fn new() -> Self {
        Self {
            storage: Storage::Packed(VecDeque::new()),
            next_int_key: i64::MIN,
            len: 0,
            cursor: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// True if stored as a dense `0..len` packed list (guarantees `array_is_list`).
    #[inline]
    pub fn is_packed_list(&self) -> bool {
        matches!(self.storage, Storage::Packed(_))
    }

    /// Number of positional slots (including any tombstones in mixed mode).
    #[inline]
    pub fn slot_len(&self) -> usize {
        match &self.storage {
            Storage::Packed(items) => items.len(),
            Storage::Mixed { entries, .. } => entries.len(),
        }
    }

    #[inline]
    pub fn iter(&self) -> PhpArrayIter<'_> {
        match &self.storage {
            Storage::Packed(items) => PhpArrayIter::Packed {
                items,
                front: 0,
                back: items.len(),
            },
            Storage::Mixed { entries, .. } => PhpArrayIter::Mixed(entries.iter()),
        }
    }

    #[inline]
    pub fn iter_cloned(&self) -> impl DoubleEndedIterator<Item = (ArrayKey, Value)> + '_ {
        self.iter().map(|(k, v)| (k, v.clone()))
    }

    #[inline]
    pub fn iter_values(&self) -> PhpArrayValues<'_> {
        match &self.storage {
            Storage::Packed(items) => PhpArrayValues::Packed(items.iter()),
            Storage::Mixed { entries, .. } => PhpArrayValues::Mixed(entries.iter()),
        }
    }

    /// Number of live entries strictly before internal slot position `pos`.
    pub fn live_count_before(&self, pos: usize) -> usize {
        match &self.storage {
            Storage::Packed(items) => pos.min(items.len()),
            Storage::Mixed { entries, .. } => entries[..pos.min(entries.len())]
                .iter()
                .filter(|e| e.is_some())
                .count(),
        }
    }

    /// First live slot index `>= from`, or `None` if past the end.
    #[inline]
    pub fn next_live(&self, from: usize) -> Option<usize> {
        match &self.storage {
            Storage::Packed(items) => (from < items.len()).then_some(from),
            Storage::Mixed { entries, .. } => entries
                .get(from..)?
                .iter()
                .position(Option::is_some)
                .map(|off| from + off),
        }
    }

    #[inline]
    pub fn key_at(&self, pos: usize) -> Option<ArrayKey> {
        match &self.storage {
            Storage::Packed(items) => (pos < items.len()).then_some(ArrayKey::Int(pos as i64)),
            Storage::Mixed { entries, .. } => entries.get(pos)?.as_ref().map(|(k, _)| k.clone()),
        }
    }

    #[inline]
    pub fn val_at(&self, pos: usize) -> Option<&Value> {
        match &self.storage {
            Storage::Packed(items) => items.get(pos),
            Storage::Mixed { entries, .. } => entries.get(pos)?.as_ref().map(|(_, v)| v),
        }
    }

    #[inline]
    pub fn val_mut_at(&mut self, pos: usize) -> Option<&mut Value> {
        match &mut self.storage {
            Storage::Packed(items) => items.get_mut(pos),
            Storage::Mixed { entries, .. } => entries.get_mut(pos)?.as_mut().map(|(_, v)| v),
        }
    }

    #[inline]
    pub fn entry_at(&self, pos: usize) -> Option<(ArrayKey, &Value)> {
        match &self.storage {
            Storage::Packed(items) => items.get(pos).map(|v| (ArrayKey::Int(pos as i64), v)),
            Storage::Mixed { entries, .. } => {
                entries.get(pos)?.as_ref().map(|(k, v)| (k.clone(), v))
            }
        }
    }

    fn promote_to_mixed(&mut self) {
        let Storage::Packed(items) = &mut self.storage else {
            return;
        };
        let taken = std::mem::take(items);
        let entries: Vec<Option<(ArrayKey, Value)>> = taken
            .into_iter()
            .enumerate()
            .map(|(i, v)| Some((ArrayKey::Int(i as i64), v)))
            .collect();
        let index = if entries.len() <= SCAN_LIMIT {
            KeyIndex::Scan
        } else {
            KeyIndex::Hash(
                (0..entries.len())
                    .map(|i| (ArrayKey::Int(i as i64), i))
                    .collect(),
            )
        };
        self.storage = Storage::Mixed { entries, index };
    }

    /// Position of the live entry for `key` in mixed storage.
    #[inline]
    fn mixed_position(
        entries: &[Option<(ArrayKey, Value)>],
        index: &KeyIndex,
        key: &ArrayKey,
    ) -> Option<usize> {
        match index {
            KeyIndex::Scan => entries
                .iter()
                .position(|e| e.as_ref().is_some_and(|(k, _)| k == key)),
            KeyIndex::Hash(map) => map.get(key).copied(),
        }
    }

    #[inline]
    pub fn get(&self, key: &ArrayKey) -> Option<&Value> {
        match &self.storage {
            Storage::Packed(items) => match key {
                ArrayKey::Int(k) => usize::try_from(*k).ok().and_then(|i| items.get(i)),
                ArrayKey::Bytes(_) => None,
            },
            Storage::Mixed { entries, index } => {
                let pos = Self::mixed_position(entries, index, key)?;
                entries[pos].as_ref().map(|(_, v)| v)
            }
        }
    }

    #[inline]
    pub fn get_mut(&mut self, key: &ArrayKey) -> Option<&mut Value> {
        match &mut self.storage {
            Storage::Packed(items) => match key {
                ArrayKey::Int(k) => usize::try_from(*k).ok().and_then(|i| items.get_mut(i)),
                ArrayKey::Bytes(_) => None,
            },
            Storage::Mixed { entries, index } => {
                let pos = Self::mixed_position(entries, index, key)?;
                entries[pos].as_mut().map(|(_, v)| v)
            }
        }
    }

    pub fn insert(&mut self, key: ArrayKey, val: Value) -> Option<Value> {
        if let Storage::Packed(items) = &mut self.storage {
            if let ArrayKey::Int(k) = key
                && let Ok(idx) = usize::try_from(k)
            {
                if idx < items.len() {
                    return Some(std::mem::replace(&mut items[idx], val));
                }
                if idx == items.len() {
                    items.push_back(val);
                    self.len += 1;
                    if k >= self.next_int_key {
                        self.next_int_key = k.saturating_add(1);
                    }
                    return None;
                }
            }
            self.promote_to_mixed();
        }
        if let ArrayKey::Int(k) = key
            && k >= self.next_int_key
        {
            self.next_int_key = k.saturating_add(1);
        }
        let Storage::Mixed { entries, index } = &mut self.storage else {
            unreachable!("promoted to mixed");
        };
        if let Some(pos) = Self::mixed_position(entries, index, &key) {
            let slot = entries[pos].as_mut().expect("live indexed slot");
            return Some(std::mem::replace(&mut slot.1, val));
        }
        let pos = entries.len();
        if matches!(index, KeyIndex::Scan) && pos >= SCAN_LIMIT {
            let live = entries.iter().enumerate();
            *index = KeyIndex::Hash(
                live.filter_map(|(i, e)| e.as_ref().map(|(k, _)| (k.clone(), i)))
                    .collect(),
            );
        }
        if let KeyIndex::Hash(map) = index {
            map.insert(key.clone(), pos);
        }
        entries.push(Some((key, val)));
        self.len += 1;
        None
    }

    /// Remove the last element. Its key is free for `push` again.
    pub fn pop(&mut self) -> Option<Value> {
        match &mut self.storage {
            Storage::Packed(items) => {
                let val = items.pop_back()?;
                self.len -= 1;
                let k = self.len as i64;
                if k.checked_add(1) == Some(self.next_int_key) {
                    self.next_int_key = k;
                }
                Some(val)
            }
            Storage::Mixed { entries, index } => {
                while matches!(entries.last(), Some(None)) {
                    entries.pop();
                }
                let (key, val) = entries.pop()??;
                if let KeyIndex::Hash(map) = index {
                    map.remove(&key);
                }
                self.len -= 1;
                if let ArrayKey::Int(k) = key
                    && k.checked_add(1) == Some(self.next_int_key)
                {
                    self.next_int_key = k;
                }
                Some(val)
            }
        }
    }

    fn renumber_and_reindex_mixed(&mut self, empty_next: i64) {
        let Storage::Mixed { entries, index } = &mut self.storage else {
            return;
        };
        let mut next = 0i64;
        let mut list = true;
        for (i, e) in entries.iter_mut().enumerate() {
            if let Some((k, _)) = e {
                if matches!(k, ArrayKey::Int(_)) {
                    *k = ArrayKey::Int(next);
                    if next as usize != i {
                        list = false;
                    }
                    next += 1;
                } else {
                    list = false;
                }
            }
        }
        self.next_int_key = if next == 0 { empty_next } else { next };
        if list {
            let packed: VecDeque<Value> = entries.drain(..).flatten().map(|(_, v)| v).collect();
            self.len = packed.len();
            self.storage = Storage::Packed(packed);
        } else if entries.len() <= SCAN_LIMIT {
            *index = KeyIndex::Scan;
        } else {
            *index = KeyIndex::Hash(
                entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.as_ref().map(|(k, _)| (k.clone(), i)))
                    .collect(),
            );
        }
    }

    /// Remove and return the first live element, renumbering integer keys from 0 and resetting the
    /// internal cursor. Returns `None` without modifying the array when empty.
    pub fn shift(&mut self) -> Option<Value> {
        if self.len == 0 {
            return None;
        }
        match &mut self.storage {
            Storage::Packed(items) => {
                let val = items.pop_front()?;
                self.len -= 1;
                self.cursor = 0;
                self.next_int_key = self.len as i64;
                Some(val)
            }
            Storage::Mixed { entries, .. } => {
                let at = entries.iter().position(Option::is_some)?;
                let (_, val) = entries[at].take()?;
                self.len -= 1;
                self.cursor = 0;
                entries.retain(Option::is_some);
                self.renumber_and_reindex_mixed(0);
                Some(val)
            }
        }
    }

    /// Prepend `prefix` values in place, renumbering integer keys from 0 and resetting the cursor.
    pub fn unshift(&mut self, prefix: Vec<Value>) {
        self.cursor = 0;
        match &mut self.storage {
            Storage::Packed(items) => {
                for v in prefix.into_iter().rev() {
                    items.push_front(v);
                }
                self.len = items.len();
                self.next_int_key = if self.len == 0 {
                    i64::MIN
                } else {
                    self.len as i64
                };
            }
            Storage::Mixed { entries, .. } => {
                if self.len != entries.len() {
                    entries.retain(Option::is_some);
                }
                if !prefix.is_empty() {
                    entries.splice(
                        0..0,
                        prefix.into_iter().map(|v| Some((ArrayKey::Int(0), v))),
                    );
                    self.len = entries.len();
                }
                self.renumber_and_reindex_mixed(i64::MIN);
            }
        }
    }

    /// Replace live entries in `start..end` with `replacement` in place, renumbering integer keys
    /// from 0 and resetting the cursor. Returns the removed `(key, value)` pairs in order.
    pub fn splice_in_place(
        &mut self,
        start: usize,
        end: usize,
        replacement: Vec<Value>,
    ) -> Vec<(ArrayKey, Value)> {
        self.cursor = 0;
        match &mut self.storage {
            Storage::Packed(items) => {
                if start == 0 && replacement.is_empty() {
                    let mut removed = Vec::with_capacity(end);
                    for i in 0..end {
                        if let Some(v) = items.pop_front() {
                            removed.push((ArrayKey::Int(i as i64), v));
                        }
                    }
                    self.len = items.len();
                    self.next_int_key = if self.len == 0 {
                        i64::MIN
                    } else {
                        self.len as i64
                    };
                    return removed;
                }
                let tail_len = items.len() - end;
                let mut next = VecDeque::with_capacity(start + replacement.len() + tail_len);
                for _ in 0..start {
                    next.push_back(items.pop_front().expect("prefix"));
                }
                let mut removed = Vec::with_capacity(end - start);
                for i in start..end {
                    removed.push((ArrayKey::Int(i as i64), items.pop_front().expect("removed")));
                }
                next.extend(replacement);
                next.append(items);
                *items = next;
                self.len = items.len();
                self.next_int_key = if self.len == 0 {
                    i64::MIN
                } else {
                    self.len as i64
                };
                removed
            }
            Storage::Mixed { entries, .. } => {
                if self.len != entries.len() {
                    entries.retain(Option::is_some);
                }
                let removed: Vec<(ArrayKey, Value)> = entries
                    .splice(
                        start..end,
                        replacement.into_iter().map(|v| Some((ArrayKey::Int(0), v))),
                    )
                    .flatten()
                    .collect();
                self.len = entries.len();
                self.renumber_and_reindex_mixed(i64::MIN);
                removed
            }
        }
    }

    /// Element the internal pointer is at.
    pub fn current(&self) -> Option<(ArrayKey, &Value)> {
        let pos = self.next_live(self.cursor)?;
        self.entry_at(pos)
    }

    /// Move the internal pointer to the next element.
    pub fn advance(&mut self) {
        self.cursor = self
            .next_live(self.cursor)
            .map_or_else(|| self.slot_len(), |at| at + 1);
    }

    /// Move the internal pointer to the previous element, or past the end if there is none.
    pub fn step_back(&mut self) {
        let before = self.next_live(self.cursor).unwrap_or(0);
        self.cursor = match &self.storage {
            Storage::Packed(items) => {
                if before > 0 {
                    before - 1
                } else {
                    items.len()
                }
            }
            Storage::Mixed { entries, .. } => entries[..before]
                .iter()
                .rposition(Option::is_some)
                .unwrap_or(entries.len()),
        };
    }

    pub fn rewind(&mut self) {
        self.cursor = 0;
    }

    /// Move the internal pointer to the last element.
    pub fn wind(&mut self) {
        self.cursor = match &self.storage {
            Storage::Packed(items) => items.len().saturating_sub(1),
            Storage::Mixed { entries, .. } => {
                entries.iter().rposition(Option::is_some).unwrap_or(0)
            }
        };
    }

    /// Whether `push` has a key left to use.
    pub fn can_push(&self) -> bool {
        self.next_int_key != i64::MAX || self.get(&ArrayKey::Int(i64::MAX)).is_none()
    }

    pub fn push(&mut self, val: Value) -> ArrayKey {
        let next = match self.next_int_key {
            i64::MIN => 0,
            n => n,
        };
        if let Storage::Packed(items) = &mut self.storage
            && usize::try_from(next) == Ok(items.len())
        {
            items.push_back(val);
            self.len += 1;
            self.next_int_key = next.saturating_add(1);
            return ArrayKey::Int(next);
        }
        let key = ArrayKey::Int(next);
        self.insert(key.clone(), val);
        key
    }

    pub fn remove(&mut self, key: &ArrayKey) -> Option<Value> {
        if let Storage::Packed(items) = &self.storage {
            match key {
                ArrayKey::Int(k) if usize::try_from(*k).is_ok_and(|i| i < items.len()) => {
                    self.promote_to_mixed();
                }
                _ => return None,
            }
        }
        let Storage::Mixed { entries, index } = &mut self.storage else {
            unreachable!("promoted to mixed");
        };
        let pos = Self::mixed_position(entries, index, key)?;
        if let KeyIndex::Hash(map) = index {
            map.remove(key);
        }
        let (_, old) = entries[pos].take().expect("live indexed slot");
        self.len -= 1;
        Some(old)
    }

    fn into_values(self, out: &mut Vec<Value>, handles_only: bool) {
        match self.storage {
            Storage::Packed(items) => {
                if handles_only {
                    out.extend(items.into_iter().filter(Value::is_heap_handle));
                } else {
                    out.extend(items);
                }
            }
            Storage::Mixed { entries, .. } => {
                let iter = entries.into_iter().flatten().map(|(_, v)| v);
                if handles_only {
                    out.extend(iter.filter(Value::is_heap_handle));
                } else {
                    out.extend(iter);
                }
            }
        }
    }
}

/// Closure object capturing environment bindings (by value or `Value::Ref`), the bound `$this`,
/// the class scope it was created in, and its private `static $var` cells.
#[derive(Debug, Clone)]
pub struct ClosureObject {
    pub func_ref: FuncRef,
    pub captures: Vec<Value>,
    pub bound_this: Option<ObjectId>,
    pub called_class: Option<PhpStr>,
    pub declaring_class: Option<PhpStr>,
    pub statics: Vec<RefId>,
    /// Set for `strlen(...)` and other callables that are not user functions; `func_ref` is then
    /// meaningless.
    pub native: Option<NativeCallable>,
}

/// Target of a closure without a function of its own.
#[derive(Debug, Clone)]
pub enum NativeCallable {
    Function(Vec<u8>),
    /// Method name to pass to `__call()` or `__callStatic()`.
    Magic(Vec<u8>),
}

/// Resolved runtime attribute metadata.
#[derive(Debug, Clone)]
pub struct RuntimeAttribute {
    pub name: Vec<u8>,
    /// `(name of a named argument, constant)`, evaluated when asked for.
    pub args: Vec<(Option<Vec<u8>>, UnitId, ConstId)>,
}

/// Resolved runtime class property metadata.
#[derive(Debug, Clone)]
pub struct RuntimePropDef {
    pub name: Vec<u8>,
    /// Name the property is stored under in an object. Private properties of an ancestor get one
    /// of their own, as subclasses can have a property of the same name.
    pub key: Vec<u8>,
    pub owner_class: PhpStr,
    pub owner_class_id: ClassId,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_readonly: bool,
    pub type_hint: Option<TypeHint>,
    pub set_visibility: Option<Visibility>,
    /// With a `thunk`, a reference cell that is undefined until the thunk has run.
    pub default_value: Value,
    pub thunk: Option<FuncRef>,
    pub attributes: Vec<RuntimeAttribute>,
}

/// Resolved runtime method entry.
#[derive(Debug, Clone)]
pub struct RuntimeMethodDef {
    pub name: Vec<u8>,
    pub owner_class: PhpStr,
    pub owner_class_id: ClassId,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    pub func_ref: FuncRef,
    pub attributes: Vec<RuntimeAttribute>,
}

/// Resolved runtime class constant (or enum case singleton).
#[derive(Debug, Clone)]
pub struct ClassConstant {
    pub visibility: Visibility,
    pub owner_class: Vec<u8>,
    /// With a `thunk`, a reference cell that is undefined until the thunk has run.
    pub value: Value,
    pub thunk: Option<FuncRef>,
}

/// Shared instance-property layout attached to a [`ClassDef`] and every instance of that class.
#[derive(Debug)]
pub struct PropLayout {
    /// Declared instance properties (`!p.is_static`), in declaration order.
    pub props: Vec<Rc<RuntimePropDef>>,
    /// Prebuilt default slots used directly when [`Self::all_scalar_defaults`] is true.
    pub default_slots: Vec<Option<Value>>,
    /// True when no instance property default holds a heap handle or lazy thunk.
    pub all_scalar_defaults: bool,
    /// Mangled storage key (`p.key`) -> slot index.
    pub by_key: NameMap<Vec<u8>, usize>,
    /// Unmangled name -> slot index for plain (non-`\0`-prefixed) declared properties.
    pub plain_by_name: NameMap<Vec<u8>, usize>,
    /// Slot indices of ancestor-private properties (`p.key` starts with `\0`).
    pub ancestor_privates: Vec<usize>,
}

impl PropLayout {
    pub fn build(properties: &[Rc<RuntimePropDef>]) -> Self {
        let mut props = Vec::new();
        let mut default_slots = Vec::new();
        let mut all_scalar_defaults = true;
        let mut by_key = NameMap::default();
        let mut plain_by_name = NameMap::default();
        let mut ancestor_privates = Vec::new();
        for p in properties.iter().filter(|p| !p.is_static) {
            let slot = props.len();
            if p.thunk.is_some() || p.default_value.is_heap_handle() {
                all_scalar_defaults = false;
            }
            default_slots.push(if p.thunk.is_none() && !p.default_value.is_heap_handle() {
                Some(p.default_value.clone())
            } else {
                None
            });
            by_key.insert(p.key.clone(), slot);
            if p.key.first() == Some(&0) {
                ancestor_privates.push(slot);
            } else {
                plain_by_name.insert(p.name.clone(), slot);
            }
            props.push(Rc::clone(p));
        }
        Self {
            props,
            default_slots,
            all_scalar_defaults,
            by_key,
            plain_by_name,
            ancestor_privates,
        }
    }
}

/// Resolved runtime class / interface / trait / enum definition.
#[derive(Debug, Clone)]
pub struct ClassDef {
    pub id: ClassId,
    pub name: PhpStr,
    pub kind: ClassKind,
    pub is_readonly: bool,
    /// Some property default is an expression evaluated on first use.
    pub has_thunks: bool,
    /// Implements `Throwable`.
    pub is_throwable: bool,
    pub parent: Option<Vec<u8>>,
    pub interfaces: Vec<Vec<u8>>,
    /// Precomputed `ClassId` set of self, all parents, and all loaded interfaces.
    pub ancestor_ids: Vec<ClassId>,
    /// Precomputed sorted normalized lowercase ancestor/interface/implicit names.
    pub ancestor_keys: Vec<String>,
    /// Bitmask of implicit interfaces (`1`: Stringable, `2`: UnitEnum, `4`: BackedEnum).
    pub implicit_mask: u8,
    /// Non-zero when this `ClassDef` itself is one of those implicit interfaces.
    pub implicit_self: u8,
    pub layout: Rc<PropLayout>,
    pub properties: Vec<Rc<RuntimePropDef>>,
    /// Static property name -> shared cell. Subclasses that do not redeclare a static property
    /// alias the *same* cell as their parent; every `ClassDef` owns one count on each cell.
    pub static_props: NameMap<Vec<u8>, RefId>,
    pub constants: NameMap<Vec<u8>, ClassConstant>,
    /// Lowercase method name -> resolved method entry.
    pub methods: NameMap<Vec<u8>, Rc<RuntimeMethodDef>>,
    pub attributes: Vec<RuntimeAttribute>,
    pub enum_backing: Option<TypeHint>,
    /// Ordered enum cases: `(case_name, optional_backing_value, singleton_object_id)`.
    pub enum_cases: Vec<(Vec<u8>, Option<Value>, ObjectId)>,
}

/// Lazily allocated undeclared/dynamic property store for an [`ObjectInstance`].
#[derive(Debug, Clone, Default)]
pub struct DynamicProps {
    pub order: Vec<Vec<u8>>,
    pub map: PropMap,
}

/// Live PHP object instance stored on the heap.
#[derive(Debug, Clone)]
pub struct ObjectInstance {
    pub class_id: ClassId,
    pub class_name: PhpStr,
    pub layout: Option<Rc<PropLayout>>,
    /// Declared instance property slots in declaration order.
    /// - `Some(v)` (`v != Undefined`): initialized property.
    /// - `Some(Value::Undefined)`: declared typed property, uninitialized (does NOT invoke `__get`).
    /// - `None`: declared property that was `unset()` (invokes `__get` if defined).
    pub slots: Vec<Option<Value>>,
    /// Undeclared/dynamic properties (allocated only when needed).
    pub dynamic: Option<Box<DynamicProps>>,
    pub destroyed: bool,
}

impl ObjectInstance {
    /// Create an object without a declared property layout (e.g. `stdClass`, native objects).
    pub fn dynamic_only(class_name: impl Into<PhpStr>) -> Self {
        Self {
            class_id: ClassId::NONE,
            class_name: class_name.into(),
            layout: None,
            slots: Vec::new(),
            dynamic: None,
            destroyed: false,
        }
    }

    /// Create an object with initial dynamic properties (used by `stdClass`, casts, enums, PDO).
    pub fn with_dynamic_props(
        class_name: impl Into<PhpStr>,
        order: Vec<Vec<u8>>,
        map: PropMap,
    ) -> Self {
        let dynamic = if map.is_empty() {
            None
        } else {
            Some(Box::new(DynamicProps { order, map }))
        };
        Self {
            class_id: ClassId::NONE,
            class_name: class_name.into(),
            layout: None,
            slots: Vec::new(),
            dynamic,
            destroyed: false,
        }
    }

    #[inline]
    pub fn slot(&self, idx: usize) -> Option<&Value> {
        self.slots.get(idx).and_then(Option::as_ref)
    }

    #[inline]
    pub fn set_slot(&mut self, idx: usize, val: Value) -> Option<Value> {
        self.slots[idx].replace(val)
    }

    #[inline]
    pub fn take_slot(&mut self, idx: usize) -> Option<Value> {
        self.slots[idx].take()
    }

    #[inline]
    pub fn get_prop(&self, key: &[u8]) -> Option<&Value> {
        if let Some(layout) = &self.layout
            && let Some(&idx) = layout.by_key.get(key)
        {
            return self.slots[idx].as_ref();
        }
        self.dynamic.as_ref().and_then(|d| d.map.get(key))
    }

    #[inline]
    pub fn get_prop_mut(&mut self, key: &[u8]) -> Option<&mut Value> {
        if let Some(layout) = &self.layout
            && let Some(&idx) = layout.by_key.get(key)
        {
            return self.slots[idx].as_mut();
        }
        self.dynamic.as_mut().and_then(|d| d.map.get_mut(key))
    }

    #[inline]
    pub fn contains_prop(&self, key: &[u8]) -> bool {
        self.get_prop(key).is_some()
    }

    pub fn set_prop(&mut self, key: Vec<u8>, val: Value) -> Option<Value> {
        if let Some(layout) = &self.layout
            && let Some(&idx) = layout.by_key.get(&key)
        {
            return self.slots[idx].replace(val);
        }
        let d = self
            .dynamic
            .get_or_insert_with(|| Box::new(DynamicProps::default()));
        let old = d.map.insert(key.clone(), val);
        let complete = d.order.len() + 1 == d.map.len();
        if old.is_none() && (complete || !d.order.contains(&key)) {
            d.order.push(key);
        }
        old
    }

    pub fn remove_prop(&mut self, key: &[u8]) -> Option<Value> {
        if let Some(layout) = &self.layout
            && let Some(&idx) = layout.by_key.get(key)
        {
            return self.slots[idx].take();
        }
        let d = self.dynamic.as_mut()?;
        let old = d.map.remove(key);
        if old.is_some() {
            d.order.retain(|k| k.as_slice() != key);
        }
        old
    }

    /// Number of currently present properties (including uninitialized typed properties,
    /// excluding `unset()` properties).
    pub fn prop_len(&self) -> usize {
        let declared = self.slots.iter().filter(|s| s.is_some()).count();
        let dyn_len = self.dynamic.as_ref().map_or(0, |d| d.map.len());
        declared + dyn_len
    }

    /// Iterate present `(storage_key, &Value)` pairs in declaration-then-insertion order.
    pub fn iter_props(&self) -> impl Iterator<Item = (&[u8], &Value)> + '_ {
        let declared = self.layout.iter().flat_map(move |layout| {
            layout
                .props
                .iter()
                .zip(self.slots.iter())
                .filter_map(|(p, slot)| slot.as_ref().map(|v| (p.key.as_slice(), v)))
        });
        let dynamic = self.dynamic.iter().flat_map(|d| {
            d.order
                .iter()
                .filter_map(|k| d.map.get(k).map(|v| (k.as_slice(), v)))
        });
        declared.chain(dynamic)
    }

    /// Snapshot of all present property storage keys in declaration-then-insertion order.
    pub fn prop_keys(&self) -> Vec<Vec<u8>> {
        self.iter_props().map(|(k, _)| k.to_vec()).collect()
    }

    /// Iterate present `&Value`s (declared slots then dynamic properties).
    pub fn iter_prop_values(&self) -> impl Iterator<Item = &Value> + '_ {
        let declared = self.slots.iter().filter_map(Option::as_ref);
        let dynamic = self.dynamic.iter().flat_map(|d| d.map.values());
        declared.chain(dynamic)
    }

    /// Mutably visit every present property value (used by `clone`).
    pub fn for_each_prop_value_mut(&mut self, mut f: impl FnMut(&mut Value)) {
        for v in self.slots.iter_mut().flatten() {
            f(v);
        }
        if let Some(d) = &mut self.dynamic {
            for v in d.map.values_mut() {
                f(v);
            }
        }
    }

    /// Consume the object and return all present property values (used when unwinding `json_decode`).
    pub fn into_prop_values(self) -> Vec<Value> {
        let mut out: Vec<Value> = self.slots.into_iter().flatten().collect();
        if let Some(d) = self.dynamic {
            out.extend(d.map.into_values());
        }
        out
    }
}

/// Suspended PHP generator state stored on the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorStatus {
    Created,
    Suspended,
    Running,
    Closed,
}

/// Active `foreach` iteration state of a call frame (or suspended generator).
///
/// Every variant owns one count on the handle it stores.
#[derive(Debug)]
pub enum ForeachTarget {
    /// By-value iteration over an immutable snapshot of the array.
    Array {
        array_id: ArrayId,
        pos: usize,
    },
    /// By-reference iteration: follows the variable's reference cell so writes made to the
    /// iterated variable inside the loop body are observed and never lost.
    RefArray {
        ref_id: RefId,
        pos: usize,
    },
    Generator {
        gen_id: GeneratorId,
        started: bool,
    },
    UserIterator {
        oid: ObjectId,
        started: bool,
    },
}

impl ForeachTarget {
    /// The owned heap handle, as a `Value` suitable for releasing or GC root marking.
    pub fn handle(&self) -> Value {
        match self {
            Self::Array { array_id, .. } => Value::Array(*array_id),
            Self::RefArray { ref_id, .. } => Value::Ref(*ref_id),
            Self::Generator { gen_id, .. } => Value::Generator(*gen_id),
            Self::UserIterator { oid, .. } => Value::Object(*oid),
        }
    }
}

/// What to do once the currently executing `finally` block completes.
#[derive(Debug)]
pub enum PendingAction {
    /// `finally` was entered by normal control flow: just fall through.
    Continue,
    Return(Value),
    Throw(Value),
    /// `break` / `continue` leaving the protected region.
    Jump {
        target: u32,
        foreach_depth: u32,
    },
    GeneratorClose,
}

impl PendingAction {
    /// The owned heap handle, if any.
    pub fn handle(&self) -> Option<Value> {
        match self {
            Self::Return(v) | Self::Throw(v) => Some(v.clone()),
            Self::Continue | Self::Jump { .. } | Self::GeneratorClose => None,
        }
    }
}

/// Host resource owned by a PHP object; reported back to the VM when the object is freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHandle {
    PdoConnection(i64),
    PdoStatement(i64),
}

#[derive(Debug)]
pub struct GeneratorObject {
    pub func_ref: FuncRef,
    pub regs: Vec<Value>,
    pub pc: usize,
    pub status: GeneratorStatus,
    pub current_key: Value,
    pub current_val: Value,
    pub return_val: Value,
    pub next_int_key: i64,
    pub yield_dst: Option<crate::bytecode::Reg>,
    /// Frame state preserved across `yield` / resume.
    pub foreach_stack: Vec<ForeachTarget>,
    pub finally_stack: Vec<PendingAction>,
    pub called_class: Option<PhpStr>,
    pub declaring_class: Option<PhpStr>,
    pub closure_statics: Vec<RefId>,
    /// Number of `@` operators open inside the generator body at the suspension point.
    pub suppress_extra: u32,
}

impl GeneratorObject {
    pub fn new(func_ref: FuncRef, regs: Vec<Value>) -> Self {
        Self {
            func_ref,
            regs,
            pc: 0,
            status: GeneratorStatus::Created,
            current_key: Value::Null,
            current_val: Value::Null,
            return_val: Value::Null,
            next_int_key: 0,
            yield_dst: None,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
            called_class: None,
            declaring_class: None,
            closure_statics: Vec::new(),
            suppress_extra: 0,
        }
    }

    /// Append every owned heap handle to `out`.
    fn collect_children(&self, out: &mut Vec<Value>) {
        out.extend(self.regs.iter().filter(|v| v.is_heap_handle()).cloned());
        out.push(self.current_key.clone());
        out.push(self.current_val.clone());
        out.push(self.return_val.clone());
        out.extend(self.foreach_stack.iter().map(ForeachTarget::handle));
        out.extend(self.finally_stack.iter().filter_map(PendingAction::handle));
        out.extend(self.closure_statics.iter().map(|r| Value::Ref(*r)));
    }
}

impl ClosureObject {
    /// Append every owned heap handle to `out`.
    fn collect_children(&self, out: &mut Vec<Value>) {
        out.extend(self.captures.iter().cloned());
        out.extend(self.bound_this.map(Value::Object));
        out.extend(self.statics.iter().map(|r| Value::Ref(*r)));
    }
}

impl ObjectInstance {
    /// Append every owned property handle to `out` in declaration order.
    fn collect_children(&self, out: &mut Vec<Value>) {
        for slot in &self.slots {
            if let Some(v) = slot
                && v.is_heap_handle()
            {
                out.push(v.clone());
            }
        }
        if let Some(d) = &self.dynamic {
            if d.order.len() != d.map.len() {
                out.extend(d.map.values().filter(|v| v.is_heap_handle()).cloned());
                return;
            }
            for name in &d.order {
                if let Some(v) = d.map.get(name)
                    && v.is_heap_handle()
                {
                    out.push(v.clone());
                }
            }
        }
    }
}

/// `WeakReference` targeting an `ObjectId` without keeping it alive.
#[derive(Debug, Clone, Copy)]
pub struct WeakRefObject {
    pub target: Option<ObjectId>,
}

#[derive(Debug, Clone)]
struct Slot<T> {
    generation: u32,
    refcount: usize,
    /// PHP object handle (`#n` in dumps, `spl_object_id()`); 0 for values that are not objects.
    handle: u32,
    value: Option<T>,
}

/// Events triggered when releasing handles hits refcount 0 (e.g. deterministic `__destruct`
/// or generator `finally` teardown). Returned to the VM so destructors run safely without
/// overlapping Rust borrows!
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizeEvent {
    DestroyObject(ObjectId),
    CloseGenerator(GeneratorId),
}

/// Arena-backed generational heap with explicit reference counting, CoW array separation,
/// deterministic finalization hooks, weak references, and mark-and-sweep cycle collection.
#[derive(Debug, Default)]
pub struct Heap {
    arrays: Vec<Slot<PhpArray>>,
    free_arrays: Vec<u32>,
    refs: Vec<Slot<Value>>,
    free_refs: Vec<u32>,
    closures: Vec<Slot<ClosureObject>>,
    free_closures: Vec<u32>,
    objects: Vec<Slot<ObjectInstance>>,
    free_objects: Vec<u32>,
    generators: Vec<Slot<GeneratorObject>>,
    free_generators: Vec<u32>,
    weak_refs: Vec<Slot<WeakRefObject>>,
    free_weak_refs: Vec<u32>,
    pending_finalizers: Vec<FinalizeEvent>,
    native_handles: HashMap<ObjectId, NativeHandle>,
    released_natives: Vec<NativeHandle>,
    large_copy: bool,
    last_handle: u32,
    free_handles: Vec<u32>,
    /// Nesting of the running recursive comparison, and whether one went too deep.
    compare_depth: Cell<u32>,
    compare_overflow: Cell<bool>,
    /// Elements compared since the last look at the clocks.
    compare_work: Cell<usize>,
}

/// Nested containers a comparison descends into before giving up, like PHP's recursion guard.
const MAX_COMPARE_DEPTH: u32 = 10_000;

/// Store `value` in a free slot (advancing its per-slot generation), or a new one starting at
/// generation 1, with a reference count of one. Slots that reach `u32::MAX` are retired instead
/// of pushed onto `free`, preventing generation wraparound.
fn place<T>(slots: &mut Vec<Slot<T>>, free: &mut Vec<u32>, handle: u32, value: T) -> (u32, u32) {
    match free.pop() {
        Some(index) => {
            let slot = &mut slots[index as usize];
            let generation = slot
                .generation
                .checked_add(1)
                .expect("retired before u32::MAX");
            *slot = Slot {
                generation,
                refcount: 1,
                handle,
                value: Some(value),
            };
            (index, generation)
        }
        None => {
            let index = u32::try_from(slots.len()).expect("heap arena index exceeds u32::MAX");
            slots.push(Slot {
                generation: 1,
                refcount: 1,
                handle,
                value: Some(value),
            });
            (index, 1)
        }
    }
}

#[inline]
fn recycle_slot(free: &mut Vec<u32>, index: u32, generation: u32) {
    if generation < u32::MAX {
        free.push(index);
    }
}

/// Slots of values that cannot be copied, of which none may be in use. Keeping the empty slots
/// keeps the indexes of the free list valid.
fn vacant<T>(slots: &[Slot<T>]) -> Option<Vec<Slot<T>>> {
    slots
        .iter()
        .map(|s| {
            s.value.is_none().then_some(Slot {
                generation: s.generation,
                refcount: s.refcount,
                handle: s.handle,
                value: None,
            })
        })
        .collect()
}

impl Heap {
    /// Independent copy with the same handles. `None` if something on the heap is tied to this
    /// one: a suspended generator, a database handle, or work that is still pending.
    pub(crate) fn duplicate(&self) -> Option<Self> {
        let idle = self.native_handles.is_empty()
            && self.released_natives.is_empty()
            && self.pending_finalizers.is_empty();
        if !idle {
            return None;
        }
        Some(Self {
            arrays: self.arrays.clone(),
            free_arrays: self.free_arrays.clone(),
            refs: self.refs.clone(),
            free_refs: self.free_refs.clone(),
            closures: self.closures.clone(),
            free_closures: self.free_closures.clone(),
            objects: self.objects.clone(),
            free_objects: self.free_objects.clone(),
            generators: vacant(&self.generators)?,
            free_generators: self.free_generators.clone(),
            weak_refs: self.weak_refs.clone(),
            free_weak_refs: self.free_weak_refs.clone(),
            pending_finalizers: Vec::new(),
            native_handles: HashMap::new(),
            released_natives: Vec::new(),
            large_copy: self.large_copy,
            last_handle: self.last_handle,
            free_handles: self.free_handles.clone(),
            compare_depth: Cell::new(0),
            compare_overflow: Cell::new(false),
            compare_work: Cell::new(0),
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Next object handle: the most recently freed one first, as in PHP.
    fn take_handle(&mut self) -> u32 {
        self.free_handles.pop().unwrap_or_else(|| {
            self.last_handle += 1;
            self.last_handle
        })
    }

    fn free_handle(&mut self, handle: u32) {
        if handle != 0 {
            self.free_handles.push(handle);
        }
    }

    /// PHP object handle of an object-like value (0 for everything else).
    pub fn object_handle(&self, val: &Value) -> u32 {
        match self.deref_value(val) {
            Value::Object(id) => self.objects[id.index as usize].handle,
            Value::Closure(id) => self.closures[id.index as usize].handle,
            Value::Generator(id) => self.generators[id.index as usize].handle,
            Value::WeakRef(id) => self.weak_refs[id.index as usize].handle,
            _ => 0,
        }
    }

    /// Compare up to `elements` elements one level deeper. `None` once the nesting is too deep to
    /// be finite, or the time is up: arrays that share their elements can take time exponential in
    /// their size.
    pub(crate) fn compare_nested<T>(&self, elements: usize, f: impl FnOnce() -> T) -> Option<T> {
        let depth = self.compare_depth.get();
        if depth >= MAX_COMPARE_DEPTH || !self.compare_goes_on(elements + 1) {
            self.compare_overflow.set(true);
            return None;
        }
        self.compare_depth.set(depth + 1);
        let out = f();
        self.compare_depth.set(depth);
        Some(out)
    }

    /// Count work of a comparison, in elements. False once the time is up.
    fn compare_goes_on(&self, elements: usize) -> bool {
        let work = self.compare_work.get().saturating_add(elements);
        if work < WORK_INTERVAL / 8 {
            self.compare_work.set(work);
        } else {
            self.compare_work.set(0);
            if time_is_up() {
                self.compare_overflow.set(true);
            }
        }
        !self.compare_overflow.get()
    }

    /// Whether there is time to compare two strings. Many references to a long one take little
    /// memory, but each comparison reads all of it.
    pub(crate) fn may_compare_text(&self, a: &[u8], b: &[u8]) -> bool {
        let shared = a.len().min(b.len());
        shared < 4096 || self.compare_goes_on(shared / 16)
    }

    /// Whether a comparison was cut short since the last call.
    pub(crate) fn take_compare_overflow(&self) -> bool {
        self.compare_overflow.get() && self.compare_overflow.replace(false)
    }

    /// Live values able to take part in a reference cycle, in O(1).
    pub fn cyclic_live(&self) -> usize {
        (self.objects.len() - self.free_objects.len())
            + (self.closures.len() - self.free_closures.len())
            + (self.generators.len() - self.free_generators.len())
            + (self.refs.len() - self.free_refs.len())
    }

    /// Whether a large array was copied since the last call (time for a memory check).
    pub fn take_large_copy(&mut self) -> bool {
        self.large_copy && std::mem::take(&mut self.large_copy)
    }

    pub fn live_arrays(&self) -> usize {
        self.arrays.iter().filter(|s| s.value.is_some()).count()
    }

    pub fn live_refs(&self) -> usize {
        self.refs.iter().filter(|s| s.value.is_some()).count()
    }

    pub fn live_objects(&self) -> usize {
        self.objects.iter().filter(|s| s.value.is_some()).count()
    }

    pub fn live_generators(&self) -> usize {
        self.generators.iter().filter(|s| s.value.is_some()).count()
    }

    pub fn drain_finalizers(&mut self) -> Vec<FinalizeEvent> {
        std::mem::take(&mut self.pending_finalizers)
    }

    pub fn has_pending_finalizers(&self) -> bool {
        !self.pending_finalizers.is_empty() || !self.released_natives.is_empty()
    }

    /// Put back events that were drained but not processed (a destructor threw), ahead of any
    /// event queued in the meantime.
    pub fn requeue_finalizers(&mut self, mut events: Vec<FinalizeEvent>) {
        events.append(&mut self.pending_finalizers);
        self.pending_finalizers = events;
    }

    // --- Host resources owned by objects ---

    pub fn attach_native(&mut self, id: ObjectId, handle: NativeHandle) {
        self.native_handles.insert(id, handle);
    }

    pub fn native_handle(&self, id: ObjectId) -> Option<NativeHandle> {
        self.native_handles.get(&id).copied()
    }

    pub fn drain_released_natives(&mut self) -> Vec<NativeHandle> {
        std::mem::take(&mut self.released_natives)
    }

    fn forget_native(&mut self, id: ObjectId) {
        if !self.native_handles.is_empty()
            && let Some(h) = self.native_handles.remove(&id)
        {
            self.released_natives.push(h);
        }
    }

    pub fn live_closures(&self) -> usize {
        self.closures.iter().filter(|s| s.value.is_some()).count()
    }

    // --- Arrays ---

    pub fn alloc_array(&mut self, array: PhpArray) -> ArrayId {
        let (index, generation) = place(&mut self.arrays, &mut self.free_arrays, 0, array);
        ArrayId { index, generation }
    }

    pub fn array(&self, id: ArrayId) -> &PhpArray {
        let slot = &self.arrays[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.value.as_ref().expect("live array handle")
    }

    pub fn array_mut(&mut self, id: ArrayId) -> &mut PhpArray {
        let slot = &mut self.arrays[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.value.as_mut().expect("live array handle")
    }

    pub fn array_refcount(&self, id: ArrayId) -> usize {
        let slot = &self.arrays[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.refcount
    }

    pub fn retain_array(&mut self, id: ArrayId) {
        let slot = &mut self.arrays[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.refcount += 1;
    }

    pub fn release_array(&mut self, id: ArrayId) {
        self.release_value(&Value::Array(id));
    }

    pub fn separate_array(&mut self, id: ArrayId) -> ArrayId {
        if self.array_refcount(id) == 1 {
            return id;
        }
        let mut cloned = self.array(id).clone();
        self.large_copy |= cloned.slot_len() >= 1024;
        let retain_one = |heap: &mut Self, v: &mut Value| {
            if let Value::Ref(rid) = *v
                && heap.refs[rid.index as usize].refcount <= 1
            {
                let inner = heap.ref_val(rid).clone();
                heap.retain_value(&inner);
                *v = inner;
                return;
            }
            heap.retain_value(v);
        };
        match &mut cloned.storage {
            Storage::Packed(items) => {
                for v in items.iter_mut() {
                    retain_one(self, v);
                }
            }
            Storage::Mixed { entries, .. } => {
                for (_, v) in entries.iter_mut().flatten() {
                    retain_one(self, v);
                }
            }
        }
        self.release_array(id);
        self.alloc_array(cloned)
    }

    // --- Reference cells (`&`) ---

    pub fn alloc_ref(&mut self, inner: Value) -> RefId {
        let (index, generation) = place(&mut self.refs, &mut self.free_refs, 0, inner);
        RefId { index, generation }
    }

    pub fn ref_val(&self, id: RefId) -> &Value {
        let slot = &self.refs[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.value.as_ref().expect("live ref handle")
    }

    pub fn ref_refcount(&self, id: RefId) -> usize {
        self.refs[id.index as usize].refcount
    }

    /// Take the value out of a cell, to be put back with `set_ref_val`.
    pub fn take_ref_val(&mut self, id: RefId) -> Value {
        let slot = &mut self.refs[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        std::mem::replace(
            slot.value.as_mut().expect("live ref handle"),
            Value::Undefined,
        )
    }

    pub fn set_ref_val(&mut self, id: RefId, new_val: Value) {
        let old = {
            let slot = &mut self.refs[id.index as usize];
            assert_eq!(slot.generation, id.generation, "stale heap handle");
            let cell = slot.value.as_mut().expect("live ref handle");
            std::mem::replace(cell, new_val)
        };
        self.release_value(&old);
    }

    pub fn retain_ref(&mut self, id: RefId) {
        let slot = &mut self.refs[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.refcount += 1;
    }

    pub fn release_ref(&mut self, id: RefId) {
        self.release_value(&Value::Ref(id));
    }

    // --- Closures ---

    pub fn alloc_closure(&mut self, closure: ClosureObject) -> ClosureId {
        let handle = self.take_handle();
        let (index, generation) =
            place(&mut self.closures, &mut self.free_closures, handle, closure);
        ClosureId { index, generation }
    }

    pub fn closure(&self, id: ClosureId) -> &ClosureObject {
        let slot = &self.closures[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.value.as_ref().expect("live closure handle")
    }

    pub fn retain_closure(&mut self, id: ClosureId) {
        let slot = &mut self.closures[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.refcount += 1;
    }

    pub fn release_closure(&mut self, id: ClosureId) {
        self.release_value(&Value::Closure(id));
    }

    // --- Objects ---

    pub fn alloc_object(&mut self, obj: ObjectInstance) -> ObjectId {
        let handle = self.take_handle();
        let (index, generation) = place(&mut self.objects, &mut self.free_objects, handle, obj);
        ObjectId { index, generation }
    }

    pub fn is_object_live(&self, id: ObjectId) -> bool {
        self.objects
            .get(id.index as usize)
            .is_some_and(|s| s.generation == id.generation && s.value.is_some())
    }

    pub fn object(&self, id: ObjectId) -> &ObjectInstance {
        let slot = &self.objects[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.value.as_ref().expect("live object handle")
    }

    pub fn object_mut(&mut self, id: ObjectId) -> &mut ObjectInstance {
        let slot = &mut self.objects[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.value.as_mut().expect("live object handle")
    }

    pub fn object_refcount(&self, id: ObjectId) -> usize {
        let slot = &self.objects[id.index as usize];
        if slot.generation != id.generation || slot.value.is_none() {
            return 0;
        }
        slot.refcount
    }

    pub fn retain_object(&mut self, id: ObjectId) {
        let slot = &mut self.objects[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.refcount += 1;
    }

    pub fn release_object(&mut self, id: ObjectId) {
        self.release_value(&Value::Object(id));
    }

    /// Live objects, oldest first as far as reused handles tell.
    pub(crate) fn objects_by_age(&self) -> Vec<ObjectId> {
        let mut ids: Vec<(u32, ObjectId)> = self
            .objects
            .iter()
            .enumerate()
            .filter(|(_, s)| s.value.is_some())
            .map(|(index, s)| {
                let generation = s.generation;
                (
                    s.handle,
                    ObjectId {
                        index: index as u32,
                        generation,
                    },
                )
            })
            .collect();
        ids.sort_unstable_by_key(|(handle, _)| *handle);
        ids.into_iter().map(|(_, id)| id).collect()
    }

    /// Mark an object so its `__destruct()` never runs (its constructor did not complete).
    pub fn suppress_destructor(&mut self, id: ObjectId) {
        if self.is_object_live(id) {
            self.object_mut(id).destroyed = true;
        }
    }

    /// Free object storage after `__destruct()` finishes (skipped if resurrected to refcount > 0!).
    pub fn free_object_storage(&mut self, id: ObjectId) {
        let mut work = Vec::new();
        self.free_object_into(id, &mut work);
        self.drain_release_worklist(work);
    }

    /// Keep an object whose last reference is gone alive while its `__destruct()` runs.
    pub(crate) fn hold_object(&mut self, id: ObjectId) {
        if self.is_object_live(id) {
            self.objects[id.index as usize].refcount += 1;
        }
    }

    /// Undo [`Heap::hold_object`] and free the object unless something else refers to it now.
    pub(crate) fn unhold_object(&mut self, id: ObjectId) {
        if self.is_object_live(id) {
            let slot = &mut self.objects[id.index as usize];
            slot.refcount = slot.refcount.saturating_sub(1);
            self.free_object_storage(id);
        }
    }

    fn free_object_into(&mut self, id: ObjectId, work: &mut Vec<Value>) {
        let slot = &mut self.objects[id.index as usize];
        if slot.generation != id.generation || slot.refcount > 0 {
            return;
        }
        let Some(obj) = slot.value.take() else {
            return;
        };
        let handle = slot.handle;
        let gen_now = slot.generation;
        recycle_slot(&mut self.free_objects, id.index, gen_now);
        self.free_handle(handle);
        // WeakReferences need no eager invalidation: `weak_ref_get` checks the target generation.
        self.forget_native(id);
        push_reversed(work, |out| obj.collect_children(out));
    }

    // --- Generators ---

    pub fn alloc_generator(&mut self, gen_obj: GeneratorObject) -> GeneratorId {
        let handle = self.take_handle();
        let (index, generation) = place(
            &mut self.generators,
            &mut self.free_generators,
            handle,
            gen_obj,
        );
        GeneratorId { index, generation }
    }

    pub fn is_generator_live(&self, id: GeneratorId) -> bool {
        self.generators
            .get(id.index as usize)
            .is_some_and(|s| s.generation == id.generation && s.value.is_some())
    }

    pub fn generator(&self, id: GeneratorId) -> &GeneratorObject {
        let slot = &self.generators[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.value.as_ref().expect("live generator handle")
    }

    pub fn generator_mut(&mut self, id: GeneratorId) -> &mut GeneratorObject {
        let slot = &mut self.generators[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.value.as_mut().expect("live generator handle")
    }

    pub fn retain_generator(&mut self, id: GeneratorId) {
        let slot = &mut self.generators[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.refcount += 1;
    }

    pub fn release_generator(&mut self, id: GeneratorId) {
        self.release_value(&Value::Generator(id));
    }

    pub fn free_generator_storage(&mut self, id: GeneratorId) {
        let mut work = Vec::new();
        self.free_generator_into(id, &mut work);
        self.drain_release_worklist(work);
    }

    fn free_generator_into(&mut self, id: GeneratorId, work: &mut Vec<Value>) {
        let slot = &mut self.generators[id.index as usize];
        if slot.generation != id.generation || slot.refcount > 0 {
            return;
        }
        let Some(g) = slot.value.take() else {
            return;
        };
        let handle = slot.handle;
        let gen_now = slot.generation;
        recycle_slot(&mut self.free_generators, id.index, gen_now);
        self.free_handle(handle);
        push_reversed(work, |out| g.collect_children(out));
    }

    // --- WeakReferences ---

    pub fn alloc_weak_ref(&mut self, target: ObjectId) -> WeakRefId {
        let wr = WeakRefObject {
            target: if self.is_object_live(target) {
                Some(target)
            } else {
                None
            },
        };
        let handle = self.take_handle();
        let (index, generation) = place(&mut self.weak_refs, &mut self.free_weak_refs, handle, wr);
        WeakRefId { index, generation }
    }

    pub fn weak_ref_get(&self, id: WeakRefId) -> Option<ObjectId> {
        let slot = &self.weak_refs[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        let target = slot.value.as_ref()?.target?;
        if self.is_object_live(target) {
            Some(target)
        } else {
            None
        }
    }

    pub fn retain_weak_ref(&mut self, id: WeakRefId) {
        let slot = &mut self.weak_refs[id.index as usize];
        assert_eq!(slot.generation, id.generation, "stale heap handle");
        slot.refcount += 1;
    }

    pub fn release_weak_ref(&mut self, id: WeakRefId) {
        self.release_value(&Value::WeakRef(id));
    }

    // --- Value helpers ---

    pub fn retain_value(&mut self, val: &Value) {
        match val {
            Value::Array(id) => self.retain_array(*id),
            Value::Ref(id) => self.retain_ref(*id),
            Value::Closure(id) => self.retain_closure(*id),
            Value::Object(id) => self.retain_object(*id),
            Value::Generator(id) => self.retain_generator(*id),
            Value::WeakRef(id) => self.retain_weak_ref(*id),
            _ => {}
        }
    }

    /// Drop one count on `val`, freeing everything that becomes unreachable.
    ///
    /// Children are released through an explicit worklist, so arbitrarily deep structures
    /// (nested arrays, linked closures, ...) never recurse on the Rust stack.
    pub fn release_value(&mut self, val: &Value) {
        if !val.is_heap_handle() {
            return;
        }
        let mut work = Vec::new();
        self.release_one(val, &mut work);
        self.drain_release_worklist(work);
    }

    fn drain_release_worklist(&mut self, mut work: Vec<Value>) {
        while let Some(v) = work.pop() {
            self.release_one(&v, &mut work);
        }
    }

    /// Decrement a single handle; if it dies, move its children onto `work`.
    fn release_one(&mut self, val: &Value, work: &mut Vec<Value>) {
        match val {
            Value::Array(id) => {
                if let Some(arr) = drop_count(
                    &mut self.arrays,
                    &mut self.free_arrays,
                    id.index,
                    id.generation,
                ) {
                    push_reversed(work, |out| arr.into_values(out, true));
                }
            }
            Value::Ref(id) => {
                if let Some(v) =
                    drop_count(&mut self.refs, &mut self.free_refs, id.index, id.generation)
                {
                    work.push(v);
                }
            }
            Value::Closure(id) => {
                if let Some(c) = drop_count(
                    &mut self.closures,
                    &mut self.free_closures,
                    id.index,
                    id.generation,
                ) {
                    self.free_handle(self.closures[id.index as usize].handle);
                    push_reversed(work, |out| c.collect_children(out));
                }
            }
            Value::WeakRef(id) => {
                let freed = drop_count(
                    &mut self.weak_refs,
                    &mut self.free_weak_refs,
                    id.index,
                    id.generation,
                );
                if freed.is_some() {
                    self.free_handle(self.weak_refs[id.index as usize].handle);
                }
            }
            Value::Object(id) => {
                let slot = &mut self.objects[id.index as usize];
                if slot.generation != id.generation || slot.refcount == 0 {
                    return;
                }
                let Some(obj) = slot.value.as_mut() else {
                    return;
                };
                slot.refcount -= 1;
                if slot.refcount > 0 {
                    return;
                }
                if obj.destroyed {
                    self.free_object_into(*id, work);
                } else {
                    // Defer to the VM, which runs `__destruct()` and then frees the storage.
                    obj.destroyed = true;
                    self.pending_finalizers
                        .push(FinalizeEvent::DestroyObject(*id));
                }
            }
            Value::Generator(id) => {
                let slot = &mut self.generators[id.index as usize];
                if slot.generation != id.generation || slot.refcount == 0 {
                    return;
                }
                let Some(g) = slot.value.as_ref() else {
                    return;
                };
                slot.refcount -= 1;
                if slot.refcount > 0 {
                    return;
                }
                if g.status == GeneratorStatus::Suspended {
                    self.pending_finalizers
                        .push(FinalizeEvent::CloseGenerator(*id));
                } else {
                    self.free_generator_into(*id, work);
                }
            }
            _ => {}
        }
    }

    pub fn deref_value<'a>(&'a self, val: &'a Value) -> &'a Value {
        match val {
            Value::Ref(id) => self.ref_val(*id),
            other => other,
        }
    }

    pub fn clone_deref(&mut self, val: &Value) -> Value {
        let inner = self.deref_value(val).clone();
        self.retain_value(&inner);
        inner
    }

    /// Root-traced mark-and-sweep cycle collector.
    ///
    /// Finds all unreachable cyclic objects/arrays/refs/closures/generators from the provided
    /// VM roots, returns unreachable `ObjectId`s (for destructor execution) and reclaims all
    /// unreachable cyclic storage, returning the count of collected cyclic nodes.
    ///
    /// With `keep_external`, handles whose reference count exceeds the references found in the
    /// heap and in `roots` are treated as owned by native code and kept alive.
    pub fn find_unreachable_cycles(&self, roots: &[Value], keep_external: bool) -> CycleGarbage {
        let mut mark_arr: HashSet<u32> = HashSet::new();
        let mut mark_ref: HashSet<u32> = HashSet::new();
        let mut mark_cls: HashSet<u32> = HashSet::new();
        let mut mark_obj: HashSet<u32> = HashSet::new();
        let mut mark_gen: HashSet<u32> = HashSet::new();
        let mut worklist: Vec<Value> = roots.to_vec();
        if keep_external {
            self.push_externally_owned(roots, &mut worklist);
        }

        while let Some(v) = worklist.pop() {
            match v {
                Value::Array(id) => {
                    if mark_arr.insert(id.index)
                        && let Some(arr) = self
                            .arrays
                            .get(id.index as usize)
                            .and_then(|s| s.value.as_ref())
                    {
                        for ev in arr.iter_values() {
                            worklist.push(ev.clone());
                        }
                    }
                }
                Value::Ref(id) => {
                    if mark_ref.insert(id.index)
                        && let Some(inner) = self
                            .refs
                            .get(id.index as usize)
                            .and_then(|s| s.value.as_ref())
                    {
                        worklist.push(inner.clone());
                    }
                }
                Value::Closure(id) => {
                    if mark_cls.insert(id.index)
                        && let Some(c) = self
                            .closures
                            .get(id.index as usize)
                            .and_then(|s| s.value.as_ref())
                    {
                        c.collect_children(&mut worklist);
                    }
                }
                Value::Object(id) => {
                    if mark_obj.insert(id.index)
                        && let Some(o) = self
                            .objects
                            .get(id.index as usize)
                            .and_then(|s| s.value.as_ref())
                    {
                        o.collect_children(&mut worklist);
                    }
                }
                Value::Generator(id) => {
                    if mark_gen.insert(id.index)
                        && let Some(g) = self
                            .generators
                            .get(id.index as usize)
                            .and_then(|s| s.value.as_ref())
                    {
                        g.collect_children(&mut worklist);
                    }
                }
                _ => {}
            }
        }

        let mut dead_objects = Vec::new();
        for (idx, slot) in self.objects.iter().enumerate() {
            let idx = idx as u32;
            if slot.value.is_some() && !mark_obj.contains(&idx) {
                dead_objects.push(ObjectId {
                    index: idx,
                    generation: slot.generation,
                });
            }
        }
        let mut dead_arrays = Vec::new();
        for (idx, slot) in self.arrays.iter().enumerate() {
            let idx = idx as u32;
            if slot.value.is_some() && !mark_arr.contains(&idx) {
                dead_arrays.push(idx);
            }
        }
        let mut dead_refs = Vec::new();
        for (idx, slot) in self.refs.iter().enumerate() {
            let idx = idx as u32;
            if slot.value.is_some() && !mark_ref.contains(&idx) {
                dead_refs.push(idx);
            }
        }
        let mut dead_closures = Vec::new();
        for (idx, slot) in self.closures.iter().enumerate() {
            let idx = idx as u32;
            if slot.value.is_some() && !mark_cls.contains(&idx) {
                dead_closures.push(idx);
            }
        }
        let mut dead_generators = Vec::new();
        for (idx, slot) in self.generators.iter().enumerate() {
            let idx = idx as u32;
            if slot.value.is_some() && !mark_gen.contains(&idx) {
                dead_generators.push(idx);
            }
        }

        CycleGarbage {
            dead_objects,
            dead_arrays,
            dead_refs,
            dead_closures,
            dead_generators,
        }
    }

    /// Append every slot with more owners than the heap and `roots` account for, plus objects
    /// whose destruction is already queued.
    fn push_externally_owned(&self, roots: &[Value], out: &mut Vec<Value>) {
        let mut edges: Vec<Value> = Vec::new();
        for arr in self.arrays.iter().filter_map(|s| s.value.as_ref()) {
            edges.extend(arr.iter_values().filter(|v| v.is_heap_handle()).cloned());
        }
        edges.extend(self.refs.iter().filter_map(|s| s.value.clone()));
        for c in self.closures.iter().filter_map(|s| s.value.as_ref()) {
            c.collect_children(&mut edges);
        }
        for o in self.objects.iter().filter_map(|s| s.value.as_ref()) {
            o.collect_children(&mut edges);
        }
        for g in self.generators.iter().filter_map(|s| s.value.as_ref()) {
            g.collect_children(&mut edges);
        }

        let mut arrays = vec![0usize; self.arrays.len()];
        let mut refs = vec![0usize; self.refs.len()];
        let mut closures = vec![0usize; self.closures.len()];
        let mut objects = vec![0usize; self.objects.len()];
        let mut generators = vec![0usize; self.generators.len()];
        for v in edges.iter().chain(roots) {
            match v {
                Value::Array(id) => arrays[id.index as usize] += 1,
                Value::Ref(id) => refs[id.index as usize] += 1,
                Value::Closure(id) => closures[id.index as usize] += 1,
                Value::Object(id) => objects[id.index as usize] += 1,
                Value::Generator(id) => generators[id.index as usize] += 1,
                _ => {}
            }
        }

        fn extra<'a, T>(
            slots: &'a [Slot<T>],
            counts: &'a [usize],
        ) -> impl Iterator<Item = (u32, u32)> + 'a {
            slots
                .iter()
                .zip(counts)
                .enumerate()
                .filter(|(_, (s, n))| s.value.is_some() && (s.refcount > **n || s.refcount == 0))
                .map(|(index, (s, _))| (index as u32, s.generation))
        }
        out.extend(
            extra(&self.arrays, &arrays)
                .map(|(index, generation)| Value::Array(ArrayId { index, generation })),
        );
        out.extend(
            extra(&self.refs, &refs)
                .map(|(index, generation)| Value::Ref(RefId { index, generation })),
        );
        out.extend(
            extra(&self.closures, &closures)
                .map(|(index, generation)| Value::Closure(ClosureId { index, generation })),
        );
        out.extend(
            extra(&self.objects, &objects)
                .map(|(index, generation)| Value::Object(ObjectId { index, generation })),
        );
        out.extend(
            extra(&self.generators, &generators)
                .map(|(index, generation)| Value::Generator(GeneratorId { index, generation })),
        );
    }

    /// Reclaim cyclic garbage after destructors have run (skipping any object resurrected during dtor).
    pub fn sweep_cycles(
        &mut self,
        garbage: CycleGarbage,
        live_roots_after_dtor: &[Value],
        keep_external: bool,
    ) -> usize {
        // Re-check reachability if any destructor could have resurrected an object.
        let final_garbage = if !garbage.dead_objects.is_empty() {
            self.find_unreachable_cycles(live_roots_after_dtor, keep_external)
        } else {
            garbage
        };
        let mut collected = 0usize;
        // Phase 1: take every dead container out of the heap. Phase 2: release their children.
        // Handles between two dead containers are then no-ops (the slot is already empty), while
        // children that merely *hung off* the cycle get their count dropped and are freed (or
        // stay alive if something reachable still owns them) instead of leaking.
        let mut children = Vec::new();

        for oid in final_garbage.dead_objects {
            let slot = &mut self.objects[oid.index as usize];
            if slot.generation == oid.generation
                && let Some(obj) = slot.value.take()
            {
                slot.refcount = 0;
                let handle = slot.handle;
                let gen_now = slot.generation;
                recycle_slot(&mut self.free_objects, oid.index, gen_now);
                self.free_handle(handle);
                self.forget_native(oid);
                obj.collect_children(&mut children);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_arrays {
            if let Some(arr) = take_dead(&mut self.arrays, &mut self.free_arrays, idx) {
                arr.into_values(&mut children, false);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_refs {
            if let Some(v) = take_dead(&mut self.refs, &mut self.free_refs, idx) {
                children.push(v);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_closures {
            if let Some(c) = take_dead(&mut self.closures, &mut self.free_closures, idx) {
                self.free_handle(self.closures[idx as usize].handle);
                c.collect_children(&mut children);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_generators {
            if let Some(g) = take_dead(&mut self.generators, &mut self.free_generators, idx) {
                self.free_handle(self.generators[idx as usize].handle);
                g.collect_children(&mut children);
                collected += 1;
            }
        }
        self.drain_release_worklist(children);
        collected
    }
}

/// Decrement a slot's refcount, returning its value if the count reached zero.
fn drop_count<T>(
    slots: &mut [Slot<T>],
    free: &mut Vec<u32>,
    index: u32,
    generation: u32,
) -> Option<T> {
    let slot = &mut slots[index as usize];
    if slot.generation != generation || slot.value.is_none() || slot.refcount == 0 {
        return None;
    }
    slot.refcount -= 1;
    if slot.refcount > 0 {
        return None;
    }
    recycle_slot(free, index, slot.generation);
    slot.value.take()
}

/// Forcibly empty an unreachable slot during a cycle sweep.
fn take_dead<T>(slots: &mut [Slot<T>], free: &mut Vec<u32>, index: u32) -> Option<T> {
    let slot = &mut slots[index as usize];
    let value = slot.value.take()?;
    slot.refcount = 0;
    recycle_slot(free, index, slot.generation);
    Some(value)
}

/// Append children so that popping the worklist visits them in their original order.
fn push_reversed(work: &mut Vec<Value>, fill: impl FnOnce(&mut Vec<Value>)) {
    let start = work.len();
    fill(work);
    work[start..].reverse();
}

#[derive(Debug)]
pub struct CycleGarbage {
    pub dead_objects: Vec<ObjectId>,
    pub dead_arrays: Vec<u32>,
    pub dead_refs: Vec<u32>,
    pub dead_closures: Vec<u32>,
    pub dead_generators: Vec<u32>,
}

impl CycleGarbage {
    pub fn is_empty(&self) -> bool {
        self.dead_objects.is_empty()
            && self.dead_arrays.is_empty()
            && self.dead_refs.is_empty()
            && self.dead_closures.is_empty()
            && self.dead_generators.is_empty()
    }
}

pub fn normalize_class_name(name: &[u8]) -> String {
    let trimmed = name.strip_prefix(b"\\").unwrap_or(name);
    String::from_utf8_lossy(trimmed).to_ascii_lowercase()
}
