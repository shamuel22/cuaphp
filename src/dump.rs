//! `var_dump()`, `print_r()` and `var_export()`.
//!
//! Values can refer to themselves, so every formatter tracks the containers it is inside of and
//! prints PHP's recursion marker instead of descending again. Output can still be exponential in
//! the size of the value (shared substructures print once per path), so the memory budget is
//! checked as the text grows.

use crate::bytecode::{ClassKind, Visibility};
use crate::heap::{ArrayKey, ObjectId, PhpArray, normalize_class_name};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::{Value, format_php_float_repr, type_hint_display};
use crate::vm::{E_WARNING, Vm};
use std::collections::HashMap;

/// Nested containers printed before giving up; far beyond real data, well within the PHP stack.
const MAX_DUMP_DEPTH: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DumpStyle {
    VarDump,
    PrintR,
    VarExport,
}

enum Stop {
    Memory(usize),
    Depth,
}

/// One property as the dumpers see it.
struct PropView {
    name: Vec<u8>,
    /// `None` for dynamic and synthetic properties, printed as public.
    owner: Option<(Visibility, Vec<u8>)>,
    value: PropValue,
}

enum PropValue {
    Set(Value),
    Uninitialized(String),
    /// Synthetic list of `name => text`, e.g. the parameters of a closure.
    List(Vec<(Vec<u8>, PropValue)>),
}

struct Dumper<'a> {
    vm: &'a Vm,
    /// Results of `__debugInfo()`, collected before printing.
    debug_info: HashMap<ObjectId, Value>,
    out: Vec<u8>,
    stack: Vec<Value>,
    circular: bool,
}

impl Dumper<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Stop> {
        // `Vec` doubles when it grows; ask before it does.
        let spare = self.out.capacity() - self.out.len();
        if bytes.len() > spare {
            let grow = self.out.capacity().max(bytes.len());
            if grow >= 4096 && self.vm.meter.would_exceed_memory(grow) {
                return Err(Stop::Memory(grow));
            }
        }
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn text(&mut self, s: impl AsRef<str>) -> Result<(), Stop> {
        self.put(s.as_ref().as_bytes())
    }

    fn pad(&mut self, n: usize) -> Result<(), Stop> {
        const SPACES: [u8; 64] = [b' '; 64];
        let mut left = n;
        while left > 0 {
            let k = left.min(SPACES.len());
            self.put(&SPACES[..k])?;
            left -= k;
        }
        Ok(())
    }

    /// Enter a container; `false` if it is already being printed.
    fn enter(&mut self, val: &Value) -> Result<bool, Stop> {
        if self.stack.contains(val) {
            return Ok(false);
        }
        if self.stack.len() >= MAX_DUMP_DEPTH {
            return Err(Stop::Depth);
        }
        self.stack.push(val.clone());
        Ok(true)
    }

    fn class_name(&self, val: &Value) -> Vec<u8> {
        crate::value::given_type_name(val, &self.vm.heap).into_bytes()
    }

    /// `Enum::Case` if the value is an enum case.
    fn enum_case(&self, val: &Value) -> Option<(Vec<u8>, Vec<u8>)> {
        let Value::Object(oid) = val else {
            return None;
        };
        let obj = self.vm.heap.object(*oid);
        let cdef = self
            .vm
            .classes
            .get(&normalize_class_name(&obj.class_name))?;
        if cdef.kind != ClassKind::Enum {
            return None;
        }
        let name = obj.props.get(b"name".as_slice())?;
        Some((obj.class_name.clone(), name.to_echo_bytes(&self.vm.heap)))
    }

