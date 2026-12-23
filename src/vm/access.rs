//! Reading and writing array elements, string offsets and object properties.
//!
//! A write follows a path (`$a['x']->y[0][] = 1`) from a root location through nested
//! containers. Arrays are separated from other owners on the way down and created where null is
//! found. `ArrayAccess` objects are called instead.

use std::rc::Rc;

use crate::bytecode::{ClassKind, FetchMode, NameRef, Program, Reg, TypeHint, Visibility};
use crate::heap::{
    ArrayId, ArrayKey, ClassId, ObjectId, PhpArray, RefId, RuntimePropDef, normalize_class_name,
};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::value::{
    Number, Value, given_type_name, parse_strict_numeric_string, type_hint_display,
};
use crate::vm::{
    CallFrame, E_DEPRECATED, E_NOTICE, E_WARNING, PROP_IC_BITS, PROP_IC_LEN, PhpError, PropIcEntry,
    PropWriteKind, Vm, ic_index, unit_bytes, visibility_name,
};

/// Where a value is stored. Array and object handles are kept alive by what contains them.
#[derive(Debug, Clone)]
pub(crate) enum Loc {
    Slot(Reg),
    Ref(RefId),
    Elem(ArrayId, ArrayKey),
    /// Declared property slot on an object (zero key allocation).
    PropSlot(ObjectId, usize),
    /// Dynamic/undeclared object property key.
    Prop(ObjectId, Vec<u8>),
    /// Result of a call, kept in `ElemPath::held`. Writing to it has no lasting effect.
    Temp(usize),
}

/// Operands of an access that runs along a path.
pub(crate) struct ElemPath {
    pub(crate) root: Loc,
    /// Owned by the caller.
    pub(crate) keys: Vec<Value>,
    pub(crate) append: bool,
}

enum Container {
    Array(ArrayId),
    Object(ObjectId),
    Str,
}

/// What a property name means in the current scope.
enum PropLookup {
    Declared(usize, Rc<RuntimePropDef>),
    Denied(Rc<RuntimePropDef>),
    /// Dynamic, or missing.
    Undeclared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Magic {
    Get,
    Set,
    Isset,
    Unset,
}

type Res<T> = Result<T, Diagnostic>;

fn lossy(b: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(b)
}

fn allows_array(hint: &TypeHint) -> bool {
    match hint {
        TypeHint::Array | TypeHint::Mixed => true,
        TypeHint::Nullable(h) => allows_array(h),
        TypeHint::Union(parts) => parts.iter().any(allows_array),
        TypeHint::Named(n) => n.eq_ignore_ascii_case(b"iterable"),
        _ => false,
    }
}

impl Vm {
    // --- Helpers ---

    /// Report a diagnostic located at the current instruction.
    pub(crate) fn notice(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        level: i64,
        message: String,
    ) {
        let (unit, line) = self.current_site(frames);
        let error = PhpError {
            level,
            message,
            file: self.units.get(unit.0).and_then(|u| u.source_path.clone()),
            line: line.unwrap_or(0),
        };
        self.report_error(host, error);
    }

    pub(crate) fn error(&mut self, frames: &[CallFrame], msg: impl Into<String>) -> Diagnostic {
        self.raise_error(frames, b"Error", msg.into())
    }

    fn type_error(&mut self, frames: &[CallFrame], msg: impl Into<String>) -> Diagnostic {
        self.raise_error(frames, b"TypeError", msg.into())
    }

    /// Bytes of a member or variable name operand.
    pub(crate) fn name_bytes(
        &mut self,
        frames: &mut Vec<CallFrame>,
        unit: &Program,
        name: NameRef,
        host: &mut dyn Host,
    ) -> Res<Vec<u8>> {
        match name {
            NameRef::Const(c) => Ok(unit_bytes(unit, c).to_vec()),
            NameRef::Reg(r) => {
                let v = self.read_deref(frames, r);
                self.stringify(frames, v, host)
            }
        }
    }

    /// Class named by an operand: a name, or an object standing for its class.
    pub(crate) fn class_operand(
        &mut self,
        frames: &[CallFrame],
        unit: &Program,
        class: NameRef,
    ) -> Res<Vec<u8>> {
        let r = match class {
            NameRef::Const(c) => return Ok(unit_bytes(unit, c).to_vec()),
            NameRef::Reg(r) => r,
        };
        let v = self.read_deref(frames, r);
        let name = match &v {
            Value::Bytes(b) => Some(b.strip_prefix(b"\\").unwrap_or(b).to_vec()),
            Value::Object(_) | Value::Closure(_) | Value::Generator(_) | Value::WeakRef(_) => {
                Some(given_type_name(&v, &self.heap).into_bytes())
            }
            _ => None,
        };
        self.heap.release_value(&v);
        name.ok_or_else(|| self.error(frames, "Class name must be a valid object or a string"))
    }

    /// Owned key operands of a path.
    pub(crate) fn take_keys(
        &mut self,
        frames: &mut [CallFrame],
        start: Reg,
        count: u32,
    ) -> Vec<Value> {
        (0..count)
            .map(|i| self.take_temp(frames, Reg(start.0 + i)))
            .collect()
    }

    /// Call a method on an object, whether user code or a built-in class defines it.
    pub(crate) fn call_object_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        oid: ObjectId,
        mlower: &[u8],
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Res<Value> {
        let cname = self.heap.object(oid).class_name.clone();
        if let Some(m) = self.find_method(&normalize_class_name(&cname), mlower) {
            return self.invoke_method_returning_value(frames, m, Some(oid), cname, args, host);
        }
        let (unit_id, line) = self.current_site(frames);
        let outcome = self.with_staged_args(frames, args, |vm, frames, spec| {
            vm.try_call_builtin_object_method(
                oid, &cname, mlower, spec, frames, host, unit_id, line,
            )
        })?;
        match outcome {
            Some(BuiltinOutcome::Value(v)) => Ok(v),
            Some(BuiltinOutcome::Throw(exc)) => Err(self.raise(exc)),
            _ => {
                let msg = format!(
                    "Call to undefined method {}::{}()",
                    lossy(&cname),
                    lossy(mlower)
                );
                Err(self.error(frames, msg))
            }
        }
    }

    // --- Offsets ---

    /// Array key for an offset, as PHP converts it.
    pub(crate) fn offset_key(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        key: &Value,
        illegal: &dyn Fn(&str) -> String,
    ) -> Res<ArrayKey> {
        match self.heap.deref_value(key) {
            Value::Int(n) => Ok(ArrayKey::Int(*n)),
            v @ (Value::Bytes(_) | Value::Bool(_)) => Ok(ArrayKey::from_value(v)),
            Value::Undefined | Value::Null => {
                let msg =
                    "Using null as an array offset is deprecated, use an empty string instead";
                self.notice(frames, host, E_DEPRECATED, msg.to_string());
                Ok(ArrayKey::bytes(Vec::new()))
            }
            Value::Float(f) => {
                let f = *f;
                self.check_float_to_int(frames, host, f);
                Ok(ArrayKey::from_value(&Value::Float(f)))
            }
            Value::Resource(n) => {
                let n = *n;
                let msg = format!("Resource ID#{n} used as offset, casting to integer ({n})");
                self.notice(frames, host, E_WARNING, msg);
                Ok(ArrayKey::Int(n))
            }
            other => {
                let msg = illegal(&given_type_name(other, &self.heap));
                Err(self.type_error(frames, msg))
            }
        }
    }

