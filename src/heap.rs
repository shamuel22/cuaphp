use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::bytecode::{ClassKind, FuncRef, TypeHint, Visibility};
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

/// Generational handle to a PHP object instance (reference-identity semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectId {
    pub index: usize,
    pub generation: u64,
}

/// Generational handle to a PHP generator instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeneratorId {
    pub index: usize,
    pub generation: u64,
}

/// Generational handle to a `WeakReference` pointing to an `ObjectId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WeakRefId {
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
    pub func_ref: FuncRef,
    pub captures: Vec<Value>,
}

/// Throwable exception/error instance.
#[derive(Debug, Clone)]
pub struct ExceptionObject {
    pub class_name: Vec<u8>,
    pub message: Vec<u8>,
    pub code: Vec<u8>,
    pub file: Option<PathBuf>,
    pub line: u32,
}

/// Resolved runtime attribute metadata.
#[derive(Debug, Clone)]
pub struct RuntimeAttribute {
    pub name: Vec<u8>,
    pub args: Vec<Value>,
}

/// Resolved runtime class property metadata.
#[derive(Debug, Clone)]
pub struct RuntimePropDef {
    pub name: Vec<u8>,
    pub owner_class: Vec<u8>,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_readonly: bool,
    pub type_hint: Option<TypeHint>,
    pub default_value: Value,
    pub attributes: Vec<RuntimeAttribute>,
}

/// Resolved runtime method entry.
#[derive(Debug, Clone)]
pub struct RuntimeMethodDef {
    pub name: Vec<u8>,
    pub owner_class: Vec<u8>,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    pub func_ref: FuncRef,
    pub attributes: Vec<RuntimeAttribute>,
}

/// Resolved runtime class / interface / trait / enum definition.
#[derive(Debug, Clone)]
pub struct ClassDef {
    pub name: Vec<u8>,
    pub kind: ClassKind,
    pub is_readonly: bool,
    pub parent: Option<Vec<u8>>,
    pub interfaces: Vec<Vec<u8>>,
    pub properties: Vec<RuntimePropDef>,
    pub static_props: HashMap<Vec<u8>, Value>,
    pub constants: HashMap<Vec<u8>, (Visibility, Value)>,
    /// Lowercase method name -> resolved method entry.
    pub methods: HashMap<Vec<u8>, RuntimeMethodDef>,
    pub attributes: Vec<RuntimeAttribute>,
    pub enum_backing: Option<TypeHint>,
    /// Ordered enum cases: `(case_name, optional_backing_value, singleton_object_id)`.
    pub enum_cases: Vec<(Vec<u8>, Option<Value>, ObjectId)>,
}

/// Live PHP object instance stored on the heap.
#[derive(Debug, Clone)]
pub struct ObjectInstance {
    pub class_name: Vec<u8>,
    /// Ordered property list preserving declaration/insertion order for `var_dump`.
    pub prop_order: Vec<Vec<u8>>,
    pub props: HashMap<Vec<u8>, Value>,
    pub destroyed: bool,
}

/// Suspended PHP generator state stored on the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorStatus {
    Created,
    Suspended,
    Running,
    Closed,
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
}

/// `WeakReference` targeting an `ObjectId` without keeping it alive.
#[derive(Debug, Clone, Copy)]
pub struct WeakRefObject {
    pub target: Option<ObjectId>,
}

