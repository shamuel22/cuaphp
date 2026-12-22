use std::path::{Path, PathBuf};

use crate::bytecode::{CallSpec, ClassKind, TypeHint, UnitId, Visibility};
use crate::heap::{ArrayKey, ObjectId, ObjectInstance, PhpArray, normalize_class_name};
use crate::host::{Diagnostic, Host};
use crate::json::{JSON_THROW_ON_ERROR, array_is_list, json_decode, json_encode_with_classes};
use crate::value::{Value, type_hint_display};
use crate::vm::{CallFrame, E_WARNING, PhpError, Vm};

/// Result of a built-in function or method call that may either return a value,
/// throw a catchable PHP exception, or abort with a runtime diagnostic.
pub(crate) enum BuiltinOutcome {
    Value(Value),
    Throw(ObjectId),
    /// No built-in function or method of that name exists.
    Undefined,
}

/// Largest single string a built-in may produce from script-controlled sizes.
const MAX_BUILTIN_STRING: usize = 64 * 1024 * 1024;
/// Longest string built when there is no memory limit.
const MAX_UNLIMITED_STRING: usize = 1 << 31;

impl Vm {
    pub(crate) fn try_construct_builtin_object(
        &mut self,
        class_name: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        let key = normalize_class_name(class_name);
        self.check_trial_object(&key)?;
        if let Some(res) = self.construct_date_object(&key, spec, frames, unit_id, line) {
            return Ok(Some(res));
        }
        if let Some(res) = self.construct_dom_object(&key) {
            return Ok(Some(res));
        }
        match key.as_str() {
            "pdo" => {
                let out = self.construct_pdo(spec, frames, unit_id, line);
                self.after_wait(frames)?;
                Ok(Some(out))
            }
            "stdclass" => {
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: b"stdClass".to_vec(),
                    prop_order: Vec::new(),
                    props: crate::tables::PropMap::new(),
                    destroyed: false,
                });
                Ok(Some(BuiltinOutcome::Value(Value::Object(oid))))
            }
            "arrayobject" => {
                let arr_val = if let Some(first) = spec.args.first() {
                    let v = self.read_deref(frames, first.reg);
                    if matches!(v, Value::Array(_)) {
                        v
                    } else {
                        self.heap.release_value(&v);
                        Value::Array(self.heap.alloc_array(PhpArray::new()))
                    }
                } else {
                    Value::Array(self.heap.alloc_array(PhpArray::new()))
                };
                let mut props = crate::tables::PropMap::new();
                props.insert(b"__items".to_vec(), arr_val);
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: b"ArrayObject".to_vec(),
                    prop_order: vec![b"__items".to_vec()],
                    props,
                    destroyed: false,
                });
                Ok(Some(BuiltinOutcome::Value(Value::Object(oid))))
            }
            "splstack" | "splqueue" => {
                let canonical = if key == "splstack" {
                    b"SplStack".to_vec()
                } else {
                    b"SplQueue".to_vec()
                };
                let arr_val = Value::Array(self.heap.alloc_array(PhpArray::new()));
                let mut props = crate::tables::PropMap::new();
                props.insert(b"__items".to_vec(), arr_val);
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: canonical,
                    prop_order: vec![b"__items".to_vec()],
                    props,
                    destroyed: false,
                });
                Ok(Some(BuiltinOutcome::Value(Value::Object(oid))))
            }
            "reflectionclass" => {
                let Some(first) = spec.args.first() else {
                    let exc = self.alloc_exc(
                        b"ArgumentCountError",
                        "ReflectionClass::__construct() expects exactly 1 argument".to_string(),
                        unit_id,
                        line,
                    );
                    return Ok(Some(BuiltinOutcome::Throw(exc)));
                };
                let arg = self.read_deref(frames, first.reg);
                let target_name = match &arg {
                    Value::Object(oid) => self.heap.object(*oid).class_name.clone(),
                    Value::Bytes(b) => b.strip_prefix(b"\\").unwrap_or(b).to_vec(),
                    _ => {
                        self.heap.release_value(&arg);
                        let exc = self.alloc_exc(
                            b"TypeError",
                            "ReflectionClass::__construct(): Argument #1 must be of type object|string"
                                .to_string(),
                            unit_id,
                            line,
                        );
                        return Ok(Some(BuiltinOutcome::Throw(exc)));
                    }
                };
                self.heap.release_value(&arg);
                if !self.ensure_class_loaded(frames, &target_name, host)? {
                    let exc = self.alloc_exc(
                        b"ReflectionException",
                        format!(
                            "Class \"{}\" does not exist",
                            String::from_utf8_lossy(&target_name)
                        ),
                        unit_id,
                        line,
                    );
                    return Ok(Some(BuiltinOutcome::Throw(exc)));
                }
                let canonical = self
                    .classes
                    .get(&normalize_class_name(&target_name))
                    .map_or(target_name, |c| c.name.clone());
                let mut props = crate::tables::PropMap::new();
                props.insert(b"__class".to_vec(), Value::Bytes(canonical));
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: b"ReflectionClass".to_vec(),
                    prop_order: vec![b"__class".to_vec()],
                    props,
                    destroyed: false,
                });
                Ok(Some(BuiltinOutcome::Value(Value::Object(oid))))
            }
            _ => Ok(None),
        }
    }

    /// Call a method of a natively implemented class. `Ok(None)` means the class has no such
    /// method (or is not a native class at all), which the VM reports as an `Error`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_call_builtin_object_method(
        &mut self,
        oid: ObjectId,
        cname: &[u8],
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        let outcome =
            self.dispatch_builtin_method(oid, cname, mlower, spec, frames, host, unit_id, line)?;
        Ok(outcome.filter(|o| !matches!(o, BuiltinOutcome::Undefined)))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_builtin_method(
        &mut self,
        oid: ObjectId,
        cname: &[u8],
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        let ckey = normalize_class_name(cname);
        if let Some(res) = self.call_date_object_method(oid, &ckey, mlower, spec, frames) {
            return Ok(Some(res));
        }
        if let Some(res) = self.call_dom_object_method(oid, &ckey, mlower, spec, frames) {
            return Ok(Some(res));
        }
        match ckey.as_str() {
            "pdo" => {
                let out = self.call_pdo_method(oid, mlower, spec, frames, host, unit_id, line);
                self.after_wait(frames)?;
                Ok(Some(out))
            }
            "pdostatement" => {
                let out = self.call_pdo_stmt_method(oid, mlower, spec, frames, host, unit_id, line);
                self.after_wait(frames)?;
                Ok(Some(out))
            }
            "arrayobject" => {
                let res = self.call_array_object_method(oid, mlower, spec, frames);
                Ok(Some(res))
            }
            "splstack" | "splqueue" => {
                let res = self.call_spl_list_method(
                    oid,
                    ckey == "splstack",
                    mlower,
                    spec,
                    frames,
                    unit_id,
                    line,
                );
                Ok(Some(res))
            }
            "reflectionclass" => {
                let res = self
                    .call_reflection_class_method(oid, mlower, spec, frames, host, unit_id, line)?;
                Ok(Some(res))
            }
            "reflectionmethod" => {
                let res = self.call_reflection_method_method(
                    oid, mlower, spec, frames, host, unit_id, line,
                )?;
                Ok(Some(res))
            }
            "reflectionparameter" => {
                let res = self.call_reflection_param_method(oid, mlower, spec, frames, host)?;
                Ok(Some(res))
            }
            "reflectionproperty" => {
                let res = self.call_reflection_prop_method(oid, mlower, spec, frames, host)?;
                Ok(Some(res))
            }
            "reflectionnamedtype" => {
                let res = self.call_reflection_type_method(oid, mlower);
                Ok(Some(res))
            }
            "reflectionattribute" => {
                let res =
                    self.call_reflection_attr_method(oid, mlower, frames, host, unit_id, line)?;
                Ok(Some(res))
            }
            _ => Ok(None),
        }
    }

    fn call_array_object_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
    ) -> BuiltinOutcome {
        let arr_id = match self.heap.object(oid).props.get(b"__items".as_slice()) {
            Some(Value::Array(id)) => *id,
            _ => return BuiltinOutcome::Value(Value::Null),
        };
        let value = match mlower {
            b"count" => Value::Int(self.heap.array(arr_id).len() as i64),
            b"getarraycopy" => {
                let copy = self.heap.array(arr_id).clone();
                for (_, v) in copy.raw_entries().iter().flatten() {
                    self.heap.retain_value(v);
                }
                Value::Array(self.heap.alloc_array(copy))
            }
            b"append" => {
                let val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                self.heap.array_mut(sep).push(val);
                Value::Null
            }
            b"offsetget" => {
                let key_v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let k = ArrayKey::from_value(&key_v);
                self.heap.release_value(&key_v);
                match self.heap.array(arr_id).get(&k).cloned() {
                    Some(v) => self.heap.clone_deref(&v),
                    None => Value::Null,
                }
            }
            b"offsetset" => {
                let key_v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let val = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                if matches!(key_v, Value::Null | Value::Undefined) {
                    self.heap.array_mut(sep).push(val);
                } else {
                    let k = ArrayKey::from_value(&key_v);
                    if let Some(old) = self.heap.array_mut(sep).insert(k, val) {
                        self.heap.release_value(&old);
                    }
                }
                self.heap.release_value(&key_v);
                Value::Null
            }
            b"offsetexists" => {
                let key_v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let k = ArrayKey::from_value(&key_v);
                self.heap.release_value(&key_v);
                Value::Bool(self.heap.array(arr_id).get(&k).is_some())
            }
            b"offsetunset" => {
                let key_v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let k = ArrayKey::from_value(&key_v);
                self.heap.release_value(&key_v);
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                if let Some(old) = self.heap.array_mut(sep).remove(&k) {
                    self.heap.release_value(&old);
                }
                Value::Null
            }
            _ => return BuiltinOutcome::Undefined,
        };
        BuiltinOutcome::Value(value)
    }

    #[allow(clippy::too_many_arguments)]
    fn call_spl_list_method(
        &mut self,
        oid: ObjectId,
        _is_stack: bool,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let arr_id = match self.heap.object(oid).props.get(b"__items".as_slice()) {
            Some(Value::Array(id)) => *id,
            _ => return BuiltinOutcome::Value(Value::Null),
        };
        match mlower {
            b"push" | b"enqueue" => {
                let val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                self.heap.array_mut(sep).push(val);
                BuiltinOutcome::Value(Value::Null)
            }
            b"pop" => {
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                let last_key = self
                    .heap
                    .array(sep)
                    .raw_entries()
                    .iter()
                    .rev()
                    .flatten()
                    .next()
                    .map(|(k, _)| k.clone());
                match last_key {
                    Some(k) => BuiltinOutcome::Value(
                        self.heap.array_mut(sep).remove(&k).unwrap_or(Value::Null),
                    ),
                    None => BuiltinOutcome::Throw(self.alloc_exc(
                        b"RuntimeException",
                        "Can't pop from an empty datastructure".to_string(),
                        unit_id,
                        line,
                    )),
                }
            }
            b"dequeue" | b"shift" => {
                let sep = self.heap.separate_array(arr_id);
                self.heap
                    .object_mut(oid)
                    .props
                    .insert(b"__items".to_vec(), Value::Array(sep));
                let first_key = self
                    .heap
                    .array(sep)
                    .raw_entries()
                    .iter()
                    .flatten()
                    .next()
                    .map(|(k, _)| k.clone());
                match first_key {
                    Some(k) => BuiltinOutcome::Value(
                        self.heap.array_mut(sep).remove(&k).unwrap_or(Value::Null),
                    ),
                    None => BuiltinOutcome::Throw(self.alloc_exc(
                        b"RuntimeException",
                        "Can't shift from an empty datastructure".to_string(),
                        unit_id,
                        line,
                    )),
                }
            }
            b"top" => {
                let last = self
                    .heap
                    .array(arr_id)
                    .raw_entries()
                    .iter()
                    .rev()
                    .flatten()
                    .next()
                    .map(|(_, v)| v.clone());
                BuiltinOutcome::Value(last.map_or(Value::Null, |v| self.heap.clone_deref(&v)))
            }
            b"bottom" => {
                let first = self
                    .heap
                    .array(arr_id)
                    .raw_entries()
                    .iter()
                    .flatten()
                    .next()
                    .map(|(_, v)| v.clone());
                BuiltinOutcome::Value(first.map_or(Value::Null, |v| self.heap.clone_deref(&v)))
            }
            b"isempty" => BuiltinOutcome::Value(Value::Bool(self.heap.array(arr_id).is_empty())),
            b"count" => BuiltinOutcome::Value(Value::Int(self.heap.array(arr_id).len() as i64)),
            _ => BuiltinOutcome::Undefined,
        }
    }

    // --- Reflection API ---

    fn make_reflection_method_obj(&mut self, class_name: Vec<u8>, method_name: Vec<u8>) -> Value {
        let mut props = crate::tables::PropMap::new();
        props.insert(b"__class".to_vec(), Value::Bytes(class_name));
        props.insert(b"__method".to_vec(), Value::Bytes(method_name));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"ReflectionMethod".to_vec(),
            prop_order: vec![b"__class".to_vec(), b"__method".to_vec()],
            props,
            destroyed: false,
        });
        Value::Object(oid)
    }

    fn make_reflection_prop_obj(&mut self, class_name: Vec<u8>, prop_name: Vec<u8>) -> Value {
        let mut props = crate::tables::PropMap::new();
        props.insert(b"__class".to_vec(), Value::Bytes(class_name));
        props.insert(b"__prop".to_vec(), Value::Bytes(prop_name));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"ReflectionProperty".to_vec(),
            prop_order: vec![b"__class".to_vec(), b"__prop".to_vec()],
            props,
            destroyed: false,
        });
        Value::Object(oid)
    }

    fn make_reflection_param_obj(
        &mut self,
        class_name: Vec<u8>,
        method_name: Vec<u8>,
        index: i64,
    ) -> Value {
        let mut props = crate::tables::PropMap::new();
        props.insert(b"__class".to_vec(), Value::Bytes(class_name));
        props.insert(b"__method".to_vec(), Value::Bytes(method_name));
        props.insert(b"__index".to_vec(), Value::Int(index));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"ReflectionParameter".to_vec(),
            prop_order: vec![
                b"__class".to_vec(),
                b"__method".to_vec(),
                b"__index".to_vec(),
            ],
            props,
            destroyed: false,
        });
        Value::Object(oid)
    }

    fn make_reflection_type_obj(&mut self, hint: &TypeHint) -> Value {
        let (name, is_builtin, nullable) = match hint {
            TypeHint::Int => (b"int".to_vec(), true, false),
            TypeHint::Float => (b"float".to_vec(), true, false),
            TypeHint::String => (b"string".to_vec(), true, false),
            TypeHint::Bool => (b"bool".to_vec(), true, false),
            TypeHint::Array => (b"array".to_vec(), true, false),
            TypeHint::Null => (b"null".to_vec(), true, true),
            TypeHint::Void => (b"void".to_vec(), true, false),
            TypeHint::Mixed => (b"mixed".to_vec(), true, true),
            TypeHint::Callable => (b"callable".to_vec(), true, false),
            TypeHint::Object => (b"object".to_vec(), true, false),
            TypeHint::Named(n) => (n.clone(), false, false),
            TypeHint::False | TypeHint::True | TypeHint::Never => {
                (type_hint_display(hint).into_bytes(), true, false)
            }
            TypeHint::Intersection(_) => (type_hint_display(hint).into_bytes(), false, false),
            TypeHint::Nullable(sub) => {
                let (n, bi, _) = match sub.as_ref() {
                    TypeHint::Int => (b"int".to_vec(), true, true),
                    TypeHint::Float => (b"float".to_vec(), true, true),
                    TypeHint::String => (b"string".to_vec(), true, true),
                    TypeHint::Bool => (b"bool".to_vec(), true, true),
                    TypeHint::Array => (b"array".to_vec(), true, true),
                    TypeHint::Object => (b"object".to_vec(), true, true),
                    TypeHint::Named(n) => (n.clone(), false, true),
                    _ => (b"mixed".to_vec(), true, true),
                };
                (n, bi, true)
            }
            TypeHint::Union(parts) => {
                let mut joined = Vec::new();
                let mut has_null = false;
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        joined.push(b'|');
                    }
                    if matches!(p, TypeHint::Null) {
                        has_null = true;
                    }
                    joined.extend_from_slice(type_hint_display(p).as_bytes());
                }
                (joined, false, has_null)
            }
        };
        let mut props = crate::tables::PropMap::new();
        props.insert(b"__name".to_vec(), Value::Bytes(name));
        props.insert(b"__builtin".to_vec(), Value::Bool(is_builtin));
        props.insert(b"__nullable".to_vec(), Value::Bool(nullable));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"ReflectionNamedType".to_vec(),
            prop_order: vec![
                b"__name".to_vec(),
                b"__builtin".to_vec(),
                b"__nullable".to_vec(),
            ],
            props,
            destroyed: false,
        });
        Value::Object(oid)
    }

    fn make_reflection_attrs_array(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        attrs: &[crate::heap::RuntimeAttribute],
        filter_name: Option<&[u8]>,
        class: &[u8],
    ) -> Result<Value, Diagnostic> {
        let mut arr = PhpArray::new();
        for a in attrs {
            if let Some(f) = filter_name
                && normalize_class_name(&a.name) != normalize_class_name(f)
            {
                continue;
            }
            let mut arg_arr = PhpArray::new();
            for (name, unit, cid) in &a.args {
                let v = match self.const_expr_value(frames, host, *unit, *cid, Some(class)) {
                    Ok(v) => v,
                    Err(diag) => {
                        for partial in [arg_arr, arr] {
                            let id = self.heap.alloc_array(partial);
                            self.heap.release_array(id);
                        }
                        return Err(diag);
                    }
                };
                match name {
                    Some(name) => drop(arg_arr.insert(ArrayKey::Bytes(name.clone()), v)),
                    None => drop(arg_arr.push(v)),
                }
            }
            let arg_id = self.heap.alloc_array(arg_arr);
            let mut props = crate::tables::PropMap::new();
            props.insert(b"__name".to_vec(), Value::Bytes(a.name.clone()));
            props.insert(b"__args".to_vec(), Value::Array(arg_id));
            let oid = self.heap.alloc_object(ObjectInstance {
                class_name: b"ReflectionAttribute".to_vec(),
                prop_order: vec![b"__name".to_vec(), b"__args".to_vec()],
                props,
                destroyed: false,
            });
            arr.push(Value::Object(oid));
        }
        Ok(Value::Array(self.heap.alloc_array(arr)))
    }

    #[allow(clippy::too_many_arguments)]
    fn call_reflection_class_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let target = match self.heap.object(oid).props.get(b"__class".as_slice()) {
            Some(Value::Bytes(b)) => b.clone(),
            _ => return Ok(BuiltinOutcome::Value(Value::Null)),
        };
        let tkey = normalize_class_name(&target);
        let Some(cdef) = self.classes.get(&tkey).cloned() else {
            return Ok(BuiltinOutcome::Value(Value::Null));
        };
        match mlower {
            b"getname" => Ok(BuiltinOutcome::Value(Value::Bytes(cdef.name.clone()))),
            b"isinstantiable" => {
                let concrete = matches!(cdef.kind, ClassKind::Class | ClassKind::FinalClass);
                let public_ctor = cdef
                    .methods
                    .get(b"__construct".as_slice())
                    .is_none_or(|m| m.visibility == Visibility::Public);
                Ok(BuiltinOutcome::Value(Value::Bool(concrete && public_ctor)))
            }
            b"isenum" => Ok(BuiltinOutcome::Value(Value::Bool(
                cdef.kind == ClassKind::Enum,
            ))),
            b"isinterface" => Ok(BuiltinOutcome::Value(Value::Bool(
                cdef.kind == ClassKind::Interface,
            ))),
            b"isabstract" => Ok(BuiltinOutcome::Value(Value::Bool(
                cdef.kind == ClassKind::AbstractClass,
            ))),
            b"isfinal" => Ok(BuiltinOutcome::Value(Value::Bool(
                cdef.kind == ClassKind::FinalClass,
            ))),
            b"isreadonly" => Ok(BuiltinOutcome::Value(Value::Bool(cdef.is_readonly))),
            b"getconstructor" => {
                if cdef.methods.contains_key(b"__construct".as_slice()) {
                    Ok(BuiltinOutcome::Value(self.make_reflection_method_obj(
                        cdef.name.clone(),
                        b"__construct".to_vec(),
                    )))
                } else {
                    Ok(BuiltinOutcome::Value(Value::Null))
                }
            }
            b"getmethods" => {
                let mut arr = PhpArray::new();
                // Declaration order, own methods before inherited ones.
                let mut methods: Vec<_> = cdef.methods.values().collect();
                methods.sort_by_key(|m| {
                    (
                        m.owner_class != cdef.name,
                        m.func_ref.unit.0,
                        m.func_ref.func.0,
                    )
                });
                for m in methods {
                    arr.push(self.make_reflection_method_obj(cdef.name.clone(), m.name.clone()));
                }
                Ok(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                )))
            }
            b"getmethod" => {
                let mname = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let ml: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                if let Some(m) = cdef.methods.get(&ml) {
                    Ok(BuiltinOutcome::Value(self.make_reflection_method_obj(
                        cdef.name.clone(),
                        m.name.clone(),
                    )))
                } else {
                    Ok(BuiltinOutcome::Throw(self.alloc_exc(
                        b"ReflectionException",
                        format!(
                            "Method {}::{}() does not exist",
                            String::from_utf8_lossy(&cdef.name),
                            String::from_utf8_lossy(&mname)
                        ),
                        unit_id,
                        line,
                    )))
                }
            }
            b"getproperties" => {
                let mut arr = PhpArray::new();
                for p in &cdef.properties {
                    arr.push(self.make_reflection_prop_obj(cdef.name.clone(), p.name.clone()));
                }
                Ok(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                )))
            }
            b"getproperty" => {
                let pname = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                if cdef.properties.iter().any(|p| p.name == pname) {
                    Ok(BuiltinOutcome::Value(
                        self.make_reflection_prop_obj(cdef.name.clone(), pname),
                    ))
                } else {
                    Ok(BuiltinOutcome::Throw(self.alloc_exc(
                        b"ReflectionException",
                        format!(
                            "Property {}::${} does not exist",
                            String::from_utf8_lossy(&cdef.name),
                            String::from_utf8_lossy(&pname)
                        ),
                        unit_id,
                        line,
                    )))
                }
            }
            b"getattributes" => {
                let filter = spec.args.first().map(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                });
                Ok(BuiltinOutcome::Value(self.make_reflection_attrs_array(
                    frames,
                    host,
                    &cdef.attributes,
                    filter.as_deref(),
                    &cdef.name,
                )?))
            }
            b"newinstance" | b"newinstanceargs" => {
                let mut args = Vec::new();
                if mlower == b"newinstanceargs" {
                    if let Some(first) = spec.args.first() {
                        let av = self.read_deref(frames, first.reg);
                        if let Value::Array(aid) = av {
                            let entries: Vec<Value> = self
                                .heap
                                .array(aid)
                                .raw_entries()
                                .iter()
                                .flatten()
                                .map(|(_, v)| v.clone())
                                .collect();
                            for ev in entries {
                                args.push(self.heap.clone_deref(&ev));
                            }
                            self.heap.release_array(aid);
                        } else {
                            self.heap.release_value(&av);
                        }
                    }
                } else {
                    for a in &spec.args {
                        args.push(self.read_deref(frames, a.reg));
                    }
                }
                let inst = self.instantiate_class_with_values(&cdef.name, args, frames, host)?;
                Ok(BuiltinOutcome::Value(inst))
            }
            _ => Ok(BuiltinOutcome::Undefined),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call_reflection_method_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        _unit_id: UnitId,
        _line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let (target_class, method_name) = {
            let props = &self.heap.object(oid).props;
            let c = match props.get(b"__class".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            let m = match props.get(b"__method".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            (c, m)
        };
        let ckey = normalize_class_name(&target_class);
        let ml: Vec<u8> = method_name.iter().map(u8::to_ascii_lowercase).collect();
        let Some(mdef) = self
            .classes
            .get(&ckey)
            .and_then(|c| c.methods.get(&ml).cloned())
        else {
            return Ok(BuiltinOutcome::Value(Value::Null));
        };
        match mlower {
            b"getname" => Ok(BuiltinOutcome::Value(Value::Bytes(mdef.name.clone()))),
            b"ispublic" => Ok(BuiltinOutcome::Value(Value::Bool(
                mdef.visibility == Visibility::Public,
            ))),
            b"isprotected" => Ok(BuiltinOutcome::Value(Value::Bool(
                mdef.visibility == Visibility::Protected,
            ))),
            b"isprivate" => Ok(BuiltinOutcome::Value(Value::Bool(
                mdef.visibility == Visibility::Private,
            ))),
            b"isstatic" => Ok(BuiltinOutcome::Value(Value::Bool(mdef.is_static))),
            b"getparameters" => {
                let param_count = self.chunk(mdef.func_ref).params.len();
                let mut arr = PhpArray::new();
                for i in 0..param_count {
                    arr.push(self.make_reflection_param_obj(
                        target_class.clone(),
                        method_name.clone(),
                        i as i64,
                    ));
                }
                Ok(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                )))
            }
            b"getreturntype" => {
                let rt = self.chunk(mdef.func_ref).return_type.clone();
                Ok(BuiltinOutcome::Value(rt.map_or(Value::Null, |h| {
                    self.make_reflection_type_obj(&h)
                })))
            }
            b"getattributes" => {
                let filter = spec.args.first().map(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                });
                Ok(BuiltinOutcome::Value(self.make_reflection_attrs_array(
                    frames,
                    host,
                    &mdef.attributes,
                    filter.as_deref(),
                    &target_class,
                )?))
            }
            b"invoke" | b"invokeargs" => {
                let target_obj = spec
                    .args
                    .first()
                    .map(|a| self.read_deref(frames, a.reg))
                    .unwrap_or(Value::Null);
                let mut args = Vec::new();
                if mlower == b"invokeargs" {
                    if let Some(second) = spec.args.get(1) {
                        let av = self.read_deref(frames, second.reg);
                        if let Value::Array(aid) = av {
                            let entries: Vec<Value> = self
                                .heap
                                .array(aid)
                                .raw_entries()
                                .iter()
                                .flatten()
                                .map(|(_, v)| v.clone())
                                .collect();
                            for ev in entries {
                                args.push(self.heap.clone_deref(&ev));
                            }
                            self.heap.release_array(aid);
                        } else {
                            self.heap.release_value(&av);
                        }
                    }
                } else {
                    for a in spec.args.iter().skip(1) {
                        args.push(self.read_deref(frames, a.reg));
                    }
                }
                let res = match target_obj {
                    Value::Object(obj_id) => {
                        let r = self.invoke_method_returning_value(
                            frames,
                            mdef,
                            Some(obj_id),
                            target_class,
                            args,
                            host,
                        )?;
                        self.heap.release_object(obj_id);
                        r
                    }
                    other => {
                        self.heap.release_value(&other);
                        self.invoke_method_returning_value(
                            frames,
                            mdef,
                            None,
                            target_class,
                            args,
                            host,
                        )?
                    }
                };
                Ok(BuiltinOutcome::Value(res))
            }
            _ => Ok(BuiltinOutcome::Undefined),
        }
    }

    fn call_reflection_param_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let (target_class, method_name, idx) = {
            let props = &self.heap.object(oid).props;
            let c = match props.get(b"__class".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            let m = match props.get(b"__method".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            let i = match props.get(b"__index".as_slice()) {
                Some(Value::Int(n)) => *n as usize,
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            (c, m, i)
        };
        let ckey = normalize_class_name(&target_class);
        let ml: Vec<u8> = method_name.iter().map(u8::to_ascii_lowercase).collect();
        let Some(fref) = self
            .classes
            .get(&ckey)
            .and_then(|c| c.methods.get(&ml).map(|m| m.func_ref))
        else {
            return Ok(BuiltinOutcome::Value(Value::Null));
        };
        let Some(param) = self.chunk(fref).params.get(idx).cloned() else {
            return Ok(BuiltinOutcome::Value(Value::Null));
        };
        let value = match mlower {
            b"getname" => Value::Bytes(param.name),
            b"hastype" => Value::Bool(param.type_hint.is_some()),
            b"gettype" => param
                .type_hint
                .as_ref()
                .map_or(Value::Null, |h| self.make_reflection_type_obj(h)),
            b"isdefaultvalueavailable" | b"isoptional" => {
                Value::Bool(param.default_const.is_some())
            }
            b"getdefaultvalue" => match param.default_const {
                Some(cid) => {
                    self.const_expr_value(frames, host, fref.unit, cid, Some(&target_class))?
                }
                None => Value::Null,
            },
            b"allowsnull" => {
                let allows = match &param.type_hint {
                    None | Some(TypeHint::Mixed | TypeHint::Null | TypeHint::Nullable(_)) => true,
                    Some(TypeHint::Union(parts)) => {
                        parts.iter().any(|p| matches!(p, TypeHint::Null))
                    }
                    _ => false,
                };
                Value::Bool(allows)
            }
            b"getattributes" => {
                let filter = spec.args.first().map(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                });
                let runtime_attrs = self.eval_attributes(fref.unit, &param.attributes);
                self.make_reflection_attrs_array(
                    frames,
                    host,
                    &runtime_attrs,
                    filter.as_deref(),
                    &target_class,
                )?
            }
            _ => return Ok(BuiltinOutcome::Undefined),
        };
        Ok(BuiltinOutcome::Value(value))
    }

    fn call_reflection_prop_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let (target_class, prop_name) = {
            let props = &self.heap.object(oid).props;
            let c = match props.get(b"__class".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            let p = match props.get(b"__prop".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            (c, p)
        };
        let ckey = normalize_class_name(&target_class);
        let Some(pdef) = self.find_prop_def(&ckey, &prop_name) else {
            return Ok(BuiltinOutcome::Value(Value::Null));
        };
        let value = match mlower {
            b"getname" => Value::Bytes(pdef.name.clone()),
            b"hastype" => Value::Bool(pdef.type_hint.is_some()),
            b"gettype" => pdef
                .type_hint
                .as_ref()
                .map_or(Value::Null, |h| self.make_reflection_type_obj(h)),
            b"ispublic" => Value::Bool(pdef.visibility == Visibility::Public),
            b"isprotected" => Value::Bool(pdef.visibility == Visibility::Protected),
            b"isprivate" => Value::Bool(pdef.visibility == Visibility::Private),
            b"isreadonly" => Value::Bool(pdef.is_readonly),
            b"isstatic" => Value::Bool(pdef.is_static),
            b"getvalue" if pdef.is_static => {
                let cell = self
                    .classes
                    .get(&ckey)
                    .and_then(|c| c.static_props.get(&prop_name).copied());
                cell.map_or(Value::Null, |rid| {
                    let v = self.heap.ref_val(rid).clone();
                    self.heap.clone_deref(&v)
                })
            }
            b"setvalue" if pdef.is_static => {
                let cell = self
                    .classes
                    .get(&ckey)
                    .and_then(|c| c.static_props.get(&prop_name).copied());
                // `setValue($value)` or `setValue(null, $value)`.
                if let (Some(rid), Some(last)) = (cell, spec.args.last()) {
                    let val = self.read_deref(frames, last.reg);
                    self.heap.set_ref_val(rid, val);
                }
                Value::Null
            }
            b"getvalue" => {
                if let Some(first) = spec.args.first() {
                    let obj = self.read_deref(frames, first.reg);
                    if let Value::Object(target_oid) = obj {
                        let val = self
                            .heap
                            .object(target_oid)
                            .props
                            .get(&prop_name)
                            .cloned()
                            .map_or(Value::Null, |v| self.heap.clone_deref(&v));
                        self.heap.release_object(target_oid);
                        return Ok(BuiltinOutcome::Value(val));
                    }
                    self.heap.release_value(&obj);
                }
                Value::Null
            }
            b"setvalue" => {
                if let (Some(first), Some(second)) = (spec.args.first(), spec.args.get(1)) {
                    let obj = self.read_deref(frames, first.reg);
                    let val = self.read_deref(frames, second.reg);
                    if let Value::Object(target_oid) = obj {
                        self.store_property(target_oid, prop_name, val);
                        self.heap.release_object(target_oid);
                    } else {
                        self.heap.release_value(&obj);
                        self.heap.release_value(&val);
                    }
                }
                Value::Null
            }
            b"getattributes" => {
                let filter = spec.args.first().map(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                });
                self.make_reflection_attrs_array(
                    frames,
                    host,
                    &pdef.attributes,
                    filter.as_deref(),
                    &target_class,
                )?
            }
            _ => return Ok(BuiltinOutcome::Undefined),
        };
        Ok(BuiltinOutcome::Value(value))
    }

    fn call_reflection_type_method(&self, oid: ObjectId, mlower: &[u8]) -> BuiltinOutcome {
        let props = &self.heap.object(oid).props;
        let value = match mlower {
            b"getname" | b"__tostring" => props
                .get(b"__name".as_slice())
                .cloned()
                .unwrap_or_else(|| Value::Bytes(Vec::new())),
            b"isbuiltin" => props
                .get(b"__builtin".as_slice())
                .cloned()
                .unwrap_or(Value::Bool(false)),
            b"allowsnull" => props
                .get(b"__nullable".as_slice())
                .cloned()
                .unwrap_or(Value::Bool(false)),
            _ => return BuiltinOutcome::Undefined,
        };
        BuiltinOutcome::Value(value)
    }

    fn call_reflection_attr_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let (aname, args_arr) = {
            let props = &self.heap.object(oid).props;
            let n = match props.get(b"__name".as_slice()) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            let a = match props.get(b"__args".as_slice()) {
                Some(Value::Array(id)) => *id,
                _ => return Ok(BuiltinOutcome::Value(Value::Null)),
            };
            (n, a)
        };
        match mlower {
            b"getname" => Ok(BuiltinOutcome::Value(Value::Bytes(aname))),
            b"getarguments" => {
                let copy = self.heap.array(args_arr).clone();
                for (_, v) in copy.raw_entries().iter().flatten() {
                    self.heap.retain_value(v);
                }
                Ok(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(copy),
                )))
            }
            b"newinstance" => {
                if !self.ensure_class_loaded(frames, &aname, host)? {
                    return Ok(BuiltinOutcome::Throw(self.alloc_exc(
                        b"Error",
                        format!(
                            "Attribute class \"{}\" not found",
                            String::from_utf8_lossy(&aname)
                        ),
                        unit_id,
                        line,
                    )));
                }
                let entries = self.heap.array(args_arr).clone();
                let mut vals = Vec::with_capacity(entries.len());
                for (key, v) in entries.raw_entries().iter().flatten() {
                    let name = match key {
                        ArrayKey::Bytes(name) => Some(name.clone()),
                        ArrayKey::Int(_) => None,
                    };
                    vals.push((name, self.heap.clone_deref(v)));
                }
                let inst = self.instantiate_named(&aname, vals, frames, host)?;
                Ok(BuiltinOutcome::Value(inst))
            }
            _ => Ok(BuiltinOutcome::Undefined),
        }
    }

    /// Extended standard library builtins (JSON, PCRE, Hash, Date, Text/MB/Filter/Zlib/OB, Streams, FS, Strings, Arrays).
    pub(crate) fn try_invoke_stdlib_builtin(
        &mut self,
        lower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        if let Some(res) = self.try_invoke_hash_builtin(lower, spec, frames, unit_id, line) {
            return Ok(Some(res));
        }
        if let Some(res) = self.try_invoke_date_builtin(lower, spec, frames) {
            return Ok(Some(res));
        }
        if let Some(res) = self.try_invoke_pcre_builtin(lower, spec, frames, host)? {
            return Ok(Some(res));
        }
        if let Some(res) = self.try_invoke_text_and_misc_builtin(lower, spec, frames, host)? {
            return Ok(Some(res));
        }
        match lower {
            b"json_encode" => {
                let mut val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                if let Value::Object(oid) = val {
                    let cname = self.heap.object(oid).class_name.clone();
                    let ckey = normalize_class_name(&cname);
                    if let Some(m) = self
                        .classes
                        .get(&ckey)
                        .and_then(|c| c.methods.get(b"jsonserialize".as_slice()).cloned())
                    {
                        let serialized = self.invoke_method_returning_value(
                            frames,
                            m,
                            Some(oid),
                            cname,
                            Vec::new(),
                            host,
                        )?;
                        self.heap.release_object(oid);
                        val = serialized;
                    }
                }
                let flags = spec.args.get(1).map_or(0, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                let res = json_encode_with_classes(&val, flags, &self.heap, Some(&self.classes));
                self.heap.release_value(&val);
                match res {
                    Ok(bytes) => {
                        self.last_json_error = 0;
                        self.last_json_error_msg = "No error".to_string();
                        Ok(Some(BuiltinOutcome::Value(Value::Bytes(bytes))))
                    }
                    Err(msg) => {
                        self.last_json_error = 4;
                        self.last_json_error_msg = msg.clone();
                        if (flags & JSON_THROW_ON_ERROR) != 0 {
                            Ok(Some(BuiltinOutcome::Throw(self.alloc_exc(
                                b"JsonException",
                                msg,
                                unit_id,
                                line,
                            ))))
                        } else {
                            Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                        }
                    }
                }
            }
            b"json_decode" => {
                let raw = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let assoc = spec.args.get(1).is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let flags = spec.args.get(3).map_or(0, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                match json_decode(&raw, assoc, &mut self.heap) {
                    Ok(v) => {
                        self.last_json_error = 0;
                        self.last_json_error_msg = "No error".to_string();
                        Ok(Some(BuiltinOutcome::Value(v)))
                    }
                    Err(msg) => {
                        self.last_json_error = 4;
                        self.last_json_error_msg = msg.clone();
                        if (flags & JSON_THROW_ON_ERROR) != 0 {
                            Ok(Some(BuiltinOutcome::Throw(self.alloc_exc(
                                b"JsonException",
                                msg,
                                unit_id,
                                line,
                            ))))
                        } else {
                            Ok(Some(BuiltinOutcome::Value(Value::Null)))
                        }
                    }
                }
            }
            b"json_last_error" => Ok(Some(BuiltinOutcome::Value(Value::Int(
                self.last_json_error,
            )))),
            b"json_last_error_msg" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                self.last_json_error_msg.as_bytes().to_vec(),
            )))),

            // --- Filesystem & Streams ---
            b"basename" => {
                let p = self.arg_string(spec, frames, 0);
                let b = Path::new(&p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(b.into_bytes()))))
            }
            b"sys_get_temp_dir" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                std::env::temp_dir()
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes(),
            )))),

            // --- String Functions ---
            b"explode" => {
                let delim = self.arg_bytes(spec, frames, 0);
                let subject = self.arg_bytes(spec, frames, 1);
                let mut arr = PhpArray::new();
                if delim.is_empty() {
                    return Ok(Some(BuiltinOutcome::Throw(self.alloc_exc(
                        b"ValueError",
                        "explode(): Argument #1 ($separator) must not be empty".to_string(),
                        unit_id,
                        line,
                    ))));
                }
                let mut start = 0;
                let mut i = 0;
                while i + delim.len() <= subject.len() {
                    if &subject[i..i + delim.len()] == delim.as_slice() {
                        arr.push(Value::Bytes(subject[start..i].to_vec()));
                        i += delim.len();
                        start = i;
                    } else {
                        i += 1;
                    }
                }
                arr.push(Value::Bytes(subject[start..].to_vec()));
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                ))))
            }
            b"implode" | b"join" => {
                let (sep, arr_arg_idx) = if spec.args.len() == 1 {
                    (Vec::new(), 0)
                } else {
                    (self.arg_bytes(spec, frames, 0), 1)
                };
                let arr_val = spec
                    .args
                    .get(arr_arg_idx)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut out = Vec::new();
                if let Value::Array(id) = arr_val {
                    let mut first = true;
                    for (_, v) in self.heap.array(id).raw_entries().iter().flatten() {
                        if !first {
                            out.extend_from_slice(&sep);
                        }
                        first = false;
                        out.extend_from_slice(&v.to_echo_bytes(&self.heap));
                    }
                    self.heap.release_array(id);
                } else {
                    self.heap.release_value(&arr_val);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }
            b"strtolower" => {
                let s = self.arg_bytes(spec, frames, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    s.into_iter().map(|b| b.to_ascii_lowercase()).collect(),
                ))))
            }
            b"strtoupper" => {
                let s = self.arg_bytes(spec, frames, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    s.into_iter().map(|b| b.to_ascii_uppercase()).collect(),
                ))))
            }
            b"str_ends_with" => {
                let hay = self.arg_bytes(spec, frames, 0);
                let needle = self.arg_bytes(spec, frames, 1);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(
                    hay.ends_with(&needle),
                ))))
            }
            b"strpos" => {
                let hay = self.arg_bytes(spec, frames, 0);
                let needle = self.arg_bytes(spec, frames, 1);
                let offset = self.arg_int(spec, frames, 2, 0).max(0) as usize;
                if needle.is_empty() {
                    return Ok(Some(BuiltinOutcome::Value(Value::Int(
                        offset.min(hay.len()) as i64,
                    ))));
                }
                let found = hay
                    .get(offset..)
                    .and_then(|sub| {
                        sub.windows(needle.len())
                            .position(|w| w == needle.as_slice())
                    })
                    .map(|p| (p + offset) as i64);
                Ok(Some(BuiltinOutcome::Value(
                    found.map_or(Value::Bool(false), Value::Int),
                )))
            }
            b"str_repeat" => {
                let s = self.arg_bytes(spec, frames, 0);
                let times = self.arg_int(spec, frames, 1, 0).max(0) as usize;
                let len = s.len().saturating_mul(times);
                self.reserve_memory(frames, len)?;
                if len > MAX_UNLIMITED_STRING {
                    // Without a memory limit.
                    return Err(self.limit_error(frames, crate::budget::LimitKind::Memory, len));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(s.repeat(times)))))
            }
            b"sprintf" => {
                let fmt = self.arg_bytes(spec, frames, 0);
                match format_sprintf(&fmt, spec, frames, &self.heap) {
                    Ok(out) => Ok(Some(BuiltinOutcome::Value(Value::Bytes(out)))),
                    Err(msg) => Ok(Some(BuiltinOutcome::Throw(self.alloc_exc(
                        b"ValueError",
                        msg.to_string(),
                        unit_id,
                        line,
                    )))),
                }
            }
            b"htmlspecialchars" => {
                let s = self.arg_bytes(spec, frames, 0);
                let mut out = Vec::with_capacity(s.len());
                for b in s {
                    match b {
                        b'&' => out.extend_from_slice(b"&amp;"),
                        b'<' => out.extend_from_slice(b"&lt;"),
                        b'>' => out.extend_from_slice(b"&gt;"),
                        b'"' => out.extend_from_slice(b"&quot;"),
                        b'\'' => out.extend_from_slice(b"&#039;"),
                        other => out.push(other),
                    }
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }
            b"intval" => Ok(Some(BuiltinOutcome::Value(Value::Int(
                self.arg_int(spec, frames, 0, 0),
            )))),
            b"strval" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                self.arg_bytes(spec, frames, 0),
            )))),
            b"boolval" => {
                let b = spec.args.first().is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                Ok(Some(BuiltinOutcome::Value(Value::Bool(b))))
            }
            b"number_format" => {
                let n = spec.args.first().map_or(0.0, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_float(&self.heap)
                });
                let dec = self
                    .arg_int(spec, frames, 1, 0)
                    .clamp(0, MAX_FLOAT_DECIMALS) as usize;
                let sep = |idx: usize, default: &[u8]| match spec.args.get(idx) {
                    Some(_) => self.arg_bytes(spec, frames, idx),
                    None => default.to_vec(),
                };
                let out = number_format(n, dec, &sep(2, b"."), &sep(3, b","));
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }

            // --- Array Functions ---
            b"array_keys" => {
                let arr_val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut out = PhpArray::new();
                if let Value::Array(id) = arr_val {
                    for (k, _) in self.heap.array(id).raw_entries().iter().flatten() {
                        out.push(k.to_value());
                    }
                    self.heap.release_array(id);
                } else {
                    self.heap.release_value(&arr_val);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_values" => {
                let arr_val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut out = PhpArray::new();
                if let Value::Array(id) = arr_val {
                    let vals: Vec<Value> = self
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .map(|(_, v)| v.clone())
                        .collect();
                    for v in vals {
                        out.push(self.heap.clone_deref(&v));
                    }
                    self.heap.release_array(id);
                } else {
                    self.heap.release_value(&arr_val);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_merge" => {
                let mut out = PhpArray::new();
                for a in &spec.args {
                    let av = self.read_deref(frames, a.reg);
                    if let Value::Array(id) = av {
                        let entries: Vec<(ArrayKey, Value)> = self
                            .heap
                            .array(id)
                            .raw_entries()
                            .iter()
                            .flatten()
                            .cloned()
                            .collect();
                        for (k, v) in entries {
                            let cv = self.heap.clone_deref(&v);
                            match k {
                                ArrayKey::Int(_) => {
                                    out.push(cv);
                                }
                                ArrayKey::Bytes(_) => {
                                    if let Some(old) = out.insert(k, cv) {
                                        self.heap.release_value(&old);
                                    }
                                }
                            }
                        }
                        self.heap.release_array(id);
                    } else {
                        self.heap.release_value(&av);
                    }
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_is_list" => {
                let av = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let res = if let Value::Array(id) = av {
                    let b = array_is_list(self.heap.array(id));
                    self.heap.release_array(id);
                    b
                } else {
                    self.heap.release_value(&av);
                    false
                };
                Ok(Some(BuiltinOutcome::Value(Value::Bool(res))))
            }
            b"in_array" => {
                let needle = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let hay = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let strict = spec.args.get(2).is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let mut found = false;
                if let Value::Array(id) = hay {
                    for (_, v) in self.heap.array(id).raw_entries().iter().flatten() {
                        let m = if strict {
                            needle.php_identical(v, &self.heap)
                        } else {
                            needle.php_eq(v, &self.heap)
                        };
                        if m {
                            found = true;
                            break;
                        }
                    }
                    self.heap.release_array(id);
                } else {
                    self.heap.release_value(&hay);
                }
                self.heap.release_value(&needle);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(found))))
            }
            b"array_map" => {
                let cb = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let arr_val = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut out = PhpArray::new();
                if let Value::Array(id) = arr_val {
                    let entries: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .cloned()
                        .collect();
                    self.heap.release_array(id);
                    for (k, v) in entries {
                        self.heap.retain_value(&cb);
                        let arg_v = self.heap.clone_deref(&v);
                        let mapped = self.invoke_callable_returning_value(
                            frames,
                            cb.clone(),
                            vec![arg_v],
                            host,
                        )?;
                        out.insert(k, mapped);
                    }
                } else {
                    self.heap.release_value(&arr_val);
                }
                self.heap.release_value(&cb);
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_filter" => {
                let arr_val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let cb_opt = spec.args.get(1).map(|a| self.read_deref(frames, a.reg));
                let mut out = PhpArray::new();
                if let Value::Array(id) = arr_val {
                    let entries: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .cloned()
                        .collect();
                    self.heap.release_array(id);
                    for (k, v) in entries {
                        let keep = if let Some(cb) = &cb_opt {
                            self.heap.retain_value(cb);
                            let arg_v = self.heap.clone_deref(&v);
                            let res = self.invoke_callable_returning_value(
                                frames,
                                cb.clone(),
                                vec![arg_v],
                                host,
                            )?;
                            let b = res.to_bool(&self.heap);
                            self.heap.release_value(&res);
                            b
                        } else {
                            v.to_bool(&self.heap)
                        };
                        if keep {
                            let cv = self.heap.clone_deref(&v);
                            out.insert(k, cv);
                        }
                    }
                } else {
                    self.heap.release_value(&arr_val);
                }
                if let Some(cb) = cb_opt {
                    self.heap.release_value(&cb);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_slice" => {
                let arr_val = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let offset = self.arg_int(spec, frames, 1, 0);
                let len_opt = spec
                    .args
                    .get(2)
                    .map(|a| frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap));
                let mut out = PhpArray::new();
                if let Value::Array(id) = arr_val {
                    let entries: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .cloned()
                        .collect();
                    let n = entries.len() as i64;
                    let start = if offset < 0 {
                        (n + offset).max(0) as usize
                    } else {
                        (offset as usize).min(entries.len())
                    };
                    let end = match len_opt {
                        None => entries.len(),
                        Some(l) if l < 0 => (n + l).max(start as i64) as usize,
                        Some(l) => (start + l as usize).min(entries.len()),
                    };
                    for (k, v) in &entries[start..end] {
                        let cv = self.heap.clone_deref(v);
                        match k {
                            ArrayKey::Int(_) => {
                                out.push(cv);
                            }
                            ArrayKey::Bytes(_) => {
                                out.insert(k.clone(), cv);
                            }
                        }
                    }
                    self.heap.release_array(id);
                } else {
                    self.heap.release_value(&arr_val);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_push" => {
                if let Some(first) = spec.args.first()
                    && let Some(slot) = first.ref_slot
                {
                    let id = self.separate_var_array_clean(frames, slot);
                    for a in spec.args.iter().skip(1) {
                        let v = self.read_deref(frames, a.reg);
                        self.heap.array_mut(id).push(v);
                    }
                    return Ok(Some(BuiltinOutcome::Value(Value::Int(
                        self.heap.array(id).len() as i64,
                    ))));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Int(0))))
            }
            b"array_pop" => {
                if let Some(first) = spec.args.first()
                    && let Some(slot) = first.ref_slot
                {
                    let id = self.separate_var_array_clean(frames, slot);
                    let last_key = self
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .rev()
                        .flatten()
                        .next()
                        .map(|(k, _)| k.clone());
                    let popped = last_key
                        .and_then(|k| self.heap.array_mut(id).remove(&k))
                        .unwrap_or(Value::Null);
                    return Ok(Some(BuiltinOutcome::Value(popped)));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Null)))
            }
            b"range" => {
                let start = self.arg_int(spec, frames, 0, 0);
                let end = self.arg_int(spec, frames, 1, 0);
                let step = self.arg_int(spec, frames, 2, 1).unsigned_abs().max(1);
                let count = (end.abs_diff(start) / step).saturating_add(1);
                if count > 1_000_000 {
                    return Ok(Some(BuiltinOutcome::Throw(
                        self.alloc_exc(
                            b"ValueError",
                            "range(): Requested range exceeds 1,000,000 element safety limit"
                                .to_string(),
                            unit_id,
                            line,
                        ),
                    )));
                }
                let mut out = PhpArray::new();
                for i in 0..count as i64 {
                    // `i * step` never exceeds the distance between the bounds.
                    let offset = i.wrapping_mul(step as i64);
                    out.push(Value::Int(if start <= end {
                        start.wrapping_add(offset)
                    } else {
                        start.wrapping_sub(offset)
                    }));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }

            // --- Introspection & Runtime ---
            b"get_class" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let res = match &v {
                    Value::Object(oid) => Value::Bytes(self.heap.object(*oid).class_name.clone()),
                    _ => Value::Bool(false),
                };
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(res)))
            }
            b"method_exists" => {
                let target = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mname = self.arg_bytes(spec, frames, 1);
                let ml: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                let cname = match &target {
                    Value::Object(oid) => Some(self.heap.object(*oid).class_name.clone()),
                    Value::Bytes(b) => Some(b.clone()),
                    _ => None,
                };
                self.heap.release_value(&target);
                let exists = cname.is_some_and(|c| {
                    self.classes
                        .get(&normalize_class_name(&c))
                        .is_some_and(|def| def.methods.contains_key(&ml))
                });
                Ok(Some(BuiltinOutcome::Value(Value::Bool(exists))))
            }
            b"property_exists" => {
                let target = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let pname = self.arg_bytes(spec, frames, 1);
                let exists = match &target {
                    Value::Object(oid) => {
                        let obj = self.heap.object(*oid);
                        obj.props.contains_key(&pname)
                            || self
                                .find_prop_def(&normalize_class_name(&obj.class_name), &pname)
                                .is_some()
                    }
                    Value::Bytes(b) => self
                        .find_prop_def(&normalize_class_name(b), &pname)
                        .is_some(),
                    _ => false,
                };
                self.heap.release_value(&target);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(exists))))
            }
            b"enum_exists" => {
                let cname = self.arg_bytes(spec, frames, 0);
                let found = self
                    .classes
                    .get(&normalize_class_name(&cname))
                    .is_some_and(|c| c.kind == ClassKind::Enum);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(found))))
            }
            b"function_exists" => {
                let fname = self.arg_bytes(spec, frames, 0);
                let lower: Vec<u8> = fname.iter().map(u8::to_ascii_lowercase).collect();
                let found = self.user_function(&lower).is_some() || is_builtin_function(&lower);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(found))))
            }
            b"is_object" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                spec.args.first().is_some_and(|x| {
                    matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                        Value::Object(_) | Value::Closure(_) | Value::Generator(_)
                    )
                }),
            )))),
            b"is_bool" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                spec.args.first().is_some_and(|x| {
                    matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                        Value::Bool(_)
                    )
                }),
            )))),
            b"is_float" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                spec.args.first().is_some_and(|x| {
                    matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                        Value::Float(_)
                    )
                }),
            )))),
            b"is_numeric" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                spec.args.first().is_some_and(|x| {
                    match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize])
                    {
                        Value::Int(_) | Value::Float(_) => true,
                        Value::Bytes(b) => std::str::from_utf8(b)
                            .ok()
                            .is_some_and(|s| s.trim().parse::<f64>().is_ok()),
                        _ => false,
                    }
                }),
            )))),
            b"gettype" => {
                let ty = spec.args.first().map_or("NULL", |x| {
                    match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize])
                    {
                        Value::Undefined | Value::Null => "NULL",
                        Value::Bool(_) => "boolean",
                        Value::Resource(_) => "resource",
                        Value::Int(_) => "integer",
                        Value::Float(_) => "double",
                        Value::Bytes(_) => "string",
                        Value::Array(_) => "array",
                        Value::Object(_)
                        | Value::Closure(_)
                        | Value::Generator(_)
                        | Value::WeakRef(_) => "object",
                        Value::Ref(_) => unreachable!(),
                    }
                });
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    ty.as_bytes().to_vec(),
                ))))
            }
            b"phpversion" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                b"8.5.14".to_vec(),
            )))),
            b"phpinfo" => {
                let flags = spec.args.first().map_or(crate::phpinfo::INFO_ALL, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                let rendered = crate::phpinfo::render_phpinfo(self, flags);
                let _ = self.write_output(rendered.as_bytes(), host);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
            }
            b"php_sapi_name" => Ok(Some(BuiltinOutcome::Value(
                self.constants
                    .get(b"PHP_SAPI".as_slice())
                    .cloned()
                    .unwrap_or_else(|| Value::Bytes(b"cli".to_vec())),
            ))),
            b"abs" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Int(0), |a| self.read_deref(frames, a.reg));
                let out = match v {
                    Value::Int(n) => Value::Int(n.abs()),
                    Value::Float(f) => Value::Float(f.abs()),
                    other => {
                        let n = other.to_int(&self.heap);
                        self.heap.release_value(&other);
                        Value::Int(n.abs())
                    }
                };
                Ok(Some(BuiltinOutcome::Value(out)))
            }
            b"max" => {
                let mut best: Option<Value> = None;
                for a in &spec.args {
                    let v = self.read_deref(frames, a.reg);
                    match &best {
                        None => best = Some(v),
                        Some(b) => {
                            if v.php_cmp(b, &self.heap) == Some(std::cmp::Ordering::Greater) {
                                self.heap.release_value(b);
                                best = Some(v);
                            } else {
                                self.heap.release_value(&v);
                            }
                        }
                    }
                }
                Ok(Some(BuiltinOutcome::Value(best.unwrap_or(Value::Null))))
            }
            b"min" => {
                let mut best: Option<Value> = None;
                for a in &spec.args {
                    let v = self.read_deref(frames, a.reg);
                    match &best {
                        None => best = Some(v),
                        Some(b) => {
                            if v.php_cmp(b, &self.heap) == Some(std::cmp::Ordering::Less) {
                                self.heap.release_value(b);
                                best = Some(v);
                            } else {
                                self.heap.release_value(&v);
                            }
                        }
                    }
                }
                Ok(Some(BuiltinOutcome::Value(best.unwrap_or(Value::Null))))
            }
            b"time" => {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                Ok(Some(BuiltinOutcome::Value(Value::Int(secs))))
            }
            b"extension_loaded" => {
                let ext = self.arg_string(spec, frames, 0).to_ascii_lowercase();
                let loaded =
                    crate::phpinfo::extension_names().any(|n| n.eq_ignore_ascii_case(&ext));
                Ok(Some(BuiltinOutcome::Value(Value::Bool(loaded))))
            }
            b"get_loaded_extensions" => {
                let mut arr = PhpArray::new();
                for name in crate::phpinfo::extension_names() {
                    arr.push(Value::Bytes(name.as_bytes().to_vec()));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                ))))
            }
            b"header" => {
                let line_str = self.arg_string(spec, frames, 0);
                let replace = spec.args.get(1).is_none_or(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let code = spec.args.get(2).map(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize]
                        .to_int(&self.heap)
                        .clamp(0, 999) as u16
                });
                if self.http.headers_sent {
                    let msg = "Cannot modify header information - headers already sent";
                    self.emit_warning(host, msg, unit_id, line);
                    return Ok(Some(BuiltinOutcome::Value(Value::Null)));
                }
                self.http.add_header(&line_str, replace, code);
                Ok(Some(BuiltinOutcome::Value(Value::Null)))
            }
            b"http_response_code" => {
                let prev = i64::from(self.http.status_code);
                if let Some(first) = spec.args.first() {
                    let v = self.read_deref(frames, first.reg);
                    if !matches!(v, Value::Null | Value::Undefined) {
                        let c = v.to_int(&self.heap).clamp(100, 599) as u16;
                        if !self.http.headers_sent {
                            self.http.status_code = c;
                        }
                    }
                    self.heap.release_value(&v);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Int(prev))))
            }
            b"setcookie" => Ok(Some(self.set_cookie(spec, frames, host, unit_id, line))),
            b"headers_sent" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                self.http.headers_sent,
            )))),
            b"headers_list" => {
                let mut arr = PhpArray::new();
                for (k, v) in &self.http.headers {
                    arr.push(Value::Bytes(format!("{k}: {v}").into_bytes()));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                ))))
            }
            b"session_start" => {
                if !self.http.session_started {
                    let Some(loaded) = self.http.load_session(&mut self.heap) else {
                        return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                    };
                    self.http.session_started = true;
                    self.http.session_destroyed = false;
                    self.set_superglobal_array(b"_SESSION", loaded);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
            }
            b"session_id" => {
                let prev = self.http.session_id.clone().unwrap_or_default();
                if let Some(first) = spec.args.first() {
                    let s = String::from_utf8_lossy(
                        &frames.last().unwrap().regs[first.reg.0 as usize]
                            .to_echo_bytes(&self.heap),
                    )
                    .into_owned();
                    if !s.is_empty() {
                        self.http.session_id = Some(s);
                    }
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(prev.into_bytes()))))
            }
            b"session_destroy" => {
                self.http.session_destroyed = true;
                self.set_superglobal_array(b"_SESSION", PhpArray::new());
                Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
            }
            b"zend_version" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                format!("phpx-{}", env!("CARGO_PKG_VERSION")).into_bytes(),
            )))),
            b"getcwd" => {
                let cwd = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .to_string_lossy()
                    .into_owned();
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(cwd.into_bytes()))))
            }
            _ => Ok(None),
        }
    }

    /// Raise an `E_WARNING`.
    pub(crate) fn emit_warning(
        &mut self,
        host: &mut dyn Host,
        msg: impl Into<String>,
        unit_id: UnitId,
        line: Option<u32>,
    ) {
        let error = PhpError {
            level: E_WARNING,
            message: msg.into(),
            file: self
                .units
                .get(unit_id.0)
                .and_then(|u| u.source_path.clone()),
            line: line.unwrap_or(0),
        };
        self.report_error(host, error);
    }

    /// `setcookie($name, $value, $expires_or_options, $path, $domain, $secure, $httponly)`.
    fn set_cookie(
        &mut self,
        spec: &CallSpec,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        const PARAMS: [&[u8]; 7] = [
            b"name",
            b"value",
            b"expires_or_options",
            b"path",
            b"domain",
            b"secure",
            b"httponly",
        ];
        let mut slots: [Option<Value>; 7] = Default::default();
        for (i, arg) in spec.args.iter().enumerate() {
            let idx = match arg.name {
                Some(n) => {
                    let name = crate::vm::unit_bytes(&self.units[unit_id.0], n);
                    let Some(idx) = PARAMS.iter().position(|p| *p == name) else {
                        let msg =
                            format!("Unknown named parameter ${}", String::from_utf8_lossy(name));
                        return BuiltinOutcome::Throw(self.alloc_exc(b"Error", msg, unit_id, line));
                    };
                    idx
                }
                None if i < PARAMS.len() => i,
                None => break,
            };
            let reg = &frames.last().unwrap().regs[arg.reg.0 as usize];
            // Borrowed: the argument registers outlive this call.
            slots[idx] = Some(self.heap.deref_value(reg).clone());
        }

        match self.build_cookie(&slots) {
            Ok(cookie) => {
                if cookie.contains('\0') {
                    let msg = "Header may not contain NUL bytes".to_string();
                    self.emit_warning(host, msg, unit_id, line);
                    return BuiltinOutcome::Value(Value::Bool(false));
                }
                if self.http.headers_sent {
                    let msg = "Cannot modify header information - headers already sent".to_string();
                    self.emit_warning(host, msg, unit_id, line);
                    return BuiltinOutcome::Value(Value::Bool(false));
                }
                self.http
                    .add_header(&format!("Set-Cookie: {cookie}"), false, None);
                BuiltinOutcome::Value(Value::Bool(true))
            }
            Err((class, msg)) => BuiltinOutcome::Throw(self.alloc_exc(
                class,
                format!("setcookie(): {msg}"),
                unit_id,
                line,
            )),
        }
    }

    fn build_cookie(&self, slots: &[Option<Value>; 7]) -> Result<String, (&'static [u8], String)> {
        const FORBIDDEN: &str =
            r#"cannot contain ",", ";", " ", "\t", "\r", "\n", "\013", or "\014""#;
        let is_forbidden =
            |c: char| matches!(c, ',' | ';' | ' ' | '\t' | '\r' | '\n' | '\x0b' | '\x0c');
        let text = |v: &Value| String::from_utf8_lossy(&v.to_echo_bytes(&self.heap)).into_owned();
        let value_error = |msg: String| (b"ValueError".as_slice(), msg);

        let name = slots[0].as_ref().map(&text).unwrap_or_default();
        let value = slots[1].as_ref().map(&text).unwrap_or_default();
        let mut expires = 0i64;
        let mut path = slots[3].as_ref().map(&text).unwrap_or_default();
        let mut domain = slots[4].as_ref().map(&text).unwrap_or_default();
        let mut secure = slots[5].as_ref().is_some_and(|v| v.to_bool(&self.heap));
        let mut httponly = slots[6].as_ref().is_some_and(|v| v.to_bool(&self.heap));
        let mut samesite = String::new();
        let mut partitioned = false;

        match &slots[2] {
            Some(Value::Array(aid)) => {
                if slots[3..].iter().any(Option::is_some) {
                    return Err((
                        b"ArgumentCountError",
                        "Expects exactly 3 arguments when argument #3 ($expires_or_options) is an array"
                            .to_string(),
                    ));
                }
                for (k, v) in self.heap.array(*aid).raw_entries().iter().flatten() {
                    let ArrayKey::Bytes(key) = k else {
                        return Err(value_error("option array cannot have numeric keys".into()));
                    };
                    let v = self.heap.deref_value(v);
                    match key.to_ascii_lowercase().as_slice() {
                        b"expires" => expires = v.to_int(&self.heap),
                        b"path" => path = text(v),
                        b"domain" => domain = text(v),
                        b"secure" => secure = v.to_bool(&self.heap),
                        b"httponly" => httponly = v.to_bool(&self.heap),
                        b"samesite" => samesite = text(v),
                        b"partitioned" => partitioned = v.to_bool(&self.heap),
                        _ => {
                            return Err(value_error(format!(
                                "option \"{}\" is invalid",
                                String::from_utf8_lossy(key)
                            )));
                        }
                    }
                }
            }
            Some(v) => expires = v.to_int(&self.heap),
            None => {}
        }

        if name.is_empty() {
            return Err(value_error("Argument #1 ($name) must not be empty".into()));
        }
        if name.contains(|c| c == '=' || is_forbidden(c)) {
            return Err(value_error(
                r#"Argument #1 ($name) cannot contain "=", ",", ";", " ", "\t", "\r", "\n", "\013", or "\014""#
                    .into(),
            ));
        }
        for (label, v) in [
            ("\"path\" option", &path),
            ("\"domain\" option", &domain),
            ("\"samesite\" option", &samesite),
        ] {
            if v.contains(is_forbidden) {
                return Err(value_error(format!("{label} {FORBIDDEN}")));
            }
        }
        if partitioned && !secure {
            return Err(value_error(
                "\"partitioned\" option cannot be used without \"secure\" option".into(),
            ));
        }

        let http_date =
            |ts: i64| crate::ext_date::format_php_date("D, d M Y H:i:s \\G\\M\\T", ts, 0);
        let mut cookie = format!("{name}=");
        if value.is_empty() {
            // An empty value deletes the cookie.
            cookie.push_str(&format!("deleted; expires={}; Max-Age=0", http_date(1)));
        } else {
            cookie.push_str(&url_encode(value.as_bytes()));
            if expires > 0 {
                // 9999-12-31T23:59:59Z
                if expires > 253_402_300_799 {
                    return Err(value_error(
                        "\"expires\" option cannot have a year greater than 9999".into(),
                    ));
                }
                let max_age = (expires - crate::ext_date::now_unix_secs()).max(0);
                cookie.push_str(&format!(
                    "; expires={}; Max-Age={max_age}",
                    http_date(expires)
                ));
            }
        }
        for (attr, v) in [("path", &path), ("domain", &domain)] {
            if !v.is_empty() {
                cookie.push_str(&format!("; {attr}={v}"));
            }
        }
        if secure {
            cookie.push_str("; secure");
        }
        if httponly {
            cookie.push_str("; HttpOnly");
        }
        if !samesite.is_empty() {
            cookie.push_str(&format!("; SameSite={samesite}"));
        }
        if partitioned {
            cookie.push_str("; Partitioned");
        }
        Ok(cookie)
    }

    fn arg_bytes(&self, spec: &CallSpec, frames: &[CallFrame], idx: usize) -> Vec<u8> {
        spec.args
            .get(idx)
            .map(|a| frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap))
            .unwrap_or_default()
    }

    fn arg_string(&self, spec: &CallSpec, frames: &[CallFrame], idx: usize) -> String {
        String::from_utf8_lossy(&self.arg_bytes(spec, frames, idx)).into_owned()
    }

    fn arg_int(&self, spec: &CallSpec, frames: &[CallFrame], idx: usize, default: i64) -> i64 {
        spec.args.get(idx).map_or(default, |a| {
            frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
        })
    }
}