    fn props(&self, val: &Value) -> Vec<PropView> {
        let heap = &self.vm.heap;
        let plain = |name: &[u8], value: PropValue| PropView {
            name: name.to_vec(),
            owner: None,
            value,
        };
        let set = |name: &[u8], v: Value| plain(name, PropValue::Set(v));
        match val {
            Value::Object(oid) => {
                if let Some(Value::Array(id)) = self.debug_info.get(oid) {
                    return heap
                        .array(*id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .map(|(k, v)| set(&key_bytes(k), v.clone()))
                        .collect();
                }
                let obj = heap.object(*oid);
                let cdef = self.vm.classes.get(&normalize_class_name(&obj.class_name));
                let mut out = Vec::with_capacity(obj.prop_order.len());
                for name in &obj.prop_order {
                    let Some(v) = obj.props.get(name) else {
                        continue;
                    };
                    let def = cdef.and_then(|c| {
                        c.properties
                            .iter()
                            .find(|p| p.name == *name && !p.is_static)
                    });
                    let value = match (v, def) {
                        (Value::Undefined, Some(d)) => match &d.type_hint {
                            Some(h) => PropValue::Uninitialized(type_hint_display(h)),
                            None => continue,
                        },
                        (Value::Undefined, None) => continue,
                        (v, _) => PropValue::Set(v.clone()),
                    };
                    if def.is_none() && name == b"__items" {
                        out.push(PropView {
                            name: b"storage".to_vec(),
                            owner: Some((Visibility::Private, obj.class_name.clone())),
                            value,
                        });
                        continue;
                    }
                    out.push(PropView {
                        name: name.clone(),
                        owner: def.map(|d| (d.visibility, d.owner_class.clone())),
                        value,
                    });
                }
                out
            }
            Value::Exception(eid) => {
                let e = heap.exception(*eid);
                let root = if crate::heap::exception_matches_catch(&e.class_name, b"Error") {
                    b"Error".to_vec()
                } else {
                    b"Exception".to_vec()
                };
                let with = |name: &[u8], vis, v| PropView {
                    name: name.to_vec(),
                    owner: Some((vis, root.clone())),
                    value: PropValue::Set(v),
                };
                let code = std::str::from_utf8(&e.code)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .map_or_else(|| Value::Bytes(e.code.clone()), Value::Int);
                let file = e.file.as_ref().map(|p| p.display().to_string());
                let mut out = vec![
                    with(
                        b"message",
                        Visibility::Protected,
                        Value::Bytes(e.message.clone()),
                    ),
                    with(b"string", Visibility::Private, Value::Bytes(Vec::new())),
                    with(b"code", Visibility::Protected, code),
                    with(
                        b"file",
                        Visibility::Protected,
                        string(file.unwrap_or_default()),
                    ),
                    with(
                        b"line",
                        Visibility::Protected,
                        Value::Int(i64::from(e.line)),
                    ),
                ];
                out.push(PropView {
                    name: b"trace".to_vec(),
                    owner: Some((Visibility::Private, root.clone())),
                    value: PropValue::List(Vec::new()),
                });
                let previous = e.previous.as_deref().cloned().unwrap_or(Value::Null);
                out.push(with(b"previous", Visibility::Private, previous));
                out
            }
            Value::Closure(cid) => {
                let c = heap.closure(*cid);
                let chunk = self.vm.chunk(c.func_ref);
                let mut out = vec![set(b"name", Value::Bytes(chunk.name.clone()))];
                if let Some(path) = &self.vm.units[c.func_ref.unit.0].source_path {
                    out.push(set(b"file", string(path.display().to_string())));
                }
                out.push(set(b"line", Value::Int(i64::from(chunk.line))));
                let captured: Vec<_> = chunk
                    .captures
                    .iter()
                    .zip(&c.captures)
                    .map(|(spec, v)| {
                        let name = chunk
                            .var_slots
                            .iter()
                            .find(|(_, r)| *r == spec.slot)
                            .map(|(n, _)| n.clone())
                            .unwrap_or_default();
                        (name, PropValue::Set(v.clone()))
                    })
                    .collect();
                if !captured.is_empty() {
                    out.push(plain(b"static", PropValue::List(captured)));
                }
                if let Some(oid) = c.bound_this {
                    out.push(set(b"this", Value::Object(oid)));
                }
                let params: Vec<_> = chunk
                    .params
                    .iter()
                    .map(|p| {
                        let mut name = if p.by_ref {
                            b"&$".to_vec()
                        } else {
                            b"$".to_vec()
                        };
                        name.extend_from_slice(&p.name);
                        let kind = if p.default_const.is_some() || p.variadic {
                            "<optional>"
                        } else {
                            "<required>"
                        };
                        (name, PropValue::Set(string(kind)))
                    })
                    .collect();
                if !params.is_empty() {
                    out.push(plain(b"parameter", PropValue::List(params)));
                }
                out
            }
            Value::Generator(gid) => {
                let func = heap.generator(*gid).func_ref;
                vec![set(
                    b"function",
                    Value::Bytes(self.vm.chunk(func).name.clone()),
                )]
            }
            Value::WeakRef(wid) => {
                let target = heap.weak_ref_get(*wid).map_or(Value::Null, Value::Object);
                vec![set(b"object", target)]
            }
            _ => Vec::new(),
        }
    }

    // --- var_dump ---

    fn var_dump(&mut self, val: &Value, indent: usize) -> Result<(), Stop> {
        let (val, amp) = match val {
            Value::Ref(id) => (
                self.vm.heap.ref_val(*id).clone(),
                if self.vm.heap.ref_refcount(*id) > 1 {
                    "&"
                } else {
                    ""
                },
            ),
            v => (v.clone(), ""),
        };
        self.pad(indent)?;
        match &val {
            Value::Undefined | Value::Null => self.text(format!("{amp}NULL\n")),
            Value::Bool(b) => self.text(format!("{amp}bool({b})\n")),
            Value::Int(n) => self.text(format!("{amp}int({n})\n")),
            Value::Float(f) => self.text(format!("{amp}float({})\n", format_php_float_repr(*f))),
            Value::Bytes(b) => {
                self.text(format!("{amp}string({}) \"", b.len()))?;
                self.put(b)?;
                self.put(b"\"\n")
            }
            Value::Resource(n) => {
                let kind = self.vm.resource_kind(*n);
                self.text(format!("{amp}resource({n}) of type ({kind})\n"))
            }
            Value::Array(id) => {
                if !self.enter(&val)? {
                    return self.put(b"*RECURSION*\n");
                }
                let vm = self.vm;
                let arr = vm.heap.array(*id);
                self.text(format!("{amp}array({}) {{\n", arr.len()))?;
                for (k, v) in arr.raw_entries().iter().flatten() {
                    self.pad(indent + 2)?;
                    match k {
                        ArrayKey::Int(n) => self.text(format!("[{n}]=>\n"))?,
                        ArrayKey::Bytes(b) => {
                            self.put(b"[\"")?;
                            self.put(b)?;
                            self.put(b"\"]=>\n")?;
                        }
                    }
                    self.var_dump(v, indent + 2)?;
                }
                self.stack.pop();
                self.pad(indent)?;
                self.put(b"}\n")
            }
            _ => {
                if let Some((class, case)) = self.enum_case(&val) {
                    self.put(amp.as_bytes())?;
                    self.put(b"enum(")?;
                    self.put(&class)?;
                    self.put(b"::")?;
                    self.put(&case)?;
                    return self.put(b")\n");
                }
                if !self.enter(&val)? {
                    return self.put(b"*RECURSION*\n");
                }
                let props = self.props(&val);
                let live = props
                    .iter()
                    .filter(|p| !matches!(p.value, PropValue::Uninitialized(_)))
                    .count();
                self.put(amp.as_bytes())?;
                self.put(b"object(")?;
                self.put(&self.class_name(&val))?;
                let handle = self.vm.heap.object_handle(&val);
                self.text(format!(")#{handle} ({live}) {{\n"))?;
                for p in &props {
                    self.pad(indent + 2)?;
                    self.put(b"[\"")?;
                    self.put(&p.name)?;
                    match &p.owner {
                        Some((Visibility::Private, owner)) => {
                            self.put(b"\":\"")?;
                            self.put(owner)?;
                            self.put(b"\":private]=>\n")?;
                        }
                        Some((Visibility::Protected, _)) => self.put(b"\":protected]=>\n")?,
                        _ => self.put(b"\"]=>\n")?,
                    }
                    self.var_dump_prop(&p.value, indent + 2)?;
                }
                self.stack.pop();
                self.pad(indent)?;
                self.put(b"}\n")
            }
        }
    }

    fn var_dump_prop(&mut self, value: &PropValue, indent: usize) -> Result<(), Stop> {
        match value {
            PropValue::Set(v) => self.var_dump(v, indent),
            PropValue::Uninitialized(ty) => {
                self.pad(indent)?;
                self.text(format!("uninitialized({ty})\n"))
            }
            PropValue::List(items) => {
                self.pad(indent)?;
                self.text(format!("array({}) {{\n", items.len()))?;
                for (name, v) in items {
                    self.pad(indent + 2)?;
                    self.put(b"[\"")?;
                    self.put(name)?;
                    self.put(b"\"]=>\n")?;
                    self.var_dump_prop(v, indent + 2)?;
                }
                self.pad(indent)?;
                self.put(b"}\n")
            }
        }
    }

    // --- print_r ---

    fn print_r(&mut self, val: &Value, indent: usize) -> Result<(), Stop> {
        let val = self.vm.heap.deref_value(val).clone();
        match &val {
            Value::Array(id) => {
                self.put(b"Array\n")?;
                if !self.enter(&val)? {
                    return self.put(b" *RECURSION*");
                }
                self.pad(indent)?;
                self.put(b"(\n")?;
                let vm = self.vm;
                for (k, v) in vm.heap.array(*id).raw_entries().iter().flatten() {
                    self.pad(indent + 4)?;
                    self.put(b"[")?;
                    self.put(&key_bytes(k))?;
                    self.put(b"] => ")?;
                    self.print_r(v, indent + 8)?;
                    self.put(b"\n")?;
                }
                self.stack.pop();
                self.pad(indent)?;
                self.put(b")\n")
            }
            v if v.is_heap_handle() => {
                self.put(&self.class_name(v))?;
                let backing = self.enum_case(v).map(|(class, _)| {
                    self.vm.classes[&normalize_class_name(&class)]
                        .enum_backing
                        .as_ref()
                        .map_or(String::new(), |h| format!(":{}", type_hint_display(h)))
                });
                match backing {
                    Some(ty) => self.text(format!(" Enum{ty}\n"))?,
                    None => self.put(b" Object\n")?,
                }
                if !self.enter(v)? {
                    return self.put(b" *RECURSION*");
                }
                let mut props = self.props(v);
                props.retain(|p| !matches!(p.value, PropValue::Uninitialized(_)));
                self.pad(indent)?;
                self.put(b"(\n")?;
                for p in &props {
                    self.pad(indent + 4)?;
                    self.put(b"[")?;
                    self.put(&p.name)?;
                    match &p.owner {
                        // Enum properties are readonly publics.
                        Some((Visibility::Private, owner)) => {
                            self.put(b":")?;
                            self.put(owner)?;
                            self.put(b":private")?;
                        }
                        Some((Visibility::Protected, _)) => self.put(b":protected")?,
                        _ => {}
                    }
                    self.put(b"] => ")?;
                    self.print_r_prop(&p.value, indent + 8)?;
                    self.put(b"\n")?;
                }
                self.stack.pop();
                self.pad(indent)?;
                self.put(b")\n")
            }
            v => {
                let bytes = v.to_echo_bytes(&self.vm.heap);
                self.put(&bytes)
            }
        }
    }

    fn print_r_prop(&mut self, value: &PropValue, indent: usize) -> Result<(), Stop> {
        match value {
            PropValue::Set(v) => self.print_r(v, indent),
            PropValue::Uninitialized(_) => Ok(()),
            PropValue::List(items) => {
                self.put(b"Array\n")?;
                self.pad(indent)?;
                self.put(b"(\n")?;
                for (name, v) in items {
                    self.pad(indent + 4)?;
                    self.put(b"[")?;
                    self.put(name)?;
                    self.put(b"] => ")?;
                    self.print_r_prop(v, indent + 8)?;
                    self.put(b"\n")?;
                }
                self.pad(indent)?;
                self.put(b")\n")
            }
        }
    }

    // --- var_export ---

    fn var_export(&mut self, val: &Value, level: usize) -> Result<(), Stop> {
        let val = self.vm.heap.deref_value(val).clone();
        match &val {
            Value::Undefined | Value::Null | Value::Resource(_) => self.put(b"NULL"),
            Value::Bool(b) => self.text(b.to_string()),
            Value::Int(i64::MIN) => self.put(b"-9223372036854775807-1"),
            Value::Int(n) => self.text(n.to_string()),
            Value::Float(f) => self.text(export_float(*f)),
            Value::Bytes(b) => self.put(&export_string(b)),
            Value::Array(id) => {
                if !self.enter(&val)? {
                    self.circular = true;
                    return self.put(b"NULL");
                }
                if level > 1 {
                    self.put(b"\n")?;
                    self.pad(level - 1)?;
                }
                self.put(b"array (\n")?;
                let vm = self.vm;
                for (k, v) in vm.heap.array(*id).raw_entries().iter().flatten() {
                    self.pad(level + 1)?;
                    match k {
                        ArrayKey::Int(n) => self.text(n.to_string())?,
                        ArrayKey::Bytes(b) => self.put(&export_string(b))?,
                    }
                    self.put(b" => ")?;
                    self.var_export(v, level + 2)?;
                    self.put(b",\n")?;
                }
                self.stack.pop();
                if level > 1 {
                    self.pad(level - 1)?;
                }
                self.put(b")")
            }
            v => {
                if !self.enter(v)? {
                    self.circular = true;
                    return self.put(b"NULL");
                }
                if level > 1 {
                    self.put(b"\n")?;
                    self.pad(level - 1)?;
                }
                if let Some((class, case)) = self.enum_case(v) {
                    self.stack.pop();
                    self.put(b"\\")?;
                    self.put(&class)?;
                    self.put(b"::")?;
                    return self.put(&case);
                }
                let class = self.class_name(v);
                let std_class = class.eq_ignore_ascii_case(b"stdClass");
                if std_class {
                    self.put(b"(object) array(\n")?;
                } else {
                    self.put(b"\\")?;
                    self.put(&class)?;
                    self.put(b"::__set_state(array(\n")?;
                }
                let props = match v {
                    Value::Object(_) | Value::Exception(_) => self.props(v),
                    _ => Vec::new(),
                };
                for p in &props {
                    if matches!(p.value, PropValue::Uninitialized(_)) {
                        continue;
                    }
                    self.pad(level + 2)?;
                    self.put(&export_string(&p.name))?;
                    self.put(b" => ")?;
                    match &p.value {
                        PropValue::Set(v) => self.var_export(v, level + 2)?,
                        _ => {
                            self.put(b"\n")?;
                            self.pad(level + 1)?;
                            self.put(b"array (\n")?;
                            self.pad(level + 1)?;
                            self.put(b")")?;
                        }
                    }
                    self.put(b",\n")?;
                }
                self.stack.pop();
                if level > 1 {
                    self.pad(level - 1)?;
                }
                self.put(if std_class { b")" } else { b"))" })
            }
        }
    }
}

fn key_bytes(k: &ArrayKey) -> Vec<u8> {
    match k {
        ArrayKey::Int(n) => n.to_string().into_bytes(),
        ArrayKey::Bytes(b) => b.clone(),
    }
}

/// `var_export()` of a float always reads back as a float.
pub(crate) fn export_float(f: f64) -> String {
    let mut s = format_php_float_repr(f);
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        s.push_str(".0");
    }
    s
}

