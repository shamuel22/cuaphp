use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::bytecode::{
    CallSpec, ClassKind, Constant, FuncId, FuncRef, FunctionChunk, IncludeKind, Instruction,
    Program, Reg, UnitId, Visibility, verify_program,
};
use crate::ext_pcre::{
    PREG_OFFSET_CAPTURE, PREG_PATTERN_ORDER, PREG_SET_ORDER, PREG_SPLIT_DELIM_CAPTURE,
    PREG_SPLIT_NO_EMPTY,
};
use crate::ext_text::{
    FILTER_SANITIZE_NUMBER_INT, FILTER_SANITIZE_SPECIAL_CHARS, FILTER_VALIDATE_BOOLEAN,
    FILTER_VALIDATE_EMAIL, FILTER_VALIDATE_FLOAT, FILTER_VALIDATE_INT, FILTER_VALIDATE_IP,
    FILTER_VALIDATE_URL,
};
use crate::heap::{
    ArrayId, ArrayKey, ClassDef, ClosureObject, ExceptionId, ExceptionObject, FinalizeEvent,
    GeneratorId, GeneratorObject, GeneratorStatus, Heap, ObjectId, ObjectInstance, PhpArray, RefId,
    RuntimeAttribute, RuntimeMethodDef, RuntimePropDef, exception_matches_catch,
    normalize_class_name,
};
use crate::host::{Diagnostic, Host};
use crate::http::HttpContext;
use crate::json::{
    JSON_HEX_TAG, JSON_PRETTY_PRINT, JSON_THROW_ON_ERROR, JSON_UNESCAPED_SLASHES,
    JSON_UNESCAPED_UNICODE,
};
use crate::pdo::PdoRegistry;
use crate::source::SourceFile;
use crate::stdlib::BuiltinOutcome;
use crate::value::{Value, ValueError, check_or_coerce_type};

/// Independent execution resource budget for a single VM run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudget {
    pub max_steps: u64,
    pub max_call_depth: usize,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            max_steps: 10_000_000,
            max_call_depth: 512,
        }
    }
}

/// Observable outcome of executing a verified bytecode `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub steps_executed: u64,
}

#[derive(Debug)]
enum ForeachTarget {
    Array { array_id: ArrayId, pos: usize },
    Generator { gen_id: GeneratorId, started: bool },
}

#[derive(Debug)]
enum PendingAction {
    Return(Value),
    Throw(ExceptionId),
    GeneratorClose,
}

#[derive(Debug)]
pub(crate) struct StreamEntry {
    pub(crate) file: fs::File,
    pub(crate) eof: bool,
}

#[derive(Debug)]
pub(crate) struct CallFrame {
    pub(crate) func_ref: FuncRef,
    pub(crate) regs: Vec<Value>,
    pub(crate) pc: usize,
    pub(crate) return_dst: Option<Reg>,
    /// When true, store frame return value in `Vm::nested_return` instead of a caller register.
    pub(crate) capture_nested_return: bool,
    /// Class scope of the currently executing method (for visibility, `self`, `parent`, `static`).
    pub(crate) called_class: Option<Vec<u8>>,
    pub(crate) declaring_class: Option<Vec<u8>>,
    /// When running a generator step, points to the active `GeneratorId`.
    pub(crate) active_generator: Option<GeneratorId>,
    /// When returning from a constructor, return the newly created object handle.
    pub(crate) ctor_return_obj: Option<ObjectId>,
    /// When returning from an `include`/`require`, default return value is `int(1)`.
    pub(crate) is_include: bool,
    foreach_stack: Vec<ForeachTarget>,
    finally_stack: Vec<PendingAction>,
}

/// Register-based virtual machine with generational heap, CoW arrays, reference cells,
/// OOP classes/inheritance/interfaces/traits/enums, attributes, Reflection, JSON, SPL,
/// deterministic `__destruct()`, cycle GC, namespaces, `include`/`require`, autoload,
/// and suspendable generators.
pub struct Vm {
    budget: ExecutionBudget,
    pub(crate) heap: Heap,
    pub(crate) units: Vec<Program>,
    pub(crate) fn_table: HashMap<Vec<u8>, FuncRef>,
    pub(crate) classes: HashMap<String, ClassDef>,
    pub(crate) autoloaders: Vec<Value>,
    pub(crate) constants: HashMap<Vec<u8>, Value>,
    pub(crate) superglobals: HashMap<Vec<u8>, RefId>,
    pub(crate) cli_args: Vec<String>,
    pub(crate) streams: HashMap<i64, StreamEntry>,
    pub(crate) next_stream_id: i64,
    pub(crate) last_json_error: i64,
    pub(crate) last_json_error_msg: String,
    pub(crate) raw_request_body: Vec<u8>,
    pub(crate) pdo: PdoRegistry,
    pub(crate) http: HttpContext,
    pub(crate) ob_stack: Vec<Vec<u8>>,
    pub(crate) shutdown_callbacks: Vec<Value>,
    pub(crate) error_handlers: Vec<Value>,
    pub(crate) default_timezone: String,
    pub(crate) last_pcre_error: i64,
    exiting: Option<i32>,
    nested_return: Option<Value>,
    included_files: HashSet<PathBuf>,
    steps: u64,
    suppress_depth: u32,
}

impl Vm {
    pub fn new(budget: ExecutionBudget) -> Self {
        let mut heap = Heap::new();
        let mut superglobals = HashMap::new();
        for name in [
            b"_GET".as_slice(),
            b"_POST",
            b"_SERVER",
            b"_COOKIE",
            b"_SESSION",
            b"_ENV",
            b"_REQUEST",
        ] {
            let aid = heap.alloc_array(PhpArray::new());
            let rid = heap.alloc_ref(Value::Array(aid));
            superglobals.insert(name.to_vec(), rid);
        }

        let mut constants = HashMap::new();
        constants.insert(
            b"DIRECTORY_SEPARATOR".to_vec(),
            Value::Bytes(vec![std::path::MAIN_SEPARATOR as u8]),
        );
        constants.insert(b"PHP_EOL".to_vec(), Value::Bytes(b"\n".to_vec()));
        constants.insert(b"PHP_VERSION".to_vec(), Value::Bytes(b"8.5.14".to_vec()));
        constants.insert(b"PHP_VERSION_ID".to_vec(), Value::Int(80514));
        constants.insert(b"PHP_INT_SIZE".to_vec(), Value::Int(8));
        constants.insert(b"PHP_SAPI".to_vec(), Value::Bytes(b"cli".to_vec()));
        constants.insert(b"PHP_OS".to_vec(), Value::Bytes(b"Linux".to_vec()));
        constants.insert(b"PHP_OS_FAMILY".to_vec(), Value::Bytes(b"Linux".to_vec()));
        constants.insert(b"PHP_SHLIB_SUFFIX".to_vec(), Value::Bytes(b"so".to_vec()));
        constants.insert(b"E_ALL".to_vec(), Value::Int(30719));
        constants.insert(b"LC_ALL".to_vec(), Value::Int(6));
        constants.insert(b"FILE_APPEND".to_vec(), Value::Int(8));
        constants.insert(b"JSON_HEX_TAG".to_vec(), Value::Int(JSON_HEX_TAG));
        constants.insert(
            b"JSON_UNESCAPED_SLASHES".to_vec(),
            Value::Int(JSON_UNESCAPED_SLASHES),
        );
        constants.insert(b"JSON_PRETTY_PRINT".to_vec(), Value::Int(JSON_PRETTY_PRINT));
        constants.insert(
            b"JSON_UNESCAPED_UNICODE".to_vec(),
            Value::Int(JSON_UNESCAPED_UNICODE),
        );
        constants.insert(
            b"JSON_THROW_ON_ERROR".to_vec(),
            Value::Int(JSON_THROW_ON_ERROR),
        );
        constants.insert(
            b"PREG_PATTERN_ORDER".to_vec(),
            Value::Int(PREG_PATTERN_ORDER),
        );
        constants.insert(b"PREG_SET_ORDER".to_vec(), Value::Int(PREG_SET_ORDER));
        constants.insert(
            b"PREG_OFFSET_CAPTURE".to_vec(),
            Value::Int(PREG_OFFSET_CAPTURE),
        );
        constants.insert(
            b"PREG_SPLIT_NO_EMPTY".to_vec(),
            Value::Int(PREG_SPLIT_NO_EMPTY),
        );
        constants.insert(
            b"PREG_SPLIT_DELIM_CAPTURE".to_vec(),
            Value::Int(PREG_SPLIT_DELIM_CAPTURE),
        );
        constants.insert(
            b"FILTER_VALIDATE_INT".to_vec(),
            Value::Int(FILTER_VALIDATE_INT),
        );
        constants.insert(
            b"FILTER_VALIDATE_BOOLEAN".to_vec(),
            Value::Int(FILTER_VALIDATE_BOOLEAN),
        );
        constants.insert(
            b"FILTER_VALIDATE_BOOL".to_vec(),
            Value::Int(FILTER_VALIDATE_BOOLEAN),
        );
        constants.insert(
            b"FILTER_VALIDATE_FLOAT".to_vec(),
            Value::Int(FILTER_VALIDATE_FLOAT),
        );
        constants.insert(
            b"FILTER_VALIDATE_URL".to_vec(),
            Value::Int(FILTER_VALIDATE_URL),
        );
        constants.insert(
            b"FILTER_VALIDATE_EMAIL".to_vec(),
            Value::Int(FILTER_VALIDATE_EMAIL),
        );
        constants.insert(
            b"FILTER_VALIDATE_IP".to_vec(),
            Value::Int(FILTER_VALIDATE_IP),
        );
        constants.insert(
            b"FILTER_SANITIZE_SPECIAL_CHARS".to_vec(),
            Value::Int(FILTER_SANITIZE_SPECIAL_CHARS),
        );
        constants.insert(
            b"FILTER_SANITIZE_NUMBER_INT".to_vec(),
            Value::Int(FILTER_SANITIZE_NUMBER_INT),
        );
        constants.insert(
            b"DATE_ATOM".to_vec(),
            Value::Bytes(b"Y-m-d\\TH:i:sP".to_vec()),
        );
        constants.insert(
            b"DATE_RFC3339".to_vec(),
            Value::Bytes(b"Y-m-d\\TH:i:sP".to_vec()),
        );
        constants.insert(
            b"DATE_ISO8601".to_vec(),
            Value::Bytes(b"Y-m-d\\TH:i:sO".to_vec()),
        );
        constants.insert(
            b"INFO_GENERAL".to_vec(),
            Value::Int(crate::phpinfo::INFO_GENERAL),
        );
        constants.insert(
            b"INFO_CREDITS".to_vec(),
            Value::Int(crate::phpinfo::INFO_CREDITS),
        );
        constants.insert(
            b"INFO_CONFIGURATION".to_vec(),
            Value::Int(crate::phpinfo::INFO_CONFIGURATION),
        );
        constants.insert(
            b"INFO_MODULES".to_vec(),
            Value::Int(crate::phpinfo::INFO_MODULES),
        );
        constants.insert(
            b"INFO_ENVIRONMENT".to_vec(),
            Value::Int(crate::phpinfo::INFO_ENVIRONMENT),
        );
        constants.insert(
            b"INFO_VARIABLES".to_vec(),
            Value::Int(crate::phpinfo::INFO_VARIABLES),
        );
        constants.insert(
            b"INFO_LICENSE".to_vec(),
            Value::Int(crate::phpinfo::INFO_LICENSE),
        );
        constants.insert(b"INFO_ALL".to_vec(), Value::Int(crate::phpinfo::INFO_ALL));
        Self {
            budget,
            heap,
            units: Vec::new(),
            fn_table: HashMap::new(),
            classes: HashMap::new(),
            autoloaders: Vec::new(),
            constants,
            superglobals,
            cli_args: Vec::new(),
            streams: HashMap::new(),
            next_stream_id: 1,
            last_json_error: 0,
            last_json_error_msg: "No error".to_string(),
            raw_request_body: Vec::new(),
            pdo: PdoRegistry::default(),
            http: HttpContext::default(),
            ob_stack: Vec::new(),
            shutdown_callbacks: Vec::new(),
            error_handlers: Vec::new(),
            default_timezone: "UTC".to_string(),
            last_pcre_error: 0,
            exiting: None,
            nested_return: None,
            included_files: HashSet::new(),
            steps: 0,
            suppress_depth: 0,
        }
    }

    pub(crate) fn write_output(
        &mut self,
        bytes: &[u8],
        host: &mut dyn Host,
    ) -> std::io::Result<()> {
        if let Some(buf) = self.ob_stack.last_mut() {
            buf.extend_from_slice(bytes);
            Ok(())
        } else {
            host.write_stdout(bytes)
        }
    }

    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    pub fn set_cli_args(&mut self, args: Vec<String>) {
        self.cli_args = args.clone();
        let mut argv_arr = PhpArray::new();
        for a in &args {
            argv_arr.push(Value::Bytes(a.as_bytes().to_vec()));
        }
        let argv_id = self.heap.alloc_array(argv_arr);
        if let Some(&srv_rid) = self.superglobals.get(b"_SERVER".as_slice())
            && let Value::Array(srv_id) = self.heap.ref_val(srv_rid).clone()
        {
            if let Some(old) = self
                .heap
                .array_mut(srv_id)
                .insert(ArrayKey::Bytes(b"argv".to_vec()), Value::Array(argv_id))
            {
                self.heap.release_value(&old);
            }
            if let Some(old) = self.heap.array_mut(srv_id).insert(
                ArrayKey::Bytes(b"argc".to_vec()),
                Value::Int(args.len() as i64),
            ) {
                self.heap.release_value(&old);
            }
        } else {
            self.heap.release_array(argv_id);
        }
    }

    pub fn set_superglobal_array(&mut self, name: &[u8], arr: PhpArray) {
        let aid = self.heap.alloc_array(arr);
        if let Some(&rid) = self.superglobals.get(name) {
            self.heap.set_ref_val(rid, Value::Array(aid));
        } else {
            let rid = self.heap.alloc_ref(Value::Array(aid));
            self.superglobals.insert(name.to_vec(), rid);
        }
    }

    pub fn read_superglobal_array(&self, name: &[u8]) -> Option<&PhpArray> {
        let &rid = self.superglobals.get(name)?;
        match self.heap.ref_val(rid) {
            Value::Array(aid) => Some(self.heap.array(*aid)),
            _ => None,
        }
    }

    pub fn set_raw_request_body(&mut self, body: Vec<u8>) {
        self.raw_request_body = body;
    }

    pub fn set_sapi(&mut self, sapi: &str) {
        self.constants
            .insert(b"PHP_SAPI".to_vec(), Value::Bytes(sapi.as_bytes().to_vec()));
    }

    pub fn http(&self) -> &HttpContext {
        &self.http
    }

    pub fn http_mut(&mut self) -> &mut HttpContext {
        &mut self.http
    }

    fn bind_frame_superglobals(
        &mut self,
        func_ref: FuncRef,
        regs: &mut [Value],
        include_cli_argv: bool,
    ) {
        let var_slots = self.chunk(func_ref).var_slots.clone();
        for (vname, slot) in var_slots {
            if let Some(&rid) = self.superglobals.get(&vname) {
                self.heap.retain_ref(rid);
                let old = std::mem::replace(&mut regs[slot.0 as usize], Value::Ref(rid));
                self.heap.release_value(&old);
            } else if include_cli_argv && vname == b"argv" && !self.cli_args.is_empty() {
                let mut arr = PhpArray::new();
                for a in &self.cli_args {
                    arr.push(Value::Bytes(a.as_bytes().to_vec()));
                }
                let aid = self.heap.alloc_array(arr);
                let old = std::mem::replace(&mut regs[slot.0 as usize], Value::Array(aid));
                self.heap.release_value(&old);
            } else if include_cli_argv && vname == b"argc" && !self.cli_args.is_empty() {
                let old = std::mem::replace(
                    &mut regs[slot.0 as usize],
                    Value::Int(self.cli_args.len() as i64),
                );
                self.heap.release_value(&old);
            }
        }
    }

