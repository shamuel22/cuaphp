//! Table-driven built-in functions.
//!
//! Each function is declared with its PHP signature. The signature drives argument binding
//! (positional, named, by reference), arity errors, and scalar coercion, so an implementation
//! only sees values of the declared types.

// The by-reference and callback helpers serve the array functions, which are being moved here.
#![allow(dead_code)]

use std::sync::OnceLock;

use crate::bytecode::{CallSpec, Reg, TypeHint, UnitId};
use crate::heap::{ObjectId, PhpArray};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::tables::NameMap;
use crate::value::{Value, given_type_name, type_hint_display};
use crate::vm::{CallFrame, E_DEPRECATED, E_WARNING, PhpError, Vm, unit_bytes};

/// Why a built-in did not return.
pub(crate) enum Fail {
    Throw(ObjectId),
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
    /// Hidden in stack traces.
    pub(crate) sensitive: bool,
}

/// Pure 1-arg built-ins that can run directly from the `CallNamed` inline cache without
/// allocating a `Call` frame or touching stack-trace metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FastBuiltin {
    None,
    Strlen,
    Count,
    Ord,
    Chr,
    IsNull,
    IsBool,
    IsInt,
    IsFloat,
    IsString,
    IsArray,
    IsObject,
    IsScalar,
}

pub(crate) struct Native {
    pub(crate) name: &'static str,
    pub(crate) params: Vec<Param>,
    pub(crate) required: usize,
    pub(crate) fixed: usize,
    pub(crate) has_ref: bool,
    pub(crate) has_variadic: bool,
    pub(crate) inlined: bool,
    pub(crate) fast_op: FastBuiltin,
    /// `None` for functions `Vm::dispatch_builtin` implements.
    func: Option<NativeFn>,
}

impl Param {
    /// ` ($name)` after an argument number; variadic parameters have none.
    fn label(&self) -> String {
        if self.variadic {
            String::new()
        } else {
            format!(" (${})", self.name)
        }
    }
}

/// Whether a value is of a type without any conversion.
fn is_exactly(v: &Value, hint: &TypeHint) -> bool {
    match hint {
        TypeHint::Int => matches!(v, Value::Int(_)),
        TypeHint::Float => matches!(v, Value::Float(_)),
        TypeHint::String => matches!(v, Value::Bytes(_)),
        TypeHint::Bool => matches!(v, Value::Bool(_)),
        TypeHint::Array => matches!(v, Value::Array(_)),
        TypeHint::Object => matches!(v, Value::Object(_)),
        TypeHint::Callable => matches!(v, Value::Closure(_)),
        TypeHint::Null => matches!(v, Value::Null),
        TypeHint::Nullable(h) => matches!(v, Value::Null) || is_exactly(v, h),
        TypeHint::Union(parts) => parts.iter().any(|h| is_exactly(v, h)),
        _ => false,
    }
}

/// What null becomes when passed for a scalar parameter.
fn null_as(hint: &TypeHint) -> Option<Value> {
    Some(match hint {
        TypeHint::Int => Value::Int(0),
        TypeHint::Float => Value::Float(0.0),
        TypeHint::String => Value::bytes(&b""[..]),
        TypeHint::Bool => Value::Bool(false),
        TypeHint::Union(parts) => {
            let scalar = |want: &TypeHint| parts.contains(want).then(|| null_as(want)).flatten();
            return scalar(&TypeHint::String)
                .or_else(|| scalar(&TypeHint::Int))
                .or_else(|| scalar(&TypeHint::Float))
                .or_else(|| scalar(&TypeHint::Bool));
        }
        _ => return None,
    })
}

pub(crate) fn takes_text(hint: &TypeHint) -> bool {
    match hint {
        TypeHint::String => true,
        TypeHint::Nullable(h) => takes_text(h),
        TypeHint::Union(parts) => {
            parts.contains(&TypeHint::String) && !parts.contains(&TypeHint::Object)
        }
        _ => false,
    }
}

/// Whether a number passed for this type becomes an integer.
pub(crate) fn is_int(hint: &TypeHint) -> bool {
    match hint {
        TypeHint::Int => true,
        TypeHint::Nullable(h) => is_int(h),
        _ => false,
    }
}

