use std::collections::HashMap;
use std::path::PathBuf;

use crate::bytecode::FuncId;
use crate::value::Value;

/// Generational handle to a copy-on-write PHP ordered array on the VM heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArrayId {
    pub index: usize,
    pub generation: u64,
}

/// Generational handle to a shared mutable PHP reference cell (`&`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RefId {
    pub index: usize,
    pub generation: u64,
}

/// Generational handle to a closure instance with captured variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClosureId {
    pub index: usize,
    pub generation: u64,
}

/// Generational handle to a throwable exception/error object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExceptionId {
    pub index: usize,
    pub generation: u64,
}

/// Canonical PHP array key (`int` or raw byte string).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArrayKey {
    Int(i64),
    Bytes(Vec<u8>),
}

impl ArrayKey {
    /// Convert a dereferenced PHP `Value` to a canonical PHP array key.
    ///
    /// Crucially:
    /// - `"8"` becomes `ArrayKey::Int(8)`
    /// - `"08"` stays `ArrayKey::Bytes(b"08")` (leading zeros are NOT canonical ints)
    /// - `"-2"` becomes `ArrayKey::Int(-2)`
    /// - `"0"` becomes `ArrayKey::Int(0)`
    pub fn from_value(val: &Value) -> Self {
        match val {
            Value::Undefined | Value::Null => Self::Bytes(Vec::new()),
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
            // Arrays/Closures/Exceptions as keys are illegal in PHP; callers validate before calling.
            _ => Self::Bytes(Vec::new()),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Int(n) => Value::Int(*n),
            Self::Bytes(b) => Value::Bytes(b.clone()),
        }
    }
}

/// Parse PHP canonical integer array key string (`"0"`, `"8"`, `"-2"`, NOT `"08"`, `"+8"`, `" 8"`).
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

/// Ordered PHP hash map preserving insertion order, tombstones, and `next_int_key`.
#[derive(Debug, Clone)]
pub struct PhpArray {
    entries: Vec<Option<(ArrayKey, Value)>>,
    index: HashMap<ArrayKey, usize>,
    next_int_key: i64,
    len: usize,
}

impl Default for PhpArray {
    fn default() -> Self {
        Self::new()
    }
}

impl PhpArray {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            next_int_key: 0,
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn raw_entries(&self) -> &[Option<(ArrayKey, Value)>] {
        &self.entries
    }

    pub fn entry_at(&self, pos: usize) -> Option<&(ArrayKey, Value)> {
        self.entries.get(pos).and_then(Option::as_ref)
    }

    pub fn entry_mut_at(&mut self, pos: usize) -> Option<&mut (ArrayKey, Value)> {
        self.entries.get_mut(pos).and_then(Option::as_mut)
    }

    pub fn get(&self, key: &ArrayKey) -> Option<&Value> {
        let &pos = self.index.get(key)?;
        self.entries[pos].as_ref().map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &ArrayKey) -> Option<&mut Value> {
        let &pos = self.index.get(key)?;
        self.entries[pos].as_mut().map(|(_, v)| v)
    }

    pub fn insert(&mut self, key: ArrayKey, val: Value) -> Option<Value> {
        if let ArrayKey::Int(k) = key
            && k >= self.next_int_key
        {
            self.next_int_key = k.saturating_add(1);
        }
        if let Some(&pos) = self.index.get(&key) {
            let slot = self.entries[pos].as_mut().expect("live indexed slot");
            Some(std::mem::replace(&mut slot.1, val))
        } else {
            let pos = self.entries.len();
            self.entries.push(Some((key.clone(), val)));
            self.index.insert(key, pos);
            self.len += 1;
            None
        }
    }

    pub fn push(&mut self, val: Value) -> ArrayKey {
        let key = ArrayKey::Int(self.next_int_key);
        self.insert(key.clone(), val);
        key
    }

    pub fn remove(&mut self, key: &ArrayKey) -> Option<Value> {
        let pos = self.index.remove(key)?;
        let (_, old) = self.entries[pos].take().expect("live indexed slot");
        self.len -= 1;
        Some(old)
    }
}

/// Closure object capturing environment bindings (by value or `Value::Ref`).
#[derive(Debug, Clone)]
pub struct ClosureObject {
    pub func_id: FuncId,
    pub captures: Vec<Value>,
}

/// Throwable exception/error instance.
#[derive(Debug, Clone)]
pub struct ExceptionObject {
    pub class_name: Vec<u8>,
    pub message: Vec<u8>,
    pub file: Option<PathBuf>,
    pub line: u32,
}

#[derive(Debug)]
struct Slot<T> {
    generation: u64,
    refcount: usize,
    value: Option<T>,
}