/// Signatures of the functions `dispatch_builtin` and its helpers implement, sorted by name.
#[rustfmt::skip]
pub(crate) const DISPATCHED_FUNCTIONS: &[&str] = &[
    "abs(int|float $num)",
    "array_filter(array $array, ?callable $callback = ?, int $mode = ?)",
    "array_is_list(array $array)",
    "array_key_exists(mixed $key, array $array)",
    "array_keys(array $array, mixed $filter_value = ?, bool $strict = ?)",
    "array_map(?callable $callback, array $array, array ...$arrays)",
    "array_merge(array ...$arrays)",
    "array_pop(array &$array)",
    "array_push(array &$array, mixed ...$values)",
    "array_reverse(array $array, bool $preserve_keys = ?)",
    "array_search(mixed $needle, array $haystack, bool $strict = ?)",
    "array_slice(array $array, int $offset, ?int $length = ?, bool $preserve_keys = ?)",
    "array_values(array $array)",
    "base64_decode(string $string, bool $strict = ?)",
    "base64_encode(string $string)",
    "basename(string $path, string $suffix = ?)",
    "bin2hex(string $string)",
    "boolval(mixed $value)",
    "call_user_func(callable $callback, mixed ...$args)",
    "call_user_func_array(callable $callback, array $args)",
    "chr(int $codepoint)",
    "class_alias(string $class, string $alias, bool $autoload = ?)",
    "class_exists(string $class, bool $autoload = ?)",
    "count(Countable|array $value, int $mode = ?)",
    "crc32(string $string)",
    "ctype_alnum(mixed $text)",
    "ctype_alpha(mixed $text)",
    "ctype_cntrl(mixed $text)",
    "ctype_digit(mixed $text)",
    "ctype_graph(mixed $text)",
    "ctype_lower(mixed $text)",
    "ctype_print(mixed $text)",
    "ctype_punct(mixed $text)",
    "ctype_space(mixed $text)",
    "ctype_upper(mixed $text)",
    "ctype_xdigit(mixed $text)",
    "date(string $format, ?int $timestamp = ?)",
    "date_default_timezone_get()",
    "date_default_timezone_set(string $timezoneId)",
    "define(string $constant_name, mixed $value, bool $case_insensitive = ?)",
    "defined(string $constant_name)",
    "dirname(string $path, int $levels = ?)",
    "enum_exists(string $enum, bool $autoload = ?)",
    "explode(string $separator, string $string, int $limit = ?)",
    "extension_loaded(string $extension)",
    "filter_var(mixed $value, int $filter = ?, array|int $options = ?)",
    "function_exists(string $function)",
    "gc_collect_cycles()",
    "get_class(object $object = ?)",
    "get_loaded_extensions(bool $zend_extensions = ?)",
    "getcwd()",
    "gettype(mixed $value)",
    "gmdate(string $format, ?int $timestamp = ?)",
    "gzcompress(string $data, int $level = ?, int $encoding = ?)",
    "gzdecode(string $data, int $max_length = ?)",
    "gzdeflate(string $data, int $level = ?, int $encoding = ?)",
    "gzencode(string $data, int $level = ?, int $encoding = ?)",
    "gzinflate(string $data, int $max_length = ?)",
    "gzuncompress(string $data, int $max_length = ?)",
    "hash(string $algo, string $data, bool $binary = ?, array $options = ?)",
    "hash_algos()",
    "hash_equals(string $known_string, string $user_string)",
    "hash_file(string $algo, string $filename, bool $binary = ?, array $options = ?)",
    "hash_hmac(string $algo, string $data, string $key, bool $binary = ?)",
    "header(string $header, bool $replace = ?, int $response_code = ?)",
    "headers_list()",
    "headers_sent(mixed &$filename = ?, mixed &$line = ?)",
    "hex2bin(string $string)",
    "hrtime(bool $as_number = ?)",
    "htmlspecialchars(string $string, int $flags = ?, ?string $encoding = ?, bool $double_encode = ?)",
    "http_response_code(int $response_code = ?)",
    "implode(array|string $separator, ?array $array = ?)",
    "in_array(mixed $needle, array $haystack, bool $strict = ?)",
    "interface_exists(string $interface, bool $autoload = ?)",
    "intval(mixed $value, int $base = ?)",
    "is_array(mixed $value)",
    "is_bool(mixed $value)",
    "is_float(mixed $value)",
    "is_int(mixed $value)",
    "is_null(mixed $value)",
    "is_numeric(mixed $value)",
    "is_object(mixed $value)",
    "is_string(mixed $value)",
    "join(array|string $separator, ?array $array = ?)",
    "json_decode(string $json, ?bool $associative = ?, int $depth = ?, int $flags = ?)",
    "json_encode(mixed $value, int $flags = ?, int $depth = ?)",
    "json_last_error()",
    "json_last_error_msg()",
    "ltrim(string $string, string $characters = ?)",
    "max(mixed $value, mixed ...$values)",
    "mb_check_encoding(array|string|null $value = ?, ?string $encoding = ?)",
    "mb_chr(int $codepoint, ?string $encoding = ?)",
    "mb_convert_encoding(array|string $string, string $to_encoding, array|string|null $from_encoding = ?)",
    "mb_detect_encoding(string $string, array|string|null $encodings = ?, bool $strict = ?)",
    "mb_internal_encoding(?string $encoding = ?)",
    "mb_ord(string $string, ?string $encoding = ?)",
    "mb_str_split(string $string, int $length = ?, ?string $encoding = ?)",
    "mb_stripos(string $haystack, string $needle, int $offset = ?, ?string $encoding = ?)",
    "mb_strlen(string $string, ?string $encoding = ?)",
    "mb_strpos(string $haystack, string $needle, int $offset = ?, ?string $encoding = ?)",
    "mb_strrpos(string $haystack, string $needle, int $offset = ?, ?string $encoding = ?)",
    "mb_strtolower(string $string, ?string $encoding = ?)",
    "mb_strtoupper(string $string, ?string $encoding = ?)",
    "mb_substr(string $string, int $start, ?int $length = ?, ?string $encoding = ?)",
    "md5(string $string, bool $binary = ?)",
    "method_exists(mixed $object_or_class, string $method)",
    "microtime(bool $as_float = ?)",
    "mime_content_type(mixed $filename)",
    "min(mixed $value, mixed ...$values)",
    "mktime(int $hour, ?int $minute = ?, ?int $second = ?, ?int $month = ?, ?int $day = ?, ?int $year = ?)",
    "number_format(float $num, int $decimals = ?, ?string $decimal_separator = ?, ?string $thousands_separator = ',')",
    "ob_end_clean()",
    "ob_end_flush()",
    "ob_flush()",
    "ob_get_clean()",
    "ob_get_contents()",
    "ob_get_level()",
    "ob_start(mixed $callback = ?, int $chunk_size = ?, int $flags = ?)",
    "openssl_digest(string $data, string $digest_algo, bool $binary = ?)",
    "openssl_random_pseudo_bytes(int $length, mixed &$strong_result = ?)",
    "ord(string $character)",
    "php_sapi_name()",
    "php_uname(string $mode = ?)",
    "phpinfo(int $flags = ?)",
    "phpversion(?string $extension = ?)",
    "preg_grep(string $pattern, array $array, int $flags = ?)",
    "preg_last_error()",
    "preg_last_error_msg()",
    "preg_match(string $pattern, string $subject, mixed &$matches = ?, int $flags = ?, int $offset = ?)",
    "preg_match_all(string $pattern, string $subject, mixed &$matches = ?, int $flags = ?, int $offset = ?)",
    "preg_quote(string $str, ?string $delimiter = ?)",
    "preg_replace(array|string $pattern, array|string $replacement, array|string $subject, int $limit = ?, mixed &$count = ?)",
    "preg_replace_callback(array|string $pattern, callable $callback, array|string $subject, int $limit = ?, mixed &$count = ?, int $flags = ?)",
    "preg_split(string $pattern, string $subject, int $limit = ?, int $flags = ?)",
    "property_exists(mixed $object_or_class, string $property)",
    "random_bytes(int $length)",
    "random_int(int $min, int $max)",
    "range(string|int|float $start, string|int|float $end, int|float $step = ?)",
    "register_shutdown_function(callable $callback, mixed ...$args)",
    "rtrim(string $string, string $characters = ?)",
    "session_destroy()",
    "session_id(?string $id = ?)",
    "session_start(array $options = ?)",
    "setcookie(string $name, string $value = ?, array|int $expires_or_options = ?, string $path = ?, string $domain = ?, bool $secure = ?, bool $httponly = ?)",
    "sha1(string $string, bool $binary = ?)",
    "spl_autoload_register(?callable $callback = ?, bool $throw = ?, bool $prepend = ?)",
    "spl_object_hash(object $object)",
    "spl_object_id(object $object)",
    "sprintf(string $format, mixed ...$values)",
    "str_contains(string $haystack, string $needle)",
    "str_ends_with(string $haystack, string $needle)",
    "str_repeat(string $string, int $times)",
    "str_starts_with(string $haystack, string $needle)",
    "strlen(string $string)",
    "strncmp(string $string1, string $string2, int $length)",
    "strpos(string $haystack, string $needle, int $offset = ?)",
    "strtolower(string $string)",
    "strtotime(string $datetime, ?int $baseTimestamp = ?)",
    "strtoupper(string $string)",
    "strval(mixed $value)",
    "substr(string $string, int $offset, ?int $length = ?)",
    "sys_get_temp_dir()",
    "time()",
    "token_get_all(string $code, int $flags = ?)",
    "token_name(int $id)",
    "trim(string $string, string $characters = ?)",
    "version_compare(string $version1, string $version2, ?string $operator = ?)",
    "zend_version()",
];