/// Single-quoted PHP string literal; NUL bytes need a double-quoted piece.
pub(crate) fn export_string(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + 2);
    out.push(b'\'');
    for &c in b {
        match c {
            b'\'' | b'\\' => out.extend_from_slice(&[b'\\', c]),
            0 => out.extend_from_slice(b"' . \"\\0\" . '"),
            _ => out.push(c),
        }
    }
    out.push(b'\'');
    out
}

/// Render `val`; the second value tells whether `var_export()` met a circular reference.
pub(crate) fn render(
    vm: &mut Vm,
    call: &mut Call<'_, '_>,
    val: &Value,
    style: DumpStyle,
) -> Result<(Vec<u8>, bool), Fail> {
    let debug_info = if style == DumpStyle::VarExport {
        HashMap::new()
    } else {
        collect_debug_info(vm, call, val)?
    };
    let mut d = Dumper {
        vm,
        debug_info,
        out: Vec::new(),
        stack: Vec::new(),
        circular: false,
    };
    let done = match style {
        DumpStyle::VarDump => d.var_dump(val, 0),
        DumpStyle::PrintR => d.print_r(val, 0),
        DumpStyle::VarExport => d.var_export(val, 1),
    };
    let Dumper {
        out,
        circular,
        debug_info,
        ..
    } = d;
    vm.release_all(debug_info.into_values());
    match done {
        Ok(()) => Ok((out, circular)),
        Err(Stop::Memory(bytes)) => Err(Fail::Abort(vm.limit_error(
            call.frames,
            crate::budget::LimitKind::Memory,
            bytes,
        ))),
        Err(Stop::Depth) => Err(call.throw(vm, b"Error", "Maximum nesting level reached")),
    }
}