    /// Deprecation notice for a fractional number passed for an `int` parameter.
    pub(crate) fn warn_lossy_int(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        given: &Value,
    ) {
        let (kind, f, shown) = match given {
            Value::Float(f) => ("float", *f, crate::value::format_php_float(*f)),
            Value::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Float(f)) => ("float-string", f, format!("\"{}\"", lossy(b))),
                _ => return,
            },
            _ => return,
        };
        if f.fract() != 0.0 {
            let msg = format!("Implicit conversion from {kind} {shown} to int loses precision");
            self.notice(frames, host, E_DEPRECATED, msg);
        }
    }

    fn check_float_to_int(&mut self, frames: &[CallFrame], host: &mut dyn Host, f: f64) {
        if !f.is_finite() || f.trunc() != f || f < i64::MIN as f64 || f >= -(i64::MIN as f64) {
            let shown = crate::value::format_php_float(f);
            if f.is_finite() && f.abs() < 9e18 {
                let msg = format!("Implicit conversion from float {shown} to int loses precision");
                self.notice(frames, host, E_DEPRECATED, msg);
            } else {
                let msg =
                    format!("The float {shown} is not representable as an int, cast occurred");
                self.notice(frames, host, E_WARNING, msg);
            }
        }
    }

    fn array_offset(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        key: &Value,
    ) -> Res<ArrayKey> {
        self.offset_key(frames, host, key, &|t| {
            format!("Cannot access offset of type {t} on array")
        })
    }

    /// Position a string offset names. With `quiet`, `None` for offsets that do not name one.
    fn string_offset(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        key: &Value,
        quiet: bool,
    ) -> Res<Option<i64>> {
        match self.heap.deref_value(key).clone() {
            Value::Int(n) => Ok(Some(n)),
            Value::Bytes(b) => {
                if let Some(Number::Int(n)) = parse_strict_numeric_string(&b) {
                    return Ok(Some(n));
                }
                if quiet {
                    return Ok(None);
                }
                let digits = b.trim_ascii_start();
                let sign = usize::from(digits.first() == Some(&b'-'));
                if digits.get(sign).is_none_or(|c| !c.is_ascii_digit()) {
                    let msg = "Cannot access offset of type string on string";
                    return Err(self.type_error(frames, msg));
                }
                let n = Value::Bytes(b.clone()).to_int(&self.heap);
                let msg = format!("Illegal string offset \"{}\"", lossy(&b));
                self.notice(frames, host, E_WARNING, msg);
                Ok(Some(n))
            }
            v @ (Value::Undefined | Value::Null | Value::Bool(_) | Value::Float(_)) => {
                if !quiet {
                    let msg = "String offset cast occurred".to_string();
                    self.notice(frames, host, E_WARNING, msg);
                } else if let Value::Float(f) = v {
                    self.check_float_to_int(frames, host, f);
                }
                Ok(Some(v.to_int(&self.heap)))
            }
            _ if quiet => Ok(None),
            other => {
                let given = given_type_name(&other, &self.heap);
                let msg = format!("Cannot access offset of type {given} on string");
                Err(self.type_error(frames, msg))
            }
        }
    }

    fn require_array_access(&mut self, frames: &[CallFrame], val: &Value) -> Res<ObjectId> {
        if let Value::Object(oid) = val
            && self.class_is_instance_of(&self.heap.object(*oid).class_name, b"ArrayAccess")
        {
            return Ok(*oid);
        }
        let class = given_type_name(val, &self.heap);
        Err(self.error(
            frames,
            format!("Cannot use object of type {class} as array"),
        ))
    }

    fn offset_call(
        &mut self,
        frames: &mut Vec<CallFrame>,
        oid: ObjectId,
        method: &[u8],
        args: &[&Value],
        host: &mut dyn Host,
    ) -> Res<Value> {
        let args = args
            .iter()
            .map(|v| match self.heap.clone_deref(v) {
                Value::Undefined => Value::Null,
                v => v,
            })
            .collect();
        self.call_object_method(frames, oid, method, args, host)
    }

    // --- Reading elements ---

    /// `container[key]`. Both operands are borrowed; the result is owned.
    pub(crate) fn read_element(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        container: &Value,
        key: &Value,
        mode: FetchMode,
    ) -> Res<Value> {
        let quiet = mode == FetchMode::Quiet;
        match container {
            Value::Array(id) => {
                let k = match self.heap.deref_value(key) {
                    Value::Int(n) => ArrayKey::Int(*n),
                    _ if quiet => self.offset_key(frames, host, key, &|t| {
                        format!("Cannot access offset of type {t} in isset or empty")
                    })?,
                    _ => self.array_offset(frames, host, key)?,
                };
                if let Some(v) = self.heap.array(*id).get(&k).cloned() {
                    return Ok(self.heap.clone_deref(&v));
                }
                if !quiet {
                    self.undefined_key(frames, host, &k);
                }
                Ok(Value::Null)
            }
            Value::Bytes(_) if mode == FetchMode::Modify => {
                Err(self.error(frames, "Cannot use assign-op operators with string offsets"))
            }
            Value::Bytes(b) => {
                let Some(at) = self.string_offset(frames, host, key, quiet)? else {
                    return Ok(Value::Null);
                };
                if let Some(c) = byte_at(b, at) {
                    return Ok(Value::Bytes(crate::value::PhpStr::from_byte(c)));
                }
                if quiet {
                    return Ok(Value::Null);
                }
                let msg = format!("Uninitialized string offset {at}");
                self.notice(frames, host, E_WARNING, msg);
                Ok(Value::bytes(&b""[..]))
            }
            Value::Object(_) | Value::Closure(_) | Value::Generator(_) | Value::WeakRef(_) => {
                let oid = self.require_array_access(frames, container)?;
                if quiet {
                    let known = self.offset_call(frames, oid, b"offsetexists", &[key], host)?;
                    let set = known.to_bool(&self.heap);
                    self.heap.release_value(&known);
                    if !set {
                        return Ok(Value::Null);
                    }
                }
                self.offset_call(frames, oid, b"offsetget", &[key], host)
            }
            other => {
                let null = matches!(other, Value::Null | Value::Undefined);
                match mode {
                    FetchMode::Quiet | FetchMode::List => {}
                    FetchMode::Modify if null => {
                        let k = self.array_offset(frames, host, key)?;
                        self.undefined_key(frames, host, &k);
                    }
                    FetchMode::Modify | FetchMode::Read => {
                        let on = match other {
                            Value::Bool(true) => "true".to_string(),
                            Value::Bool(false) => "false".to_string(),
                            _ => given_type_name(other, &self.heap),
                        };
                        let msg = format!("Trying to access array offset on {on}");
                        self.notice(frames, host, E_WARNING, msg);
                    }
                }
                Ok(Value::Null)
            }
        }
    }

    fn undefined_key(&mut self, frames: &[CallFrame], host: &mut dyn Host, key: &ArrayKey) {
        let msg = match key {
            ArrayKey::Int(n) => format!("Undefined array key {n}"),
            ArrayKey::Bytes(b) => format!("Undefined array key \"{}\"", lossy(b)),
        };
        self.notice(frames, host, E_WARNING, msg);
    }

    /// `isset(container[key])`, or `!empty(container[key])` with `non_empty`.
    pub(crate) fn isset_element(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        container: &Value,
        key: &Value,
        non_empty: bool,
    ) -> Res<bool> {
        if let Value::Object(_) = container {
            let oid = self.require_array_access(frames, container)?;
            let known = self.offset_call(frames, oid, b"offsetexists", &[key], host)?;
            let mut set = known.to_bool(&self.heap);
            self.heap.release_value(&known);
            if set && non_empty {
                let v = self.offset_call(frames, oid, b"offsetget", &[key], host)?;
                set = v.to_bool(&self.heap);
                self.heap.release_value(&v);
            }
            return Ok(set);
        }
        let v = self.read_element(frames, host, container, key, FetchMode::Quiet)?;
        let set = if non_empty {
            v.to_bool(&self.heap)
        } else {
            !matches!(v, Value::Null | Value::Undefined)
        };
        self.heap.release_value(&v);
        Ok(set)
    }

    // --- Locations ---

    /// Value stored at a location, as it is there (possibly a reference). Not to be cloned if it
    /// is a string, which can be long: writing to its offsets one by one would take a copy each.
    fn peek<'a>(&'a self, frames: &'a [CallFrame], held: &'a [Value], loc: &Loc) -> &'a Value {
        match loc {
            Loc::Slot(r) => &frames.last().expect("active frame").regs[r.0 as usize],
            Loc::Ref(rid) => self.heap.ref_val(*rid),
            Loc::Elem(id, k) => self.heap.array(*id).get(k).unwrap_or(&Value::Undefined),
            Loc::PropSlot(oid, slot) => self
                .heap
                .object(*oid)
                .slot(*slot)
                .unwrap_or(&Value::Undefined),
            Loc::Prop(oid, k) => self
                .heap
                .object(*oid)
                .get_prop(k)
                .unwrap_or(&Value::Undefined),
            Loc::Temp(i) => &held[*i],
        }
    }

    /// Value at a location for a decision on its type: a string is left out as an empty one.
    fn kind(&self, frames: &[CallFrame], held: &[Value], loc: &Loc) -> Value {
        match self.peek(frames, held, loc) {
            Value::Bytes(_) => Value::bytes(&b""[..]),
            v => v.clone(),
        }
    }

    /// Replace what is stored at a location, reference or not. Takes ownership of `val` and
    /// returns the old value.
    fn replace(
        &mut self,
        frames: &mut [CallFrame],
        held: &mut [Value],
        loc: &Loc,
        val: Value,
    ) -> Value {
        match loc {
            Loc::Slot(r) => std::mem::replace(
                &mut frames.last_mut().expect("active frame").regs[r.0 as usize],
                val,
            ),
            Loc::Ref(rid) => {
                let old = self.heap.take_ref_val(*rid);
                self.heap.set_ref_val(*rid, val);
                old
            }
            Loc::Elem(id, k) => self
                .heap
                .array_mut(*id)
                .insert(k.clone(), val)
                .unwrap_or(Value::Undefined),
            Loc::PropSlot(oid, slot) => self
                .heap
                .object_mut(*oid)
                .set_slot(*slot, val)
                .unwrap_or(Value::Undefined),
            Loc::Prop(oid, k) => self
                .heap
                .object_mut(*oid)
                .set_prop(k.clone(), val)
                .unwrap_or(Value::Undefined),
            Loc::Temp(i) => std::mem::replace(&mut held[*i], val),
        }
    }

    /// Follow a reference stored at `loc`.
    fn settle(&self, frames: &[CallFrame], held: &[Value], loc: Loc) -> Loc {
        match self.peek(frames, held, &loc) {
            Value::Ref(rid) => Loc::Ref(*rid),
            _ => loc,
        }
    }

    fn put(&mut self, frames: &mut [CallFrame], held: &mut [Value], loc: Loc, val: Value) {
        let loc = self.settle(frames, held, loc);
        let old = self.replace(frames, held, &loc, val);
        self.heap.release_value(&old);
    }

    /// Prepare the value at `loc` for writing inside it.
    fn open_container(
        &mut self,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        held: &mut [Value],
        loc: Loc,
    ) -> Res<Container> {
        let loc = self.settle(frames, held, loc);
        match self.kind(frames, held, &loc) {
            Value::Array(id) => {
                if self.heap.array_refcount(id) == 1 {
                    return Ok(Container::Array(id));
                }
                let bytes = self.array_copy_bytes(id);
                self.reserve_memory(frames, bytes)?;
                self.heap.retain_array(id);
                let own = self.heap.separate_array(id);
                let old = self.replace(frames, held, &loc, Value::Array(own));
                self.heap.release_value(&old);
                Ok(Container::Array(own))
            }
            v @ (Value::Undefined | Value::Null | Value::Bool(false)) => {
                if matches!(v, Value::Bool(_)) {
                    let msg = "Automatic conversion of false to array is deprecated";
                    self.notice(frames, host, E_DEPRECATED, msg.to_string());
                }
                let id = self.heap.alloc_array(PhpArray::new());
                self.replace(frames, held, &loc, Value::Array(id));
                Ok(Container::Array(id))
            }
            Value::Bytes(_) => Ok(Container::Str),
            v
            @ (Value::Object(_) | Value::Closure(_) | Value::Generator(_) | Value::WeakRef(_)) => {
                Ok(Container::Object(self.require_array_access(frames, &v)?))
            }
            _ => Err(self.error(frames, "Cannot use a scalar value as an array")),
        }
    }

    fn require_free_key(&mut self, frames: &[CallFrame], id: ArrayId) -> Res<()> {
        if self.heap.array(id).can_push() {
            return Ok(());
        }
        let msg = "Cannot add element to the array as the next element is already occupied";
        Err(self.error(frames, msg))
    }

    /// Location of an element that is itself about to be used as a container.
    fn descend(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        held: &mut Vec<Value>,
        loc: Loc,
        key: Option<&Value>,
    ) -> Res<Loc> {
        match self.open_container(frames, host, held, loc)? {
            Container::Array(id) => match key {
                Some(k) => {
                    let k = self.array_offset(frames, host, k)?;
                    Ok(Loc::Elem(id, k))
                }
                None => {
                    self.require_free_key(frames, id)?;
                    let k = self.heap.array_mut(id).push(Value::Null);
                    Ok(Loc::Elem(id, k))
                }
            },
            Container::Object(oid) => {
                self.heap.retain_object(oid);
                held.push(Value::Object(oid));
                let null = Value::Null;
                let args = [key.unwrap_or(&null)];
                let v = self.offset_call(frames, oid, b"offsetget", &args, host)?;
                if !v.is_heap_handle() || matches!(v, Value::Array(_)) {
                    let class = lossy(&self.heap.object(oid).class_name).into_owned();
                    let msg = format!(
                        "Indirect modification of overloaded element of {class} has no effect"
                    );
                    self.notice(frames, host, E_NOTICE, msg);
                }
                held.push(v);
                Ok(Loc::Temp(held.len() - 1))
            }
            Container::Str if key.is_none() => {
                Err(self.error(frames, "[] operator not supported for strings"))
            }
            Container::Str => Err(self.error(frames, "Cannot use string offset as an array")),
        }
    }

    /// Location and key of the innermost container of a path.
    fn walk<'p>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        held: &mut Vec<Value>,
        path: &'p ElemPath,
    ) -> Res<(Loc, Option<&'p Value>)> {
        let (last, prefix) = if path.append {
            (None, path.keys.as_slice())
        } else {
            let (last, prefix) = path.keys.split_last().expect("non-empty index path");
            (Some(last), prefix)
        };
        let mut loc = path.root.clone();
        for k in prefix {
            loc = self.descend(frames, host, held, loc, Some(k))?;
        }
        Ok((loc, last))
    }

    /// Run `op` with a scratch list of temporaries, then release them and the path's keys.
    fn with_path<T>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        path: ElemPath,
        op: impl FnOnce(&mut Self, &mut Vec<CallFrame>, &mut Vec<Value>, &ElemPath) -> Res<T>,
    ) -> Res<T> {
        let mut held = Vec::new();
        let res = op(self, frames, &mut held, &path);
        self.release_all(held);
        self.release_all(path.keys);
        res
    }

    // --- Writing elements ---

    /// `path = val`. Takes ownership of `val`; returns the value of the assignment, owned.
    pub(crate) fn assign_path(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        path: ElemPath,
        val: Value,
    ) -> Res<Value> {
        let res = self.with_path(frames, path, |vm, frames, held, path| {
            let (loc, last) = vm.walk(frames, host, held, path)?;
            match vm.open_container(frames, host, held, loc.clone())? {
                Container::Array(id) => {
                    match last {
                        Some(k) => {
                            let k = vm.array_offset(frames, host, k)?;
                            vm.heap.retain_value(&val);
                            vm.put(frames, held, Loc::Elem(id, k), val.clone());
                        }
                        None => {
                            vm.require_free_key(frames, id)?;
                            vm.heap.retain_value(&val);
                            vm.heap.array_mut(id).push(val.clone());
                        }
                    }
                    vm.heap.retain_value(&val);
                    Ok(val.clone())
                }
                Container::Object(oid) => {
                    let null = Value::Null;
                    let args = [last.unwrap_or(&null), &val];
                    vm.heap.retain_object(oid);
                    held.push(Value::Object(oid));
                    let r = vm.offset_call(frames, oid, b"offsetset", &args, host)?;
                    vm.heap.release_value(&r);
                    vm.heap.retain_value(&val);
                    Ok(val.clone())
                }
                Container::Str => match last {
                    Some(k) => vm.assign_string_offset(frames, host, held, loc, k, &val),
                    None => Err(vm.error(frames, "[] operator not supported for strings")),
                },
            }
        });
        self.heap.release_value(&val);
        res
    }

    fn assign_string_offset(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        held: &mut [Value],
        loc: Loc,
        key: &Value,
        val: &Value,
    ) -> Res<Value> {
        let at = self
            .string_offset(frames, host, key, false)?
            .expect("offset or error");
        self.heap.retain_value(val);
        let new = self.stringify(frames, val.clone(), host)?;
        let Some(&byte) = new.first() else {
            let msg = "Cannot assign an empty string to a string offset";
            return Err(self.error(frames, msg));
        };
        let loc = self.settle(frames, held, loc);
        let len = match self.peek(frames, held, &loc) {
            Value::Bytes(b) => b.len() as i64,
            _ => 0,
        };
        let pos = if at < 0 { at + len } else { at };
        if pos < 0 {
            let msg = format!("Illegal string offset {at}");
            self.notice(frames, host, E_WARNING, msg);
            return Ok(Value::Null);
        }
        if new.len() > 1 {
            let msg = "Only the first byte will be assigned to the string offset".to_string();
            self.notice(frames, host, E_WARNING, msg);
        }
        let pos = pos as usize;
        let shared = match self.peek(frames, held, &loc) {
            Value::Bytes(b) => b.is_shared(),
            _ => false,
        };
        let need = if shared {
            (pos + 1).max(len as usize)
        } else {
            (pos + 1).saturating_sub(len as usize)
        };
        if need > 0 {
            self.reserve_memory(frames, need)?;
        }
        let old = self.replace(frames, held, &loc, Value::Undefined);
        let mut text = match old {
            Value::Bytes(b) => b,
            other => {
                self.heap.release_value(&other);
                crate::value::PhpStr::empty()
            }
        };
        let buf = text.make_mut();
        if pos >= buf.len() {
            buf.resize(pos + 1, b' ');
        }
        buf[pos] = byte;
        self.replace(frames, held, &loc, Value::Bytes(text));
        Ok(Value::Bytes(crate::value::PhpStr::from_byte(byte)))
    }

    /// `path++` and `--path`.
    pub(crate) fn update_path(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        path: ElemPath,
        inc: bool,
        pre: bool,
    ) -> Res<Value> {
        self.with_path(frames, path, |vm, frames, held, path| {
            let (loc, last) = vm.walk(frames, host, held, path)?;
            let key = last.expect("updates have a key");
            match vm.open_container(frames, host, held, loc)? {
                Container::Array(id) => {
                    let k = vm.array_offset(frames, host, key)?;
                    let old = match vm.heap.array(id).get(&k).cloned() {
                        Some(v) => vm.heap.clone_deref(&v),
                        None => {
                            vm.undefined_key(frames, host, &k);
                            Value::Null
                        }
                    };
                    let (new, out) = vm.step_value(frames, host, old, inc, pre)?;
                    vm.put(frames, held, Loc::Elem(id, k), new);
                    Ok(out)
                }
                Container::Object(oid) => {
                    vm.heap.retain_object(oid);
                    held.push(Value::Object(oid));
                    let old = vm.offset_call(frames, oid, b"offsetget", &[key], host)?;
                    let (new, out) = vm.step_value(frames, host, old, inc, pre)?;
                    held.push(out.clone());
                    let r = vm.offset_call(frames, oid, b"offsetset", &[key, &new], host);
                    vm.heap.release_value(&new);
                    vm.heap.release_value(&r?);
                    vm.heap.retain_value(&out);
                    Ok(out)
                }
                Container::Str => {
                    Err(vm.error(frames, "Cannot increment/decrement string offsets"))
                }
            }
        })
    }

    /// Increment or decrement an owned value: `(new value, value of the expression)`, both owned.
    pub(crate) fn step_value(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        old: Value,
        inc: bool,
        pre: bool,
    ) -> Res<(Value, Value)> {
        let verb = if inc { "increment" } else { "decrement" };
        let noop = if inc { "Increment" } else { "Decrement" };
        let mut warning = None;
        let new = match &old {
            Value::Int(_) | Value::Float(_) => None,
            Value::Undefined | Value::Null => {
                if !inc {
                    warning = Some((
                        E_WARNING,
                        "Decrement on type null has no effect, this will change in the next major \
                         version of PHP"
                            .to_string(),
                    ));
                }
                None
            }
            Value::Bool(_) => {
                warning = Some((
                    E_WARNING,
                    format!(
                        "{noop} on type bool has no effect, this will change in the next major \
                         version of PHP"
                    ),
                ));
                None
            }
            Value::Bytes(b) if parse_strict_numeric_string(b).is_none() => {
                if inc && !b.is_empty() {
                    let msg = "Increment on non-numeric string is deprecated, use str_increment() instead";
                    warning = Some((E_DEPRECATED, msg.to_string()));
                    Some(Value::bytes(increment_string(b)))
                } else if b.is_empty() {
                    let what = if inc { "non-numeric" } else { "empty" };
                    let hint = if inc {
                        ", use str_increment() instead"
                    } else {
                        ""
                    };
                    let msg = if inc {
                        format!("{noop} on {what} string is deprecated{hint}")
                    } else {
                        format!("{noop} on {what} string is deprecated as non-numeric")
                    };
                    warning = Some((E_DEPRECATED, msg));
                    Some(if inc {
                        Value::bytes(&b"1"[..])
                    } else {
                        Value::Int(-1)
                    })
                } else {
                    let msg = "Decrement on non-numeric string has no effect and is deprecated";
                    warning = Some((E_DEPRECATED, msg.to_string()));
                    None
                }
            }
            Value::Bytes(_) => None,
            other => {
                let given = given_type_name(other, &self.heap);
                self.heap.release_value(&old);
                return Err(self.type_error(frames, format!("Cannot {verb} {given}")));
            }
        };
        if let Some((level, msg)) = warning {
            self.notice(frames, host, level, msg);
        }
        let new = new.unwrap_or_else(|| {
            if inc {
                old.php_inc(&self.heap)
            } else {
                old.php_dec(&self.heap)
            }
        });
        let out = match old {
            _ if pre => new.clone(),
            Value::Undefined => Value::Null,
            v => v,
        };
        Ok((new, out))
    }

    // --- References ---

    /// Cell shared with a location, creating it from the current value. Returns a new count.
    fn share(&mut self, frames: &mut [CallFrame], held: &mut [Value], loc: Loc) -> RefId {
        if let Loc::Ref(rid) = loc {
            self.heap.retain_ref(rid);
            return rid;
        }
        if let Value::Ref(rid) = *self.peek(frames, held, &loc) {
            self.heap.retain_ref(rid);
            return rid;
        }
        let cur = match self.replace(frames, held, &loc, Value::Undefined) {
            Value::Undefined => Value::Null,
            v => v,
        };
        let rid = self.heap.alloc_ref(cur);
        self.replace(frames, held, &loc, Value::Ref(rid));
        self.heap.retain_ref(rid);
        rid
    }

    /// Reference cell of the location a path leads to (`&$a[k][]`). Returns a new count.
    pub(crate) fn reference_path(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        path: ElemPath,
    ) -> Res<RefId> {
        self.with_path(frames, path, |vm, frames, held, path| {
            if path.keys.is_empty() && !path.append {
                return Ok(vm.share(frames, held, path.root.clone()));
            }
            let (loc, last) = vm.walk(frames, host, held, path)?;
            if let Value::Bytes(_) = {
                let loc = vm.settle(frames, held, loc.clone());
                vm.kind(frames, held, &loc)
            } {
                let msg = if last.is_some() {
                    "Cannot create references to/from string offsets"
                } else {
                    "[] operator not supported for strings"
                };
                return Err(vm.error(frames, msg));
            }
            let loc = vm.descend(frames, host, held, loc, last)?;
            Ok(vm.share(frames, held, loc))
        })
    }

    /// Make the element a path leads to an alias of `rid`, whose count is taken over.
    pub(crate) fn set_reference(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        path: ElemPath,
        rid: RefId,
    ) -> Res<()> {
        let res = self.with_path(frames, path, |vm, frames, held, path| {
            let loc = if path.keys.is_empty() && !path.append {
                path.root.clone()
            } else {
                let (loc, last) = vm.walk(frames, host, held, path)?;
                match vm.open_container(frames, host, held, loc)? {
                    Container::Array(id) => match last {
                        Some(k) => Loc::Elem(id, vm.array_offset(frames, host, k)?),
                        None => {
                            vm.require_free_key(frames, id)?;
                            let k = vm.heap.array_mut(id).push(Value::Null);
                            Loc::Elem(id, k)
                        }
                    },
                    Container::Object(_) => {
                        let msg = "Cannot assign by reference to an array dimension of an object";
                        return Err(vm.error(frames, msg));
                    }
                    Container::Str => {
                        let msg = "Cannot create references to/from string offsets";
                        return Err(vm.error(frames, msg));
                    }
                }
            };
            let old = vm.replace(frames, held, &loc, Value::Ref(rid));
            vm.heap.release_value(&old);
            Ok(())
        });
        if res.is_err() {
            self.heap.release_ref(rid);
        }
        res
    }

    /// `unset(path)`. Nothing is created on the way.
    pub(crate) fn unset_path(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        path: ElemPath,
    ) -> Res<()> {
        self.with_path(frames, path, |vm, frames, held, path| {
            let (last, prefix) = path.keys.split_last().expect("non-empty index path");
            let mut loc = path.root.clone();
            for k in prefix {
                let at = vm.settle(frames, held, loc.clone());
                match vm.kind(frames, held, &at) {
                    Value::Undefined | Value::Null | Value::Bool(false) => return Ok(()),
                    Value::Array(id) => {
                        let k = vm.array_offset(frames, host, k)?;
                        if vm.heap.array(id).get(&k).is_none() {
                            return Ok(());
                        }
                    }
                    Value::Bytes(_) => {
                        return Err(vm.error(frames, "Cannot unset string offsets"));
                    }
                    Value::Object(_) => {}
                    _ => {
                        let msg = "Cannot unset offset in a non-array variable";
                        return Err(vm.error(frames, msg));
                    }
                }
                loc = vm.descend(frames, host, held, loc, Some(k))?;
            }
            let at = vm.settle(frames, held, loc.clone());
            match vm.kind(frames, held, &at) {
                Value::Undefined | Value::Null => Ok(()),
                Value::Bool(false) => {
                    let msg = "Automatic conversion of false to array is deprecated";
                    vm.notice(frames, host, E_DEPRECATED, msg.to_string());
                    Ok(())
                }
                Value::Array(id) => {
                    let k = vm.offset_key(frames, host, last, &|t| {
                        format!("Cannot unset offset of type {t} on array")
                    })?;
                    if vm.heap.array(id).get(&k).is_none() {
                        return Ok(());
                    }
                    let Container::Array(id) = vm.open_container(frames, host, held, loc)? else {
                        return Ok(());
                    };
                    if let Some(old) = vm.heap.array_mut(id).remove(&k) {
                        vm.heap.release_value(&old);
                    }
                    Ok(())
                }
                Value::Bytes(_) => Err(vm.error(frames, "Cannot unset string offsets")),
                v if v.is_heap_handle() => {
                    let oid = vm.require_array_access(frames, &v)?;
                    vm.heap.retain_object(oid);
                    held.push(Value::Object(oid));
                    let r = vm.offset_call(frames, oid, b"offsetunset", &[last], host)?;
                    vm.heap.release_value(&r);
                    Ok(())
                }
                _ => Err(vm.error(frames, "Cannot unset offset in a non-array variable")),
            }
        })
    }

    // --- Properties ---

    fn lookup_prop(&self, frames: &[CallFrame], oid: ObjectId, name: &[u8]) -> PropLookup {
        let inst = self.heap.object(oid);
        let Some(layout) = &inst.layout else {
            return PropLookup::Undeclared;
        };
        if !layout.ancestor_privates.is_empty()
            && let Some(scope) = frames.last().and_then(|f| f.declaring_class.as_deref())
        {
            let scope_id = frames
                .last()
                .map_or(ClassId::NONE, |f| f.declaring_class_id);
            for &slot in &layout.ancestor_privates {
                let p = &layout.props[slot];
                if p.name == name
                    && ((scope_id != ClassId::NONE && scope_id == p.owner_class_id)
                        || scope.eq_ignore_ascii_case(&p.owner_class))
                {
                    return PropLookup::Declared(slot, Rc::clone(p));
                }
            }
        }
        let Some(&slot) = layout.plain_by_name.get(name) else {
            return PropLookup::Undeclared;
        };
        let p = &layout.props[slot];
        if self.can_access_member(frames, p.owner_class_id, &p.owner_class, p.visibility) {
            PropLookup::Declared(slot, Rc::clone(p))
        } else {
            PropLookup::Denied(Rc::clone(p))
        }
    }

    fn prop_write_kind(def: &RuntimePropDef) -> PropWriteKind {
        if def.is_readonly || def.set_visibility.is_some() {
            return PropWriteKind::Slow;
        }
        match &def.type_hint {
            None => PropWriteKind::Untyped,
            Some(TypeHint::Int) => PropWriteKind::Int,
            Some(TypeHint::Float) => PropWriteKind::Float,
            Some(TypeHint::Bool) => PropWriteKind::Bool,
            Some(TypeHint::String) => PropWriteKind::String,
            Some(_) => PropWriteKind::Slow,
        }
    }

    fn record_prop_ic(
        &mut self,
        site: Option<u64>,
        frames: &[CallFrame],
        class_id: ClassId,
        slot: usize,
        def: &RuntimePropDef,
    ) {
        let Some(site) = site else {
            return;
        };
        if class_id == ClassId::NONE {
            return;
        }
        let Some(frame) = frames.last() else {
            return;
        };
        if frame.declaring_class.is_some() && frame.declaring_class_id == ClassId::NONE {
            return;
        }
        if self.prop_ic.is_empty() {
            self.prop_ic = vec![PropIcEntry::EMPTY; PROP_IC_LEN];
        }
        let idx = ic_index(site, PROP_IC_BITS);
        self.prop_ic[idx] = PropIcEntry {
            site,
            class_id,
            scope_id: frame.declaring_class_id,
            slot: slot as u32,
            write_kind: Self::prop_write_kind(def),
        };
    }

    /// Inline-cached `PropGet` for constant property names.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_prop_get(
        &mut self,
        frames: &mut Vec<CallFrame>,
        unit: &Program,
        site: Option<u64>,
        dst: Reg,
        obj_reg: Reg,
        prop: NameRef,
        quiet: bool,
        host: &mut dyn Host,
    ) -> Res<()> {
        if let (NameRef::Const(cid), Some(site_tag)) = (prop, site) {
            if !self.prop_ic.is_empty()
                && let Some(frame) = frames.last()
                && let Value::Object(oid) = self.heap.deref_value(&frame.regs[obj_reg.0 as usize])
            {
                let oid = *oid;
                let scope_id = frame.declaring_class_id;
                let entry = self.prop_ic[ic_index(site_tag, PROP_IC_BITS)];
                if entry.site == site_tag && entry.scope_id == scope_id {
                    let inst = self.heap.object(oid);
                    if inst.class_id == entry.class_id
                        && let Some(v) = inst.slot(entry.slot as usize)
                        && !matches!(v, Value::Undefined)
                    {
                        let out = match v {
                            Value::Ref(rid) => {
                                let r = Value::Ref(*rid);
                                let v = self.heap.clone_deref(&r);
                                if matches!(v, Value::Undefined) {
                                    None
                                } else {
                                    Some(v)
                                }
                            }
                            v if !v.is_heap_handle() => Some(v.clone()),
                            v => {
                                let cloned = v.clone();
                                self.heap.retain_value(&cloned);
                                Some(cloned)
                            }
                        };
                        if let Some(out) = out {
                            self.write_temp(frames, dst, out);
                            return Ok(());
                        }
                    }
                }
            }
            let name = unit_bytes(unit, cid);
            let obj = self.read_deref(frames, obj_reg);
            let res = self.read_property_with_ic(frames, host, &obj, name, quiet, Some(site_tag));
            self.heap.release_value(&obj);
            self.write_temp(frames, dst, res?);
            return Ok(());
        }
        let name = self.name_bytes(frames, unit, prop, host)?;
        let obj = self.read_deref(frames, obj_reg);
        let res = self.read_property(frames, host, &obj, &name, quiet);
        self.heap.release_value(&obj);
        self.write_temp(frames, dst, res?);
        Ok(())
    }

    /// Inline-cached `PropSet` for constant property names.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_prop_set(
        &mut self,
        frames: &mut Vec<CallFrame>,
        unit: &Program,
        site: Option<u64>,
        dst: Reg,
        obj_reg: Reg,
        prop: NameRef,
        val_reg: Reg,
        host: &mut dyn Host,
    ) -> Res<()> {
        if let (NameRef::Const(cid), Some(site_tag)) = (prop, site) {
            if !self.prop_ic.is_empty()
                && let Some(frame) = frames.last()
                && let Value::Object(oid) = self.heap.deref_value(&frame.regs[obj_reg.0 as usize])
            {
                let oid = *oid;
                let scope_id = frame.declaring_class_id;
                let entry = self.prop_ic[ic_index(site_tag, PROP_IC_BITS)];
                if entry.site == site_tag
                    && entry.scope_id == scope_id
                    && entry.write_kind != PropWriteKind::Slow
                {
                    let inst = self.heap.object(oid);
                    if inst.class_id == entry.class_id
                        && matches!(
                            inst.slot(entry.slot as usize),
                            Some(v) if !matches!(v, Value::Ref(_))
                        )
                    {
                        let val_peek = self.heap.deref_value(&frame.regs[val_reg.0 as usize]);
                        let type_ok = match entry.write_kind {
                            PropWriteKind::Untyped => true,
                            PropWriteKind::Int => matches!(val_peek, Value::Int(_)),
                            PropWriteKind::Float => matches!(val_peek, Value::Float(_)),
                            PropWriteKind::Bool => matches!(val_peek, Value::Bool(_)),
                            PropWriteKind::String => matches!(val_peek, Value::Bytes(_)),
                            PropWriteKind::Slow => false,
                        };
                        if type_ok {
                            let val = self.take_temp(frames, val_reg);
                            if val.is_heap_handle() {
                                self.heap.retain_value(&val);
                            }
                            let old = self
                                .heap
                                .object_mut(oid)
                                .set_slot(entry.slot as usize, val.clone());
                            if let Some(old) = old
                                && old.is_heap_handle()
                            {
                                self.heap.release_value(&old);
                            }
                            self.write_temp(frames, dst, val);
                            return Ok(());
                        }
                    }
                }
            }
            let name = unit_bytes(unit, cid);
            let obj = self.read_deref(frames, obj_reg);
            let val = self.take_temp(frames, val_reg);
            let res = self.assign_property_with_ic(frames, host, &obj, name, val, Some(site_tag));
            self.heap.release_value(&obj);
            self.write_temp(frames, dst, res?);
            return Ok(());
        }
        let name = self.name_bytes(frames, unit, prop, host)?;
        let obj = self.read_deref(frames, obj_reg);
        let val = self.take_temp(frames, val_reg);
        let res = self.assign_property(frames, host, &obj, &name, val);
        self.heap.release_value(&obj);
        self.write_temp(frames, dst, res?);
        Ok(())
    }

    /// Call `__get()` and the like, unless this very access already runs inside such a call.
    fn call_magic(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        oid: ObjectId,
        kind: Magic,
        name: &[u8],
        val: Option<&Value>,
    ) -> Res<Option<Value>> {
        let method: &[u8] = match kind {
            Magic::Get => b"__get",
            Magic::Set => b"__set",
            Magic::Isset => b"__isset",
            Magic::Unset => b"__unset",
        };
        let cname = self.heap.object(oid).class_name.clone();
        let Some(m) = self.find_method(&normalize_class_name(&cname), method) else {
            return Ok(None);
        };
        let guard = (oid, kind, name.to_vec());
        if !self.magic_guards.insert(guard.clone()) {
            return Ok(None);
        }
        let mut args = vec![Value::bytes(name)];
        args.extend(val.map(|v| self.heap.clone_deref(v)));
        self.heap.retain_object(oid);
        let res = self.invoke_method_returning_value(frames, m, Some(oid), cname, args, host);
        self.magic_guards.remove(&guard);
        self.heap.release_object(oid);
        res.map(Some)
    }

    fn denied(&mut self, frames: &[CallFrame], oid: ObjectId, def: &RuntimePropDef) -> Diagnostic {
        let msg = format!(
            "Cannot access {} property {}::${}",
            visibility_name(def.visibility),
            lossy(&self.heap.object(oid).class_name),
            lossy(&def.name)
        );
        self.error(frames, msg)
    }

    fn check_prop_name(&mut self, frames: &[CallFrame], name: &[u8]) -> Res<()> {
        match name.first() {
            Some(0) => Err(self.error(frames, "Cannot access property starting with \"\\0\"")),
            _ => Ok(()),
        }
    }

    /// `$obj->name`. The operand is borrowed; the result is owned.
    pub(crate) fn read_property(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        quiet: bool,
    ) -> Res<Value> {
        self.read_property_with_ic(frames, host, obj, name, quiet, None)
    }

    fn read_property_with_ic(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        quiet: bool,
        ic_site: Option<u64>,
    ) -> Res<Value> {
        let oid = match obj {
            Value::Object(oid) => *oid,
            Value::Closure(_) if !quiet => {
                return Err(self.error(frames, "Closure object cannot have properties"));
            }
            _ if quiet => return Ok(Value::Null),
            Value::Generator(_) | Value::WeakRef(_) => {
                let class = given_type_name(obj, &self.heap);
                let msg = format!("Undefined property: {class}::${}", lossy(name));
                self.notice(frames, host, E_WARNING, msg);
                return Ok(Value::Null);
            }
            other => {
                let on = match other {
                    Value::Bool(b) => b.to_string(),
                    _ => given_type_name(other, &self.heap),
                };
                let msg = format!("Attempt to read property \"{}\" on {on}", lossy(name));
                self.notice(frames, host, E_WARNING, msg);
                return Ok(Value::Null);
            }
        };
        self.check_prop_name(frames, name)?;
        let found = self.lookup_prop(frames, oid, name);
        let mut unset = true;
        let stored = match &found {
            PropLookup::Declared(slot, def) => {
                let class_id = self.heap.object(oid).class_id;
                self.record_prop_ic(ic_site, frames, class_id, *slot, def);
                self.heap.object(oid).slot(*slot).cloned()
            }
            PropLookup::Undeclared => self.heap.object(oid).get_prop(name).cloned(),
            PropLookup::Denied(_) => None,
        };
        if let Some(v) = stored {
            match self.heap.clone_deref(&v) {
                Value::Undefined => unset = false,
                v => return Ok(v),
            }
        }
        // `__get()` stands in for properties that were never declared, are out of reach, or have
        // been unset, but not for typed ones that are still waiting for their first value.
        if unset {
            if quiet {
                let known = self.call_magic(frames, host, oid, Magic::Isset, name, None)?;
                if let Some(v) = known {
                    let set = v.to_bool(&self.heap);
                    self.heap.release_value(&v);
                    if !set {
                        return Ok(Value::Null);
                    }
                }
            }
            if let Some(v) = self.call_magic(frames, host, oid, Magic::Get, name, None)? {
                return Ok(v);
            }
        }
        if quiet {
            return Ok(Value::Null);
        }
        match found {
            PropLookup::Denied(def) => Err(self.denied(frames, oid, &def)),
            PropLookup::Declared(_, def) if def.type_hint.is_some() => {
                let msg = format!(
                    "Typed property {}::${} must not be accessed before initialization",
                    lossy(&def.owner_class),
                    lossy(name)
                );
                Err(self.error(frames, msg))
            }
            _ => {
                let class = lossy(&self.heap.object(oid).class_name).into_owned();
                let msg = format!("Undefined property: {class}::${}", lossy(name));
                self.notice(frames, host, E_WARNING, msg);
                Ok(Value::Null)
            }
        }
    }

    /// `isset($obj->name)`, or `!empty($obj->name)` with `non_empty`.
    pub(crate) fn isset_property(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        non_empty: bool,
    ) -> Res<bool> {
        let Value::Object(oid) = *obj else {
            return Ok(false);
        };
        if name.first() != Some(&0) {
            let found = self.lookup_prop(frames, oid, name);
            let stored = match &found {
                PropLookup::Declared(slot, _) => self.heap.object(oid).slot(*slot),
                PropLookup::Undeclared => self.heap.object(oid).get_prop(name),
                PropLookup::Denied(_) => None,
            };
            if let Some(v) = stored {
                let v = self.heap.deref_value(v);
                return Ok(if non_empty {
                    v.to_bool(&self.heap)
                } else {
                    !matches!(v, Value::Null | Value::Undefined)
                });
            }
        }
        let Some(v) = self.call_magic(frames, host, oid, Magic::Isset, name, None)? else {
            return Ok(false);
        };
        let set = v.to_bool(&self.heap);
        self.heap.release_value(&v);
        if !(set && non_empty) {
            return Ok(set);
        }
        let v = self
            .call_magic(frames, host, oid, Magic::Get, name, None)?
            .unwrap_or(Value::Null);
        let truthy = v.to_bool(&self.heap);
        self.heap.release_value(&v);
        Ok(truthy)
    }

    fn scope_name(frames: &[CallFrame]) -> String {
        match frames.last().and_then(|f| f.declaring_class.as_deref()) {
            Some(c) => format!("scope {}", lossy(c)),
            None => "global scope".to_string(),
        }
    }

    /// Whether the innermost frames are running `__clone()` on `oid`, which may set readonly
    /// properties again.
    fn is_cloning(&self, frames: &[CallFrame], oid: ObjectId) -> bool {
        self.cloning == Some(oid)
            || frames
                .iter()
                .rev()
                .filter_map(|f| f.ctor_return_obj)
                .any(|n| n.is_clone && n.oid == oid)
    }

    /// Fail if the current scope may not write a declared property. `verb` is "modify" or "unset".
    fn check_writable(
        &mut self,
        frames: &[CallFrame],
        oid: ObjectId,
        slot: usize,
        def: &RuntimePropDef,
        verb: &str,
    ) -> Res<()> {
        if def.is_readonly {
            let initialized = self
                .heap
                .object(oid)
                .slot(slot)
                .is_some_and(|v| !matches!(self.heap.deref_value(v), Value::Undefined));
            if initialized && !self.is_cloning(frames, oid) {
                let class = lossy(&def.owner_class);
                let name = lossy(&def.name);
                let msg = format!("Cannot {verb} readonly property {class}::${name}");
                return Err(self.error(frames, msg));
            }
        }
        let set = match def.set_visibility {
            Some(v) => v,
            None if def.is_readonly => Visibility::Protected,
            None => return Ok(()),
        };
        if self.can_access_member(frames, def.owner_class_id, &def.owner_class, set) {
            return Ok(());
        }
        let class = lossy(&def.owner_class);
        let name = lossy(&def.name);
        let readonly = if def.is_readonly { " readonly" } else { "" };
        let msg = format!(
            "Cannot {verb} {}(set){readonly} property {class}::${name} from {}",
            visibility_name(set),
            Self::scope_name(frames)
        );
        Err(self.error(frames, msg))
    }

    /// Fail, or complain, about adding a property that the class does not declare.
    fn check_dynamic(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        oid: ObjectId,
        name: &[u8],
    ) -> Res<()> {
        let class = self.heap.object(oid).class_name.clone();
        let mut key = normalize_class_name(&class);
        let Some(cdef) = self.classes.get(&key) else {
            return Ok(());
        };
        if cdef.kind == ClassKind::Enum || cdef.is_readonly {
            let msg = format!(
                "Cannot create dynamic property {}::${}",
                lossy(&class),
                lossy(name)
            );
            return Err(self.error(frames, msg));
        }
        // Built-in classes written in PHP know what they do, but `__set()` acts for the script.
        let on_its_own = |f: &CallFrame| {
            self.is_internal(f.func_ref.unit) && !self.chunk(f.func_ref).name.ends_with(b"::__set")
        };
        if frames.last().is_some_and(on_its_own) {
            return Ok(());
        }
        for _ in 0..256 {
            if key == "stdclass" {
                return Ok(());
            }
            let Some(c) = self.classes.get(&key) else {
                break;
            };
            let allowed = |n: &[u8]| n.eq_ignore_ascii_case(b"AllowDynamicProperties");
            if c.attributes.iter().any(|a| allowed(&a.name)) {
                return Ok(());
            }
            match &c.parent {
                Some(p) => key = normalize_class_name(p),
                None => break,
            }
        }
        let msg = format!(
            "Creation of dynamic property {}::${} is deprecated",
            lossy(&class),
            lossy(name)
        );
        self.notice(frames, host, E_DEPRECATED, msg);
        Ok(())
    }

    /// Convert an owned value to a property's type.
    pub(crate) fn coerce_property(
        &mut self,
        frames: &[CallFrame],
        def: &RuntimePropDef,
        val: Value,
    ) -> Res<Value> {
        let Some(hint) = &def.type_hint else {
            return Ok(val);
        };
        let strict = frames
            .last()
            .is_some_and(|f| self.chunk(f.func_ref).strict_types);
        let owner = Some(def.owner_class.as_slice());
        if let Some(v) = self.coerce_typed(&val, hint, strict, owner, owner) {
            self.heap.retain_value(&v);
            self.heap.release_value(&val);
            return Ok(v);
        }
        let msg = format!(
            "Cannot assign {} to property {}::${} of type {}",
            given_type_name(&val, &self.heap),
            lossy(&def.owner_class),
            lossy(&def.name),
            type_hint_display(hint)
        );
        self.heap.release_value(&val);
        Err(self.type_error(frames, msg))
    }

    /// `$obj->name = val`. Takes ownership of `val`; returns the value of the assignment, owned.
    pub(crate) fn assign_property(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        val: Value,
    ) -> Res<Value> {
        self.assign_property_with_ic(frames, host, obj, name, val, None)
    }

    fn assign_property_with_ic(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        val: Value,
        ic_site: Option<u64>,
    ) -> Res<Value> {
        let res = self.prepare_assign(frames, host, obj, name, &val, ic_site);
        let target = match res {
            Ok(t) => t,
            Err(diag) => {
                self.heap.release_value(&val);
                return Err(diag);
            }
        };
        let Some((oid, declared)) = target else {
            return Ok(val);
        };
        let (loc, val) = match declared {
            Some((slot, def)) => {
                let val = self.coerce_property(frames, &def, val)?;
                (Loc::PropSlot(oid, slot), val)
            }
            None => (Loc::Prop(oid, name.to_vec()), val),
        };
        if let Err(diag) = self.reserve_copy(frames, &val) {
            self.heap.release_value(&val);
            return Err(diag);
        }
        self.heap.retain_value(&val);
        self.put(frames, &mut [], loc, val.clone());
        Ok(val)
    }

    /// Checks before an assignment; `None` if `__set()` has taken care of it.
    #[allow(clippy::type_complexity)]
    fn prepare_assign(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        val: &Value,
        ic_site: Option<u64>,
    ) -> Res<Option<(ObjectId, Option<(usize, Rc<RuntimePropDef>)>)>> {
        let Value::Object(oid) = *obj else {
            return Err(self.not_an_object(frames, obj, "assign", name));
        };
        self.check_prop_name(frames, name)?;
        let found = self.lookup_prop(frames, oid, name);
        let exists = match &found {
            PropLookup::Declared(slot, _) => self.heap.object(oid).slot(*slot).is_some(),
            PropLookup::Undeclared => self.heap.object(oid).contains_prop(name),
            PropLookup::Denied(_) => false,
        };
        if matches!(found, PropLookup::Denied(_)) || !exists {
            let handled = self.call_magic(frames, host, oid, Magic::Set, name, Some(val))?;
            if let Some(v) = handled {
                self.heap.release_value(&v);
                return Ok(None);
            }
        }
        match found {
            PropLookup::Denied(def) => Err(self.denied(frames, oid, &def)),
            PropLookup::Declared(slot, def) => {
                self.check_writable(frames, oid, slot, &def, "modify")?;
                let class_id = self.heap.object(oid).class_id;
                self.record_prop_ic(ic_site, frames, class_id, slot, &def);
                Ok(Some((oid, Some((slot, def)))))
            }
            PropLookup::Undeclared => {
                if exists {
                    self.check_enum_case(frames, oid, name)?;
                } else {
                    self.check_dynamic(frames, host, oid, name)?;
                }
                Ok(Some((oid, None)))
            }
        }
    }

    /// `name` and `value` of enum cases have no declaration but cannot be changed.
    fn check_enum_case(&mut self, frames: &[CallFrame], oid: ObjectId, name: &[u8]) -> Res<()> {
        let class = self.heap.object(oid).class_name.clone();
        let is_enum = self
            .class_def(&class)
            .is_some_and(|c| c.kind == ClassKind::Enum);
        if !is_enum {
            return Ok(());
        }
        let msg = format!(
            "Cannot modify readonly property {}::${}",
            lossy(&class),
            lossy(name)
        );
        Err(self.error(frames, msg))
    }

    fn not_an_object(
        &mut self,
        frames: &[CallFrame],
        val: &Value,
        verb: &str,
        name: &[u8],
    ) -> Diagnostic {
        let on = match val {
            Value::Closure(_) => {
                return self.error(frames, "Closure object cannot have properties");
            }
            Value::Bool(b) => b.to_string(),
            _ => given_type_name(val, &self.heap),
        };
        let msg = format!("Attempt to {verb} property \"{}\" on {on}", lossy(name));
        self.error(frames, msg)
    }

    /// `$obj->name++` and `--$obj->name`.
    pub(crate) fn update_property(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        inc: bool,
        pre: bool,
    ) -> Res<Value> {
        let Value::Object(oid) = *obj else {
            return Err(self.not_an_object(frames, obj, "increment/decrement", name));
        };
        let class = normalize_class_name(&self.heap.object(oid).class_name);
        let creates = matches!(self.lookup_prop(frames, oid, name), PropLookup::Undeclared)
            && !self.heap.object(oid).contains_prop(name)
            && self.find_method(&class, b"__get").is_none();
        if creates {
            self.check_dynamic(frames, host, oid, name)?;
        }
        let old = self.read_property(frames, host, obj, name, false)?;
        let (new, out) = self.step_value(frames, host, old, inc, pre)?;
        if creates {
            self.put(frames, &mut [], Loc::Prop(oid, name.to_vec()), new);
            return Ok(out);
        }
        // An integer property cannot hold the float that leaving the integer range produces.
        if let (Value::Float(_), PropLookup::Declared(_, def)) =
            (&new, self.lookup_prop(frames, oid, name))
            && def.type_hint == Some(TypeHint::Int)
        {
            let (verb, bound) = if inc {
                ("increment", "maximal")
            } else {
                ("decrement", "minimal")
            };
            let msg = format!(
                "Cannot {verb} property {}::${} of type int past its {bound} value",
                lossy(&def.owner_class),
                lossy(name)
            );
            return Err(self.type_error(frames, msg));
        }
        match self.assign_property(frames, host, obj, name, new) {
            Ok(v) if pre => Ok(v),
            Ok(v) => {
                self.heap.release_value(&v);
                Ok(out)
            }
            Err(diag) => {
                if !pre {
                    self.heap.release_value(&out);
                }
                Err(diag)
            }
        }
    }

    /// `unset($obj->name)`.
    pub(crate) fn unset_property(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
    ) -> Res<()> {
        let Value::Object(oid) = *obj else {
            return Ok(());
        };
        if name.first() == Some(&0) {
            if let Some(v) = self.call_magic(frames, host, oid, Magic::Unset, name, None)? {
                self.heap.release_value(&v);
                return Ok(());
            }
            return self.check_prop_name(frames, name);
        }
        let found = self.lookup_prop(frames, oid, name);
        let exists = match &found {
            PropLookup::Declared(slot, _) => self.heap.object(oid).slot(*slot).is_some(),
            PropLookup::Undeclared => self.heap.object(oid).contains_prop(name),
            PropLookup::Denied(_) => false,
        };
        if matches!(found, PropLookup::Denied(_)) || !exists {
            if let Some(v) = self.call_magic(frames, host, oid, Magic::Unset, name, None)? {
                self.heap.release_value(&v);
                return Ok(());
            }
            return match found {
                PropLookup::Denied(def) => Err(self.denied(frames, oid, &def)),
                _ => Ok(()),
            };
        }
        match &found {
            PropLookup::Declared(slot, def) => {
                self.check_writable(frames, oid, *slot, def, "unset")?
            }
            _ => self.check_enum_case(frames, oid, name)?,
        }
        let old = match &found {
            PropLookup::Declared(slot, _) => self.heap.object_mut(oid).take_slot(*slot),
            _ => self.heap.object_mut(oid).remove_prop(name),
        };
        if let Some(old) = old {
            self.heap.release_value(&old);
        }
        Ok(())
    }

    /// Location of a property for a write inside its value (`$obj->name[k] = v`) or a reference.
    pub(crate) fn property_root(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: &Value,
        name: &[u8],
        into_array: bool,
    ) -> Res<Result<Loc, Value>> {
        let Value::Object(oid) = *obj else {
            return Err(self.not_an_object(frames, obj, "modify", name));
        };
        self.check_prop_name(frames, name)?;
        let found = self.lookup_prop(frames, oid, name);
        let cur = match &found {
            PropLookup::Declared(slot, _) => self.heap.object(oid).slot(*slot).cloned(),
            PropLookup::Undeclared => self.heap.object(oid).get_prop(name).cloned(),
            PropLookup::Denied(_) => None,
        };
        if matches!(found, PropLookup::Denied(_)) || cur.is_none() {
            if let Some(v) = self.call_magic(frames, host, oid, Magic::Get, name, None)? {
                if !v.is_heap_handle() || matches!(v, Value::Array(_)) {
                    let msg = format!(
                        "Indirect modification of overloaded property {}::${} has no effect",
                        lossy(&self.heap.object(oid).class_name),
                        lossy(name)
                    );
                    self.notice(frames, host, E_NOTICE, msg);
                }
                return Ok(Err(v));
            }
            if let PropLookup::Denied(def) = found {
                return Err(self.denied(frames, oid, &def));
            }
        }
        let cur = cur.map(|v| self.heap.deref_value(&v).clone());
        let is_object = cur
            .as_ref()
            .is_some_and(|v| v.is_heap_handle() && !matches!(v, Value::Array(_)));
        let loc = match &found {
            PropLookup::Declared(slot, def) => {
                let restricted = def.is_readonly || def.set_visibility.is_some();
                let writable = def.set_visibility.is_none_or(|v| {
                    self.can_access_member(frames, def.owner_class_id, &def.owner_class, v)
                });
                if restricted && is_object && into_array {
                    let v = cur.expect("an object");
                    self.heap.retain_value(&v);
                    return Ok(Err(v));
                }
                if (def.is_readonly && !self.is_cloning(frames, oid)) || !writable {
                    let what = if def.is_readonly {
                        "readonly".to_string()
                    } else {
                        let set = def.set_visibility.unwrap_or(def.visibility);
                        format!("{}(set)", visibility_name(set))
                    };
                    let from = if def.is_readonly {
                        String::new()
                    } else {
                        format!(" from {}", Self::scope_name(frames))
                    };
                    let msg = format!(
                        "Cannot indirectly modify {what} property {}::${}{from}",
                        lossy(&def.owner_class),
                        lossy(name)
                    );
                    return Err(self.error(frames, msg));
                }
                let empty = matches!(cur, None | Some(Value::Undefined | Value::Null));
                if let Some(hint) = &def.type_hint
                    && empty
                {
                    let class = lossy(&def.owner_class).into_owned();
                    let uninitialized = !matches!(cur, Some(Value::Null));
                    if into_array && !allows_array(hint) {
                        let msg = format!(
                            "Cannot auto-initialize an array inside property {class}::${} of type {}",
                            lossy(name),
                            type_hint_display(hint)
                        );
                        return Err(self.type_error(frames, msg));
                    }
                    let nullable = matches!(hint, TypeHint::Nullable(_) | TypeHint::Mixed);
                    if !into_array && uninitialized && !nullable {
                        let msg = format!(
                            "Cannot access uninitialized non-nullable property {class}::${} by reference",
                            lossy(name)
                        );
                        return Err(self.error(frames, msg));
                    }
                }
                Loc::PropSlot(oid, *slot)
            }
            _ => {
                if cur.is_none() {
                    self.check_dynamic(frames, host, oid, name)?;
                } else if !is_object {
                    self.check_enum_case(frames, oid, name)?;
                }
                Loc::Prop(oid, name.to_vec())
            }
        };
        Ok(Ok(loc))
    }

    /// Run a path operation that starts at a property.
    pub(crate) fn with_property_path<T>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        obj: Value,
        name: &[u8],
        op: impl FnOnce(&mut Self, &mut Vec<CallFrame>, &mut dyn Host, Loc) -> Res<T>,
        into_array: bool,
    ) -> Res<T> {
        let res = match self.property_root(frames, host, &obj, name, into_array) {
            Ok(Ok(loc)) => op(self, frames, host, loc),
            Ok(Err(temp)) => {
                // Not a place: work on a cell that is dropped afterwards.
                let cell = self.heap.alloc_ref(temp);
                let res = op(self, frames, host, Loc::Ref(cell));
                self.heap.release_ref(cell);
                res
            }
            Err(diag) => Err(diag),
        };
        self.heap.release_value(&obj);
        res
    }
}

fn byte_at(b: &[u8], at: i64) -> Option<u8> {
    let pos = if at < 0 { at + b.len() as i64 } else { at };
    usize::try_from(pos).ok().and_then(|p| b.get(p)).copied()
}

/// Perl-style string increment: `"az"` becomes `"ba"`, `"Zz"` becomes `"AAa"`.
pub(crate) fn increment_string(s: &[u8]) -> Vec<u8> {
    let mut out = s.to_vec();
    let mut carry = None;
    for c in out.iter_mut().rev() {
        let (next, wrapped) = match *c {
            b'z' => (b'a', Some(b'a')),
            b'Z' => (b'A', Some(b'A')),
            b'9' => (b'0', Some(b'1')),
            b'a'..=b'y' | b'A'..=b'Y' | b'0'..=b'8' => (*c + 1, None),
            _ => {
                carry = None;
                break;
            }
        };
        *c = next;
        carry = wrapped;
        if carry.is_none() {
            break;
        }
    }
    if let Some(c) = carry {
        out.insert(0, c);
    }
    out
}
