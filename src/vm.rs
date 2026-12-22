use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::budget::ExecutionBudget;
use crate::budget::{CHECK_INTERVAL, LimitKind, Meter};
use crate::bytecode::{
    CallArg, CallSpec, ClassKind, ConstId, Constant, FuncId, FuncRef, FunctionChunk, IncludeKind,
    Instruction, Program, Reg, TypeHint, UnitId, Visibility, verify_program,
};
use crate::capability::Capabilities;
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
    ArrayId, ArrayKey, ClassConstant, ClassDef, ClosureId, ClosureObject, ExceptionId,
    ExceptionObject, FinalizeEvent, ForeachTarget, GeneratorId, GeneratorObject, GeneratorStatus,
    Heap, NativeHandle, ObjectId, ObjectInstance, PendingAction, PhpArray, RefId, RuntimeAttribute,
    RuntimeMethodDef, RuntimePropDef, exception_matches_catch, normalize_class_name,
};
use crate::host::{Diagnostic, DiagnosticKind, Host};
use crate::http::HttpContext;
use crate::ini::{DisplayErrors, IniSettings};
use crate::json::{
    JSON_HEX_TAG, JSON_PRETTY_PRINT, JSON_THROW_ON_ERROR, JSON_UNESCAPED_SLASHES,
    JSON_UNESCAPED_UNICODE,
};
use crate::pdo::PdoRegistry;
use crate::source::SourceFile;
use crate::stdlib::BuiltinOutcome;
use crate::value::{
    TypeEnv, Value, ValueError, check_or_coerce_type, given_type_name, type_hint_display,
};

/// Observable outcome of executing a verified bytecode `Program`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub steps_executed: u64,
}

/// Native re-entrancy limit (user code called from built-ins, destructors, generators, ...).
/// Each level costs a real Rust stack frame, unlike ordinary PHP calls.
const DEFAULT_NATIVE_DEPTH: usize = 200;

/// Web output held back so that headers can still change (PHP's production `output_buffering`).
const RESPONSE_BUFFER: usize = 4096;

/// Most that is read from a file whose size is unknown (pipes, `/proc`, devices).
const MAX_UNSIZED_READ: u64 = 16 * 1024 * 1024;

/// Live cycle-capable values that trigger the first automatic collection (as in PHP).
const GC_THRESHOLD: usize = 10_001;

pub(crate) const E_WARNING: i64 = 2;
pub(crate) const E_NOTICE: i64 = 8;
pub(crate) const E_USER_ERROR: i64 = 256;
pub(crate) const E_USER_WARNING: i64 = 512;
pub(crate) const E_USER_NOTICE: i64 = 1024;
pub(crate) const E_DEPRECATED: i64 = 8192;
pub(crate) const E_USER_DEPRECATED: i64 = 16384;
pub(crate) const E_ALL: i64 = 30719;
/// Errors `@` does not silence.
const E_UNSILENCEABLE: i64 = 4437;

/// A warning, notice or deprecation raised by the engine or `trigger_error()`.
#[derive(Debug, Clone)]
pub(crate) struct PhpError {
    pub(crate) level: i64,
    pub(crate) message: String,
    pub(crate) file: Option<PathBuf>,
    pub(crate) line: u32,
}

/// An error waiting for the user's handler, which runs once the current instruction is done.
#[derive(Debug)]
struct PendingError {
    error: PhpError,
    /// `error_reporting()` as the handler must see it.
    reporting: i64,
}

#[derive(Debug)]
pub(crate) struct CallFrame {
    pub(crate) func_ref: FuncRef,
    pub(crate) regs: Vec<Value>,
    pub(crate) pc: usize,
    /// Address of the instruction being executed (the call site while a callee is running).
    cur_pc: usize,
    pub(crate) return_dst: Option<Reg>,
    /// When true, store frame return value in `Vm::nested_return` instead of a caller register.
    pub(crate) capture_nested_return: bool,
    /// Class scope of the currently executing method (for visibility, `self`, `parent`, `static`).
    pub(crate) called_class: Option<Vec<u8>>,
    pub(crate) declaring_class: Option<Vec<u8>>,
    /// When running a generator step, points to the active `GeneratorId`.
    pub(crate) active_generator: Option<GeneratorId>,
    /// When returning from a constructor, return the newly created object handle.
    pub(crate) ctor_return_obj: Option<NewInstance>,
    /// When returning from an `include`/`require`, default return value is `int(1)`.
    pub(crate) is_include: bool,
    /// Runs in the variable scope of the frame below (`include`, `eval`).
    shares_scope: bool,
    foreach_stack: Vec<ForeachTarget>,
    finally_stack: Vec<PendingAction>,
    /// `static $var` cells when the callee is a closure object (each closure has its own).
    closure_statics: Vec<RefId>,
    /// Shared variable cells created dynamically by `global` or `include`/`require` in this scope.
    extra_vars: HashMap<Vec<u8>, RefId>,
    /// `Vm::suppress_depth` at frame entry, restored on every exit and exception landing.
    suppress_base: u32,
}

impl CallFrame {
    fn new(func_ref: FuncRef, regs: Vec<Value>) -> Self {
        Self {
            func_ref,
            regs,
            pc: 0,
            cur_pc: 0,
            return_dst: None,
            capture_nested_return: false,
            called_class: None,
            declaring_class: None,
            active_generator: None,
            ctor_return_obj: None,
            is_include: false,
            shares_scope: false,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
            closure_statics: Vec::new(),
            extra_vars: HashMap::new(),
            suppress_base: 0,
        }
    }
}

/// Object under construction, owned by its `__construct()` / `__clone()` frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewInstance {
    pub(crate) oid: ObjectId,
    /// PHP still runs the destructor of a clone whose `__clone()` threw, but never that of an
    /// object whose constructor did not complete.
    pub(crate) is_clone: bool,
}

/// Resolved call target plus the scope it runs in. Handles are borrowed from the caller.
pub(crate) struct Callee {
    func_ref: FuncRef,
    closure: Option<ClosureId>,
    this_obj: Option<ObjectId>,
    called_class: Option<Vec<u8>>,
    declaring_class: Option<Vec<u8>>,
    new_instance: Option<NewInstance>,
}

impl Callee {
    fn function(func_ref: FuncRef) -> Self {
        Self {
            func_ref,
            closure: None,
            this_obj: None,
            called_class: None,
            declaring_class: None,
            new_instance: None,
        }
    }

    fn method(m: &RuntimeMethodDef, this_obj: Option<ObjectId>, called_class: Vec<u8>) -> Self {
        Self {
            this_obj,
            called_class: Some(called_class),
            declaring_class: Some(m.owner_class.clone()),
            ..Self::function(m.func_ref)
        }
    }
}

/// Source position a call is made from, for argument errors.
struct CallSite {
    unit: UnitId,
    line: Option<u32>,
    /// False when a built-in function performs the call (e.g. an `array_map()` callback).
    from_user_code: bool,
}

/// Arguments matched to parameters. Values are owned.
struct BoundArgs {
    params: Vec<Option<Value>>,
    /// Collected by a variadic parameter: `(name, value)`.
    extra: Vec<(Option<Vec<u8>>, Value)>,
    passed: usize,
}

/// How a suspended generator is resumed.
enum Resume {
    Send(Value),
    Throw(Value),
}

