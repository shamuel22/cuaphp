//! Functions about classes, callables, and the end of the script.

use crate::bytecode::CallSpec;
use crate::heap::{ArrayKey, normalize_class_name};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

impl Vm {
    pub(crate) fn try_invoke_text_and_misc_builtin(
        &mut self,
        lower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        let arg_b = |this: &Self, i: usize| -> Vec<u8> {
            spec.args
                .get(i)
                .map(|a| frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&this.heap))
                .unwrap_or_default()
        };
        match lower {
            // --- Output buffering (`ob_*`) ---
            // --- Lifecycle & Composer/Laravel Runtime Helpers ---
            b"register_shutdown_function" => {
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.shutdown_callbacks.push(cb);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Null)))
            }
            b"class_alias" => {
                let orig = arg_b(self, 0);
                let alias = arg_b(self, 1);
                let orig_key = normalize_class_name(&orig);
                self.ensure_class_loaded(frames, &orig, host)?;
                if let Some(cdef) = self.classes.get(&orig_key).cloned() {
                    let alias_key = normalize_class_name(&alias);
                    self.classes.insert(alias_key, cdef);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
                } else {
                    let msg = format!("Class \"{}\" not found", String::from_utf8_lossy(&orig));
                    let (unit, line) = self.current_site(frames);
                    self.emit_warning(host, msg, unit, line);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }
            b"spl_object_id" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let id = i64::from(self.heap.object_handle(&v));
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(Value::Int(id))))
            }
            b"spl_object_hash" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let s = format!("{:032x}", self.heap.object_handle(&v));
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(Value::bytes(s.into_bytes()))))
            }
            b"call_user_func" => {
                let cb = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut vals = Vec::new();
                for a in spec.args.iter().skip(1) {
                    vals.push(self.read_deref(frames, a.reg));
                }
                let res = self.invoke_callable_returning_value(frames, cb, vals, host)?;
                Ok(Some(BuiltinOutcome::Value(res)))
            }
            b"call_user_func_array" => {
                let cb = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let arr_v = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut vals = Vec::new();
                if let Value::Array(aid) = arr_v {
                    let live = self.heap.array(aid).raw_entries().iter().flatten();
                    let entries: Vec<_> = live.cloned().collect();
                    for (key, v) in entries {
                        let name = match key {
                            ArrayKey::Bytes(name) => Some(name.into_vec()),
                            ArrayKey::Int(_) => None,
                        };
                        let after_named = vals.last().is_some_and(|(n, _)| Option::is_some(n));
                        if name.is_none() && after_named {
                            self.release_all(vals.into_iter().map(|(_, v)| v));
                            self.heap.release_array(aid);
                            self.heap.release_value(&cb);
                            let msg = "Cannot use positional argument after named argument";
                            return Err(self.error(frames, msg));
                        }
                        vals.push((name, self.heap.clone_deref(&v)));
                    }
                    self.heap.release_array(aid);
                } else {
                    self.heap.release_value(&arr_v);
                }
                let res = self.invoke_callable_named(frames, cb, vals, host)?;
                Ok(Some(BuiltinOutcome::Value(res)))
            }
            _ => Ok(None),
        }
    }
}
