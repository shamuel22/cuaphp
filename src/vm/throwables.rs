//! Throwables, the location they were created at, and stack traces.

use std::borrow::Cow;
use std::path::PathBuf;

use super::{Callee, Vm};
use crate::bytecode::{CallSpec, ClassKind, FnName, IncludeKind, Instruction, NameRef, UnitId};
use crate::heap::{ArrayKey, ObjectId, PhpArray, normalize_class_name};
use crate::host::{BufferHost, Diagnostic};
use crate::native::{Call, NativeDecl, NativeResult, array_value, string};
use crate::value::{Value, format_php_float_repr};
use crate::vm::{CallFrame, unit_bytes};

const DEBUG_BACKTRACE_PROVIDE_OBJECT: i64 = 1;
const DEBUG_BACKTRACE_IGNORE_ARGS: i64 = 2;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("cuaphp\\trace_string(array $trace)", |vm, c| {
        let text = vm.trace_string(&c.args[0]);
        Ok(Value::bytes(text))
    }),
    ("cuaphp\\describe_throwable(object $e)", |vm, c| {
        let text = vm.describe_throwable_budgeted(c.frames, &c.args[0])?;
        Ok(Value::bytes(text.into_bytes()))
    }),
    (
        "debug_backtrace(int $options = 1, int $limit = 0)",
        debug_backtrace,
    ),
    (
        "debug_print_backtrace(int $options = 0, int $limit = 0)",
        debug_print_backtrace,
    ),
    ("func_num_args()", func_num_args),
    ("func_get_args()", func_get_args),
    ("func_get_arg(int $position)", func_get_arg),
];

/// A built-in that is running on top of the innermost frame at the time of its call.
#[derive(Debug)]
pub(crate) struct NativeCall {
    /// Number of frames below it.
    depth: usize,
    /// Its name, if the calling instruction does not tell.
    name: Option<Cow<'static, [u8]>>,
}

/// Which parts of a stack trace are wanted.
#[derive(Clone, Copy)]
struct TraceOptions {
    args: bool,
    object: bool,
    /// Calls to list, 0 for all.
    limit: usize,
}

/// Call in a stack trace. Values are owned.
pub(super) struct TraceEntry {
    class: Option<Vec<u8>>,
    object: Option<Value>,
    is_static: bool,
    function: Vec<u8>,
    args: Option<Vec<(Option<Vec<u8>>, Value)>>,
}

impl TraceEntry {
    fn function(name: Vec<u8>) -> Self {
        Self {
            class: None,
            object: None,
            is_static: false,
            function: name,
            args: None,
        }
    }
}

/// Whether a parameter of a PHP function has the attribute `#[SensitiveParameter]`.
fn is_marked_sensitive(p: &crate::bytecode::ParamSpec) -> bool {
    p.attributes
        .iter()
        .any(|a| normalize_class_name(&a.name) == "sensitiveparameter")
}

/// Whether PHP marks an argument of a built-in with `#[SensitiveParameter]`.
fn is_sensitive(class: Option<&[u8]>, function: &[u8], index: usize, name: Option<&[u8]>) -> bool {
    if let Some(class) = class {
        return normalize_class_name(class) == "pdo"
            && function.eq_ignore_ascii_case(b"__construct")
            && name.map_or(index == 2, |n| n == b"password");
    }
    let Some(native) = crate::native::lookup(&function.to_ascii_lowercase()) else {
        return false;
    };
    let param = match name {
        Some(name) => native.params.iter().find(|p| p.name.as_bytes() == name),
        None => native.params.get(index),
    };
    param.is_some_and(|p| p.sensitive)
}

impl Vm {
    /// Whether a unit belongs to the prelude.
    pub(crate) fn is_internal(&self, unit: UnitId) -> bool {
        self.units
            .get(unit.0)
            .is_some_and(|u| u.source_path.is_none())
    }

