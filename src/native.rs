//! Table-driven built-in functions.
//!
//! Each function is declared with its PHP signature. The signature drives argument binding
//! (positional, named, by reference), arity errors, and scalar coercion, so an implementation
//! only sees values of the declared types.

// The by-reference and callback helpers serve the array functions, which are being moved here.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::bytecode::{CallSpec, Reg, TypeHint, UnitId};
use crate::heap::{ExceptionId, PhpArray};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::value::{Value, given_type_name, type_hint_display};
use crate::vm::{CallFrame, E_WARNING, PhpError, Vm, unit_bytes};

/// Why a built-in did not return.
pub(crate) enum Fail {
    Throw(ExceptionId),
    Abort(Diagnostic),
}

impl From<Diagnostic> for Fail {
    fn from(d: Diagnostic) -> Self {
        Self::Abort(d)
    }
}

pub(crate) type NativeResult = Result<Value, Fail>;
pub(crate) type NativeFn = fn(&mut Vm, &mut Call<'_, '_>) -> NativeResult;

/// `(PHP signature, implementation)`; e.g. `"substr(string $string, int $offset, ?int $length = null)"`.
pub(crate) type NativeDecl = (&'static str, NativeFn);

pub(crate) struct Param {
    pub(crate) name: &'static str,
    hint: Option<TypeHint>,
    pub(crate) by_ref: bool,
    optional: bool,
    variadic: bool,
}

pub(crate) struct Native {
    pub(crate) name: &'static str,
    pub(crate) params: Vec<Param>,
    func: NativeFn,
}

/// One invocation of a native function.
pub(crate) struct Call<'a, 'h> {
    pub(crate) name: &'static str,
    /// Coerced arguments in parameter order, then variadic ones. Omitted optionals are
    /// `Value::Undefined`. Owned by the call and released when it ends.
    pub(crate) args: Vec<Value>,
    slots: Vec<Option<Reg>>,
    pub(crate) frames: &'a mut Vec<CallFrame>,
    pub(crate) host: &'h mut dyn Host,
    pub(crate) unit: UnitId,
    pub(crate) line: Option<u32>,
}

fn parse_hint(ty: &str) -> Option<TypeHint> {
    if let Some(inner) = ty.strip_prefix('?') {
        return parse_hint(inner).map(|h| TypeHint::Nullable(Box::new(h)));
    }
    if ty.contains('|') {
        return Some(TypeHint::Union(
            ty.split('|').filter_map(parse_hint).collect(),
        ));
    }
    Some(match ty {
        "int" => TypeHint::Int,
        "float" => TypeHint::Float,
        "string" => TypeHint::String,
        "bool" => TypeHint::Bool,
        "array" => TypeHint::Array,
        "null" => TypeHint::Null,
        "callable" => TypeHint::Callable,
        "object" => TypeHint::Object,
        "mixed" => return None,
        class => TypeHint::Named(class.as_bytes().to_vec()),
    })
}

fn parse_decl((sig, func): &NativeDecl) -> Native {
    let (name, rest) = sig.split_once('(').expect("signature with parameter list");
    let list = rest.trim_end_matches(')');
    let params = list
        .split(", ")
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (decl, optional) = match p.split_once(" = ") {
                Some((d, _)) => (d, true),
                None => (p, false),
            };
            let (ty, var) = decl.split_once(' ').unwrap_or(("mixed", decl));
            let by_ref = var.starts_with('&');
            let var = var.trim_start_matches('&');
            let variadic = var.starts_with("...");
            Param {
                name: var.trim_start_matches("...").trim_start_matches('$'),
                hint: parse_hint(ty),
                by_ref,
                optional: optional || variadic,
                variadic,
            }
        })
        .collect();
    Native {
        name,
        params,
        func: *func,
    }
}

fn table() -> &'static HashMap<&'static [u8], Native> {
    static TABLE: OnceLock<HashMap<&'static [u8], Native>> = OnceLock::new();
    TABLE.get_or_init(|| {
        [
            crate::dump::FUNCTIONS,
            crate::ext_fs::FUNCTIONS,
            crate::ext_runtime::FUNCTIONS,
        ]
        .into_iter()
        .flatten()
        .map(parse_decl)
        .map(|n| (n.name.as_bytes(), n))
        .collect()
    })
}

/// Native function by lowercase name.
pub(crate) fn lookup(lower: &[u8]) -> Option<&'static Native> {
    table().get(lower)
}

pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    table().values().map(|n| n.name)
}