/// Call `__debugInfo()` on every object reachable from `val` that has one.
fn collect_debug_info(
    vm: &mut Vm,
    call: &mut Call<'_, '_>,
    val: &Value,
) -> Result<HashMap<ObjectId, Value>, Fail> {
    const METHOD: &[u8] = b"__debuginfo";
    let mut found = HashMap::new();
    if !vm.classes.values().any(|c| c.methods.contains_key(METHOD)) {
        return Ok(found);
    }
    let mut seen = std::collections::HashSet::new();
    let mut work = vec![val.clone()];
    while let Some(v) = work.pop() {
        match vm.heap.deref_value(&v).clone() {
            Value::Array(id) if seen.insert((0, id.index)) => {
                let items = vm.heap.array(id).raw_entries().iter().flatten();
                work.extend(items.map(|(_, v)| v.clone()).filter(Value::is_heap_handle));
            }
            Value::Object(oid) if seen.insert((1, oid.index)) => {
                let class = vm.heap.object(oid).class_name.clone();
                if let Some(m) = vm.find_method(&normalize_class_name(&class), METHOD) {
                    let info = vm.invoke_method_returning_value(
                        call.frames,
                        m,
                        Some(oid),
                        class,
                        Vec::new(),
                        call.host,
                    );
                    let info = match info {
                        Ok(v) => v,
                        Err(d) => {
                            vm.release_all(found.into_values());
                            return Err(d.into());
                        }
                    };
                    match info {
                        Value::Array(_) => work.push(info.clone()),
                        Value::Null => {}
                        _ => {
                            vm.heap.release_value(&info);
                            vm.release_all(found.into_values());
                            let msg = "__debuginfo() must return an array".to_string();
                            return Err(Fail::Abort(vm.fatal_here(call.frames, msg)));
                        }
                    }
                    let info = match info {
                        Value::Null => array_value(vm, PhpArray::new()),
                        v => v,
                    };
                    found.insert(oid, info);
                } else {
                    let props = vm.heap.object(oid).props.values();
                    work.extend(props.filter(|v| v.is_heap_handle()).cloned());
                }
            }
            _ => {}
        }
    }
    Ok(found)
}