#[derive(Debug)]
struct Slot<T> {
    generation: u64,
    refcount: usize,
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
    free_arrays: Vec<usize>,
    refs: Vec<Slot<Value>>,
    free_refs: Vec<usize>,
    closures: Vec<Slot<ClosureObject>>,
    free_closures: Vec<usize>,
    exceptions: Vec<Slot<ExceptionObject>>,
    free_exceptions: Vec<usize>,
    objects: Vec<Slot<ObjectInstance>>,
    free_objects: Vec<usize>,
    generators: Vec<Slot<GeneratorObject>>,
    free_generators: Vec<usize>,
    weak_refs: Vec<Slot<WeakRefObject>>,
    free_weak_refs: Vec<usize>,
    pending_finalizers: Vec<FinalizeEvent>,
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
        !self.pending_finalizers.is_empty()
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
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.value.as_ref().expect("live array handle")
    }

    pub fn array_mut(&mut self, id: ArrayId) -> &mut PhpArray {
        let slot = &mut self.arrays[id.index];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.value.as_mut().expect("live array handle")
    }

    pub fn array_refcount(&self, id: ArrayId) -> usize {
        let slot = &self.arrays[id.index];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.refcount
    }

    pub fn retain_array(&mut self, id: ArrayId) {
        let slot = &mut self.arrays[id.index];
        assert_eq!(slot.generation, id.generation, "stale ArrayId");
        slot.refcount += 1;
    }

    pub fn release_array(&mut self, id: ArrayId) {
        let drop_entries = {
            let slot = &mut self.arrays[id.index];
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
                return;
            }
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

    pub fn separate_array(&mut self, id: ArrayId) -> ArrayId {
        if self.array_refcount(id) == 1 {
            return id;
        }
        let mut cloned = self.array(id).clone();
        for (_, v) in cloned.entries.iter_mut().flatten() {
            if let Value::Ref(rid) = *v
                && self.refs[rid.index].refcount <= 1
            {
                let inner = self.ref_val(rid).clone();
                self.retain_value(&inner);
                *v = inner;
                continue;
            }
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
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
                return;
            }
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
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
                return;
            }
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
        if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
            return;
        }
        slot.refcount -= 1;
        if slot.refcount == 0 {
            slot.value = None;
            self.free_exceptions.push(id.index);
        }
    }

    // --- Objects ---

    pub fn alloc_object(&mut self, obj: ObjectInstance) -> ObjectId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_objects.pop() {
            self.objects[index] = Slot {
                generation,
                refcount: 1,
                value: Some(obj),
            };
            ObjectId { index, generation }
        } else {
            let index = self.objects.len();
            self.objects.push(Slot {
                generation,
                refcount: 1,
                value: Some(obj),
            });
            ObjectId { index, generation }
        }
    }

    pub fn is_object_live(&self, id: ObjectId) -> bool {
        self.objects
            .get(id.index)
            .is_some_and(|s| s.generation == id.generation && s.value.is_some())
    }

    pub fn object(&self, id: ObjectId) -> &ObjectInstance {
        let slot = &self.objects[id.index];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.value.as_ref().expect("live object handle")
    }

    pub fn object_mut(&mut self, id: ObjectId) -> &mut ObjectInstance {
        let slot = &mut self.objects[id.index];
        assert_eq!(slot.generation, id.generation, "stale ObjectId");
        slot.value.as_mut().expect("live object handle")
    }

    pub fn object_refcount(&self, id: ObjectId) -> usize {
        let slot = &self.objects[id.index];
        if slot.generation != id.generation || slot.value.is_none() {
            return 0;
        }
        slot.refcount
    }

    pub fn retain_object(&mut self, id: ObjectId) {
        let slot = &mut self.objects[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_object(&mut self, id: ObjectId) {
        let queue_dtor = {
            let slot = &mut self.objects[id.index];
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
                return;
            }
            slot.refcount -= 1;
            if slot.refcount == 0 {
                let obj = slot.value.as_mut().expect("live object");
                if !obj.destroyed {
                    obj.destroyed = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if queue_dtor {
            self.pending_finalizers
                .push(FinalizeEvent::DestroyObject(id));
        } else if self.object_refcount(id) == 0 && self.is_object_live(id) {
            self.free_object_storage(id);
        }
    }

    /// Free object storage after `__destruct()` finishes (skipped if resurrected to refcount > 0!).
    pub fn free_object_storage(&mut self, id: ObjectId) {
        let dropped = {
            let slot = &mut self.objects[id.index];
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount > 0 {
                return;
            }
            let obj = slot.value.take();
            self.free_objects.push(id.index);
            obj
        };
        // Invalidate any WeakReferences pointing to this object.
        for wslot in &mut self.weak_refs {
            if let Some(wr) = wslot.value.as_mut()
                && wr.target == Some(id)
            {
                wr.target = None;
            }
        }
        if let Some(obj) = dropped {
            for (_, v) in obj.props {
                self.release_value(&v);
            }
        }
    }

    // --- Generators ---

    pub fn alloc_generator(&mut self, gen_obj: GeneratorObject) -> GeneratorId {
        let generation = self.alloc_gen();
        if let Some(index) = self.free_generators.pop() {
            self.generators[index] = Slot {
                generation,
                refcount: 1,
                value: Some(gen_obj),
            };
            GeneratorId { index, generation }
        } else {
            let index = self.generators.len();
            self.generators.push(Slot {
                generation,
                refcount: 1,
                value: Some(gen_obj),
            });
            GeneratorId { index, generation }
        }
    }

    pub fn is_generator_live(&self, id: GeneratorId) -> bool {
        self.generators
            .get(id.index)
            .is_some_and(|s| s.generation == id.generation && s.value.is_some())
    }

    pub fn generator(&self, id: GeneratorId) -> &GeneratorObject {
        let slot = &self.generators[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_ref().expect("live generator handle")
    }

    pub fn generator_mut(&mut self, id: GeneratorId) -> &mut GeneratorObject {
        let slot = &mut self.generators[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.value.as_mut().expect("live generator handle")
    }

    pub fn retain_generator(&mut self, id: GeneratorId) {
        let slot = &mut self.generators[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_generator(&mut self, id: GeneratorId) {
        let should_close = {
            let slot = &mut self.generators[id.index];
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
                return;
            }
            slot.refcount -= 1;
            if slot.refcount == 0 {
                let g = slot.value.as_ref().expect("live generator");
                g.status == GeneratorStatus::Suspended
            } else {
                false
            }
        };
        if should_close {
            self.pending_finalizers
                .push(FinalizeEvent::CloseGenerator(id));
        } else if self.generators[id.index].refcount == 0 && self.is_generator_live(id) {
            self.free_generator_storage(id);
        }
    }

    pub fn free_generator_storage(&mut self, id: GeneratorId) {
        let dropped = {
            let slot = &mut self.generators[id.index];
            if slot.generation != id.generation || slot.value.is_none() || slot.refcount > 0 {
                return;
            }
            let g = slot.value.take();
            self.free_generators.push(id.index);
            g
        };
        if let Some(g) = dropped {
            self.release_value(&g.current_key);
            self.release_value(&g.current_val);
            self.release_value(&g.return_val);
            for r in g.regs {
                self.release_value(&r);
            }
        }
    }

    // --- WeakReferences ---

    pub fn alloc_weak_ref(&mut self, target: ObjectId) -> WeakRefId {
        let generation = self.alloc_gen();
        let wr = WeakRefObject {
            target: if self.is_object_live(target) {
                Some(target)
            } else {
                None
            },
        };
        if let Some(index) = self.free_weak_refs.pop() {
            self.weak_refs[index] = Slot {
                generation,
                refcount: 1,
                value: Some(wr),
            };
            WeakRefId { index, generation }
        } else {
            let index = self.weak_refs.len();
            self.weak_refs.push(Slot {
                generation,
                refcount: 1,
                value: Some(wr),
            });
            WeakRefId { index, generation }
        }
    }

    pub fn weak_ref_get(&self, id: WeakRefId) -> Option<ObjectId> {
        let slot = &self.weak_refs[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        let target = slot.value.as_ref()?.target?;
        if self.is_object_live(target) {
            Some(target)
        } else {
            None
        }
    }

    pub fn retain_weak_ref(&mut self, id: WeakRefId) {
        let slot = &mut self.weak_refs[id.index];
        debug_assert_eq!(slot.generation, id.generation);
        slot.refcount += 1;
    }

    pub fn release_weak_ref(&mut self, id: WeakRefId) {
        let slot = &mut self.weak_refs[id.index];
        if slot.generation != id.generation || slot.value.is_none() || slot.refcount == 0 {
            return;
        }
        slot.refcount -= 1;
        if slot.refcount == 0 {
            slot.value = None;
            self.free_weak_refs.push(id.index);
        }
    }

    // --- Value helpers ---

    pub fn retain_value(&mut self, val: &Value) {
        match val {
            Value::Array(id) => self.retain_array(*id),
            Value::Ref(id) => self.retain_ref(*id),
            Value::Closure(id) => self.retain_closure(*id),
            Value::Exception(id) => self.retain_exception(*id),
            Value::Object(id) => self.retain_object(*id),
            Value::Generator(id) => self.retain_generator(*id),
            Value::WeakRef(id) => self.retain_weak_ref(*id),
            _ => {}
        }
    }

    pub fn release_value(&mut self, val: &Value) {
        match val {
            Value::Array(id) => self.release_array(*id),
            Value::Ref(id) => self.release_ref(*id),
            Value::Closure(id) => self.release_closure(*id),
            Value::Exception(id) => self.release_exception(*id),
            Value::Object(id) => self.release_object(*id),
            Value::Generator(id) => self.release_generator(*id),
            Value::WeakRef(id) => self.release_weak_ref(*id),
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
    pub fn find_unreachable_cycles(&self, roots: &[Value]) -> CycleGarbage {
        let mut mark_arr: HashSet<usize> = HashSet::new();
        let mut mark_ref: HashSet<usize> = HashSet::new();
        let mut mark_cls: HashSet<usize> = HashSet::new();
        let mut mark_obj: HashSet<usize> = HashSet::new();
        let mut mark_gen: HashSet<usize> = HashSet::new();
        let mut worklist: Vec<Value> = roots.to_vec();

        while let Some(v) = worklist.pop() {
            match v {
                Value::Array(id) => {
                    if mark_arr.insert(id.index)
                        && let Some(arr) = self.arrays.get(id.index).and_then(|s| s.value.as_ref())
                    {
                        for (_, ev) in arr.raw_entries().iter().flatten() {
                            worklist.push(ev.clone());
                        }
                    }
                }
                Value::Ref(id) => {
                    if mark_ref.insert(id.index)
                        && let Some(inner) = self.refs.get(id.index).and_then(|s| s.value.as_ref())
                    {
                        worklist.push(inner.clone());
                    }
                }
                Value::Closure(id) => {
                    if mark_cls.insert(id.index)
                        && let Some(c) = self.closures.get(id.index).and_then(|s| s.value.as_ref())
                    {
                        worklist.extend(c.captures.iter().cloned());
                    }
                }
                Value::Object(id) => {
                    if mark_obj.insert(id.index)
                        && let Some(o) = self.objects.get(id.index).and_then(|s| s.value.as_ref())
                    {
                        worklist.extend(o.props.values().cloned());
                    }
                }
                Value::Generator(id) => {
                    if mark_gen.insert(id.index)
                        && let Some(g) =
                            self.generators.get(id.index).and_then(|s| s.value.as_ref())
                    {
                        worklist.push(g.current_key.clone());
                        worklist.push(g.current_val.clone());
                        worklist.push(g.return_val.clone());
                        worklist.extend(g.regs.iter().cloned());
                    }
                }
                _ => {}
            }
        }

        let mut dead_objects = Vec::new();
        for (idx, slot) in self.objects.iter().enumerate() {
            if slot.value.is_some() && !mark_obj.contains(&idx) {
                dead_objects.push(ObjectId {
                    index: idx,
                    generation: slot.generation,
                });
            }
        }
        let mut dead_arrays = Vec::new();
        for (idx, slot) in self.arrays.iter().enumerate() {
            if slot.value.is_some() && !mark_arr.contains(&idx) {
                dead_arrays.push(idx);
            }
        }
        let mut dead_refs = Vec::new();
        for (idx, slot) in self.refs.iter().enumerate() {
            if slot.value.is_some() && !mark_ref.contains(&idx) {
                dead_refs.push(idx);
            }
        }
        let mut dead_closures = Vec::new();
        for (idx, slot) in self.closures.iter().enumerate() {
            if slot.value.is_some() && !mark_cls.contains(&idx) {
                dead_closures.push(idx);
            }
        }
        let mut dead_generators = Vec::new();
        for (idx, slot) in self.generators.iter().enumerate() {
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

    /// Reclaim cyclic garbage after destructors have run (skipping any object resurrected during dtor).
    pub fn sweep_cycles(
        &mut self,
        garbage: CycleGarbage,
        live_roots_after_dtor: &[Value],
    ) -> usize {
        // Re-check reachability if any destructor could have resurrected an object.
        let final_garbage = if !garbage.dead_objects.is_empty() {
            self.find_unreachable_cycles(live_roots_after_dtor)
        } else {
            garbage
        };
        let mut collected = 0usize;

        for oid in final_garbage.dead_objects {
            if self.is_object_live(oid) {
                self.objects[oid.index].value = None;
                self.objects[oid.index].refcount = 0;
                self.free_objects.push(oid.index);
                for wslot in &mut self.weak_refs {
                    if let Some(wr) = wslot.value.as_mut()
                        && wr.target == Some(oid)
                    {
                        wr.target = None;
                    }
                }
                collected += 1;
            }
        }
        for idx in final_garbage.dead_arrays {
            if self.arrays[idx].value.is_some() {
                self.arrays[idx].value = None;
                self.arrays[idx].refcount = 0;
                self.free_arrays.push(idx);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_refs {
            if self.refs[idx].value.is_some() {
                self.refs[idx].value = None;
                self.refs[idx].refcount = 0;
                self.free_refs.push(idx);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_closures {
            if self.closures[idx].value.is_some() {
                self.closures[idx].value = None;
                self.closures[idx].refcount = 0;
                self.free_closures.push(idx);
                collected += 1;
            }
        }
        for idx in final_garbage.dead_generators {
            if self.generators[idx].value.is_some() {
                self.generators[idx].value = None;
                self.generators[idx].refcount = 0;
                self.free_generators.push(idx);
                collected += 1;
            }
        }
        collected
    }
}

#[derive(Debug)]
pub struct CycleGarbage {
    pub dead_objects: Vec<ObjectId>,
    pub dead_arrays: Vec<usize>,
    pub dead_refs: Vec<usize>,
    pub dead_closures: Vec<usize>,
    pub dead_generators: Vec<usize>,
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
        "typeerror" | "valueerror" | "arithmeticerror" | "unhandledmatcherror" => target == "error",
        "argumentcounterror" => matches!(target.as_str(), "typeerror" | "error"),
        "divisionbyzeroerror" => matches!(target.as_str(), "arithmeticerror" | "error"),
        "invalidargumentexception" | "domainexception" | "outofboundsexception" => {
            matches!(target.as_str(), "logicexception" | "exception")
        }
        "runtimeexception"
        | "logicexception"
        | "jsonexception"
        | "reflectionexception"
        | "pdoexception" => {
            target == "exception" || (thrown == "pdoexception" && target == "runtimeexception")
        }
        _ => false,
    }
}

pub fn normalize_class_name(name: &[u8]) -> String {
    let trimmed = name.strip_prefix(b"\\").unwrap_or(name);
    String::from_utf8_lossy(trimmed).to_ascii_lowercase()
}