impl Vm {
    pub(crate) fn call_native(
        &mut self,
        native: &'static Native,
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let (args, slots) = match self.bind_native_args(native, spec, frames, unit, line) {
            Ok(bound) => bound,
            Err(exc) => return Ok(BuiltinOutcome::Throw(exc)),
        };
        let mut call = Call {
            name: native.name,
            args,
            slots,
            frames,
            host,
            unit,
            line,
        };
        let result = (native.func)(self, &mut call);
        let args = std::mem::take(&mut call.args);
        self.release_all(args);
        match result {
            Ok(v) => Ok(BuiltinOutcome::Value(v)),
            Err(Fail::Throw(exc)) => Ok(BuiltinOutcome::Throw(exc)),
            Err(Fail::Abort(diag)) => Err(diag),
        }
    }

    #[allow(clippy::type_complexity)]
    fn bind_native_args(
        &mut self,
        native: &'static Native,
        spec: &CallSpec,
        frames: &[CallFrame],
        unit: UnitId,
        line: Option<u32>,
    ) -> Result<(Vec<Value>, Vec<Option<Reg>>), ExceptionId> {
        let fixed = native.params.iter().take_while(|p| !p.variadic).count();
        let variadic = native.params.get(fixed);
        let mut regs: Vec<Option<(Reg, Option<Reg>)>> = vec![None; fixed];
        let mut extra = Vec::new();
        for (i, arg) in spec.args.iter().enumerate() {
            let idx = match arg.name {
                Some(n) => {
                    let name = unit_bytes(&self.units[unit.0], n);
                    match native.params[..fixed]
                        .iter()
                        .position(|p| p.name.as_bytes() == name)
                    {
                        Some(idx) => idx,
                        None => {
                            let msg = format!(
                                "Unknown named parameter ${}",
                                String::from_utf8_lossy(name)
                            );
                            return Err(self.alloc_exc(b"Error", msg, unit, line));
                        }
                    }
                }
                None => i,
            };
            if idx < fixed {
                regs[idx] = Some((arg.reg, arg.ref_slot));
            } else {
                extra.push((arg.reg, arg.ref_slot));
            }
        }
        let required = native.params.iter().filter(|p| !p.optional).count();
        let too_many = variadic.is_none() && !extra.is_empty();
        let missing = regs
            .iter()
            .zip(&native.params)
            .position(|(r, p)| r.is_none() && !p.optional);
        if too_many || missing.is_some() {
            let given = spec.args.len();
            let msg = if given < required || too_many {
                let (bound, n) = if too_many {
                    (
                        if required == fixed {
                            "exactly"
                        } else {
                            "at most"
                        },
                        fixed,
                    )
                } else if required == native.params.len() {
                    ("exactly", required)
                } else {
                    ("at least", required)
                };
                format!(
                    "{}() expects {bound} {n} argument{}, {given} given",
                    native.name,
                    if n == 1 { "" } else { "s" }
                )
            } else {
                let i = missing.unwrap_or(0);
                format!(
                    "{}(): Argument #{} (${}) not passed",
                    native.name,
                    i + 1,
                    native.params[i].name
                )
            };
            return Err(self.alloc_exc(b"ArgumentCountError", msg, unit, line));
        }
        let strict = frames
            .last()
            .is_some_and(|f| self.chunk(f.func_ref).strict_types);
        let mut args = Vec::with_capacity(fixed + extra.len());
        let mut slots = Vec::with_capacity(fixed + extra.len());
        let all = regs.into_iter().chain(extra.into_iter().map(Some));
        for (i, reg) in all.enumerate() {
            let param = &native.params[i.min(native.params.len() - 1)];
            let Some((reg, slot)) = reg else {
                args.push(Value::Undefined);
                slots.push(None);
                continue;
            };
            slots.push(if param.by_ref { slot } else { None });
            let raw = &frames.last().expect("calling frame").regs[reg.0 as usize];
            let val = match self.heap.deref_value(raw) {
                Value::Undefined => Value::Null,
                v => v.clone(),
            };
            let bound = match &param.hint {
                // Output parameters accept anything.
                None => Some(val.clone()),
                Some(_) if param.by_ref && matches!(val, Value::Null) => Some(Value::Null),
                // Scalar parameters of internal functions accept null (deprecated in PHP 8.1).
                Some(h) if !strict && matches!(val, Value::Null) => {
                    self.coerce_typed(&val, h, false, None, None).or(match h {
                        TypeHint::Int => Some(Value::Int(0)),
                        TypeHint::Float => Some(Value::Float(0.0)),
                        TypeHint::String => Some(Value::Bytes(Vec::new())),
                        TypeHint::Bool => Some(Value::Bool(false)),
                        _ => None,
                    })
                }
                Some(TypeHint::String) if matches!(val, Value::Object(_) | Value::Exception(_)) => {
                    // `Stringable` objects are converted by the implementation's caller.
                    None
                }
                Some(h) => self.coerce_typed(&val, h, strict, None, None),
            };
            match bound {
                Some(v) => {
                    self.heap.retain_value(&v);
                    args.push(v);
                }
                None => {
                    let hint = param.hint.as_ref().expect("only typed parameters fail");
                    let expected = if matches!(hint, TypeHint::Callable) {
                        let msg = format!(
                            "{}(): Argument #{} (${}) must be a valid callback, {}",
                            native.name,
                            i + 1,
                            param.name,
                            self.describe_bad_callback(&val)
                        );
                        self.release_all(args);
                        return Err(self.alloc_exc(b"TypeError", msg, unit, line));
                    } else {
                        type_hint_display(hint)
                    };
                    let msg = format!(
                        "{}(): Argument #{} (${}) must be of type {expected}, {} given",
                        native.name,
                        i + 1,
                        param.name,
                        given_type_name(&val, &self.heap)
                    );
                    self.release_all(args);
                    return Err(self.alloc_exc(b"TypeError", msg, unit, line));
                }
            }
        }
        Ok((args, slots))
    }