fn takes_callback(hint: &TypeHint) -> bool {
    match hint {
        TypeHint::Callable => true,
        TypeHint::Nullable(h) => takes_callback(h),
        _ => false,
    }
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

fn parse_decl(sig: &'static str, func: Option<NativeFn>) -> Native {
    let (name, rest) = sig.split_once('(').expect("signature with parameter list");
    let list = rest.strip_suffix(')').unwrap_or(rest);
    let params = list
        .split(", ")
        .filter(|p| !p.is_empty())
        .map(|p| {
            let shown = p.strip_prefix("#[\\SensitiveParameter] ");
            let (sensitive, p) = (shown.is_some(), shown.unwrap_or(p));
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
                sensitive,
            }
        })
        .collect::<Vec<_>>();
    let required = params.iter().filter(|p| !p.optional).count();
    let fixed = params.iter().take_while(|p| !p.variadic).count();
    let has_ref = params.iter().any(|p| p.by_ref);
    let has_variadic = params.last().is_some_and(|p| p.variadic);
    let inlined = matches!(name, "call_user_func" | "call_user_func_array");
    let fast_op = match name {
        "strlen" => FastBuiltin::Strlen,
        "count" | "sizeof" => FastBuiltin::Count,
        "ord" => FastBuiltin::Ord,
        "chr" => FastBuiltin::Chr,
        "is_null" => FastBuiltin::IsNull,
        "is_bool" => FastBuiltin::IsBool,
        "is_int" | "is_integer" | "is_long" => FastBuiltin::IsInt,
        "is_float" | "is_double" => FastBuiltin::IsFloat,
        "is_string" => FastBuiltin::IsString,
        "is_array" => FastBuiltin::IsArray,
        "is_object" => FastBuiltin::IsObject,
        "is_scalar" => FastBuiltin::IsScalar,
        _ => FastBuiltin::None,
    };
    Native {
        name,
        params,
        required,
        fixed,
        has_ref,
        has_variadic,
        inlined,
        fast_op,
        func,
    }
}

fn table() -> &'static NameMap<&'static [u8], Native> {
    static TABLE: OnceLock<NameMap<&'static [u8], Native>> = OnceLock::new();
    TABLE.get_or_init(|| {
        [
            crate::date::FUNCTIONS,
            crate::dump::FUNCTIONS,
            crate::ext_array::FUNCTIONS,
            crate::ext_class::FUNCTIONS,
            crate::ext_core::FUNCTIONS,
            crate::ext_files::FUNCTIONS,
            crate::ext_filter::FUNCTIONS,
            crate::ext_hash::FUNCTIONS,
            crate::ext_zlib::FUNCTIONS,
            crate::ext_format::FUNCTIONS,
            crate::ext_fs::FUNCTIONS,
            crate::ext_math::FUNCTIONS,
            crate::ext_mbstring::FUNCTIONS,
            crate::ext_output::FUNCTIONS,
            crate::ext_pack::FUNCTIONS,
            crate::ext_password::FUNCTIONS,
            crate::ext_pcre::FUNCTIONS,
            crate::ext_runtime::FUNCTIONS,
            crate::ext_serialize::FUNCTIONS,
            crate::ext_session::FUNCTIONS,
            crate::ext_string::FUNCTIONS,
            crate::json::FUNCTIONS,
            crate::vm::throwables::FUNCTIONS,
        ]
        .into_iter()
        .flatten()
        .map(|(sig, func)| parse_decl(sig, Some(*func)))
        .chain(
            crate::stdlib::DISPATCHED_FUNCTIONS
                .iter()
                .map(|sig| parse_decl(sig, None)),
        )
        .fold(NameMap::default(), |mut all, n| {
            let twice = all.insert(n.name.as_bytes(), n);
            debug_assert!(twice.is_none(), "{} is declared twice", twice.unwrap().name);
            all
        })
    })
}

/// Native function by lowercase name.
pub(crate) fn lookup(lower: &[u8]) -> Option<&'static Native> {
    table().get(lower)
}

/// Whether argument `index` of a built-in is passed by reference; `None` if there is no such
/// function.
pub(crate) fn takes_ref(lower: &[u8], index: usize) -> Option<bool> {
    let n = lookup(lower)?;
    let param = n.params.get(index).or_else(|| n.params.last());
    Some(param.is_some_and(|p| p.by_ref && (index < n.params.len() || p.variadic)))
}