fn var_dump(vm: &mut Vm, call: &mut Call<'_, '_>) -> NativeResult {
    for i in 0..call.args.len() {
        let val = call.args[i].clone();
        let (bytes, _) = render(vm, call, &val, DumpStyle::VarDump)?;
        call.write(vm, &bytes)?;
    }
    Ok(Value::Null)
}

fn print_r(vm: &mut Vm, call: &mut Call<'_, '_>) -> NativeResult {
    let val = call.args[0].clone();
    let (bytes, _) = render(vm, call, &val, DumpStyle::PrintR)?;
    if call.boolean(1, false) {
        return Ok(Value::Bytes(bytes));
    }
    call.write(vm, &bytes)?;
    Ok(Value::Bool(true))
}

fn var_export(vm: &mut Vm, call: &mut Call<'_, '_>) -> NativeResult {
    let val = call.args[0].clone();
    let (bytes, circular) = render(vm, call, &val, DumpStyle::VarExport)?;
    if circular {
        call.raise(
            vm,
            E_WARNING,
            "var_export does not handle circular references".to_string(),
        );
    }
    if call.boolean(1, false) {
        return Ok(Value::Bytes(bytes));
    }
    call.write(vm, &bytes)?;
    Ok(Value::Null)
}

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("var_dump(mixed $value, mixed ...$values)", var_dump),
    ("print_r(mixed $value, bool $return = false)", print_r),
    ("var_export(mixed $value, bool $return = false)", var_export),
];