    fn load_unit(&mut self, program: Program) -> Result<UnitId, Diagnostic> {
        verify_program(&program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;
        let unit = UnitId(self.units.len());
        if let Some(p) = &program.source_path {
            self.included_files.insert(p.clone());
        }
        // Register named non-method functions from this compilation unit.
        for (idx, chunk) in program.functions.iter().enumerate().skip(1) {
            if chunk.name != b"{closure}" && !chunk.name.windows(2).any(|w| w == b"::") {
                let lower: Vec<u8> = chunk.name.iter().map(u8::to_ascii_lowercase).collect();
                self.fn_table.insert(
                    lower,
                    FuncRef {
                        unit,
                        func: FuncId(idx as u32),
                    },
                );
            }
        }
        self.units.push(program);
        Ok(unit)
    }

    pub(crate) fn chunk(&self, fref: FuncRef) -> &FunctionChunk {
        &self.units[fref.unit.0].functions[fref.func.0 as usize]
    }

    pub fn execute(
        &mut self,
        program: &Program,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        let entry_unit = self.load_unit(program.clone())?;
        let entry_ref = FuncRef {
            unit: entry_unit,
            func: FuncId(0),
        };
        let mut main_regs = vec![Value::Undefined; self.chunk(entry_ref).register_count as usize];
        self.bind_frame_superglobals(entry_ref, &mut main_regs, true);
        let mut frames = vec![CallFrame {
            func_ref: entry_ref,
            regs: main_regs,
            pc: 0,
            return_dst: None,
            capture_nested_return: false,
            called_class: None,
            declaring_class: None,
            active_generator: None,
            ctor_return_obj: None,
            is_include: false,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        }];

        let result = self.run_until_depth(&mut frames, 0, host);

        // Execute registered shutdown callbacks cleanly before teardown.
        let shutdowns = std::mem::take(&mut self.shutdown_callbacks);
        for cb in shutdowns {
            let _ = self.invoke_callable_with_values(&mut frames, cb, Vec::new(), host);
        }
        // Flush any remaining active output buffers to host.
        let leftover_obs = std::mem::take(&mut self.ob_stack);
        for buf in leftover_obs {
            if !buf.is_empty() {
                let _ = host.write_stdout(&buf);
            }
        }
        let err_hs = std::mem::take(&mut self.error_handlers);
        for eh in err_hs {
            self.heap.release_value(&eh);
        }

        while let Some(frame) = frames.pop() {
            self.release_frame(frame);
            let _ = self.process_finalizers(&mut frames, host);
        }
        // Persist active HTTP session before releasing superglobals.
        if self.http.session_started {
            let sess_arr = self.read_superglobal_array(b"_SESSION");
            self.http.save_or_destroy_session(sess_arr, &self.heap);
        }
        // Release autoloaders, static properties, enum singletons, PDO handles, and superglobals.
        self.pdo.clear();
        let loaders = std::mem::take(&mut self.autoloaders);
        for cb in loaders {
            self.heap.release_value(&cb);
        }
        let class_statics: Vec<Value> = self
            .classes
            .values_mut()
            .flat_map(|c| {
                let mut vals: Vec<Value> = c.static_props.drain().map(|(_, v)| v).collect();
                vals.extend(c.constants.drain().map(|(_, (_, v))| v));
                vals.extend(c.enum_cases.drain(..).map(|(_, _, oid)| Value::Object(oid)));
                vals
            })
            .collect();
        for v in class_statics {
            self.heap.release_value(&v);
        }
        let sgs = std::mem::take(&mut self.superglobals);
        for (_, rid) in sgs {
            self.heap.release_ref(rid);
        }
        self.streams.clear();
        if let Some(v) = self.nested_return.take() {
            self.heap.release_value(&v);
        }
        let _ = self.process_finalizers(&mut frames, host);
        // Final cycle sweep on shutdown.
        let _ = self.run_cycle_gc(&mut frames, host);
        result
    }

    /// Execute VM loop until call stack shrinks to `stop_depth` (or exit/halt/error).
    fn run_until_depth(
        &mut self,
        frames: &mut Vec<CallFrame>,
        stop_depth: usize,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        loop {
            if let Some(code) = self.exiting {
                while frames.len() > stop_depth {
                    let popped = frames.pop().expect("active frame");
                    self.release_frame(popped);
                }
                return Ok(ExecOutcome {
                    exit_code: code,
                    steps_executed: self.steps,
                });
            }
            if self.heap.has_pending_finalizers() {
                self.process_finalizers(frames, host)?;
            }
            if frames.len() <= stop_depth {
                return Ok(ExecOutcome {
                    exit_code: 0,
                    steps_executed: self.steps,
                });
            }

            let func_ref = frames.last().unwrap().func_ref;
            let instr_len = self.chunk(func_ref).instructions.len();
            if frames.last().unwrap().pc >= instr_len {
                let finished = frames.pop().expect("non-empty frames");
                let ret_dst = finished.return_dst;
                let default_ret = if finished.is_include {
                    Value::Int(1)
                } else {
                    Value::Null
                };
                if let Some(gid) = finished.active_generator {
                    self.heap.generator_mut(gid).status = GeneratorStatus::Closed;
                }
                self.release_frame(finished);
                if let Some(dst) = ret_dst
                    && !frames.is_empty()
                {
                    self.write_temp(frames, dst, default_ret);
                }
                continue;
            }

            if self.steps >= self.budget.max_steps {
                return Err(Diagnostic::limit_exceeded(format!(
                    "execution step limit ({}) exceeded",
                    self.budget.max_steps
                )));
            }
            self.steps += 1;

            let instr_pc = frames.last().unwrap().pc;
            frames.last_mut().unwrap().pc += 1;
            let instr = self.chunk(func_ref).instructions[instr_pc];
            let line = self.chunk(func_ref).line_map.get(instr_pc).copied();
            let unit_id = func_ref.unit;

            match instr {
                Instruction::LoadConst { dst, constant } => {
                    let val = self.units[unit_id.0].constants[constant.0 as usize].to_value();
                    self.write_temp(frames, dst, val);
                }
                Instruction::ReadConst { dst, name } => {
                    let cname = self.const_bytes(unit_id, name).to_vec();
                    let val = if let Some(v) = self.constants.get(&cname).cloned() {
                        self.heap.retain_value(&v);
                        v
                    } else {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!("Undefined constant \"{}\"", String::from_utf8_lossy(&cname)),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    };
                    self.write_temp(frames, dst, val);
                }
                Instruction::Move { dst, src } => {
                    let val = self.read_deref(frames, src);
                    self.write_temp(frames, dst, val);
                }
                Instruction::AssignVar { dst, slot, src } => {
                    let val = self.read_deref(frames, src);
                    self.assign_var_slot(frames, slot, val.clone());
                    self.heap.retain_value(&val);
                    self.write_temp(frames, dst, val);
                }
                Instruction::BindVarRef { dst_slot, src_slot } => {
                    let ref_id = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(ref_id);
                    self.rebind_slot(frames, dst_slot, Value::Ref(ref_id));
                }
                Instruction::ReadVar { dst, slot, name } => {
                    let is_undef = matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
                        Value::Undefined
                    );
                    if is_undef {
                        if self.suppress_depth == 0 {
                            let var_name = String::from_utf8_lossy(self.const_bytes(unit_id, name))
                                .into_owned();
                            let warn = Diagnostic::warning(
                                format!("Undefined variable ${var_name}"),
                                self.units[unit_id.0].source_path.clone(),
                                line,
                            );
                            let _ = host.write_stderr(&warn.format_cli());
                        }
                        self.write_temp(frames, dst, Value::Null);
                    } else {
                        let val = self.read_deref(frames, slot);
                        self.write_temp(frames, dst, val);
                    }
                }
                Instruction::IssetVar { dst, slot } => {
                    let set = !matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
                        Value::Undefined | Value::Null
                    );
                    self.write_temp(frames, dst, Value::Bool(set));
                }
                Instruction::IssetArrayPath {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let keys = self.collect_keys(frames, key_start, key_count);
                    let mut cur = self.read_deref(frames, base_slot);
                    let mut found = true;
                    for k in keys {
                        match cur {
                            Value::Array(id) => {
                                let next = self.heap.array(id).get(&k).cloned();
                                self.heap.release_array(id);
                                match next {
                                    Some(v) => cur = self.heap.clone_deref(&v),
                                    None => {
                                        cur = Value::Null;
                                        found = false;
                                        break;
                                    }
                                }
                            }
                            other => {
                                self.heap.release_value(&other);
                                cur = Value::Null;
                                found = false;
                                break;
                            }
                        }
                    }
                    let is_set = found && !matches!(cur, Value::Undefined | Value::Null);
                    self.heap.release_value(&cur);
                    self.write_temp(frames, dst, Value::Bool(is_set));
                }
                Instruction::EmptyVar { dst, slot } => {
                    let is_empty =
                        !frames.last().unwrap().regs[slot.0 as usize].to_bool(&self.heap);
                    self.write_temp(frames, dst, Value::Bool(is_empty));
                }
                Instruction::UnsetVar { slot } => {
                    self.rebind_slot(frames, slot, Value::Undefined);
                }
                Instruction::NewArray { dst } => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.write_temp(frames, dst, Value::Array(id));
                }
                Instruction::ArrayPush { arr, val } => {
                    let v = self.read_deref(frames, val);
                    let arr_id = match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[arr.0 as usize])
                    {
                        Value::Array(id) => *id,
                        _ => unreachable!("ArrayPush expects array"),
                    };
                    self.heap.array_mut(arr_id).push(v);
                }
                Instruction::ArrayInitSet { arr, key, val } => {
                    let key_val = self.read_deref(frames, key);
                    let k = ArrayKey::from_value(&key_val);
                    self.heap.release_value(&key_val);
                    let v = self.read_deref(frames, val);
                    let arr_id = match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[arr.0 as usize])
                    {
                        Value::Array(id) => *id,
                        _ => unreachable!("ArrayInitSet expects array"),
                    };
                    if let Some(old) = self.heap.array_mut(arr_id).insert(k, v) {
                        self.heap.release_value(&old);
                    }
                }
                Instruction::ArrayGet { dst, arr, key } => {
                    let arr_val = self.read_deref(frames, arr);
                    let key_val = self.read_deref(frames, key);
                    let res = match &arr_val {
                        Value::Array(id) => {
                            let k = ArrayKey::from_value(&key_val);
                            match self.heap.array(*id).get(&k).cloned() {
                                Some(slot_val) => self.heap.clone_deref(&slot_val),
                                None => Value::Null,
                            }
                        }
                        Value::Bytes(b) => {
                            let idx = key_val.to_int(&self.heap);
                            let resolved = if idx < 0 {
                                (b.len() as i64 + idx) as usize
                            } else {
                                idx as usize
                            };
                            b.get(resolved).map_or_else(
                                || Value::Bytes(Vec::new()),
                                |&ch| Value::Bytes(vec![ch]),
                            )
                        }
                        Value::Object(oid) => {
                            let cname = self.heap.object(*oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if let Some(m) = self
                                .classes
                                .get(&ckey)
                                .and_then(|c| c.methods.get(b"offsetget".as_slice()).cloned())
                            {
                                self.heap.retain_value(&key_val);
                                self.invoke_method_returning_value(
                                    frames,
                                    m,
                                    Some(*oid),
                                    cname,
                                    vec![key_val.clone()],
                                    host,
                                )?
                            } else {
                                Value::Null
                            }
                        }
                        _ => Value::Null,
                    };
                    self.heap.release_value(&arr_val);
                    self.heap.release_value(&key_val);
                    self.write_temp(frames, dst, res);
                }
                Instruction::ArrayPathAssign {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    append,
                    val,
                } => {
                    let keys = self.collect_keys(frames, key_start, key_count);
                    let new_val = self.read_deref(frames, val);
                    self.heap.retain_value(&new_val);
                    self.array_path_assign(frames, base_slot, &keys, append, new_val.clone());
                    self.write_temp(frames, dst, new_val);
                }
                Instruction::ArrayPathUpdate {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    inc,
                    pre,
                } => {
                    let keys = self.collect_keys(frames, key_start, key_count);
                    let out = self.array_path_update(frames, base_slot, &keys, inc, pre);
                    self.write_temp(frames, dst, out);
                }
                Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let keys = self.collect_keys(frames, key_start, key_count);
                    let ref_id = self.ensure_array_elem_ref(frames, base_slot, &keys);
                    self.heap.retain_ref(ref_id);
                    self.rebind_slot(frames, dst_slot, Value::Ref(ref_id));
                }
                Instruction::ArrayPathUnset {
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let keys = self.collect_keys(frames, key_start, key_count);
                    self.array_path_unset(frames, base_slot, &keys);
                }
                Instruction::ForeachBegin { src, by_ref } => {
                    let target = if by_ref {
                        let id = self.separate_var_array_clean(frames, src);
                        self.heap.retain_array(id);
                        ForeachTarget::Array {
                            array_id: id,
                            pos: 0,
                        }
                    } else {
                        let val = self.read_deref(frames, src);
                        match val {
                            Value::Array(id) => ForeachTarget::Array {
                                array_id: id,
                                pos: 0,
                            },
                            Value::Generator(gid) => ForeachTarget::Generator {
                                gen_id: gid,
                                started: false,
                            },
                            Value::Object(oid) => {
                                let cname = self.heap.object(oid).class_name.clone();
                                let ckey = normalize_class_name(&cname);
                                let get_iter = self.classes.get(&ckey).and_then(|c| {
                                    c.methods.get(b"getiterator".as_slice()).cloned()
                                });
                                if let Some(m) = get_iter {
                                    let it = self.invoke_method_returning_value(
                                        frames,
                                        m,
                                        Some(oid),
                                        cname,
                                        Vec::new(),
                                        host,
                                    )?;
                                    self.heap.release_object(oid);
                                    match it {
                                        Value::Array(aid) => ForeachTarget::Array {
                                            array_id: aid,
                                            pos: 0,
                                        },
                                        Value::Generator(gid) => ForeachTarget::Generator {
                                            gen_id: gid,
                                            started: false,
                                        },
                                        other => {
                                            self.heap.release_value(&other);
                                            ForeachTarget::Array {
                                                array_id: self.heap.alloc_array(PhpArray::new()),
                                                pos: 0,
                                            }
                                        }
                                    }
                                } else {
                                    // Iterate public/instance properties of the object.
                                    let snap = self.heap.object(oid).clone();
                                    let mut arr = PhpArray::new();
                                    for k in &snap.prop_order {
                                        if let Some(v) = snap.props.get(k)
                                            && !matches!(v, Value::Undefined)
                                        {
                                            let cv = self.heap.clone_deref(v);
                                            arr.insert(ArrayKey::Bytes(k.clone()), cv);
                                        }
                                    }
                                    self.heap.release_object(oid);
                                    ForeachTarget::Array {
                                        array_id: self.heap.alloc_array(arr),
                                        pos: 0,
                                    }
                                }
                            }
                            other => {
                                self.heap.release_value(&other);
                                let empty = self.heap.alloc_array(PhpArray::new());
                                ForeachTarget::Array {
                                    array_id: empty,
                                    pos: 0,
                                }
                            }
                        }
                    };
                    frames.last_mut().unwrap().foreach_stack.push(target);
                }
                Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    by_ref,
                    end_target,
                } => {
                    let is_gen = matches!(
                        frames.last().unwrap().foreach_stack.last(),
                        Some(ForeachTarget::Generator { .. })
                    );
                    if is_gen {
                        let (gid, already_started) =
                            match frames.last_mut().unwrap().foreach_stack.last_mut().unwrap() {
                                ForeachTarget::Generator { gen_id, started } => {
                                    let was = *started;
                                    *started = true;
                                    (*gen_id, was)
                                }
                                _ => unreachable!(),
                            };
                        if !already_started {
                            if self.heap.generator(gid).status == GeneratorStatus::Created {
                                self.resume_generator(frames, gid, Value::Null, host)?;
                            }
                        } else if self.heap.generator(gid).status == GeneratorStatus::Suspended {
                            self.resume_generator(frames, gid, Value::Null, host)?;
                        }
                        if self.heap.generator(gid).status != GeneratorStatus::Suspended {
                            let popped = frames.last_mut().unwrap().foreach_stack.pop().unwrap();
                            if let ForeachTarget::Generator { gen_id, .. } = popped {
                                self.heap.release_generator(gen_id);
                            }
                            frames.last_mut().unwrap().pc = end_target as usize;
                        } else {
                            let k = self.heap.generator(gid).current_key.clone();
                            let v = self.heap.generator(gid).current_val.clone();
                            self.heap.retain_value(&k);
                            self.heap.retain_value(&v);
                            if let Some(ks) = key_slot {
                                self.assign_var_slot(frames, ks, k);
                            } else {
                                self.heap.release_value(&k);
                            }
                            self.assign_var_slot(frames, val_slot, v);
                        }
                        continue;
                    }

                    let next_item = {
                        let state = frames
                            .last_mut()
                            .unwrap()
                            .foreach_stack
                            .last_mut()
                            .expect("active foreach");
                        let ForeachTarget::Array { array_id, pos } = state else {
                            unreachable!()
                        };
                        let arr = self.heap.array(*array_id);
                        let entries = arr.raw_entries();
                        while *pos < entries.len() && entries[*pos].is_none() {
                            *pos += 1;
                        }
                        if *pos >= entries.len() {
                            None
                        } else {
                            let idx = *pos;
                            *pos += 1;
                            Some((*array_id, idx))
                        }
                    };

                    match next_item {
                        None => {
                            let popped = frames
                                .last_mut()
                                .unwrap()
                                .foreach_stack
                                .pop()
                                .expect("active foreach");
                            if let ForeachTarget::Array { array_id, .. } = popped {
                                self.heap.release_array(array_id);
                            }
                            frames.last_mut().unwrap().pc = end_target as usize;
                        }
                        Some((array_id, idx)) => {
                            let key_val = self
                                .heap
                                .array(array_id)
                                .entry_at(idx)
                                .expect("live entry")
                                .0
                                .to_value();
                            if let Some(ks) = key_slot {
                                self.assign_var_slot(frames, ks, key_val);
                            }
                            if by_ref {
                                let ref_id = self.ensure_array_pos_ref(array_id, idx);
                                self.heap.retain_ref(ref_id);
                                self.rebind_slot(frames, val_slot, Value::Ref(ref_id));
                            } else {
                                let slot_val = self
                                    .heap
                                    .array(array_id)
                                    .entry_at(idx)
                                    .expect("live entry")
                                    .1
                                    .clone();
                                let val = self.heap.clone_deref(&slot_val);
                                self.assign_var_slot(frames, val_slot, val);
                            }
                        }
                    }
                }
                Instruction::ForeachEnd => {
                    if let Some(popped) = frames.last_mut().unwrap().foreach_stack.pop() {
                        match popped {
                            ForeachTarget::Array { array_id, .. } => {
                                self.heap.release_array(array_id);
                            }
                            ForeachTarget::Generator { gen_id, .. } => {
                                self.heap.release_generator(gen_id);
                            }
                        }
                    }
                }
                Instruction::Add { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_add(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Sub { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_sub(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Mul { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_mul(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Div { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_div(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, unit_id, line);
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::Mod { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_mod(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, unit_id, line);
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::Pow { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let lv = f.regs[lhs.0 as usize].to_float(&self.heap);
                    let rv = f.regs[rhs.0 as usize].to_float(&self.heap);
                    let res = lv.powf(rv);
                    let out = if res.fract() == 0.0
                        && res >= i64::MIN as f64
                        && res <= i64::MAX as f64
                        && matches!(
                            (
                                self.heap.deref_value(&f.regs[lhs.0 as usize]),
                                self.heap.deref_value(&f.regs[rhs.0 as usize])
                            ),
                            (Value::Int(_), Value::Int(e)) if *e >= 0
                        ) {
                        Value::Int(res as i64)
                    } else {
                        Value::Float(res)
                    };
                    self.write_temp(frames, dst, out);
                }
                Instruction::BitAnd { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l & r));
                }
                Instruction::BitOr { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l | r));
                }
                Instruction::BitXor { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l ^ r));
                }
                Instruction::ShiftLeft { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    let out = if !(0..64).contains(&r) {
                        0
                    } else {
                        l.wrapping_shl(r as u32)
                    };
                    self.write_temp(frames, dst, Value::Int(out));
                }
                Instruction::ShiftRight { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    let out = if r < 0 {
                        0
                    } else if r >= 64 {
                        if l < 0 { -1 } else { 0 }
                    } else {
                        l.wrapping_shr(r as u32)
                    };
                    self.write_temp(frames, dst, Value::Int(out));
                }
                Instruction::Spaceship { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let ord =
                        match f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap) {
                            Some(Ordering::Less) => -1,
                            Some(Ordering::Greater) => 1,
                            _ => 0,
                        };
                    self.write_temp(frames, dst, Value::Int(ord));
                }
                Instruction::Concat { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res =
                        f.regs[lhs.0 as usize].php_concat(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Plus { dst, src } => {
                    let res = frames.last().unwrap().regs[src.0 as usize].php_plus(&self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Neg { dst, src } => {
                    let res = frames.last().unwrap().regs[src.0 as usize].php_neg(&self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Not { dst, src } => {
                    let res = Value::Bool(
                        !frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::BitNot { dst, src } => {
                    let n = frames.last().unwrap().regs[src.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(!n));
                }
                Instruction::CastInt { dst, src } => {
                    let n = frames.last().unwrap().regs[src.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(n));
                }
                Instruction::CastFloat { dst, src } => {
                    let f = frames.last().unwrap().regs[src.0 as usize].to_float(&self.heap);
                    self.write_temp(frames, dst, Value::Float(f));
                }
                Instruction::CastString { dst, src } => {
                    let raw = self.read_deref(frames, src);
                    let b = if let Value::Object(oid) = &raw {
                        let cname = self.heap.object(*oid).class_name.clone();
                        let ckey = normalize_class_name(&cname);
                        if let Some(m) = self
                            .classes
                            .get(&ckey)
                            .and_then(|c| c.methods.get(b"__tostring".as_slice()).cloned())
                        {
                            let s = self.invoke_method_returning_value(
                                frames,
                                m,
                                Some(*oid),
                                cname,
                                Vec::new(),
                                host,
                            )?;
                            let out = s.to_echo_bytes(&self.heap);
                            self.heap.release_value(&s);
                            out
                        } else {
                            raw.to_echo_bytes(&self.heap)
                        }
                    } else {
                        raw.to_echo_bytes(&self.heap)
                    };
                    self.heap.release_value(&raw);
                    self.write_temp(frames, dst, Value::Bytes(b));
                }
                Instruction::CastBool { dst, src } => {
                    let b = frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap);
                    self.write_temp(frames, dst, Value::Bool(b));
                }
                Instruction::CastArray { dst, src } => {
                    let v = self.read_deref(frames, src);
                    let out = match v {
                        Value::Array(id) => Value::Array(id),
                        Value::Null | Value::Undefined => {
                            Value::Array(self.heap.alloc_array(PhpArray::new()))
                        }
                        Value::Object(oid) => {
                            let orig = self.heap.object(oid).clone();
                            let mut arr = PhpArray::new();
                            for k in &orig.prop_order {
                                if let Some(pv) = orig.props.get(k) {
                                    let cv = self.heap.clone_deref(pv);
                                    arr.insert(ArrayKey::Bytes(k.clone()), cv);
                                }
                            }
                            self.heap.release_object(oid);
                            Value::Array(self.heap.alloc_array(arr))
                        }
                        other => {
                            let mut arr = PhpArray::new();
                            arr.push(other);
                            Value::Array(self.heap.alloc_array(arr))
                        }
                    };
                    self.write_temp(frames, dst, out);
                }
                Instruction::CastObject { dst, src } => {
                    let v = self.read_deref(frames, src);
                    let out = match v {
                        Value::Object(oid) => Value::Object(oid),
                        Value::Array(aid) => {
                            let entries: Vec<(ArrayKey, Value)> = self
                                .heap
                                .array(aid)
                                .raw_entries()
                                .iter()
                                .flatten()
                                .cloned()
                                .collect();
                            let mut prop_order = Vec::new();
                            let mut props = HashMap::new();
                            for (k, ev) in entries {
                                let pname = match k {
                                    ArrayKey::Int(n) => n.to_string().into_bytes(),
                                    ArrayKey::Bytes(b) => b,
                                };
                                let cv = self.heap.clone_deref(&ev);
                                prop_order.push(pname.clone());
                                props.insert(pname, cv);
                            }
                            self.heap.release_array(aid);
                            let oid = self.heap.alloc_object(ObjectInstance {
                                class_name: b"stdClass".to_vec(),
                                prop_order,
                                props,
                                destroyed: false,
                            });
                            Value::Object(oid)
                        }
                        other => {
                            let mut props = HashMap::new();
                            let mut prop_order = Vec::new();
                            if !matches!(other, Value::Null | Value::Undefined) {
                                prop_order.push(b"scalar".to_vec());
                                props.insert(b"scalar".to_vec(), other);
                            }
                            let oid = self.heap.alloc_object(ObjectInstance {
                                class_name: b"stdClass".to_vec(),
                                prop_order,
                                props,
                                destroyed: false,
                            });
                            Value::Object(oid)
                        }
                    };
                    self.write_temp(frames, dst, out);
                }
                Instruction::DefineConst { name, val } => {
                    let cname = self.const_bytes(unit_id, name).to_vec();
                    let v = self.read_deref(frames, val);
                    if let Some(old) = self.constants.insert(cname, v) {
                        self.heap.release_value(&old);
                    }
                }
                Instruction::ToBool { dst, src } => {
                    let res = Value::Bool(
                        frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Eq { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Neq { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Identical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::NotIdentical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Lt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Less),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Lte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Less | Ordering::Equal)
                    ));
                    self.write_temp(frames, dst, res);
                }
                Instruction::Gt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Greater),
                    );
                    self.write_temp(frames, dst, res);
                }
                Instruction::Gte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Greater | Ordering::Equal)
                    ));
                    self.write_temp(frames, dst, res);
                }
                Instruction::IncVar { dst, slot, pre } => {
                    let old = self.read_deref(frames, slot);
                    let old_norm = if matches!(old, Value::Undefined) {
                        Value::Null
                    } else {
                        old
                    };
                    let next = old_norm.php_inc(&self.heap);
                    self.assign_var_slot(frames, slot, next.clone());
                    let out = if pre {
                        self.heap.retain_value(&next);
                        self.heap.release_value(&old_norm);
                        next
                    } else {
                        old_norm
                    };
                    self.write_temp(frames, dst, out);
                }
                Instruction::DecVar { dst, slot, pre } => {
                    let old = self.read_deref(frames, slot);
                    let old_norm = if matches!(old, Value::Undefined) {
                        Value::Null
                    } else {
                        old
                    };
                    let next = old_norm.php_dec(&self.heap);
                    self.assign_var_slot(frames, slot, next.clone());
                    let out = if pre {
                        self.heap.retain_value(&next);
                        self.heap.release_value(&old_norm);
                        next
                    } else {
                        old_norm
                    };
                    self.write_temp(frames, dst, out);
                }
                Instruction::Jump { target } => {
                    frames.last_mut().unwrap().pc = target as usize;
                }
                Instruction::JumpIfFalse { cond, target } => {
                    if !frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                Instruction::JumpIfTrue { cond, target } => {
                    if frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                Instruction::DeclareClass { class_idx } => {
                    self.register_class(frames, unit_id, class_idx, host, line)?;
                }
                Instruction::NewObject {
                    dst,
                    class_name,
                    class_reg,
                    call_spec,
                } => {
                    let raw_name = if let Some(cn) = class_name {
                        self.const_bytes(unit_id, cn).to_vec()
                    } else if let Some(cr) = class_reg {
                        let v = self.read_deref(frames, cr);
                        let b = v.to_echo_bytes(&self.heap);
                        self.heap.release_value(&v);
                        b.strip_prefix(b"\\").unwrap_or(&b).to_vec()
                    } else {
                        Vec::new()
                    };
                    let resolved = self.resolve_runtime_class_keyword(frames, &raw_name);
                    let spec = self.chunk(func_ref).call_specs[call_spec as usize].clone();
                    let strict = self.chunk(func_ref).strict_types;

                    // Built-in exception classes (`Exception`, `RuntimeException`, `TypeError`, etc.)
                    if is_builtin_exception_class(&resolved) {
                        let msg = if let Some(first) = spec.args.first() {
                            let mv = self.read_deref(frames, first.reg);
                            let bytes = mv.to_echo_bytes(&self.heap);
                            self.heap.release_value(&mv);
                            bytes
                        } else {
                            Vec::new()
                        };
                        let eid = self.heap.alloc_exception(ExceptionObject {
                            class_name: resolved,
                            message: msg,
                            code: b"0".to_vec(),
                            file: self.units[unit_id.0].source_path.clone(),
                            line: line.unwrap_or(0),
                        });
                        self.write_temp(frames, dst, Value::Exception(eid));
                        continue;
                    }

                    // Built-in SPL / Reflection / stdClass objects
                    if let Some(outcome) = self.try_construct_builtin_object(
                        &resolved, &spec, frames, host, unit_id, line,
                    )? {
                        match outcome {
                            BuiltinOutcome::Value(v) => self.write_temp(frames, dst, v),
                            BuiltinOutcome::Throw(exc) => {
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        continue;
                    }

                    if !self.ensure_class_loaded(frames, &resolved, host)? {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!("Class \"{}\" not found", String::from_utf8_lossy(&resolved)),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }

                    let key = normalize_class_name(&resolved);
                    let cdef = self.classes.get(&key).expect("class loaded").clone();
                    if matches!(
                        cdef.kind,
                        ClassKind::AbstractClass
                            | ClassKind::Interface
                            | ClassKind::Trait
                            | ClassKind::Enum
                    ) {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!(
                                "Cannot instantiate abstract/interface/trait/enum \"{}\"",
                                String::from_utf8_lossy(&cdef.name)
                            ),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }

                    let mut prop_order = Vec::new();
                    let mut props = HashMap::new();
                    for p in &cdef.properties {
                        if !p.is_static {
                            prop_order.push(p.name.clone());
                            let val = p.default_value.clone();
                            self.heap.retain_value(&val);
                            props.insert(p.name.clone(), val);
                        }
                    }
                    let oid = self.heap.alloc_object(ObjectInstance {
                        class_name: cdef.name.clone(),
                        prop_order,
                        props,
                        destroyed: false,
                    });

                    if let Some(ctor) = cdef.methods.get(b"__construct".as_slice()).cloned() {
                        if !self.can_access(frames, &ctor.owner_class, ctor.visibility) {
                            self.heap.release_object(oid);
                            let exc = self.alloc_exc(
                                b"Error",
                                format!(
                                    "Call to private/protected {}::__construct()",
                                    String::from_utf8_lossy(&ctor.owner_class)
                                ),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            continue;
                        }
                        match self.push_user_call(
                            frames,
                            ctor.func_ref,
                            None,
                            Some(oid),
                            Some(cdef.name.clone()),
                            Some(ctor.owner_class.clone()),
                            Some(oid),
                            &spec,
                            unit_id,
                            dst,
                            strict,
                            line,
                        ) {
                            Ok(()) => {}
                            Err(exc) => {
                                self.heap.release_object(oid);
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                    } else {
                        self.write_temp(frames, dst, Value::Object(oid));
                    }
                }
                Instruction::CloneObj { dst, src } => {
                    let val = self.read_deref(frames, src);
                    match val {
                        Value::Object(oid) => {
                            let orig = self.heap.object(oid).clone();
                            let mut new_props = HashMap::with_capacity(orig.props.len());
                            for (k, v) in &orig.props {
                                let cloned_v = self.heap.clone_deref(v);
                                new_props.insert(k.clone(), cloned_v);
                            }
                            let new_oid = self.heap.alloc_object(ObjectInstance {
                                class_name: orig.class_name.clone(),
                                prop_order: orig.prop_order,
                                props: new_props,
                                destroyed: false,
                            });
                            self.heap.release_object(oid);

                            let key = normalize_class_name(&orig.class_name);
                            let clone_m = self
                                .classes
                                .get(&key)
                                .and_then(|c| c.methods.get(b"__clone".as_slice()).cloned());
                            if let Some(m) = clone_m {
                                let empty_spec = CallSpec { args: Vec::new() };
                                if let Err(exc) = self.push_user_call(
                                    frames,
                                    m.func_ref,
                                    None,
                                    Some(new_oid),
                                    Some(orig.class_name),
                                    Some(m.owner_class),
                                    Some(new_oid),
                                    &empty_spec,
                                    unit_id,
                                    dst,
                                    false,
                                    line,
                                ) {
                                    self.heap.release_object(new_oid);
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else {
                                self.write_temp(frames, dst, Value::Object(new_oid));
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.alloc_exc(
                                b"Error",
                                "__clone method called on non-object".to_string(),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::PropGet { dst, obj, prop } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = self.const_bytes(unit_id, prop).to_vec();
                    match obj_val {
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if let Some(pdef) = self.find_prop_def(&ckey, &prop_name)
                                && !self.can_access(frames, &pdef.owner_class, pdef.visibility)
                            {
                                self.heap.release_object(oid);
                                let exc = self.alloc_exc(
                                    b"Error",
                                    format!(
                                        "Cannot access private/protected property {}::${}",
                                        String::from_utf8_lossy(&pdef.owner_class),
                                        String::from_utf8_lossy(&prop_name)
                                    ),
                                    unit_id,
                                    line,
                                );
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            }
                            let found = self.heap.object(oid).props.get(&prop_name).cloned();
                            match found {
                                Some(Value::Undefined) => {
                                    self.heap.release_object(oid);
                                    let exc = self.alloc_exc(
                                        b"Error",
                                        format!(
                                            "Typed property {}::${} must not be accessed before initialization",
                                            String::from_utf8_lossy(&cname),
                                            String::from_utf8_lossy(&prop_name)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                                Some(v) => {
                                    let res = self.heap.clone_deref(&v);
                                    self.heap.release_object(oid);
                                    self.write_temp(frames, dst, res);
                                }
                                None => {
                                    // Check magic `__get($name)`.
                                    let magic = self
                                        .classes
                                        .get(&ckey)
                                        .and_then(|c| c.methods.get(b"__get".as_slice()).cloned());
                                    if let Some(m) = magic {
                                        let res = self.invoke_magic_with_values(
                                            frames,
                                            m,
                                            oid,
                                            cname,
                                            vec![Value::Bytes(prop_name)],
                                            host,
                                        )?;
                                        self.heap.release_object(oid);
                                        self.write_temp(frames, dst, res);
                                    } else {
                                        self.heap.release_object(oid);
                                        self.write_temp(frames, dst, Value::Null);
                                    }
                                }
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            self.write_temp(frames, dst, Value::Null);
                        }
                    }
                }
                Instruction::PropSet {
                    dst,
                    obj,
                    prop,
                    val,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = self.const_bytes(unit_id, prop).to_vec();
                    let new_val = self.read_deref(frames, val);
                    match obj_val {
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if self
                                .classes
                                .get(&ckey)
                                .is_some_and(|c| c.kind == ClassKind::Enum)
                            {
                                self.heap.release_value(&new_val);
                                self.heap.release_object(oid);
                                let exc = self.alloc_exc(
                                    b"Error",
                                    format!(
                                        "Cannot modify readonly property {}::${}",
                                        String::from_utf8_lossy(&cname),
                                        String::from_utf8_lossy(&prop_name)
                                    ),
                                    unit_id,
                                    line,
                                );
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            }
                            let pdef = self.find_prop_def(&ckey, &prop_name);
                            if let Some(pd) = &pdef {
                                if pd.is_readonly
                                    && self
                                        .heap
                                        .object(oid)
                                        .props
                                        .get(&prop_name)
                                        .is_some_and(|cur| !matches!(cur, Value::Undefined))
                                {
                                    self.heap.release_value(&new_val);
                                    self.heap.release_object(oid);
                                    let exc = self.alloc_exc(
                                        b"Error",
                                        format!(
                                            "Cannot modify readonly property {}::${}",
                                            String::from_utf8_lossy(&cname),
                                            String::from_utf8_lossy(&prop_name)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    continue;
                                }
                                if !self.can_access(frames, &pd.owner_class, pd.visibility) {
                                    self.heap.release_value(&new_val);
                                    self.heap.release_object(oid);
                                    let exc = self.alloc_exc(
                                        b"Error",
                                        format!(
                                            "Cannot access private/protected property {}::${}",
                                            String::from_utf8_lossy(&pd.owner_class),
                                            String::from_utf8_lossy(&prop_name)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    continue;
                                }
                                if let Some(hint) = &pd.type_hint {
                                    let strict = self.chunk(func_ref).strict_types;
                                    match check_or_coerce_type(&new_val, hint, strict, &self.heap) {
                                        Ok(coerced) => {
                                            self.heap.retain_value(&coerced);
                                            self.heap.release_value(&new_val);
                                            self.heap.retain_value(&coerced);
                                            let old = self
                                                .heap
                                                .object_mut(oid)
                                                .props
                                                .insert(prop_name, coerced.clone());
                                            if let Some(ov) = old {
                                                self.heap.release_value(&ov);
                                            }
                                            self.heap.release_object(oid);
                                            self.write_temp(frames, dst, coerced);
                                            continue;
                                        }
                                        Err(msg) => {
                                            self.heap.release_value(&new_val);
                                            self.heap.release_object(oid);
                                            let exc = self.alloc_exc(
                                                b"TypeError",
                                                format!(
                                                    "Cannot assign to property {}::${}: {msg}",
                                                    String::from_utf8_lossy(&cname),
                                                    String::from_utf8_lossy(&prop_name)
                                                ),
                                                unit_id,
                                                line,
                                            );
                                            self.throw_exception(
                                                frames, exc, instr_pc, stop_depth,
                                            )?;
                                            continue;
                                        }
                                    }
                                }
                            } else if !self.heap.object(oid).props.contains_key(&prop_name)
                                && let Some(m) = self
                                    .classes
                                    .get(&ckey)
                                    .and_then(|c| c.methods.get(b"__set".as_slice()).cloned())
                            {
                                self.heap.retain_value(&new_val);
                                let _ = self.invoke_magic_with_values(
                                    frames,
                                    m,
                                    oid,
                                    cname,
                                    vec![Value::Bytes(prop_name), new_val.clone()],
                                    host,
                                )?;
                                self.heap.release_object(oid);
                                self.write_temp(frames, dst, new_val);
                                continue;
                            }

                            let inst = self.heap.object_mut(oid);
                            if !inst.props.contains_key(&prop_name) {
                                inst.prop_order.push(prop_name.clone());
                            }
                            self.heap.retain_value(&new_val);
                            let old = self
                                .heap
                                .object_mut(oid)
                                .props
                                .insert(prop_name, new_val.clone());
                            if let Some(ov) = old {
                                self.heap.release_value(&ov);
                            }
                            self.heap.release_object(oid);
                            self.write_temp(frames, dst, new_val);
                        }
                        other => {
                            self.heap.release_value(&other);
                            self.heap.release_value(&new_val);
                            self.write_temp(frames, dst, Value::Null);
                        }
                    }
                }
                Instruction::PropUpdate {
                    dst,
                    obj,
                    prop,
                    inc,
                    pre,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = self.const_bytes(unit_id, prop).to_vec();
                    if let Value::Object(oid) = obj_val {
                        let cur = self.heap.object(oid).props.get(&prop_name).cloned();
                        let old = cur
                            .as_ref()
                            .map_or(Value::Null, |v| self.heap.clone_deref(v));
                        let next = if inc {
                            old.php_inc(&self.heap)
                        } else {
                            old.php_dec(&self.heap)
                        };
                        let out = if pre {
                            self.heap.retain_value(&next);
                            self.heap.release_value(&old);
                            next.clone()
                        } else {
                            old
                        };
                        if let Some(ov) = self.heap.object_mut(oid).props.insert(prop_name, next) {
                            self.heap.release_value(&ov);
                        }
                        self.heap.release_object(oid);
                        self.write_temp(frames, dst, out);
                    } else {
                        self.heap.release_value(&obj_val);
                        self.write_temp(frames, dst, Value::Null);
                    }
                }
                Instruction::PropUnset { obj, prop } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = self.const_bytes(unit_id, prop).to_vec();
                    if let Value::Object(oid) = obj_val {
                        if let Some(old) = self.heap.object_mut(oid).props.remove(&prop_name) {
                            self.heap.release_value(&old);
                        }
                        self.heap.release_object(oid);
                    } else {
                        self.heap.release_value(&obj_val);
                    }
                }
                Instruction::CallMethod {
                    dst,
                    obj,
                    method,
                    call_spec,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let mname = self.const_bytes(unit_id, method).to_vec();
                    let mlower: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = self.chunk(func_ref).call_specs[call_spec as usize].clone();
                    let strict = self.chunk(func_ref).strict_types;

                    match obj_val {
                        Value::Generator(gid) => {
                            let res =
                                self.call_generator_method(frames, gid, &mlower, &spec, host)?;
                            self.heap.release_generator(gid);
                            self.write_temp(frames, dst, res);
                        }
                        Value::WeakRef(wid) => {
                            let res = if mlower == b"get" {
                                match self.heap.weak_ref_get(wid) {
                                    Some(oid) => {
                                        self.heap.retain_object(oid);
                                        Value::Object(oid)
                                    }
                                    None => Value::Null,
                                }
                            } else {
                                Value::Null
                            };
                            self.heap.release_weak_ref(wid);
                            self.write_temp(frames, dst, res);
                        }
                        Value::Exception(eid) => {
                            let res = if mlower == b"getmessage" {
                                Value::Bytes(self.heap.exception(eid).message.clone())
                            } else if mlower == b"getcode" {
                                let code_b = self.heap.exception(eid).code.clone();
                                if let Ok(s) = std::str::from_utf8(&code_b)
                                    && let Ok(n) = s.parse::<i64>()
                                    && self.heap.exception(eid).class_name != b"PDOException"
                                {
                                    Value::Int(n)
                                } else {
                                    Value::Bytes(code_b)
                                }
                            } else if mlower == b"getline" {
                                Value::Int(i64::from(self.heap.exception(eid).line))
                            } else {
                                Value::Null
                            };
                            self.heap.release_exception(eid);
                            self.write_temp(frames, dst, res);
                        }
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            if let Some(outcome) = self.try_call_builtin_object_method(
                                oid, &cname, &mlower, &spec, frames, host, unit_id, line,
                            )? {
                                self.heap.release_object(oid);
                                match outcome {
                                    BuiltinOutcome::Value(v) => self.write_temp(frames, dst, v),
                                    BuiltinOutcome::Throw(exc) => {
                                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    }
                                }
                                continue;
                            }
                            let ckey = normalize_class_name(&cname);
                            let method_def = self
                                .classes
                                .get(&ckey)
                                .and_then(|c| c.methods.get(&mlower).cloned());
                            if let Some(m) = method_def {
                                if !self.can_access(frames, &m.owner_class, m.visibility) {
                                    self.heap.release_object(oid);
                                    let exc = self.alloc_exc(
                                        b"Error",
                                        format!(
                                            "Call to private/protected method {}::{}()",
                                            String::from_utf8_lossy(&m.owner_class),
                                            String::from_utf8_lossy(&mname)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    continue;
                                }
                                let res = self.push_user_call(
                                    frames,
                                    m.func_ref,
                                    None,
                                    Some(oid),
                                    Some(cname),
                                    Some(m.owner_class),
                                    None,
                                    &spec,
                                    unit_id,
                                    dst,
                                    strict,
                                    line,
                                );
                                self.heap.release_object(oid);
                                if let Err(exc) = res {
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else if let Some(call_m) = self
                                .classes
                                .get(&ckey)
                                .and_then(|c| c.methods.get(b"__call".as_slice()).cloned())
                            {
                                let mut arg_arr = PhpArray::new();
                                for a in &spec.args {
                                    arg_arr.push(self.read_deref(frames, a.reg));
                                }
                                let arr_id = self.heap.alloc_array(arg_arr);
                                let res = self.invoke_magic_with_values(
                                    frames,
                                    call_m,
                                    oid,
                                    cname,
                                    vec![Value::Bytes(mname), Value::Array(arr_id)],
                                    host,
                                )?;
                                self.heap.release_object(oid);
                                self.write_temp(frames, dst, res);
                            } else {
                                self.heap.release_object(oid);
                                let exc = self.alloc_exc(
                                    b"Error",
                                    format!(
                                        "Call to undefined method {}::{}()",
                                        String::from_utf8_lossy(&cname),
                                        String::from_utf8_lossy(&mname)
                                    ),
                                    unit_id,
                                    line,
                                );
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.alloc_exc(
                                b"Error",
                                format!(
                                    "Call to a member function {}() on non-object",
                                    String::from_utf8_lossy(&mname)
                                ),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::CallStaticMethod {
                    dst,
                    class_name,
                    method,
                    call_spec,
                } => {
                    let raw = self.const_bytes(unit_id, class_name).to_vec();
                    let mname = self.const_bytes(unit_id, method).to_vec();
                    let mlower: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = self.chunk(func_ref).call_specs[call_spec as usize].clone();
                    let strict = self.chunk(func_ref).strict_types;

                    // Built-in `WeakReference::create($obj)`
                    if raw.eq_ignore_ascii_case(b"WeakReference") && mlower == b"create" {
                        if let Some(first) = spec.args.first() {
                            let v = self.read_deref(frames, first.reg);
                            if let Value::Object(oid) = v {
                                let wid = self.heap.alloc_weak_ref(oid);
                                self.heap.release_object(oid);
                                self.write_temp(frames, dst, Value::WeakRef(wid));
                                continue;
                            }
                            self.heap.release_value(&v);
                        }
                        let exc = self.alloc_exc(
                            b"TypeError",
                            "WeakReference::create(): Argument #1 must be of type object"
                                .to_string(),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }

                    let lookup_class = self.resolve_runtime_class_keyword(frames, &raw);
                    let lsb_class = if raw.eq_ignore_ascii_case(b"self")
                        || raw.eq_ignore_ascii_case(b"parent")
                        || raw.eq_ignore_ascii_case(b"static")
                    {
                        frames
                            .last()
                            .and_then(|f| f.called_class.clone())
                            .unwrap_or_else(|| lookup_class.clone())
                    } else {
                        lookup_class.clone()
                    };

                    if !self.ensure_class_loaded(frames, &lookup_class, host)? {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!(
                                "Class \"{}\" not found",
                                String::from_utf8_lossy(&lookup_class)
                            ),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let ckey = normalize_class_name(&lookup_class);
                    // Built-in Enum static methods: `cases()`, `from()`, `tryFrom()`
                    if let Some(cdef) = self.classes.get(&ckey).cloned()
                        && cdef.kind == ClassKind::Enum
                    {
                        match mlower.as_slice() {
                            b"cases" => {
                                let mut arr = PhpArray::new();
                                for (_, _, oid) in &cdef.enum_cases {
                                    self.heap.retain_object(*oid);
                                    arr.push(Value::Object(*oid));
                                }
                                let aid = self.heap.alloc_array(arr);
                                self.write_temp(frames, dst, Value::Array(aid));
                                continue;
                            }
                            b"from" | b"tryfrom" => {
                                let needle = spec
                                    .args
                                    .first()
                                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                                let found = cdef.enum_cases.iter().find_map(|(_, bval, oid)| {
                                    bval.as_ref()
                                        .filter(|bv| bv.php_identical(&needle, &self.heap))
                                        .map(|_| *oid)
                                });
                                let needle_disp =
                                    String::from_utf8_lossy(&needle.to_echo_bytes(&self.heap))
                                        .into_owned();
                                self.heap.release_value(&needle);
                                match found {
                                    Some(oid) => {
                                        self.heap.retain_object(oid);
                                        self.write_temp(frames, dst, Value::Object(oid));
                                    }
                                    None if mlower == b"tryfrom" => {
                                        self.write_temp(frames, dst, Value::Null);
                                    }
                                    None => {
                                        let exc = self.alloc_exc(
                                            b"ValueError",
                                            format!(
                                                "\"{needle_disp}\" is not a valid backing value for enum {}",
                                                String::from_utf8_lossy(&cdef.name)
                                            ),
                                            unit_id,
                                            line,
                                        );
                                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    }
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let m_opt = self
                        .classes
                        .get(&ckey)
                        .and_then(|c| c.methods.get(&mlower).cloned());
                    if let Some(m) = m_opt {
                        if !self.can_access(frames, &m.owner_class, m.visibility) {
                            let exc = self.alloc_exc(
                                b"Error",
                                format!(
                                    "Call to private/protected method {}::{}()",
                                    String::from_utf8_lossy(&m.owner_class),
                                    String::from_utf8_lossy(&mname)
                                ),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            continue;
                        }
                        // Preserve `$this` if calling `parent::method()` inside an instance method.
                        let pass_this = if !m.is_static {
                            self.current_this_object(frames)
                        } else {
                            None
                        };
                        if let Err(exc) = self.push_user_call(
                            frames,
                            m.func_ref,
                            None,
                            pass_this,
                            Some(lsb_class),
                            Some(m.owner_class),
                            None,
                            &spec,
                            unit_id,
                            dst,
                            strict,
                            line,
                        ) {
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    } else {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!(
                                "Call to undefined method {}::{}()",
                                String::from_utf8_lossy(&lookup_class),
                                String::from_utf8_lossy(&mname)
                            ),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                    }
                }
                Instruction::StaticPropGet {
                    dst,
                    class_name,
                    prop,
                } => {
                    let raw = self.const_bytes(unit_id, class_name).to_vec();
                    let pname = self.const_bytes(unit_id, prop).to_vec();
                    let resolved = self.resolve_runtime_class_keyword(frames, &raw);
                    let _ = self.ensure_class_loaded(frames, &resolved, host)?;
                    let ckey = normalize_class_name(&resolved);
                    let val = self
                        .classes
                        .get(&ckey)
                        .and_then(|c| c.static_props.get(&pname))
                        .map_or(Value::Null, |v| self.heap.clone_deref(v));
                    self.write_temp(frames, dst, val);
                }
                Instruction::StaticPropSet {
                    dst,
                    class_name,
                    prop,
                    val,
                } => {
                    let raw = self.const_bytes(unit_id, class_name).to_vec();
                    let pname = self.const_bytes(unit_id, prop).to_vec();
                    let new_val = self.read_deref(frames, val);
                    let resolved = self.resolve_runtime_class_keyword(frames, &raw);
                    let _ = self.ensure_class_loaded(frames, &resolved, host)?;
                    let ckey = normalize_class_name(&resolved);
                    self.heap.retain_value(&new_val);
                    if let Some(cdef) = self.classes.get_mut(&ckey)
                        && let Some(old) = cdef.static_props.insert(pname, new_val.clone())
                    {
                        self.heap.release_value(&old);
                    }
                    self.write_temp(frames, dst, new_val);
                }
                Instruction::ClassConstGet {
                    dst,
                    class_name,
                    name,
                } => {
                    let raw = self.const_bytes(unit_id, class_name).to_vec();
                    let kname = self.const_bytes(unit_id, name).to_vec();
                    let resolved = self.resolve_runtime_class_keyword(frames, &raw);
                    if kname.eq_ignore_ascii_case(b"class") {
                        self.write_temp(frames, dst, Value::Bytes(resolved));
                        continue;
                    }
                    if resolved.eq_ignore_ascii_case(b"PDO")
                        && let Some(val) = self.pdo_class_const(&kname)
                    {
                        self.write_temp(frames, dst, val);
                        continue;
                    }
                    let _ = self.ensure_class_loaded(frames, &resolved, host)?;
                    let ckey = normalize_class_name(&resolved);
                    let val = self
                        .classes
                        .get(&ckey)
                        .and_then(|c| c.constants.get(&kname))
                        .map_or(Value::Null, |(_, v)| self.heap.clone_deref(v));
                    self.write_temp(frames, dst, val);
                }
                Instruction::InstanceOf {
                    dst,
                    obj,
                    class_name,
                } => {
                    let val = self.read_deref(frames, obj);
                    let target = self.const_bytes(unit_id, class_name).to_vec();
                    let resolved = self.resolve_runtime_class_keyword(frames, &target);
                    let matches = match &val {
                        Value::Object(oid) => {
                            let actual = self.heap.object(*oid).class_name.clone();
                            self.class_is_instance_of(&actual, &resolved)
                        }
                        Value::Exception(eid) => exception_matches_catch(
                            &self.heap.exception(*eid).class_name,
                            &resolved,
                        ),
                        _ => false,
                    };
                    self.heap.release_value(&val);
                    self.write_temp(frames, dst, Value::Bool(matches));
                }
                Instruction::MakeClosure {
                    dst,
                    func_id: target_fn,
                    capture_spec,
                } => {
                    let bindings =
                        self.chunk(func_ref).capture_bindings[capture_spec as usize].clone();
                    let mut captures = Vec::with_capacity(bindings.len());
                    for b in bindings {
                        if b.by_ref {
                            let rid = self.ensure_var_ref(frames, b.src_slot);
                            self.heap.retain_ref(rid);
                            captures.push(Value::Ref(rid));
                        } else {
                            let val = self.read_deref(frames, b.src_slot);
                            captures.push(val);
                        }
                    }
                    let cid = self.heap.alloc_closure(ClosureObject {
                        func_ref: FuncRef {
                            unit: unit_id,
                            func: target_fn,
                        },
                        captures,
                    });
                    self.write_temp(frames, dst, Value::Closure(cid));
                }
                Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    let fn_name = self.const_bytes(unit_id, name).to_vec();
                    let lower: Vec<u8> = fn_name.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = self.chunk(func_ref).call_specs[call_spec as usize].clone();
                    let strict = self.chunk(func_ref).strict_types;
                    if let Some(&target_ref) = self.fn_table.get(&lower) {
                        if let Err(exc) = self.push_user_call(
                            frames, target_ref, None, None, None, None, None, &spec, unit_id, dst,
                            strict, line,
                        ) {
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    } else {
                        match self.invoke_builtin(&fn_name, &spec, frames, host, unit_id, line)? {
                            BuiltinOutcome::Value(val) => self.write_temp(frames, dst, val),
                            BuiltinOutcome::Throw(exc) => {
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                    }
                }
                Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    let callee_val = self.read_deref(frames, callee);
                    let spec = self.chunk(func_ref).call_specs[call_spec as usize].clone();
                    let strict = self.chunk(func_ref).strict_types;
                    match callee_val {
                        Value::Closure(cid) => {
                            let target_ref = self.heap.closure(cid).func_ref;
                            let res = self.push_user_call(
                                frames,
                                target_ref,
                                Some(cid),
                                None,
                                None,
                                None,
                                None,
                                &spec,
                                unit_id,
                                dst,
                                strict,
                                line,
                            );
                            self.heap.release_closure(cid);
                            if let Err(exc) = res {
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        Value::Bytes(fn_name) => {
                            let clean = fn_name.strip_prefix(b"\\").unwrap_or(&fn_name).to_vec();
                            let lower: Vec<u8> = clean.iter().map(u8::to_ascii_lowercase).collect();
                            if let Some(&target_ref) = self.fn_table.get(&lower) {
                                if let Err(exc) = self.push_user_call(
                                    frames, target_ref, None, None, None, None, None, &spec,
                                    unit_id, dst, strict, line,
                                ) {
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else {
                                match self
                                    .invoke_builtin(&clean, &spec, frames, host, unit_id, line)?
                                {
                                    BuiltinOutcome::Value(res) => {
                                        self.write_temp(frames, dst, res);
                                    }
                                    BuiltinOutcome::Throw(exc) => {
                                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    }
                                }
                            }
                        }
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if let Some(m) = self
                                .classes
                                .get(&ckey)
                                .and_then(|c| c.methods.get(b"__invoke".as_slice()).cloned())
                            {
                                let res = self.push_user_call(
                                    frames,
                                    m.func_ref,
                                    None,
                                    Some(oid),
                                    Some(cname),
                                    Some(m.owner_class),
                                    None,
                                    &spec,
                                    unit_id,
                                    dst,
                                    strict,
                                    line,
                                );
                                self.heap.release_object(oid);
                                if let Err(exc) = res {
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else {
                                self.heap.release_object(oid);
                                let exc = self.alloc_exc(
                                    b"TypeError",
                                    "Value is not callable".to_string(),
                                    unit_id,
                                    line,
                                );
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.alloc_exc(
                                b"TypeError",
                                "Value is not callable".to_string(),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::Yield { dst, key, val } => {
                    let y_val = match val {
                        Some(r) => self.read_deref(frames, r),
                        None => Value::Null,
                    };
                    let y_key = key.map(|r| self.read_deref(frames, r));
                    // Pop the active generator frame and save its exact state back to Heap!
                    let mut frame = frames.pop().expect("active generator frame");
                    let gid = frame.active_generator.expect("yield inside generator");
                    let gen_obj = self.heap.generator_mut(gid);
                    let final_key = match y_key {
                        Some(k) => {
                            if let Value::Int(n) = k
                                && n >= gen_obj.next_int_key
                            {
                                gen_obj.next_int_key = n.saturating_add(1);
                            }
                            k
                        }
                        None => {
                            let k = Value::Int(gen_obj.next_int_key);
                            gen_obj.next_int_key = gen_obj.next_int_key.saturating_add(1);
                            k
                        }
                    };
                    let old_k = std::mem::replace(&mut gen_obj.current_key, final_key);
                    let old_v = std::mem::replace(&mut gen_obj.current_val, y_val);
                    gen_obj.pc = frame.pc;
                    gen_obj.regs = std::mem::take(&mut frame.regs);
                    gen_obj.yield_dst = Some(dst);
                    gen_obj.status = GeneratorStatus::Suspended;
                    self.heap.release_value(&old_k);
                    self.heap.release_value(&old_v);
                    // Generator step returns cleanly to `resume_generator` caller!
                }
                Instruction::IncludeFile { dst, path, kind } => {
                    let pval = self.read_deref(frames, path);
                    let raw_path =
                        String::from_utf8_lossy(&pval.to_echo_bytes(&self.heap)).into_owned();
                    self.heap.release_value(&pval);

                    let resolved = self.resolve_include_path(unit_id, &raw_path);
                    let canonical =
                        fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());

                    if matches!(kind, IncludeKind::IncludeOnce | IncludeKind::RequireOnce)
                        && self.included_files.contains(&canonical)
                    {
                        self.write_temp(frames, dst, Value::Bool(true));
                        continue;
                    }

                    let bytes = match fs::read(&canonical) {
                        Ok(b) => b,
                        Err(err) => {
                            if matches!(kind, IncludeKind::Require | IncludeKind::RequireOnce) {
                                return Err(Diagnostic::runtime_error(
                                    format!(
                                        "Uncaught Error: Failed opening required '{}' ({err})",
                                        raw_path
                                    ),
                                    self.units[unit_id.0].source_path.clone(),
                                    line,
                                ));
                            }
                            if self.suppress_depth == 0 {
                                let warn = Diagnostic::warning(
                                    format!("Failed opening '{}' for inclusion ({err})", raw_path),
                                    self.units[unit_id.0].source_path.clone(),
                                    line,
                                );
                                let _ = host.write_stderr(&warn.format_cli());
                            }
                            self.write_temp(frames, dst, Value::Bool(false));
                            continue;
                        }
                    };

                    let source = SourceFile::new(canonical, bytes);
                    let prog = crate::compile(&source)?;
                    let new_unit = self.load_unit(prog)?;
                    let new_ref = FuncRef {
                        unit: new_unit,
                        func: FuncId(0),
                    };
                    let mut new_regs =
                        vec![Value::Undefined; self.chunk(new_ref).register_count as usize];
                    self.bind_frame_superglobals(new_ref, &mut new_regs, false);
                    frames.push(CallFrame {
                        func_ref: new_ref,
                        regs: new_regs,
                        pc: 0,
                        return_dst: Some(dst),
                        capture_nested_return: false,
                        called_class: None,
                        declaring_class: None,
                        active_generator: None,
                        ctor_return_obj: None,
                        is_include: true,
                        foreach_stack: Vec::new(),
                        finally_stack: Vec::new(),
                    });
                }
                Instruction::Throw { src } => {
                    let val = self.read_deref(frames, src);
                    match val {
                        Value::Exception(eid) => {
                            self.throw_exception(frames, eid, instr_pc, stop_depth)?;
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.alloc_exc(
                                b"Error",
                                "Can only throw objects implementing Throwable".to_string(),
                                unit_id,
                                line,
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::Return { src } => {
                    let raw_ret = match src {
                        Some(r) => self.read_deref(frames, r),
                        None => Value::Null,
                    };
                    let checked = if let Some(hint) = self.chunk(func_ref).return_type.clone() {
                        let strict = self.chunk(func_ref).strict_types;
                        match check_or_coerce_type(&raw_ret, &hint, strict, &self.heap) {
                            Ok(coerced) => {
                                self.heap.retain_value(&coerced);
                                self.heap.release_value(&raw_ret);
                                coerced
                            }
                            Err(msg) => {
                                self.heap.release_value(&raw_ret);
                                let fn_name = String::from_utf8_lossy(&self.chunk(func_ref).name)
                                    .into_owned();
                                let exc = self.alloc_exc(
                                    b"TypeError",
                                    format!("{fn_name}(): Return value {msg}"),
                                    unit_id,
                                    line,
                                );
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            }
                        }
                    } else {
                        raw_ret
                    };

                    if let Some(ft) = find_enclosing_finally(self.chunk(func_ref), instr_pc) {
                        let f = frames.last_mut().unwrap();
                        f.finally_stack.push(PendingAction::Return(checked));
                        f.pc = ft as usize;
                    } else {
                        self.complete_frame_return(frames, checked);
                    }
                }
                Instruction::EndFinally => {
                    let pending = frames.last_mut().unwrap().finally_stack.pop();
                    if let Some(action) = pending {
                        match action {
                            PendingAction::Return(val) => {
                                if let Some(ft) =
                                    find_enclosing_finally(self.chunk(func_ref), instr_pc)
                                {
                                    let f = frames.last_mut().unwrap();
                                    f.finally_stack.push(PendingAction::Return(val));
                                    f.pc = ft as usize;
                                } else {
                                    self.complete_frame_return(frames, val);
                                }
                            }
                            PendingAction::Throw(eid) => {
                                self.throw_exception(frames, eid, instr_pc, stop_depth)?;
                            }
                            PendingAction::GeneratorClose => {
                                if let Some(ft) =
                                    find_enclosing_finally(self.chunk(func_ref), instr_pc)
                                {
                                    let f = frames.last_mut().unwrap();
                                    f.finally_stack.push(PendingAction::GeneratorClose);
                                    f.pc = ft as usize;
                                } else {
                                    let finished = frames.pop().expect("gen close frame");
                                    self.release_frame(finished);
                                }
                            }
                        }
                    }
                }
                Instruction::Echo { src } => {
                    let raw = self.read_deref(frames, src);
                    let bytes = if let Value::Object(oid) = &raw {
                        let cname = self.heap.object(*oid).class_name.clone();
                        let ckey = normalize_class_name(&cname);
                        if let Some(m) = self
                            .classes
                            .get(&ckey)
                            .and_then(|c| c.methods.get(b"__tostring".as_slice()).cloned())
                        {
                            let s = self.invoke_method_returning_value(
                                frames,
                                m,
                                Some(*oid),
                                cname,
                                Vec::new(),
                                host,
                            )?;
                            let out = s.to_echo_bytes(&self.heap);
                            self.heap.release_value(&s);
                            out
                        } else {
                            raw.to_echo_bytes(&self.heap)
                        }
                    } else {
                        raw.to_echo_bytes(&self.heap)
                    };
                    self.heap.release_value(&raw);
                    if !bytes.is_empty()
                        && let Err(err) = self.write_output(&bytes, host)
                    {
                        return Err(Diagnostic::runtime_error(
                            format!("stdout write error: {err}"),
                            self.units[unit_id.0].source_path.clone(),
                            line,
                        ));
                    }
                }
                Instruction::Exit { status } => {
                    let code = match status {
                        None => 0,
                        Some(reg) => match self
                            .heap
                            .deref_value(&frames.last().unwrap().regs[reg.0 as usize])
                        {
                            Value::Int(n) => (*n & 0xff) as i32,
                            Value::Undefined | Value::Null => 0,
                            other => {
                                let bytes = other.to_echo_bytes(&self.heap);
                                if !bytes.is_empty() {
                                    let _ = host.write_stdout(&bytes);
                                }
                                0
                            }
                        },
                    };
                    self.exiting = Some(code);
                    while frames.len() > stop_depth {
                        let popped = frames.pop().expect("active frame");
                        self.release_frame(popped);
                    }
                    return Ok(ExecOutcome {
                        exit_code: code,
                        steps_executed: self.steps,
                    });
                }
                Instruction::PushSuppress => {
                    self.suppress_depth = self.suppress_depth.saturating_add(1);
                }
                Instruction::PopSuppress => {
                    self.suppress_depth = self.suppress_depth.saturating_sub(1);
                }
                Instruction::Halt => {
                    if frames.last().unwrap().is_include {
                        self.complete_frame_return(frames, Value::Int(1));
                    } else {
                        return Ok(ExecOutcome {
                            exit_code: 0,
                            steps_executed: self.steps,
                        });
                    }
                }
            }
        }
    }

    fn complete_frame_return(&mut self, frames: &mut Vec<CallFrame>, val: Value) {
        let finished = frames.pop().expect("active frame");
        let ret_dst = finished.return_dst;
        let capture_nested = finished.capture_nested_return;
        let ctor_obj = finished.ctor_return_obj;
        let active_gen = finished.active_generator;
        self.release_frame(finished);

        if let Some(gid) = active_gen {
            let gen_obj = self.heap.generator_mut(gid);
            let old = std::mem::replace(&mut gen_obj.return_val, val);
            gen_obj.status = GeneratorStatus::Closed;
            self.heap.release_value(&old);
            return;
        }

        let final_val = if let Some(oid) = ctor_obj {
            self.heap.release_value(&val);
            Value::Object(oid)
        } else {
            val
        };

        if capture_nested {
            if let Some(old) = self.nested_return.replace(final_val) {
                self.heap.release_value(&old);
            }
        } else if let Some(dst_reg) = ret_dst
            && !frames.is_empty()
        {
            self.write_temp(frames, dst_reg, final_val);
        } else {
            self.heap.release_value(&final_val);
        }
    }

    // --- Deterministic Finalizers (`__destruct` & Generator `finally`) ---

    fn process_finalizers(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        while self.heap.has_pending_finalizers() {
            let events = self.heap.drain_finalizers();
            for ev in events {
                match ev {
                    FinalizeEvent::DestroyObject(oid) => {
                        if !self.heap.is_object_live(oid) {
                            continue;
                        }
                        let cname = self.heap.object(oid).class_name.clone();
                        let ckey = normalize_class_name(&cname);
                        let dtor = self
                            .classes
                            .get(&ckey)
                            .and_then(|c| c.methods.get(b"__destruct".as_slice()).cloned());
                        if let Some(m) = dtor {
                            // Retain temporarily so `$this` stays valid during `__destruct()`.
                            self.heap.retain_object(oid);
                            let base_depth = frames.len();
                            let chunk = self.chunk(m.func_ref);
                            let mut regs = vec![Value::Undefined; chunk.register_count as usize];
                            if let Some(ts) = chunk.this_slot {
                                regs[ts.0 as usize] = Value::Object(oid);
                            }
                            frames.push(CallFrame {
                                func_ref: m.func_ref,
                                regs,
                                pc: 0,
                                return_dst: None,
                                capture_nested_return: false,
                                called_class: Some(cname),
                                declaring_class: Some(m.owner_class),
                                active_generator: None,
                                ctor_return_obj: None,
                                is_include: false,
                                foreach_stack: Vec::new(),
                                finally_stack: Vec::new(),
                            });
                            let _ = self.run_until_depth(frames, base_depth, host)?;
                        }
                        // Only free if destructor did NOT resurrect the object to refcount > 0!
                        if self.heap.object_refcount(oid) == 0 {
                            self.heap.free_object_storage(oid);
                        }
                    }
                    FinalizeEvent::CloseGenerator(gid) => {
                        if !self.heap.is_generator_live(gid) {
                            continue;
                        }
                        let (fref, yield_pc, regs) = {
                            let g = self.heap.generator_mut(gid);
                            g.status = GeneratorStatus::Closed;
                            (
                                g.func_ref,
                                g.pc.saturating_sub(1),
                                std::mem::take(&mut g.regs),
                            )
                        };
                        if let Some(ft) = find_enclosing_finally(self.chunk(fref), yield_pc) {
                            let base_depth = frames.len();
                            frames.push(CallFrame {
                                func_ref: fref,
                                regs,
                                pc: ft as usize,
                                return_dst: None,
                                capture_nested_return: false,
                                called_class: None,
                                declaring_class: None,
                                active_generator: None,
                                ctor_return_obj: None,
                                is_include: false,
                                foreach_stack: Vec::new(),
                                finally_stack: vec![PendingAction::GeneratorClose],
                            });
                            let _ = self.run_until_depth(frames, base_depth, host)?;
                        } else {
                            for r in regs {
                                self.heap.release_value(&r);
                            }
                        }
                        self.heap.free_generator_storage(gid);
                    }
                }
            }
        }
        Ok(())
    }

    // --- Cycle-Detecting GC ---

    fn collect_roots(&self, frames: &[CallFrame]) -> Vec<Value> {
        let mut roots = Vec::new();
        for f in frames {
            roots.extend(f.regs.iter().cloned());
            for fs in &f.foreach_stack {
                match fs {
                    ForeachTarget::Array { array_id, .. } => roots.push(Value::Array(*array_id)),
                    ForeachTarget::Generator { gen_id, .. } => {
                        roots.push(Value::Generator(*gen_id))
                    }
                }
            }
            for pa in &f.finally_stack {
                match pa {
                    PendingAction::Return(v) => roots.push(v.clone()),
                    PendingAction::Throw(e) => roots.push(Value::Exception(*e)),
                    PendingAction::GeneratorClose => {}
                }
            }
        }
        roots.extend(self.autoloaders.iter().cloned());
        roots.extend(self.shutdown_callbacks.iter().cloned());
        roots.extend(self.error_handlers.iter().cloned());
        roots.extend(self.constants.values().cloned());
        roots.extend(self.superglobals.values().map(|&rid| Value::Ref(rid)));
        if let Some(v) = &self.nested_return {
            roots.push(v.clone());
        }
        for c in self.classes.values() {
            roots.extend(c.static_props.values().cloned());
            roots.extend(c.constants.values().map(|(_, v)| v.clone()));
            roots.extend(c.enum_cases.iter().map(|(_, _, oid)| Value::Object(*oid)));
        }
        roots
    }

    fn run_cycle_gc(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<usize, Diagnostic> {
        let roots = self.collect_roots(frames);
        let garbage = self.heap.find_unreachable_cycles(&roots);
        if garbage.dead_objects.is_empty()
            && garbage.dead_arrays.is_empty()
            && garbage.dead_refs.is_empty()
            && garbage.dead_closures.is_empty()
            && garbage.dead_generators.is_empty()
        {
            return Ok(0);
        }

        // Run destructors on unreachable cyclic objects (once each).
        for oid in &garbage.dead_objects {
            if !self.heap.is_object_live(*oid) || self.heap.object(*oid).destroyed {
                continue;
            }
            self.heap.object_mut(*oid).destroyed = true;
            let cname = self.heap.object(*oid).class_name.clone();
            let ckey = normalize_class_name(&cname);
            let dtor = self
                .classes
                .get(&ckey)
                .and_then(|c| c.methods.get(b"__destruct".as_slice()).cloned());
            if let Some(m) = dtor {
                self.heap.retain_object(*oid);
                let base_depth = frames.len();
                let chunk = self.chunk(m.func_ref);
                let mut regs = vec![Value::Undefined; chunk.register_count as usize];
                if let Some(ts) = chunk.this_slot {
                    regs[ts.0 as usize] = Value::Object(*oid);
                }
                frames.push(CallFrame {
                    func_ref: m.func_ref,
                    regs,
                    pc: 0,
                    return_dst: None,
                    capture_nested_return: false,
                    called_class: Some(cname),
                    declaring_class: Some(m.owner_class),
                    active_generator: None,
                    ctor_return_obj: None,
                    is_include: false,
                    foreach_stack: Vec::new(),
                    finally_stack: Vec::new(),
                });
                let _ = self.run_until_depth(frames, base_depth, host)?;
            }
        }

        let roots_after = self.collect_roots(frames);
        Ok(self.heap.sweep_cycles(garbage, &roots_after))
    }

    // --- Generators ---

    fn resume_generator(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        send_val: Value,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        let status = self.heap.generator(gid).status;
        if status == GeneratorStatus::Closed || status == GeneratorStatus::Running {
            self.heap.release_value(&send_val);
            return Ok(());
        }
        let (func_ref, pc, mut regs, yield_dst) = {
            let g = self.heap.generator_mut(gid);
            g.status = GeneratorStatus::Running;
            (
                g.func_ref,
                g.pc,
                std::mem::take(&mut g.regs),
                g.yield_dst.take(),
            )
        };
        if let Some(dst) = yield_dst {
            let old = std::mem::replace(&mut regs[dst.0 as usize], send_val);
            self.heap.release_value(&old);
        } else {
            self.heap.release_value(&send_val);
        }
        let base_depth = frames.len();
        frames.push(CallFrame {
            func_ref,
            regs,
            pc,
            return_dst: None,
            capture_nested_return: false,
            called_class: None,
            declaring_class: None,
            active_generator: Some(gid),
            ctor_return_obj: None,
            is_include: false,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        });
        let _ = self.run_until_depth(frames, base_depth, host)?;
        Ok(())
    }

    fn call_generator_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        method: &[u8],
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        match method {
            b"current" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                let g = self.heap.generator(gid);
                if g.status == GeneratorStatus::Suspended {
                    let v = g.current_val.clone();
                    self.heap.retain_value(&v);
                    Ok(v)
                } else {
                    Ok(Value::Null)
                }
            }
            b"key" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                let g = self.heap.generator(gid);
                if g.status == GeneratorStatus::Suspended {
                    let k = g.current_key.clone();
                    self.heap.retain_value(&k);
                    Ok(k)
                } else {
                    Ok(Value::Null)
                }
            }
            b"valid" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                Ok(Value::Bool(
                    self.heap.generator(gid).status == GeneratorStatus::Suspended,
                ))
            }
            b"next" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                if self.heap.generator(gid).status == GeneratorStatus::Suspended {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                Ok(Value::Null)
            }
            b"send" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.resume_generator(frames, gid, Value::Null, host)?;
                }
                let sent = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                if self.heap.generator(gid).status == GeneratorStatus::Suspended {
                    self.resume_generator(frames, gid, sent, host)?;
                } else {
                    self.heap.release_value(&sent);
                }
                let g = self.heap.generator(gid);
                if g.status == GeneratorStatus::Suspended {
                    let v = g.current_val.clone();
                    self.heap.retain_value(&v);
                    Ok(v)
                } else {
                    Ok(Value::Null)
                }
            }
            b"getreturn" => {
                let v = self.heap.generator(gid).return_val.clone();
                self.heap.retain_value(&v);
                Ok(v)
            }
            _ => Ok(Value::Null),
        }
    }

    // --- Class Registration, Inheritance, Traits, Visibility, Autoload ---

    fn register_class(
        &mut self,
        frames: &mut Vec<CallFrame>,
        unit_id: UnitId,
        class_idx: u32,
        host: &mut dyn Host,
        line: Option<u32>,
    ) -> Result<(), Diagnostic> {
        let bp = self.units[unit_id.0].classes[class_idx as usize].clone();

        // Ensure parent, interfaces, and traits are loaded (invoking autoload if needed).
        if let Some(p) = &bp.parent {
            let _ = self.ensure_class_loaded(frames, p, host)?;
        }
        for iface in &bp.interfaces {
            let _ = self.ensure_class_loaded(frames, iface, host)?;
        }
        for tr in &bp.traits {
            let _ = self.ensure_class_loaded(frames, tr, host)?;
        }

        let mut properties = Vec::new();
        let mut static_props = HashMap::new();
        let mut constants = HashMap::new();
        let mut methods = HashMap::new();
        let mut interfaces = bp.interfaces.clone();

        // 1. Inherit from parent class.
        if let Some(parent_name) = &bp.parent {
            let pkey = normalize_class_name(parent_name);
            if let Some(pdef) = self.classes.get(&pkey).cloned() {
                if pdef.kind == ClassKind::FinalClass {
                    return Err(Diagnostic::runtime_error(
                        format!(
                            "Class {} cannot extend final class {}",
                            String::from_utf8_lossy(&bp.name),
                            String::from_utf8_lossy(&pdef.name)
                        ),
                        self.units[unit_id.0].source_path.clone(),
                        line,
                    ));
                }
                for i in pdef.interfaces {
                    if !interfaces.iter().any(|x| x.eq_ignore_ascii_case(&i)) {
                        interfaces.push(i);
                    }
                }
                properties.extend(pdef.properties);
                for (k, v) in pdef.static_props {
                    self.heap.retain_value(&v);
                    static_props.insert(k, v);
                }
                for (k, (vis, v)) in pdef.constants {
                    self.heap.retain_value(&v);
                    constants.insert(k, (vis, v));
                }
                methods.extend(pdef.methods);
            }
        }

        // 2. Mix in traits.
        for tr_name in &bp.traits {
            let tkey = normalize_class_name(tr_name);
            if let Some(tdef) = self.classes.get(&tkey).cloned() {
                for p in tdef.properties {
                    if !properties.iter().any(|existing| existing.name == p.name) {
                        properties.push(p);
                    }
                }
                for (k, v) in tdef.static_props {
                    self.heap.retain_value(&v);
                    static_props.entry(k).or_insert(v);
                }
                for (k, m) in tdef.methods {
                    methods.insert(k, m);
                }
            }
        }

        // 3. Apply own properties, constants, and methods (overriding inherited/trait members).
        let eval_attrs = |specs: &[crate::bytecode::AttributeSpec],
                          consts: &[Constant]|
         -> Vec<RuntimeAttribute> {
            specs
                .iter()
                .map(|a| RuntimeAttribute {
                    name: a.name.clone(),
                    args: a
                        .args
                        .iter()
                        .map(|c| consts[c.0 as usize].to_value())
                        .collect(),
                })
                .collect()
        };

        for p in &bp.properties {
            let default_value = match p.default_const {
                Some(cid) => self.units[unit_id.0].constants[cid.0 as usize].to_value(),
                None => {
                    if p.type_hint.is_some() || p.is_readonly {
                        Value::Undefined
                    } else {
                        Value::Null
                    }
                }
            };
            let p_attrs = eval_attrs(&p.attributes, &self.units[unit_id.0].constants);
            if p.is_static {
                static_props.insert(p.name.clone(), default_value.clone());
            }
            let rdef = RuntimePropDef {
                name: p.name.clone(),
                owner_class: bp.name.clone(),
                visibility: p.visibility,
                is_static: p.is_static,
                is_readonly: p.is_readonly || bp.is_readonly,
                type_hint: p.type_hint.clone(),
                default_value,
                attributes: p_attrs,
            };
            if let Some(existing) = properties.iter_mut().find(|e| e.name == p.name) {
                *existing = rdef;
            } else {
                properties.push(rdef);
            }
        }

        for c in &bp.constants {
            let v = self.units[unit_id.0].constants[c.value.0 as usize].to_value();
            constants.insert(c.name.clone(), (c.visibility, v));
        }

        for m in &bp.methods {
            let mkey: Vec<u8> = m.name.iter().map(u8::to_ascii_lowercase).collect();
            if let Some(existing) = methods.get(&mkey)
                && existing.is_final
                && !existing.owner_class.eq_ignore_ascii_case(&bp.name)
            {
                return Err(Diagnostic::runtime_error(
                    format!(
                        "Cannot override final method {}::{}()",
                        String::from_utf8_lossy(&existing.owner_class),
                        String::from_utf8_lossy(&m.name)
                    ),
                    self.units[unit_id.0].source_path.clone(),
                    line,
                ));
            }
            let m_attrs = eval_attrs(&m.attributes, &self.units[unit_id.0].constants);
            methods.insert(
                mkey,
                RuntimeMethodDef {
                    name: m.name.clone(),
                    owner_class: bp.name.clone(),
                    visibility: m.visibility,
                    is_static: m.is_static,
                    is_abstract: m.is_abstract,
                    is_final: m.is_final,
                    func_ref: FuncRef {
                        unit: unit_id,
                        func: m.func_id,
                    },
                    attributes: m_attrs,
                },
            );
        }

        let class_attrs = eval_attrs(&bp.attributes, &self.units[unit_id.0].constants);
        let mut enum_cases = Vec::new();
        if bp.kind == ClassKind::Enum {
            for ec in &bp.enum_cases {
                let backing_val = ec
                    .value
                    .map(|cid| self.units[unit_id.0].constants[cid.0 as usize].to_value());
                let mut prop_order = vec![b"name".to_vec()];
                let mut props = HashMap::new();
                props.insert(b"name".to_vec(), Value::Bytes(ec.name.clone()));
                if let Some(bv) = &backing_val {
                    prop_order.push(b"value".to_vec());
                    props.insert(b"value".to_vec(), bv.clone());
                }
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: bp.name.clone(),
                    prop_order,
                    props,
                    destroyed: false,
                });
                // Retain once for `constants` entry (`Enum::CaseName`) and keep base rc for `enum_cases`.
                self.heap.retain_object(oid);
                constants.insert(ec.name.clone(), (Visibility::Public, Value::Object(oid)));
                enum_cases.push((ec.name.clone(), backing_val, oid));
            }
        }

        let key = normalize_class_name(&bp.name);
        self.classes.insert(
            key,
            ClassDef {
                name: bp.name,
                kind: bp.kind,
                is_readonly: bp.is_readonly,
                parent: bp.parent,
                interfaces,
                properties,
                static_props,
                constants,
                methods,
                attributes: class_attrs,
                enum_backing: bp.enum_backing,
                enum_cases,
            },
        );
        Ok(())
    }

    pub(crate) fn ensure_class_loaded(
        &mut self,
        frames: &mut Vec<CallFrame>,
        class_name: &[u8],
        host: &mut dyn Host,
    ) -> Result<bool, Diagnostic> {
        let key = normalize_class_name(class_name);
        if self.classes.contains_key(&key) {
            return Ok(true);
        }
        let loaders = self.autoloaders.clone();
        for cb in &loaders {
            self.heap.retain_value(cb);
        }
        for cb in loaders {
            let _ = self.invoke_callable_with_values(
                frames,
                cb,
                vec![Value::Bytes(class_name.to_vec())],
                host,
            )?;
            if self.classes.contains_key(&key) {
                return Ok(true);
            }
        }
        Ok(self.classes.contains_key(&key))
    }

    fn invoke_callable_with_values(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Value,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        match callee {
            Value::Closure(cid) => {
                let target_ref = self.heap.closure(cid).func_ref;
                let captures = self.heap.closure(cid).captures.clone();
                let chunk = self.chunk(target_ref).clone();
                let mut regs = vec![Value::Undefined; chunk.register_count as usize];
                for (spec_cap, val) in chunk.captures.iter().zip(captures) {
                    self.heap.retain_value(&val);
                    regs[spec_cap.slot.0 as usize] = val;
                }
                for (param, val) in chunk.params.iter().zip(args) {
                    regs[param.slot.0 as usize] = val;
                }
                self.heap.release_closure(cid);
                let base_depth = frames.len();
                self.bind_frame_superglobals(target_ref, &mut regs, false);
                frames.push(CallFrame {
                    func_ref: target_ref,
                    regs,
                    pc: 0,
                    return_dst: None,
                    capture_nested_return: true,
                    called_class: None,
                    declaring_class: None,
                    active_generator: None,
                    ctor_return_obj: None,
                    is_include: false,
                    foreach_stack: Vec::new(),
                    finally_stack: Vec::new(),
                });
                let _ = self.run_until_depth(frames, base_depth, host)?;
                Ok(self.nested_return.take().unwrap_or(Value::Null))
            }
            Value::Array(arr_id) => {
                // Support `[ClassNameOrObj, 'methodName']` callables (used by Composer `ClassLoader`!).
                let first = self.heap.array(arr_id).get(&ArrayKey::Int(0)).cloned();
                let second = self.heap.array(arr_id).get(&ArrayKey::Int(1)).cloned();
                self.heap.release_array(arr_id);
                let (Some(target), Some(mval)) = (first, second) else {
                    for a in args {
                        self.heap.release_value(&a);
                    }
                    return Ok(Value::Null);
                };
                let mname = mval.to_echo_bytes(&self.heap);
                let mlower: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                match self.heap.deref_value(&target).clone() {
                    Value::Object(oid) => {
                        let cname = self.heap.object(oid).class_name.clone();
                        let ckey = normalize_class_name(&cname);
                        if let Some(m) = self
                            .classes
                            .get(&ckey)
                            .and_then(|c| c.methods.get(&mlower).cloned())
                        {
                            return self
                                .invoke_magic_with_values(frames, m, oid, cname, args, host);
                        }
                    }
                    Value::Bytes(cname) => {
                        let ckey = normalize_class_name(&cname);
                        if let Some(m) = self
                            .classes
                            .get(&ckey)
                            .and_then(|c| c.methods.get(&mlower).cloned())
                        {
                            let chunk = self.chunk(m.func_ref).clone();
                            let mut regs = vec![Value::Undefined; chunk.register_count as usize];
                            for (param, val) in chunk.params.iter().zip(args) {
                                regs[param.slot.0 as usize] = val;
                            }
                            let base_depth = frames.len();
                            self.bind_frame_superglobals(m.func_ref, &mut regs, false);
                            frames.push(CallFrame {
                                func_ref: m.func_ref,
                                regs,
                                pc: 0,
                                return_dst: None,
                                capture_nested_return: true,
                                called_class: Some(cname),
                                declaring_class: Some(m.owner_class),
                                active_generator: None,
                                ctor_return_obj: None,
                                is_include: false,
                                foreach_stack: Vec::new(),
                                finally_stack: Vec::new(),
                            });
                            let _ = self.run_until_depth(frames, base_depth, host)?;
                            return Ok(self.nested_return.take().unwrap_or(Value::Null));
                        }
                    }
                    _ => {}
                }
                for a in args {
                    self.heap.release_value(&a);
                }
                Ok(Value::Null)
            }
            other => {
                self.heap.release_value(&other);
                for a in args {
                    self.heap.release_value(&a);
                }
                Ok(Value::Null)
            }
        }
    }

    pub(crate) fn invoke_callable_returning_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Value,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        if let Value::Bytes(ref fname) = callee {
            let clean = fname.strip_prefix(b"\\").unwrap_or(fname).to_vec();
            let lower: Vec<u8> = clean.iter().map(u8::to_ascii_lowercase).collect();
            if let Some(&fref) = self.fn_table.get(&lower) {
                let chunk = self.chunk(fref).clone();
                let mut regs = vec![Value::Undefined; chunk.register_count as usize];
                self.bind_frame_superglobals(fref, &mut regs, false);
                for (param, val) in chunk.params.iter().zip(args) {
                    regs[param.slot.0 as usize] = val;
                }
                let base_depth = frames.len();
                frames.push(CallFrame {
                    func_ref: fref,
                    regs,
                    pc: 0,
                    return_dst: None,
                    capture_nested_return: true,
                    called_class: None,
                    declaring_class: None,
                    active_generator: None,
                    ctor_return_obj: None,
                    is_include: false,
                    foreach_stack: Vec::new(),
                    finally_stack: Vec::new(),
                });
                let _ = self.run_until_depth(frames, base_depth, host)?;
                return Ok(self.nested_return.take().unwrap_or(Value::Null));
            }
        }
        self.invoke_callable_with_values(frames, callee, args, host)
    }

    pub(crate) fn instantiate_class_with_values(
        &mut self,
        class_name: &[u8],
        args: Vec<Value>,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let key = normalize_class_name(class_name);
        let Some(cdef) = self.classes.get(&key).cloned() else {
            for a in args {
                self.heap.release_value(&a);
            }
            return Ok(Value::Null);
        };
        let mut prop_order = Vec::new();
        let mut props = HashMap::new();
        for p in &cdef.properties {
            if !p.is_static {
                prop_order.push(p.name.clone());
                let val = p.default_value.clone();
                self.heap.retain_value(&val);
                props.insert(p.name.clone(), val);
            }
        }
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: cdef.name.clone(),
            prop_order,
            props,
            destroyed: false,
        });
        if let Some(ctor) = cdef.methods.get(b"__construct".as_slice()).cloned() {
            let _ =
                self.invoke_method_returning_value(frames, ctor, Some(oid), cdef.name, args, host)?;
        } else {
            for a in args {
                self.heap.release_value(&a);
            }
        }
        Ok(Value::Object(oid))
    }

    pub(crate) fn invoke_method_returning_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        method: RuntimeMethodDef,
        oid: Option<ObjectId>,
        called_class: Vec<u8>,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        if frames.len() >= self.budget.max_call_depth {
            for a in args {
                self.heap.release_value(&a);
            }
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            )));
        }
        let chunk = self.chunk(method.func_ref).clone();
        let mut regs = vec![Value::Undefined; chunk.register_count as usize];
        self.bind_frame_superglobals(method.func_ref, &mut regs, false);
        if let (Some(ts), Some(obj_id)) = (chunk.this_slot, oid) {
            self.heap.retain_object(obj_id);
            regs[ts.0 as usize] = Value::Object(obj_id);
        }
        for (i, param) in chunk.params.iter().enumerate() {
            if let Some(val) = args.get(i) {
                let cv = self.heap.clone_deref(val);
                regs[param.slot.0 as usize] = cv;
            } else if let Some(def_c) = param.default_const {
                regs[param.slot.0 as usize] =
                    self.units[method.func_ref.unit.0].constants[def_c.0 as usize].to_value();
            }
        }
        for a in args {
            self.heap.release_value(&a);
        }
        let base_depth = frames.len();
        frames.push(CallFrame {
            func_ref: method.func_ref,
            regs,
            pc: 0,
            return_dst: None,
            capture_nested_return: true,
            called_class: Some(called_class),
            declaring_class: Some(method.owner_class),
            active_generator: None,
            ctor_return_obj: None,
            is_include: false,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        });
        let _ = self.run_until_depth(frames, base_depth, host)?;
        Ok(self.nested_return.take().unwrap_or(Value::Null))
    }

    fn invoke_magic_with_values(
        &mut self,
        frames: &mut Vec<CallFrame>,
        method: RuntimeMethodDef,
        oid: ObjectId,
        called_class: Vec<u8>,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        self.invoke_method_returning_value(frames, method, Some(oid), called_class, args, host)
    }

    fn resolve_runtime_class_keyword(&self, frames: &[CallFrame], raw: &[u8]) -> Vec<u8> {
        if raw.eq_ignore_ascii_case(b"self") {
            return frames
                .last()
                .and_then(|f| f.declaring_class.clone())
                .unwrap_or_else(|| raw.to_vec());
        }
        if raw.eq_ignore_ascii_case(b"static") {
            return frames
                .last()
                .and_then(|f| f.called_class.clone())
                .unwrap_or_else(|| raw.to_vec());
        }
        if raw.eq_ignore_ascii_case(b"parent")
            && let Some(decl) = frames.last().and_then(|f| f.declaring_class.as_ref())
            && let Some(cdef) = self.classes.get(&normalize_class_name(decl))
            && let Some(p) = &cdef.parent
        {
            return p.clone();
        }
        raw.strip_prefix(b"\\").unwrap_or(raw).to_vec()
    }

    fn current_this_object(&self, frames: &[CallFrame]) -> Option<ObjectId> {
        let f = frames.last()?;
        let ts = self.chunk(f.func_ref).this_slot?;
        match self.heap.deref_value(&f.regs[ts.0 as usize]) {
            Value::Object(oid) => Some(*oid),
            _ => None,
        }
    }

    pub(crate) fn find_prop_def(&self, ckey: &str, prop_name: &[u8]) -> Option<RuntimePropDef> {
        self.classes
            .get(ckey)
            .and_then(|c| c.properties.iter().find(|p| p.name == prop_name).cloned())
    }

    fn can_access(&self, frames: &[CallFrame], owner_class: &[u8], vis: Visibility) -> bool {
        match vis {
            Visibility::Public => true,
            Visibility::Private => frames
                .last()
                .and_then(|f| f.declaring_class.as_ref())
                .is_some_and(|cur| cur.eq_ignore_ascii_case(owner_class)),
            Visibility::Protected => frames
                .last()
                .and_then(|f| f.declaring_class.as_ref())
                .is_some_and(|cur| {
                    self.class_is_instance_of(cur, owner_class)
                        || self.class_is_instance_of(owner_class, cur)
                }),
        }
    }

    fn class_is_instance_of(&self, actual: &[u8], target: &[u8]) -> bool {
        if normalize_class_name(actual) == normalize_class_name(target) {
            return true;
        }
        let target_key = normalize_class_name(target);
        let mut cur_key = normalize_class_name(actual);
        let mut guard = 0;
        while let Some(cdef) = self.classes.get(&cur_key) {
            guard += 1;
            if guard > 64 {
                break;
            }
            if cdef
                .interfaces
                .iter()
                .any(|i| normalize_class_name(i) == target_key)
            {
                return true;
            }
            match &cdef.parent {
                Some(p) => {
                    let pk = normalize_class_name(p);
                    if pk == target_key {
                        return true;
                    }
                    cur_key = pk;
                }
                None => break,
            }
        }
        false
    }

    fn resolve_include_path(&self, unit_id: UnitId, raw: &str) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            return p.to_path_buf();
        }
        if let Some(cur_file) = &self.units[unit_id.0].source_path
            && let Some(dir) = cur_file.parent()
        {
            let candidate = dir.join(p);
            if candidate.exists() {
                return candidate;
            }
        }
        p.to_path_buf()
    }

    // --- Frame & Heap Helpers ---

    fn const_bytes(&self, unit_id: UnitId, cid: crate::bytecode::ConstId) -> &[u8] {
        match &self.units[unit_id.0].constants[cid.0 as usize] {
            Constant::Bytes(b) => b.as_slice(),
            _ => b"",
        }
    }

    pub(crate) fn alloc_exc(
        &mut self,
        class_name: &[u8],
        message: String,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> ExceptionId {
        self.heap.alloc_exception(ExceptionObject {
            class_name: class_name.to_vec(),
            message: message.into_bytes(),
            code: b"0".to_vec(),
            file: self.units[unit_id.0].source_path.clone(),
            line: line.unwrap_or(0),
        })
    }

    fn release_frame(&mut self, frame: CallFrame) {
        for fs in frame.foreach_stack {
            match fs {
                ForeachTarget::Array { array_id, .. } => self.heap.release_array(array_id),
                ForeachTarget::Generator { gen_id, .. } => self.heap.release_generator(gen_id),
            }
        }
        for pa in frame.finally_stack {
            match pa {
                PendingAction::Return(v) => self.heap.release_value(&v),
                PendingAction::Throw(e) => self.heap.release_exception(e),
                PendingAction::GeneratorClose => {}
            }
        }
        for v in frame.regs {
            self.heap.release_value(&v);
        }
    }

    pub(crate) fn read_deref(&mut self, frames: &[CallFrame], reg: Reg) -> Value {
        let raw = &frames.last().unwrap().regs[reg.0 as usize];
        self.heap.clone_deref(raw)
    }

    fn write_temp(&mut self, frames: &mut [CallFrame], reg: Reg, val: Value) {
        let old = std::mem::replace(&mut frames.last_mut().unwrap().regs[reg.0 as usize], val);
        self.heap.release_value(&old);
    }

    fn rebind_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let old = std::mem::replace(&mut frames.last_mut().unwrap().regs[slot.0 as usize], val);
        self.heap.release_value(&old);
    }

    pub(crate) fn assign_var_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let existing_ref = match frames.last().unwrap().regs[slot.0 as usize] {
            Value::Ref(rid) => Some(rid),
            _ => None,
        };
        if let Some(rid) = existing_ref {
            self.heap.set_ref_val(rid, val);
        } else {
            self.rebind_slot(frames, slot, val);
        }
    }

    fn ensure_var_ref(&mut self, frames: &mut [CallFrame], slot: Reg) -> RefId {
        if let Value::Ref(rid) = frames.last().unwrap().regs[slot.0 as usize] {
            return rid;
        }
        let existing = std::mem::replace(
            &mut frames.last_mut().unwrap().regs[slot.0 as usize],
            Value::Undefined,
        );
        let init = if matches!(existing, Value::Undefined) {
            Value::Null
        } else {
            existing
        };
        let rid = self.heap.alloc_ref(init);
        frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Ref(rid);
        rid
    }

    fn collect_keys(&mut self, frames: &[CallFrame], start: Reg, count: u32) -> Vec<ArrayKey> {
        let mut keys = Vec::with_capacity(count as usize);
        for i in 0..count {
            let v = self.read_deref(frames, Reg(start.0 + i));
            keys.push(ArrayKey::from_value(&v));
            self.heap.release_value(&v);
        }
        keys
    }

    pub(crate) fn separate_var_array_clean(
        &mut self,
        frames: &mut [CallFrame],
        slot: Reg,
    ) -> ArrayId {
        match frames.last().unwrap().regs[slot.0 as usize].clone() {
            Value::Array(id) => {
                let sep = self.heap.separate_array(id);
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(sep);
                sep
            }
            Value::Ref(rid) => match self.heap.ref_val(rid).clone() {
                Value::Array(id) => {
                    if self.heap.array_refcount(id) == 1 {
                        id
                    } else {
                        self.heap.retain_array(id);
                        let sep = self.heap.separate_array(id);
                        self.heap.set_ref_val(rid, Value::Array(sep));
                        sep
                    }
                }
                _ => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.heap.set_ref_val(rid, Value::Array(id));
                    id
                }
            },
            old => {
                let id = self.heap.alloc_array(PhpArray::new());
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(id);
                self.heap.release_value(&old);
                id
            }
        }
    }

    fn walk_writable_array(&mut self, mut cur: ArrayId, keys: &[ArrayKey]) -> ArrayId {
        for key in keys {
            let next = self.heap.array(cur).get(key).cloned();
            cur = match next {
                Some(Value::Array(child)) => {
                    if self.heap.array_refcount(child) == 1 {
                        child
                    } else {
                        self.heap.retain_array(child);
                        let sep = self.heap.separate_array(child);
                        if let Some(old) = self
                            .heap
                            .array_mut(cur)
                            .insert(key.clone(), Value::Array(sep))
                        {
                            self.heap.release_value(&old);
                        }
                        sep
                    }
                }
                Some(Value::Ref(rid)) => match self.heap.ref_val(rid).clone() {
                    Value::Array(child) => {
                        if self.heap.array_refcount(child) == 1 {
                            child
                        } else {
                            self.heap.retain_array(child);
                            let sep = self.heap.separate_array(child);
                            self.heap.set_ref_val(rid, Value::Array(sep));
                            sep
                        }
                    }
                    _ => {
                        let child = self.heap.alloc_array(PhpArray::new());
                        self.heap.set_ref_val(rid, Value::Array(child));
                        child
                    }
                },
                _ => {
                    let child = self.heap.alloc_array(PhpArray::new());
                    if let Some(old) = self
                        .heap
                        .array_mut(cur)
                        .insert(key.clone(), Value::Array(child))
                    {
                        self.heap.release_value(&old);
                    }
                    child
                }
            };
        }
        cur
    }

    fn array_path_assign(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
        append: bool,
        val: Value,
    ) {
        let root = self.separate_var_array_clean(frames, base_slot);
        if append {
            let target = self.walk_writable_array(root, keys);
            self.heap.array_mut(target).push(val);
            return;
        }
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        let existing_ref = match self.heap.array(target).get(last_key) {
            Some(Value::Ref(rid)) => Some(*rid),
            _ => None,
        };
        if let Some(rid) = existing_ref {
            self.heap.set_ref_val(rid, val);
        } else if let Some(old) = self.heap.array_mut(target).insert(last_key.clone(), val) {
            self.heap.release_value(&old);
        }
    }

    fn array_path_update(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
        inc: bool,
        pre: bool,
    ) -> Value {
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        let cur_slot = self.heap.array(target).get(last_key).cloned();
        let old = match &cur_slot {
            Some(v) => self.heap.clone_deref(v),
            None => Value::Null,
        };
        let next = if inc {
            old.php_inc(&self.heap)
        } else {
            old.php_dec(&self.heap)
        };
        if let Some(Value::Ref(rid)) = cur_slot {
            self.heap.set_ref_val(rid, next.clone());
        } else if let Some(prev) = self
            .heap
            .array_mut(target)
            .insert(last_key.clone(), next.clone())
        {
            self.heap.release_value(&prev);
        }
        if pre {
            self.heap.retain_value(&next);
            self.heap.release_value(&old);
            next
        } else {
            old
        }
    }

    fn ensure_array_elem_ref(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
    ) -> RefId {
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        if let Some(Value::Ref(rid)) = self.heap.array(target).get(last_key) {
            return *rid;
        }
        let existing = match self.heap.array(target).get(last_key).cloned() {
            Some(v) => {
                self.heap.retain_value(&v);
                v
            }
            None => Value::Null,
        };
        let rid = self.heap.alloc_ref(existing);
        if let Some(old) = self
            .heap
            .array_mut(target)
            .insert(last_key.clone(), Value::Ref(rid))
        {
            self.heap.release_value(&old);
        }
        rid
    }

    fn ensure_array_pos_ref(&mut self, array_id: ArrayId, pos: usize) -> RefId {
        if let Some((_, Value::Ref(rid))) = self.heap.array(array_id).entry_at(pos) {
            return *rid;
        }
        let existing = self
            .heap
            .array(array_id)
            .entry_at(pos)
            .expect("live entry")
            .1
            .clone();
        let rid = self.heap.alloc_ref(existing);
        self.heap
            .array_mut(array_id)
            .entry_mut_at(pos)
            .expect("live entry")
            .1 = Value::Ref(rid);
        rid
    }

    fn array_path_unset(&mut self, frames: &mut [CallFrame], base_slot: Reg, keys: &[ArrayKey]) {
        if keys.is_empty() {
            return;
        }
        if !matches!(
            self.heap
                .deref_value(&frames.last().unwrap().regs[base_slot.0 as usize]),
            Value::Array(_)
        ) {
            return;
        }
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty");
        let target = self.walk_writable_array(root, prefix);
        if let Some(old) = self.heap.array_mut(target).remove(last_key) {
            self.heap.release_value(&old);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_user_call(
        &mut self,
        frames: &mut Vec<CallFrame>,
        target_ref: FuncRef,
        closure_id: Option<crate::heap::ClosureId>,
        this_obj: Option<ObjectId>,
        called_class: Option<Vec<u8>>,
        declaring_class: Option<Vec<u8>>,
        ctor_return_obj: Option<ObjectId>,
        spec: &CallSpec,
        caller_unit: UnitId,
        return_dst: Reg,
        caller_strict: bool,
        line: Option<u32>,
    ) -> Result<(), ExceptionId> {
        if frames.len() >= self.budget.max_call_depth {
            return Err(self.alloc_exc(
                b"Error",
                format!(
                    "Maximum call stack depth ({}) exceeded",
                    self.budget.max_call_depth
                ),
                caller_unit,
                line,
            ));
        }

        let callee = self.chunk(target_ref).clone();
        let mut new_regs = vec![Value::Undefined; callee.register_count as usize];
        self.bind_frame_superglobals(target_ref, &mut new_regs, false);

        if let (Some(ts), Some(oid)) = (callee.this_slot, this_obj) {
            self.heap.retain_object(oid);
            new_regs[ts.0 as usize] = Value::Object(oid);
        }

        if let Some(cid) = closure_id {
            let captured = self.heap.closure(cid).captures.clone();
            for (spec_cap, val) in callee.captures.iter().zip(captured) {
                self.heap.retain_value(&val);
                new_regs[spec_cap.slot.0 as usize] = val;
            }
        }

        let mut bound: Vec<Option<usize>> = vec![None; callee.params.len()];
        let mut variadic_extra: Vec<(Option<Vec<u8>>, usize)> = Vec::new();
        let variadic_idx = callee.params.iter().position(|p| p.variadic);
        let mut pos_idx = 0usize;

        for (arg_i, arg) in spec.args.iter().enumerate() {
            if let Some(name_const) = arg.name {
                let arg_name = self.const_bytes(caller_unit, name_const).to_vec();
                if let Some(p_idx) = callee.params.iter().position(|p| p.name == arg_name) {
                    if bound[p_idx].is_some() {
                        for r in new_regs {
                            self.heap.release_value(&r);
                        }
                        return Err(self.alloc_exc(
                            b"Error",
                            format!(
                                "Named parameter ${} overwrites previous argument",
                                String::from_utf8_lossy(&arg_name)
                            ),
                            caller_unit,
                            line,
                        ));
                    }
                    bound[p_idx] = Some(arg_i);
                } else if variadic_idx.is_some() {
                    variadic_extra.push((Some(arg_name), arg_i));
                } else {
                    for r in new_regs {
                        self.heap.release_value(&r);
                    }
                    return Err(self.alloc_exc(
                        b"Error",
                        format!(
                            "Unknown named parameter ${}",
                            String::from_utf8_lossy(&arg_name)
                        ),
                        caller_unit,
                        line,
                    ));
                }
            } else if Some(pos_idx) == variadic_idx {
                variadic_extra.push((None, arg_i));
            } else if pos_idx < callee.params.len() {
                bound[pos_idx] = Some(arg_i);
                pos_idx += 1;
            }
        }

        for (p_idx, param) in callee.params.iter().enumerate() {
            if param.variadic {
                let mut arr = PhpArray::new();
                for (opt_name, arg_i) in &variadic_extra {
                    let arg = &spec.args[*arg_i];
                    let raw = self.read_deref(frames, arg.reg);
                    let val = if let Some(hint) = &param.type_hint {
                        match check_or_coerce_type(&raw, hint, caller_strict, &self.heap) {
                            Ok(v) => {
                                self.heap.retain_value(&v);
                                self.heap.release_value(&raw);
                                v
                            }
                            Err(msg) => {
                                self.heap.release_value(&raw);
                                for (_, ev) in arr.raw_entries().iter().flatten() {
                                    self.heap.release_value(ev);
                                }
                                for r in new_regs {
                                    self.heap.release_value(&r);
                                }
                                return Err(self.alloc_exc(
                                    b"TypeError",
                                    format!(
                                        "{}(): Argument #{} (${}) {msg}",
                                        String::from_utf8_lossy(&callee.name),
                                        p_idx + 1,
                                        String::from_utf8_lossy(&param.name)
                                    ),
                                    caller_unit,
                                    line,
                                ));
                            }
                        }
                    } else {
                        raw
                    };
                    if let Some(name) = opt_name {
                        arr.insert(ArrayKey::Bytes(name.clone()), val);
                    } else {
                        arr.push(val);
                    }
                }
                let arr_id = self.heap.alloc_array(arr);
                new_regs[param.slot.0 as usize] = Value::Array(arr_id);
                continue;
            }

            if let Some(arg_i) = bound[p_idx] {
                let arg = &spec.args[arg_i];
                if param.by_ref {
                    if let Some(src_slot) = arg.ref_slot {
                        let rid = self.ensure_var_ref(frames, src_slot);
                        self.heap.retain_ref(rid);
                        new_regs[param.slot.0 as usize] = Value::Ref(rid);
                        continue;
                    }
                    for r in new_regs {
                        self.heap.release_value(&r);
                    }
                    return Err(self.alloc_exc(
                        b"Error",
                        "Cannot pass non-variable by reference".to_string(),
                        caller_unit,
                        line,
                    ));
                }

                let raw = self.read_deref(frames, arg.reg);
                let val = if let Some(hint) = &param.type_hint {
                    match check_or_coerce_type(&raw, hint, caller_strict, &self.heap) {
                        Ok(v) => {
                            self.heap.retain_value(&v);
                            self.heap.release_value(&raw);
                            v
                        }
                        Err(msg) => {
                            self.heap.release_value(&raw);
                            for r in new_regs {
                                self.heap.release_value(&r);
                            }
                            return Err(self.alloc_exc(
                                b"TypeError",
                                format!(
                                    "{}(): Argument #{} (${}) {msg}",
                                    String::from_utf8_lossy(&callee.name),
                                    p_idx + 1,
                                    String::from_utf8_lossy(&param.name)
                                ),
                                caller_unit,
                                line,
                            ));
                        }
                    }
                } else {
                    raw
                };
                new_regs[param.slot.0 as usize] = val;
            } else if let Some(def_c) = param.default_const {
                new_regs[param.slot.0 as usize] =
                    self.units[target_ref.unit.0].constants[def_c.0 as usize].to_value();
            } else {
                for r in new_regs {
                    self.heap.release_value(&r);
                }
                return Err(self.alloc_exc(
                    b"ArgumentCountError",
                    format!(
                        "Too few arguments to function {}()",
                        String::from_utf8_lossy(&callee.name)
                    ),
                    caller_unit,
                    line,
                ));
            }
        }

        if callee.is_generator {
            let gid = self.heap.alloc_generator(GeneratorObject {
                func_ref: target_ref,
                regs: new_regs,
                pc: 0,
                status: GeneratorStatus::Created,
                current_key: Value::Null,
                current_val: Value::Null,
                return_val: Value::Null,
                next_int_key: 0,
                yield_dst: None,
            });
            self.write_temp(frames, return_dst, Value::Generator(gid));
            return Ok(());
        }

        frames.push(CallFrame {
            func_ref: target_ref,
            regs: new_regs,
            pc: 0,
            return_dst: Some(return_dst),
            capture_nested_return: false,
            called_class,
            declaring_class,
            active_generator: None,
            ctor_return_obj,
            is_include: false,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        });
        Ok(())
    }

    fn throw_exception(
        &mut self,
        frames: &mut Vec<CallFrame>,
        exc_id: ExceptionId,
        mut throw_pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        let thrown_class = self.heap.exception(exc_id).class_name.clone();

        while frames.len() > stop_depth {
            let func_ref = frames.last().unwrap().func_ref;
            let regions = self.chunk(func_ref).exception_regions.clone();
            let frame = frames.last_mut().unwrap();

            for region in &regions {
                let pc32 = throw_pc as u32;
                if pc32 >= region.try_start && pc32 < region.try_end {
                    for catch in &region.catches {
                        if exception_matches_catch(&thrown_class, &catch.class_name) {
                            if let Some(slot) = catch.var_slot {
                                let old = std::mem::replace(
                                    &mut frame.regs[slot.0 as usize],
                                    Value::Exception(exc_id),
                                );
                                self.heap.release_value(&old);
                            } else {
                                self.heap.release_exception(exc_id);
                            }
                            frame.pc = catch.target as usize;
                            return Ok(());
                        }
                    }
                    if let Some(ft) = region.finally_target {
                        frame.finally_stack.push(PendingAction::Throw(exc_id));
                        frame.pc = ft as usize;
                        return Ok(());
                    }
                }
                if let Some(ft) = region.finally_target
                    && pc32 >= region.try_end
                    && pc32 < ft
                {
                    frame.finally_stack.push(PendingAction::Throw(exc_id));
                    frame.pc = ft as usize;
                    return Ok(());
                }
            }

            let popped = frames.pop().expect("active frame");
            self.release_frame(popped);
            if let Some(caller) = frames.last() {
                throw_pc = caller.pc.saturating_sub(1);
            }
        }

        let exc = self.heap.exception(exc_id).clone();
        self.heap.release_exception(exc_id);
        Err(Diagnostic::runtime_error(
            format!(
                "Uncaught {}: {}",
                String::from_utf8_lossy(&exc.class_name),
                String::from_utf8_lossy(&exc.message)
            ),
            exc.file,
            Some(exc.line),
        ))
    }

    fn alloc_value_error(
        &mut self,
        err: ValueError,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> ExceptionId {
        let msg = match err {
            ValueError::DivisionByZero => "Division by zero",
            ValueError::ModuloByZero => "Modulo by zero",
        };
        self.alloc_exc(b"DivisionByZeroError", msg.to_string(), unit_id, line)
    }

    fn invoke_builtin(
        &mut self,
        name: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        let lower: Vec<u8> = name.iter().map(u8::to_ascii_lowercase).collect();
        if let Some(outcome) =
            self.try_invoke_stdlib_builtin(&lower, spec, frames, host, unit_id, line)?
        {
            return Ok(outcome);
        }
        let val = match lower.as_slice() {
            b"var_dump" => {
                for arg in &spec.args {
                    let val = &frames.last().unwrap().regs[arg.reg.0 as usize];
                    let bytes = val.var_dump_bytes(&self.heap);
                    self.write_output(&bytes, host).map_err(|err| {
                        Diagnostic::runtime_error(
                            format!("stdout write error: {err}"),
                            self.units[unit_id.0].source_path.clone(),
                            line,
                        )
                    })?;
                }
                Ok(Value::Null)
            }
            b"print_r" => {
                if let Some(first) = spec.args.first() {
                    let val = &frames.last().unwrap().regs[first.reg.0 as usize];
                    let bytes = val.print_r_bytes(&self.heap);
                    let return_str = spec.args.get(1).is_some_and(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                    });
                    if return_str {
                        return Ok(BuiltinOutcome::Value(Value::Bytes(bytes)));
                    }
                    self.write_output(&bytes, host).map_err(|err| {
                        Diagnostic::runtime_error(
                            format!("stdout write error: {err}"),
                            self.units[unit_id.0].source_path.clone(),
                            line,
                        )
                    })?;
                }
                Ok(Value::Bool(true))
            }
            b"spl_autoload_register" => {
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.autoloaders.push(cb);
                }
                Ok(Value::Bool(true))
            }
            b"gc_collect_cycles" => {
                let collected = self.run_cycle_gc(frames, host)?;
                Ok(Value::Int(collected as i64))
            }
            b"class_exists" | b"interface_exists" => {
                let cname = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let autoload = spec.args.get(1).is_none_or(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let found = if autoload {
                    self.ensure_class_loaded(frames, &cname, host)?
                } else {
                    self.classes.contains_key(&normalize_class_name(&cname))
                };
                Ok(Value::Bool(found))
            }
            b"count" => {
                let count = if let Some(first) = spec.args.first() {
                    let v = self.read_deref(frames, first.reg);
                    let c = match &v {
                        Value::Array(id) => self.heap.array(*id).len() as i64,
                        Value::Object(oid) => {
                            let cname = self.heap.object(*oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if let Some(m) = self
                                .classes
                                .get(&ckey)
                                .and_then(|c| c.methods.get(b"count".as_slice()).cloned())
                            {
                                let r = self.invoke_method_returning_value(
                                    frames,
                                    m,
                                    Some(*oid),
                                    cname,
                                    Vec::new(),
                                    host,
                                )?;
                                let n = r.to_int(&self.heap);
                                self.heap.release_value(&r);
                                n
                            } else {
                                1
                            }
                        }
                        _ => 1,
                    };
                    self.heap.release_value(&v);
                    c
                } else {
                    0
                };
                Ok(Value::Int(count))
            }
            b"strlen" => {
                let len = spec.args.first().map_or(0, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize]
                        .to_echo_bytes(&self.heap)
                        .len() as i64
                });
                Ok(Value::Int(len))
            }
            b"str_replace" => {
                let search = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let replace = spec
                    .args
                    .get(1)
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let subject = spec
                    .args
                    .get(2)
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                Ok(Value::Bytes(replace_bytes(&subject, &search, &replace)))
            }
            b"strncmp" => {
                let a = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let b = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let n = spec
                    .args
                    .get(2)
                    .map_or(0, |x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_int(&self.heap)
                    })
                    .max(0) as usize;
                let sa = &a[..a.len().min(n)];
                let sb = &b[..b.len().min(n)];
                let cmp = match sa.cmp(sb) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                };
                Ok(Value::Int(cmp))
            }
            b"substr" => {
                let s = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let offset = spec.args.get(1).map_or(0, |x| {
                    frames.last().unwrap().regs[x.reg.0 as usize].to_int(&self.heap)
                });
                let len_opt = spec
                    .args
                    .get(2)
                    .map(|x| frames.last().unwrap().regs[x.reg.0 as usize].to_int(&self.heap));
                let slen = s.len() as i64;
                let start = if offset < 0 {
                    (slen + offset).max(0) as usize
                } else {
                    (offset as usize).min(s.len())
                };
                let end = match len_opt {
                    None => s.len(),
                    Some(l) if l < 0 => (slen + l).max(start as i64) as usize,
                    Some(l) => (start + l as usize).min(s.len()),
                };
                Ok(Value::Bytes(s[start..end].to_vec()))
            }
            b"ltrim" => {
                let s = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let chars = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_else(|| b" \t\n\r\x00\x0b".to_vec());
                let start = s.iter().position(|b| !chars.contains(b)).unwrap_or(s.len());
                Ok(Value::Bytes(s[start..].to_vec()))
            }
            b"rtrim" => {
                let s = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let chars = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_else(|| b" \t\n\r\x00\x0b".to_vec());
                let end = s
                    .iter()
                    .rposition(|b| !chars.contains(b))
                    .map_or(0, |i| i + 1);
                Ok(Value::Bytes(s[..end].to_vec()))
            }
            b"trim" => {
                let s = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let chars = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_else(|| b" \t\n\r\x00\x0b".to_vec());
                let start = s.iter().position(|b| !chars.contains(b)).unwrap_or(s.len());
                let end = s[start..]
                    .iter()
                    .rposition(|b| !chars.contains(b))
                    .map_or(start, |i| start + i + 1);
                Ok(Value::Bytes(s[start..end].to_vec()))
            }
            b"file_exists" => {
                let p = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let path = String::from_utf8_lossy(&p);
                Ok(Value::Bool(Path::new(path.as_ref()).exists()))
            }
            b"is_file" => {
                let p = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let path = String::from_utf8_lossy(&p);
                Ok(Value::Bool(Path::new(path.as_ref()).is_file()))
            }
            b"dirname" => {
                let p = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let levels = spec
                    .args
                    .get(1)
                    .map_or(1, |x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_int(&self.heap)
                    })
                    .max(1);
                let mut cur = PathBuf::from(String::from_utf8_lossy(&p).into_owned());
                for _ in 0..levels {
                    if let Some(parent) = cur.parent() {
                        cur = if parent.as_os_str().is_empty() {
                            PathBuf::from(".")
                        } else {
                            parent.to_path_buf()
                        };
                    }
                }
                Ok(Value::Bytes(
                    cur.to_string_lossy().into_owned().into_bytes(),
                ))
            }
            b"define" => {
                let cname = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let val = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |x| self.read_deref(frames, x.reg));
                if let Some(old) = self.constants.insert(cname, val) {
                    self.heap.release_value(&old);
                }
                Ok(Value::Bool(true))
            }
            b"defined" => {
                let cname = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                Ok(Value::Bool(self.constants.contains_key(&cname)))
            }
            b"array_key_exists" => {
                let key = spec
                    .args
                    .first()
                    .map_or(Value::Null, |x| self.read_deref(frames, x.reg));
                let arr_val = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |x| self.read_deref(frames, x.reg));
                let found = if let Value::Array(id) = arr_val {
                    let k = ArrayKey::from_value(&key);
                    self.heap.array(id).get(&k).is_some()
                } else {
                    false
                };
                self.heap.release_value(&key);
                self.heap.release_value(&arr_val);
                Ok(Value::Bool(found))
            }
            b"is_array" => Ok(Value::Bool(spec.args.first().is_some_and(|x| {
                matches!(
                    self.heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                    Value::Array(_)
                )
            }))),
            b"is_string" => Ok(Value::Bool(spec.args.first().is_some_and(|x| {
                matches!(
                    self.heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                    Value::Bytes(_)
                )
            }))),
            b"is_int" => Ok(Value::Bool(spec.args.first().is_some_and(|x| {
                matches!(
                    self.heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                    Value::Int(_)
                )
            }))),
            b"is_null" => Ok(Value::Bool(spec.args.first().is_some_and(|x| {
                matches!(
                    self.heap
                        .deref_value(&frames.last().unwrap().regs[x.reg.0 as usize]),
                    Value::Null | Value::Undefined
                )
            }))),
            b"str_starts_with" => {
                let hay = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let needle = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                Ok(Value::Bool(hay.starts_with(&needle)))
            }
            b"str_contains" => {
                let hay = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let needle = spec
                    .args
                    .get(1)
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let found =
                    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle.as_slice());
                Ok(Value::Bool(found))
            }
            _ => {
                return Err(Diagnostic::runtime_error(
                    format!(
                        "Uncaught Error: Call to undefined function {}()",
                        String::from_utf8_lossy(name)
                    ),
                    self.units[unit_id.0].source_path.clone(),
                    line,
                ));
            }
        }?;
        Ok(BuiltinOutcome::Value(val))
    }
}

fn find_enclosing_finally(chunk: &FunctionChunk, instr_pc: usize) -> Option<u32> {
    let pc32 = instr_pc as u32;
    for region in &chunk.exception_regions {
        if let Some(ft) = region.finally_target
            && pc32 >= region.try_start
            && pc32 < ft
        {
            return Some(ft);
        }
    }
    None
}

fn is_builtin_exception_class(name: &[u8]) -> bool {
    matches!(
        normalize_class_name(name).as_str(),
        "exception"
            | "runtimeexception"
            | "invalidargumentexception"
            | "logicexception"
            | "domainexception"
            | "outofboundsexception"
            | "jsonexception"
            | "reflectionexception"
            | "pdoexception"
            | "error"
            | "typeerror"
            | "valueerror"
            | "arithmeticerror"
            | "divisionbyzeroerror"
            | "argumentcounterror"
            | "unhandledmatcherror"
    )
}

fn replace_bytes(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(replacement);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}