/// Order arguments by the parameters of a built-in; omitted ones become `Undefined`.
#[allow(clippy::type_complexity)]
pub(crate) fn place_named_args(
    name: &[u8],
    args: Vec<(Option<Vec<u8>>, Value)>,
) -> Result<Vec<Value>, (String, Vec<Value>)> {
    let native = lookup(&name.to_ascii_lowercase());
    let mut out: Vec<Value> = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    while let Some((name, v)) = args.next() {
        let (Some(name), Some(native)) = (name, native) else {
            out.push(v);
            continue;
        };
        match native.params.iter().position(|p| p.name.as_bytes() == name) {
            Some(i) if out.get(i).is_some_and(|v| !matches!(v, Value::Undefined)) => {
                let msg = format!(
                    "Named parameter ${} overwrites previous argument",
                    String::from_utf8_lossy(&name)
                );
                out.push(v);
                out.extend(args.map(|(_, v)| v));
                return Err((msg, out));
            }
            Some(i) => {
                if out.len() <= i {
                    out.resize(i + 1, Value::Undefined);
                }
                out[i] = v;
            }
            None => {
                let msg = format!(
                    "Unknown named parameter ${}",
                    String::from_utf8_lossy(&name)
                );
                out.push(v);
                out.extend(args.map(|(_, v)| v));
                return Err((msg, out));
            }
        }
    }
    Ok(out)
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
        if self.fits(native, spec, frames) {
            if let Some(func) = native.func {
                if !native.has_ref {
                    let mut args = self.take_reg_vec(0);
                    let target_len = native.fixed.max(spec.args.len());
                    args.reserve(target_len);
                    for a in &spec.args {
                        // Keep caller temps alive while the built-in runs so exception stack traces
                        // see its arguments; `op_call_named` drops arg temps after return.
                        args.push(self.read_deref(frames, a.reg));
                    }
                    while args.len() < native.fixed {
                        args.push(Value::Undefined);
                    }
                    let mut call = Call {
                        name: native.name,
                        args,
                        slots: Vec::new(),
                        frames,
                        host,
                        unit,
                        line,
                    };
                    let result = func(self, &mut call);
                    let args = std::mem::take(&mut call.args);
                    self.recycle_reg_vec(args);
                    return match result {
                        Ok(v) => Ok(BuiltinOutcome::Value(v)),
                        Err(Fail::Throw(exc)) => Ok(BuiltinOutcome::Throw(exc)),
                        Err(Fail::Abort(diag)) => Err(diag),
                    };
                }
            } else {
                let name = native.name.as_bytes();
                return self.dispatch_builtin(name, spec, frames, host, unit, line);
            }
        }
        let (mut args, slots) = match self.bind_native_args(native, spec, frames, host, unit, line)
        {
            Ok(bound) => bound,
            Err(Fail::Throw(exc)) => return Ok(BuiltinOutcome::Throw(exc)),
            Err(Fail::Abort(diag)) => return Err(diag),
        };
        let Some(func) = native.func else {
            while matches!(args.last(), Some(Value::Undefined)) {
                args.pop();
            }
            for (arg, slot) in args.iter_mut().zip(&slots) {
                if let Some(slot) = slot {
                    let cell = self.ensure_var_ref(frames, *slot);
                    self.heap.retain_ref(cell);
                    self.heap.release_value(arg);
                    *arg = Value::Ref(cell);
                }
            }
            return self.with_staged_args(frames, args, |vm, frames, spec| {
                vm.dispatch_builtin(native.name.as_bytes(), spec, frames, host, unit, line)
            });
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
        let result = func(self, &mut call);
        let args = std::mem::take(&mut call.args);
        self.recycle_reg_vec(args);
        match result {
            Ok(v) => Ok(BuiltinOutcome::Value(v)),
            Err(Fail::Throw(exc)) => Ok(BuiltinOutcome::Throw(exc)),
            Err(Fail::Abort(diag)) => Err(diag),
        }
    }

    /// Whether a call passes arguments of the declared types by position.
    #[inline]
    fn fits(&self, native: &Native, spec: &CallSpec, frames: &[CallFrame]) -> bool {
        let Some(frame) = frames.last() else {
            return false;
        };
        if frame.is_scratch
            || spec.args.len() < native.required
            || (!native.has_variadic && spec.args.len() > native.fixed)
        {
            return false;
        }
        spec.args.iter().enumerate().all(|(i, a)| {
            let param = match native.params.get(i) {
                Some(p) => p,
                None => match native.params.last() {
                    Some(p) if p.variadic => p,
                    _ => return false,
                },
            };
            let v = self.heap.deref_value(&frame.regs[a.reg.0 as usize]);
            a.name.is_none()
                && !a.unpack
                && !matches!(v, Value::Undefined)
                && param.hint.as_ref().is_none_or(|h| is_exactly(v, h))
        })
    }

    #[allow(clippy::type_complexity)]
    fn bind_native_args(
        &mut self,
        native: &'static Native,
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit: UnitId,
        line: Option<u32>,
    ) -> Result<(Vec<Value>, Vec<Option<Reg>>), Fail> {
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
                            return Err(Fail::Throw(self.alloc_exc(b"Error", msg, unit, line)));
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
        // Arguments staged by position have gaps where named ones skipped a parameter.
        if let Some(staged) = frames.last().filter(|f| f.is_scratch) {
            for reg in &mut regs {
                *reg = reg.filter(|(r, _)| !matches!(staged.regs[r.0 as usize], Value::Undefined));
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
            return Err(Fail::Throw(self.alloc_exc(
                b"ArgumentCountError",
                msg,
                unit,
                line,
            )));
        }
        let strict = frames
            .last()
            // `strict_types` is about calls written in the file, not those the engine makes.
            .is_some_and(|f| !f.is_scratch && self.chunk(f.func_ref).strict_types);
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
            let copy_bytes = {
                let raw = &frames.last().expect("calling frame").regs[reg.0 as usize];
                self.value_copy_bytes(raw)
            };
            if copy_bytes >= 4096 {
                let check = if args.is_empty() {
                    self.reserve_operand_copy(frames, copy_bytes)
                } else {
                    self.reserve_memory(frames, copy_bytes)
                };
                if let Err(diag) = check {
                    self.release_all(args);
                    return Err(Fail::Abort(diag));
                }
            }
            let raw = &frames.last().expect("calling frame").regs[reg.0 as usize];
            let val = match self.heap.deref_value(raw) {
                Value::Undefined => Value::Null,
                v => v.clone(),
            };
            if param.hint.as_ref().is_none_or(|h| is_exactly(&val, h)) {
                self.heap.retain_value(&val);
                args.push(val);
                continue;
            }
            let bound = match &param.hint {
                None => unreachable!("handled above"),
                Some(h) if takes_callback(h) => {
                    let absent = matches!(val, Value::Null) && matches!(h, TypeHint::Nullable(_));
                    let usable = absent || self.is_callable_from(frames, &val, host)?;
                    usable.then(|| val.clone())
                }
                // Scalar parameters of internal functions accept null (deprecated in PHP 8.1).
                Some(h) if !strict && matches!(val, Value::Null) => {
                    let kept = self.coerce_typed(&val, h, false, None, None);
                    if kept.is_none()
                        && let Some(v) = null_as(h)
                    {
                        let msg = format!(
                            "{}(): Passing null to parameter #{}{} of type {} is deprecated",
                            native.name,
                            i + 1,
                            param.label(),
                            type_hint_display(h)
                        );
                        self.notice(frames, host, E_DEPRECATED, msg);
                        Some(v)
                    } else {
                        kept
                    }
                }
                Some(h) if takes_text(h) && self.is_stringable(&val) && !strict => {
                    self.heap.retain_value(&val);
                    match self.stringify(frames, val.clone(), host) {
                        Ok(text) => {
                            args.push(Value::bytes(text));
                            continue;
                        }
                        Err(diag) => {
                            self.release_all(args);
                            return Err(Fail::Abort(diag));
                        }
                    }
                }
                Some(h) => {
                    let out = self.coerce_typed(&val, h, strict, None, None);
                    if let Some(Value::Int(_)) = out
                        && !matches!(val, Value::Int(_))
                    {
                        self.warn_lossy_int(frames, host, &val);
                    }
                    out
                }
            };
            match bound {
                Some(v) => {
                    self.heap.retain_value(&v);
                    args.push(v);
                }
                None => {
                    let hint = param.hint.as_ref().expect("only typed parameters fail");
                    let expected = if takes_callback(hint) {
                        let or_null = match hint {
                            TypeHint::Nullable(_) => " or null",
                            _ => "",
                        };
                        let msg = format!(
                            "{}(): Argument #{}{} must be a valid callback{or_null}, {}",
                            native.name,
                            i + 1,
                            param.label(),
                            self.describe_bad_callback(frames, &val)
                        );
                        self.release_all(args);
                        return Err(Fail::Throw(self.alloc_exc(b"TypeError", msg, unit, line)));
                    } else {
                        type_hint_display(hint)
                    };
                    let msg = format!(
                        "{}(): Argument #{}{} must be of type {expected}, {} given",
                        native.name,
                        i + 1,
                        param.label(),
                        given_type_name(&val, &self.heap)
                    );
                    self.release_all(args);
                    return Err(Fail::Throw(self.alloc_exc(b"TypeError", msg, unit, line)));
                }
            }
        }
        Ok((args, slots))
    }

    pub(crate) fn describe_bad_callback(&self, frames: &[CallFrame], val: &Value) -> String {
        let shown = String::from_utf8_lossy;
        let (class, object, method) = match val {
            Value::Bytes(b) => match b.windows(2).position(|w| w == b"::") {
                Some(at) => (b[..at].to_vec(), false, b[at + 2..].to_vec()),
                None => {
                    return format!(
                        "function \"{}\" not found or invalid function name",
                        shown(b)
                    );
                }
            },
            Value::Array(id) => {
                let arr = self.heap.array(*id);
                let part = |i| {
                    arr.get(&crate::heap::ArrayKey::Int(i))
                        .map(|v| self.heap.deref_value(v))
                };
                let (Some(first), Some(second), 2) = (part(0), part(1), arr.len()) else {
                    return "array callback must have exactly two members".to_string();
                };
                let (class, object) = match first {
                    Value::Bytes(b) => (b.to_vec(), false),
                    Value::Object(oid) => (self.heap.object(*oid).class_name.to_vec(), true),
                    _ => {
                        return "first array member is not a valid class name or object"
                            .to_string();
                    }
                };
                let Value::Bytes(method) = second else {
                    return "second array member is not a valid method".to_string();
                };
                (class, object, method.to_vec())
            }
            _ => return "no array or string given".to_string(),
        };
        let Some(def) = self.class_def(&class) else {
            return format!("class \"{}\" not found", shown(&class));
        };
        let name = shown(&def.name).into_owned();
        let Some(m) = def.methods.get(&method.to_ascii_lowercase()) else {
            return format!("class {name} does not have a method \"{}\"", shown(&method));
        };
        let full = format!("{name}::{}()", shown(&m.name));
        if !self.can_access(frames, &m.owner_class, m.visibility) {
            let vis = format!("{:?}", m.visibility).to_ascii_lowercase();
            return format!("cannot access {vis} method {full}");
        }
        if m.is_abstract {
            return format!("cannot call abstract method {full}");
        }
        if !object && !m.is_static {
            return format!("non-static method {full} cannot be called statically");
        }
        "class or method not found".to_string()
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

    /// Array of a by-reference argument, taken out of `args` and separated from its copies.
    pub(crate) fn own_array(
        &mut self,
        vm: &mut Vm,
        i: usize,
    ) -> Result<crate::heap::ArrayId, Fail> {
        let arg = std::mem::replace(&mut self.args[i], Value::Null);
        match self.slots.get(i).copied().flatten() {
            Some(slot) => {
                vm.heap.release_value(&arg);
                vm.separate_var_array_clean(self.frames, slot)
                    .map_err(Fail::Abort)
            }
            None => {
                let Value::Array(id) = arg else {
                    unreachable!("declared as array")
                };
                if vm.heap.array_refcount(id) > 1 {
                    let bytes = vm.array_copy_bytes(id);
                    if let Err(diag) = vm.reserve_memory(self.frames, bytes) {
                        vm.heap.release_array(id);
                        return Err(Fail::Abort(diag));
                    }
                }
                let id = vm.heap.separate_array(id);
                self.args[i] = Value::Array(id);
                Ok(id)
            }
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
        // Code of a built-in class reports where it was called from.
        let (unit, line) = if vm.is_internal(self.unit) {
            vm.current_site(self.frames)
        } else {
            (self.unit, self.line)
        };
        let file = vm.units.get(unit.0).and_then(|u| u.source_path.clone());
        let error = PhpError {
            level,
            message,
            file,
            line: line.unwrap_or(0),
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

    /// Call another built-in with the first argument of this one.
    pub(crate) fn invoke_held(&mut self, vm: &mut Vm, name: &str) -> NativeResult {
        vm.heap.retain_value(&self.args[0]);
        let arg = self.args[0].clone();
        self.invoke(vm, &string(name), vec![arg])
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

/// Arrays inside arrays that a recursive built-in follows. Beyond it, it throws [`TOO_NESTED`]
/// instead of exhausting the native stack.
pub(crate) const MAX_NESTING: usize = 10_000;
pub(crate) const TOO_NESTED: &str = "Maximum call stack size reached. Infinite recursion?";

pub(crate) fn string(s: impl Into<Vec<u8>>) -> Value {
    Value::bytes(s.into())
}