/// Arena-backed generational heap with explicit reference counting and CoW array separation.
///
/// Enforces `#![forbid(unsafe_code)]` with free-list slot reuse so sustained workloads
/// reclaim memory cleanly without leaks.
#[derive(Debug, Default)]
pub struct Heap {
    arrays: Vec<Slot<PhpArray>>,
    free_arrays: Vec<usize>,
    refs: Vec<Slot<Value>>,
    free_refs: Vec<usize>,
    closures: Vec<Slot<ClosureObject>>,
    free_closures: Vec<usize>,
    exceptions: Vec<Slot<ExceptionObject>>,
    free_exceptions: Vec<usize>,
    next_gen: u64,
}

impl Heap {
    pub fn new() -> Self {
        Self {
            next_gen: 1,
            ..Self::default()
        }
    }

    fn alloc_gen(&mut self) -> u64 {
        let g = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        g
    }

    pub fn live_arrays(&self) -> usize {
        self.arrays.iter().filter(|s| s.value.is_some()).count()
    }

    pub fn live_refs(&self) -> usize {
        self.refs.iter().filter(|s| s.value.is_some()).count()
    }

    // --- Arrays ---

    pub fn alloc_array(&mut self, array: PhpArray) -> ArrayId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_arrays.pop() {
            self.arrays[index] = Slot {
                generation,
                refcount: 1,
                value: Some(array),
            };
            ArrayId { index, generation }
        } else {
            let index = self.arrays.len();
            self.arrays.push(Slot {
                generation,
                refcount: 1,
                value: Some(array),
            });
            ArrayId { index, generation }
        }
    }

    pub fn array(&self, id: ArrayId) -> &PhpArray {
        let slot = &self.arrays[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_ref().expect("live array handle")
    }

    pub fn array_mut(&mut self, id: ArrayId) -> &mut PhpArray {
        let slot = &mut self.arrays[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_mut().expect("live array handle")
    }

    pub fn array_refcount(&self, id: ArrayId) -> usize {
        let slot = &self.arrays[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount
    }

    pub fn retain_array(&mut self, id: ArrayId) {
        let slot = &mut self.arrays[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_array(&mut self, id: ArrayId) {
        let drop_entries = {
            let slot = &mut self.arrays[id.index];
            debug_assert_eq!(slot.generation, id.generation);
            debug_assert!(slot.refcount > 0);
            slot.refcount -= 1;
            if slot.refcount == 0 {
                let arr = slot.value.take();
                self.free_arrays.push(id.index);
                arr
            } else {
                None
            }
        };
        if let Some(arr) = drop_entries {
            for (_, v) in arr.entries.into_iter().flatten() {
                self.release_value(&v);
            }
        }
    }

    /// Copy-on-Write separation: if `id` is shared (`refcount > 1`), allocate an independent
    /// shallow copy whose non-ref elements keep CoW handles and whose `Value::Ref` elements
    /// preserve shared `RefId` aliases!
    pub fn separate_array(&mut self, id: ArrayId) -> ArrayId {
        if self.array_refcount(id) == 1 {
            return id;
        }
        let cloned = self.array(id).clone();
        // Retain every child handle stored in the newly cloned table (including RefIds!).
        for (_, v) in cloned.entries.iter().flatten() {
            self.retain_value(v);
        }
        self.release_array(id);
        self.alloc_array(cloned)
    }

    // --- Reference cells (`&`) ---

    pub fn alloc_ref(&mut self, inner: Value) -> RefId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_refs.pop() {
            self.refs[index] = Slot {
                generation,
                refcount: 1,
                value: Some(inner),
            };
            RefId { index, generation }
        } else {
            let index = self.refs.len();
            self.refs.push(Slot {
                generation,
                refcount: 1,
                value: Some(inner),
            });
            RefId { index, generation }
        }
    }

    pub fn ref_val(&self, id: RefId) -> &Value {
        let slot = &self.refs[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_ref().expect("live ref handle")
    }

    pub fn set_ref_val(&mut self, id: RefId, new_val: Value) {
        let old = {
            let slot = &mut self.refs[id.index];
            debug_assert_eq!(slot.generation, id.generation);
            let cell = slot.value.as_mut().expect("live ref handle");
            std::mem::replace(cell, new_val)
        };
        self.release_value(&old);
    }

    pub fn retain_ref(&mut self, id: RefId) {
        let slot = &mut self.refs[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_ref(&mut self, id: RefId) {
        let dropped = {
            let slot = &mut self.refs[id.index];
            debug_assert_eq!(slot.generation, id.generation);
            debug_assert!(slot.refcount > 0);
            slot.refcount -= 1;
            if slot.refcount == 0 {
                let v = slot.value.take();
                self.free_refs.push(id.index);
                v
            } else {
                None
            }
        };
        if let Some(v) = dropped {
            self.release_value(&v);
        }
    }

    // --- Closures ---

    pub fn alloc_closure(&mut self, closure: ClosureObject) -> ClosureId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_closures.pop() {
            self.closures[index] = Slot {
                generation,
                refcount: 1,
                value: Some(closure),
            };
            ClosureId { index, generation }
        } else {
            let index = self.closures.len();
            self.closures.push(Slot {
                generation,
                refcount: 1,
                value: Some(closure),
            });
            ClosureId { index, generation }
        }
    }

    pub fn closure(&self, id: ClosureId) -> &ClosureObject {
        let slot = &self.closures[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_ref().expect("live closure handle")
    }

    pub fn retain_closure(&mut self, id: ClosureId) {
        let slot = &mut self.closures[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_closure(&mut self, id: ClosureId) {
        let dropped = {
            let slot = &mut self.closures[id.index];
            debug_assert_eq!(slot.generation, id.generation);
            debug_assert!(slot.refcount > 0);
            slot.refcount -= 1;
            if slot.refcount == 0 {
                let c = slot.value.take();
                self.free_closures.push(id.index);
                c
            } else {
                None
            }
        };
        if let Some(c) = dropped {
            for v in c.captures {
                self.release_value(&v);
            }
        }
    }

    // --- Exceptions ---

    pub fn alloc_exception(&mut self, exc: ExceptionObject) -> ExceptionId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_exceptions.pop() {
            self.exceptions[index] = Slot {
                generation,
                refcount: 1,
                value: Some(exc),
            };
            ExceptionId { index, generation }
        } else {
            let index = self.exceptions.len();
            self.exceptions.push(Slot {
                generation,
                refcount: 1,
                value: Some(exc),
            });
            ExceptionId { index, generation }
        }
    }

    pub fn exception(&self, id: ExceptionId) -> &ExceptionObject {
        let slot = &self.exceptions[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_ref().expect("live exception handle")
    }

    pub fn retain_exception(&mut self, id: ExceptionId) {
        let slot = &mut self.exceptions[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_exception(&mut self, id: ExceptionId) {
        let slot = &mut self.exceptions[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        debug_assert!(slot.refcount > 0);
        slot.refcount -= 1;
        if slot.refcount == 0 {
            slot.value = None;
            self.free_exceptions.push(id.index);
        }
    }

    // --- Value helpers ---

    pub fn retain_value(&mut self, val: &Value) {
        match val {
            Value::Array(id) => self.retain_array(*id),
            Value::Ref(id) => self.retain_ref(*id),
            Value::Closure(id) => self.retain_closure(*id),
            Value::Exception(id) => self.retain_exception(*id),
            _ => {}
        }
    }

    pub fn release_value(&mut self, val: &Value) {
        match val {
            Value::Array(id) => self.release_array(*id),
            Value::Ref(id) => self.release_ref(*id),
            Value::Closure(id) => self.release_closure(*id),
            Value::Exception(id) => self.release_exception(*id),
            _ => {}
        }
    }

    /// Dereference a `Value::Ref` without altering refcounts (returns a non-`Ref` reference).
    pub fn deref_value<'a>(&'a self, val: &'a Value) -> &'a Value {
        match val {
            Value::Ref(id) => self.ref_val(*id),
            other => other,
        }
    }

    /// Clone a dereferenced `Value` and retain its heap handle (for by-value reads/copies).
    pub fn clone_deref(&mut self, val: &Value) -> Value {
        let inner = self.deref_value(val).clone();
        self.retain_value(&inner);
        inner
    }

    /// Clone a `Value` preserving any `Value::Ref` handle (retaining its refcount).
    pub fn clone_raw(&mut self, val: &Value) -> Value {
        let cloned = val.clone();
        self.retain_value(&cloned);
        cloned
    }
}

/// Built-in PHP exception/error inheritance matcher (`instanceof` for `catch` clauses).
pub fn exception_matches_catch(thrown_class: &[u8], catch_class: &[u8]) -> bool {
    let thrown = normalize_class_name(thrown_class);
    let target = normalize_class_name(catch_class);
    if thrown == target {
        return true;
    }
    if target == "throwable" {
        return true;
    }
    match thrown.as_str() {
        "typeerror" | "valueerror" | "arithmeticerror" => target == "error",
        "argumentcounterror" => matches!(target.as_str(), "typeerror" | "error"),
        "divisionbyzeroerror" => matches!(target.as_str(), "arithmeticerror" | "error"),
        "runtimeexception" | "invalidargumentexception" => target == "exception",
        _ => false,
    }
}

fn normalize_class_name(name: &[u8]) -> String {
    let trimmed = name.strip_prefix(b"\\").unwrap_or(name);
    String::from_utf8_lossy(trimmed).to_ascii_lowercase()
}
