//! What library functions need to know about variables, classes, and callables.

use super::*;
use crate::value::Number;

impl Vm {
    /// Assign an owned value to a variable by name.
    pub(crate) fn set_var(&mut self, frames: &mut [CallFrame], name: &[u8], val: Value) {
        let scope = self.scope_of(frames, name);
        let cell = self.ensure_frame_var_ref(frames, scope, name);
        self.heap.set_ref_val(cell, val);
        self.heap.release_ref(cell);
    }

    /// Make a variable refer to an owned cell.
    pub(crate) fn bind_var(&mut self, frames: &mut [CallFrame], name: &[u8], cell: RefId) {
        let top = frames.len() - 1;
        if frames[top].shares_scope {
            self.share_variable(frames, top, name, cell);
        }
        let slot = self.var_slot(frames[top].func_ref, name);
        let old = match slot {
            Some(r) => std::mem::replace(&mut frames[top].regs[r.0 as usize], Value::Ref(cell)),
            None if frames[top].shares_scope => Value::Ref(cell),
            None => frames[top]
                .extra_vars
                .insert(name, cell)
                .map_or(Value::Undefined, Value::Ref),
        };
        self.heap.release_value(&old);
    }

    /// Variables of the current scope by name, with owned values.
    pub(crate) fn visible_variables(&mut self, frames: &[CallFrame]) -> PhpArray {
        let mut names: Vec<Vec<u8>> = Vec::new();
        let mut idx = frames.len() - 1;
        while frames[idx].is_scratch && idx > 0 {
            idx -= 1;
        }
        let mut layers = vec![idx];
        while frames[idx].shares_scope && idx > 0 {
            idx -= 1;
            layers.push(idx);
        }
        if idx == 0 {
            names
                .extend([&b"_GET"[..], b"_POST", b"_COOKIE", b"argv", b"argc"].map(<[u8]>::to_vec));
        }
        for idx in layers.into_iter().rev() {
            let frame = &frames[idx];
            let slots = self.chunk(frame.func_ref).var_slots.iter();
            names.extend(slots.map(|(n, _)| n.clone()));
            names.extend(
                frame
                    .extra_vars
                    .ordered()
                    .into_iter()
                    .map(|(n, _)| n.to_vec()),
            );
        }
        let mut out = PhpArray::new();
        for name in names {
            let key = ArrayKey::from_value(&Value::bytes(name.clone()));
            if name == b"this" || out.get(&key).is_some() {
                continue;
            }
            match self.find_var(frames, &name) {
                Value::Undefined => {}
                v => {
                    out.insert(key, v);
                }
            }
        }
        out
    }

    /// Names of the traits a class uses itself.
    pub(crate) fn used_traits(&self, class: &[u8]) -> Vec<Vec<u8>> {
        let key = normalize_class_name(class);
        let found = self.declared_classes.iter().find_map(|(unit, at)| {
            let bp = &self.units[unit.0].classes[*at as usize];
            (normalize_class_name(&bp.name) == key).then_some(&bp.traits)
        });
        let names = found.into_iter().flatten();
        names
            .map(|n| {
                self.class_def(n)
                    .map_or_else(|| n.clone(), |d| d.name.to_vec())
            })
            .collect()
    }