    /// Run a built-in so that stack traces show it.
    pub(super) fn traced<T>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        name: Option<&[u8]>,
        op: impl FnOnce(&mut Self, &mut Vec<CallFrame>) -> T,
    ) -> T {
        self.native_calls.push(NativeCall {
            depth: frames.len(),
            name: name.map(|n| Cow::Owned(n.to_vec())),
        });
        let result = op(self, frames);
        self.native_calls.pop();
        result
    }

    /// Run a statically-named built-in so that stack traces show it without allocating its name.
    pub(super) fn traced_static<T>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        name: &'static [u8],
        op: impl FnOnce(&mut Self, &mut Vec<CallFrame>) -> T,
    ) -> T {
        self.native_calls.push(NativeCall {
            depth: frames.len(),
            name: Some(Cow::Borrowed(name)),
        });
        let result = op(self, frames);
        self.native_calls.pop();
        result
    }

    /// Instance of a built-in throwable class. Its trace is recorded when it is thrown.
    pub(crate) fn alloc_exc(
        &mut self,
        class_name: &[u8],
        message: String,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> ObjectId {
        let key = normalize_class_name(class_name);
        assert!(
            self.load_builtin_class(&key, &mut BufferHost::default()),
            "built-in class {key}"
        );
        let cdef = self.classes[&key].clone();
        let oid = self.allocate_instance(&cdef);
        self.store_property(oid, b"message".to_vec(), Value::bytes(message.into_bytes()));
        if !self.is_internal(unit_id) {
            self.set_location(oid, unit_id, line);
        }
        oid
    }

    pub(crate) fn set_location(&mut self, oid: ObjectId, unit: UnitId, line: Option<u32>) {
        let path = self.units.get(unit.0).and_then(|u| u.source_path.as_ref());
        let file = path.map_or_else(Vec::new, |p| p.to_string_lossy().into_owned().into_bytes());
        self.store_property(oid, b"file".to_vec(), Value::bytes(file));
        let line = Value::Int(i64::from(line.unwrap_or(0)));
        self.store_property(oid, b"line".to_vec(), line);
    }

    /// Storage key of a private property of `Exception` or `Error`.
    fn throwable_key(&self, oid: ObjectId, name: &[u8]) -> Vec<u8> {
        let class = normalize_class_name(&self.heap.object(oid).class_name);
        let def = self.classes.get(&class).and_then(|c| {
            c.properties.iter().find(|p| {
                p.name == name && matches!(p.owner_class.as_slice(), b"Exception" | b"Error")
            })
        });
        def.map_or_else(|| name.to_vec(), |d| d.key.clone())
    }

    /// Record where a throwable was created, unless that is known.
    pub(crate) fn locate_throwable(&mut self, frames: &[CallFrame], oid: ObjectId) {
        let key = self.throwable_key(oid, b"trace");
        if !matches!(self.heap.object(oid).get_prop(&key), Some(Value::Undefined)) {
            return;
        }
        if matches!(
            self.heap.object(oid).get_prop(b"file"),
            Some(Value::Undefined)
        ) {
            let (unit, line) = self.current_site(frames);
            self.set_location(oid, unit, line);
        }
        let options = TraceOptions {
            args: true,
            object: false,
            limit: 0,
        };
        let mut trace = PhpArray::new();
        if let Some((_, entry)) = self.rejected_call.take_if(|(id, _)| *id == oid) {
            let site = self.call_site(frames, frames.len());
            let entry = self.entry_value(entry, site, options);
            trace.push(entry);
        }
        self.trace_into(&mut trace, frames, options, 0);
        let trace = Value::Array(self.heap.alloc_array(trace));
        self.store_property(oid, key, trace);
    }

    /// Remember what was running when a fatal error happened.
    pub(crate) fn note_fatal(&mut self, frames: &[CallFrame]) {
        if self.fatal_trace.is_some() || self.pending_throw.is_some() || self.exiting.is_some() {
            return;
        }
        if self.ini.get("fatal_error_backtraces") != Some("1") {
            return;
        }
        let options = TraceOptions {
            args: true,
            object: false,
            limit: 0,
        };
        let mut trace = PhpArray::new();
        self.trace_into(&mut trace, frames, options, 0);
        let trace = Value::Array(self.heap.alloc_array(trace));
        self.fatal_trace = Some(self.trace_string(&trace));
        self.heap.release_value(&trace);
    }

    /// Remember a call that failed before it had a frame, for the trace of `oid`.
    pub(super) fn note_rejected_call(
        &mut self,
        oid: ObjectId,
        name: &[u8],
        target: &Callee,
        args: Vec<Value>,
    ) {
        let unit = self.units[target.func_ref.unit.0].clone();
        let params = &unit.functions[target.func_ref.func.0 as usize].params;
        let args = args.into_iter().enumerate().map(|(i, v)| {
            let param = params.get(i).or(params.last().filter(|p| p.variadic));
            let hidden = param.is_some_and(is_marked_sensitive);
            (None, if hidden { self.hide(v) } else { v })
        });
        let args = args.collect();
        let entry = TraceEntry {
            class: target.declaring_class.as_ref().map(|s| s.to_vec()),
            is_static: target.this_obj.is_none(),
            args: Some(args),
            ..TraceEntry::function(plain_name(name).to_vec())
        };
        if let Some((_, old)) = self.rejected_call.replace((oid, entry)) {
            self.release_entry(old);
        }
    }

    fn release_entry(&mut self, entry: TraceEntry) {
        self.release_all(entry.object);
        self.release_all(entry.args.into_iter().flatten().map(|(_, v)| v));
    }

    /// File and line of the call that led to frame `idx`, if it was made by user code.
    fn call_site(&self, frames: &[CallFrame], idx: usize) -> Option<(PathBuf, u32)> {
        let caller = frames.get(idx.checked_sub(1)?)?;
        // Unnamed scratch frames only hold arguments of the built-in called one level below.
        let depth = match (caller.is_scratch, caller.native_name()) {
            (true, Some(_)) => return None,
            (true, None) => idx - 1,
            (false, _) => idx,
        };
        if self.native_calls.iter().any(|n| n.depth == depth) {
            return None;
        }
        self.frame_site(caller)
    }

    fn frame_site(&self, frame: &CallFrame) -> Option<(PathBuf, u32)> {
        let path = self.units[frame.func_ref.unit.0].source_path.clone()?;
        let line = self.chunk(frame.func_ref).line_map.get(frame.cur_pc);
        Some((path, line.copied().unwrap_or(0)))
    }

    /// Append the calls that are being executed, innermost first, leaving out `skip` of them.
    fn trace_into(
        &mut self,
        out: &mut PhpArray,
        frames: &[CallFrame],
        options: TraceOptions,
        mut skip: usize,
    ) {
        let mut add = |vm: &mut Self, entry: TraceEntry, site| {
            let full = options.limit != 0 && out.len() >= options.limit;
            if skip > 0 || full {
                skip = skip.saturating_sub(1);
                vm.release_entry(entry);
            } else {
                let entry = vm.entry_value(entry, site, options);
                out.push(entry);
            }
        };
        for depth in (1..=frames.len()).rev() {
            let frame = &frames[depth - 1];
            let internal = self.is_internal(frame.func_ref.unit) && !frame.is_scratch;
            let native = self.native_calls.iter().rev().find(|n| n.depth == depth);
            if let Some(native) = native
                && !internal
                && !frame.is_scratch
                && let Some(entry) =
                    self.native_entry(frame, native.name.as_deref().map(<[u8]>::to_vec))
            {
                let site = self.frame_site(frame);
                add(self, entry, site);
            }
            if depth == 1 || (depth % 64 == 0 && self.meter.would_exceed_memory(0)) {
                // The memory limit is reported by the next instruction.
                break;
            }
            // The entry script of a request with a bootstrap file runs on top of a frame that
            // only holds the global variables.
            if depth == 2 && frame.shares_scope && self.is_internal(frames[0].func_ref.unit) {
                break;
            }
            if internal && self.is_internal(frames[depth - 2].func_ref.unit) {
                continue;
            }
            let entry = if frame.is_scratch {
                let Some(name) = frame.native_name().map(<[u8]>::to_vec) else {
                    continue;
                };
                let args: Vec<Value> = frame.regs.clone();
                let args = args.iter().enumerate().map(|(i, v)| {
                    let v = self.copy(v);
                    let hidden = is_sensitive(None, &name, i, None);
                    (None, if hidden { self.hide(v) } else { v })
                });
                TraceEntry {
                    args: Some(args.collect()),
                    ..TraceEntry::function(name)
                }
            } else {
                self.frame_entry(frame, &frames[depth - 2])
            };
            let site = self.call_site(frames, depth - 1);
            add(self, entry, site);
        }
    }

    fn copy(&mut self, v: &Value) -> Value {
        match self.heap.clone_deref(v) {
            Value::Undefined => Value::Null,
            v => v,
        }
    }

    /// Entry for a running PHP function.
    fn frame_entry(&mut self, frame: &CallFrame, caller: &CallFrame) -> TraceEntry {
        let unit = self.units[frame.func_ref.unit.0].clone();
        let chunk = &unit.functions[frame.func_ref.func.0 as usize];
        if frame.shares_scope {
            let kind = match self.chunk(caller.func_ref).instructions.get(caller.cur_pc) {
                Some(Instruction::IncludeFile { kind, .. }) => *kind,
                _ => IncludeKind::Include,
            };
            let name: &[u8] = match kind {
                IncludeKind::Include => b"include",
                IncludeKind::IncludeOnce => b"include_once",
                IncludeKind::Require => b"require",
                IncludeKind::RequireOnce => b"require_once",
                IncludeKind::Eval => b"eval",
            };
            let path = unit
                .source_path
                .as_ref()
                .filter(|_| kind != IncludeKind::Eval);
            return TraceEntry {
                args: path.map(|p| {
                    let path = p.to_string_lossy().into_owned();
                    vec![(None, Value::bytes(path.into_bytes()))]
                }),
                ..TraceEntry::function(name.to_vec())
            };
        }
        let this = chunk
            .this_slot
            .map(|r| frame.regs[r.0 as usize].clone())
            .filter(|v| matches!(v, Value::Object(_)));
        let mut args = Vec::new();
        for (i, p) in chunk.params.iter().enumerate() {
            if i >= frame.passed && !p.variadic {
                break;
            }
            let v = self.copy(&frame.regs[p.slot.0 as usize]);
            if !p.variadic {
                let v = if is_marked_sensitive(p) {
                    self.hide(v)
                } else {
                    v
                };
                args.push((None, v));
                continue;
            }
            let Value::Array(id) = v else {
                self.heap.release_value(&v);
                continue;
            };
            let items = self.heap.array(id).clone();
            for (k, v) in items.iter() {
                let name = match k {
                    ArrayKey::Bytes(b) => Some(b.to_vec()),
                    ArrayKey::Int(_) => None,
                };
                let v = self.copy(v);
                let v = if is_marked_sensitive(p) {
                    self.hide(v)
                } else {
                    v
                };
                args.push((name, v));
            }
            self.heap.release_array(id);
        }
        args.extend(frame.extra_args().iter().map(|v| (None, self.copy(v))));
        TraceEntry {
            class: frame.declaring_class.as_ref().map(|s| s.to_vec()),
            is_static: this.is_none(),
            object: this.map(|v| self.copy(&v)),
            args: Some(args),
            ..TraceEntry::function(plain_name(&chunk.name).to_vec())
        }
    }

    /// Wrap the value of a `#[SensitiveParameter]`.
    fn hide(&mut self, v: Value) -> Value {
        const CLASS: &str = "sensitiveparametervalue";
        if !self.load_builtin_class(CLASS, &mut BufferHost::default()) {
            return v;
        }
        let cdef = self.classes[CLASS].clone();
        let oid = self.allocate_instance(&cdef);
        self.store_property(oid, b"value".to_vec(), v);
        Value::Object(oid)
    }

    /// Entry for the built-in that the current instruction of `frame` calls.
    fn native_entry(&mut self, frame: &CallFrame, name: Option<Vec<u8>>) -> Option<TraceEntry> {
        let unit = self.units[frame.func_ref.unit.0].clone();
        let chunk = &unit.functions[frame.func_ref.func.0 as usize];
        let operand = |vm: &Self, n: NameRef| match n {
            NameRef::Const(c) => unit_bytes(&unit, c).to_vec(),
            NameRef::Reg(r) => match vm.heap.deref_value(&frame.regs[r.0 as usize]) {
                v @ Value::Object(_) => crate::value::given_type_name(v, &vm.heap).into_bytes(),
                v => v.to_echo_bytes(&vm.heap),
            },
        };
        let (mut entry, call_spec) = match *chunk.instructions.get(frame.cur_pc)? {
            Instruction::CallNamed {
                name: at,
                call_spec,
                ..
            } => {
                let FnName {
                    lower, fallback, ..
                } = &chunk.fn_names[at as usize];
                let own = fallback.as_ref().unwrap_or(lower).clone();
                (TraceEntry::function(name.unwrap_or(own)), call_spec)
            }
            Instruction::CallValue { call_spec, .. } => (TraceEntry::function(name?), call_spec),
            Instruction::CallMethod {
                obj,
                method,
                call_spec,
                ..
            } => {
                let obj = self.heap.deref_value(&frame.regs[obj.0 as usize]).clone();
                let class = crate::value::given_type_name(&obj, &self.heap).into_bytes();
                let entry = TraceEntry {
                    class: Some(class),
                    object: Some(self.copy(&obj)),
                    ..TraceEntry::function(operand(self, method))
                };
                (entry, call_spec)
            }
            Instruction::CallStaticMethod {
                class_name,
                method,
                call_spec,
                ..
            } => {
                let entry = TraceEntry {
                    class: Some(operand(self, class_name)),
                    is_static: true,
                    ..TraceEntry::function(operand(self, method))
                };
                (entry, call_spec)
            }
            Instruction::NewObject {
                class_name,
                call_spec,
                ..
            } => {
                let entry = TraceEntry {
                    class: Some(operand(self, class_name)),
                    ..TraceEntry::function(b"__construct".to_vec())
                };
                (entry, call_spec)
            }
            _ => return name.map(TraceEntry::function),
        };
        let spec: &CallSpec = &chunk.call_specs[call_spec as usize];
        let mut args = Vec::with_capacity(spec.args.len());
        // Unpacked arguments can be any of those that follow.
        let mut unpacked = false;
        for (i, a) in spec.args.iter().enumerate() {
            unpacked |= a.unpack;
            let name = a.name.map(|n| unit_bytes(&unit, n).to_vec());
            let v = self.copy(&frame.regs[a.reg.0 as usize]);
            let class = entry.class.as_deref();
            let hidden = match unpacked {
                true => (i..i + 8).any(|i| is_sensitive(class, &entry.function, i, None)),
                false => is_sensitive(class, &entry.function, i, name.as_deref()),
            };
            args.push((name, if hidden { self.hide(v) } else { v }));
        }
        entry.args = Some(args);
        Some(entry)
    }

    /// Array describing a call, as `debug_backtrace()` returns it.
    fn entry_value(
        &mut self,
        entry: TraceEntry,
        site: Option<(PathBuf, u32)>,
        options: TraceOptions,
    ) -> Value {
        let mut arr = PhpArray::new();
        let mut set = |k: &[u8], v: Value| drop(arr.insert(ArrayKey::bytes(k.to_vec()), v));
        if let Some((file, line)) = site {
            set(b"file", string(file.to_string_lossy().into_owned()));
            set(b"line", Value::Int(i64::from(line)));
        }
        set(b"function", Value::bytes(entry.function));
        if let Some(class) = entry.class {
            set(b"class", Value::bytes(class));
            match entry.object {
                Some(obj) if options.object => set(b"object", obj),
                other => self.release_all(other),
            }
            let kind = if entry.is_static { "::" } else { "->" };
            set(b"type", string(kind));
        } else {
            self.release_all(entry.object);
        }
        if let Some(args) = entry.args {
            if options.args {
                let mut list = PhpArray::new();
                for (name, v) in args {
                    match name {
                        Some(n) => drop(list.insert(ArrayKey::bytes(n), v)),
                        None => drop(list.push(v)),
                    }
                }
                set(b"args", Value::Array(self.heap.alloc_array(list)));
            } else {
                self.release_all(args.into_iter().map(|(_, v)| v));
            }
        }
        Value::Array(self.heap.alloc_array(arr))
    }

    /// `#0 file(line): function(args)` lines for the array form of a trace.
    fn trace_lines(&self, trace: &Value) -> Vec<Vec<u8>> {
        let Value::Array(id) = self.heap.deref_value(trace) else {
            return Vec::new();
        };
        let entries = self.heap.array(*id).iter();
        let mut lines = Vec::new();
        for (_, entry) in entries {
            let Value::Array(id) = self.heap.deref_value(entry) else {
                continue;
            };
            let arr = self.heap.array(*id);
            let get = |k: &[u8]| {
                arr.get(&ArrayKey::bytes(k.to_vec()))
                    .map(|v| self.heap.deref_value(v))
            };
            let text = |k: &[u8]| get(k).map(|v| v.to_echo_bytes(&self.heap));
            let mut line = match text(b"file") {
                Some(file) => {
                    let at = text(b"line").unwrap_or_else(|| b"0".to_vec());
                    [&file[..], b"(", &at, b"): "].concat()
                }
                None => b"[internal function]: ".to_vec(),
            };
            for part in [b"class".as_slice(), b"type", b"function"] {
                line.extend(text(part).unwrap_or_default());
            }
            line.push(b'(');
            if let Some(Value::Array(args)) = get(b"args") {
                for (i, (k, v)) in self.heap.array(*args).iter().enumerate() {
                    if i > 0 {
                        line.extend_from_slice(b", ");
                    }
                    if let ArrayKey::Bytes(name) = k {
                        line.extend_from_slice(&name);
                        line.extend_from_slice(b": ");
                    }
                    line.extend(self.trace_arg(v));
                }
            }
            line.push(b')');
            lines.push(line);
        }
        lines
    }

    fn trace_arg(&self, v: &Value) -> Vec<u8> {
        match self.heap.deref_value(v) {
            Value::Null | Value::Undefined => b"NULL".to_vec(),
            Value::Bool(b) => b.to_string().into_bytes(),
            Value::Int(n) => n.to_string().into_bytes(),
            Value::Float(f) => format_php_float_repr(*f).into_bytes(),
            Value::Bytes(b) => {
                let shown = escape(&b[..b.len().min(15)]);
                let dots: &[u8] = if b.len() > 15 { b"..." } else { b"" };
                [b"'", &shown[..], dots, b"'"].concat()
            }
            Value::Array(_) => b"Array".to_vec(),
            Value::Resource(n) => format!("Resource id #{n}").into_bytes(),
            obj => {
                let class = crate::value::given_type_name(obj, &self.heap);
                if let Value::Object(oid) = obj
                    && self
                        .class_def(class.as_bytes())
                        .is_some_and(|c| c.kind == ClassKind::Enum)
                    && let Some(name) = self.heap.object(*oid).get_prop(b"name")
                {
                    let name = name.to_echo_bytes(&self.heap);
                    return [class.as_bytes(), b"::", &name].concat();
                }
                format!("Object({class})").into_bytes()
            }
        }
    }

    fn trace_string(&self, trace: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        let lines = self.trace_lines(trace);
        for (i, line) in lines.iter().enumerate() {
            out.extend(format!("#{i} ").into_bytes());
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        out.extend(format!("#{} {{main}}", lines.len()).into_bytes());
        out
    }

    /// Class, message, file and line of a throwable.
    pub(super) fn throwable_parts(&self, val: &Value) -> (String, String, Option<PathBuf>, u32) {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let Value::Object(oid) = self.heap.deref_value(val) else {
            return ("Throwable".to_string(), String::new(), None, 0);
        };
        let obj = self.heap.object(*oid);
        let prop = |name: &[u8]| obj.get_prop(name).map(|v| v.to_echo_bytes(&self.heap));
        let file = prop(b"file").filter(|f| !f.is_empty());
        let line = obj.get_prop(b"line");
        (
            text(&obj.class_name),
            text(&prop(b"message").unwrap_or_default()),
            file.map(|f| PathBuf::from(text(&f))),
            line.map_or(0, |v| v.to_int(&self.heap).max(0) as u32),
        )
    }

    /// Chain of throwables from innermost cause to outermost, stopping on cycles.
    fn collect_throwable_chain(&self, val: &Value) -> Vec<ObjectId> {
        let mut chain = Vec::new();
        let mut cur = self.heap.deref_value(val);
        while let Value::Object(oid) = *cur {
            if chain.contains(&oid) {
                break;
            }
            chain.push(oid);
            let key = self.throwable_key(oid, b"previous");
            let Some(prev) = self.heap.object(oid).get_prop(&key) else {
                break;
            };
            cur = self.heap.deref_value(prev);
        }
        chain.reverse();
        chain
    }

    fn throwable_message_len(&self, oid: ObjectId) -> usize {
        self.heap
            .object(oid)
            .get_prop(b"message")
            .map_or(0, |v| match self.heap.deref_value(v) {
                Value::Bytes(b) => b.len(),
                _ => 64,
            })
    }

    /// A throwable and the previous ones, as `Throwable::__toString()` prints them, checking
    /// memory and time budgets before growing the result.
    pub(super) fn describe_throwable_budgeted(
        &mut self,
        frames: &[CallFrame],
        val: &Value,
    ) -> Result<String, Diagnostic> {
        let chain = self.collect_throwable_chain(val);
        let mut out = String::new();
        for (idx, oid) in chain.into_iter().enumerate() {
            let msg_len = self.throwable_message_len(oid);
            self.reserve_memory(frames, msg_len)?;
            let (class, mut msg, file, line) = self.throwable_parts(&Value::Object(oid));
            if self.class_is_instance_of(class.as_bytes(), b"TypeError")
                && msg.contains(", called in ")
            {
                msg.push_str(" and defined");
            }
            let file = file.map(|f| f.display().to_string()).unwrap_or_default();
            let sep = if msg.is_empty() { "" } else { ": " };
            let trace_key = self.throwable_key(oid, b"trace");
            let trace = self
                .heap
                .object(oid)
                .get_prop(&trace_key)
                .map_or_else(|| b"#0 {main}".to_vec(), |t| self.trace_string(t));
            let trace_str = String::from_utf8_lossy(&trace);
            let prefix = if idx == 0 { "" } else { "\n\nNext " };
            let piece_len = prefix.len()
                + class.len()
                + sep.len()
                + msg.len()
                + file.len()
                + trace_str.len()
                + 48;
            if out.capacity() - out.len() < piece_len {
                let grown = (out.len() + piece_len).max(out.capacity().saturating_mul(2));
                self.reserve_memory(frames, grown - out.capacity())?;
            }
            self.spend(frames, piece_len.max(crate::budget::ELEMENT))?;
            out.push_str(prefix);
            out.push_str(&class);
            out.push_str(sep);
            out.push_str(&msg);
            out.push_str(" in ");
            out.push_str(&file);
            out.push(':');
            out.push_str(&line.to_string());
            out.push_str("\nStack trace:\n");
            out.push_str(&trace_str);
        }
        Ok(out)
    }

    /// A throwable and the previous ones, as `Throwable::__toString()` prints them.
    /// Used when formatting an uncaught exception at termination; stops cleanly before exceeding
    /// the memory limit instead of aborting the process.
    pub(super) fn describe_throwable(&self, val: &Value) -> String {
        let chain = self.collect_throwable_chain(val);
        let mut out = String::new();
        for (idx, oid) in chain.into_iter().enumerate() {
            let msg_len = self.throwable_message_len(oid);
            let projected = out.len().saturating_add(msg_len).saturating_add(256);
            if self.meter.would_exceed_memory(projected) {
                if !out.is_empty() {
                    out.push_str("\n... (truncated: memory limit)");
                }
                break;
            }
            let (class, mut msg, file, line) = self.throwable_parts(&Value::Object(oid));
            if self.class_is_instance_of(class.as_bytes(), b"TypeError")
                && msg.contains(", called in ")
            {
                msg.push_str(" and defined");
            }
            let file = file.map(|f| f.display().to_string()).unwrap_or_default();
            let sep = if msg.is_empty() { "" } else { ": " };
            let trace_key = self.throwable_key(oid, b"trace");
            let trace = self
                .heap
                .object(oid)
                .get_prop(&trace_key)
                .map_or_else(|| b"#0 {main}".to_vec(), |t| self.trace_string(t));
            let trace_str = String::from_utf8_lossy(&trace);
            let prefix = if idx == 0 { "" } else { "\n\nNext " };
            let piece_len = prefix.len()
                + class.len()
                + sep.len()
                + msg.len()
                + file.len()
                + trace_str.len()
                + 48;
            if out.capacity() - out.len() < piece_len {
                let grown = (out.len() + piece_len).max(out.capacity().saturating_mul(2));
                if self
                    .meter
                    .would_exceed_memory(grown.saturating_sub(out.capacity()))
                {
                    if !out.is_empty() {
                        out.push_str("\n... (truncated: memory limit)");
                    }
                    break;
                }
            }
            out.push_str(prefix);
            out.push_str(&class);
            out.push_str(sep);
            out.push_str(&msg);
            out.push_str(" in ");
            out.push_str(&file);
            out.push(':');
            out.push_str(&line.to_string());
            out.push_str("\nStack trace:\n");
            out.push_str(&trace_str);
        }
        out
    }

    pub(super) fn uncaught_diagnostic_value(&self, val: &Value) -> Diagnostic {
        let (class, msg, file, line) = self.throwable_parts(val);
        if class == "ParseError" || class == "CompileError" {
            let mut diag = Diagnostic::runtime_error(msg, file, Some(line));
            if class == "ParseError" {
                diag.label = Some("Parse error");
            }
            return diag;
        }
        Diagnostic::runtime_error(
            format!("Uncaught {}\n  thrown", self.describe_throwable(val)),
            file,
            Some(line),
        )
    }
}

/// Name of a function without its class.
fn plain_name(name: &[u8]) -> &[u8] {
    if name.starts_with(b"{closure") {
        return name;
    }
    name.windows(2)
        .rposition(|w| w == b"::")
        .map_or(name, |at| &name[at + 2..])
}

fn trace_options(c: &Call) -> TraceOptions {
    let int = |i: usize| match c.args[i] {
        Value::Int(n) => Some(n),
        _ => None,
    };
    let options = int(0);
    TraceOptions {
        args: options.is_none_or(|o| o & DEBUG_BACKTRACE_IGNORE_ARGS == 0),
        object: options.is_some_and(|o| o & DEBUG_BACKTRACE_PROVIDE_OBJECT != 0),
        limit: int(1).unwrap_or(0).max(0) as usize,
    }
}

fn debug_backtrace(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut options = trace_options(c);
    options.object |= matches!(c.args[0], Value::Undefined);
    let mut trace = PhpArray::new();
    vm.trace_into(&mut trace, c.frames, options, 1);
    Ok(array_value(vm, trace))
}

fn debug_print_backtrace(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let options = trace_options(c);
    let mut trace = PhpArray::new();
    vm.trace_into(&mut trace, c.frames, options, 1);
    let trace = array_value(vm, trace);
    let mut out = Vec::new();
    for (i, line) in vm.trace_lines(&trace).into_iter().enumerate() {
        out.extend(format!("#{i} ").into_bytes());
        out.extend(line);
        out.push(b'\n');
    }
    vm.heap.release_value(&trace);
    c.write(vm, &out)?;
    Ok(Value::Null)
}

/// Frame of the function calling `func_get_args()` or a relative of it.
fn calling_function<'a>(vm: &mut Vm, c: &'a Call) -> Result<&'a CallFrame, crate::native::Fail> {
    let frame = c.frames.iter().rev().find(|f| !f.is_scratch);
    match frame {
        Some(f) if c.frames.len() > 1 && !f.shares_scope => Ok(f),
        _ => {
            let msg = match c.name {
                "func_num_args" => {
                    "func_num_args() must be called from a function context".to_string()
                }
                name => format!("{name}() cannot be called from the global scope"),
            };
            Err(c.throw(vm, b"Error", msg))
        }
    }
}