/// Whether PHPX implements a global function of this lowercase name.
pub(crate) fn is_builtin_function(lower: &[u8]) -> bool {
    crate::native::lookup(lower).is_some()
}

/// Every global function PHPX implements, sorted.
pub fn builtin_function_names() -> Vec<&'static str> {
    let mut all: Vec<_> = crate::native::names().collect();
    all.sort_unstable();
    all
}

/// Digits after which PHP stops honouring a requested float precision.
const MAX_FLOAT_DECIMALS: i64 = 53;

/// `rawurlencode()` (RFC 3986), as applied to cookie values.
fn url_encode(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `number_format()`: round half away from zero and group the integer digits.
fn number_format(n: f64, dec: usize, point: &[u8], thousands: &[u8]) -> Vec<u8> {
    let scale = 10f64.powi(dec as i32);
    let scaled = (n * scale).round();
    // Beyond 2^53 there is no fraction left to round.
    let rounded = if scaled.abs() < 9_007_199_254_740_992.0 {
        scaled / scale
    } else {
        n
    };
    let digits = format!("{:.dec$}", rounded.abs());
    let (int, frac) = digits.split_once('.').unwrap_or((&digits, ""));
    let mut out = Vec::with_capacity(digits.len() + digits.len() / 3 + 1);
    if rounded < 0.0 {
        out.push(b'-');
    }
    if !rounded.is_finite() {
        out.extend_from_slice(int.to_ascii_lowercase().as_bytes());
        return out;
    }
    for (i, d) in int.bytes().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.extend_from_slice(thousands);
        }
        out.push(d);
    }
    if !frac.is_empty() {
        out.extend_from_slice(point);
        out.extend_from_slice(frac.as_bytes());
    }
    out
}