    fn describe_bad_callback(&self, val: &Value) -> String {
        match val {
            Value::Bytes(b) => format!(
                "function \"{}\" not found or invalid function name",
                String::from_utf8_lossy(b)
            ),
            Value::Array(id) if self.heap.array(*id).len() != 2 => {
                "array callback must have exactly two members".to_string()
            }
            Value::Array(_) => "class or method not found".to_string(),
            _ => "no array or string given".to_string(),
        }
    }
}

impl Call<'_, '_> {
    /// Whether argument `i` was passed.
    pub(crate) fn has(&self, i: usize) -> bool {
        !matches!(self.args.get(i), None | Some(Value::Undefined))
    }

    /// Whether argument `i` was passed and is not null.
    pub(crate) fn given(&self, i: usize) -> bool {
        !matches!(
            self.args.get(i),
            None | Some(Value::Undefined | Value::Null)
        )
    }

    pub(crate) fn int(&self, i: usize, default: i64) -> i64 {
        match self.args.get(i) {
            Some(Value::Int(n)) => *n,
            _ => default,
        }
    }

    pub(crate) fn boolean(&self, i: usize, default: bool) -> bool {
        match self.args.get(i) {
            Some(Value::Bool(b)) => *b,
            _ => default,
        }
    }

    pub(crate) fn bytes(&self, i: usize) -> &[u8] {
        match self.args.get(i) {
            Some(Value::Bytes(b)) => b,
            _ => b"",
        }
    }

    pub(crate) fn text(&self, i: usize) -> String {
        String::from_utf8_lossy(self.bytes(i)).into_owned()
    }

    /// Assign to the variable passed for by-reference parameter `i`. Takes ownership of `val`.
    pub(crate) fn assign(&mut self, vm: &mut Vm, i: usize, val: Value) {
        match self.slots.get(i).copied().flatten() {
            Some(slot) => vm.assign_var_slot(self.frames, slot, val),
            None => vm.heap.release_value(&val),
        }
    }

    /// Script output (through the output buffers).
    pub(crate) fn write(&mut self, vm: &mut Vm, bytes: &[u8]) -> Result<(), Fail> {
        vm.write_output(bytes, self.host).map_err(|err| {
            Fail::Abort(vm.fatal_here(self.frames, format!("stdout write error: {err}")))
        })
    }

    pub(crate) fn warn(&mut self, vm: &mut Vm, msg: impl AsRef<str>) {
        self.raise(vm, E_WARNING, format!("{}(): {}", self.name, msg.as_ref()));
    }

    pub(crate) fn raise(&mut self, vm: &mut Vm, level: i64, message: String) {
        let file = vm
            .units
            .get(self.unit.0)
            .and_then(|u| u.source_path.clone());
        let error = PhpError {
            level,
            message,
            file,
            line: self.line.unwrap_or(0),
        };
        vm.report_error(self.host, error);
    }

    pub(crate) fn throw(&self, vm: &mut Vm, class: &[u8], msg: impl Into<String>) -> Fail {
        Fail::Throw(vm.alloc_exc(class, msg.into(), self.unit, self.line))
    }

    /// `ValueError` for argument `i` (0-based) named `param`.
    pub(crate) fn value_error(&self, vm: &mut Vm, i: usize, param: &str, what: &str) -> Fail {
        let msg = format!("{}(): Argument #{} (${param}) {what}", self.name, i + 1);
        self.throw(vm, b"ValueError", msg)
    }

    /// Call a PHP callable with owned arguments.
    pub(crate) fn invoke(
        &mut self,
        vm: &mut Vm,
        callable: &Value,
        args: Vec<Value>,
    ) -> NativeResult {
        vm.heap.retain_value(callable);
        Ok(vm.invoke_callable_returning_value(self.frames, callable.clone(), args, self.host)?)
    }
}

/// New array value.
pub(crate) fn array_value(vm: &mut Vm, arr: PhpArray) -> Value {
    Value::Array(vm.heap.alloc_array(arr))
}

pub(crate) fn string(s: impl Into<Vec<u8>>) -> Value {
    Value::Bytes(s.into())
}