/// Current values of the passed arguments. Borrowed.
fn passed_args(vm: &Vm, frame: &CallFrame) -> Vec<Value> {
    let params = &vm.chunk(frame.func_ref).params;
    let mut out = Vec::new();
    for p in params.iter().take(frame.passed) {
        let v = &frame.regs[p.slot.0 as usize];
        match vm.heap.deref_value(v) {
            Value::Array(id) if p.variadic => {
                let items = vm.heap.array(*id).iter();
                out.extend(items.map(|(_, v)| v.clone()));
            }
            Value::Undefined => out.push(Value::Null),
            v => out.push(v.clone()),
        }
    }
    out.extend(frame.extra_args().iter().cloned());
    out
}

fn func_num_args(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let n = calling_function(vm, c)?.passed;
    Ok(Value::Int(n as i64))
}

fn func_get_args(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let frame = calling_function(vm, c)?;
    let args = passed_args(vm, frame);
    let mut arr = PhpArray::new();
    for v in args {
        let v = vm.copy(&v);
        arr.push(v);
    }
    Ok(array_value(vm, arr))
}

fn func_get_arg(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let frame = calling_function(vm, c)?;
    let args = passed_args(vm, frame);
    let Value::Int(at) = c.args[0] else {
        return Ok(Value::Null);
    };
    if at < 0 {
        return Err(c.value_error(vm, 0, "position", "must be greater than or equal to 0"));
    }
    match args.get(at as usize) {
        Some(v) => Ok(vm.copy(v)),
        None => {
            let what = "must be less than the number of the arguments passed to the currently executed function";
            Err(c.value_error(vm, 0, "position", what))
        }
    }
}

/// Text as shown in stack traces: on one line and in ASCII.
fn escape(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &b in text {
        let short = match b {
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            0x0c => b'f',
            0x0b => b'v',
            0x1b => b'e',
            b'\\' => b'\\',
            0x20..=0x7e => {
                out.push(b);
                continue;
            }
            _ => {
                out.extend(format!("\\x{b:02X}").bytes());
                continue;
            }
        };
        out.extend([b'\\', short]);
    }
    out
}