/// Register-based virtual machine with generational heap, CoW arrays, reference cells,
/// OOP classes/inheritance/interfaces/traits/enums, attributes, Reflection, JSON, SPL,
/// deterministic `__destruct()`, cycle GC, namespaces, `include`/`require`, autoload,
/// and suspendable generators.
pub struct Vm {
    budget: ExecutionBudget,
    pub(crate) heap: Heap,
    pub(crate) units: Vec<Arc<Program>>,
    pub(crate) fn_table: HashMap<Vec<u8>, FuncRef>,
    pub(crate) classes: HashMap<String, Arc<ClassDef>>,
    pub(crate) autoloaders: Vec<Value>,
    pub(crate) constants: HashMap<Vec<u8>, Value>,
    pub(crate) superglobals: HashMap<Vec<u8>, RefId>,
    pub(crate) cli_args: Vec<String>,
    pub(crate) streams: HashMap<i64, crate::ext_fs::Stream>,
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
    /// Exception that ended the script, kept for the user's exception handler.
    uncaught: Option<Value>,
    nested_return: Option<Value>,
    /// Exception travelling through native Rust frames (see `raise`).
    pending_throw: Option<Value>,
    /// Values parked by native code while user code runs, kept visible to the cycle collector.
    native_roots: Vec<Value>,
    /// `static $var` cells of plain functions and methods: `(function, declaring class, index)`.
    fn_statics: HashMap<(FuncRef, Option<Vec<u8>>, u32), RefId>,
    /// Array constants materialized once per constant-pool entry (shared copy-on-write).
    const_arrays: HashMap<(usize, u32), ArrayId>,
    native_depth: usize,
    included_files: HashSet<PathBuf>,
    /// The same files in loading order.
    pub(crate) included_order: Vec<PathBuf>,
    steps: u64,
    pub(crate) suppress_depth: u32,
    pub(crate) ini: IniSettings,
    pub(crate) caps: Arc<Capabilities>,
    pub(crate) meter: Meter,
    /// `steps` value at which the budgets are checked next.
    next_check: u64,
    max_native_depth: usize,
    pub(crate) gc_enabled: bool,
    gc_threshold: usize,
    /// PHP runs neither destructors nor `finally` blocks after a fatal error.
    destructors_disabled: bool,
    /// Levels accepted by each entry of `error_handlers`.
    pub(crate) error_handler_masks: Vec<i64>,
    pub(crate) exception_handlers: Vec<Value>,
    pending_errors: Vec<PendingError>,
    /// `error_reporting()` while an error handler runs for a silenced error.
    pub(crate) handler_reporting: Option<i64>,
    in_error_handler: bool,
    report_fatals: bool,
    pub(crate) last_error: Option<PhpError>,
    pub(crate) locale: Vec<u8>,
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
        constants.insert(b"PHP_INT_MAX".to_vec(), Value::Int(i64::MAX));
        constants.insert(b"PHP_INT_MIN".to_vec(), Value::Int(i64::MIN));
        constants.insert(b"PHP_FLOAT_EPSILON".to_vec(), Value::Float(f64::EPSILON));
        constants.insert(b"NAN".to_vec(), Value::Float(f64::NAN));
        constants.insert(b"INF".to_vec(), Value::Float(f64::INFINITY));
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
            uncaught: None,
            nested_return: None,
            pending_throw: None,
            native_roots: Vec::new(),
            fn_statics: HashMap::new(),
            const_arrays: HashMap::new(),
            native_depth: 0,
            included_files: HashSet::new(),
            included_order: Vec::new(),
            steps: 0,
            suppress_depth: 0,
            ini: IniSettings::default(),
            caps: Arc::new(Capabilities::classic()),
            meter: Meter::start(&budget),
            next_check: 0,
            max_native_depth: DEFAULT_NATIVE_DEPTH,
            gc_enabled: true,
            gc_threshold: GC_THRESHOLD,
            destructors_disabled: false,
            error_handler_masks: Vec::new(),
            exception_handlers: Vec::new(),
            pending_errors: Vec::new(),
            handler_reporting: None,
            in_error_handler: false,
            report_fatals: false,
            last_error: None,
            locale: b"C".to_vec(),
        }
    }

    /// Apply INI configuration; its limits replace those of the budget.
    pub fn set_ini(&mut self, ini: IniSettings) {
        self.budget.memory_limit = ini.memory_limit();
        self.budget.cpu_time = ini.max_execution_time();
        if let Some(tz) = ini.get("date.timezone").filter(|tz| *tz != "UTC") {
            self.default_timezone = tz.to_string();
        }
        self.ini = ini;
    }

    pub fn set_capabilities(&mut self, caps: Arc<Capabilities>) {
        self.caps = caps;
    }

    /// Allow deeper native recursion on threads known to have a large stack.
    pub fn set_max_native_depth(&mut self, depth: usize) {
        self.max_native_depth = depth;
    }

    /// Print a fatal error as soon as it ends the script, before shutdown functions run, instead
    /// of leaving that to the caller of `execute`.
    pub fn report_fatals(&mut self) {
        self.report_fatals = true;
    }

    /// The budget that ended the run, if any.
    pub fn limit_hit(&self) -> Option<LimitKind> {
        self.meter.hit
    }

    // --- Budgets ---

    /// Periodic check; the dispatch loop calls it when `steps` reaches `next_check`.
    #[cold]
    #[inline(never)]
    fn check_budgets(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        if self.steps >= self.budget.max_steps {
            return Err(self.limit_error(frames, LimitKind::Steps, 0));
        }
        self.next_check = (self.steps + CHECK_INTERVAL).min(self.budget.max_steps);
        if self.gc_enabled && self.heap.cyclic_live() >= self.gc_threshold {
            self.run_cycle_gc(frames, host, false)?;
            self.gc_threshold = GC_THRESHOLD.max(self.heap.cyclic_live().saturating_mul(2));
        }
        match self.meter.check(self.steps) {
            Some(kind) => Err(self.limit_error(frames, kind, 0)),
            None => Ok(()),
        }
    }

    /// After a call that may have waited, check the time limits before the next instruction.
    pub(crate) fn clock_moved(&mut self) {
        self.meter.clock_moved();
        self.next_check = 0;
    }

    /// Report an elapsed time limit ahead of the error that cutting the wait short produced.
    pub(crate) fn after_wait(&mut self, frames: &[CallFrame]) -> Result<(), Diagnostic> {
        match self.meter.check_clocks() {
            Some(kind) => Err(self.limit_error(frames, kind, 0)),
            None => Ok(()),
        }
    }

    /// Fail before allocating `bytes` if the memory limit cannot accommodate them.
    pub(crate) fn reserve_memory(
        &mut self,
        frames: &[CallFrame],
        bytes: usize,
    ) -> Result<(), Diagnostic> {
        if bytes >= 4096 && self.meter.would_exceed_memory(bytes) {
            return Err(self.limit_error(frames, LimitKind::Memory, bytes));
        }
        Ok(())
    }

    /// Fatal error for an exhausted budget. PHP code cannot catch it.
    pub(crate) fn limit_error(
        &mut self,
        frames: &[CallFrame],
        kind: LimitKind,
        requested: usize,
    ) -> Diagnostic {
        let secs = |d: Option<std::time::Duration>| {
            let n = d.map_or(0.0, |d| d.as_secs_f64());
            format!("{n} second{}", if n == 1.0 { "" } else { "s" })
        };
        let msg = match kind {
            LimitKind::Steps => {
                format!("execution step limit ({}) exceeded", self.budget.max_steps)
            }
            LimitKind::Memory => format!(
                "Allowed memory size of {} bytes exhausted (tried to allocate {} bytes)",
                self.budget.memory_limit.unwrap_or(0),
                requested.max(4096)
            ),
            LimitKind::CpuTime => format!(
                "Maximum execution time of {} exceeded",
                secs(self.budget.cpu_time)
            ),
            LimitKind::WallTime => format!(
                "Maximum wall-clock time of {} exceeded",
                secs(self.budget.wall_time)
            ),
        };
        self.meter.grant_shutdown_grace(kind);
        self.budget.max_steps = self.budget.max_steps.saturating_add(1_000_000);
        self.next_check = 0;
        self.destructors_disabled = true;
        let (unit, line) = self.current_site(frames);
        let mut diag = Diagnostic::limit_exceeded(msg);
        diag.path = self.units.get(unit.0).and_then(|u| u.source_path.clone());
        diag.location = line.map(|l| crate::source::LineCol { line: l, col: 1 });
        diag
    }

    /// Change `memory_limit` while running.
    pub(crate) fn update_memory_limit(&mut self) {
        self.budget.memory_limit = self.ini.memory_limit();
        self.meter.set_memory_limit(self.budget.memory_limit);
    }

    /// `set_time_limit()` / `ini_set('max_execution_time')`.
    pub(crate) fn update_time_limit(&mut self) {
        self.budget.cpu_time = self.ini.max_execution_time();
        self.meter.restart_cpu_limit(self.budget.cpu_time);
    }

    pub(crate) fn stream_limit(&self) -> usize {
        self.budget.max_open_streams
    }

    // --- Errors ---

    /// Raise a PHP warning, notice or deprecation.
    pub(crate) fn report_error(&mut self, host: &mut dyn Host, error: PhpError) {
        let configured = self
            .handler_reporting
            .unwrap_or_else(|| self.ini.error_reporting());
        let reporting = if self.suppress_depth > 0 {
            configured & E_UNSILENCEABLE
        } else {
            configured
        };
        let handled = !self.in_error_handler
            && self
                .error_handlers
                .last()
                .is_some_and(|h| !matches!(h, Value::Null))
            && self
                .error_handler_masks
                .last()
                .is_some_and(|m| m & error.level != 0);
        if handled {
            self.pending_errors.push(PendingError { error, reporting });
            return;
        }
        self.display_error(host, &error, reporting);
        self.last_error = Some(error);
    }

    fn display_error(&mut self, host: &mut dyn Host, error: &PhpError, reporting: i64) {
        if reporting & error.level == 0 {
            return;
        }
        let mut diag =
            Diagnostic::warning(error.message.clone(), error.file.clone(), Some(error.line));
        diag.label = Some(match error.level {
            E_NOTICE | E_USER_NOTICE => "Notice",
            E_DEPRECATED | E_USER_DEPRECATED => "Deprecated",
            E_USER_ERROR => "Fatal error",
            _ => "Warning",
        });
        self.display_diagnostic(host, &diag);
    }

    /// Print a diagnostic where `display_errors` says.
    pub fn display_diagnostic(&mut self, host: &mut dyn Host, diag: &Diagnostic) {
        match self.ini.display_errors() {
            DisplayErrors::Stderr => {
                let _ = host.write_stderr(&diag.format_cli());
            }
            DisplayErrors::Stdout => {
                let mut text = b"\n".to_vec();
                text.extend_from_slice(&diag.format_cli());
                let _ = self.write_output(&text, host);
            }
            DisplayErrors::Off => host.log(&diag.format_cli()),
        }
    }

    /// Pass queued errors to the user's handler.
    fn deliver_errors(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        while !self.pending_errors.is_empty() {
            let PendingError { error, reporting } = self.pending_errors.remove(0);
            let Some(handler) = self.error_handlers.last().cloned() else {
                self.display_error(host, &error, reporting);
                continue;
            };
            self.heap.retain_value(&handler);
            let file = error
                .file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut args = vec![
                Value::Int(error.level),
                Value::Bytes(error.message.clone().into_bytes()),
                Value::Bytes(file.into_bytes()),
                Value::Int(i64::from(error.line)),
            ];
            if let Ok(ResolvedCallable::Builtin(_)) =
                self.resolve_callable(frames, &handler, host)?
            {
                args.truncate(2);
            }
            self.in_error_handler = true;
            let saved = self.handler_reporting.replace(reporting);
            let suppressed = std::mem::take(&mut self.suppress_depth);
            let outcome = self.invoke_callable_returning_value(frames, handler, args, host);
            self.suppress_depth = suppressed;
            self.handler_reporting = saved;
            self.in_error_handler = false;
            let ret = outcome?;
            // `false` asks for the standard handling.
            if matches!(ret, Value::Bool(false)) {
                self.display_error(host, &error, reporting);
                self.last_error = Some(error);
            }
            self.heap.release_value(&ret);
        }
        Ok(())
    }

    pub(crate) fn write_output(
        &mut self,
        bytes: &[u8],
        host: &mut dyn Host,
    ) -> std::io::Result<()> {
        if let Some(buf) = self.ob_stack.last_mut() {
            buf.extend_from_slice(bytes);
            Ok(())
        } else if self.http.is_web && !self.http.headers_sent {
            self.http.pending_body.extend_from_slice(bytes);
            if self.http.pending_body.len() > RESPONSE_BUFFER {
                self.send_response_head(host)?;
            }
            Ok(())
        } else {
            host.write_stdout(bytes)?;
            // PHP ends the script at the first output after the client has gone.
            if host.client_aborted() && self.ini.get("ignore_user_abort") != Some("1") {
                self.exiting.get_or_insert(0);
            }
            Ok(())
        }
    }

    /// Send status and headers, then the body produced so far. They cannot change afterwards.
    pub(crate) fn send_response_head(&mut self, host: &mut dyn Host) -> std::io::Result<()> {
        if !self.http.is_web || self.http.headers_sent {
            return Ok(());
        }
        self.http.headers_sent = true;
        host.begin_response(self.http.status_code, &self.http.final_headers())?;
        host.write_stdout(&std::mem::take(&mut self.http.pending_body))
    }

    /// `flush()`: hand everything written so far to the client.
    pub(crate) fn flush_response(&mut self, host: &mut dyn Host) -> Result<(), Diagnostic> {
        self.send_response_head(host)
            .map_err(|e| Diagnostic::runtime_error(format!("stdout write error: {e}"), None, None))
    }

    /// End the script as `exit($code)` does, once the current instruction completes.
    pub(crate) fn request_exit(&mut self, code: i32) {
        self.exiting = Some(code);
    }

    /// Whole file, subject to the capability profile and the memory limit.
    pub(crate) fn read_file(&self, path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let file = self.caps.open_read(path.as_ref())?;
        let len = file.metadata()?.len();
        if self
            .meter
            .would_exceed_memory(usize::try_from(len).unwrap_or(usize::MAX))
        {
            return Err(std::io::ErrorKind::OutOfMemory.into());
        }
        let mut out = Vec::with_capacity(len as usize);
        // A file may keep growing (or be a device): stop at a bounded size.
        file.take(len.max(MAX_UNSIZED_READ)).read_to_end(&mut out)?;
        Ok(out)
    }

    pub(crate) fn heap_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }

    /// Highest memory use of the run so far, as `memory_limit` counts it.
    pub fn peak_memory(&self) -> usize {
        self.meter.memory_peak()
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
        // PHP's default `variables_order` exposes the environment in both arrays.
        let mut env = PhpArray::new();
        let mut server = PhpArray::new();
        for (k, v) in std::env::vars_os() {
            let k = k.to_string_lossy();
            if self.caps.may_read_env(&k) {
                let key = ArrayKey::from_value(&Value::Bytes(k.as_bytes().to_vec()));
                let v = Value::Bytes(v.to_string_lossy().as_bytes().to_vec());
                env.insert(key.clone(), v.clone());
                server.insert(key, v);
            }
        }
        for name in [
            "PHP_SELF",
            "SCRIPT_NAME",
            "SCRIPT_FILENAME",
            "PATH_TRANSLATED",
        ] {
            let v = args.first().map_or("", String::as_str);
            let v = Value::Bytes(v.as_bytes().to_vec());
            server.insert(ArrayKey::Bytes(name.as_bytes().to_vec()), v);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        for (name, v) in [
            ("DOCUMENT_ROOT", Value::Bytes(Vec::new())),
            ("REQUEST_TIME", Value::Int(now.as_secs() as i64)),
            ("REQUEST_TIME_FLOAT", Value::Float(now.as_secs_f64())),
        ] {
            server.insert(ArrayKey::Bytes(name.as_bytes().to_vec()), v);
        }
        self.set_superglobal_array(b"_ENV", env);
        self.set_superglobal_array(b"_SERVER", server);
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
        self.http.is_web = sapi != "cli";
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
        let unit = Arc::clone(&self.units[func_ref.unit.0]);
        for (vname, slot) in &unit.functions[func_ref.func.0 as usize].var_slots {
            if !(vname.starts_with(b"_") || include_cli_argv) {
                continue;
            }
            if let Some(&rid) = self.superglobals.get(vname) {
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
        if let Some(p) = &program.source_path
            && !p.to_string_lossy().ends_with("eval()'d code")
            && self.included_files.insert(p.clone())
        {
            self.included_order.push(p.clone());
        }
        // Register named non-method functions from this compilation unit.
        for (idx, chunk) in program.functions.iter().enumerate().skip(1) {
            if !chunk.name.starts_with(b"{closure") && !chunk.name.windows(2).any(|w| w == b"::") {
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
        self.units.push(Arc::new(program));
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
        self.meter = Meter::start(&self.budget);
        let entry_unit = self.load_unit(program.clone())?;
        let entry_ref = FuncRef {
            unit: entry_unit,
            func: FuncId(0),
        };
        let mut main_regs = vec![Value::Undefined; self.chunk(entry_ref).register_count as usize];
        self.bind_frame_superglobals(entry_ref, &mut main_regs, true);
        let mut frames = vec![CallFrame::new(entry_ref, main_regs)];

        let result = self.run_until_depth(&mut frames, 0, host);
        self.shutdown(&mut frames, result, host)
    }

    /// Run shutdown functions and destructors, then release every root the VM owns.
    fn shutdown(
        &mut self,
        frames: &mut Vec<CallFrame>,
        mut result: Result<ExecOutcome, Diagnostic>,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        // `exit()` ends the script, not the shutdown sequence.
        self.exiting = None;
        if let Some(exc) = self.uncaught.take()
            && let Some(handler) = self.exception_handlers.pop()
        {
            let outcome = self.invoke_callable_returning_value(frames, handler, vec![exc], host);
            result = outcome.map(|v| {
                self.heap.release_value(&v);
                ExecOutcome {
                    exit_code: self.exiting.unwrap_or(255),
                    steps_executed: self.steps,
                }
            });
            self.exiting = None;
        }
        if self.report_fatals
            && let Err(diag) = &result
        {
            let diag = diag.clone();
            self.display_diagnostic(host, &diag);
        }
        for cb in std::mem::take(&mut self.shutdown_callbacks) {
            let outcome = self
                .invoke_callable_returning_value(frames, cb, Vec::new(), host)
                .map(|v| self.heap.release_value(&v));
            let exited = self.exiting.take();
            self.note_shutdown_outcome(&mut result, outcome, host);
            if let Some(code) = exited {
                if let Ok(out) = &mut result {
                    out.exit_code = code;
                }
                break;
            }
        }
        // Flush any remaining active output buffers to host.
        for buf in std::mem::take(&mut self.ob_stack) {
            if !buf.is_empty() {
                let _ = self.write_output(&buf, host);
            }
        }
        self.error_handler_masks.clear();
        let handlers = std::mem::take(&mut self.error_handlers);
        for h in handlers
            .into_iter()
            .chain(std::mem::take(&mut self.exception_handlers))
        {
            self.heap.release_value(&h);
        }

        while let Some(frame) = self.pop_frame(frames) {
            self.release_frame(frame);
            let outcome = self.process_finalizers(frames, host);
            self.note_shutdown_outcome(&mut result, outcome, host);
        }
        // Persist active HTTP session before releasing superglobals.
        if self.http.session_started {
            let sess_arr = self.read_superglobal_array(b"_SESSION");
            self.http.save_or_destroy_session(sess_arr, &self.heap);
        }
        for cb in std::mem::take(&mut self.autoloaders) {
            self.heap.release_value(&cb);
        }
        // Empty static properties and static variables first, keeping the (now null) cells valid
        // for destructors that still read them.
        let cells: Vec<RefId> = self
            .classes
            .values()
            .flat_map(|c| c.static_props.values().copied())
            .chain(self.fn_statics.values().copied())
            .collect();
        for cell in cells {
            self.heap.set_ref_val(cell, Value::Null);
        }
        for (_, rid) in std::mem::take(&mut self.superglobals) {
            self.heap.release_ref(rid);
        }
        self.streams.clear();
        if let Some(v) = self.nested_return.take() {
            self.heap.release_value(&v);
        }
        let outcome = self.process_finalizers(frames, host);
        self.note_shutdown_outcome(&mut result, outcome, host);
        let outcome = self.run_cycle_gc(frames, host, true).map(|_| ());
        self.note_shutdown_outcome(&mut result, outcome, host);

        // No user code runs past this point: drop the class table and constants.
        let mut released: Vec<*const ClassDef> = Vec::new();
        for (_, cdef) in std::mem::take(&mut self.classes) {
            // `class_alias()` registers the same definition under several names.
            if released.contains(&Arc::as_ptr(&cdef)) {
                continue;
            }
            released.push(Arc::as_ptr(&cdef));
            for cell in cdef.static_props.values() {
                self.heap.release_ref(*cell);
            }
            for c in cdef.constants.values() {
                self.heap.release_value(&c.value);
            }
            for (_, _, oid) in &cdef.enum_cases {
                self.heap.release_object(*oid);
            }
        }
        for (_, cell) in std::mem::take(&mut self.fn_statics) {
            self.heap.release_ref(cell);
        }
        for (_, v) in std::mem::take(&mut self.constants) {
            self.heap.release_value(&v);
        }
        for (_, id) in std::mem::take(&mut self.const_arrays) {
            self.heap.release_array(id);
        }
        let _ = self.process_finalizers(frames, host);
        let _ = self.run_cycle_gc(frames, host, true);
        let _ = self.process_finalizers(frames, host);
        for rid in self.pdo.clear_returning_refs() {
            self.heap.release_ref(rid);
        }
        result
    }

    /// Record the first failure of the shutdown sequence (e.g. a throwing destructor).
    fn note_shutdown_outcome(
        &mut self,
        result: &mut Result<ExecOutcome, Diagnostic>,
        outcome: Result<(), Diagnostic>,
        host: &mut dyn Host,
    ) {
        self.exiting = None;
        if let Some(exc) = self.pending_throw.take() {
            self.heap.release_value(&exc);
        }
        if let Err(diag) = outcome
            && result.is_ok()
        {
            if self.report_fatals {
                self.display_diagnostic(host, &diag);
            }
            *result = Err(diag);
        }
    }

    // --- Exceptions across native frames ---

    /// Start propagating an exception through native Rust frames.
    ///
    /// Built-ins that run user code return the resulting `Err` with `?`; the innermost
    /// `run_until_depth` that still has PHP frames below it re-throws the exception there.
    pub(crate) fn raise(&mut self, exc_id: ExceptionId) -> Diagnostic {
        self.raise_value(Value::Exception(exc_id))
    }

    pub(crate) fn raise_value(&mut self, thrown: Value) -> Diagnostic {
        let diag = self.uncaught_diagnostic_value(&thrown);
        if let Some(old) = self.pending_throw.replace(thrown) {
            self.heap.release_value(&old);
        }
        diag
    }

    /// Class, message, file and line of a throwable.
    fn throwable_parts(&self, val: &Value) -> (String, String, Option<PathBuf>, u32) {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        match self.heap.deref_value(val) {
            Value::Exception(eid) => {
                let e = self.heap.exception(*eid);
                (
                    text(&e.class_name),
                    text(&e.message),
                    e.file.clone(),
                    e.line,
                )
            }
            Value::Object(oid) => {
                let obj = self.heap.object(*oid);
                let prop = |name: &[u8]| obj.props.get(name).map(|v| v.to_echo_bytes(&self.heap));
                let file = prop(b"file").filter(|f| !f.is_empty());
                let line = obj.props.get(b"line".as_slice());
                (
                    text(&obj.class_name),
                    text(&prop(b"message").unwrap_or_default()),
                    file.map(|f| PathBuf::from(text(&f))),
                    line.map_or(0, |v| v.to_int(&self.heap).max(0) as u32),
                )
            }
            _ => ("Throwable".to_string(), String::new(), None, 0),
        }
    }

    /// `Class: message in file:line` plus trace, as `Throwable::__toString()` prints it.
    fn describe_throwable(&self, val: &Value) -> String {
        let (class, msg, file, line) = self.throwable_parts(val);
        let file = file.map(|f| f.display().to_string()).unwrap_or_default();
        let sep = if msg.is_empty() { "" } else { ": " };
        format!("{class}{sep}{msg} in {file}:{line}\nStack trace:\n#0 {{main}}")
    }

    fn uncaught_diagnostic_value(&self, val: &Value) -> Diagnostic {
        let (_, _, file, line) = self.throwable_parts(val);
        Diagnostic::runtime_error(
            format!("Uncaught {}\n  thrown", self.describe_throwable(val)),
            file,
            Some(line),
        )
    }

    /// Uncatchable error at the current instruction.
    pub(crate) fn fatal_here(&self, frames: &[CallFrame], message: String) -> Diagnostic {
        let (unit, line) = self.current_site(frames);
        let path = self.units.get(unit.0).and_then(|u| u.source_path.clone());
        Diagnostic::runtime_error(message, path, line)
    }

    /// Report a comparison of values nested too deeply to be finite.
    fn finish_compare(&mut self, frames: &[CallFrame]) -> Result<(), Diagnostic> {
        if self.heap.take_compare_overflow() {
            let msg = "Nesting level too deep - recursive dependency?".to_string();
            return Err(self.fatal_here(frames, msg));
        }
        Ok(())
    }

    /// `get_resource_type()` of a live or closed resource.
    pub(crate) fn resource_kind(&self, id: i64) -> &'static str {
        // STDIN, STDOUT and STDERR are not in the stream table.
        if self.streams.contains_key(&id) || (0..=3).contains(&id) {
            "stream"
        } else {
            "Unknown"
        }
    }

    /// Unit and line of the instruction currently executing in the innermost PHP frame.
    fn current_site(&self, frames: &[CallFrame]) -> (UnitId, Option<u32>) {
        frames.last().map_or((UnitId(0), None), |f| {
            (
                f.func_ref.unit,
                self.chunk(f.func_ref).line_map.get(f.cur_pc).copied(),
            )
        })
    }

    /// Allocate and `raise` an exception located at the current instruction.
    pub(crate) fn raise_error(
        &mut self,
        frames: &[CallFrame],
        class_name: &[u8],
        message: String,
    ) -> Diagnostic {
        let (unit, line) = self.current_site(frames);
        let exc = self.alloc_exc(class_name, message, unit, line);
        self.raise(exc)
    }

    /// Execute VM loop until call stack shrinks to `stop_depth` (or exit/halt/error).
    fn run_until_depth(
        &mut self,
        frames: &mut Vec<CallFrame>,
        stop_depth: usize,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        if self.native_depth >= self.max_native_depth {
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum nesting depth of native callbacks ({}) exceeded",
                self.max_native_depth
            )));
        }
        self.native_depth += 1;
        let mut result = self.run_loop(frames, stop_depth, host);
        while result.is_err() && frames.len() > stop_depth {
            // A native call made by one of our frames failed with a PHP exception: throw it at
            // the calling instruction and keep going if some frame handles it.
            let Some(exc) = self.pending_throw.take() else {
                break;
            };
            let at = frames.last().map_or(0, |f| f.cur_pc);
            result = match self.throw_value(frames, exc, at, stop_depth) {
                Ok(()) => self.run_loop(frames, stop_depth, host),
                Err(diag) => {
                    self.native_depth -= 1;
                    return Err(diag);
                }
            };
        }
        self.native_depth -= 1;
        result
    }

    /// Push `frame` (its suppression base is the current `@` depth).
    fn push_frame(&mut self, frames: &mut Vec<CallFrame>, mut frame: CallFrame) {
        frame.suppress_base = self.suppress_depth;
        frames.push(frame);
    }

    /// Pop the innermost frame, closing any `@` it left open.
    fn pop_frame(&mut self, frames: &mut Vec<CallFrame>) -> Option<CallFrame> {
        let frame = frames.pop()?;
        self.suppress_depth = frame.suppress_base;
        Some(frame)
    }

    /// Run `frame` to completion from native code and return its value.
    fn enter_frame(
        &mut self,
        frames: &mut Vec<CallFrame>,
        mut frame: CallFrame,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        if frames.len() >= self.budget.max_call_depth || self.native_depth >= self.max_native_depth
        {
            self.release_frame(frame);
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            )));
        }
        frame.capture_nested_return = true;
        // A return value already waiting for an outer native caller must survive this call.
        let parked = self.nested_return.take();
        let was_parked = parked.is_some();
        self.native_roots.extend(parked);
        let base_depth = frames.len();
        self.push_frame(frames, frame);
        let outcome = self.run_until_depth(frames, base_depth, host);
        let ret = self.nested_return.take();
        if was_parked {
            self.nested_return = self.native_roots.pop();
        }
        match outcome {
            Ok(_) => Ok(ret.unwrap_or(Value::Null)),
            Err(diag) => {
                if let Some(v) = ret {
                    self.heap.release_value(&v);
                }
                Err(diag)
            }
        }
    }

    fn run_loop(
        &mut self,
        frames: &mut Vec<CallFrame>,
        stop_depth: usize,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        // Keep the current unit alive on the Rust stack so chunks, call specs and constant names
        // are borrowed, never cloned, on the per-instruction path.
        let mut unit = Arc::clone(&self.units[0]);
        let mut cached_unit = UnitId(0);
        loop {
            if let Some(code) = self.exiting {
                // The global scope outlives `exit()`: shutdown functions run before its
                // objects are destroyed.
                while frames.len() > stop_depth.max(1) {
                    let popped = self.pop_frame(frames).expect("active frame");
                    self.release_frame(popped);
                }
                return Ok(ExecOutcome {
                    exit_code: code,
                    steps_executed: self.steps,
                });
            }
            if self.heap.has_pending_finalizers() {
                self.process_finalizers(frames, host)?;
                if self.exiting.is_some() {
                    continue;
                }
            }
            if !self.pending_errors.is_empty() && !self.in_error_handler {
                self.deliver_errors(frames, host)?;
                if self.exiting.is_some() {
                    continue;
                }
            }
            if frames.len() <= stop_depth {
                return Ok(ExecOutcome {
                    exit_code: 0,
                    steps_executed: self.steps,
                });
            }

            let func_ref = frames.last().unwrap().func_ref;
            let unit_id = func_ref.unit;
            if unit_id != cached_unit {
                unit = Arc::clone(&self.units[unit_id.0]);
                cached_unit = unit_id;
            }
            let chunk: &FunctionChunk = &unit.functions[func_ref.func.0 as usize];
            let instr_pc = frames.last().unwrap().pc;
            let Some(&instr) = chunk.instructions.get(instr_pc) else {
                let default_ret = if frames.last().unwrap().is_include {
                    Value::Int(1)
                } else {
                    Value::Null
                };
                self.complete_frame_return(frames, default_ret);
                continue;
            };

            if self.steps >= self.next_check || self.heap.take_large_copy() {
                self.check_budgets(frames, host)?;
                if self.heap.has_pending_finalizers() {
                    continue;
                }
            }
            self.steps += 1;

            {
                let f = frames.last_mut().unwrap();
                f.cur_pc = instr_pc;
                f.pc += 1;
            }
            let line = chunk.line_map.get(instr_pc).copied();

            match instr {
                Instruction::LoadConst { dst, constant } => {
                    let val = self.const_value(unit_id, constant);
                    self.write_temp(frames, dst, val);
                }
                Instruction::ReadConst { dst, name } => {
                    let cname = unit_bytes(&unit, name).to_vec();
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
                        let var_name = String::from_utf8_lossy(unit_bytes(&unit, name));
                        let msg = format!("Undefined variable ${var_name}");
                        self.emit_warning(host, msg, unit_id, line);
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
                            if let Some(m) = self.find_method(&ckey, b"offsetget") {
                                self.heap.retain_value(&key_val);
                                match self.invoke_method_returning_value(
                                    frames,
                                    m,
                                    Some(*oid),
                                    cname,
                                    vec![key_val.clone()],
                                    host,
                                ) {
                                    Ok(v) => v,
                                    Err(diag) => {
                                        self.heap.release_value(&arr_val);
                                        self.heap.release_value(&key_val);
                                        return Err(diag);
                                    }
                                }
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
                    let iterates_array = matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[src.0 as usize]),
                        Value::Array(_)
                    );
                    let target = if by_ref && iterates_array {
                        // Follow the variable itself, so the body and the iteration always see
                        // the same array even after copy-on-write separation.
                        let ref_id = self.ensure_var_ref(frames, src);
                        self.heap.retain_ref(ref_id);
                        ForeachTarget::RefArray { ref_id, pos: 0 }
                    } else {
                        let val = self.read_deref(frames, src);
                        self.foreach_target(frames, val, host)?
                    };
                    frames.last_mut().unwrap().foreach_stack.push(target);
                }
                Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    by_ref,
                    end_target,
                } => {
                    let is_user_iter = matches!(
                        frames.last().unwrap().foreach_stack.last(),
                        Some(ForeachTarget::UserIterator { .. })
                    );
                    if is_user_iter {
                        let (oid, already_started) =
                            match frames.last_mut().unwrap().foreach_stack.last_mut().unwrap() {
                                ForeachTarget::UserIterator { oid, started } => {
                                    let was = *started;
                                    *started = true;
                                    (*oid, was)
                                }
                                _ => unreachable!(),
                            };
                        let cname = self.heap.object(oid).class_name.clone();
                        let ckey = normalize_class_name(&cname);
                        if already_started && let Some(m) = self.find_method(&ckey, b"next") {
                            let v = self.invoke_method_returning_value(
                                frames,
                                m,
                                Some(oid),
                                cname.clone(),
                                Vec::new(),
                                host,
                            )?;
                            self.heap.release_value(&v);
                        }
                        let is_valid = if let Some(m) = self.find_method(&ckey, b"valid") {
                            let v = self.invoke_method_returning_value(
                                frames,
                                m,
                                Some(oid),
                                cname.clone(),
                                Vec::new(),
                                host,
                            )?;
                            let b = v.to_bool(&self.heap);
                            self.heap.release_value(&v);
                            b
                        } else {
                            false
                        };
                        if !is_valid {
                            let popped = frames.last_mut().unwrap().foreach_stack.pop().unwrap();
                            self.heap.release_value(&popped.handle());
                            frames.last_mut().unwrap().pc = end_target as usize;
                        } else {
                            let cur_val = if let Some(m) = self.find_method(&ckey, b"current") {
                                self.invoke_method_returning_value(
                                    frames,
                                    m,
                                    Some(oid),
                                    cname.clone(),
                                    Vec::new(),
                                    host,
                                )?
                            } else {
                                Value::Null
                            };
                            if let Some(ks) = key_slot {
                                let key_val = if let Some(m) = self.find_method(&ckey, b"key") {
                                    self.invoke_method_returning_value(
                                        frames,
                                        m,
                                        Some(oid),
                                        cname,
                                        Vec::new(),
                                        host,
                                    )?
                                } else {
                                    Value::Null
                                };
                                self.assign_var_slot(frames, ks, key_val);
                            }
                            self.assign_var_slot(frames, val_slot, cur_val);
                        }
                        continue;
                    }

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
                                self.resume_generator(
                                    frames,
                                    gid,
                                    Resume::Send(Value::Null),
                                    host,
                                )?;
                            }
                        } else if self.heap.generator(gid).status == GeneratorStatus::Suspended {
                            self.resume_generator(frames, gid, Resume::Send(Value::Null), host)?;
                        }
                        if self.heap.generator(gid).status != GeneratorStatus::Suspended {
                            let popped = frames.last_mut().unwrap().foreach_stack.pop().unwrap();
                            self.heap.release_value(&popped.handle());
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

                    match self.advance_foreach_array(frames) {
                        None => {
                            let popped = frames
                                .last_mut()
                                .unwrap()
                                .foreach_stack
                                .pop()
                                .expect("active foreach");
                            self.heap.release_value(&popped.handle());
                            frames.last_mut().unwrap().pc = end_target as usize;
                        }
                        Some((array_id, idx)) => {
                            let (key, slot_val) = self
                                .heap
                                .array(array_id)
                                .entry_at(idx)
                                .expect("live entry")
                                .clone();
                            // Bind the value first: assigning the key may run arbitrary writes
                            // through references into the iterated array.
                            if by_ref {
                                let ref_id = self.ensure_array_pos_ref(array_id, idx);
                                self.heap.retain_ref(ref_id);
                                self.rebind_slot(frames, val_slot, Value::Ref(ref_id));
                            } else {
                                let val = self.heap.clone_deref(&slot_val);
                                self.assign_var_slot(frames, val_slot, val);
                            }
                            if let Some(ks) = key_slot {
                                self.assign_var_slot(frames, ks, key.to_value());
                            }
                        }
                    }
                }
                Instruction::ForeachEnd => {
                    if let Some(popped) = frames.last_mut().unwrap().foreach_stack.pop() {
                        self.heap.release_value(&popped.handle());
                    }
                }
                Instruction::Add { dst, lhs, rhs } => {
                    if let Some(union) = self.array_union(frames, lhs, rhs) {
                        self.write_temp(frames, dst, union);
                        continue;
                    }
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "+") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_add(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Sub { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "-") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_sub(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Mul { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "*") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_mul(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                Instruction::Div { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "/") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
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
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "%") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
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
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "**") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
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
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "&") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l & r));
                }
                Instruction::BitOr { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "|") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l | r));
                }
                Instruction::BitXor { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "^") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l ^ r));
                }
                Instruction::ShiftLeft { dst, lhs, rhs } => {
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "<<") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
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
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, ">>") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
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
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, Value::Int(ord));
                }
                Instruction::Concat { dst, lhs, rhs } => {
                    let l = self.read_deref(frames, lhs);
                    let mut out = self.stringify(frames, l, host)?;
                    let r = self.read_deref(frames, rhs);
                    let r = self.stringify(frames, r, host)?;
                    self.reserve_memory(frames, out.len() + r.len())?;
                    out.extend_from_slice(&r);
                    self.write_temp(frames, dst, Value::Bytes(out));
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
                    let bytes = self.stringify(frames, raw, host)?;
                    self.write_temp(frames, dst, Value::Bytes(bytes));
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
                    let cname = unit_bytes(&unit, name).to_vec();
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
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Neq { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Identical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::NotIdentical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Lt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Less),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Lte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Less | Ordering::Equal)
                    ));
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Gt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Greater),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                Instruction::Gte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Greater | Ordering::Equal)
                    ));
                    self.finish_compare(frames)?;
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
                Instruction::JumpFinally {
                    target,
                    foreach_depth,
                } => {
                    let action = PendingAction::Jump {
                        target,
                        foreach_depth,
                    };
                    self.leave_protected(frames, instr_pc, action, stop_depth)?;
                }
                Instruction::EnterFinally => {
                    let f = frames.last_mut().unwrap();
                    f.finally_stack.push(PendingAction::Continue);
                }
                Instruction::BindStatic {
                    slot,
                    index,
                    target,
                } => {
                    let cell = self.static_var_cell(frames, func_ref, index);
                    self.heap.retain_ref(cell);
                    let initialized = !matches!(self.heap.ref_val(cell), Value::Undefined);
                    self.rebind_slot(frames, slot, Value::Ref(cell));
                    if initialized {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                Instruction::BindGlobal { slot, name } => {
                    let vname = unit_bytes(&unit, name).to_vec();
                    if frames.len() > 1 {
                        let cell = self.ensure_frame_var_ref(frames, 0, &vname);
                        self.rebind_slot(frames, slot, Value::Ref(cell));
                    }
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
                        unit_bytes(&unit, cn).to_vec()
                    } else if let Some(cr) = class_reg {
                        let v = self.read_deref(frames, cr);
                        let b = v.to_echo_bytes(&self.heap);
                        self.heap.release_value(&v);
                        b.strip_prefix(b"\\").unwrap_or(&b).to_vec()
                    } else {
                        Vec::new()
                    };
                    let resolved = self.resolve_runtime_class_keyword(frames, &raw_name);
                    let spec = &chunk.call_specs[call_spec as usize];
                    let strict = chunk.strict_types;

                    // Built-in exception classes (`Exception`, `RuntimeException`, `TypeError`, etc.)
                    if is_builtin_exception_class(&resolved) {
                        let eid = self.construct_exception(frames, resolved, spec, unit_id, line);
                        self.write_temp(frames, dst, Value::Exception(eid));
                        continue;
                    }

                    // Built-in SPL / Reflection / stdClass objects
                    if let Some(outcome) = self.try_construct_builtin_object(
                        &resolved, spec, frames, host, unit_id, line,
                    )? {
                        self.finish_builtin(frames, dst, outcome, instr_pc, stop_depth)?;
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
                    if let Some(what) = uninstantiable_kind(cdef.kind) {
                        let exc = self.alloc_exc(
                            b"Error",
                            format!(
                                "Cannot instantiate {what} {}",
                                String::from_utf8_lossy(&cdef.name)
                            ),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }

                    let ctor = cdef.methods.get(b"__construct".as_slice()).cloned();
                    if let Some(m) = &ctor
                        && !self.can_access(frames, &m.owner_class, m.visibility)
                    {
                        let msg =
                            self.inaccessible_method_message(frames, m, &cdef.name, b"__construct");
                        let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }

                    let oid = self.allocate_instance(&cdef);
                    if self.is_throwable_class(&cdef.name) {
                        self.init_user_exception_location(oid, unit_id, line);
                    }
                    let Some(ctor) = ctor else {
                        if self.is_throwable_class(&cdef.name) {
                            self.apply_exception_ctor_args(oid, frames, spec, unit_id);
                        }
                        self.write_temp(frames, dst, Value::Object(oid));
                        continue;
                    };
                    let callee = Callee {
                        new_instance: Some(NewInstance {
                            oid,
                            is_clone: false,
                        }),
                        ..Callee::method(&ctor, Some(oid), cdef.name.clone())
                    };
                    if let Err(exc) =
                        self.push_user_call(frames, callee, spec, unit_id, dst, strict, line, host)
                    {
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                    }
                }
                Instruction::CloneObj { dst, src } => {
                    let val = self.read_deref(frames, src);
                    let Value::Object(oid) = val else {
                        self.heap.release_value(&val);
                        let exc = self.alloc_exc(
                            b"Error",
                            "__clone method called on non-object".to_string(),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    };
                    let key = normalize_class_name(&self.heap.object(oid).class_name);
                    let cdef = self.classes.get(&key).cloned();
                    let is_enum = cdef.as_ref().is_some_and(|c| c.kind == ClassKind::Enum);
                    if is_enum || self.heap.native_handle(oid).is_some() {
                        let cname = self.heap.object(oid).class_name.clone();
                        self.heap.release_object(oid);
                        let exc = self.alloc_exc(
                            b"Error",
                            format!(
                                "Trying to clone an uncloneable object of class {}",
                                String::from_utf8_lossy(&cname)
                            ),
                            unit_id,
                            line,
                        );
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let mut copy = self.heap.object(oid).clone();
                    copy.destroyed = false;
                    for v in copy.props.values_mut() {
                        *v = self.heap.clone_deref(v);
                    }
                    let class_name = copy.class_name.clone();
                    let new_oid = self.heap.alloc_object(copy);
                    self.heap.release_object(oid);

                    let clone_m = cdef.and_then(|c| c.methods.get(b"__clone".as_slice()).cloned());
                    let Some(m) = clone_m else {
                        self.write_temp(frames, dst, Value::Object(new_oid));
                        continue;
                    };
                    let callee = Callee {
                        new_instance: Some(NewInstance {
                            oid: new_oid,
                            is_clone: true,
                        }),
                        ..Callee::method(&m, Some(new_oid), class_name)
                    };
                    let no_args = CallSpec { args: Vec::new() };
                    if let Err(exc) = self
                        .push_user_call(frames, callee, &no_args, unit_id, dst, false, line, host)
                    {
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                    }
                }
                Instruction::PropGet {
                    dst,
                    obj,
                    prop,
                    quiet,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = unit_bytes(&unit, prop).to_vec();
                    match obj_val {
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            let ckey = normalize_class_name(&cname);
                            if let Some(pdef) = self.find_prop_def(&ckey, &prop_name)
                                && !self.can_access(frames, &pdef.owner_class, pdef.visibility)
                            {
                                if let Some(m) = self.find_method(&ckey, b"__get") {
                                    let res = self.invoke_method_returning_value(
                                        frames,
                                        m,
                                        Some(oid),
                                        cname,
                                        vec![Value::Bytes(prop_name)],
                                        host,
                                    );
                                    self.heap.release_object(oid);
                                    self.write_temp(frames, dst, res?);
                                    continue;
                                }
                                self.heap.release_object(oid);
                                if quiet {
                                    self.write_temp(frames, dst, Value::Null);
                                    continue;
                                }
                                let exc = self.alloc_exc(
                                    b"Error",
                                    format!(
                                        "Cannot access {} property {}::${}",
                                        visibility_name(pdef.visibility),
                                        String::from_utf8_lossy(&cname),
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
                                Some(Value::Undefined) if quiet => {
                                    self.heap.release_object(oid);
                                    self.write_temp(frames, dst, Value::Null);
                                }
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
                                    let magic = self.find_method(&ckey, b"__get");
                                    if let Some(m) = magic {
                                        let res = self.invoke_method_returning_value(
                                            frames,
                                            m,
                                            Some(oid),
                                            cname,
                                            vec![Value::Bytes(prop_name)],
                                            host,
                                        );
                                        self.heap.release_object(oid);
                                        self.write_temp(frames, dst, res?);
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
                    let prop_name = unit_bytes(&unit, prop).to_vec();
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
                                            "Cannot access {} property {}::${}",
                                            visibility_name(pd.visibility),
                                            String::from_utf8_lossy(&cname),
                                            String::from_utf8_lossy(&prop_name)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    continue;
                                }
                                if let Some(hint) = &pd.type_hint {
                                    let strict = chunk.strict_types;
                                    let scope = Some(pd.owner_class.as_slice());
                                    match self.coerce_typed(
                                        &new_val,
                                        hint,
                                        strict,
                                        scope,
                                        Some(cname.as_slice()),
                                    ) {
                                        Some(coerced) => {
                                            self.heap.retain_value(&coerced);
                                            self.heap.release_value(&new_val);
                                            self.heap.retain_value(&coerced);
                                            self.store_property(oid, prop_name, coerced.clone());
                                            self.heap.release_object(oid);
                                            self.write_temp(frames, dst, coerced);
                                        }
                                        None => {
                                            let msg = format!(
                                                "Cannot assign {} to property {}::${} of type {}",
                                                given_type_name(&new_val, &self.heap),
                                                String::from_utf8_lossy(&cname),
                                                String::from_utf8_lossy(&prop_name),
                                                type_hint_display(hint)
                                            );
                                            self.heap.release_value(&new_val);
                                            self.heap.release_object(oid);
                                            let exc =
                                                self.alloc_exc(b"TypeError", msg, unit_id, line);
                                            self.throw_exception(
                                                frames, exc, instr_pc, stop_depth,
                                            )?;
                                        }
                                    }
                                    continue;
                                }
                            } else if !self.heap.object(oid).props.contains_key(&prop_name)
                                && let Some(m) = self.find_method(&ckey, b"__set")
                            {
                                self.heap.retain_value(&new_val);
                                let res = self.invoke_method_returning_value(
                                    frames,
                                    m,
                                    Some(oid),
                                    cname,
                                    vec![Value::Bytes(prop_name), new_val.clone()],
                                    host,
                                );
                                self.heap.release_object(oid);
                                match res {
                                    Ok(v) => self.heap.release_value(&v),
                                    Err(diag) => {
                                        self.heap.release_value(&new_val);
                                        return Err(diag);
                                    }
                                }
                                self.write_temp(frames, dst, new_val);
                                continue;
                            }

                            self.heap.retain_value(&new_val);
                            self.store_property(oid, prop_name, new_val.clone());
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
                Instruction::PropPathAssign {
                    dst,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    append,
                    val,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = unit_bytes(&unit, prop).to_vec();
                    let keys = self.collect_keys(frames, key_start, key_count);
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
                                if !self.can_access(frames, &pd.owner_class, pd.visibility) {
                                    self.heap.release_value(&new_val);
                                    self.heap.release_object(oid);
                                    let exc = self.alloc_exc(
                                        b"Error",
                                        format!(
                                            "Cannot access {} property {}::${}",
                                            visibility_name(pd.visibility),
                                            String::from_utf8_lossy(&cname),
                                            String::from_utf8_lossy(&prop_name)
                                        ),
                                        unit_id,
                                        line,
                                    );
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                    continue;
                                }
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
                            }
                            let cur = self.heap.object(oid).props.get(&prop_name).cloned();
                            let root = match cur.as_ref().map(|v| self.heap.deref_value(v)) {
                                Some(Value::Array(aid)) => {
                                    let aid = *aid;
                                    if self.heap.array_refcount(aid) > 1 {
                                        self.heap.retain_array(aid);
                                        let cloned = self.heap.separate_array(aid);
                                        self.store_property(
                                            oid,
                                            prop_name.clone(),
                                            Value::Array(cloned),
                                        );
                                        cloned
                                    } else {
                                        aid
                                    }
                                }
                                _ => {
                                    let fresh = self.heap.alloc_array(PhpArray::new());
                                    self.store_property(
                                        oid,
                                        prop_name.clone(),
                                        Value::Array(fresh),
                                    );
                                    fresh
                                }
                            };
                            self.heap.retain_value(&new_val);
                            if append {
                                let target = self.walk_writable_array(root, &keys);
                                self.heap.array_mut(target).push(new_val.clone());
                            } else if let Some((last_key, prefix)) = keys.split_last() {
                                let target = self.walk_writable_array(root, prefix);
                                let existing_ref = match self.heap.array(target).get(last_key) {
                                    Some(Value::Ref(rid)) => Some(*rid),
                                    _ => None,
                                };
                                if let Some(rid) = existing_ref {
                                    self.heap.set_ref_val(rid, new_val.clone());
                                } else if let Some(old) = self
                                    .heap
                                    .array_mut(target)
                                    .insert(last_key.clone(), new_val.clone())
                                {
                                    self.heap.release_value(&old);
                                }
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
                Instruction::PropPathUnset {
                    obj,
                    prop,
                    key_start,
                    key_count,
                } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = unit_bytes(&unit, prop).to_vec();
                    let keys = self.collect_keys(frames, key_start, key_count);
                    if let Value::Object(oid) = obj_val {
                        let cur = self.heap.object(oid).props.get(&prop_name).cloned();
                        if let Some(Value::Array(aid)) =
                            cur.as_ref().map(|v| self.heap.deref_value(v)).cloned()
                        {
                            let root = if self.heap.array_refcount(aid) > 1 {
                                self.heap.retain_array(aid);
                                let cloned = self.heap.separate_array(aid);
                                self.store_property(oid, prop_name, Value::Array(cloned));
                                cloned
                            } else {
                                aid
                            };
                            if let Some((last_key, prefix)) = keys.split_last() {
                                let mut cur_aid = root;
                                let mut ok = true;
                                for k in prefix {
                                    match self.heap.array(cur_aid).get(k).cloned() {
                                        Some(v) => {
                                            if let Value::Array(next) = self.heap.deref_value(&v) {
                                                let next = *next;
                                                if self.heap.array_refcount(next) > 1 {
                                                    self.heap.retain_array(next);
                                                    let cloned = self.heap.separate_array(next);
                                                    if let Some(old) = self
                                                        .heap
                                                        .array_mut(cur_aid)
                                                        .insert(k.clone(), Value::Array(cloned))
                                                    {
                                                        self.heap.release_value(&old);
                                                    }
                                                    cur_aid = cloned;
                                                } else {
                                                    cur_aid = next;
                                                }
                                            } else {
                                                ok = false;
                                                break;
                                            }
                                        }
                                        None => {
                                            ok = false;
                                            break;
                                        }
                                    }
                                }
                                if ok
                                    && let Some(old) = self.heap.array_mut(cur_aid).remove(last_key)
                                {
                                    self.heap.release_value(&old);
                                }
                            }
                        }
                        self.heap.release_object(oid);
                    } else {
                        self.heap.release_value(&obj_val);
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
                    let prop_name = unit_bytes(&unit, prop).to_vec();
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
                        self.store_property(oid, prop_name, next);
                        self.heap.release_object(oid);
                        self.write_temp(frames, dst, out);
                    } else {
                        self.heap.release_value(&obj_val);
                        self.write_temp(frames, dst, Value::Null);
                    }
                }
                Instruction::PropUnset { obj, prop } => {
                    let obj_val = self.read_deref(frames, obj);
                    let prop_name = unit_bytes(&unit, prop).to_vec();
                    if let Value::Object(oid) = obj_val {
                        let inst = self.heap.object_mut(oid);
                        if let Some(old) = inst.props.remove(&prop_name) {
                            inst.prop_order.retain(|k| *k != prop_name);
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
                    let mname = unit_bytes(&unit, method).to_vec();
                    let mlower: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = &chunk.call_specs[call_spec as usize];
                    let strict = chunk.strict_types;

                    match obj_val {
                        Value::Generator(gid) => {
                            let res = self
                                .call_generator_method(frames, gid, &mname, &mlower, spec, host);
                            self.heap.release_generator(gid);
                            self.write_temp(frames, dst, res?);
                        }
                        Value::WeakRef(wid) => {
                            let target = self.heap.weak_ref_get(wid);
                            self.heap.release_weak_ref(wid);
                            if mlower != b"get" {
                                return Err(self.undefined_method(
                                    frames,
                                    b"WeakReference",
                                    &mname,
                                ));
                            }
                            let res = target.map_or(Value::Null, Value::Object);
                            self.heap.retain_value(&res);
                            self.write_temp(frames, dst, res);
                        }
                        Value::Exception(eid) => {
                            let res = self.call_exception_method(eid, &mlower);
                            let cname = self.heap.exception(eid).class_name.clone();
                            self.heap.release_exception(eid);
                            let Some(res) = res else {
                                return Err(self.undefined_method(frames, &cname, &mname));
                            };
                            self.write_temp(frames, dst, res);
                        }
                        Value::Object(oid) => {
                            let cname = self.heap.object(oid).class_name.clone();
                            let builtin = self.try_call_builtin_object_method(
                                oid, &cname, &mlower, spec, frames, host, unit_id, line,
                            );
                            match builtin {
                                Ok(Some(outcome)) => {
                                    self.heap.release_object(oid);
                                    self.finish_builtin(
                                        frames, dst, outcome, instr_pc, stop_depth,
                                    )?;
                                    continue;
                                }
                                Ok(None) => {}
                                Err(diag) => {
                                    self.heap.release_object(oid);
                                    return Err(diag);
                                }
                            }
                            let ckey = normalize_class_name(&cname);
                            let method_def = self.find_method(&ckey, &mlower);
                            let accessible = method_def.as_ref().is_some_and(|m| {
                                self.can_access(frames, &m.owner_class, m.visibility)
                            });
                            if let Some(m) = &method_def
                                && accessible
                            {
                                let this_obj = (!m.is_static).then_some(oid);
                                let res = self.push_user_call(
                                    frames,
                                    Callee::method(m, this_obj, cname),
                                    spec,
                                    unit_id,
                                    dst,
                                    strict,
                                    line,
                                    host,
                                );
                                self.heap.release_object(oid);
                                if let Err(exc) = res {
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else if method_def.is_none() && self.is_throwable_class(&cname) {
                                let res = self.call_user_exception_method(oid, &mlower);
                                self.heap.release_object(oid);
                                if let Some(v) = res {
                                    self.write_temp(frames, dst, v);
                                } else {
                                    let msg = format!(
                                        "Call to undefined method {}::{}()",
                                        String::from_utf8_lossy(&cname),
                                        String::from_utf8_lossy(&mname)
                                    );
                                    let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                }
                            } else if let Some(call_m) = self.find_method(&ckey, b"__call") {
                                let args = self.pack_magic_call_args(frames, mname, spec);
                                let res = self.invoke_method_returning_value(
                                    frames,
                                    call_m,
                                    Some(oid),
                                    cname,
                                    args,
                                    host,
                                );
                                self.heap.release_object(oid);
                                self.write_temp(frames, dst, res?);
                            } else {
                                self.heap.release_object(oid);
                                let msg = match &method_def {
                                    Some(m) => {
                                        self.inaccessible_method_message(frames, m, &cname, &mname)
                                    }
                                    None => format!(
                                        "Call to undefined method {}::{}()",
                                        String::from_utf8_lossy(&cname),
                                        String::from_utf8_lossy(&mname)
                                    ),
                                };
                                let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        other => {
                            let given = given_type_name(&other, &self.heap);
                            let method = String::from_utf8_lossy(&mname);
                            let msg = if matches!(other, Value::Closure(_) | Value::WeakRef(_)) {
                                format!("Call to undefined method {given}::{method}()")
                            } else {
                                format!("Call to a member function {method}() on {given}")
                            };
                            self.heap.release_value(&other);
                            let exc = self.alloc_exc(b"Error", msg, unit_id, line);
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
                    let raw = unit_bytes(&unit, class_name).to_vec();
                    let mname = unit_bytes(&unit, method).to_vec();
                    let mlower: Vec<u8> = mname.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = &chunk.call_specs[call_spec as usize];
                    let strict = chunk.strict_types;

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

                    if is_builtin_exception_class(&lookup_class)
                        && let Some(oid) = self.current_this_object(frames)
                        && self
                            .class_is_instance_of(&self.heap.object(oid).class_name, &lookup_class)
                    {
                        if mlower == b"__construct" {
                            self.apply_exception_ctor_args(oid, frames, spec, unit_id);
                            self.write_temp(frames, dst, Value::Null);
                            continue;
                        }
                        if let Some(res) = self.call_user_exception_method(oid, &mlower) {
                            self.write_temp(frames, dst, res);
                            continue;
                        }
                    }

                    if !self.ensure_class_loaded(frames, &lookup_class, host)? {
                        let class = String::from_utf8_lossy(&lookup_class);
                        let msg = if is_builtin_class(&lookup_class) {
                            let method = String::from_utf8_lossy(&mname);
                            format!("Call to undefined method {class}::{method}()")
                        } else {
                            format!("Class \"{class}\" not found")
                        };
                        let exc = self.alloc_exc(b"Error", msg, unit_id, line);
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
                    let cname = self
                        .classes
                        .get(&ckey)
                        .map_or_else(|| lookup_class.clone(), |c| c.name.clone());
                    let method_def = self.find_method(&ckey, &mlower);
                    // `$this` flows into `parent::m()`, `self::m()` and `Ancestor::m()` calls.
                    let this_obj = self.current_this_object(frames).filter(|oid| {
                        self.class_is_instance_of(&self.heap.object(*oid).class_name, &cname)
                    });
                    let accessible = method_def
                        .as_ref()
                        .is_some_and(|m| self.can_access(frames, &m.owner_class, m.visibility));
                    let magic_call = this_obj.and_then(|_| self.find_method(&ckey, b"__call"));
                    let magic_static = self.find_method(&ckey, b"__callstatic");

                    let error = if let Some(m) = &method_def
                        && accessible
                    {
                        if m.is_static || this_obj.is_some() {
                            let this_obj = this_obj.filter(|_| !m.is_static);
                            let scope = match this_obj {
                                Some(oid) => self.heap.object(oid).class_name.clone(),
                                None => lsb_class,
                            };
                            if let Err(exc) = self.push_user_call(
                                frames,
                                Callee::method(m, this_obj, scope),
                                spec,
                                unit_id,
                                dst,
                                strict,
                                line,
                                host,
                            ) {
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                            continue;
                        }
                        format!(
                            "Non-static method {}::{}() cannot be called statically",
                            String::from_utf8_lossy(&m.owner_class),
                            String::from_utf8_lossy(&m.name)
                        )
                    } else if let Some(call_m) = magic_call.or(magic_static) {
                        let this_obj = this_obj.filter(|_| !call_m.is_static);
                        let args = self.pack_magic_call_args(frames, mname, spec);
                        let res = self.invoke_method_returning_value(
                            frames, call_m, this_obj, lsb_class, args, host,
                        )?;
                        self.write_temp(frames, dst, res);
                        continue;
                    } else if let Some(m) = &method_def {
                        self.inaccessible_method_message(frames, m, &cname, &mname)
                    } else {
                        format!(
                            "Call to undefined method {}::{}()",
                            String::from_utf8_lossy(&cname),
                            String::from_utf8_lossy(&mname)
                        )
                    };
                    let exc = self.alloc_exc(b"Error", error, unit_id, line);
                    self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                }
                Instruction::StaticPropGet {
                    dst,
                    class_name,
                    prop,
                    quiet,
                } => {
                    let raw = unit_bytes(&unit, class_name);
                    let pname = unit_bytes(&unit, prop);
                    let resolved = self.resolve_runtime_class_keyword(frames, raw);
                    let loaded = self.ensure_class_loaded(frames, &resolved, host)?;
                    let lookup = self.lookup_static_prop(frames, &resolved, pname, loaded);
                    let val = match lookup {
                        Ok((cell, pdef)) => match self.heap.ref_val(cell).clone() {
                            Value::Undefined if quiet => Ok(Value::Null),
                            Value::Undefined => Err(format!(
                                "Typed static property {}::${} must not be accessed before initialization",
                                String::from_utf8_lossy(&pdef.owner_class),
                                String::from_utf8_lossy(pname)
                            )),
                            v => {
                                self.heap.retain_value(&v);
                                Ok(v)
                            }
                        },
                        Err(_) if quiet && loaded => Ok(Value::Null),
                        Err(msg) => Err(msg),
                    };
                    match val {
                        Ok(v) => self.write_temp(frames, dst, v),
                        Err(msg) => {
                            let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::StaticPropSet {
                    dst,
                    class_name,
                    prop,
                    val,
                } => {
                    let raw = unit_bytes(&unit, class_name);
                    let pname = unit_bytes(&unit, prop);
                    let resolved = self.resolve_runtime_class_keyword(frames, raw);
                    let loaded = self.ensure_class_loaded(frames, &resolved, host)?;
                    let (cell, pdef) =
                        match self.lookup_static_prop(frames, &resolved, pname, loaded) {
                            Ok(found) => found,
                            Err(msg) => {
                                let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            }
                        };
                    let mut new_val = self.read_deref(frames, val);
                    if let Some(hint) = &pdef.type_hint {
                        let owner = Some(pdef.owner_class.as_slice());
                        match self.coerce_typed(&new_val, hint, chunk.strict_types, owner, owner) {
                            Some(coerced) => {
                                self.heap.retain_value(&coerced);
                                self.heap.release_value(&new_val);
                                new_val = coerced;
                            }
                            None => {
                                let msg = format!(
                                    "Cannot assign {} to property {}::${} of type {}",
                                    given_type_name(&new_val, &self.heap),
                                    String::from_utf8_lossy(&pdef.owner_class),
                                    String::from_utf8_lossy(pname),
                                    type_hint_display(hint)
                                );
                                self.heap.release_value(&new_val);
                                let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            }
                        }
                    }
                    self.heap.retain_value(&new_val);
                    self.heap.set_ref_val(cell, new_val.clone());
                    self.write_temp(frames, dst, new_val);
                }
                Instruction::ClassConstGet {
                    dst,
                    class_name,
                    name,
                } => {
                    let raw = unit_bytes(&unit, class_name);
                    let kname = unit_bytes(&unit, name);
                    let resolved = self.resolve_runtime_class_keyword(frames, raw);
                    if kname.eq_ignore_ascii_case(b"class") {
                        self.write_temp(frames, dst, Value::Bytes(resolved));
                        continue;
                    }
                    if let Some(val) = self.builtin_class_const(&resolved, kname) {
                        self.write_temp(frames, dst, val);
                        continue;
                    }
                    let loaded = self.ensure_class_loaded(frames, &resolved, host)?;
                    match self.lookup_class_const(frames, &resolved, kname, loaded) {
                        Ok(v) => {
                            self.heap.retain_value(&v);
                            self.write_temp(frames, dst, v);
                        }
                        Err(msg) => {
                            let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                Instruction::InstanceOf {
                    dst,
                    obj,
                    class_name,
                } => {
                    let val = self.read_deref(frames, obj);
                    let target = unit_bytes(&unit, class_name).to_vec();
                    let resolved = self.resolve_runtime_class_keyword(frames, &target);
                    let matches = !matches!(val, Value::Array(_))
                        && self.value_is_instance_of(&val, &resolved, None, None);
                    self.heap.release_value(&val);
                    self.write_temp(frames, dst, Value::Bool(matches));
                }
                Instruction::MakeClosure {
                    dst,
                    func_id: target_fn,
                    capture_spec,
                } => {
                    let bindings = &chunk.capture_bindings[capture_spec as usize];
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
                    let target = &unit.functions[target_fn.0 as usize];
                    let bound_this = target
                        .this_slot
                        .and_then(|_| self.current_this_object(frames));
                    if let Some(oid) = bound_this {
                        self.heap.retain_object(oid);
                    }
                    let statics = (0..target.static_count)
                        .map(|_| self.heap.alloc_ref(Value::Undefined))
                        .collect();
                    let scope = frames.last().unwrap();
                    let cid = self.heap.alloc_closure(ClosureObject {
                        func_ref: FuncRef {
                            unit: unit_id,
                            func: target_fn,
                        },
                        captures,
                        bound_this,
                        called_class: scope.called_class.clone(),
                        declaring_class: scope.declaring_class.clone(),
                        statics,
                    });
                    self.write_temp(frames, dst, Value::Closure(cid));
                }
                Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    let fn_name = unit_bytes(&unit, name).to_vec();
                    let lower: Vec<u8> = fn_name.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = &chunk.call_specs[call_spec as usize];
                    let strict = chunk.strict_types;
                    if let Some(&target_ref) = self.fn_table.get(&lower) {
                        if let Err(exc) = self.push_user_call(
                            frames,
                            Callee::function(target_ref),
                            spec,
                            unit_id,
                            dst,
                            strict,
                            line,
                            host,
                        ) {
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    } else {
                        let outcome =
                            self.invoke_builtin(&fn_name, spec, frames, host, unit_id, line)?;
                        self.finish_builtin(frames, dst, outcome, instr_pc, stop_depth)?;
                    }
                }
                Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    let callee_val = self.read_deref(frames, callee);
                    let spec = &chunk.call_specs[call_spec as usize];
                    if let Value::Bytes(name) = &callee_val
                        && !name.windows(2).any(|w| w == b"::")
                    {
                        let clean = name.strip_prefix(b"\\").unwrap_or(name);
                        if !self.fn_table.contains_key(&clean.to_ascii_lowercase()) {
                            let outcome =
                                self.invoke_builtin(clean, spec, frames, host, unit_id, line)?;
                            self.finish_builtin(frames, dst, outcome, instr_pc, stop_depth)?;
                            continue;
                        }
                    }
                    match self.resolve_callable(frames, &callee_val, host)? {
                        Ok(ResolvedCallable::User(target)) => {
                            let res = self.push_user_call(
                                frames,
                                target,
                                spec,
                                unit_id,
                                dst,
                                chunk.strict_types,
                                line,
                                host,
                            );
                            self.heap.release_value(&callee_val);
                            if let Err(exc) = res {
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            }
                        }
                        Ok(ResolvedCallable::Magic(target, mname)) => {
                            let args = self.pack_magic_call_args(frames, mname, spec);
                            let res = self.invoke_callee(frames, target, args, host);
                            self.heap.release_value(&callee_val);
                            self.write_temp(frames, dst, res?);
                        }
                        Ok(ResolvedCallable::Builtin(name)) => {
                            self.heap.release_value(&callee_val);
                            let outcome =
                                self.invoke_builtin(&name, spec, frames, host, unit_id, line)?;
                            self.finish_builtin(frames, dst, outcome, instr_pc, stop_depth)?;
                        }
                        Err(reason) => {
                            self.heap.release_value(&callee_val);
                            let exc = self.alloc_exc(b"Error", reason, unit_id, line);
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
                    let suppress_extra = self.suppress_depth;
                    let mut frame = self.pop_frame(frames).expect("active generator frame");
                    let suppress_extra = suppress_extra.saturating_sub(frame.suppress_base);
                    let gid = frame
                        .active_generator
                        .take()
                        .expect("yield inside generator");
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
                    gen_obj.foreach_stack = std::mem::take(&mut frame.foreach_stack);
                    gen_obj.finally_stack = std::mem::take(&mut frame.finally_stack);
                    gen_obj.closure_statics = std::mem::take(&mut frame.closure_statics);
                    gen_obj.called_class = frame.called_class.take();
                    gen_obj.declaring_class = frame.declaring_class.take();
                    gen_obj.suppress_extra = suppress_extra;
                    gen_obj.yield_dst = Some(dst);
                    gen_obj.status = GeneratorStatus::Suspended;
                    self.heap.release_value(&old_k);
                    self.heap.release_value(&old_v);
                    // Generator step returns cleanly to `resume_generator` caller!
                }
                Instruction::IncludeFile { dst, path, kind } => {
                    let pval = self.read_deref(frames, path);
                    let code = pval.to_echo_bytes(&self.heap);
                    let raw_path = String::from_utf8_lossy(&code).into_owned();
                    self.heap.release_value(&pval);

                    let source = if kind == IncludeKind::Eval {
                        let parent = self.units[unit_id.0]
                            .source_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        let name = format!("{parent}({}) : eval()'d code", line.unwrap_or(0));
                        SourceFile::new(PathBuf::from(name), [b"<?php ", code.as_slice()].concat())
                    } else {
                        match self.load_include(&raw_path, kind, unit_id, line, host)? {
                            Loaded::Source(source) => source,
                            Loaded::Value(v) => {
                                self.write_temp(frames, dst, v);
                                continue;
                            }
                        }
                    };
                    let prog = match crate::compile(&source) {
                        Ok(p) => p,
                        Err(diag) if diag.kind == DiagnosticKind::ParseError => {
                            let exc = self.alloc_exc(b"ParseError", diag.message, unit_id, line);
                            let e = self.heap.exception_mut(exc);
                            e.file = diag.path;
                            e.line = diag.location.map_or(0, |l| l.line);
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            continue;
                        }
                        Err(diag) => return Err(diag),
                    };
                    let new_unit = self.load_unit(prog)?;
                    let new_ref = FuncRef {
                        unit: new_unit,
                        func: FuncId(0),
                    };
                    let new_chunk = Arc::clone(&self.units[new_unit.0]).functions[0].clone();
                    let mut new_regs = vec![Value::Undefined; new_chunk.register_count as usize];
                    // Share caller's variable scope (unwrapping nested includes to the enclosing scope).
                    let mut scope_idx = frames.len() - 1;
                    while scope_idx > 0 && frames[scope_idx].shares_scope {
                        scope_idx -= 1;
                    }
                    let caller_this = self.current_this_object(frames);
                    let caller_called = frames.last().and_then(|f| f.called_class.clone());
                    let caller_declaring = frames.last().and_then(|f| f.declaring_class.clone());
                    for (vname, inc_slot) in &new_chunk.var_slots {
                        if vname == b"this" {
                            if let Some(oid) = caller_this {
                                self.heap.retain_object(oid);
                                new_regs[inc_slot.0 as usize] = Value::Object(oid);
                            }
                            continue;
                        }
                        if self.superglobals.contains_key(vname.as_slice()) {
                            continue;
                        }
                        let cell = self.ensure_frame_var_ref(frames, scope_idx, vname);
                        new_regs[inc_slot.0 as usize] = Value::Ref(cell);
                    }
                    if let (Some(tslot), Some(oid)) = (new_chunk.this_slot, caller_this) {
                        self.heap.retain_object(oid);
                        new_regs[tslot.0 as usize] = Value::Object(oid);
                    }
                    self.bind_frame_superglobals(new_ref, &mut new_regs, false);
                    let mut frame = CallFrame::new(new_ref, new_regs);
                    frame.return_dst = Some(dst);
                    // Without `return`, a file yields 1 and evaluated code null.
                    frame.is_include = kind != IncludeKind::Eval;
                    frame.shares_scope = true;
                    frame.called_class = caller_called;
                    frame.declaring_class = caller_declaring;
                    self.push_frame(frames, frame);
                }
                Instruction::Throw { src } => {
                    let val = self.read_deref(frames, src);
                    match val {
                        Value::Exception(eid) => {
                            self.throw_exception(frames, eid, instr_pc, stop_depth)?;
                        }
                        Value::Object(oid)
                            if self.is_throwable_class(&self.heap.object(oid).class_name) =>
                        {
                            self.throw_value(frames, Value::Object(oid), instr_pc, stop_depth)?;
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
                    let hint = chunk.return_type.as_ref().filter(|_| !chunk.is_generator);
                    let checked = match hint {
                        None => raw_ret,
                        Some(hint) => {
                            let coerced = {
                                let f = frames.last().unwrap();
                                self.coerce_typed(
                                    &raw_ret,
                                    hint,
                                    chunk.strict_types,
                                    f.declaring_class.as_deref(),
                                    f.called_class.as_deref(),
                                )
                            };
                            let Some(coerced) = coerced else {
                                let given = if src.is_none() {
                                    "none".to_string()
                                } else {
                                    given_type_name(&raw_ret, &self.heap)
                                };
                                self.heap.release_value(&raw_ret);
                                let f = frames.last().unwrap();
                                let declared = self.describe_type(
                                    hint,
                                    f.declaring_class.as_deref(),
                                    f.called_class.as_deref(),
                                );
                                let msg = format!(
                                    "{}(): Return value must be of type {}, {given} returned",
                                    String::from_utf8_lossy(&chunk.name),
                                    declared
                                );
                                let exc = self.alloc_exc(b"TypeError", msg, unit_id, line);
                                self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                                continue;
                            };
                            self.heap.retain_value(&coerced);
                            self.heap.release_value(&raw_ret);
                            coerced
                        }
                    };
                    let action = PendingAction::Return(checked);
                    self.leave_protected(frames, instr_pc, action, stop_depth)?;
                }
                Instruction::EndFinally => {
                    let pending = frames.last_mut().unwrap().finally_stack.pop();
                    if let Some(action) = pending {
                        self.leave_protected(frames, instr_pc, action, stop_depth)?;
                    }
                }
                Instruction::Echo { src } => {
                    let raw = self.read_deref(frames, src);
                    let bytes = self.stringify(frames, raw, host)?;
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
                    while frames.len() > stop_depth.max(1) {
                        let popped = self.pop_frame(frames).expect("active frame");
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
                    let f = frames.last().unwrap();
                    if f.is_include {
                        self.complete_frame_return(frames, Value::Int(1));
                    } else if f.shares_scope {
                        // End of evaluated code.
                        self.complete_frame_return(frames, Value::Null);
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
        let mut finished = self.pop_frame(frames).expect("active frame");
        let ret_dst = finished.return_dst;
        let capture_nested = finished.capture_nested_return;
        let new_instance = finished.ctor_return_obj.take();
        let active_gen = finished.active_generator.take();
        self.release_frame(finished);

        if let Some(gid) = active_gen {
            let gen_obj = self.heap.generator_mut(gid);
            let old = std::mem::replace(&mut gen_obj.return_val, val);
            gen_obj.status = GeneratorStatus::Closed;
            self.heap.release_value(&old);
            return;
        }

        let final_val = if let Some(inst) = new_instance {
            self.heap.release_value(&val);
            Value::Object(inst.oid)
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

    // --- Leaving protected regions (`finally`) ---

    /// Drop `foreach` iterators and pending `finally` actions opened deeper than the given
    /// depths, and close every `@` left open in the current frame.
    fn unwind_frame(&mut self, frames: &mut [CallFrame], foreach_depth: u32, finally_depth: u32) {
        let f = frames.last_mut().expect("active frame");
        self.suppress_depth = f.suppress_base;
        let mut dropped = Vec::new();
        while f.foreach_stack.len() > foreach_depth as usize {
            dropped.extend(f.foreach_stack.pop().map(|t| t.handle()));
        }
        while f.finally_stack.len() > finally_depth as usize {
            dropped.extend(f.finally_stack.pop().and_then(|a| a.handle()));
        }
        for v in dropped {
            self.heap.release_value(&v);
        }
    }

    /// Carry out `action` from instruction `pc`, first diverting through the innermost enclosing
    /// `finally` block that it leaves (whose `EndFinally` then resumes the action).
    fn leave_protected(
        &mut self,
        frames: &mut Vec<CallFrame>,
        pc: usize,
        action: PendingAction,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        let jump_target = match action {
            PendingAction::Continue => return Ok(()),
            PendingAction::Throw(exc) => {
                return self.throw_value(frames, exc, pc, stop_depth);
            }
            PendingAction::Jump { target, .. } => Some(target),
            PendingAction::Return(_) | PendingAction::GeneratorClose => None,
        };
        let func_ref = frames.last().expect("active frame").func_ref;
        let finally = self
            .chunk(func_ref)
            .exception_regions
            .iter()
            .filter(|r| jump_target.is_none_or(|t| r.finally_guarding(t).is_none()))
            .find_map(|r| {
                r.finally_guarding(pc as u32)
                    .map(|ft| (ft, r.foreach_depth, r.finally_depth))
            });
        if let Some((entry, foreach_depth, finally_depth)) = finally {
            self.unwind_frame(frames, foreach_depth, finally_depth);
            let f = frames.last_mut().expect("active frame");
            f.finally_stack.push(action);
            f.pc = entry as usize;
            return Ok(());
        }
        match action {
            PendingAction::Return(val) => self.complete_frame_return(frames, val),
            PendingAction::GeneratorClose => {
                let finished = self.pop_frame(frames).expect("active frame");
                self.release_frame(finished);
            }
            PendingAction::Jump {
                target,
                foreach_depth,
            } => {
                let keep = frames.last().expect("active frame").finally_stack.len() as u32;
                self.unwind_frame(frames, foreach_depth, keep);
                frames.last_mut().expect("active frame").pc = target as usize;
            }
            PendingAction::Continue | PendingAction::Throw(_) => {}
        }
        Ok(())
    }

    // --- Deterministic Finalizers (`__destruct` & Generator `finally`) ---

    fn process_finalizers(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        while self.heap.has_pending_finalizers() {
            for handle in self.heap.drain_released_natives() {
                match handle {
                    NativeHandle::PdoConnection(id) => self.pdo.release_connection(id),
                    NativeHandle::PdoStatement(id) => {
                        for rid in self.pdo.release_statement_returning_refs(id) {
                            self.heap.release_ref(rid);
                        }
                    }
                }
            }
            let mut events = self.heap.drain_finalizers().into_iter();
            while let Some(ev) = events.next() {
                let outcome = match ev {
                    FinalizeEvent::DestroyObject(oid) => self.finalize_object(frames, oid, host),
                    FinalizeEvent::CloseGenerator(gid) => {
                        self.finalize_generator(frames, gid, host)
                    }
                };
                if let Err(diag) = outcome {
                    // The remaining objects still get their destructors once this one's
                    // exception has been handled.
                    self.heap.requeue_finalizers(events.collect());
                    return Err(diag);
                }
            }
        }
        Ok(())
    }

    /// Call `__destruct()` (if any) on an unreferenced object, then free it unless resurrected.
    fn finalize_object(
        &mut self,
        frames: &mut Vec<CallFrame>,
        oid: ObjectId,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        if !self.heap.is_object_live(oid) {
            return Ok(());
        }
        let outcome = self.run_destructor(frames, oid, host);
        if self.heap.object_refcount(oid) == 0 {
            self.heap.free_object_storage(oid);
        }
        outcome
    }

    fn run_destructor(
        &mut self,
        frames: &mut Vec<CallFrame>,
        oid: ObjectId,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        if self.destructors_disabled {
            return Ok(());
        }
        let cname = self.heap.object(oid).class_name.clone();
        let Some(m) = self.find_method(&normalize_class_name(&cname), b"__destruct") else {
            return Ok(());
        };
        self.invoke_method_returning_value(frames, m, Some(oid), cname, Vec::new(), host)
            .map(|v| self.heap.release_value(&v))
    }

    /// Destroy a suspended generator, running the `finally` blocks around its `yield`.
    fn finalize_generator(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        if !self.heap.is_generator_live(gid) {
            return Ok(());
        }
        let yield_pc = self.heap.generator(gid).pc.saturating_sub(1);
        let frame = self.take_generator_frame(gid);
        self.heap.generator_mut(gid).status = GeneratorStatus::Closed;
        let guarded = self
            .chunk(frame.func_ref)
            .exception_regions
            .iter()
            .any(|r| r.finally_guarding(yield_pc as u32).is_some());
        let mut outcome = Ok(());
        if guarded && !self.destructors_disabled {
            let base_depth = frames.len();
            self.push_frame(frames, frame);
            outcome = self
                .leave_protected(frames, yield_pc, PendingAction::GeneratorClose, base_depth)
                .and_then(|()| self.run_until_depth(frames, base_depth, host))
                .map(|_| ());
        } else {
            self.release_frame(frame);
        }
        self.heap.free_generator_storage(gid);
        outcome
    }

    // --- Cycle-Detecting GC ---

    fn collect_roots(&self, frames: &[CallFrame]) -> Vec<Value> {
        let mut roots = Vec::new();
        for f in frames {
            roots.extend(f.regs.iter().filter(|v| v.is_heap_handle()).cloned());
            roots.extend(f.foreach_stack.iter().map(ForeachTarget::handle));
            roots.extend(f.finally_stack.iter().filter_map(PendingAction::handle));
            roots.extend(f.closure_statics.iter().map(|r| Value::Ref(*r)));
            roots.extend(f.extra_vars.values().map(|r| Value::Ref(*r)));
            roots.extend(f.ctor_return_obj.map(|n| Value::Object(n.oid)));
        }
        roots.extend(self.autoloaders.iter().cloned());
        roots.extend(self.shutdown_callbacks.iter().cloned());
        roots.extend(self.error_handlers.iter().cloned());
        roots.extend(self.exception_handlers.iter().cloned());
        roots.extend(self.constants.values().cloned());
        roots.extend(self.superglobals.values().map(|&rid| Value::Ref(rid)));
        roots.extend(self.nested_return.iter().cloned());
        roots.extend(self.native_roots.iter().cloned());
        roots.extend(self.pending_throw.iter().cloned());
        roots.extend(self.uncaught.iter().cloned());
        roots.extend(self.fn_statics.values().map(|r| Value::Ref(*r)));
        roots.extend(self.const_arrays.values().map(|id| Value::Array(*id)));
        self.pdo.collect_roots(&mut roots);
        for c in self.classes.values() {
            roots.extend(c.static_props.values().map(|r| Value::Ref(*r)));
            roots.extend(c.constants.values().map(|k| k.value.clone()));
            roots.extend(c.enum_cases.iter().map(|(_, _, oid)| Value::Object(*oid)));
        }
        roots
    }

    /// Collect unreachable cycles. While user code is running (`at_shutdown == false`), values
    /// held only by native Rust code count as reachable.
    fn run_cycle_gc(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        at_shutdown: bool,
    ) -> Result<usize, Diagnostic> {
        let keep_external = !at_shutdown;
        let roots = self.collect_roots(frames);
        let garbage = self.heap.find_unreachable_cycles(&roots, keep_external);
        if garbage.is_empty() {
            return Ok(0);
        }

        // Run destructors on unreachable cyclic objects (once each).
        for oid in &garbage.dead_objects {
            if !self.heap.is_object_live(*oid) || self.heap.object(*oid).destroyed {
                continue;
            }
            self.heap.suppress_destructor(*oid);
            self.run_destructor(frames, *oid, host)?;
        }

        let roots_after = self.collect_roots(frames);
        Ok(self.heap.sweep_cycles(garbage, &roots_after, keep_external))
    }

    // --- Generators ---

    /// Move the saved execution state of a generator into a runnable frame.
    fn take_generator_frame(&mut self, gid: GeneratorId) -> CallFrame {
        let g = self.heap.generator_mut(gid);
        let mut frame = CallFrame::new(g.func_ref, std::mem::take(&mut g.regs));
        frame.pc = g.pc;
        frame.foreach_stack = std::mem::take(&mut g.foreach_stack);
        frame.finally_stack = std::mem::take(&mut g.finally_stack);
        frame.closure_statics = std::mem::take(&mut g.closure_statics);
        frame.called_class = g.called_class.take();
        frame.declaring_class = g.declaring_class.take();
        frame
    }

    /// Run a generator until its next `yield`, `return` or uncaught exception.
    fn resume_generator(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        how: Resume,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        let status = self.heap.generator(gid).status;
        let running = status == GeneratorStatus::Running;
        if running || status == GeneratorStatus::Closed {
            match how {
                Resume::Send(v) => self.heap.release_value(&v),
                Resume::Throw(exc) if running => self.heap.release_value(&exc),
                Resume::Throw(exc) => return Err(self.raise_value(exc)),
            }
            if running {
                return Err(self.raise_error(
                    frames,
                    b"Error",
                    "Cannot resume an already running generator".to_string(),
                ));
            }
            return Ok(());
        }
        if frames.len() >= self.budget.max_call_depth {
            match how {
                Resume::Send(v) | Resume::Throw(v) => self.heap.release_value(&v),
            }
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            )));
        }
        let mut frame = self.take_generator_frame(gid);
        let g = self.heap.generator_mut(gid);
        g.status = GeneratorStatus::Running;
        let yield_dst = g.yield_dst.take();
        let suppress_extra = std::mem::take(&mut g.suppress_extra);
        frame.active_generator = Some(gid);

        let base_depth = frames.len();
        let resume_pc = frame.pc.saturating_sub(1);
        // The generator must outlive this step even if user code drops every reference to it.
        self.heap.retain_generator(gid);
        self.push_frame(frames, frame);
        self.suppress_depth = self.suppress_depth.saturating_add(suppress_extra);
        let started = match how {
            Resume::Send(v) => {
                if let Some(dst) = yield_dst {
                    self.write_temp(frames, dst, v);
                } else {
                    self.heap.release_value(&v);
                }
                Ok(())
            }
            Resume::Throw(exc) => self.throw_value(frames, exc, resume_pc, base_depth),
        };
        let outcome = started.and_then(|()| self.run_until_depth(frames, base_depth, host));
        self.heap.release_generator(gid);
        outcome.map(|_| ())
    }

    /// Advance a freshly created generator to its first `yield`.
    fn start_generator(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        if self.heap.generator(gid).status == GeneratorStatus::Created {
            self.resume_generator(frames, gid, Resume::Send(Value::Null), host)?;
        }
        Ok(())
    }

    fn generator_current(&mut self, gid: GeneratorId) -> Value {
        let g = self.heap.generator(gid);
        if g.status != GeneratorStatus::Suspended {
            return Value::Null;
        }
        let v = g.current_val.clone();
        self.heap.retain_value(&v);
        v
    }

    #[allow(clippy::too_many_arguments)]
    fn call_generator_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        gid: GeneratorId,
        display_name: &[u8],
        method: &[u8],
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        match method {
            b"current" => {
                self.start_generator(frames, gid, host)?;
                Ok(self.generator_current(gid))
            }
            b"key" => {
                self.start_generator(frames, gid, host)?;
                let g = self.heap.generator(gid);
                if g.status != GeneratorStatus::Suspended {
                    return Ok(Value::Null);
                }
                let k = g.current_key.clone();
                self.heap.retain_value(&k);
                Ok(k)
            }
            b"valid" => {
                self.start_generator(frames, gid, host)?;
                Ok(Value::Bool(
                    self.heap.generator(gid).status == GeneratorStatus::Suspended,
                ))
            }
            b"rewind" => {
                self.start_generator(frames, gid, host)?;
                Ok(Value::Null)
            }
            b"next" => {
                if self.heap.generator(gid).status == GeneratorStatus::Created {
                    self.start_generator(frames, gid, host)?;
                }
                self.resume_generator(frames, gid, Resume::Send(Value::Null), host)?;
                Ok(Value::Null)
            }
            b"send" => {
                self.start_generator(frames, gid, host)?;
                let sent = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                self.resume_generator(frames, gid, Resume::Send(sent), host)?;
                Ok(self.generator_current(gid))
            }
            b"throw" => {
                let arg = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let is_throwable = match &arg {
                    Value::Exception(_) => true,
                    Value::Object(oid) => {
                        self.is_throwable_class(&self.heap.object(*oid).class_name)
                    }
                    _ => false,
                };
                if !is_throwable {
                    let given = given_type_name(&arg, &self.heap);
                    self.heap.release_value(&arg);
                    return Err(self.raise_error(
                        frames,
                        b"TypeError",
                        format!(
                            "Generator::throw(): Argument #1 ($exception) must be of type Throwable, {given} given"
                        ),
                    ));
                }
                self.start_generator(frames, gid, host)?;
                self.resume_generator(frames, gid, Resume::Throw(arg), host)?;
                Ok(self.generator_current(gid))
            }
            b"getreturn" => {
                let v = self.heap.generator(gid).return_val.clone();
                self.heap.retain_value(&v);
                Ok(v)
            }
            _ => Err(self.undefined_method(frames, b"Generator", display_name)),
        }
    }

    fn undefined_method(
        &mut self,
        frames: &[CallFrame],
        class: &[u8],
        method: &[u8],
    ) -> Diagnostic {
        self.raise_error(
            frames,
            b"Error",
            format!(
                "Call to undefined method {}::{}()",
                String::from_utf8_lossy(class),
                String::from_utf8_lossy(method)
            ),
        )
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
        let unit = Arc::clone(&self.units[unit_id.0]);
        let bp = &unit.classes[class_idx as usize];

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

        let source_path = unit.source_path.clone();
        let mut properties: Vec<Arc<RuntimePropDef>> = Vec::new();
        let mut static_props: HashMap<Vec<u8>, RefId> = HashMap::new();
        let mut constants: HashMap<Vec<u8>, ClassConstant> = HashMap::new();
        let mut methods: HashMap<Vec<u8>, Arc<RuntimeMethodDef>> = HashMap::new();
        let mut interfaces = bp.interfaces.clone();

        // 1. Inherit from parent class.
        if let Some(parent_name) = &bp.parent {
            if let Some(pdef) = self
                .classes
                .get(&normalize_class_name(parent_name))
                .cloned()
            {
                if pdef.kind == ClassKind::FinalClass {
                    return Err(Diagnostic::runtime_error(
                        format!(
                            "Class {} cannot extend final class {}",
                            String::from_utf8_lossy(&bp.name),
                            String::from_utf8_lossy(&pdef.name)
                        ),
                        source_path,
                        line,
                    ));
                }
                interfaces.extend(pdef.interfaces.iter().cloned());
                properties.extend(pdef.properties.iter().cloned());
                // Inherited static properties share the parent's cell until redeclared.
                for (name, cell) in &pdef.static_props {
                    self.heap.retain_ref(*cell);
                    static_props.insert(name.clone(), *cell);
                }
                for (name, c) in &pdef.constants {
                    self.heap.retain_value(&c.value);
                    constants.insert(name.clone(), c.clone());
                }
                methods.extend(pdef.methods.iter().map(|(k, m)| (k.clone(), Arc::clone(m))));
            } else if is_builtin_exception_class(parent_name) {
                for (pname, default_value) in [
                    (b"message".as_slice(), Value::Bytes(Vec::new())),
                    (b"code".as_slice(), Value::Int(0)),
                    (b"file".as_slice(), Value::Bytes(Vec::new())),
                    (b"line".as_slice(), Value::Int(0)),
                    (b"previous".as_slice(), Value::Null),
                ] {
                    properties.push(Arc::new(RuntimePropDef {
                        name: pname.to_vec(),
                        owner_class: parent_name.clone(),
                        visibility: Visibility::Protected,
                        is_static: false,
                        is_readonly: false,
                        type_hint: None,
                        default_value,
                        attributes: Vec::new(),
                    }));
                }
            }
        }

        // Flatten the interface graph and inherit interface constants.
        // Each interface is visited once, so cyclic declarations terminate.
        let mut idx = 0;
        while idx < interfaces.len() {
            let current = normalize_class_name(&interfaces[idx]);
            if interfaces[..idx]
                .iter()
                .any(|i| normalize_class_name(i) == current)
            {
                interfaces.remove(idx);
                continue;
            }
            if let Some(idef) = self
                .classes
                .get(&normalize_class_name(&interfaces[idx]))
                .cloned()
            {
                interfaces.extend(idef.interfaces.iter().cloned());
                for (name, c) in &idef.constants {
                    if !constants.contains_key(name) {
                        self.heap.retain_value(&c.value);
                        constants.insert(name.clone(), c.clone());
                    }
                }
            }
            idx += 1;
        }

        // 2. Mix in traits: the using class becomes the owner of every trait member.
        for tr_name in &bp.traits {
            let Some(tdef) = self.classes.get(&normalize_class_name(tr_name)).cloned() else {
                continue;
            };
            for p in &tdef.properties {
                let owned = RuntimePropDef {
                    owner_class: bp.name.clone(),
                    ..(**p).clone()
                };
                self.declare_property(owned, &mut properties, &mut static_props);
            }
            for (name, c) in &tdef.constants {
                self.heap.retain_value(&c.value);
                let owned = ClassConstant {
                    owner_class: bp.name.clone(),
                    ..c.clone()
                };
                self.declare_constant(name.clone(), owned, &mut constants);
            }
            for (k, m) in &tdef.methods {
                if m.is_abstract && methods.contains_key(k) {
                    continue;
                }
                let owned = RuntimeMethodDef {
                    owner_class: bp.name.clone(),
                    ..(**m).clone()
                };
                methods.insert(k.clone(), Arc::new(owned));
            }
        }

        // 3. Apply own properties, constants, and methods (overriding inherited/trait members).
        for p in &bp.properties {
            let default_value = match p.default_const {
                Some(cid) => self.const_value(unit_id, cid),
                None if p.type_hint.is_some() || p.is_readonly => Value::Undefined,
                None => Value::Null,
            };
            let attributes = self.eval_attributes(unit_id, &p.attributes);
            let def = RuntimePropDef {
                name: p.name.clone(),
                owner_class: bp.name.clone(),
                visibility: p.visibility,
                is_static: p.is_static,
                is_readonly: p.is_readonly || bp.is_readonly,
                type_hint: p.type_hint.clone(),
                default_value,
                attributes,
            };
            self.declare_property(def, &mut properties, &mut static_props);
        }

        for c in &bp.constants {
            let own = ClassConstant {
                visibility: c.visibility,
                owner_class: bp.name.clone(),
                value: self.const_value(unit_id, c.value),
            };
            self.declare_constant(c.name.clone(), own, &mut constants);
        }

        for m in &bp.methods {
            let mkey = m.name.to_ascii_lowercase();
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
                    source_path,
                    line,
                ));
            }
            let attributes = self.eval_attributes(unit_id, &m.attributes);
            methods.insert(
                mkey,
                Arc::new(RuntimeMethodDef {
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
                    attributes,
                }),
            );
        }

        let attributes = self.eval_attributes(unit_id, &bp.attributes);
        let mut enum_cases = Vec::new();
        if bp.kind == ClassKind::Enum {
            for ec in &bp.enum_cases {
                let backing_val = ec.value.map(|cid| self.const_value(unit_id, cid));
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
                let case = ClassConstant {
                    visibility: Visibility::Public,
                    owner_class: bp.name.clone(),
                    value: Value::Object(oid),
                };
                self.declare_constant(ec.name.clone(), case, &mut constants);
                enum_cases.push((ec.name.clone(), backing_val, oid));
            }
        }

        self.classes.insert(
            normalize_class_name(&bp.name),
            Arc::new(ClassDef {
                name: bp.name.clone(),
                kind: bp.kind,
                is_readonly: bp.is_readonly,
                parent: bp.parent.clone(),
                interfaces,
                properties,
                static_props,
                constants,
                methods,
                attributes,
                enum_backing: bp.enum_backing.clone(),
                enum_cases,
            }),
        );
        Ok(())
    }

    /// Add or override a property. A static property always gets a fresh cell of its own.
    fn declare_property(
        &mut self,
        def: RuntimePropDef,
        properties: &mut Vec<Arc<RuntimePropDef>>,
        static_props: &mut HashMap<Vec<u8>, RefId>,
    ) {
        if def.is_static {
            self.heap.retain_value(&def.default_value);
            let cell = self.heap.alloc_ref(def.default_value.clone());
            if let Some(old) = static_props.insert(def.name.clone(), cell) {
                self.heap.release_ref(old);
            }
        }
        let def = Arc::new(def);
        match properties.iter_mut().find(|e| e.name == def.name) {
            Some(existing) => *existing = def,
            None => properties.push(def),
        }
    }

    fn declare_constant(
        &mut self,
        name: Vec<u8>,
        constant: ClassConstant,
        constants: &mut HashMap<Vec<u8>, ClassConstant>,
    ) {
        if let Some(old) = constants.insert(name, constant) {
            self.heap.release_value(&old.value);
        }
    }

    pub(crate) fn eval_attributes(
        &mut self,
        unit_id: UnitId,
        specs: &[crate::bytecode::AttributeSpec],
    ) -> Vec<RuntimeAttribute> {
        specs
            .iter()
            .map(|a| RuntimeAttribute {
                name: a.name.clone(),
                args: a
                    .args
                    .iter()
                    .map(|c| self.const_value(unit_id, *c))
                    .collect(),
            })
            .collect()
    }

    /// Materialize a constant-pool entry as an owned value. Array constants are built once and
    /// then shared copy-on-write.
    pub(crate) fn const_value(&mut self, unit_id: UnitId, cid: ConstId) -> Value {
        let unit = Arc::clone(&self.units[unit_id.0]);
        let constant = &unit.constants[cid.0 as usize];
        if let Some(v) = constant.scalar_value() {
            return v;
        }
        let key = (unit_id.0, cid.0);
        let id = match self.const_arrays.get(&key) {
            Some(id) => *id,
            None => {
                let Value::Array(id) = self.build_constant(constant) else {
                    unreachable!("only array constants are non-scalar");
                };
                self.const_arrays.insert(key, id);
                id
            }
        };
        self.heap.retain_array(id);
        Value::Array(id)
    }

    fn build_constant(&mut self, constant: &Constant) -> Value {
        let Constant::Array(items) = constant else {
            return constant.scalar_value().unwrap_or(Value::Null);
        };
        let mut arr = PhpArray::new();
        for (key, item) in items {
            let v = self.build_constant(item);
            let replaced = match key.as_ref().and_then(Constant::scalar_value) {
                Some(k) => arr.insert(ArrayKey::from_value(&k), v),
                None => {
                    arr.push(v);
                    None
                }
            };
            if let Some(old) = replaced {
                self.heap.release_value(&old);
            }
        }
        Value::Array(self.heap.alloc_array(arr))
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
            let ret = self.invoke_callable_returning_value(
                frames,
                cb,
                vec![Value::Bytes(class_name.to_vec())],
                host,
            )?;
            self.heap.release_value(&ret);
            if self.classes.contains_key(&key) {
                return Ok(true);
            }
        }
        Ok(self.classes.contains_key(&key))
    }

    // --- Calling user code from native code ---

    /// Resolve a PHP callable value to a call target without taking ownership of it.
    ///
    /// The outer `Err` is an exception raised by an autoloader; the inner one explains why the
    /// value is not callable.
    fn resolve_callable(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: &Value,
        host: &mut dyn Host,
    ) -> Result<Result<ResolvedCallable, String>, Diagnostic> {
        let (target, mname) = match self.heap.deref_value(callee).clone() {
            Value::Closure(cid) => {
                let c = self.heap.closure(cid);
                return Ok(Ok(ResolvedCallable::User(Callee {
                    func_ref: c.func_ref,
                    closure: Some(cid),
                    this_obj: c.bound_this,
                    called_class: c.called_class.clone(),
                    declaring_class: c.declaring_class.clone(),
                    new_instance: None,
                })));
            }
            Value::Bytes(name) => {
                let clean = name.strip_prefix(b"\\").unwrap_or(&name);
                match clean.windows(2).position(|w| w == b"::") {
                    Some(pos) => (
                        Value::Bytes(clean[..pos].to_vec()),
                        clean[pos + 2..].to_vec(),
                    ),
                    None => {
                        let user = self.fn_table.get(&clean.to_ascii_lowercase());
                        return Ok(Ok(match user {
                            Some(&f) => ResolvedCallable::User(Callee::function(f)),
                            None => ResolvedCallable::Builtin(clean.to_vec()),
                        }));
                    }
                }
            }
            Value::Array(id) if self.heap.array(id).len() == 2 => {
                let arr = self.heap.array(id);
                match (arr.get(&ArrayKey::Int(0)), arr.get(&ArrayKey::Int(1))) {
                    (Some(t), Some(m)) => (
                        self.heap.deref_value(t).clone(),
                        m.to_echo_bytes(&self.heap),
                    ),
                    _ => return Ok(Err("Array callback must have exactly two elements".into())),
                }
            }
            Value::Array(_) => {
                return Ok(Err("Array callback must have exactly two elements".into()));
            }
            Value::Object(oid) => (Value::Object(oid), b"__invoke".to_vec()),
            other => {
                return Ok(Err(format!(
                    "Value of type {} is not callable",
                    given_type_name(&other, &self.heap)
                )));
            }
        };

        let (this_obj, cname) = match target {
            Value::Object(oid) => (Some(oid), self.heap.object(oid).class_name.clone()),
            Value::Bytes(raw) => {
                let resolved = self.resolve_runtime_class_keyword(frames, &raw);
                if !self.ensure_class_loaded(frames, &resolved, host)? {
                    return Ok(Err(format!(
                        "Class \"{}\" not found",
                        String::from_utf8_lossy(&resolved)
                    )));
                }
                (None, resolved)
            }
            _ => return Ok(Err("Array callback must have exactly two elements".into())),
        };
        let ckey = normalize_class_name(&cname);
        let method = self.find_method(&ckey, &mname.to_ascii_lowercase());
        if let Some(m) = &method
            && self.can_access(frames, &m.owner_class, m.visibility)
        {
            if !m.is_static && this_obj.is_none() {
                return Ok(Err(format!(
                    "Non-static method {}::{}() cannot be called statically",
                    String::from_utf8_lossy(&m.owner_class),
                    String::from_utf8_lossy(&m.name)
                )));
            }
            let this_obj = this_obj.filter(|_| !m.is_static);
            return Ok(Ok(ResolvedCallable::User(Callee::method(
                m, this_obj, cname,
            ))));
        }
        let magic = match this_obj {
            Some(_) => self.find_method(&ckey, b"__call"),
            None => self.find_method(&ckey, b"__callstatic"),
        };
        if let Some(m) = magic {
            let callee = Callee::method(&m, this_obj, cname);
            return Ok(Ok(ResolvedCallable::Magic(callee, mname)));
        }
        Ok(Err(match method {
            Some(m) => self.inaccessible_method_message(frames, &m, &cname, &mname),
            None if mname == b"__invoke" => format!(
                "Object of type {} is not callable",
                String::from_utf8_lossy(&cname)
            ),
            None => format!(
                "Call to undefined method {}::{}()",
                String::from_utf8_lossy(&cname),
                String::from_utf8_lossy(&mname)
            ),
        }))
    }

    /// Call any PHP callable from native code. Consumes `callee` and `args`.
    pub(crate) fn invoke_callable_returning_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Value,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let resolved = match self.resolve_callable(frames, &callee, host) {
            Ok(r) => r,
            Err(diag) => {
                self.release_all(args);
                self.heap.release_value(&callee);
                return Err(diag);
            }
        };
        let result = match resolved {
            Ok(ResolvedCallable::User(target)) => self.invoke_callee(frames, target, args, host),
            Ok(ResolvedCallable::Magic(target, mname)) => {
                let mut packed = PhpArray::new();
                for a in args {
                    packed.push(a);
                }
                let packed = Value::Array(self.heap.alloc_array(packed));
                self.invoke_callee(frames, target, vec![Value::Bytes(mname), packed], host)
            }
            Ok(ResolvedCallable::Builtin(name)) => {
                self.invoke_builtin_with_values(frames, &name, args, host)
            }
            Err(reason) => {
                self.release_all(args);
                Err(self.raise_error(frames, b"TypeError", reason))
            }
        };
        self.heap.release_value(&callee);
        result
    }

    /// Call a built-in function with already evaluated arguments, by staging them in a scratch
    /// frame (built-ins read their arguments from registers of the innermost frame).
    fn invoke_builtin_with_values(
        &mut self,
        frames: &mut Vec<CallFrame>,
        name: &[u8],
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        if frames.len() >= self.budget.max_call_depth {
            self.release_all(args);
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            )));
        }
        let (unit_id, line) = self.current_site(frames);
        let spec = CallSpec {
            args: (0..args.len() as u32)
                .map(|i| CallArg {
                    name: None,
                    reg: Reg(i),
                    ref_slot: Some(Reg(i)),
                    unpack: false,
                })
                .collect(),
        };
        let mut scratch = match frames.last() {
            Some(f) => {
                let mut scratch = CallFrame::new(f.func_ref, args);
                scratch.pc = f.pc;
                scratch.cur_pc = f.cur_pc;
                scratch.called_class = f.called_class.clone();
                scratch.declaring_class = f.declaring_class.clone();
                scratch
            }
            None => CallFrame::new(
                FuncRef {
                    unit: UnitId(0),
                    func: FuncId(0),
                },
                args,
            ),
        };
        scratch.return_dst = None;
        self.push_frame(frames, scratch);
        let outcome = self.try_invoke_builtin(name, &spec, frames, host, unit_id, line);
        if let Some(scratch) = self.pop_frame(frames) {
            self.release_frame(scratch);
        }
        match outcome? {
            BuiltinOutcome::Value(v) => Ok(v),
            BuiltinOutcome::Throw(exc) => Err(self.raise(exc)),
            BuiltinOutcome::Undefined => {
                let msg = format!(
                    "{}Argument #1 ($callback) must be a valid callback, function \"{}\" not found or invalid function name",
                    self.running_builtin_prefix(frames),
                    String::from_utf8_lossy(name)
                );
                Err(self.raise_error(frames, b"TypeError", msg))
            }
        }
    }

    /// `name(): ` of the function call the innermost frame is waiting for, for error messages.
    fn running_builtin_prefix(&self, frames: &[CallFrame]) -> String {
        let Some(f) = frames.last() else {
            return String::new();
        };
        match self.chunk(f.func_ref).instructions.get(f.cur_pc) {
            Some(Instruction::CallNamed { name, .. }) => {
                let name = unit_bytes(&self.units[f.func_ref.unit.0], *name);
                format!("{}(): ", String::from_utf8_lossy(name))
            }
            _ => String::new(),
        }
    }

    /// Bind `args` and run a user function, method or closure to completion.
    fn invoke_callee(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Callee,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let unit = Arc::clone(&self.units[callee.func_ref.unit.0]);
        let chunk = &unit.functions[callee.func_ref.func.0 as usize];
        let (site_unit, line) = self.current_site(frames);
        let site = CallSite {
            unit: site_unit,
            line,
            from_user_code: false,
        };
        let mut bound = BoundArgs {
            params: Vec::with_capacity(chunk.params.len()),
            extra: Vec::new(),
            passed: args.len(),
        };
        let variadic_at = chunk.params.iter().position(|p| p.variadic);
        for (i, v) in args.into_iter().enumerate() {
            if variadic_at.is_some_and(|at| i >= at) {
                bound.extra.push((None, v));
            } else if i < chunk.params.len() {
                bound.params.push(Some(v));
            } else {
                self.heap.release_value(&v);
            }
        }
        let frame = match self.build_frame(callee, bound, false, &site) {
            Ok(f) => f,
            Err(exc) => return Err(self.raise(exc)),
        };
        if chunk.is_generator {
            return Ok(self.suspend_new_generator(frame));
        }
        self.enter_frame(frames, frame, host)
    }

    /// Allocate an instance with default property values, without running its constructor.
    fn allocate_instance(&mut self, cdef: &ClassDef) -> ObjectId {
        let mut prop_order = Vec::with_capacity(cdef.properties.len());
        let mut props = HashMap::with_capacity(cdef.properties.len());
        for p in cdef.properties.iter().filter(|p| !p.is_static) {
            self.heap.retain_value(&p.default_value);
            prop_order.push(p.name.clone());
            props.insert(p.name.clone(), p.default_value.clone());
        }
        self.heap.alloc_object(ObjectInstance {
            class_name: cdef.name.clone(),
            prop_order,
            props,
            destroyed: false,
        })
    }

    pub(crate) fn instantiate_class_with_values(
        &mut self,
        class_name: &[u8],
        args: Vec<Value>,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let key = normalize_class_name(class_name);
        let refusal = match self.classes.get(&key) {
            None => Some(format!(
                "Class \"{}\" not found",
                String::from_utf8_lossy(class_name)
            )),
            Some(c) => uninstantiable_kind(c.kind).map(|what| {
                format!(
                    "Cannot instantiate {what} {}",
                    String::from_utf8_lossy(&c.name)
                )
            }),
        };
        if let Some(msg) = refusal {
            self.release_all(args);
            return Err(self.raise_error(frames, b"Error", msg));
        }
        let cdef = Arc::clone(&self.classes[&key]);
        let oid = self.allocate_instance(&cdef);
        let Some(ctor) = cdef.methods.get(b"__construct".as_slice()) else {
            self.release_all(args);
            return Ok(Value::Object(oid));
        };
        let callee = Callee {
            new_instance: Some(NewInstance {
                oid,
                is_clone: false,
            }),
            ..Callee::method(ctor, Some(oid), cdef.name.clone())
        };
        self.invoke_callee(frames, callee, args, host)
    }

    pub(crate) fn invoke_method_returning_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        method: Arc<RuntimeMethodDef>,
        oid: Option<ObjectId>,
        called_class: Vec<u8>,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let callee = Callee::method(&method, oid, called_class);
        self.invoke_callee(frames, callee, args, host)
    }

    pub(crate) fn release_all(&mut self, values: impl IntoIterator<Item = Value>) {
        for v in values {
            self.heap.release_value(&v);
        }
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

    pub(crate) fn find_prop_def(
        &self,
        ckey: &str,
        prop_name: &[u8],
    ) -> Option<Arc<RuntimePropDef>> {
        let cdef = self.classes.get(ckey)?;
        cdef.properties
            .iter()
            .find(|p| p.name == prop_name)
            .cloned()
    }

    /// Look up a method by normalized class name and lowercase method name.
    pub(crate) fn find_method(&self, ckey: &str, mlower: &[u8]) -> Option<Arc<RuntimeMethodDef>> {
        self.classes.get(ckey)?.methods.get(mlower).cloned()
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

    fn inaccessible_method_message(
        &self,
        frames: &[CallFrame],
        m: &RuntimeMethodDef,
        class: &[u8],
        method: &[u8],
    ) -> String {
        let scope = match frames.last().and_then(|f| f.declaring_class.as_ref()) {
            Some(c) => format!("scope {}", String::from_utf8_lossy(c)),
            None => "global scope".to_string(),
        };
        let target = format!(
            "{}::{}",
            String::from_utf8_lossy(class),
            String::from_utf8_lossy(method)
        );
        let vis = visibility_name(m.visibility);
        if method == b"__construct" {
            format!("Call to {vis} {target}() from {scope}")
        } else {
            format!("Call to {vis} method {target}() from {scope}")
        }
    }

    /// Find a static property's shared cell, or explain why it cannot be used.
    fn lookup_static_prop(
        &self,
        frames: &[CallFrame],
        class: &[u8],
        prop: &[u8],
        loaded: bool,
    ) -> Result<(RefId, Arc<RuntimePropDef>), String> {
        let display = String::from_utf8_lossy(class);
        let pname = String::from_utf8_lossy(prop);
        let ckey = normalize_class_name(class);
        let cdef = match self.classes.get(&ckey) {
            Some(c) if loaded => c,
            _ => return Err(format!("Class \"{display}\" not found")),
        };
        let found = cdef
            .static_props
            .get(prop)
            .zip(cdef.properties.iter().find(|p| p.name == prop));
        let Some((cell, pdef)) = found else {
            return Err(format!(
                "Access to undeclared static property {}::${pname}",
                String::from_utf8_lossy(&cdef.name)
            ));
        };
        if !self.can_access(frames, &pdef.owner_class, pdef.visibility) {
            return Err(format!(
                "Cannot access {} property {}::${pname}",
                visibility_name(pdef.visibility),
                String::from_utf8_lossy(&cdef.name)
            ));
        }
        Ok((*cell, Arc::clone(pdef)))
    }

    /// Find a class constant's value (borrowed count), or explain why it cannot be used.
    fn lookup_class_const(
        &self,
        frames: &[CallFrame],
        class: &[u8],
        name: &[u8],
        loaded: bool,
    ) -> Result<Value, String> {
        let kname = String::from_utf8_lossy(name);
        let cdef = match self.classes.get(&normalize_class_name(class)) {
            Some(c) if loaded => c,
            _ if is_builtin_class(class) => {
                return Err(format!(
                    "Undefined constant {}::{kname}",
                    String::from_utf8_lossy(class)
                ));
            }
            _ => {
                return Err(format!(
                    "Class \"{}\" not found",
                    String::from_utf8_lossy(class)
                ));
            }
        };
        let cname = String::from_utf8_lossy(&cdef.name);
        let Some(c) = cdef.constants.get(name) else {
            return Err(format!("Undefined constant {cname}::{kname}"));
        };
        if !self.can_access(frames, &c.owner_class, c.visibility) {
            return Err(format!(
                "Cannot access {} constant {cname}::{kname}",
                visibility_name(c.visibility)
            ));
        }
        Ok(c.value.clone())
    }

    fn builtin_class_const(&self, class: &[u8], name: &[u8]) -> Option<Value> {
        match normalize_class_name(class).as_str() {
            "pdo" => self.pdo_class_const(name),
            "datetime" | "datetimeimmutable" | "datetimeinterface" => {
                crate::ext_date::date_format_const(name)
            }
            _ => None,
        }
    }

    /// `static $var` cell of the running function: per closure object, else per function (and per
    /// using class for trait methods).
    fn static_var_cell(&mut self, frames: &[CallFrame], func_ref: FuncRef, index: u32) -> RefId {
        let f = frames.last().expect("active frame");
        if let Some(cell) = f.closure_statics.get(index as usize) {
            return *cell;
        }
        let key = (func_ref, f.declaring_class.clone(), index);
        if let Some(cell) = self.fn_statics.get(&key) {
            return *cell;
        }
        let cell = self.heap.alloc_ref(Value::Undefined);
        self.fn_statics.insert(key, cell);
        cell
    }

    /// Canonical lookup key of a class name, following `class_alias()`.
    fn canonical_class_key(&self, name: &[u8]) -> String {
        let key = normalize_class_name(name);
        match self.classes.get(&key) {
            Some(c) => normalize_class_name(&c.name),
            None => key,
        }
    }

    fn is_throwable_class(&self, class_name: &[u8]) -> bool {
        self.class_is_instance_of(class_name, b"Throwable")
    }

    fn class_is_instance_of(&self, actual: &[u8], target: &[u8]) -> bool {
        let target_key = self.canonical_class_key(target);
        let mut cur_key = self.canonical_class_key(actual);
        let mut guard = 0;
        loop {
            if cur_key == target_key || builtin_class_ancestors(&cur_key).contains(&&*target_key) {
                return true;
            }
            if is_builtin_exception_class(cur_key.as_bytes())
                && (exception_matches_catch(cur_key.as_bytes(), target_key.as_bytes())
                    || target_key == "stringable")
            {
                return true;
            }
            let Some(cdef) = self.classes.get(&cur_key) else {
                return false;
            };
            // Interfaces are flattened at declaration, except built-in ones.
            let implements = cdef.interfaces.iter().any(|i| {
                let ikey = self.canonical_class_key(i);
                ikey == target_key || builtin_class_ancestors(&ikey).contains(&&*target_key)
            });
            let implicit = match target_key.as_str() {
                "stringable" => cdef.methods.contains_key(b"__tostring".as_slice()),
                "unitenum" => cdef.kind == ClassKind::Enum,
                "backedenum" => cdef.kind == ClassKind::Enum && cdef.enum_backing.is_some(),
                _ => false,
            };
            if implements || implicit {
                return true;
            }
            guard += 1;
            match &cdef.parent {
                Some(p) if guard <= 256 => cur_key = self.canonical_class_key(p),
                _ => return false,
            }
        }
    }

    /// `value instanceof class`, resolving `self` / `static` / `parent` against the given scope.
    fn value_is_instance_of(
        &self,
        val: &Value,
        class: &[u8],
        declaring: Option<&[u8]>,
        called: Option<&[u8]>,
    ) -> bool {
        let parent;
        let class = if class.eq_ignore_ascii_case(b"self") {
            declaring.unwrap_or(class)
        } else if class.eq_ignore_ascii_case(b"static") {
            called.unwrap_or(class)
        } else if class.eq_ignore_ascii_case(b"parent") {
            parent = declaring
                .and_then(|d| self.classes.get(&normalize_class_name(d)))
                .and_then(|c| c.parent.clone());
            parent.as_deref().unwrap_or(class)
        } else {
            class
        };
        let builtin = |name: &str| self.class_is_instance_of(name.as_bytes(), class);
        match self.heap.deref_value(val) {
            Value::Object(oid) => {
                self.class_is_instance_of(&self.heap.object(*oid).class_name, class)
            }
            Value::Exception(eid) => {
                let thrown = &self.heap.exception(*eid).class_name;
                exception_matches_catch(thrown, class)
                    || normalize_class_name(class) == "stringable"
            }
            Value::Closure(_) => builtin("Closure"),
            Value::Generator(_) => builtin("Generator"),
            Value::WeakRef(_) => builtin("WeakReference"),
            _ => false,
        }
    }

    /// Whether a value satisfies the `callable` type. Unknown plain function names are accepted
    /// (built-ins have no registry) and fail when called.
    fn is_callable_value(&self, val: &Value) -> bool {
        let has_method = |class: &[u8], method: &[u8], magic: &[u8]| {
            let ckey = normalize_class_name(class);
            match self.classes.get(&ckey) {
                Some(c) => {
                    c.methods.contains_key(&method.to_ascii_lowercase())
                        || c.methods.contains_key(magic)
                }
                None => is_builtin_class(class),
            }
        };
        match self.heap.deref_value(val) {
            Value::Closure(_) => true,
            Value::Object(oid) => {
                let ckey = normalize_class_name(&self.heap.object(*oid).class_name);
                self.find_method(&ckey, b"__invoke").is_some()
            }
            Value::Bytes(b) => match b.windows(2).position(|w| w == b"::") {
                Some(pos) => has_method(&b[..pos], &b[pos + 2..], b"__callstatic"),
                None => {
                    !b.is_empty()
                        && b.iter().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\\' | 0x80..)
                        })
                }
            },
            Value::Array(id) => {
                let arr = self.heap.array(*id);
                let pair = arr.get(&ArrayKey::Int(0)).zip(arr.get(&ArrayKey::Int(1)));
                let Some((target, method)) = pair.filter(|_| arr.len() == 2) else {
                    return false;
                };
                let Value::Bytes(m) = self.heap.deref_value(method) else {
                    return false;
                };
                match self.heap.deref_value(target) {
                    Value::Object(oid) => {
                        has_method(&self.heap.object(*oid).class_name, m, b"__call")
                    }
                    Value::Bytes(c) => has_method(c, m, b"__callstatic"),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Check a value against a type declaration, applying scalar coercions. The result borrows
    /// the caller's reference count.
    pub(crate) fn coerce_typed(
        &self,
        val: &Value,
        hint: &TypeHint,
        strict: bool,
        declaring: Option<&[u8]>,
        called: Option<&[u8]>,
    ) -> Option<Value> {
        let env = TypeEnv {
            instance_of: &|v, class| self.value_is_instance_of(v, class, declaring, called),
            is_callable: &|v| self.is_callable_value(v),
        };
        check_or_coerce_type(val, hint, strict, &self.heap, &env)
    }

    /// Type declaration as engine messages print it, with relative class names resolved.
    fn describe_type(
        &self,
        hint: &TypeHint,
        declaring: Option<&[u8]>,
        called: Option<&[u8]>,
    ) -> String {
        let resolve = |h: &TypeHint| match h {
            TypeHint::Named(n) => {
                let class = match n.to_ascii_lowercase().as_slice() {
                    b"self" => declaring.map(<[u8]>::to_vec),
                    b"static" => called.map(<[u8]>::to_vec),
                    b"parent" => declaring
                        .and_then(|d| self.classes.get(&normalize_class_name(d)))
                        .and_then(|c| c.parent.clone()),
                    _ => None,
                };
                class.map_or_else(|| h.clone(), TypeHint::Named)
            }
            other => other.clone(),
        };
        type_hint_display(&match hint {
            TypeHint::Nullable(sub) => TypeHint::Nullable(Box::new(resolve(sub))),
            TypeHint::Union(parts) => TypeHint::Union(parts.iter().map(resolve).collect()),
            other => resolve(other),
        })
    }

    /// Store an owned value into an object property, creating it if needed.
    pub(crate) fn store_property(&mut self, oid: ObjectId, name: Vec<u8>, val: Value) {
        let inst = self.heap.object_mut(oid);
        match inst.props.get(&name) {
            Some(Value::Ref(rid)) => {
                let rid = *rid;
                self.heap.set_ref_val(rid, val);
            }
            Some(_) => {
                let old = inst.props.insert(name, val);
                if let Some(old) = old {
                    self.heap.release_value(&old);
                }
            }
            None => {
                inst.prop_order.push(name.clone());
                inst.props.insert(name, val);
            }
        }
    }

    // --- Operators needing VM services ---

    /// `$a + $b` on two arrays: left operand's entries win, right operand's new keys are appended.
    fn array_union(&mut self, frames: &[CallFrame], lhs: Reg, rhs: Reg) -> Option<Value> {
        let regs = &frames.last().unwrap().regs;
        let (Value::Array(l), Value::Array(r)) = (
            self.heap.deref_value(&regs[lhs.0 as usize]),
            self.heap.deref_value(&regs[rhs.0 as usize]),
        ) else {
            return None;
        };
        let (l, r) = (*l, *r);
        self.heap.retain_array(l);
        let missing: Vec<(ArrayKey, Value)> = {
            let left = self.heap.array(l);
            self.heap
                .array(r)
                .raw_entries()
                .iter()
                .flatten()
                .filter(|(k, _)| left.get(k).is_none())
                .cloned()
                .collect()
        };
        if missing.is_empty() {
            return Some(Value::Array(l));
        }
        let out = self.heap.separate_array(l);
        for (k, v) in missing {
            let v = self.heap.clone_deref(&v);
            self.heap.array_mut(out).insert(k, v);
        }
        Some(Value::Array(out))
    }

    fn unsupported_operands(
        &self,
        frames: &[CallFrame],
        lhs: Reg,
        rhs: Reg,
        op: &str,
    ) -> Option<String> {
        let regs = &frames.last().unwrap().regs;
        let l = self.heap.deref_value(&regs[lhs.0 as usize]);
        let r = self.heap.deref_value(&regs[rhs.0 as usize]);
        (l.is_heap_handle() || r.is_heap_handle()).then(|| {
            format!(
                "Unsupported operand types: {} {op} {}",
                given_type_name(l, &self.heap),
                given_type_name(r, &self.heap)
            )
        })
    }

    /// String conversion of an owned value, calling `__toString()` on objects.
    fn stringify(
        &mut self,
        frames: &mut Vec<CallFrame>,
        val: Value,
        host: &mut dyn Host,
    ) -> Result<Vec<u8>, Diagnostic> {
        let bytes = match val {
            Value::Bytes(b) => return Ok(b),
            Value::Object(oid) => {
                let cname = self.heap.object(oid).class_name.clone();
                let ckey = normalize_class_name(&cname);
                let converted = if let Some(m) = self.find_method(&ckey, b"__tostring") {
                    let args = Vec::new();
                    self.invoke_method_returning_value(frames, m, Some(oid), cname, args, host)
                } else {
                    let (unit_id, line) = self.current_site(frames);
                    let no_args = CallSpec { args: Vec::new() };
                    let builtin = self.try_call_builtin_object_method(
                        oid,
                        &cname,
                        b"__tostring",
                        &no_args,
                        frames,
                        host,
                        unit_id,
                        line,
                    );
                    match builtin {
                        Ok(Some(BuiltinOutcome::Value(v))) => Ok(v),
                        Ok(Some(BuiltinOutcome::Throw(exc))) => Err(self.raise(exc)),
                        Ok(_) => Err(self.not_stringable(frames, &cname)),
                        Err(diag) => Err(diag),
                    }
                };
                self.heap.release_object(oid);
                let converted = converted?;
                let bytes = converted.to_echo_bytes(&self.heap);
                self.heap.release_value(&converted);
                bytes
            }
            Value::Closure(_) | Value::Generator(_) | Value::WeakRef(_) => {
                let cname = given_type_name(&val, &self.heap);
                self.heap.release_value(&val);
                return Err(self.not_stringable(frames, cname.as_bytes()));
            }
            other => {
                let bytes = other.to_echo_bytes(&self.heap);
                self.heap.release_value(&other);
                bytes
            }
        };
        Ok(bytes)
    }

    fn not_stringable(&mut self, frames: &[CallFrame], class: &[u8]) -> Diagnostic {
        self.raise_error(
            frames,
            b"Error",
            format!(
                "Object of class {} could not be converted to string",
                String::from_utf8_lossy(class)
            ),
        )
    }

    // --- `foreach` ---

    /// Start iterating an owned value (by value).
    fn foreach_target(
        &mut self,
        frames: &mut Vec<CallFrame>,
        val: Value,
        host: &mut dyn Host,
    ) -> Result<ForeachTarget, Diagnostic> {
        let array_id = match val {
            Value::Array(id) => id,
            Value::Generator(gen_id) => {
                return Ok(ForeachTarget::Generator {
                    gen_id,
                    started: false,
                });
            }
            Value::Object(oid) => {
                let cname = self.heap.object(oid).class_name.clone();
                let ckey = normalize_class_name(&cname);
                if let Some(m) = self.find_method(&ckey, b"getiterator") {
                    let it = self.invoke_method_returning_value(
                        frames,
                        m,
                        Some(oid),
                        cname,
                        Vec::new(),
                        host,
                    );
                    self.heap.release_object(oid);
                    return self.foreach_target(frames, it?, host);
                } else if let Some(items) = self.builtin_iteration_items(oid, &ckey) {
                    self.heap.release_object(oid);
                    self.heap.alloc_array(items)
                } else if self.class_is_instance_of(&cname, b"Iterator") {
                    if let Some(m) = self.find_method(&ckey, b"rewind") {
                        let res = self.invoke_method_returning_value(
                            frames,
                            m,
                            Some(oid),
                            cname,
                            Vec::new(),
                            host,
                        );
                        match res {
                            Ok(v) => self.heap.release_value(&v),
                            Err(diag) => {
                                self.heap.release_object(oid);
                                return Err(diag);
                            }
                        }
                    }
                    return Ok(ForeachTarget::UserIterator {
                        oid,
                        started: false,
                    });
                } else {
                    // Iterate the properties visible from the current scope.
                    let snap = self.heap.object(oid).clone();
                    let mut arr = PhpArray::new();
                    for k in &snap.prop_order {
                        let visible = self
                            .find_prop_def(&ckey, k)
                            .is_none_or(|p| self.can_access(frames, &p.owner_class, p.visibility));
                        if let Some(v) = snap.props.get(k)
                            && visible
                            && !matches!(v, Value::Undefined)
                        {
                            let cv = self.heap.clone_deref(v);
                            arr.insert(ArrayKey::Bytes(k.clone()), cv);
                        }
                    }
                    self.heap.release_object(oid);
                    self.heap.alloc_array(arr)
                }
            }
            other => {
                let (unit, line) = self.current_site(frames);
                let msg = format!(
                    "foreach() argument must be of type array|object, {} given",
                    given_type_name(&other, &self.heap)
                );
                self.emit_warning(host, msg, unit, line);
                self.heap.release_value(&other);
                self.heap.alloc_array(PhpArray::new())
            }
        };
        Ok(ForeachTarget::Array { array_id, pos: 0 })
    }

    /// Snapshot of what `foreach` yields for natively implemented traversable classes.
    fn builtin_iteration_items(&mut self, oid: ObjectId, ckey: &str) -> Option<PhpArray> {
        let newest_first = match ckey {
            "pdostatement" => return Some(self.pdo_statement_rows(oid)),
            "arrayobject" | "splqueue" => false,
            "splstack" => true,
            _ => return None,
        };
        let Some(Value::Array(id)) = self.heap.object(oid).props.get(b"__items".as_slice()) else {
            return None;
        };
        let mut entries: Vec<(ArrayKey, Value)> = self
            .heap
            .array(*id)
            .raw_entries()
            .iter()
            .flatten()
            .cloned()
            .collect();
        if newest_first {
            entries.reverse();
        }
        let mut items = PhpArray::new();
        for (k, v) in entries {
            let v = self.heap.clone_deref(&v);
            items.insert(k, v);
        }
        Some(items)
    }

    /// Step the innermost array `foreach`, returning the array and entry position to bind.
    fn advance_foreach_array(&mut self, frames: &mut [CallFrame]) -> Option<(ArrayId, usize)> {
        let state = frames.last_mut()?.foreach_stack.last_mut()?;
        let (array_id, pos) = match state {
            ForeachTarget::Array { array_id, pos } => (*array_id, pos),
            ForeachTarget::RefArray { ref_id, pos } => {
                let Value::Array(id) = *self.heap.ref_val(*ref_id) else {
                    return None;
                };
                let id = if self.heap.array_refcount(id) == 1 {
                    id
                } else {
                    self.heap.retain_array(id);
                    let sep = self.heap.separate_array(id);
                    self.heap.set_ref_val(*ref_id, Value::Array(sep));
                    sep
                };
                (id, pos)
            }
            ForeachTarget::Generator { .. } | ForeachTarget::UserIterator { .. } => return None,
        };
        let entries = self.heap.array(array_id).raw_entries();
        while *pos < entries.len() && entries[*pos].is_none() {
            *pos += 1;
        }
        let idx = *pos;
        (idx < entries.len()).then(|| {
            *pos += 1;
            (array_id, idx)
        })
    }

    /// Read the file named by an `include`-family statement.
    fn load_include(
        &mut self,
        raw: &str,
        kind: IncludeKind,
        unit_id: UnitId,
        line: Option<u32>,
        host: &mut dyn Host,
    ) -> Result<Loaded, Diagnostic> {
        let resolved = self.resolve_include_path(unit_id, raw);
        let canonical = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
        let once = matches!(kind, IncludeKind::IncludeOnce | IncludeKind::RequireOnce);
        if once && self.included_files.contains(&canonical) {
            return Ok(Loaded::Value(Value::Bool(true)));
        }
        let err = match self.read_file(&canonical) {
            Ok(bytes) => return Ok(Loaded::Source(SourceFile::new(canonical, bytes))),
            Err(e) => crate::ext_fs::describe(&e),
        };
        let func = match kind {
            IncludeKind::Include => "include",
            IncludeKind::IncludeOnce => "include_once",
            IncludeKind::Require => "require",
            _ => "require_once",
        };
        let msg = format!("{func}({raw}): Failed to open stream: {err}");
        self.emit_warning(host, msg, unit_id, line);
        if matches!(kind, IncludeKind::Require | IncludeKind::RequireOnce) {
            let msg =
                format!("Uncaught Error: Failed opening required '{raw}' (include_path='.:')");
            self.destructors_disabled = true;
            return Err(Diagnostic::runtime_error(
                msg,
                self.units[unit_id.0].source_path.clone(),
                line,
            ));
        }
        let msg = format!("{func}(): Failed opening '{raw}' for inclusion (include_path='.:')");
        self.emit_warning(host, msg, unit_id, line);
        Ok(Loaded::Value(Value::Bool(false)))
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
            file: self
                .units
                .get(unit_id.0)
                .and_then(|u| u.source_path.clone()),
            line: line.unwrap_or(0),
            previous: None,
        })
    }

    /// `new Exception($message, $code, $previous)` and friends.
    fn construct_exception(
        &mut self,
        frames: &[CallFrame],
        class_name: Vec<u8>,
        spec: &CallSpec,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> ExceptionId {
        let unit = Arc::clone(&self.units[unit_id.0]);
        let mut exc = ExceptionObject {
            class_name,
            message: Vec::new(),
            code: b"0".to_vec(),
            file: unit.source_path.clone(),
            line: line.unwrap_or(0),
            previous: None,
        };
        for (i, arg) in spec.args.iter().enumerate() {
            let param = match arg.name {
                Some(n) => unit_bytes(&unit, n),
                None => match i {
                    0 => b"message".as_slice(),
                    1 => b"code",
                    2 => b"previous",
                    _ => b"",
                },
            };
            let v = self.read_deref(frames, arg.reg);
            match (param, &v) {
                (b"message", _) => exc.message = v.to_echo_bytes(&self.heap),
                (b"code", _) => exc.code = v.to_int(&self.heap).to_string().into_bytes(),
                (b"previous", Value::Exception(prev)) if exc.previous.is_none() => {
                    exc.previous = Some(Box::new(Value::Exception(*prev)));
                    continue;
                }
                (b"previous", Value::Object(prev))
                    if exc.previous.is_none()
                        && self.is_throwable_class(&self.heap.object(*prev).class_name) =>
                {
                    exc.previous = Some(Box::new(Value::Object(*prev)));
                    continue;
                }
                _ => {}
            }
            self.heap.release_value(&v);
        }
        self.heap.alloc_exception(exc)
    }

    /// Built-in `Throwable` methods; `None` if the method does not exist.
    fn call_exception_method(&mut self, eid: ExceptionId, mlower: &[u8]) -> Option<Value> {
        let exc = self.heap.exception(eid);
        Some(match mlower {
            b"getmessage" => Value::Bytes(exc.message.clone()),
            b"getcode" => {
                let numeric = std::str::from_utf8(&exc.code)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n == 0 || exc.class_name != b"PDOException");
                match numeric {
                    Some(n) => Value::Int(n),
                    None => Value::Bytes(exc.code.clone()),
                }
            }
            b"getline" => Value::Int(i64::from(exc.line)),
            b"getfile" => Value::Bytes(
                exc.file
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned().into_bytes())
                    .unwrap_or_default(),
            ),
            b"getprevious" => match exc.previous.as_deref() {
                Some(prev) => {
                    let v = prev.clone();
                    self.heap.retain_value(&v);
                    v
                }
                None => Value::Null,
            },
            b"gettrace" => Value::Array(self.heap.alloc_array(PhpArray::new())),
            b"gettraceasstring" => Value::Bytes(b"#0 {main}".to_vec()),
            b"__tostring" => {
                Value::Bytes(self.describe_throwable(&Value::Exception(eid)).into_bytes())
            }
            _ => return None,
        })
    }

    fn init_user_exception_location(&mut self, oid: ObjectId, unit_id: UnitId, line: Option<u32>) {
        let file = self.units[unit_id.0]
            .source_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned().into_bytes())
            .unwrap_or_default();
        let line_no = i64::from(line.unwrap_or(0));
        let old_f = self
            .heap
            .object_mut(oid)
            .props
            .insert(b"file".to_vec(), Value::Bytes(file));
        if let Some(old) = old_f {
            self.heap.release_value(&old);
        }
        let old_l = self
            .heap
            .object_mut(oid)
            .props
            .insert(b"line".to_vec(), Value::Int(line_no));
        if let Some(old) = old_l {
            self.heap.release_value(&old);
        }
    }

    fn apply_exception_ctor_args(
        &mut self,
        oid: ObjectId,
        frames: &[CallFrame],
        spec: &CallSpec,
        unit_id: UnitId,
    ) {
        let unit = Arc::clone(&self.units[unit_id.0]);
        for (i, arg) in spec.args.iter().enumerate() {
            let param = match arg.name {
                Some(n) => unit_bytes(&unit, n),
                None => match i {
                    0 => b"message".as_slice(),
                    1 => b"code",
                    2 => b"previous",
                    _ => b"",
                },
            };
            let v = self.read_deref(frames, arg.reg);
            match (param, &v) {
                (b"message", _) => {
                    let msg = v.to_echo_bytes(&self.heap);
                    if let Some(old) = self
                        .heap
                        .object_mut(oid)
                        .props
                        .insert(b"message".to_vec(), Value::Bytes(msg))
                    {
                        self.heap.release_value(&old);
                    }
                }
                (b"code", _) => {
                    let code = v.to_int(&self.heap);
                    if let Some(old) = self
                        .heap
                        .object_mut(oid)
                        .props
                        .insert(b"code".to_vec(), Value::Int(code))
                    {
                        self.heap.release_value(&old);
                    }
                }
                (b"previous", Value::Exception(_)) => {
                    if let Some(old) = self
                        .heap
                        .object_mut(oid)
                        .props
                        .insert(b"previous".to_vec(), v)
                    {
                        self.heap.release_value(&old);
                    }
                    continue;
                }
                (b"previous", Value::Object(prev))
                    if self.is_throwable_class(&self.heap.object(*prev).class_name) =>
                {
                    if let Some(old) = self
                        .heap
                        .object_mut(oid)
                        .props
                        .insert(b"previous".to_vec(), v)
                    {
                        self.heap.release_value(&old);
                    }
                    continue;
                }
                _ => {}
            }
            self.heap.release_value(&v);
        }
    }

    fn call_user_exception_method(&mut self, oid: ObjectId, mlower: &[u8]) -> Option<Value> {
        let obj = self.heap.object(oid);
        Some(match mlower {
            b"getmessage" => {
                let bytes = obj
                    .props
                    .get(b"message".as_slice())
                    .map(|v| v.to_echo_bytes(&self.heap))
                    .unwrap_or_default();
                Value::Bytes(bytes)
            }
            b"getcode" => match obj.props.get(b"code".as_slice()) {
                Some(v) => {
                    let out = self.heap.deref_value(v).clone();
                    self.heap.retain_value(&out);
                    out
                }
                None => Value::Int(0),
            },
            b"getline" => Value::Int(
                obj.props
                    .get(b"line".as_slice())
                    .map_or(0, |v| v.to_int(&self.heap)),
            ),
            b"getfile" => Value::Bytes(
                obj.props
                    .get(b"file".as_slice())
                    .map(|v| v.to_echo_bytes(&self.heap))
                    .unwrap_or_default(),
            ),
            b"getprevious" => match obj.props.get(b"previous".as_slice()) {
                Some(v) => {
                    let out = self.heap.deref_value(v).clone();
                    self.heap.retain_value(&out);
                    out
                }
                None => Value::Null,
            },
            b"gettrace" => Value::Array(self.heap.alloc_array(PhpArray::new())),
            b"gettraceasstring" => Value::Bytes(b"#0 {main}".to_vec()),
            b"__tostring" => {
                Value::Bytes(self.describe_throwable(&Value::Object(oid)).into_bytes())
            }
            _ => return None,
        })
    }

    /// Ensure variable `name` in `frames[frame_idx]` is backed by a shared `RefId`, returning a
    /// freshly retained handle to that cell.
    fn ensure_frame_var_ref(
        &mut self,
        frames: &mut [CallFrame],
        frame_idx: usize,
        name: &[u8],
    ) -> RefId {
        let func_ref = frames[frame_idx].func_ref;
        let static_slot = self
            .chunk(func_ref)
            .var_slots
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, reg)| *reg);
        if let Some(slot) = static_slot {
            let idx = slot.0 as usize;
            if let Value::Ref(rid) = frames[frame_idx].regs[idx] {
                self.heap.retain_ref(rid);
                return rid;
            }
            let current = std::mem::replace(&mut frames[frame_idx].regs[idx], Value::Undefined);
            let rid = self.heap.alloc_ref(current);
            frames[frame_idx].regs[idx] = Value::Ref(rid);
            self.heap.retain_ref(rid);
            return rid;
        }
        if let Some(&rid) = frames[frame_idx].extra_vars.get(name) {
            self.heap.retain_ref(rid);
            return rid;
        }
        let rid = self.heap.alloc_ref(Value::Undefined);
        frames[frame_idx].extra_vars.insert(name.to_vec(), rid);
        self.heap.retain_ref(rid);
        rid
    }

    /// Deliver the outcome of a built-in call to the current frame.
    fn finish_builtin(
        &mut self,
        frames: &mut Vec<CallFrame>,
        dst: Reg,
        outcome: BuiltinOutcome,
        pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        match outcome {
            BuiltinOutcome::Value(v) => self.write_temp(frames, dst, v),
            BuiltinOutcome::Throw(exc) => self.throw_exception(frames, exc, pc, stop_depth)?,
            BuiltinOutcome::Undefined => self.write_temp(frames, dst, Value::Null),
        }
        Ok(())
    }

    /// Release everything a popped frame still owns. Frames that completed normally have already
    /// handed over their generator and constructed object.
    fn release_frame(&mut self, frame: CallFrame) {
        for fs in frame.foreach_stack.into_iter().rev() {
            self.heap.release_value(&fs.handle());
        }
        for v in frame.finally_stack.iter().filter_map(PendingAction::handle) {
            self.heap.release_value(&v);
        }
        self.release_all(frame.regs);
        for cell in frame.closure_statics {
            self.heap.release_ref(cell);
        }
        for cell in frame.extra_vars.into_values() {
            self.heap.release_ref(cell);
        }
        if let Some(gid) = frame.active_generator
            && self.heap.is_generator_live(gid)
        {
            self.heap.generator_mut(gid).status = GeneratorStatus::Closed;
        }
        if let Some(inst) = frame.ctor_return_obj {
            if !inst.is_clone {
                self.heap.suppress_destructor(inst.oid);
            }
            self.heap.release_object(inst.oid);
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

    pub(crate) fn ensure_var_ref(&mut self, frames: &mut [CallFrame], slot: Reg) -> RefId {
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

    /// Expand a `CallSpec` containing `...$iterable` unpacked arguments into concrete
    /// `(optional_name, value)` pairs.
    #[allow(clippy::type_complexity)]
    fn unpack_call_args(
        &mut self,
        frames: &mut Vec<CallFrame>,
        spec: &CallSpec,
        caller_unit: UnitId,
        host: &mut dyn Host,
        site: &CallSite,
    ) -> Result<Vec<(Option<Vec<u8>>, Value)>, ExceptionId> {
        let names = Arc::clone(&self.units[caller_unit.0]);
        let mut out: Vec<(Option<Vec<u8>>, Value)> = Vec::with_capacity(spec.args.len());
        for arg in &spec.args {
            if !arg.unpack {
                let name = arg.name.map(|nc| unit_bytes(&names, nc).to_vec());
                let v = self.read_deref(frames, arg.reg);
                out.push((name, v));
                continue;
            }
            let src = self.read_deref(frames, arg.reg);
            match src {
                Value::Array(aid) => {
                    let raw: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(aid)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .map(|(k, v)| (k.clone(), self.heap.deref_value(v).clone()))
                        .collect();
                    for (_, v) in &raw {
                        self.heap.retain_value(v);
                    }
                    self.heap.release_array(aid);
                    for (k, v) in raw {
                        match k {
                            ArrayKey::Int(_) => out.push((None, v)),
                            ArrayKey::Bytes(b) => out.push((Some(b), v)),
                        }
                    }
                }
                Value::Generator(gid) => {
                    let mut iter_err: Option<ExceptionId> = None;
                    loop {
                        let status = self.heap.generator(gid).status;
                        if status == GeneratorStatus::Closed {
                            break;
                        }
                        if let Err(diag) =
                            self.resume_generator(frames, gid, Resume::Send(Value::Null), host)
                        {
                            iter_err = Some(match self.pending_throw.take() {
                                Some(Value::Exception(e)) => e,
                                Some(other) => {
                                    self.heap.release_value(&other);
                                    self.alloc_exc(b"Error", diag.message, site.unit, site.line)
                                }
                                None => {
                                    self.alloc_exc(b"Error", diag.message, site.unit, site.line)
                                }
                            });
                            break;
                        }
                        if self.heap.generator(gid).status != GeneratorStatus::Suspended {
                            break;
                        }
                        let k = self.heap.generator(gid).current_key.clone();
                        let v = self.heap.generator(gid).current_val.clone();
                        self.heap.retain_value(&v);
                        match self.heap.deref_value(&k) {
                            Value::Bytes(b) => out.push((Some(b.clone()), v)),
                            _ => out.push((None, v)),
                        }
                    }
                    self.heap.release_generator(gid);
                    if let Some(exc) = iter_err {
                        self.release_all(out.into_iter().map(|(_, v)| v));
                        return Err(exc);
                    }
                }
                other => {
                    let given = given_type_name(&other, &self.heap);
                    self.heap.release_value(&other);
                    self.release_all(out.into_iter().map(|(_, v)| v));
                    return Err(self.alloc_exc(
                        b"TypeError",
                        format!("Only arrays and Traversables can be unpacked, {given} given"),
                        site.unit,
                        site.line,
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Match call-site arguments to parameters and push the callee's frame. On error everything
    /// the call would have owned (including an object under construction) is released.
    #[allow(clippy::too_many_arguments)]
    fn push_user_call(
        &mut self,
        frames: &mut Vec<CallFrame>,
        target: Callee,
        spec: &CallSpec,
        caller_unit: UnitId,
        return_dst: Reg,
        caller_strict: bool,
        line: Option<u32>,
        host: &mut dyn Host,
    ) -> Result<(), ExceptionId> {
        let site = CallSite {
            unit: caller_unit,
            line,
            from_user_code: true,
        };
        if frames.len() >= self.budget.max_call_depth {
            let msg = format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            );
            return Err(self.reject_call(target.new_instance, b"Error", msg, &site));
        }

        let unit = Arc::clone(&self.units[target.func_ref.unit.0]);
        let callee = &unit.functions[target.func_ref.func.0 as usize];
        let names = Arc::clone(&self.units[caller_unit.0]);
        let variadic_idx = callee.params.iter().position(|p| p.variadic);

        let has_unpack = spec.args.iter().any(|a| a.unpack);
        let mut bound = BoundArgs {
            params: vec![None; callee.params.len()],
            extra: Vec::new(),
            passed: spec.args.len(),
        };
        let mut pos_idx = 0usize;
        let mut error = None;
        if has_unpack {
            let unpacked = match self.unpack_call_args(frames, spec, caller_unit, host, &site) {
                Ok(v) => v,
                Err(exc) => {
                    if let Some(inst) = target.new_instance {
                        if !inst.is_clone {
                            self.heap.suppress_destructor(inst.oid);
                        }
                        self.heap.release_object(inst.oid);
                    }
                    return Err(exc);
                }
            };
            bound.passed = unpacked.len();
            let mut unpacked_it = unpacked.into_iter();
            for (opt_name, v) in unpacked_it.by_ref() {
                let p_idx = if let Some(arg_name) = opt_name {
                    match callee
                        .params
                        .iter()
                        .position(|p| p.name == arg_name && !p.variadic)
                    {
                        Some(i) if bound.params[i].is_some() => {
                            self.heap.release_value(&v);
                            error = Some(format!(
                                "Named parameter ${} overwrites previous argument",
                                String::from_utf8_lossy(&arg_name)
                            ));
                            break;
                        }
                        Some(i) => i,
                        None if variadic_idx.is_some() => {
                            bound.extra.push((Some(arg_name), v));
                            continue;
                        }
                        None => {
                            self.heap.release_value(&v);
                            error = Some(format!(
                                "Unknown named parameter ${}",
                                String::from_utf8_lossy(&arg_name)
                            ));
                            break;
                        }
                    }
                } else if Some(pos_idx) == variadic_idx {
                    bound.extra.push((None, v));
                    continue;
                } else if pos_idx < callee.params.len() {
                    pos_idx += 1;
                    pos_idx - 1
                } else {
                    self.heap.release_value(&v);
                    continue;
                };
                bound.params[p_idx] = Some(v);
            }
            self.release_all(unpacked_it.map(|(_, v)| v));
        } else {
            for arg in &spec.args {
                let p_idx = if let Some(name_const) = arg.name {
                    let arg_name = unit_bytes(&names, name_const);
                    match callee
                        .params
                        .iter()
                        .position(|p| p.name == arg_name && !p.variadic)
                    {
                        Some(i) if bound.params[i].is_some() => {
                            error = Some(format!(
                                "Named parameter ${} overwrites previous argument",
                                String::from_utf8_lossy(arg_name)
                            ));
                            break;
                        }
                        Some(i) => i,
                        None if variadic_idx.is_some() => {
                            let v = self.read_deref(frames, arg.reg);
                            bound.extra.push((Some(arg_name.to_vec()), v));
                            continue;
                        }
                        None => {
                            error = Some(format!(
                                "Unknown named parameter ${}",
                                String::from_utf8_lossy(arg_name)
                            ));
                            break;
                        }
                    }
                } else if Some(pos_idx) == variadic_idx {
                    let v = self.read_deref(frames, arg.reg);
                    bound.extra.push((None, v));
                    continue;
                } else if pos_idx < callee.params.len() {
                    pos_idx += 1;
                    pos_idx - 1
                } else {
                    continue;
                };

                let val = if callee.params[p_idx].by_ref {
                    let Some(src_slot) = arg.ref_slot else {
                        error = Some(format!(
                            "{}(): Argument #{} (${}) could not be passed by reference",
                            String::from_utf8_lossy(&callee.name),
                            p_idx + 1,
                            String::from_utf8_lossy(&callee.params[p_idx].name)
                        ));
                        break;
                    };
                    let rid = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(rid);
                    Value::Ref(rid)
                } else {
                    self.read_deref(frames, arg.reg)
                };
                bound.params[p_idx] = Some(val);
            }
        }
        if let Some(msg) = error {
            self.release_bound_args(bound);
            return Err(self.reject_call(target.new_instance, b"Error", msg, &site));
        }

        let mut frame = self.build_frame(target, bound, caller_strict, &site)?;
        if callee.is_generator {
            let v = self.suspend_new_generator(frame);
            self.write_temp(frames, return_dst, v);
            return Ok(());
        }
        frame.return_dst = Some(return_dst);
        self.push_frame(frames, frame);
        Ok(())
    }

    fn release_bound_args(&mut self, bound: BoundArgs) {
        self.release_all(bound.params.into_iter().flatten());
        self.release_all(bound.extra.into_iter().map(|(_, v)| v));
    }

    /// Abandon a call before its frame exists.
    fn reject_call(
        &mut self,
        new_instance: Option<NewInstance>,
        class: &[u8],
        msg: String,
        site: &CallSite,
    ) -> ExceptionId {
        if let Some(inst) = new_instance {
            if !inst.is_clone {
                self.heap.suppress_destructor(inst.oid);
            }
            self.heap.release_object(inst.oid);
        }
        self.alloc_exc(class, msg, site.unit, site.line)
    }

    /// Wrap the frame of a generator function call into a not-yet-started generator object.
    fn suspend_new_generator(&mut self, mut frame: CallFrame) -> Value {
        let mut g = GeneratorObject::new(frame.func_ref, std::mem::take(&mut frame.regs));
        g.called_class = frame.called_class.take();
        g.declaring_class = frame.declaring_class.take();
        g.closure_statics = std::mem::take(&mut frame.closure_statics);
        Value::Generator(self.heap.alloc_generator(g))
    }

    /// Build a ready-to-run frame: bind `$this`, captures and type-checked arguments.
    fn build_frame(
        &mut self,
        target: Callee,
        bound: BoundArgs,
        strict: bool,
        site: &CallSite,
    ) -> Result<CallFrame, ExceptionId> {
        let unit = Arc::clone(&self.units[target.func_ref.unit.0]);
        let callee = &unit.functions[target.func_ref.func.0 as usize];
        let mut regs = vec![Value::Undefined; callee.register_count as usize];
        self.bind_frame_superglobals(target.func_ref, &mut regs, false);

        if let (Some(ts), Some(oid)) = (callee.this_slot, target.this_obj) {
            self.heap.retain_object(oid);
            regs[ts.0 as usize] = Value::Object(oid);
        }
        let mut closure_statics = Vec::new();
        if let Some(cid) = target.closure {
            let closure = self.heap.closure(cid);
            let captured = closure.captures.clone();
            closure_statics.clone_from(&closure.statics);
            for (spec_cap, val) in callee.captures.iter().zip(captured) {
                self.heap.retain_value(&val);
                regs[spec_cap.slot.0 as usize] = val;
            }
            for cell in &closure_statics {
                self.heap.retain_ref(*cell);
            }
        }

        let passed = bound.passed;
        let mut args = bound.params.into_iter();
        let mut extra = bound.extra;
        let mut failure: Option<(&[u8], String)> = None;
        for (p_idx, param) in callee.params.iter().enumerate() {
            let slot = param.slot.0 as usize;
            let arg = args.next().flatten();
            let mut check = |vm: &mut Self, raw: Value, position: usize| -> Option<Value> {
                let Some(hint) = &param.type_hint else {
                    return Some(raw);
                };
                let coerced = vm.coerce_typed(
                    &raw,
                    hint,
                    strict,
                    target.declaring_class.as_deref(),
                    target.called_class.as_deref(),
                );
                if let Some(v) = &coerced {
                    vm.heap.retain_value(v);
                } else {
                    let given = given_type_name(&raw, &vm.heap);
                    let label = if param.variadic {
                        String::new()
                    } else {
                        format!(" (${})", String::from_utf8_lossy(&param.name))
                    };
                    let mut msg = format!(
                        "{}(): Argument #{position}{label} must be of type {}, {given} given",
                        String::from_utf8_lossy(&callee.name),
                        vm.describe_type(
                            hint,
                            target.declaring_class.as_deref(),
                            target.called_class.as_deref(),
                        )
                    );
                    if site.from_user_code {
                        msg.push_str(&format!(", called in {}", vm.describe_site(site)));
                    }
                    failure.get_or_insert((b"TypeError", msg));
                }
                vm.heap.release_value(&raw);
                coerced
            };

            if param.variadic {
                let mut arr = PhpArray::new();
                for (i, (name, raw)) in std::mem::take(&mut extra).into_iter().enumerate() {
                    let Some(val) = check(self, raw, p_idx + i + 1) else {
                        continue;
                    };
                    match name {
                        Some(n) => {
                            arr.insert(ArrayKey::Bytes(n), val);
                        }
                        None => {
                            arr.push(val);
                        }
                    }
                }
                regs[slot] = Value::Array(self.heap.alloc_array(arr));
            } else if let Some(raw) = arg {
                if param.by_ref && matches!(raw, Value::Ref(_)) {
                    regs[slot] = raw;
                } else {
                    let raw = if let Value::Ref(_) = raw {
                        let inner = self.heap.clone_deref(&raw);
                        self.heap.release_value(&raw);
                        inner
                    } else {
                        raw
                    };
                    regs[slot] = check(self, raw, p_idx + 1).unwrap_or(Value::Undefined);
                }
            } else if let Some(def_c) = param.default_const {
                regs[slot] = self.const_value(target.func_ref.unit, def_c);
            } else {
                let is_required =
                    |p: &&crate::bytecode::ParamSpec| p.default_const.is_none() && !p.variadic;
                let required = callee.params.iter().filter(is_required).count();
                let bound_kind = if required == callee.params.len() {
                    "exactly"
                } else {
                    "at least"
                };
                let place = if site.from_user_code {
                    format!(" in {}", self.describe_site(site))
                } else {
                    String::new()
                };
                failure = Some((
                    b"ArgumentCountError",
                    format!(
                        "Too few arguments to function {}(), {passed} passed{place} and {bound_kind} {required} expected",
                        String::from_utf8_lossy(&callee.name)
                    ),
                ));
            }
            if failure.is_some() {
                break;
            }
        }

        if let Some((class, msg)) = failure {
            self.release_all(regs);
            self.release_all(args.flatten());
            self.release_all(extra.into_iter().map(|(_, v)| v));
            for cell in closure_statics {
                self.heap.release_ref(cell);
            }
            return Err(self.reject_call(target.new_instance, class, msg, site));
        }

        let mut frame = CallFrame::new(target.func_ref, regs);
        frame.called_class = target.called_class;
        frame.declaring_class = target.declaring_class;
        frame.ctor_return_obj = target.new_instance;
        frame.closure_statics = closure_statics;
        Ok(frame)
    }

    fn describe_site(&self, site: &CallSite) -> String {
        let path = self
            .units
            .get(site.unit.0)
            .and_then(|u| u.source_path.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        format!("{path} on line {}", site.line.unwrap_or(0))
    }

    /// `[$methodName, [$args...]]` for `__call()` / `__callStatic()`.
    fn pack_magic_call_args(
        &mut self,
        frames: &[CallFrame],
        method: Vec<u8>,
        spec: &CallSpec,
    ) -> Vec<Value> {
        let mut packed = PhpArray::new();
        for a in &spec.args {
            packed.push(self.read_deref(frames, a.reg));
        }
        vec![
            Value::Bytes(method),
            Value::Array(self.heap.alloc_array(packed)),
        ]
    }

    /// Unwind to the innermost handler for `exc_id` above `stop_depth`, consuming the exception.
    ///
    /// Without a handler this is a fatal error at the outermost level, or an `Err` with
    /// `pending_throw` set when native code has to be unwound first.
    fn throw_exception(
        &mut self,
        frames: &mut Vec<CallFrame>,
        exc_id: ExceptionId,
        throw_pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        self.throw_value(frames, Value::Exception(exc_id), throw_pc, stop_depth)
    }

    fn throw_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        thrown: Value,
        throw_pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        let thrown_class = match &thrown {
            Value::Exception(eid) => self.heap.exception(*eid).class_name.clone(),
            Value::Object(oid) => self.heap.object(*oid).class_name.clone(),
            _ => b"Throwable".to_vec(),
        };
        let mut pc = throw_pc as u32;

        while frames.len() > stop_depth {
            let func_ref = frames.last().unwrap().func_ref;
            let unit = Arc::clone(&self.units[func_ref.unit.0]);
            for region in &unit.functions[func_ref.func.0 as usize].exception_regions {
                let handler = region
                    .catches
                    .iter()
                    .filter(|_| pc >= region.try_start && pc < region.try_end)
                    .find(|c| {
                        self.class_is_instance_of(&thrown_class, &c.class_name)
                            || exception_matches_catch(&thrown_class, &c.class_name)
                    });
                if let Some(catch) = handler {
                    self.unwind_frame(frames, region.foreach_depth, region.finally_depth);
                    match catch.var_slot {
                        Some(slot) => {
                            self.assign_var_slot(frames, slot, thrown);
                        }
                        None => self.heap.release_value(&thrown),
                    }
                    frames.last_mut().unwrap().pc = catch.target as usize;
                    return Ok(());
                }
                if let Some(entry) = region.finally_guarding(pc) {
                    self.unwind_frame(frames, region.foreach_depth, region.finally_depth);
                    let frame = frames.last_mut().unwrap();
                    frame.finally_stack.push(PendingAction::Throw(thrown));
                    frame.pc = entry as usize;
                    return Ok(());
                }
            }

            let popped = self.pop_frame(frames).expect("active frame");
            self.release_frame(popped);
            if let Some(caller) = frames.last() {
                pc = caller.cur_pc as u32;
            }
        }

        if stop_depth > 0 {
            return Err(self.raise_value(thrown));
        }
        let diag = self.uncaught_diagnostic_value(&thrown);
        if self
            .exception_handlers
            .last()
            .is_some_and(|h| !matches!(h, Value::Null))
        {
            self.uncaught = Some(thrown);
        } else {
            self.heap.release_value(&thrown);
        }
        Err(diag)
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
        if spec.args.iter().any(|a| a.unpack) {
            let site = CallSite {
                unit: unit_id,
                line,
                from_user_code: true,
            };
            let unpacked = match self.unpack_call_args(frames, spec, unit_id, host, &site) {
                Ok(v) => v,
                Err(exc) => return Ok(BuiltinOutcome::Throw(exc)),
            };
            let values: Vec<Value> = unpacked.into_iter().map(|(_, v)| v).collect();
            return match self.invoke_builtin_with_values(frames, name, values, host) {
                Ok(v) => Ok(BuiltinOutcome::Value(v)),
                Err(diag) => Err(diag),
            };
        }
        match self.try_invoke_builtin(name, spec, frames, host, unit_id, line)? {
            BuiltinOutcome::Undefined => {
                let msg = format!(
                    "Call to undefined function {}()",
                    String::from_utf8_lossy(name)
                );
                let exc = self.alloc_exc(b"Error", msg, unit_id, line);
                Ok(BuiltinOutcome::Throw(exc))
            }
            outcome => Ok(outcome),
        }
    }

    /// Like `invoke_builtin`, but reports unknown names as `BuiltinOutcome::Undefined`.
    fn try_invoke_builtin(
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
            b"spl_autoload_register" => {
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.autoloaders.push(cb);
                }
                Ok(Value::Bool(true))
            }
            b"gc_collect_cycles" => {
                let collected = self.run_cycle_gc(frames, host, false)?;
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
                return Ok(BuiltinOutcome::Undefined);
            }
        }?;
        Ok(BuiltinOutcome::Value(val))
    }
}

/// Result of looking for an included file.
enum Loaded {
    Source(SourceFile),
    /// Nothing to run; the statement has this value.
    Value(Value),
}

/// Outcome of resolving a PHP callable value.
enum ResolvedCallable {
    User(Callee),
    /// `__call` / `__callStatic` standing in for the named method.
    Magic(Callee, Vec<u8>),
    Builtin(Vec<u8>),
}

pub(crate) fn unit_bytes(unit: &Program, cid: ConstId) -> &[u8] {
    match &unit.constants[cid.0 as usize] {
        Constant::Bytes(b) => b.as_slice(),
        _ => b"",
    }
}

fn visibility_name(vis: Visibility) -> &'static str {
    match vis {
        Visibility::Public => "public",
        Visibility::Protected => "protected",
        Visibility::Private => "private",
    }
}

/// Why a class-like of this kind cannot be instantiated, as spelled in engine messages.
fn uninstantiable_kind(kind: ClassKind) -> Option<&'static str> {
    match kind {
        ClassKind::Class | ClassKind::FinalClass => None,
        ClassKind::AbstractClass => Some("abstract class"),
        ClassKind::Interface => Some("interface"),
        ClassKind::Trait => Some("trait"),
        ClassKind::Enum => Some("enum"),
    }
}

/// Parents and interfaces (lowercase) of a class or interface implemented natively.
fn builtin_class_ancestors(class: &str) -> &'static [&'static str] {
    match class {
        "generator" => &["iterator", "traversable"],
        "iterator" | "iteratoraggregate" => &["traversable"],
        "outeriterator" | "seekableiterator" => &["iterator", "traversable"],
        "arrayobject" => &[
            "iteratoraggregate",
            "traversable",
            "arrayaccess",
            "countable",
        ],
        "splstack" | "splqueue" => &[
            "spldoublylinkedlist",
            "iterator",
            "traversable",
            "arrayaccess",
            "countable",
        ],
        "datetime" | "datetimeimmutable" => &["datetimeinterface"],
        "pdostatement" => &["iteratoraggregate", "traversable"],
        "reflectionclass" | "reflectionparameter" | "reflectionproperty" => {
            &["reflector", "stringable"]
        }
        "reflectionmethod" => &["reflectionfunctionabstract", "reflector", "stringable"],
        "reflectionnamedtype" => &["reflectiontype", "stringable"],
        "reflectionattribute" => &["reflector"],
        "domdocument" | "domelement" => &["domnode"],
        "backedenum" => &["unitenum"],
        _ => &[],
    }
}

fn is_builtin_class(name: &[u8]) -> bool {
    let key = normalize_class_name(name);
    !builtin_class_ancestors(&key).is_empty()
        || is_builtin_exception_class(name)
        || matches!(
            key.as_str(),
            "pdo"
                | "stdclass"
                | "closure"
                | "weakreference"
                | "datetimeinterface"
                | "datetimezone"
                | "dateinterval"
                | "throwable"
        )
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