    /// Names of the declared classes of some kind. Those written in cuaPHP come first.
    pub(crate) fn declared_names(&self, wanted: fn(ClassKind) -> bool) -> Vec<Vec<u8>> {
        let mut found: Vec<_> = self
            .declared_classes
            .iter()
            .filter_map(|(unit, at)| {
                let own = self.units[unit.0].source_path.is_some();
                let bp = &self.units[unit.0].classes[*at as usize];
                let def = self.class_def(&bp.name).filter(|d| wanted(d.kind))?;
                Some((own, unit.0, *at, def.name.to_vec()))
            })
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, _, _, name)| name).collect()
    }

    /// `is_callable()`: whether a value can be called from the current scope.
    pub(crate) fn is_callable_from(
        &mut self,
        frames: &mut Vec<CallFrame>,
        val: &Value,
        host: &mut dyn Host,
    ) -> Result<bool, Diagnostic> {
        let (class, object, method) = match self.heap.deref_value(val).clone() {
            Value::Closure(_) => return Ok(true),
            Value::Object(oid) => {
                let class = self.heap.object(oid).class_name.to_vec();
                (class, Some(oid), b"__invoke".to_vec())
            }
            Value::Bytes(name) => match name.windows(2).position(|w| w == b"::") {
                Some(at) => (name[..at].to_vec(), None, name[at + 2..].to_vec()),
                None => {
                    let name = name
                        .strip_prefix(b"\\")
                        .unwrap_or(&name)
                        .to_ascii_lowercase();
                    return Ok(
                        self.fn_table.contains_key(&name) || crate::native::lookup(&name).is_some()
                    );
                }
            },
            Value::Array(id) => {
                let arr = self.heap.array(id);
                let part = |i| {
                    let v = arr.get(&ArrayKey::Int(i)).filter(|_| arr.len() == 2);
                    v.map(|v| self.heap.deref_value(v).clone())
                };
                match (part(0), part(1)) {
                    (Some(Value::Object(oid)), Some(Value::Bytes(m))) => (
                        self.heap.object(oid).class_name.to_vec(),
                        Some(oid),
                        m.into_vec(),
                    ),
                    (Some(Value::Bytes(c)), Some(Value::Bytes(m))) => {
                        (c.into_vec(), None, m.into_vec())
                    }
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        let own = |f: &CallFrame| f.declaring_class.as_ref().map(|s| s.to_vec());
        let scope = frames.last().and_then(own);
        let mut resolve = |vm: &mut Self, class: &[u8]| -> Result<Option<Vec<u8>>, Diagnostic> {
            Ok(match class.to_ascii_lowercase().as_slice() {
                b"self" => scope.clone(),
                b"static" => frames
                    .last()
                    .and_then(|f| f.called_class.as_ref().map(|s| s.to_vec())),
                b"parent" => scope.as_ref().and_then(|s| vm.class_def(s)?.parent.clone()),
                _ => {
                    vm.ensure_class_loaded(frames, class, host)?;
                    Some(class.to_vec())
                }
            })
        };
        let Some(mut class) = resolve(self, &class)? else {
            return Ok(false);
        };
        let mut method = method;
        if let Some(at) = method.windows(2).position(|w| w == b"::") {
            let prefix = method[..at].to_vec();
            method.drain(..at + 2);
            class = match resolve(self, &prefix)? {
                Some(c) => c,
                None => return Ok(false),
            };
        }
        let lower = method.to_ascii_lowercase();
        let Some(def) = self.class_def(&class).cloned() else {
            return Ok(is_builtin_class(&class));
        };
        let this = object.or_else(|| {
            let this = self.current_this_object(frames)?;
            let name = &self.heap.object(this).class_name;
            self.class_is_instance_of(name, &def.name).then_some(this)
        });
        let fallback = |name: &[u8]| def.methods.contains_key(name);
        let magic = (this.is_some() && fallback(b"__call")) || fallback(b"__callstatic");
        Ok(match def.methods.get(&lower) {
            Some(m) if m.is_abstract => false,
            Some(m) if !self.can_access(frames, &m.owner_class, m.visibility) => magic,
            Some(m) => m.is_static || this.is_some(),
            None => magic,
        })
    }

    /// `(array)`, of an owned value.
    pub(crate) fn cast_to_array(&mut self, v: Value) -> Value {
        let arr = match v {
            Value::Array(id) => return Value::Array(id),
            Value::Null | Value::Undefined => PhpArray::new(),
            Value::Object(oid) => {
                let arr = self.mangled_properties(oid);
                self.heap.release_object(oid);
                arr
            }
            other => {
                let mut arr = PhpArray::new();
                arr.push(other);
                arr
            }
        };
        Value::Array(self.heap.alloc_array(arr))
    }

    /// `(object)`, of an owned value.
    pub(crate) fn cast_to_object(&mut self, v: Value) -> Value {
        let mut prop_order = Vec::new();
        let mut props = crate::tables::PropMap::new();
        match v {
            Value::Object(oid) => return Value::Object(oid),
            Value::Closure(_) | Value::Generator(_) => return v,
            Value::Array(id) => {
                let live = self.heap.array(id).iter_cloned();
                let entries: Vec<(ArrayKey, Value)> = live.collect();
                for (k, v) in entries {
                    let name = match k {
                        ArrayKey::Int(n) => n.to_string().into_bytes(),
                        ArrayKey::Bytes(b) => b.into_vec(),
                    };
                    let v = crate::ext_array::keep(self, &v);
                    prop_order.push(name.clone());
                    props.insert(name, v);
                }
                self.heap.release_array(id);
            }
            Value::Null | Value::Undefined => {}
            other => {
                prop_order.push(b"scalar".to_vec());
                props.insert(b"scalar".to_vec(), other);
            }
        }
        Value::Object(self.heap.alloc_object(ObjectInstance::with_dynamic_props(
            &b"stdClass"[..],
            prop_order,
            props,
        )))
    }

    /// `$a ** $b` of numbers.
    pub(crate) fn pow_values(&self, a: &Value, b: &Value) -> Value {
        let (a, b) = (a.to_number(&self.heap), b.to_number(&self.heap));
        if let (Number::Int(base), Number::Int(exp)) = (a, b)
            && exp >= 0
        {
            let exact = match (base, u32::try_from(exp)) {
                (0 | 1, _) => Some(if exp == 0 { 1 } else { base }),
                (-1, _) => Some(if exp % 2 == 0 { 1 } else { -1 }),
                (_, Ok(exp)) => base.checked_pow(exp),
                _ => None,
            };
            if let Some(n) = exact {
                return Value::Int(n);
            }
        }
        Value::Float(a.as_f64().powf(b.as_f64()))
    }
}