fn format_sprintf(
    fmt: &[u8],
    spec: &CallSpec,
    frames: &[CallFrame],
    heap: &crate::heap::Heap,
) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(fmt.len());
    let mut i = 0;
    let mut arg_idx = 1usize;
    while i < fmt.len() {
        if fmt[i] == b'%' && i + 1 < fmt.len() {
            i += 1;
            if fmt[i] == b'%' {
                out.push(b'%');
                i += 1;
                continue;
            }
            // Optional zero-pad/width/precision (e.g., `%02d`, `%.2f`)
            let mut pad_char = b' ';
            if fmt[i] == b'0' {
                pad_char = b'0';
                i += 1;
            }
            let mut width: usize = 0;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add((fmt[i] - b'0') as usize);
                i += 1;
            }
            if width >= i32::MAX as usize {
                return Err("Width must be greater than zero and less than 2147483647");
            }
            let mut prec: Option<usize> = None;
            if i < fmt.len() && fmt[i] == b'.' {
                i += 1;
                let mut p = 0usize;
                while i < fmt.len() && fmt[i].is_ascii_digit() {
                    p = p
                        .saturating_mul(10)
                        .saturating_add((fmt[i] - b'0') as usize);
                    i += 1;
                }
                prec = Some(p);
            }
            if i >= fmt.len() {
                break;
            }
            let conv = fmt[i];
            i += 1;
            let val = spec
                .args
                .get(arg_idx)
                .map(|a| &frames.last().unwrap().regs[a.reg.0 as usize]);
            arg_idx += 1;
            let formatted = match conv {
                b's' => val.map_or_else(Vec::new, |v| v.to_echo_bytes(heap)),
                b'd' | b'i' => val.map_or(0, |v| v.to_int(heap)).to_string().into_bytes(),
                b'f' | b'F' => {
                    let f = val.map_or(0.0, |v| v.to_float(heap));
                    let p = prec.unwrap_or(6).min(MAX_FLOAT_DECIMALS as usize);
                    format!("{f:.p$}").into_bytes()
                }
                b'x' => format!("{:x}", val.map_or(0, |v| v.to_int(heap))).into_bytes(),
                b'X' => format!("{:X}", val.map_or(0, |v| v.to_int(heap))).into_bytes(),
                _ => vec![b'%', conv],
            };
            if out.len().saturating_add(width.max(formatted.len())) > MAX_BUILTIN_STRING {
                return Err("sprintf(): Result exceeds maximum 64 MiB safety limit");
            }
            if formatted.len() < width {
                for _ in 0..(width - formatted.len()) {
                    out.push(pad_char);
                }
            }
            out.extend_from_slice(&formatted);
        } else {
            out.push(fmt[i]);
            i += 1;
        }
    }
    Ok(out)
}
