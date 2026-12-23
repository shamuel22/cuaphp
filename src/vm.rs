use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

mod access;
mod calls;
mod reflect;
pub mod startup;
pub(crate) mod throwables;

pub use crate::budget::ExecutionBudget;
use crate::budget::{CHECK_INTERVAL, LimitKind, Meter};
use crate::bytecode::{
    CallSpec, ClassKind, ConstId, Constant, FetchMode, FuncId, FuncRef, FunctionChunk, IncludeKind,
    Instruction, NameRef, Program, Reg, TypeHint, UnitId, Visibility, verify_program,
};
use crate::capability::Capabilities;
use crate::codecache::{CodeCache, FileId};
use crate::heap::{
    ArrayId, ArrayKey, ClassConstant, ClassDef, ClassId, ClosureId, ClosureObject, FinalizeEvent,
    ForeachTarget, GeneratorId, GeneratorObject, GeneratorStatus, Heap, NativeCallable,
    NativeHandle, ObjectId, ObjectInstance, PendingAction, PhpArray, PropLayout, RefId,
    RuntimeAttribute, RuntimeMethodDef, RuntimePropDef, normalize_class_name,
};
use crate::host::{Diagnostic, DiagnosticKind, Host};
use crate::http::HttpContext;
use crate::ini::{DisplayErrors, IniSettings};
use crate::pdo::PdoRegistry;
use crate::source::SourceFile;
use crate::stdlib::BuiltinOutcome;
use crate::syntax::ast::TraitRule;
use crate::tables::NameMap;
use crate::value::{
    PhpStr, TypeEnv, Value, ValueError, check_or_coerce_type, given_type_name, type_hint_display,
};

use access::{ElemPath, Loc};
use calls::At;

/// Observable outcome of executing a verified bytecode `Program`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub steps_executed: u64,
}

/// Destructors that may run in a row beyond the number of live objects.
const ENDLESS_DESTRUCTORS: usize = 100_000;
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

/// Variables of a scope that its code has no register for.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cells {
    by_name: HashMap<Vec<u8>, (u64, RefId)>,
    created: u64,
}

impl Cells {
    fn get(&self, name: &[u8]) -> Option<RefId> {
        self.by_name.get(name).map(|(_, r)| *r)
    }

    /// Bind a variable, which keeps its place if it exists. Returns its previous cell.
    fn insert(&mut self, name: &[u8], cell: RefId) -> Option<RefId> {
        if let Some((_, old)) = self.by_name.get_mut(name) {
            return Some(std::mem::replace(old, cell));
        }
        self.created += 1;
        self.by_name.insert(name.to_vec(), (self.created, cell));
        None
    }

    fn remove(&mut self, name: &[u8]) -> Option<RefId> {
        self.by_name.remove(name).map(|(_, r)| r)
    }

    /// Every variable in order of creation.
    fn ordered(&self) -> Vec<(&[u8], RefId)> {
        let mut all: Vec<_> = self.by_name.iter().collect();
        all.sort_unstable_by_key(|(_, (at, _))| *at);
        all.into_iter()
            .map(|(n, (_, r))| (n.as_slice(), *r))
            .collect()
    }
}

pub(crate) const PROP_IC_BITS: u32 = 9;
pub(crate) const PROP_IC_LEN: usize = 1 << PROP_IC_BITS;
pub(crate) const METHOD_IC_BITS: u32 = 9;
pub(crate) const METHOD_IC_LEN: usize = 1 << METHOD_IC_BITS;
pub(crate) const CALL_IC_BITS: u32 = 9;
pub(crate) const CALL_IC_LEN: usize = 1 << CALL_IC_BITS;
pub(crate) const SMALL_IC_BITS: u32 = 8;
pub(crate) const SMALL_IC_LEN: usize = 1 << SMALL_IC_BITS;

const IMPLICIT_STRINGABLE: u8 = 1;
const IMPLICIT_UNIT_ENUM: u8 = 2;
const IMPLICIT_BACKED_ENUM: u8 = 4;

#[inline]
pub(crate) fn ic_site(unit: UnitId, func: FuncId, pc: usize) -> Option<u64> {
    if unit.0 >= (1 << 20) || func.0 >= (1 << 20) || pc >= (1 << 24) {
        return None;
    }
    Some(((unit.0 as u64) << 44) | ((func.0 as u64) << 24) | (pc as u64))
}

#[inline]
pub(crate) fn ic_index(site: u64, bits: u32) -> usize {
    ((site ^ (site >> 16)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - bits)) as usize
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropWriteKind {
    Untyped,
    Int,
    Float,
    Bool,
    String,
    Slow,
}

#[derive(Clone, Copy)]
pub(crate) struct PropIcEntry {
    pub(crate) site: u64,
    pub(crate) class_id: ClassId,
    pub(crate) scope_id: ClassId,
    pub(crate) slot: u32,
    pub(crate) write_kind: PropWriteKind,
}

impl PropIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        class_id: ClassId::NONE,
        scope_id: ClassId::NONE,
        slot: 0,
        write_kind: PropWriteKind::Slow,
    };
}

#[derive(Clone)]
pub(crate) struct MethodIcEntry {
    pub(crate) site: u64,
    pub(crate) class_id: ClassId,
    pub(crate) scope_id: ClassId,
    pub(crate) method: Option<Rc<RuntimeMethodDef>>,
}

impl MethodIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        class_id: ClassId::NONE,
        scope_id: ClassId::NONE,
        method: None,
    };
}

#[derive(Clone)]
pub(crate) struct StaticIcEntry {
    pub(crate) site: u64,
    pub(crate) scope_id: ClassId,
    pub(crate) class_name: Option<PhpStr>,
    pub(crate) is_relative: bool,
    pub(crate) method: Option<Rc<RuntimeMethodDef>>,
}

impl StaticIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        scope_id: ClassId::NONE,
        class_name: None,
        is_relative: false,
        method: None,
    };
}

const MAX_FREE_REG_VECS: usize = 32;
const MAX_POOLED_REGS: usize = 256;

#[derive(Clone, Copy)]
pub(crate) enum CallIcTarget {
    Empty,
    User(FuncRef),
    Native(&'static crate::native::Native),
}

#[derive(Clone, Copy)]
pub(crate) struct CallIcEntry {
    pub(crate) site: u64,
    pub(crate) epoch: u32,
    pub(crate) check_epoch: bool,
    pub(crate) target: CallIcTarget,
}

impl CallIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        epoch: 0,
        check_epoch: false,
        target: CallIcTarget::Empty,
    };
}

#[derive(Clone)]
pub(crate) struct NewIcEntry {
    pub(crate) site: u64,
    pub(crate) scope_id: ClassId,
    pub(crate) cdef: Option<Rc<ClassDef>>,
    pub(crate) ctor: Option<Rc<RuntimeMethodDef>>,
}

impl NewIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        scope_id: ClassId::NONE,
        cdef: None,
        ctor: None,
    };
}

#[derive(Clone, Copy)]
pub(crate) struct InstOfIcEntry {
    pub(crate) site: u64,
    pub(crate) target_id: ClassId,
}

impl InstOfIcEntry {
    pub(crate) const EMPTY: Self = Self {
        site: u64::MAX,
        target_id: ClassId::NONE,
    };
}

/// Cold, rarely-used per-frame fields boxed out of [`CallFrame`] so common function and method
/// calls keep frames compact and avoid initializing empty containers.
#[derive(Debug, Default)]
pub(crate) struct FrameCold {
    /// When running a generator step, points to the active `GeneratorId`.
    pub(crate) active_generator: Option<GeneratorId>,
    pub(crate) foreach_stack: Vec<ForeachTarget>,
    pub(crate) finally_stack: Vec<PendingAction>,
    /// `static $var` cells when the callee is a closure object (each closure has its own).
    pub(crate) closure_statics: Vec<RefId>,
    /// Shared variable cells created dynamically by `global` or `include`/`require` in this scope.
    pub(crate) extra_vars: Cells,
    /// Arguments beyond the declared parameters, for `func_get_args()`. Owned.
    pub(crate) extra_args: Vec<Value>,
    /// The built-in a scratch frame is for.
    pub(crate) native_name: Option<Vec<u8>>,
}

#[derive(Debug)]
pub(crate) struct CallFrame {
    pub(crate) func_ref: FuncRef,
    pub(crate) regs: Vec<Value>,
    pub(crate) pc: usize,
    /// Address of the instruction being executed (the call site while a callee is running).
    cur_pc: usize,
    pub(crate) return_dst: Option<Reg>,
    /// Class scope of the currently executing method (for visibility, `self`, `parent`, `static`).
    pub(crate) called_class: Option<PhpStr>,
    pub(crate) declaring_class: Option<PhpStr>,
    pub(crate) declaring_class_id: ClassId,
    /// When returning from a constructor, return the newly created object handle.
    pub(crate) ctor_return_obj: Option<NewInstance>,
    /// Number of arguments passed.
    pub(crate) passed: usize,
    /// `Vm::suppress_depth` at frame entry, restored on every exit and exception landing.
    suppress_base: u32,
    /// When true, store frame return value in `Vm::nested_return` instead of a caller register.
    pub(crate) capture_nested_return: bool,
    /// When returning from an `include`/`require`, default return value is `int(1)`.
    pub(crate) is_include: bool,
    /// Runs in the variable scope of the frame below (`include`, `eval`).
    shares_scope: bool,
    /// Holds the arguments of a built-in called from native code, in its first registers.
    pub(crate) is_scratch: bool,
    pub(crate) cold: Option<Box<FrameCold>>,
}

impl CallFrame {
    #[inline]
    fn new(func_ref: FuncRef, regs: Vec<Value>) -> Self {
        Self {
            func_ref,
            regs,
            pc: 0,
            cur_pc: 0,
            return_dst: None,
            called_class: None,
            declaring_class: None,
            declaring_class_id: ClassId::NONE,
            ctor_return_obj: None,
            passed: 0,
            suppress_base: 0,
            capture_nested_return: false,
            is_include: false,
            shares_scope: false,
            is_scratch: false,
            cold: None,
        }
    }

    #[inline]
    pub(crate) fn cold_mut(&mut self) -> &mut FrameCold {
        self.cold
            .get_or_insert_with(|| Box::new(FrameCold::default()))
    }

    #[inline]
    pub(crate) fn extra_vars(&self) -> Option<&Cells> {
        self.cold.as_deref().map(|c| &c.extra_vars)
    }

    #[inline]
    pub(crate) fn extra_args(&self) -> &[Value] {
        self.cold.as_deref().map_or(&[], |c| &c.extra_args)
    }

    #[inline]
    pub(crate) fn closure_statics(&self) -> &[RefId] {
        self.cold.as_deref().map_or(&[], |c| &c.closure_statics)
    }

    #[inline]
    pub(crate) fn foreach_stack(&self) -> &[ForeachTarget] {
        self.cold.as_deref().map_or(&[], |c| &c.foreach_stack)
    }

    #[inline]
    pub(crate) fn finally_stack(&self) -> &[PendingAction] {
        self.cold.as_deref().map_or(&[], |c| &c.finally_stack)
    }

    #[inline]
    pub(crate) fn active_generator(&self) -> Option<GeneratorId> {
        self.cold.as_deref().and_then(|c| c.active_generator)
    }

    #[inline]
    pub(crate) fn native_name(&self) -> Option<&[u8]> {
        self.cold.as_deref().and_then(|c| c.native_name.as_deref())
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
    called_class: Option<PhpStr>,
    declaring_class: Option<PhpStr>,
    declaring_class_id: ClassId,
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
            declaring_class_id: ClassId::NONE,
            new_instance: None,
        }
    }

    fn method(m: &RuntimeMethodDef, this_obj: Option<ObjectId>, called_class: PhpStr) -> Self {
        Self {
            this_obj,
            called_class: Some(called_class),
            declaring_class: Some(m.owner_class.clone()),
            declaring_class_id: m.owner_class_id,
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
    /// Neither declared nor collected.
    surplus: Vec<Value>,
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
    pub(crate) fn_table: NameMap<Vec<u8>, FuncRef>,
    /// Incremented whenever a new user function is declared; guards namespaced-fallback call ICs.
    pub(crate) fn_table_epoch: u32,
    pub(crate) classes: NameMap<String, Rc<ClassDef>>,
    pub(crate) classes_by_id: Vec<Rc<ClassDef>>,
    pub(crate) autoloaders: Vec<Value>,
    pub(crate) constants: NameMap<Vec<u8>, Value>,
    pub(crate) superglobals: HashMap<Vec<u8>, RefId>,
    pub(crate) cli_args: Vec<String>,
    pub(crate) streams: HashMap<i64, crate::ext_fs::Stream>,
    pub(crate) next_stream_id: i64,
    pub(crate) last_json_error: i64,
    pub(crate) mb: crate::ext_mbstring::Settings,
    pub(crate) date_problems: Option<crate::date::Problems>,
    pub(crate) raw_request_body: Vec<u8>,
    pub(crate) pdo: PdoRegistry,
    pub(crate) http: HttpContext,
    pub(crate) ob_stack: Vec<crate::ext_output::OutputBuffer>,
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
    pub(crate) native_roots: Vec<Value>,
    /// `static $var` cells of plain functions and methods: `(function, declaring class, index)`.
    fn_statics: HashMap<(FuncRef, Option<PhpStr>, u32), RefId>,
    /// Array constants materialized once per constant-pool entry (shared copy-on-write).
    const_arrays: NameMap<(usize, u32), ArrayId>,
    /// String literals materialized once per `(unit_id, const_id)` as shared `PhpStr`.
    const_strings: Vec<Vec<Option<PhpStr>>>,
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
    /// Accesses for which `__get()` and the like are running.
    /// Units of the prelude files in use.
    prelude_units: [Option<UnitId>; crate::prelude::COUNT],
    native_calls: Vec<throwables::NativeCall>,
    /// Trace entry of a call that failed to start, for the exception that reports it.
    rejected_call: Option<(ObjectId, throwables::TraceEntry)>,
    magic_guards: HashSet<(ObjectId, access::Magic, Vec<u8>)>,
    /// Constants whose value is being computed.
    evaluating: HashSet<RefId>,
    /// Object `clone($obj, [...])` is setting properties of.
    cloning: Option<ObjectId>,
    /// Class declarations that have been executed.
    declared_classes: HashSet<(UnitId, u32)>,
    pub(crate) last_error: Option<PhpError>,
    pub(crate) locale: Vec<u8>,
    pub(crate) random: crate::ext_math::Random,
    /// String `strtok()` is cutting up, and how far it is.
    pub(crate) strtok: Option<(Vec<u8>, usize)>,
    pub(crate) last_uniqid: u64,
    code_cache: Option<Arc<CodeCache>>,
    /// Declarations made before the script started, and the unit of the first of their files.
    preloaded: Option<(Arc<startup::Preloaded>, usize)>,
    /// Set while running a file whose result is to be kept for later scripts.
    trial: Option<Box<startup::Trial>>,
    main_depth: Option<usize>,
    /// The script ended with an exception nobody caught, which is no reason to skip destructors.
    threw: bool,
    /// Stack trace to print below a fatal error.
    fatal_trace: Option<Vec<u8>>,
    /// Per-VM inline caches (lazily allocated, strictly bounded, never shared across requests).
    pub(crate) prop_ic: Vec<PropIcEntry>,
    pub(crate) method_ic: Vec<MethodIcEntry>,
    pub(crate) static_ic: Vec<StaticIcEntry>,
    pub(crate) call_ic: Vec<CallIcEntry>,
    pub(crate) new_ic: Vec<NewIcEntry>,
    pub(crate) instof_ic: Vec<InstOfIcEntry>,
    /// Bounded pool of reusable register / native-argument `Vec<Value>` buffers.
    pub(crate) free_reg_vecs: Vec<Vec<Value>>,
    /// Per-request cache of canonicalized include parent directories (cleared on FS mutations).
    resolved_dirs: HashMap<PathBuf, PathBuf>,
}

/// Both operands of the running instruction, if they are plain integers.
#[inline]
fn int_operands(frames: &[CallFrame], lhs: Reg, rhs: Reg) -> Option<(i64, i64)> {
    let regs = &frames.last()?.regs;
    match (&regs[lhs.0 as usize], &regs[rhs.0 as usize]) {
        (Value::Int(a), Value::Int(b)) => Some((*a, *b)),
        _ => None,
    }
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

        let mut constants = NameMap::default();
        constants.insert(b"PHP_SAPI".to_vec(), Value::bytes(&b"cli"[..]));
        Self {
            budget,
            heap,
            units: Vec::new(),
            fn_table: NameMap::default(),
            fn_table_epoch: 0,
            classes: NameMap::default(),
            classes_by_id: Vec::new(),
            autoloaders: Vec::new(),
            constants,
            superglobals,
            cli_args: Vec::new(),
            streams: HashMap::new(),
            next_stream_id: 1,
            last_json_error: 0,
            mb: crate::ext_mbstring::Settings::default(),
            date_problems: None,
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
            prelude_units: [None; crate::prelude::COUNT],
            native_calls: Vec::new(),
            rejected_call: None,
            native_roots: Vec::new(),
            fn_statics: HashMap::new(),
            const_arrays: NameMap::default(),
            const_strings: Vec::new(),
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
            magic_guards: HashSet::new(),
            evaluating: HashSet::new(),
            cloning: None,
            declared_classes: HashSet::new(),
            last_error: None,
            locale: b"C".to_vec(),
            random: Default::default(),
            strtok: None,
            last_uniqid: 0,
            code_cache: None,
            preloaded: None,
            trial: None,
            fatal_trace: None,
            threw: false,
            main_depth: None,
            prop_ic: Vec::new(),
            method_ic: Vec::new(),
            static_ic: Vec::new(),
            call_ic: Vec::new(),
            new_ic: Vec::new(),
            instof_ic: Vec::new(),
            free_reg_vecs: Vec::new(),
            resolved_dirs: HashMap::new(),
        }
    }

    /// Apply INI configuration; its limits replace those of the budget.
    pub fn set_ini(&mut self, ini: IniSettings) {
        self.budget.memory_limit = ini.memory_limit();
        self.budget.cpu_time = ini.max_execution_time();
        if let Some(tz) = ini
            .get("date.timezone")
            .filter(|tz| crate::date::is_identifier(tz))
        {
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

    /// Account for work of a built-in function, in bytes handled or [`crate::budget::ELEMENT`] per
    /// element, and check the memory and time limits now and then. For loops whose length the
    /// script decides.
    #[inline]
    pub(crate) fn spend(&mut self, frames: &[CallFrame], units: usize) -> Result<(), Diagnostic> {
        if !self.meter.spend(units) {
            return Ok(());
        }
        self.reserve_memory(frames, 4096)?;
        self.after_wait(frames)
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
        // Otherwise a script could start its time again and again.
        let total = self
            .caps
            .is_restricted()
            .then(|| self.ini.configured_execution_time())
            .flatten();
        self.meter.restart_cpu_limit(self.budget.cpu_time, total);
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
        let mut text = diag.format_cli();
        if text.starts_with(b"Fatal error: ")
            && !diag.message.starts_with("Uncaught ")
            && self.ini.get("fatal_error_backtraces") == Some("1")
        {
            text.extend_from_slice(b"Stack trace:\n");
            let trace = self.fatal_trace.take();
            text.extend(trace.unwrap_or_else(|| b"#0 {main}".to_vec()));
            text.push(b'\n');
        }
        match self.ini.display_errors() {
            DisplayErrors::Stderr => {
                let _ = host.write_stderr(&text);
            }
            DisplayErrors::Stdout => {
                text.insert(0, b'\n');
                let _ = self.write_output(&text, host);
            }
            DisplayErrors::Off => host.log(&text),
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
                Value::bytes(error.message.clone().into_bytes()),
                Value::bytes(file.into_bytes()),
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
            buf.data.extend_from_slice(bytes);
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
    /// Compiled form of a file. The outer error is about reading it.
    pub(crate) fn load_code(
        &self,
        path: &Path,
    ) -> std::io::Result<Result<Arc<Program>, Diagnostic>> {
        let source = |bytes| SourceFile::new(path.to_path_buf(), bytes);
        let Some(cache) = &self.code_cache else {
            return Ok(crate::compile_verified(&source(self.read_file(path)?)));
        };
        let file = self.caps.open_read(path)?;
        let id = FileId::of(&file.metadata()?);
        if let Some(program) = cache.unchanged(path, id) {
            return Ok(Ok(program));
        }
        let settled = id.settled();
        let bytes = self.read_open_file(&file)?;
        // Written to while it was being read: what was read is run, but not trusted again.
        let stable = settled && FileId::of(&file.metadata()?) == id;
        Ok(cache.program(&source(bytes), stable.then_some(id)))
    }

    pub(crate) fn read_file(&self, path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
        self.read_open_file(&self.caps.open_read(path.as_ref())?)
    }

    fn read_open_file(&self, file: &fs::File) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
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
            argv_arr.push(Value::bytes(a.as_bytes()));
        }
        let argv_id = self.heap.alloc_array(argv_arr);
        // PHP's default `variables_order` exposes the environment in both arrays.
        let mut env = PhpArray::new();
        let mut server = PhpArray::new();
        for (k, v) in std::env::vars_os() {
            let k = k.to_string_lossy();
            if self.caps.may_read_env(&k) {
                let key = ArrayKey::from_value(&Value::bytes(k.as_bytes()));
                let v = Value::bytes(v.to_string_lossy().as_bytes());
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
            let v = Value::bytes(v.as_bytes());
            server.insert(ArrayKey::bytes(name.as_bytes()), v);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        for (name, v) in [
            ("DOCUMENT_ROOT", Value::bytes(&b""[..])),
            ("REQUEST_TIME", Value::Int(now.as_secs() as i64)),
            ("REQUEST_TIME_FLOAT", Value::Float(now.as_secs_f64())),
        ] {
            server.insert(ArrayKey::bytes(name.as_bytes()), v);
        }
        self.set_superglobal_array(b"_ENV", env);
        self.set_superglobal_array(b"_SERVER", server);
        if let Some(&srv_rid) = self.superglobals.get(b"_SERVER".as_slice())
            && let Value::Array(srv_id) = self.heap.ref_val(srv_rid).clone()
        {
            if let Some(old) = self
                .heap
                .array_mut(srv_id)
                .insert(ArrayKey::bytes(b"argv".to_vec()), Value::Array(argv_id))
            {
                self.heap.release_value(&old);
            }
            if let Some(old) = self.heap.array_mut(srv_id).insert(
                ArrayKey::bytes(b"argc".to_vec()),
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
            .insert(b"PHP_SAPI".to_vec(), Value::bytes(sapi.as_bytes()));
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
        let chunk = &self.units[func_ref.unit.0].functions[func_ref.func.0 as usize];
        let has_argv = include_cli_argv
            && !self.cli_args.is_empty()
            && (chunk.argv_slot.is_some() || chunk.argc_slot.is_some());
        if chunk.superglobal_slots.is_empty() && !has_argv {
            return;
        }
        let unit = Arc::clone(&self.units[func_ref.unit.0]);
        let chunk = &unit.functions[func_ref.func.0 as usize];
        for (vname, slot) in &chunk.superglobal_slots {
            if let Some(&rid) = self.superglobals.get(vname) {
                self.note_request_data();
                self.heap.retain_ref(rid);
                let old = std::mem::replace(&mut regs[slot.0 as usize], Value::Ref(rid));
                self.heap.release_value(&old);
            }
        }
        if has_argv {
            if let Some(slot) = chunk.argv_slot {
                let mut arr = PhpArray::new();
                for a in &self.cli_args {
                    arr.push(Value::bytes(a.as_bytes()));
                }
                let aid = self.heap.alloc_array(arr);
                let old = std::mem::replace(&mut regs[slot.0 as usize], Value::Array(aid));
                self.heap.release_value(&old);
            }
            if let Some(slot) = chunk.argc_slot {
                let old = std::mem::replace(
                    &mut regs[slot.0 as usize],
                    Value::Int(self.cli_args.len() as i64),
                );
                self.heap.release_value(&old);
            }
        }
    }

    /// Add a verified program to the units.
    fn load_unit(&mut self, program: Arc<Program>) -> Result<UnitId, Diagnostic> {
        let unit = UnitId(self.units.len());
        if let Some(p) = &program.source_path
            && !p.to_string_lossy().ends_with("eval()'d code")
            && self.included_files.insert(p.clone())
        {
            self.included_order.push(p.clone());
        }
        self.units.push(program);
        self.const_strings.push(Vec::new());
        for func in self.units[unit.0].hoisted_functions.clone() {
            self.declare_function(FuncRef { unit, func })?;
        }
        Ok(unit)
    }

    /// Report what the compiler found questionable in a file.
    fn report_deprecations(&mut self, unit: UnitId, host: &mut dyn Host) {
        let program = Arc::clone(&self.units[unit.0]);
        if program.source_path.is_none() {
            return;
        }
        for (line, message) in &program.deprecations {
            let error = PhpError {
                level: E_DEPRECATED,
                message: String::from_utf8_lossy(message).into_owned(),
                file: program.source_path.clone(),
                line: *line,
            };
            self.report_error(host, error);
        }
    }

    fn declare_function(&mut self, func: FuncRef) -> Result<(), Diagnostic> {
        let chunk = self.chunk(func);
        let lower = chunk.name.to_ascii_lowercase();
        if let Some(known) = self.preloaded_function(&lower)
            && known.func == func.func
            && self.same_file(known.unit, func.unit)
        {
            return Ok(());
        }
        let path = self.units[func.unit.0].source_path.clone();
        let earlier = if crate::stdlib::is_builtin_function(&lower) {
            Some(String::new())
        } else {
            self.fn_table.get(&lower).map(|&f| {
                format!(
                    " (previously declared in {}:{})",
                    self.units[f.unit.0]
                        .source_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    self.chunk(f).line
                )
            })
        };
        if let Some(earlier) = earlier {
            let name = String::from_utf8_lossy(&chunk.name);
            let msg = format!("Cannot redeclare function {name}(){earlier}");
            return Err(Diagnostic::runtime_error(msg, path, Some(chunk.line)));
        }
        self.fn_table.insert(lower, func);
        self.fn_table_epoch = self.fn_table_epoch.wrapping_add(1);
        Ok(())
    }

    /// Declare the top-level classes of a unit whose dependencies are known already, so that
    /// code above the declaration can use them.
    fn hoist_classes(
        &mut self,
        frames: &mut Vec<CallFrame>,
        unit_id: UnitId,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        let unit = Arc::clone(&self.units[unit_id.0]);
        for &idx in &unit.hoisted_classes {
            let bp = &unit.classes[idx as usize];
            let mut needs = bp.parent.iter().chain(&bp.interfaces).chain(&bp.traits);
            let ready = needs.all(|n| {
                let key = normalize_class_name(n);
                self.classes.contains_key(&key)
                    || self.preloaded_class(&key).is_some()
                    || is_builtin_class(n)
            });
            if ready && !self.classes.contains_key(&normalize_class_name(&bp.name)) {
                let line = bp
                    .methods
                    .first()
                    .map(|m| unit.functions[m.func_id.0 as usize].line);
                self.register_class(frames, unit_id, idx, host, line)?;
            }
        }
        Ok(())
    }

    pub(crate) fn chunk(&self, fref: FuncRef) -> &FunctionChunk {
        &self.units[fref.unit.0].functions[fref.func.0 as usize]
    }

    pub fn execute(
        &mut self,
        program: &Program,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        verify_program(program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;
        self.execute_verified(Arc::new(program.clone()), host)
    }

    fn execute_verified(
        &mut self,
        program: Arc<Program>,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        self.meter = Meter::start(&self.budget);
        let entry_unit = match self.load_unit(program) {
            Ok(unit) => unit,
            Err(diag) => return self.shutdown(&mut Vec::new(), Err(diag), host),
        };
        self.report_deprecations(entry_unit, host);
        self.load_preloaded_units();
        let entry_ref = FuncRef {
            unit: entry_unit,
            func: FuncId(0),
        };
        let mut main_regs = vec![Value::Undefined; self.chunk(entry_ref).register_count as usize];
        self.bind_frame_superglobals(entry_ref, &mut main_regs, true);
        let mut frames = vec![CallFrame::new(entry_ref, main_regs)];

        let result = match self.hoist_classes(&mut frames, entry_unit, host) {
            Ok(()) => self.run_main(&mut frames, 0, host),
            Err(diag) => Err(diag),
        };
        self.shutdown(&mut frames, result, host)
    }

    /// Run the script, or its bootstrap file, down to `stop_depth`.
    fn run_main(
        &mut self,
        frames: &mut Vec<CallFrame>,
        stop_depth: usize,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        self.main_depth = Some(stop_depth);
        let outcome = self.run_until_depth(frames, stop_depth, host);
        self.main_depth = None;
        outcome
    }

    /// Run shutdown functions and destructors, then release every root the VM owns.
    fn shutdown(
        &mut self,
        frames: &mut Vec<CallFrame>,
        mut result: Result<ExecOutcome, Diagnostic>,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        if result.is_err() && !self.threw {
            self.destructors_disabled = true;
        }
        // `exit()` ends the script, not the shutdown sequence.
        self.exiting = None;
        // Objects of the functions an exception has left go before it is reported.
        let outcome = self.process_finalizers(frames, host);
        self.note_shutdown_outcome(&mut result, outcome, host);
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
        // Before the objects of the script go, as the session may hold some.
        if self.http.session.active {
            let close = Value::bytes(&b"session_write_close"[..]);
            let outcome = self
                .invoke_callable_returning_value(frames, close, Vec::new(), host)
                .map(|v| self.heap.release_value(&v));
            self.note_shutdown_outcome(&mut result, outcome, host);
        }
        // Flush any remaining active output buffers to host.
        while !self.ob_stack.is_empty() {
            let outcome = self.empty_buffer(frames, host, true, true);
            self.note_shutdown_outcome(&mut result, outcome, host);
        }
        self.error_handler_masks.clear();
        let handlers = std::mem::take(&mut self.error_handlers);
        for h in handlers
            .into_iter()
            .chain(std::mem::take(&mut self.exception_handlers))
        {
            self.heap.release_value(&h);
        }

        self.destroy_globals(frames, &mut result, host);
        while let Some(frame) = self.pop_frame(frames) {
            self.release_frame(frame);
            let outcome = self.process_finalizers(frames, host);
            self.note_shutdown_outcome(&mut result, outcome, host);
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
        let mut released_props: HashSet<*const RuntimePropDef> = HashSet::new();
        for (_, cdef) in std::mem::take(&mut self.classes) {
            // `class_alias()` registers the same definition under several names.
            if released.contains(&Rc::as_ptr(&cdef)) {
                continue;
            }
            released.push(Rc::as_ptr(&cdef));
            for cell in cdef.static_props.values() {
                self.heap.release_ref(*cell);
            }
            for c in cdef.constants.values() {
                self.heap.release_value(&c.value);
            }
            for p in &cdef.properties {
                if released_props.insert(Rc::as_ptr(p)) {
                    self.heap.release_value(&p.default_value);
                }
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
        self.const_strings.clear();
        let _ = self.process_finalizers(frames, host);
        let _ = self.run_cycle_gc(frames, host, true);
        let _ = self.process_finalizers(frames, host);
        for rid in self.pdo.clear_returning_refs() {
            self.heap.release_ref(rid);
        }
        result
    }

    /// Destroy objects in PHP's order: global variables that hold the only handle of an object,
    /// last variable first, and then everything that is left in order of creation.
    fn destroy_globals(
        &mut self,
        frames: &mut Vec<CallFrame>,
        result: &mut Result<ExecOutcome, Diagnostic>,
        host: &mut dyn Host,
    ) {
        if frames.is_empty() || self.destructors_disabled {
            return;
        }
        let slots: Vec<Reg> = self
            .chunk(frames[0].func_ref)
            .var_slots
            .iter()
            .map(|(_, r)| *r)
            .collect();
        let mut destroyed = true;
        while destroyed {
            destroyed = false;
            let shared: Vec<Vec<u8>> = frames[0]
                .extra_vars()
                .map(|ev| ev.ordered().iter().map(|(n, _)| n.to_vec()).collect())
                .unwrap_or_default();
            for i in (0..slots.len() + shared.len()).rev() {
                let var = match i.checked_sub(slots.len()) {
                    None => frames[0].regs[slots[i].0 as usize].clone(),
                    Some(at) => match frames[0].extra_vars().and_then(|ev| ev.get(&shared[at])) {
                        Some(cell) => Value::Ref(cell),
                        None => continue,
                    },
                };
                let held = match &var {
                    Value::Ref(cell) if self.heap.ref_refcount(*cell) == 1 => {
                        self.heap.ref_val(*cell).clone()
                    }
                    v => v.clone(),
                };
                if !matches!(held, Value::Object(oid) if self.heap.object_refcount(oid) == 1) {
                    continue;
                }
                if let Value::Ref(cell) = var {
                    self.heap.set_ref_val(cell, Value::Null);
                } else {
                    frames[0].regs[slots[i].0 as usize] = Value::Undefined;
                    self.heap.release_value(&held);
                }
                destroyed = true;
                let outcome = self.process_finalizers(frames, host);
                self.note_shutdown_outcome(result, outcome, host);
            }
        }
        for oid in self.heap.objects_by_age() {
            if !self.heap.is_object_live(oid) || self.heap.object(oid).destroyed {
                continue;
            }
            self.heap.suppress_destructor(oid);
            self.heap.retain_object(oid);
            let outcome = self.run_destructor(frames, oid, host);
            self.heap.release_object(oid);
            self.note_shutdown_outcome(result, outcome, host);
        }
        let outcome = self.process_finalizers(frames, host);
        self.note_shutdown_outcome(result, outcome, host);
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
    pub(crate) fn raise(&mut self, exc_id: ObjectId) -> Diagnostic {
        self.raise_value(Value::Object(exc_id))
    }

    pub(crate) fn raise_value(&mut self, thrown: Value) -> Diagnostic {
        let diag = self.uncaught_diagnostic_value(&thrown);
        if let Some(old) = self.pending_throw.replace(thrown) {
            self.heap.release_value(&old);
        }
        diag
    }

    /// Uncatchable error at the current instruction.
    pub(crate) fn fatal_here(&self, frames: &[CallFrame], message: String) -> Diagnostic {
        let (unit, line) = self.current_site(frames);
        let path = self.units.get(unit.0).and_then(|u| u.source_path.clone());
        Diagnostic::runtime_error(message, path, line)
    }

    /// Report a comparison that ran out of time or of values nested too deeply to be finite.
    #[inline]
    pub(crate) fn finish_compare(&mut self, frames: &[CallFrame]) -> Result<(), Diagnostic> {
        if self.heap.take_compare_overflow() {
            self.after_wait(frames)?;
            let msg = "Nesting level too deep - recursive dependency?".to_string();
            return Err(self.raise_error(frames, b"Error", msg));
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
    pub(crate) fn current_site(&self, frames: &[CallFrame]) -> (UnitId, Option<u32>) {
        let user = frames
            .iter()
            .rev()
            .find(|f| !self.is_internal(f.func_ref.unit))
            .or(frames.last());
        user.map_or((UnitId(0), None), |f| {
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
        self.locate_throwable(frames, exc);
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
        if result.is_err() {
            self.note_fatal(frames);
        }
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
        if self.native_depth >= self.max_native_depth {
            self.release_frame(frame);
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum nesting depth of native callbacks ({}) exceeded",
                self.max_native_depth
            )));
        }
        if frames.len() >= self.budget.max_call_depth {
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

    /// Handle exit, pending destructors/finalizers, or pending error handlers outside the hot loop.
    #[cold]
    #[inline(never)]
    fn handle_attention(
        &mut self,
        frames: &mut Vec<CallFrame>,
        stop_depth: usize,
        host: &mut dyn Host,
    ) -> Result<Option<ExecOutcome>, Diagnostic> {
        if let Some(code) = self.exiting {
            // The global scope outlives `exit()`: shutdown functions run before its
            // objects are destroyed.
            while frames.len() > stop_depth.max(1) {
                let popped = self.pop_frame(frames).expect("active frame");
                self.release_frame(popped);
            }
            return Ok(Some(ExecOutcome {
                exit_code: code,
                steps_executed: self.steps,
            }));
        }
        if self.heap.has_pending_finalizers() {
            self.process_finalizers(frames, host)?;
            if self.exiting.is_some() {
                return Ok(None);
            }
        }
        if !self.pending_errors.is_empty() && !self.in_error_handler {
            self.deliver_errors(frames, host)?;
        }
        Ok(None)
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
            let needs_attention = self.exiting.is_some()
                | self.heap.has_pending_finalizers()
                | (!self.pending_errors.is_empty() & !self.in_error_handler);
            if needs_attention {
                if let Some(outcome) = self.handle_attention(frames, stop_depth, host)? {
                    return Ok(outcome);
                }
                continue;
            }
            if frames.len() <= stop_depth {
                return Ok(ExecOutcome {
                    exit_code: 0,
                    steps_executed: self.steps,
                });
            }

            let (func_ref, instr_pc, is_include) = {
                let f = frames.last().unwrap();
                (f.func_ref, f.pc, f.is_include)
            };
            let unit_id = func_ref.unit;
            if unit_id != cached_unit {
                unit = Arc::clone(&self.units[unit_id.0]);
                cached_unit = unit_id;
            }
            let chunk: &FunctionChunk = &unit.functions[func_ref.func.0 as usize];
            let Some(instr) = chunk.instructions.get(instr_pc) else {
                let default_ret = if is_include {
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
                f.pc = instr_pc + 1;
            }
            macro_rules! cur_line {
                () => {
                    chunk.line_map.get(instr_pc).copied()
                };
            }
            macro_rules! cur_at {
                () => {
                    At {
                        unit: &unit,
                        unit_id,
                        func_id: func_ref.func,
                        pc: instr_pc,
                        chunk,
                        line: chunk.line_map.get(instr_pc).copied(),
                    }
                };
            }

            #[allow(clippy::match_ref_pats)]
            match instr {
                &Instruction::LoadConst { dst, constant } => {
                    let val = self.const_value(unit_id, constant);
                    self.write_temp(frames, dst, val);
                }
                &Instruction::ReadConst {
                    dst,
                    name,
                    fallback,
                } => {
                    let name = unit_bytes(&unit, name);
                    let const_bytes = self
                        .constants
                        .get(name)
                        .or_else(|| fallback.and_then(|f| self.constants.get(unit_bytes(&unit, f))))
                        .map_or(0, |v| self.value_copy_bytes(v));
                    if const_bytes >= 4096 {
                        self.reserve_memory(frames, const_bytes)?;
                    }
                    let found = self
                        .constant(name)
                        .or_else(|| fallback.and_then(|f| self.constant(unit_bytes(&unit, f))));
                    let val = match found {
                        Some(v) => v,
                        None => match name.to_ascii_lowercase().as_slice() {
                            b"true" => Value::Bool(true),
                            b"false" => Value::Bool(false),
                            b"null" => Value::Null,
                            _ => {
                                let name = String::from_utf8_lossy(name);
                                let msg = format!("Undefined constant \"{name}\"");
                                return Err(self.error(frames, msg));
                            }
                        },
                    };
                    self.heap.retain_value(&val);
                    self.write_temp(frames, dst, val);
                }
                &Instruction::Move { dst, src } => {
                    let val = self.checked_read_deref(frames, src)?;
                    self.write_temp(frames, dst, val);
                }
                &Instruction::AssignVar { dst, slot, src } => {
                    let val = self.checked_read_deref(frames, src)?;
                    if let Err(diag) = self.reserve_copy(frames, &val) {
                        self.heap.release_value(&val);
                        return Err(diag);
                    }
                    self.heap.retain_value(&val);
                    self.assign_var_slot(frames, slot, val.clone());
                    self.write_temp(frames, dst, val);
                }
                &Instruction::StoreVar { slot, src } => {
                    let val = self.take_temp(frames, src);
                    self.assign_var_slot(frames, slot, val);
                }
                &Instruction::ConcatVar { slot, name, src } => {
                    let rhs = self.take_temp(frames, src);
                    let rhs = self.stringify_php(frames, rhs, host)?;
                    let regs = &mut frames.last_mut().unwrap().regs;
                    let cell = match regs[slot.0 as usize] {
                        Value::Ref(rid) => Some(rid),
                        _ => None,
                    };
                    let old = match cell {
                        Some(rid) => self.heap.take_ref_val(rid),
                        None => std::mem::replace(&mut regs[slot.0 as usize], Value::Undefined),
                    };
                    let mut text = match old {
                        Value::Bytes(b) => b,
                        Value::Undefined => {
                            let var = String::from_utf8_lossy(unit_bytes(&unit, name));
                            let msg = format!("Undefined variable ${var}");
                            self.emit_warning(host, msg, unit_id, cur_line!());
                            PhpStr::empty()
                        }
                        other => {
                            // Keep the operand in place in case it cannot be converted.
                            self.heap.retain_value(&other);
                            match cell {
                                Some(rid) => self.heap.set_ref_val(rid, other.clone()),
                                None => self.rebind_slot(frames, slot, other.clone()),
                            }
                            self.stringify_php(frames, other, host)?
                        }
                    };
                    if text.is_empty() {
                        text = rhs;
                    } else if !rhs.is_empty() {
                        if text.is_shared() {
                            self.reserve_memory(frames, text.len().saturating_add(rhs.len()))?;
                        } else if text.capacity() - text.len() < rhs.len() {
                            let grown = (text.len() + rhs.len()).max(text.capacity() * 2);
                            self.reserve_memory(frames, grown - text.capacity())?;
                        }
                        text.make_mut().extend_from_slice(&rhs);
                    }
                    match cell {
                        Some(rid) => self.heap.set_ref_val(rid, Value::Bytes(text)),
                        None => self.rebind_slot(frames, slot, Value::Bytes(text)),
                    }
                }
                &Instruction::BindVarRef { dst_slot, src_slot } => {
                    let ref_id = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(ref_id);
                    self.rebind_slot(frames, dst_slot, Value::Ref(ref_id));
                }
                &Instruction::ReadVar { dst, slot, name } => {
                    let is_undef = matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
                        Value::Undefined
                    );
                    if is_undef {
                        let var_name = String::from_utf8_lossy(unit_bytes(&unit, name));
                        let msg = format!("Undefined variable ${var_name}");
                        self.emit_warning(host, msg, unit_id, cur_line!());
                        self.write_temp(frames, dst, Value::Null);
                    } else {
                        let val = self.checked_read_deref(frames, slot)?;
                        self.write_temp(frames, dst, val);
                    }
                }
                &Instruction::IssetVar { dst, slot } => {
                    let set = !matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
                        Value::Undefined | Value::Null
                    );
                    self.write_temp(frames, dst, Value::Bool(set));
                }
                &Instruction::IssetElem {
                    dst,
                    arr,
                    key,
                    non_empty,
                    take,
                } => {
                    let container = if take {
                        self.take_temp(frames, arr)
                    } else {
                        self.borrow_container(frames, arr)
                    };
                    let key = self.take_temp(frames, key);
                    let res = self.isset_element(frames, host, &container, &key, non_empty);
                    self.return_container(frames, arr, take, container);
                    self.heap.release_value(&key);
                    self.write_temp(frames, dst, Value::Bool(res?));
                }
                &Instruction::IssetProp {
                    dst,
                    obj,
                    prop,
                    non_empty,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let res = self.isset_property(frames, host, &obj, &name, non_empty);
                    self.heap.release_value(&obj);
                    self.write_temp(frames, dst, Value::Bool(res?));
                }
                &Instruction::NotNull { dst, src } => {
                    let set = !matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[src.0 as usize]),
                        Value::Undefined | Value::Null
                    );
                    self.write_temp(frames, dst, Value::Bool(set));
                }
                &Instruction::EmptyVar { dst, slot } => {
                    let is_empty =
                        !frames.last().unwrap().regs[slot.0 as usize].to_bool(&self.heap);
                    self.write_temp(frames, dst, Value::Bool(is_empty));
                }
                &Instruction::UnsetVar { slot } => {
                    self.rebind_slot(frames, slot, Value::Undefined);
                }
                &Instruction::NewArray { dst } => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.write_temp(frames, dst, Value::Array(id));
                }
                &Instruction::ArrayPush { arr, val } => {
                    let v = self.take_temp(frames, val);
                    let id = self.literal_array(frames, arr);
                    if !self.heap.array(id).can_push() {
                        self.heap.release_value(&v);
                        let msg = "Cannot add element to the array as the next element is already \
                                   occupied";
                        return Err(self.error(frames, msg));
                    }
                    self.heap.array_mut(id).push(v);
                }
                &Instruction::ArrayInitSet { arr, key, val } => {
                    let key = self.take_temp(frames, key);
                    let k = self.offset_key(frames, host, &key, &|t| {
                        format!("Cannot access offset of type {t} on array")
                    });
                    self.heap.release_value(&key);
                    let k = k?;
                    let v = self.take_temp(frames, val);
                    let id = self.literal_array(frames, arr);
                    if let Some(old) = self.heap.array_mut(id).insert(k, v) {
                        self.heap.release_value(&old);
                    }
                }
                &Instruction::ArrayPushRef { arr, key, src_slot } => {
                    let k = match key {
                        Some(r) => {
                            let key = self.take_temp(frames, r);
                            let k = self.offset_key(frames, host, &key, &|t| {
                                format!("Cannot access offset of type {t} on array")
                            });
                            self.heap.release_value(&key);
                            Some(k?)
                        }
                        None => None,
                    };
                    let rid = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(rid);
                    let id = self.literal_array(frames, arr);
                    let arr = self.heap.array_mut(id);
                    let old = match k {
                        Some(k) => arr.insert(k, Value::Ref(rid)),
                        None => {
                            arr.push(Value::Ref(rid));
                            None
                        }
                    };
                    if let Some(old) = old {
                        self.heap.release_value(&old);
                    }
                }
                &Instruction::ArraySpread { arr, src } => {
                    let v = self.take_temp(frames, src);
                    if !self.is_iterable(&v) {
                        let given = given_type_name(&v, &self.heap);
                        self.heap.release_value(&v);
                        let msg =
                            format!("Only arrays and Traversables can be unpacked, {given} given");
                        return Err(self.raise_error(frames, b"TypeError", msg));
                    }
                    let items = self.iterate_all(frames, host, v)?;
                    let id = self.literal_array(frames, arr);
                    for (k, v) in items {
                        let old = match k {
                            Value::Bytes(_) => {
                                self.heap.array_mut(id).insert(ArrayKey::from_value(&k), v)
                            }
                            _ => {
                                self.heap.release_value(&k);
                                self.heap.array_mut(id).push(v);
                                None
                            }
                        };
                        if let Some(old) = old {
                            self.heap.release_value(&old);
                        }
                    }
                }
                &Instruction::ArrayGet {
                    dst,
                    arr,
                    key,
                    mode,
                    take,
                } => {
                    let f = frames.last().unwrap();
                    // The common case: an existing integer or string key of an array variable.
                    if let Value::Array(id) = self.heap.deref_value(&f.regs[arr.0 as usize])
                        && !take
                        && let k @ (Value::Int(_) | Value::Bytes(_)) =
                            self.heap.deref_value(&f.regs[key.0 as usize])
                        && let Some(v) = self.heap.array(*id).get(&ArrayKey::from_value(k)).cloned()
                    {
                        let v = self.heap.clone_deref(&v);
                        self.write_temp(frames, dst, v);
                        continue;
                    }
                    if !take
                        && mode == FetchMode::Read
                        && matches!(
                            self.heap.deref_value(&f.regs[arr.0 as usize]),
                            Value::Undefined
                        )
                    {
                        self.warn_undefined(frames, host, arr);
                    }
                    self.check_defined(frames, host, key);
                    let container = if take {
                        self.take_temp(frames, arr)
                    } else {
                        self.borrow_container(frames, arr)
                    };
                    let key = self.read_deref(frames, key);
                    let res = self.read_element(frames, host, &container, &key, mode);
                    self.return_container(frames, arr, take, container);
                    self.heap.release_value(&key);
                    self.write_temp(frames, dst, res?);
                }
                &Instruction::ArrayPathAssign {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    append,
                    val,
                } => {
                    let path = ElemPath {
                        root: Loc::Slot(base_slot),
                        keys: self.take_keys(frames, key_start, key_count),
                        append,
                    };
                    let val = self.take_temp(frames, val);
                    let out = self.assign_path(frames, host, path, val)?;
                    self.write_temp(frames, dst, out);
                }
                &Instruction::ArrayPathUpdate {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    inc,
                    pre,
                } => {
                    let path = ElemPath {
                        root: Loc::Slot(base_slot),
                        keys: self.take_keys(frames, key_start, key_count),
                        append: false,
                    };
                    let out = self.update_path(frames, host, path, inc, pre)?;
                    self.write_temp(frames, dst, out);
                }
                &Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot,
                    key_start,
                    key_count,
                    append,
                } => {
                    let path = ElemPath {
                        root: Loc::Slot(base_slot),
                        keys: self.take_keys(frames, key_start, key_count),
                        append,
                    };
                    let rid = self.reference_path(frames, host, path)?;
                    self.rebind_slot(frames, dst_slot, Value::Ref(rid));
                }
                &Instruction::SetElemRef {
                    base_slot,
                    key_start,
                    key_count,
                    append,
                    src_slot,
                } => {
                    let path = ElemPath {
                        root: Loc::Slot(base_slot),
                        keys: self.take_keys(frames, key_start, key_count),
                        append,
                    };
                    let rid = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(rid);
                    self.set_reference(frames, host, path, rid)?;
                }
                &Instruction::BindPropRef {
                    dst_slot,
                    obj,
                    prop,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let op =
                        |vm: &mut Self, frames: &mut Vec<CallFrame>, host: &mut dyn Host, root| {
                            let path = ElemPath {
                                root,
                                keys: Vec::new(),
                                append: false,
                            };
                            vm.reference_path(frames, host, path)
                        };
                    let rid = self.with_property_path(frames, host, obj, &name, op, false)?;
                    self.rebind_slot(frames, dst_slot, Value::Ref(rid));
                }
                &Instruction::SetPropRef {
                    obj,
                    prop,
                    src_slot,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let rid = self.ensure_var_ref(frames, src_slot);
                    let op =
                        |vm: &mut Self, frames: &mut Vec<CallFrame>, host: &mut dyn Host, root| {
                            vm.heap.retain_ref(rid);
                            let path = ElemPath {
                                root,
                                keys: Vec::new(),
                                append: false,
                            };
                            vm.set_reference(frames, host, path, rid)
                        };
                    self.with_property_path(frames, host, obj, &name, op, false)?;
                }
                &Instruction::BindPropElemRef {
                    dst_slot,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    append,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let keys = self.take_keys(frames, key_start, key_count);
                    let op =
                        |vm: &mut Self, frames: &mut Vec<CallFrame>, host: &mut dyn Host, root| {
                            vm.reference_path(frames, host, ElemPath { root, keys, append })
                        };
                    let rid = self.with_property_path(frames, host, obj, &name, op, true)?;
                    self.rebind_slot(frames, dst_slot, Value::Ref(rid));
                }
                &Instruction::BindStaticRef {
                    dst_slot,
                    class_name,
                    prop,
                } => {
                    let (cell, _) = self.static_prop(frames, &cur_at!(), class_name, prop, host)?;
                    self.heap.retain_ref(cell);
                    self.rebind_slot(frames, dst_slot, Value::Ref(cell));
                }
                &Instruction::SetStaticRef { .. } => {
                    let msg = "Assigning a reference to a static property is not supported";
                    return Err(self.error(frames, msg));
                }
                &Instruction::BindDynVar {
                    dst_slot,
                    name,
                    global,
                } => {
                    let v = self.read_deref(frames, name);
                    let name = &self.stringify(frames, v, host)?[..];
                    let scopes = if global { 1 } else { frames.len() };
                    if !global && name == b"this" {
                        return Err(self.error(frames, "Cannot re-assign $this"));
                    }
                    let scope = self.scope_of(&frames[..scopes], name);
                    let cell = self.ensure_frame_var_ref(frames, scope, name);
                    if matches!(self.heap.ref_val(cell), Value::Undefined) {
                        self.heap.set_ref_val(cell, Value::Null);
                    }
                    self.rebind_slot(frames, dst_slot, Value::Ref(cell));
                }
                &Instruction::SetDynVarRef {
                    name,
                    src_slot,
                    global,
                } => {
                    let v = self.read_deref(frames, name);
                    let name = &self.stringify(frames, v, host)?[..];
                    if !global && name == b"this" {
                        return Err(self.error(frames, "Cannot re-assign $this"));
                    }
                    let cell = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(cell);
                    let scopes = if global { 1 } else { frames.len() };
                    self.bind_var(&mut frames[..scopes], name, cell);
                }
                &Instruction::UnsetDynVar { name, global } => {
                    let v = self.read_deref(frames, name);
                    let name = &self.stringify(frames, v, host)?[..];
                    let scopes = if global { 1 } else { frames.len() };
                    let top = scopes - 1;
                    if frames[top].shares_scope {
                        // Unbound in the including files as well.
                        let cell = self.heap.alloc_ref(Value::Undefined);
                        if let Some(r) = self.var_slot(frames[top].func_ref, name) {
                            self.heap.retain_ref(cell);
                            let slot = &mut frames[top].regs[r.0 as usize];
                            let old = std::mem::replace(slot, Value::Ref(cell));
                            self.heap.release_value(&old);
                        }
                        self.share_variable(frames, top, name, cell);
                        self.heap.release_ref(cell);
                        continue;
                    }
                    let scope = self.scope_of(&frames[..scopes], name);
                    let slot = self.var_slot(frames[scope].func_ref, name);
                    let old = match slot {
                        Some(r) => std::mem::replace(
                            &mut frames[scope].regs[r.0 as usize],
                            Value::Undefined,
                        ),
                        None => match frames[scope]
                            .cold
                            .as_deref_mut()
                            .and_then(|c| c.extra_vars.remove(name))
                        {
                            Some(cell) => Value::Ref(cell),
                            None => Value::Undefined,
                        },
                    };
                    self.heap.release_value(&old);
                }
                &Instruction::ReadDynVar {
                    dst,
                    name,
                    global,
                    quiet,
                } => {
                    let v = self.read_deref(frames, name);
                    let name = &self.stringify(frames, v, host)?[..];
                    let scopes = if global { 1 } else { frames.len() };
                    let val = if global && name.is_empty() {
                        let all = self.visible_variables(&frames[..1]);
                        Value::Array(self.heap.alloc_array(all))
                    } else {
                        match self.checked_find_var(&frames[..scopes], name)? {
                            Value::Undefined => {
                                if !quiet {
                                    let var = String::from_utf8_lossy(name);
                                    let kind = if global { "global " } else { "" };
                                    let msg = format!("Undefined {kind}variable ${var}");
                                    self.emit_warning(host, msg, unit_id, cur_line!());
                                }
                                Value::Null
                            }
                            v => v,
                        }
                    };
                    self.write_temp(frames, dst, val);
                }
                &Instruction::ArrayPathUnset {
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let path = ElemPath {
                        root: Loc::Slot(base_slot),
                        keys: self.take_keys(frames, key_start, key_count),
                        append: false,
                    };
                    self.unset_path(frames, host, path)?;
                }
                &Instruction::ForeachBegin { src, by_ref } => {
                    let iterates_array = matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[src.0 as usize]),
                        Value::Array(_)
                    );
                    if by_ref
                        && let Value::Object(oid) = *self
                            .heap
                            .deref_value(&frames.last().unwrap().regs[src.0 as usize])
                    {
                        let class = &self.heap.object(oid).class_name;
                        if self.class_is_instance_of(class, b"Traversable") {
                            let msg = "An iterator cannot be used with foreach by reference";
                            return Err(self.error(frames, msg));
                        }
                        let props = self.property_references(frames, oid);
                        let ref_id = self.heap.alloc_ref(props);
                        let target = ForeachTarget::RefArray { ref_id, pos: 0 };
                        frames
                            .last_mut()
                            .unwrap()
                            .cold_mut()
                            .foreach_stack
                            .push(target);
                        continue;
                    }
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
                    frames
                        .last_mut()
                        .unwrap()
                        .cold_mut()
                        .foreach_stack
                        .push(target);
                }
                &Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    by_ref,
                    end_target,
                } => {
                    let is_user_iter = matches!(
                        frames.last().unwrap().foreach_stack().last(),
                        Some(ForeachTarget::UserIterator { .. })
                    );
                    if is_user_iter {
                        let (oid, already_started) = match frames
                            .last_mut()
                            .unwrap()
                            .cold_mut()
                            .foreach_stack
                            .last_mut()
                            .unwrap()
                        {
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
                            let popped = frames
                                .last_mut()
                                .unwrap()
                                .cold_mut()
                                .foreach_stack
                                .pop()
                                .unwrap();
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
                        frames.last().unwrap().foreach_stack().last(),
                        Some(ForeachTarget::Generator { .. })
                    );
                    if is_gen {
                        let (gid, already_started) = match frames
                            .last_mut()
                            .unwrap()
                            .cold_mut()
                            .foreach_stack
                            .last_mut()
                            .unwrap()
                        {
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
                            let popped = frames
                                .last_mut()
                                .unwrap()
                                .cold_mut()
                                .foreach_stack
                                .pop()
                                .unwrap();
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
                                .cold_mut()
                                .foreach_stack
                                .pop()
                                .expect("active foreach");
                            self.heap.release_value(&popped.handle());
                            frames.last_mut().unwrap().pc = end_target as usize;
                        }
                        Some((array_id, idx)) => {
                            let slot_val = self
                                .heap
                                .array(array_id)
                                .val_at(idx)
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
                                let key =
                                    self.heap.array(array_id).key_at(idx).expect("live entry");
                                self.assign_var_slot(frames, ks, key.to_value());
                            }
                        }
                    }
                }
                &Instruction::ForeachEnd => {
                    if let Some(popped) = frames
                        .last_mut()
                        .unwrap()
                        .cold
                        .as_deref_mut()
                        .and_then(|c| c.foreach_stack.pop())
                    {
                        self.heap.release_value(&popped.handle());
                    }
                }
                &Instruction::Add { dst, lhs, rhs } => {
                    if let Some(n) =
                        int_operands(frames, lhs, rhs).and_then(|(a, b)| a.checked_add(b))
                    {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(union) = self.array_union(frames, lhs, rhs)? {
                        self.write_temp(frames, dst, union);
                        continue;
                    }
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "+") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_add(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Sub { dst, lhs, rhs } => {
                    if let Some(n) =
                        int_operands(frames, lhs, rhs).and_then(|(a, b)| a.checked_sub(b))
                    {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "-") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_sub(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Mul { dst, lhs, rhs } => {
                    if let Some(n) =
                        int_operands(frames, lhs, rhs).and_then(|(a, b)| a.checked_mul(b))
                    {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "*") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_mul(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Div { dst, lhs, rhs } => {
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "/") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_div(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, unit_id, cur_line!());
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                &Instruction::Mod { dst, lhs, rhs } => {
                    if let Some(n) =
                        int_operands(frames, lhs, rhs).and_then(|(a, b)| a.checked_rem(b))
                    {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "%") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_mod(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, unit_id, cur_line!());
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                &Instruction::Pow { dst, lhs, rhs } => {
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "**") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let (a, b) = (&f.regs[lhs.0 as usize], &f.regs[rhs.0 as usize]);
                    let out = self.pow_values(a, b);
                    self.write_temp(frames, dst, out);
                }
                &Instruction::BitAnd { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Int(a & b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "&") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l & r));
                }
                &Instruction::BitOr { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Int(a | b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "|") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l | r));
                }
                &Instruction::BitXor { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Int(a ^ b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "^") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
                        self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        continue;
                    }
                    let f = frames.last().unwrap();
                    let l = f.regs[lhs.0 as usize].to_int(&self.heap);
                    let r = f.regs[rhs.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(l ^ r));
                }
                &Instruction::ShiftLeft { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        let out = if !(0..64).contains(&b) {
                            0
                        } else {
                            a.wrapping_shl(b as u32)
                        };
                        self.write_temp(frames, dst, Value::Int(out));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, "<<") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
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
                &Instruction::ShiftRight { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        let out = if b < 0 {
                            0
                        } else if b >= 64 {
                            if a < 0 { -1 } else { 0 }
                        } else {
                            a.wrapping_shr(b as u32)
                        };
                        self.write_temp(frames, dst, Value::Int(out));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    if let Some(msg) = self.unsupported_operands(frames, lhs, rhs, ">>") {
                        let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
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
                &Instruction::Spaceship { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        let ord = match a.cmp(&b) {
                            Ordering::Less => -1,
                            Ordering::Equal => 0,
                            Ordering::Greater => 1,
                        };
                        self.write_temp(frames, dst, Value::Int(ord));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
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
                &Instruction::Concat { dst, lhs, rhs } => {
                    self.check_defined(frames, host, lhs);
                    let l = self.checked_read_deref(frames, lhs)?;
                    let l = self.stringify_php(frames, l, host)?;
                    self.check_defined(frames, host, rhs);
                    let r = self.checked_read_deref(frames, rhs)?;
                    let r = self.stringify_php(frames, r, host)?;
                    let out = if l.is_empty() {
                        r
                    } else if r.is_empty() {
                        l
                    } else {
                        let total = l.len().saturating_add(r.len());
                        self.reserve_memory(frames, total)?;
                        let mut buf = Vec::with_capacity(total);
                        buf.extend_from_slice(&l);
                        buf.extend_from_slice(&r);
                        PhpStr::new(buf)
                    };
                    self.write_temp(frames, dst, Value::Bytes(out));
                }
                &Instruction::Plus { dst, src } => {
                    if let Value::Int(n) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let res = frames.last().unwrap().regs[src.0 as usize].php_plus(&self.heap);
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Neg { dst, src } => {
                    if let Value::Int(n) = frames.last().unwrap().regs[src.0 as usize]
                        && let Some(neg) = n.checked_neg()
                    {
                        self.write_temp(frames, dst, Value::Int(neg));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let res = frames.last().unwrap().regs[src.0 as usize].php_neg(&self.heap);
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Not { dst, src } => {
                    if let Value::Bool(b) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Bool(!b));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let res = Value::Bool(
                        !frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                &Instruction::BitNot { dst, src } => {
                    if let Value::Int(n) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Int(!n));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let n = frames.last().unwrap().regs[src.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(!n));
                }
                &Instruction::CastInt { dst, src } => {
                    if let Value::Int(n) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Int(n));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let n = frames.last().unwrap().regs[src.0 as usize].to_int(&self.heap);
                    self.write_temp(frames, dst, Value::Int(n));
                }
                &Instruction::CastFloat { dst, src } => {
                    match frames.last().unwrap().regs[src.0 as usize] {
                        Value::Float(f) => {
                            self.write_temp(frames, dst, Value::Float(f));
                            continue;
                        }
                        Value::Int(n) => {
                            self.write_temp(frames, dst, Value::Float(n as f64));
                            continue;
                        }
                        _ => {}
                    }
                    self.check_defined(frames, host, src);
                    let f = frames.last().unwrap().regs[src.0 as usize].to_float(&self.heap);
                    self.write_temp(frames, dst, Value::Float(f));
                }
                &Instruction::CastString { dst, src } => {
                    self.check_defined(frames, host, src);
                    let raw = self.checked_read_deref(frames, src)?;
                    let bytes = self.stringify_php(frames, raw, host)?;
                    self.write_temp(frames, dst, Value::Bytes(bytes));
                }
                &Instruction::CastBool { dst, src } => {
                    if let Value::Bool(b) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Bool(b));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let b = frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap);
                    self.write_temp(frames, dst, Value::Bool(b));
                }
                &Instruction::CastArray { dst, src } => {
                    self.check_defined(frames, host, src);
                    let v = self.read_deref(frames, src);
                    let out = self.cast_to_array(v);
                    self.write_temp(frames, dst, out);
                }
                &Instruction::CastObject { dst, src } => {
                    self.check_defined(frames, host, src);
                    let v = self.read_deref(frames, src);
                    let out = self.cast_to_object(v);
                    self.write_temp(frames, dst, out);
                }
                &Instruction::DefineConst { name, val } => {
                    let cname = unit_bytes(&unit, name).to_vec();
                    let v = self.read_deref(frames, val);
                    if let Some(old) = self.constants.insert(cname, v) {
                        self.heap.release_value(&old);
                    }
                }
                &Instruction::ToBool { dst, src } => {
                    if let Value::Bool(b) = frames.last().unwrap().regs[src.0 as usize] {
                        self.write_temp(frames, dst, Value::Bool(b));
                        continue;
                    }
                    self.check_defined(frames, host, src);
                    let res = Value::Bool(
                        frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Eq { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a == b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Neq { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a != b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Identical { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a == b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::NotIdentical { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a != b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Lt { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a < b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Less),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Lte { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a <= b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Less | Ordering::Equal)
                    ));
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Gt { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a > b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Greater),
                    );
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::Gte { dst, lhs, rhs } => {
                    if let Some((a, b)) = int_operands(frames, lhs, rhs) {
                        self.write_temp(frames, dst, Value::Bool(a >= b));
                        continue;
                    }
                    self.check_binary_defined(frames, host, lhs, rhs);
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Greater | Ordering::Equal)
                    ));
                    self.finish_compare(frames)?;
                    self.write_temp(frames, dst, res);
                }
                &Instruction::IncVar { dst, slot, pre } => {
                    self.step_var(frames, host, dst, slot, true, pre)?;
                }
                &Instruction::DecVar { dst, slot, pre } => {
                    self.step_var(frames, host, dst, slot, false, pre)?;
                }
                &Instruction::Jump { target } => {
                    frames.last_mut().unwrap().pc = target as usize;
                }
                &Instruction::JumpFinally {
                    target,
                    foreach_depth,
                } => {
                    let action = PendingAction::Jump {
                        target,
                        foreach_depth,
                    };
                    self.leave_protected(frames, instr_pc, action, stop_depth)?;
                }
                &Instruction::EnterFinally => {
                    let f = frames.last_mut().unwrap();
                    f.cold_mut().finally_stack.push(PendingAction::Continue);
                }
                &Instruction::BindStatic {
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
                &Instruction::BindGlobal { slot, name } => {
                    let name = self.name_bytes(frames, &unit, name, host)?;
                    if frames.len() > 1 {
                        let cell = self.ensure_frame_var_ref(frames, 0, &name);
                        if matches!(self.heap.ref_val(cell), Value::Undefined) {
                            self.heap.set_ref_val(cell, Value::Null);
                        }
                        self.rebind_slot(frames, slot, Value::Ref(cell));
                    }
                }
                &Instruction::JumpIfFalse { cond, target } => {
                    match frames.last().unwrap().regs[cond.0 as usize] {
                        Value::Bool(true) => {}
                        Value::Bool(false) => {
                            frames.last_mut().unwrap().pc = target as usize;
                        }
                        _ => {
                            self.check_defined(frames, host, cond);
                            if !frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                                frames.last_mut().unwrap().pc = target as usize;
                            }
                        }
                    }
                }
                &Instruction::JumpIfTrue { cond, target } => {
                    match frames.last().unwrap().regs[cond.0 as usize] {
                        Value::Bool(true) => {
                            frames.last_mut().unwrap().pc = target as usize;
                        }
                        Value::Bool(false) => {}
                        _ => {
                            self.check_defined(frames, host, cond);
                            if frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                                frames.last_mut().unwrap().pc = target as usize;
                            }
                        }
                    }
                }
                &Instruction::DeclareClass { class_idx } => {
                    if !self.declared_classes.contains(&(unit_id, class_idx)) {
                        self.register_class(frames, unit_id, class_idx, host, cur_line!())?;
                    }
                }
                &Instruction::DeclareAnonClass { class_idx } => {
                    if !self.declared_classes.contains(&(unit_id, class_idx)) {
                        self.register_class(frames, unit_id, class_idx, host, cur_line!())?;
                    }
                }
                &Instruction::DeclareFunction { func_id } => {
                    self.declare_function(FuncRef {
                        unit: unit_id,
                        func: func_id,
                    })?;
                }
                &Instruction::InitParam { slot, target } => {
                    let f = frames.last_mut().unwrap();
                    if !matches!(f.regs[slot.0 as usize], Value::Undefined) {
                        f.pc = target as usize;
                    }
                }
                &Instruction::JumpIfRefArg {
                    callee,
                    index,
                    target,
                } => {
                    if self.takes_reference(frames, &cur_at!(), callee, index as usize, host)? {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                &Instruction::MakeCallable { dst, callee } => {
                    self.op_make_callable(frames, &cur_at!(), dst, callee, host)?;
                }
                &Instruction::NewObject {
                    dst,
                    class_name,
                    call_spec,
                } => {
                    let spec = &chunk.call_specs[call_spec as usize];
                    self.op_new(frames, &cur_at!(), dst, class_name, spec, host)?;
                }
                &Instruction::CloneObj { dst, src } => {
                    self.op_clone(frames, &cur_at!(), dst, src, host)?;
                }
                &Instruction::AssignProps { obj, props } => {
                    self.op_assign_props(frames, obj, props, host)?;
                }
                &Instruction::PropGet {
                    dst,
                    obj,
                    prop,
                    quiet,
                } => {
                    self.op_prop_get(
                        frames,
                        &unit,
                        ic_site(unit_id, func_ref.func, instr_pc),
                        dst,
                        obj,
                        prop,
                        quiet,
                        host,
                    )?;
                }
                &Instruction::PropSet {
                    dst,
                    obj,
                    prop,
                    val,
                } => {
                    self.op_prop_set(
                        frames,
                        &unit,
                        ic_site(unit_id, func_ref.func, instr_pc),
                        dst,
                        obj,
                        prop,
                        val,
                        host,
                    )?;
                }
                &Instruction::PropPathAssign {
                    dst,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    append,
                    val,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let keys = self.take_keys(frames, key_start, key_count);
                    let val = self.take_temp(frames, val);
                    let op =
                        |vm: &mut Self, frames: &mut Vec<CallFrame>, host: &mut dyn Host, root| {
                            vm.assign_path(frames, host, ElemPath { root, keys, append }, val)
                        };
                    let out = self.with_property_path(frames, host, obj, &name, op, true)?;
                    self.write_temp(frames, dst, out);
                }
                &Instruction::PropPathUnset {
                    obj,
                    prop,
                    key_start,
                    key_count,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    if !matches!(obj, Value::Object(_)) {
                        self.heap.release_value(&obj);
                        continue;
                    }
                    if !self.isset_property(frames, host, &obj, &name, false)? {
                        self.heap.release_value(&obj);
                        continue;
                    }
                    let keys = self.take_keys(frames, key_start, key_count);
                    let op =
                        |vm: &mut Self, frames: &mut Vec<CallFrame>, host: &mut dyn Host, root| {
                            let path = ElemPath {
                                root,
                                keys,
                                append: false,
                            };
                            vm.unset_path(frames, host, path)
                        };
                    self.with_property_path(frames, host, obj, &name, op, true)?;
                }
                &Instruction::PropUpdate {
                    dst,
                    obj,
                    prop,
                    inc,
                    pre,
                } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let res = self.update_property(frames, host, &obj, &name, inc, pre);
                    self.heap.release_value(&obj);
                    self.write_temp(frames, dst, res?);
                }
                &Instruction::PropUnset { obj, prop } => {
                    let name = self.name_bytes(frames, &unit, prop, host)?;
                    let obj = self.read_deref(frames, obj);
                    let res = self.unset_property(frames, host, &obj, &name);
                    self.heap.release_value(&obj);
                    res?;
                }
                &Instruction::CallMethod {
                    dst,
                    obj,
                    method,
                    call_spec,
                } => {
                    let spec = &chunk.call_specs[call_spec as usize];
                    self.op_call_method(frames, &cur_at!(), dst, obj, method, spec, host)?;
                }
                &Instruction::CallStaticMethod {
                    dst,
                    class_name,
                    method,
                    call_spec,
                } => {
                    let spec = &chunk.call_specs[call_spec as usize];
                    self.op_call_static(frames, &cur_at!(), dst, class_name, method, spec, host)?;
                }
                &Instruction::StaticPropGet {
                    dst,
                    class_name,
                    prop,
                    quiet,
                } => {
                    let found = self.static_prop(frames, &cur_at!(), class_name, prop, host);
                    let val = match found {
                        Ok((cell, pdef)) => match self.heap.clone_deref(&Value::Ref(cell)) {
                            Value::Undefined if !quiet => {
                                let msg = format!(
                                    "Typed static property {}::${} must not be accessed before initialization",
                                    String::from_utf8_lossy(&pdef.owner_class),
                                    String::from_utf8_lossy(&pdef.name)
                                );
                                return Err(self.error(frames, msg));
                            }
                            Value::Undefined => Value::Null,
                            v => v,
                        },
                        Err(_) if quiet && self.pending_throw.is_some() => {
                            if let Some(exc) = self.pending_throw.take() {
                                self.heap.release_value(&exc);
                            }
                            Value::Null
                        }
                        Err(diag) => return Err(diag),
                    };
                    self.write_temp(frames, dst, val);
                }
                &Instruction::StaticPropSet {
                    dst,
                    class_name,
                    prop,
                    val,
                } => {
                    let (cell, pdef) =
                        self.static_prop(frames, &cur_at!(), class_name, prop, host)?;
                    let val = self.take_temp(frames, val);
                    let val = self.coerce_property(frames, &pdef, val)?;
                    self.heap.retain_value(&val);
                    self.heap.set_ref_val(cell, val.clone());
                    self.write_temp(frames, dst, val);
                }
                &Instruction::ClassConstGet {
                    dst,
                    class_name,
                    name,
                } => {
                    let kname = self.name_bytes(frames, &unit, name, host)?;
                    let val = if kname.eq_ignore_ascii_case(b"class")
                        && let NameRef::Reg(r) = class_name
                        && let v = self
                            .heap
                            .deref_value(&frames.last().unwrap().regs[r.0 as usize])
                        && (!v.is_heap_handle() || matches!(v, Value::Array(_)))
                    {
                        let given = given_type_name(v, &self.heap);
                        let msg = format!("Cannot use \"::class\" on {given}");
                        return Err(self.raise_error(frames, b"TypeError", msg));
                    } else {
                        let (_, class) = self.class_target(frames, &cur_at!(), class_name)?;
                        if kname.eq_ignore_ascii_case(b"class") {
                            Value::bytes(class)
                        } else {
                            self.class_constant(frames, host, &class, &kname)?
                        }
                    };
                    self.write_temp(frames, dst, val);
                }
                &Instruction::InstanceOf {
                    dst,
                    obj,
                    class_name,
                } => {
                    let site = ic_site(unit_id, func_ref.func, instr_pc);
                    if let (NameRef::Const(cid), Some(site_tag)) = (class_name, site) {
                        let mut hit = None;
                        if !self.instof_ic.is_empty() {
                            let entry = self.instof_ic[ic_index(site_tag, SMALL_IC_BITS)];
                            if entry.site == site_tag && entry.target_id != ClassId::NONE {
                                hit = Some(entry.target_id);
                            }
                        }
                        if let Some(target_id) = hit {
                            let peek = self
                                .heap
                                .deref_value(&frames.last().unwrap().regs[obj.0 as usize]);
                            match peek {
                                Value::Object(oid) => {
                                    let actual_id = self.heap.object(*oid).class_id;
                                    if actual_id != ClassId::NONE {
                                        let matches =
                                            self.class_is_instance_of_id(actual_id, target_id);
                                        self.write_temp(frames, dst, Value::Bool(matches));
                                        continue;
                                    }
                                }
                                v if !v.is_heap_handle() || matches!(v, Value::Array(_)) => {
                                    self.write_temp(frames, dst, Value::Bool(false));
                                    continue;
                                }
                                _ => {}
                            }
                        } else {
                            let raw = unit_bytes(&unit, cid);
                            if !raw.eq_ignore_ascii_case(b"self")
                                && !raw.eq_ignore_ascii_case(b"static")
                                && !raw.eq_ignore_ascii_case(b"parent")
                                && let Some(target_def) = self.class_def(raw)
                            {
                                let target_id = target_def.id;
                                if self.instof_ic.is_empty() {
                                    self.instof_ic = vec![InstOfIcEntry::EMPTY; SMALL_IC_LEN];
                                }
                                let idx = ic_index(site_tag, SMALL_IC_BITS);
                                self.instof_ic[idx] = InstOfIcEntry {
                                    site: site_tag,
                                    target_id,
                                };
                                let peek = self
                                    .heap
                                    .deref_value(&frames.last().unwrap().regs[obj.0 as usize]);
                                if let Value::Object(oid) = peek {
                                    let actual_id = self.heap.object(*oid).class_id;
                                    if actual_id != ClassId::NONE {
                                        let matches =
                                            self.class_is_instance_of_id(actual_id, target_id);
                                        self.write_temp(frames, dst, Value::Bool(matches));
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    let class = self.class_operand(frames, &unit, class_name)?;
                    let class = self.resolve_runtime_class_keyword(frames, &class);
                    let val = self.read_deref(frames, obj);
                    let matches = !matches!(val, Value::Array(_))
                        && self.value_is_instance_of(&val, &class, None, None);
                    self.heap.release_value(&val);
                    self.write_temp(frames, dst, Value::Bool(matches));
                }
                &Instruction::MakeClosure {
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
                            match self.checked_read_deref(frames, b.src_slot) {
                                Ok(val) => captures.push(val),
                                Err(diag) => {
                                    self.release_all(captures);
                                    return Err(diag);
                                }
                            }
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
                        native: None,
                    });
                    self.write_temp(frames, dst, Value::Closure(cid));
                }
                &Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    self.op_call_named(frames, &cur_at!(), dst, name, call_spec, host)?;
                }
                &Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    let spec = &chunk.call_specs[call_spec as usize];
                    self.op_call_value(frames, &cur_at!(), dst, callee, spec, host)?;
                }
                &Instruction::MatchError { src } => {
                    let v = self.read_deref(frames, src);
                    let shown = match &v {
                        Value::Bytes(b) => {
                            let mut s = b.to_vec();
                            for special in *b"\\'" {
                                s = replace_bytes(&s, &[special], &[b'\\', special]);
                            }
                            format!("'{}'", String::from_utf8_lossy(&s))
                        }
                        Value::Null => "NULL".to_string(),
                        Value::Bool(b) => b.to_string(),
                        v if v.is_heap_handle() => {
                            format!("of type {}", given_type_name(v, &self.heap))
                        }
                        Value::Float(f) => crate::value::format_php_float_repr(*f),
                        v => String::from_utf8_lossy(&v.to_echo_bytes(&self.heap)).into_owned(),
                    };
                    self.heap.release_value(&v);
                    let msg = format!("Unhandled match case {shown}");
                    return Err(self.raise_error(frames, b"UnhandledMatchError", msg));
                }
                &Instruction::Yield {
                    dst,
                    key,
                    val,
                    delegated,
                } => {
                    if frames
                        .last()
                        .is_some_and(|f| f.active_generator().is_none())
                    {
                        let msg = if delegated {
                            "Cannot use \"yield from\" in a force-closed generator"
                        } else {
                            "Cannot yield from finally in a force-closed generator"
                        };
                        return Err(self.error(frames, msg));
                    }
                    let y_val = match val {
                        Some(r) => self.checked_read_deref(frames, r)?,
                        None => Value::Null,
                    };
                    let y_key = match key {
                        Some(r) => match self.checked_read_deref(frames, r) {
                            Ok(k) => Some(k),
                            Err(diag) => {
                                self.heap.release_value(&y_val);
                                return Err(diag);
                            }
                        },
                        None => None,
                    };
                    // Pop the active generator frame and save its exact state back to Heap!
                    let suppress_extra = self.suppress_depth;
                    let mut frame = self.pop_frame(frames).expect("active generator frame");
                    let suppress_extra = suppress_extra.saturating_sub(frame.suppress_base);
                    let mut cold = frame.cold.take().expect("generator frame cold state");
                    let gid = cold
                        .active_generator
                        .take()
                        .expect("yield inside generator");
                    let gen_obj = self.heap.generator_mut(gid);
                    let final_key = match y_key {
                        Some(k) => {
                            if let Value::Int(n) = k
                                && n >= gen_obj.next_int_key
                                && !delegated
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
                    gen_obj.foreach_stack = std::mem::take(&mut cold.foreach_stack);
                    gen_obj.finally_stack = std::mem::take(&mut cold.finally_stack);
                    gen_obj.closure_statics = std::mem::take(&mut cold.closure_statics);
                    gen_obj.called_class = frame.called_class.take();
                    gen_obj.declaring_class = frame.declaring_class.take();
                    gen_obj.suppress_extra = suppress_extra;
                    gen_obj.yield_dst = Some(dst);
                    gen_obj.status = GeneratorStatus::Suspended;
                    self.heap.release_value(&old_k);
                    self.heap.release_value(&old_v);
                    // Generator step returns cleanly to `resume_generator` caller!
                }
                &Instruction::IncludeFile { dst, path, kind } => {
                    let pval = self.read_deref(frames, path);
                    let code = pval.to_echo_bytes(&self.heap);
                    let raw_path = String::from_utf8_lossy(&code).into_owned();
                    self.heap.release_value(&pval);

                    let compiled = if kind == IncludeKind::Eval {
                        let parent = self.units[unit_id.0]
                            .source_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        let name =
                            format!("{parent}({}) : eval()'d code", cur_line!().unwrap_or(0));
                        let code = [b"<?php ", code.as_slice()].concat();
                        crate::compile_verified(&SourceFile::new(PathBuf::from(name), code))
                    } else {
                        match self.load_include(
                            frames,
                            &raw_path,
                            kind,
                            unit_id,
                            cur_line!(),
                            host,
                        )? {
                            Loaded::Code(compiled) => compiled,
                            Loaded::Value(v) => {
                                self.write_temp(frames, dst, v);
                                continue;
                            }
                        }
                    };
                    let prog = match compiled {
                        Ok(p) => p,
                        Err(diag) if diag.kind == DiagnosticKind::ParseError => {
                            let exc =
                                self.alloc_exc(b"ParseError", diag.message, unit_id, cur_line!());
                            if let Some(path) = diag.path {
                                let file = path.to_string_lossy().into_owned().into_bytes();
                                self.store_property(exc, b"file".to_vec(), Value::bytes(file));
                            }
                            let at = diag.location.map_or(0, |l| i64::from(l.line));
                            self.store_property(exc, b"line".to_vec(), Value::Int(at));
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                            continue;
                        }
                        Err(diag) => return Err(diag),
                    };
                    self.push_include(frames, prog, dst, kind, host)?;
                }
                &Instruction::Throw { src } => {
                    let val = self.read_deref(frames, src);
                    match val {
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
                                cur_line!(),
                            );
                            self.throw_exception(frames, exc, instr_pc, stop_depth)?;
                        }
                    }
                }
                &Instruction::Return { src } => {
                    let raw_ret = match src {
                        Some(r) => {
                            if self.check_defined_deliver(frames, host, r)? {
                                continue;
                            }
                            match self.checked_read_deref(frames, r)? {
                                Value::Undefined => Value::Null,
                                v => v,
                            }
                        }
                        None => Value::Null,
                    };
                    let hint = chunk.return_type.as_ref().filter(|_| !chunk.is_generator);
                    if hint == Some(&TypeHint::Never) {
                        self.heap.release_value(&raw_ret);
                        let msg = format!(
                            "{}(): never-returning function must not implicitly return",
                            String::from_utf8_lossy(&chunk.name)
                        );
                        return Err(self.raise_error(frames, b"TypeError", msg));
                    }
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
                                let exc = self.alloc_exc(b"TypeError", msg, unit_id, cur_line!());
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
                &Instruction::EndFinally => {
                    let pending = frames
                        .last_mut()
                        .unwrap()
                        .cold
                        .as_deref_mut()
                        .and_then(|c| c.finally_stack.pop());
                    if let Some(action) = pending {
                        self.leave_protected(frames, instr_pc, action, stop_depth)?;
                    }
                }
                &Instruction::Echo { src } => {
                    self.check_defined(frames, host, src);
                    let raw = self.read_deref(frames, src);
                    let bytes = self.stringify_php(frames, raw, host)?;
                    if !bytes.is_empty()
                        && let Err(err) = self.write_output(&bytes, host)
                    {
                        return Err(Diagnostic::runtime_error(
                            format!("stdout write error: {err}"),
                            self.units[unit_id.0].source_path.clone(),
                            cur_line!(),
                        ));
                    }
                    if self.ob_stack.last_mut().is_some_and(|b| b.is_full()) {
                        self.empty_buffer(frames, host, false, true)?;
                    }
                }
                &Instruction::Exit { status } => {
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
                                    let _ = self.write_output(&bytes, host);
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
                &Instruction::PushSuppress => {
                    self.suppress_depth = self.suppress_depth.saturating_add(1);
                }
                &Instruction::PopSuppress => {
                    self.suppress_depth = self.suppress_depth.saturating_sub(1);
                }
                &Instruction::Halt => {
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
        let active_gen = finished
            .cold
            .as_deref_mut()
            .and_then(|c| c.active_generator.take());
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
        let Some(cold) = f.cold.as_deref_mut() else {
            return;
        };
        let mut dropped = Vec::new();
        while cold.foreach_stack.len() > foreach_depth as usize {
            dropped.extend(cold.foreach_stack.pop().map(|t| t.handle()));
        }
        while cold.finally_stack.len() > finally_depth as usize {
            dropped.extend(cold.finally_stack.pop().and_then(|a| a.handle()));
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
            f.cold_mut().finally_stack.push(action);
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
                let keep = frames.last().expect("active frame").finally_stack().len() as u32;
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
        // Destroying what exists now takes at most one destructor per live object. Many more mean
        // that each destructor leaves another object to destroy.
        let mut left = self.heap.cyclic_live() + ENDLESS_DESTRUCTORS;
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
                left -= 1;
                if left == 0 {
                    self.heap.requeue_finalizers(events.collect());
                    let msg = "Maximum call stack size reached. Infinite recursion?".to_string();
                    return Err(self.raise_error(frames, b"Error", msg));
                }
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
        // The object outlives its destructor's frame, so that what it owns is released from here
        // and a chain of objects does not nest one destructor in another.
        self.heap.hold_object(oid);
        let outcome = self.run_destructor(frames, oid, host);
        self.heap.unhold_object(oid);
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
            roots.extend(f.ctor_return_obj.map(|n| Value::Object(n.oid)));
            if let Some(cold) = f.cold.as_deref() {
                roots.extend(cold.foreach_stack.iter().map(ForeachTarget::handle));
                roots.extend(cold.finally_stack.iter().filter_map(PendingAction::handle));
                roots.extend(cold.closure_statics.iter().map(|r| Value::Ref(*r)));
                roots.extend(
                    cold.extra_vars
                        .by_name
                        .values()
                        .map(|(_, r)| Value::Ref(*r)),
                );
                roots.extend(cold.extra_args.iter().cloned());
            }
        }
        roots.extend(self.autoloaders.iter().cloned());
        roots.extend(self.shutdown_callbacks.iter().cloned());
        roots.extend(self.ob_stack.iter().filter_map(|b| b.callback.clone()));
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
            roots.extend(c.properties.iter().map(|p| p.default_value.clone()));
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
        if !g.foreach_stack.is_empty()
            || !g.finally_stack.is_empty()
            || !g.closure_statics.is_empty()
        {
            let cold = frame.cold_mut();
            cold.foreach_stack = std::mem::take(&mut g.foreach_stack);
            cold.finally_stack = std::mem::take(&mut g.finally_stack);
            cold.closure_statics = std::mem::take(&mut g.closure_statics);
        }
        frame.called_class = g.called_class.take();
        frame.declaring_class = g.declaring_class.take();
        frame.declaring_class_id = frame
            .declaring_class
            .as_deref()
            .map_or(ClassId::NONE, |c| self.class_id_of(c));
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
        frame.cold_mut().active_generator = Some(gid);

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
        if let Some((known, idx)) = self.preloaded_class(&normalize_class_name(&bp.name))
            && known != unit_id
            && idx == class_idx
            && self.same_file(known, unit_id)
        {
            self.declared_classes.insert((unit_id, class_idx));
            return Ok(());
        }
        if self.classes.contains_key(&normalize_class_name(&bp.name))
            || (unit.source_path.is_some() && is_builtin_class(&bp.name))
        {
            let name = String::from_utf8_lossy(&bp.name);
            let key = normalize_class_name(&bp.name);
            let earlier = self.declared_classes.iter().find_map(|(u, i)| {
                let unit = &self.units[u.0];
                let class = &unit.classes[*i as usize];
                let path = unit.source_path.as_ref()?;
                (normalize_class_name(&class.name) == key).then(|| {
                    format!(
                        " (previously declared in {}:{})",
                        path.display(),
                        class.line
                    )
                })
            });
            let msg = format!(
                "Cannot redeclare class {name}{}",
                earlier.unwrap_or_default()
            );
            return Err(Diagnostic::runtime_error(
                msg,
                unit.source_path.clone(),
                line,
            ));
        }

        // Ensure parent, interfaces, and traits are loaded (invoking autoload if needed).
        let wanted = bp
            .parent
            .iter()
            .map(|n| ("Class", n))
            .chain(bp.interfaces.iter().map(|n| ("Interface", n)))
            .chain(bp.traits.iter().map(|n| ("Trait", n)));
        for (what, name) in wanted {
            if !self.ensure_class_loaded(frames, name, host)? && !is_builtin_class(name) {
                let msg = format!("{what} \"{}\" not found", String::from_utf8_lossy(name));
                return Err(self.error(frames, msg));
            }
        }

        let source_path = unit.source_path.clone();
        let class_id = ClassId(self.classes_by_id.len() as u32);
        let class_name_str = PhpStr::from_slice(&bp.name);
        let mut properties: Vec<Rc<RuntimePropDef>> = Vec::new();
        let mut static_props: NameMap<Vec<u8>, RefId> = NameMap::default();
        let mut constants: NameMap<Vec<u8>, ClassConstant> = NameMap::default();
        let mut methods: NameMap<Vec<u8>, Rc<RuntimeMethodDef>> = NameMap::default();
        let mut interfaces = bp.interfaces.clone();

        // 1. Inherit from parent class.
        let mut parent_def: Option<Rc<ClassDef>> = None;
        if let Some(parent_name) = &bp.parent
            && let Some(pdef) = self.class_def(parent_name).cloned()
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
            for p in &pdef.properties {
                let hide = p.visibility == Visibility::Private
                    && !p.is_static
                    && p.key.first() != Some(&0);
                if !hide {
                    properties.push(Rc::clone(p));
                    continue;
                }
                self.heap.retain_value(&p.default_value);
                let mut own = (**p).clone();
                own.key = [b"\0".as_slice(), &p.owner_class, b"\0", &p.name].concat();
                properties.push(Rc::new(own));
            }
            // Inherited static properties share the parent's cell until redeclared.
            for (name, cell) in &pdef.static_props {
                self.heap.retain_ref(*cell);
                static_props.insert(name.clone(), *cell);
            }
            for (name, c) in &pdef.constants {
                self.heap.retain_value(&c.value);
                constants.insert(name.clone(), c.clone());
            }
            methods.extend(pdef.methods.iter().map(|(k, m)| (k.clone(), Rc::clone(m))));
            parent_def = Some(pdef);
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
            if let Some(idef) = self.class_def(&interfaces[idx]).cloned() {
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
        for r in &bp.trait_rules {
            let TraitRule::Alias {
                origin: None,
                method,
                ..
            } = r
            else {
                continue;
            };
            let mut having = bp.traits.iter().filter_map(|tr| {
                let tdef = self.class_def(tr)?;
                let m = tdef.methods.get(method)?;
                Some((
                    String::from_utf8_lossy(&tdef.name),
                    String::from_utf8_lossy(&m.name),
                ))
            });
            if let (Some((a, name)), Some((b, _))) = (having.next(), having.next()) {
                let msg = format!(
                    "An alias was defined for method {name}(), which exists in both {a} and {b}. \
                     Use {a}::{name} or {b}::{name} to resolve the ambiguity"
                );
                return Err(Diagnostic::runtime_error(msg, source_path, line));
            }
        }
        let mut from_traits: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for tr_name in &bp.traits {
            let Some(tdef) = self.class_def(tr_name).cloned() else {
                continue;
            };
            for p in &tdef.properties {
                let owned = RuntimePropDef {
                    owner_class: class_name_str.clone(),
                    owner_class_id: class_id,
                    default_value: self.own_default(&p.default_value, p.thunk.is_some()),
                    ..(**p).clone()
                };
                self.declare_property(owned, &mut properties, &mut static_props);
            }
            for (name, c) in &tdef.constants {
                let owned = ClassConstant {
                    owner_class: bp.name.clone(),
                    value: self.own_default(&c.value, c.thunk.is_some()),
                    ..c.clone()
                };
                self.declare_constant(name.clone(), owned, &mut constants);
            }
            for (k, m) in &tdef.methods {
                let excluded = bp.trait_rules.iter().any(|r| {
                    matches!(r, TraitRule::InsteadOf { method, losers, .. }
                        if method == k && losers.iter().any(|l| l.eq_ignore_ascii_case(&tdef.name)))
                });
                let mut visibility = m.visibility;
                for r in &bp.trait_rules {
                    let TraitRule::Alias {
                        origin,
                        method,
                        alias,
                        visibility: vis,
                    } = r
                    else {
                        continue;
                    };
                    if method != k
                        || origin
                            .as_ref()
                            .is_some_and(|o| !o.eq_ignore_ascii_case(&tdef.name))
                    {
                        continue;
                    }
                    match alias {
                        Some(name) => {
                            let copy = RuntimeMethodDef {
                                name: name.clone(),
                                owner_class: class_name_str.clone(),
                                owner_class_id: class_id,
                                visibility: vis.unwrap_or(m.visibility),
                                ..(**m).clone()
                            };
                            methods.insert(name.to_ascii_lowercase(), Rc::new(copy));
                        }
                        None => visibility = vis.unwrap_or(visibility),
                    }
                }
                let present = methods.contains_key(k);
                if excluded || (m.is_abstract && present) {
                    continue;
                }
                if let Some((_, other)) = from_traits.iter().find(|(name, _)| name == k)
                    && !m.is_abstract
                    && !methods.get(k).is_some_and(|e| e.is_abstract)
                    && !bp
                        .methods
                        .iter()
                        .any(|own| own.name.eq_ignore_ascii_case(k))
                {
                    let msg = format!(
                        "Trait method {}::{} has not been applied as {}::{}, because of collision with {}::{}",
                        String::from_utf8_lossy(&tdef.name),
                        String::from_utf8_lossy(&m.name),
                        String::from_utf8_lossy(&bp.name),
                        String::from_utf8_lossy(&m.name),
                        String::from_utf8_lossy(other),
                        String::from_utf8_lossy(&m.name)
                    );
                    return Err(Diagnostic::runtime_error(msg, source_path, line));
                }
                from_traits.push((k.clone(), tdef.name.to_vec()));
                let owned = RuntimeMethodDef {
                    owner_class: class_name_str.clone(),
                    owner_class_id: class_id,
                    visibility,
                    ..(**m).clone()
                };
                methods.insert(k.clone(), Rc::new(owned));
            }
        }

        // 3. Apply own properties, constants, and methods (overriding inherited/trait members).
        for p in &bp.properties {
            let thunk = p
                .default_const
                .and_then(|cid| thunk_ref(&unit, unit_id, cid));
            let default_value = match p.default_const {
                Some(_) if thunk.is_some() => Value::Ref(self.heap.alloc_ref(Value::Undefined)),
                Some(cid) => self.const_value(unit_id, cid),
                None if p.type_hint.is_some() || p.is_readonly => Value::Undefined,
                None => Value::Null,
            };
            let attributes = self.eval_attributes(unit_id, &p.attributes);
            let def = RuntimePropDef {
                name: p.name.clone(),
                key: p.name.clone(),
                owner_class: class_name_str.clone(),
                owner_class_id: class_id,
                visibility: p.visibility,
                set_visibility: p.set_visibility,
                thunk,
                is_static: p.is_static,
                is_readonly: p.is_readonly || bp.is_readonly,
                type_hint: p.type_hint.clone(),
                default_value,
                attributes,
            };
            self.declare_property(def, &mut properties, &mut static_props);
        }

        for c in &bp.constants {
            let thunk = thunk_ref(&unit, unit_id, c.value);
            let own = ClassConstant {
                visibility: c.visibility,
                owner_class: bp.name.clone(),
                value: match thunk {
                    Some(_) => Value::Ref(self.heap.alloc_ref(Value::Undefined)),
                    None => self.const_value(unit_id, c.value),
                },
                thunk,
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
                Rc::new(RuntimeMethodDef {
                    name: m.name.clone(),
                    owner_class: class_name_str.clone(),
                    owner_class_id: class_id,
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
        let mut case_thunks = Vec::new();
        if bp.kind == ClassKind::Enum {
            for ec in &bp.enum_cases {
                let thunk = ec.value.and_then(|cid| thunk_ref(&unit, unit_id, cid));
                if let Some(thunk) = thunk {
                    case_thunks.push((enum_cases.len(), thunk));
                }
                let backing_val = ec.value.map(|cid| match thunk {
                    Some(_) => Value::Null,
                    None => self.const_value(unit_id, cid),
                });
                let mut prop_order = vec![b"name".to_vec()];
                let mut props = crate::tables::PropMap::new();
                props.insert(b"name".to_vec(), Value::bytes(ec.name.clone()));
                if let Some(bv) = &backing_val {
                    prop_order.push(b"value".to_vec());
                    props.insert(b"value".to_vec(), bv.clone());
                }
                let mut inst =
                    ObjectInstance::with_dynamic_props(class_name_str.clone(), prop_order, props);
                inst.class_id = class_id;
                let oid = self.heap.alloc_object(inst);
                // Retain once for `constants` entry (`Enum::CaseName`) and keep base rc for `enum_cases`.
                self.heap.retain_object(oid);
                let case = ClassConstant {
                    visibility: Visibility::Public,
                    owner_class: bp.name.clone(),
                    value: Value::Object(oid),
                    thunk: None,
                };
                self.declare_constant(ec.name.clone(), case, &mut constants);
                enum_cases.push((ec.name.clone(), backing_val, oid));
            }
        }

        if matches!(
            bp.kind,
            ClassKind::Class | ClassKind::FinalClass | ClassKind::Enum
        ) {
            let mut missing: Vec<String> = Vec::new();
            let mut note = |m: &RuntimeMethodDef| {
                let name = format!(
                    "{}::{}",
                    String::from_utf8_lossy(&m.owner_class),
                    String::from_utf8_lossy(&m.name)
                );
                if !missing.contains(&name) {
                    missing.push(name);
                }
            };
            for m in methods.values().filter(|m| m.is_abstract) {
                note(m);
            }
            for idef in interfaces.iter().filter_map(|i| self.class_def(i)) {
                for (_, m) in idef
                    .methods
                    .iter()
                    .filter(|(k, _)| !methods.contains_key(*k))
                {
                    note(m);
                }
            }
            missing.sort_unstable();
            if !missing.is_empty() {
                let n = missing.len();
                let more = if n > 3 { ", ..." } else { "" };
                missing.truncate(3);
                let msg = format!(
                    "{} {} contains {n} abstract method{} and must therefore be declared abstract or implement the remaining method{} ({}{more})",
                    if bp.kind == ClassKind::Enum {
                        "Enum"
                    } else {
                        "Class"
                    },
                    String::from_utf8_lossy(&bp.name),
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "" } else { "s" },
                    missing.join(", ")
                );
                return Err(Diagnostic::runtime_error(msg, source_path, line));
            }
        }

        let is_throwable = interfaces
            .iter()
            .any(|i| normalize_class_name(i) == "throwable");
        let has_thunks = properties.iter().any(|p| p.thunk.is_some());
        let key = normalize_class_name(&bp.name);
        let mut ancestor_ids: Vec<ClassId> = vec![class_id];
        let mut ancestor_keys: Vec<String> = vec![key.clone()];
        let add_key = |keys: &mut Vec<String>, k: &str| {
            if !keys.iter().any(|e| e == k) {
                keys.push(k.to_string());
            }
            for &b in builtin_class_ancestors(k) {
                if !keys.iter().any(|e| e == b) {
                    keys.push(b.to_string());
                }
            }
        };
        add_key(&mut ancestor_keys, &key);
        let mut implicit_mask = 0u8;
        if let Some(pdef) = &parent_def {
            for &aid in &pdef.ancestor_ids {
                if !ancestor_ids.contains(&aid) {
                    ancestor_ids.push(aid);
                }
            }
            for ak in &pdef.ancestor_keys {
                if !ancestor_keys.iter().any(|e| e == ak) {
                    ancestor_keys.push(ak.clone());
                }
            }
            implicit_mask |= pdef.implicit_mask;
        } else if let Some(parent_name) = &bp.parent {
            add_key(&mut ancestor_keys, &normalize_class_name(parent_name));
        }
        for iface in &interfaces {
            if let Some(idef) = self.class_def(iface) {
                for &aid in &idef.ancestor_ids {
                    if !ancestor_ids.contains(&aid) {
                        ancestor_ids.push(aid);
                    }
                }
                for ak in &idef.ancestor_keys {
                    if !ancestor_keys.iter().any(|e| e == ak) {
                        ancestor_keys.push(ak.clone());
                    }
                }
            } else {
                add_key(&mut ancestor_keys, &normalize_class_name(iface));
            }
        }
        if methods.contains_key(b"__tostring".as_slice()) {
            implicit_mask |= IMPLICIT_STRINGABLE;
            add_key(&mut ancestor_keys, "stringable");
        }
        if bp.kind == ClassKind::Enum {
            implicit_mask |= IMPLICIT_UNIT_ENUM;
            add_key(&mut ancestor_keys, "unitenum");
            if bp.enum_backing.is_some() {
                implicit_mask |= IMPLICIT_BACKED_ENUM;
                add_key(&mut ancestor_keys, "backedenum");
            }
        }
        ancestor_keys.sort_unstable();
        let implicit_self = match key.as_str() {
            "stringable" => IMPLICIT_STRINGABLE,
            "unitenum" => IMPLICIT_UNIT_ENUM,
            "backedenum" => IMPLICIT_BACKED_ENUM,
            _ => 0,
        };
        let layout = Rc::new(PropLayout::build(&properties));
        self.declared_classes.insert((unit_id, class_idx));
        let cdef = Rc::new(ClassDef {
            id: class_id,
            name: class_name_str,
            kind: bp.kind,
            is_readonly: bp.is_readonly,
            has_thunks,
            is_throwable,
            parent: bp.parent.clone(),
            interfaces,
            ancestor_ids,
            ancestor_keys,
            implicit_mask,
            implicit_self,
            layout,
            properties,
            static_props,
            constants,
            methods,
            attributes,
            enum_backing: bp.enum_backing.clone(),
            enum_cases,
        });
        self.classes_by_id.push(Rc::clone(&cdef));
        self.classes.insert(key.clone(), cdef);
        // Values of enum cases may refer to constants of the enum itself.
        for (idx, thunk) in case_thunks {
            let v = self.eval_thunk(frames, thunk, Some(&bp.name), host)?;
            let mut cdef = (*self.classes[&key]).clone();
            let case = &mut cdef.enum_cases[idx];
            case.1 = Some(v.clone());
            self.heap.object_mut(case.2).set_prop(b"value".to_vec(), v);
            let cdef = Rc::new(cdef);
            self.classes_by_id[class_id.0 as usize] = Rc::clone(&cdef);
            self.classes.insert(key.clone(), cdef);
        }
        Ok(())
    }

    /// Count of its own on a member default, or a cell of its own if still to be computed.
    fn own_default(&mut self, val: &Value, lazy: bool) -> Value {
        if lazy {
            return Value::Ref(self.heap.alloc_ref(Value::Undefined));
        }
        self.heap.retain_value(val);
        val.clone()
    }

    /// Add or override a property. A static property always gets a fresh cell of its own.
    fn declare_property(
        &mut self,
        def: RuntimePropDef,
        properties: &mut Vec<Rc<RuntimePropDef>>,
        static_props: &mut NameMap<Vec<u8>, RefId>,
    ) {
        if def.is_static {
            self.heap.retain_value(&def.default_value);
            let cell = match def.default_value {
                // Shared with the default, which is computed later.
                Value::Ref(cell) => cell,
                ref v => self.heap.alloc_ref(v.clone()),
            };
            if let Some(old) = static_props.insert(def.name.clone(), cell) {
                self.heap.release_ref(old);
            }
        }
        let def = Rc::new(def);
        match properties.iter_mut().find(|e| e.key == def.key) {
            Some(existing) => *existing = def,
            None => properties.push(def),
        }
    }

    fn declare_constant(
        &mut self,
        name: Vec<u8>,
        constant: ClassConstant,
        constants: &mut NameMap<Vec<u8>, ClassConstant>,
    ) {
        if let Some(old) = constants.insert(name, constant) {
            self.heap.release_value(&old.value);
        }
    }

    pub(crate) fn eval_attributes(
        &self,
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
                    .map(|(name, c)| (name.clone(), unit_id, *c))
                    .collect(),
            })
            .collect()
    }

    /// Value of a constant expression, running its code if it has any.
    pub(crate) fn const_expr_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        cid: ConstId,
        class: Option<&[u8]>,
    ) -> Result<Value, Diagnostic> {
        match thunk_ref(&self.units[unit_id.0], unit_id, cid) {
            Some(thunk) => self.eval_thunk(frames, thunk, class, host),
            None => Ok(self.const_value(unit_id, cid)),
        }
    }

    /// Materialize a constant-pool entry as an owned value. String and array constants are built
    /// once per VM and then shared copy-on-write.
    pub(crate) fn const_value(&mut self, unit_id: UnitId, cid: ConstId) -> Value {
        match &self.units[unit_id.0].constants[cid.0 as usize] {
            Constant::Null => return Value::Null,
            Constant::Bool(b) => return Value::Bool(*b),
            Constant::Int(i) => return Value::Int(*i),
            Constant::Float(f) => return Value::Float(*f),
            Constant::Bytes(_) => {
                let table = &mut self.const_strings[unit_id.0];
                let idx = cid.0 as usize;
                if idx >= table.len() {
                    table.resize(idx + 1, None);
                }
                if let Some(cached) = &table[idx] {
                    return Value::Bytes(cached.clone());
                }
                let Constant::Bytes(b) = &self.units[unit_id.0].constants[idx] else {
                    unreachable!();
                };
                let s = PhpStr::from_slice(b);
                table[idx] = Some(s.clone());
                return Value::Bytes(s);
            }
            Constant::Thunk(_) => return Value::Undefined,
            Constant::Array(_) => {}
        }
        let unit = Arc::clone(&self.units[unit_id.0]);
        let constant = &unit.constants[cid.0 as usize];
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

    /// Whether a class exists without autoloading, declaring it if it is one of the prelude's.
    pub(crate) fn load_builtin_class(&mut self, key: &str, host: &mut dyn Host) -> bool {
        if self.classes.contains_key(key) {
            return true;
        }
        let Some(file) = crate::prelude::file_of(key) else {
            return false;
        };
        let unit = match self.prelude_units[file] {
            Some(unit) => unit,
            None => {
                let unit = UnitId(self.units.len());
                self.units.push(crate::prelude::program(file));
                self.const_strings.push(Vec::new());
                self.prelude_units[file] = Some(unit);
                unit
            }
        };
        let idx = crate::prelude::class_index(&self.units[unit.0], key).expect("indexed class");
        if let Err(diag) = self.register_class(&mut Vec::new(), unit, idx, host, None) {
            unreachable!("built-in class {key}: {}", diag.message);
        }
        true
    }

    pub(crate) fn ensure_class_loaded(
        &mut self,
        frames: &mut Vec<CallFrame>,
        class_name: &[u8],
        host: &mut dyn Host,
    ) -> Result<bool, Diagnostic> {
        let key = normalize_class_name(class_name);
        if self.load_builtin_class(&key, host) || self.load_preloaded_class(frames, &key, host)? {
            return Ok(true);
        }
        let class_name = class_name.strip_prefix(b"\\").unwrap_or(class_name);
        if !is_class_name(class_name) {
            return Ok(false);
        }
        let loaders = self.autoloaders.clone();
        for cb in &loaders {
            self.heap.retain_value(cb);
        }
        for cb in loaders {
            let ret = self.invoke_callable_returning_value(
                frames,
                cb,
                vec![Value::bytes(class_name.to_vec())],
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
                let declaring_class_id = c
                    .declaring_class
                    .as_deref()
                    .map_or(ClassId::NONE, |d| self.class_id_of(d));
                let callee = Callee {
                    func_ref: c.func_ref,
                    closure: Some(cid),
                    this_obj: c.bound_this,
                    called_class: c.called_class.clone(),
                    declaring_class: c.declaring_class.clone(),
                    declaring_class_id,
                    new_instance: None,
                };
                return Ok(Ok(match &c.native {
                    None => ResolvedCallable::User(callee),
                    Some(NativeCallable::Function(name)) => ResolvedCallable::Builtin(name.clone()),
                    Some(NativeCallable::Magic(method)) => {
                        ResolvedCallable::Magic(callee, method.clone())
                    }
                }));
            }
            Value::Bytes(name) => {
                let clean = name.strip_prefix(b"\\").unwrap_or(&name);
                match clean.windows(2).position(|w| w == b"::") {
                    Some(pos) => (
                        Value::bytes(clean[..pos].to_vec()),
                        clean[pos + 2..].to_vec(),
                    ),
                    None => {
                        let user = self.user_function(&clean.to_ascii_lowercase());
                        return Ok(Ok(match user {
                            Some(f) => ResolvedCallable::User(Callee::function(f)),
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
                let canonical = self
                    .class_def(&resolved)
                    .map_or_else(|| PhpStr::new(resolved), |c| c.name.clone());
                (None, canonical)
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
            let callee = Callee::method(&m, this_obj.filter(|_| !m.is_static), cname);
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
        let args = args.into_iter().map(|v| (None, v)).collect();
        self.invoke_callable_named(frames, callee, args, host)
    }

    /// As [`Self::invoke_callable_returning_value`], with the names of named arguments.
    pub(crate) fn invoke_callable_named(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Value,
        args: Vec<(Option<Vec<u8>>, Value)>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let resolved = match self.resolve_callable(frames, &callee, host) {
            Ok(r) => r,
            Err(diag) => {
                self.release_all(args.into_iter().map(|(_, v)| v));
                self.heap.release_value(&callee);
                return Err(diag);
            }
        };
        let result = match resolved {
            Ok(ResolvedCallable::User(target)) => self.invoke_named(frames, target, args, host),
            Ok(ResolvedCallable::Magic(target, mname)) => {
                let mut packed = PhpArray::new();
                for (name, v) in args {
                    match name {
                        Some(name) => drop(packed.insert(ArrayKey::bytes(name), v)),
                        None => drop(packed.push(v)),
                    }
                }
                let packed = Value::Array(self.heap.alloc_array(packed));
                self.invoke_callee(frames, target, vec![Value::bytes(mname), packed], host)
            }
            Ok(ResolvedCallable::Builtin(name)) => {
                match crate::native::place_named_args(&name, args) {
                    Ok(args) => self.invoke_builtin_with_values(frames, &name, args, host),
                    Err((msg, args)) => {
                        self.release_all(args);
                        Err(self.error(frames, msg))
                    }
                }
            }
            Err(reason) => {
                self.release_all(args.into_iter().map(|(_, v)| v));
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
        let (unit_id, line) = self.current_site(frames);
        let outcome = self.with_staged_args(frames, args, |vm, frames, spec| {
            if let Some(f) = frames.last_mut() {
                f.cold_mut().native_name = Some(name.to_vec());
            }
            let done = vm
                .try_invoke_builtin(name, spec, frames, host, unit_id, line)
                .inspect_err(|_| vm.note_fatal(frames))?;
            if let BuiltinOutcome::Throw(exc) = &done {
                vm.locate_throwable(frames, *exc);
            }
            Ok(done)
        });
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
                let name = &self.chunk(f.func_ref).fn_names[*name as usize];
                let name = name.fallback.as_ref().unwrap_or(&name.display);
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
        let args = args.into_iter().map(|v| (None, v)).collect();
        self.invoke_named(frames, callee, args, host)
    }

    fn invoke_named(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callee: Callee,
        args: Vec<(Option<Vec<u8>>, Value)>,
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
        let mut bound = match self.bind_values(chunk, args) {
            Ok(b) => b,
            Err(msg) => {
                let exc = self.reject_call(callee.new_instance, b"Error", msg, &site);
                return Err(self.raise(exc));
            }
        };
        if let Err(diag) = self.soften_args(frames, host, chunk, &mut bound, false) {
            self.release_bound_args(bound);
            self.abandon_instance(callee.new_instance);
            return Err(diag);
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
    pub(crate) fn allocate_instance(&mut self, cdef: &ClassDef) -> ObjectId {
        let slots = if cdef.layout.all_scalar_defaults {
            cdef.layout.default_slots.clone()
        } else {
            let mut s = Vec::with_capacity(cdef.layout.props.len());
            for p in &cdef.layout.props {
                s.push(Some(self.heap.clone_deref(&p.default_value)));
            }
            s
        };
        self.heap.alloc_object(ObjectInstance {
            class_id: cdef.id,
            class_name: cdef.name.clone(),
            layout: Some(Rc::clone(&cdef.layout)),
            slots,
            dynamic: None,
            destroyed: false,
        })
    }

    /// Create an object without running its constructor.
    pub(crate) fn instantiate_bare(
        &mut self,
        class_name: &[u8],
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<(Rc<ClassDef>, ObjectId), Diagnostic> {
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
            return Err(self.raise_error(frames, b"Error", msg));
        }
        let cdef = Rc::clone(&self.classes[&key]);
        self.resolve_class_thunks(frames, &cdef, host)?;
        let oid = self.allocate_instance(&cdef);
        if cdef.is_throwable {
            self.locate_throwable(frames, oid);
        }
        Ok((cdef, oid))
    }

    /// Create an object, with arguments that may be named.
    pub(crate) fn instantiate_named(
        &mut self,
        class_name: &[u8],
        args: Vec<(Option<Vec<u8>>, Value)>,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let (cdef, oid) = match self.instantiate_bare(class_name, frames, host) {
            Ok(made) => made,
            Err(diag) => {
                self.release_all(args.into_iter().map(|(_, v)| v));
                return Err(diag);
            }
        };
        let Some(ctor) = cdef.methods.get(b"__construct".as_slice()) else {
            self.release_all(args.into_iter().map(|(_, v)| v));
            return Ok(Value::Object(oid));
        };
        let callee = Callee {
            new_instance: Some(NewInstance {
                oid,
                is_clone: false,
            }),
            ..Callee::method(ctor, Some(oid), cdef.name.clone())
        };
        self.invoke_named(frames, callee, args, host)
    }

    pub(crate) fn invoke_method_returning_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        method: Rc<RuntimeMethodDef>,
        oid: Option<ObjectId>,
        called_class: impl Into<PhpStr>,
        args: Vec<Value>,
        host: &mut dyn Host,
    ) -> Result<Value, Diagnostic> {
        let callee = Callee::method(&method, oid, called_class.into());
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
                .and_then(|f| f.declaring_class.as_ref().map(|s| s.to_vec()))
                .unwrap_or_else(|| raw.to_vec());
        }
        if raw.eq_ignore_ascii_case(b"static") {
            return frames
                .last()
                .and_then(|f| f.called_class.as_ref().map(|s| s.to_vec()))
                .unwrap_or_else(|| raw.to_vec());
        }
        if raw.eq_ignore_ascii_case(b"parent")
            && let Some(decl) = frames.last().and_then(|f| f.declaring_class.as_ref())
            && let Some(cdef) = self.class_def(decl)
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

    pub(crate) fn find_prop_def(&self, ckey: &str, prop_name: &[u8]) -> Option<Rc<RuntimePropDef>> {
        let cdef = self.classes.get(ckey)?;
        cdef.properties.iter().find(|p| p.key == prop_name).cloned()
    }

    /// Look up a method by normalized class name and lowercase method name.
    pub(crate) fn find_method(&self, ckey: &str, mlower: &[u8]) -> Option<Rc<RuntimeMethodDef>> {
        self.classes.get(ckey)?.methods.get(mlower).cloned()
    }

    #[inline]
    pub(crate) fn class_id_of(&self, name: &[u8]) -> ClassId {
        self.class_def(name).map_or(ClassId::NONE, |c| c.id)
    }

    #[inline]
    pub(crate) fn class_is_instance_of_id(&self, actual: ClassId, target: ClassId) -> bool {
        if actual == target {
            return true;
        }
        let actual_def = &self.classes_by_id[actual.0 as usize];
        if actual_def.ancestor_ids.contains(&target) {
            return true;
        }
        let target_def = &self.classes_by_id[target.0 as usize];
        (actual_def.implicit_mask & target_def.implicit_self) != 0
    }

    #[inline]
    pub(crate) fn can_access_member(
        &self,
        frames: &[CallFrame],
        owner_id: ClassId,
        owner_class: &[u8],
        vis: Visibility,
    ) -> bool {
        match vis {
            Visibility::Public => true,
            Visibility::Private => {
                let Some(f) = frames.last() else {
                    return false;
                };
                if owner_id != ClassId::NONE && f.declaring_class_id != ClassId::NONE {
                    f.declaring_class_id == owner_id
                } else {
                    f.declaring_class
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(owner_class))
                }
            }
            Visibility::Protected => {
                let Some(f) = frames.last() else {
                    return false;
                };
                if owner_id != ClassId::NONE && f.declaring_class_id != ClassId::NONE {
                    let cur = f.declaring_class_id;
                    cur == owner_id
                        || self.class_is_instance_of_id(cur, owner_id)
                        || self.class_is_instance_of_id(owner_id, cur)
                } else {
                    f.declaring_class.as_deref().is_some_and(|cur| {
                        self.class_is_instance_of(cur, owner_class)
                            || self.class_is_instance_of(owner_class, cur)
                    })
                }
            }
        }
    }

    pub(crate) fn can_access(
        &self,
        frames: &[CallFrame],
        owner_class: &[u8],
        vis: Visibility,
    ) -> bool {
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
    ) -> Result<(RefId, Rc<RuntimePropDef>), String> {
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
        Ok((*cell, Rc::clone(pdef)))
    }

    /// Cell and declaration of the static property an instruction names.
    fn static_prop(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        class: NameRef,
        prop: NameRef,
        host: &mut dyn Host,
    ) -> Result<(RefId, Rc<RuntimePropDef>), Diagnostic> {
        let name = self.name_bytes(frames, at.unit, prop, host)?;
        let (_, class) = self.class_target(frames, at, class)?;
        let loaded = self.ensure_class_loaded(frames, &class, host)?;
        if let Some(cdef) = self.class_def(&class).cloned() {
            self.resolve_class_thunks(frames, &cdef, host)?;
        }
        self.lookup_static_prop(frames, &class, &name, loaded)
            .map_err(|msg| self.error(frames, msg))
    }

    /// Find a class constant (borrowed count), or explain why it cannot be used.
    fn lookup_class_const(
        &self,
        frames: &[CallFrame],
        class: &[u8],
        name: &[u8],
        loaded: bool,
    ) -> Result<ClassConstant, String> {
        let kname = String::from_utf8_lossy(name);
        let cdef = match self.class_def(class) {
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
        Ok(c.clone())
    }

    fn builtin_class_const(&self, class: &[u8], name: &[u8]) -> Option<Value> {
        match normalize_class_name(class).as_str() {
            "pdo" => self.pdo_class_const(name),
            _ => None,
        }
    }

    /// `static $var` cell of the running function: per closure object, else per function (and per
    /// using class for trait methods).
    fn static_var_cell(&mut self, frames: &[CallFrame], func_ref: FuncRef, index: u32) -> RefId {
        let f = frames.last().expect("active frame");
        if let Some(cell) = f.closure_statics().get(index as usize) {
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
    /// A loaded class by its name in any spelling.
    pub(crate) fn class_def(&self, name: &[u8]) -> Option<&Rc<ClassDef>> {
        let name = name.strip_prefix(b"\\").unwrap_or(name);
        let mut lower = [0; 96];
        if let Some(lower) = lower.get_mut(..name.len()) {
            lower.copy_from_slice(name);
            lower.make_ascii_lowercase();
            if let Ok(key) = std::str::from_utf8(lower) {
                return self.classes.get(key);
            }
        }
        self.classes.get(&normalize_class_name(name))
    }

    fn canonical_class_key(&self, name: &[u8]) -> String {
        let key = normalize_class_name(name);
        match self.classes.get(&key) {
            Some(c) => normalize_class_name(&c.name),
            None => key,
        }
    }

    /// Value of a global constant. Borrowed.
    pub(crate) fn constant(&self, name: &[u8]) -> Option<Value> {
        let own = self.constants.get(name).cloned();
        own.or_else(|| crate::constants::predefined(name))
    }

    fn is_throwable_class(&self, class_name: &[u8]) -> bool {
        self.class_is_instance_of(class_name, b"Throwable")
    }

    pub(crate) fn class_is_instance_of(&self, actual: &[u8], target: &[u8]) -> bool {
        if actual.eq_ignore_ascii_case(target) {
            return true;
        }
        if let Some(actual_def) = self.class_def(actual) {
            if let Some(target_def) = self.class_def(target) {
                return actual_def.id == target_def.id
                    || actual_def.ancestor_ids.contains(&target_def.id)
                    || (actual_def.implicit_mask & target_def.implicit_self) != 0;
            }
            let target_clean = target.strip_prefix(b"\\").unwrap_or(target);
            let mut lower = [0u8; 96];
            if let Some(buf) = lower.get_mut(..target_clean.len()) {
                buf.copy_from_slice(target_clean);
                buf.make_ascii_lowercase();
                if let Ok(key) = std::str::from_utf8(buf) {
                    return actual_def
                        .ancestor_keys
                        .binary_search_by(|k| k.as_str().cmp(key))
                        .is_ok();
                }
            }
            let key = normalize_class_name(target_clean);
            return actual_def.ancestor_keys.binary_search(&key).is_ok();
        }
        let target_key = self.canonical_class_key(target);
        let cur_key = self.canonical_class_key(actual);
        cur_key == target_key || builtin_class_ancestors(&cur_key).contains(&&*target_key)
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
                .and_then(|d| self.class_def(d))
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
            Value::Closure(_) => builtin("Closure"),
            Value::Generator(_) => builtin("Generator"),
            Value::WeakRef(_) => builtin("WeakReference"),
            _ => false,
        }
    }

    /// Whether a value satisfies the `callable` type. Unknown plain function names are accepted
    /// (built-ins have no registry) and fail when called.
    pub(crate) fn is_callable_value(&self, val: &Value) -> bool {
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
                        .and_then(|d| self.class_def(d))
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
        if let Some(Value::Ref(rid)) = inst.get_prop(&name) {
            let rid = *rid;
            self.heap.set_ref_val(rid, val);
            return;
        }
        if let Some(old) = inst.set_prop(name, val) {
            self.heap.release_value(&old);
        }
    }

    // --- Operators needing VM services ---

    /// `$a + $b` on two arrays: left operand's entries win, right operand's new keys are appended.
    fn array_union(
        &mut self,
        frames: &[CallFrame],
        lhs: Reg,
        rhs: Reg,
    ) -> Result<Option<Value>, Diagnostic> {
        let regs = &frames.last().unwrap().regs;
        let (Value::Array(l), Value::Array(r)) = (
            self.heap.deref_value(&regs[lhs.0 as usize]),
            self.heap.deref_value(&regs[rhs.0 as usize]),
        ) else {
            return Ok(None);
        };
        let (l, r) = (*l, *r);
        let mut needed = if self.heap.array_refcount(l) > 1 {
            self.array_copy_bytes(l)
        } else {
            0
        };
        {
            let left = self.heap.array(l);
            for (k, _) in self.heap.array(r).iter() {
                if left.get(&k).is_none() {
                    needed = needed.saturating_add(crate::budget::ELEMENT);
                }
            }
        }
        self.reserve_memory(frames, needed)?;
        self.heap.retain_array(l);
        let missing: Vec<(ArrayKey, Value)> = {
            let left = self.heap.array(l);
            self.heap
                .array(r)
                .iter_cloned()
                .filter(|(k, _)| left.get(k).is_none())
                .collect()
        };
        if missing.is_empty() {
            return Ok(Some(Value::Array(l)));
        }
        let out = self.heap.separate_array(l);
        for (k, v) in missing {
            let v = self.heap.clone_deref(&v);
            self.heap.array_mut(out).insert(k, v);
        }
        Ok(Some(Value::Array(out)))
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
    /// Returns a shared `PhpStr` without copying when `val` is already a string.
    pub(crate) fn stringify_php(
        &mut self,
        frames: &mut Vec<CallFrame>,
        val: Value,
        host: &mut dyn Host,
    ) -> Result<PhpStr, Diagnostic> {
        let bytes = match val {
            Value::Bytes(b) => return Ok(b),
            other => self.stringify(frames, other, host)?,
        };
        Ok(PhpStr::new(bytes))
    }

    /// String conversion of an owned value, calling `__toString()` on objects.
    pub(crate) fn stringify(
        &mut self,
        frames: &mut Vec<CallFrame>,
        val: Value,
        host: &mut dyn Host,
    ) -> Result<Vec<u8>, Diagnostic> {
        let bytes = match val {
            Value::Bytes(b) => return Ok(b.into_vec()),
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
            Value::Array(id) => {
                let msg = "Array to string conversion".to_string();
                self.notice(frames, host, E_WARNING, msg);
                self.heap.release_array(id);
                b"Array".to_vec()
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
        let mut val = val;
        let mut hops = 0;
        while let Value::Object(oid) = val {
            let cname = self.heap.object(oid).class_name.clone();
            let ckey = normalize_class_name(&cname);
            let Some(m) = self.find_method(&ckey, b"getiterator") else {
                break;
            };
            if hops >= self.max_native_depth {
                self.heap.release_object(oid);
                return Err(Diagnostic::limit_exceeded(format!(
                    "Maximum nesting depth of getIterator() ({hops}) exceeded"
                )));
            }
            hops += 1;
            let it =
                self.invoke_method_returning_value(frames, m, Some(oid), cname, Vec::new(), host);
            self.heap.release_object(oid);
            val = it?;
        }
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
                if let Some(items) = self.builtin_iteration_items(oid, &ckey) {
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
                    for (k, v) in snap.iter_props() {
                        let def = self.find_prop_def(&ckey, k);
                        let visible = def
                            .as_ref()
                            .is_none_or(|p| self.can_access(frames, &p.owner_class, p.visibility));
                        if visible && !matches!(v, Value::Undefined) {
                            let cv = self.heap.clone_deref(v);
                            let name = def.map_or_else(|| k.to_vec(), |d| d.name.clone());
                            arr.insert(ArrayKey::from_value(&Value::bytes(name)), cv);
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
        (ckey == "pdostatement").then(|| self.pdo_statement_rows(oid))
    }

    /// Step the innermost array `foreach`, returning the array and entry position to bind.
    fn advance_foreach_array(&mut self, frames: &mut [CallFrame]) -> Option<(ArrayId, usize)> {
        let state = frames
            .last_mut()?
            .cold
            .as_deref_mut()?
            .foreach_stack
            .last_mut()?;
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
        let idx = self.heap.array(array_id).next_live(*pos)?;
        *pos = idx + 1;
        Some((array_id, idx))
    }

    /// Read the file named by an `include`-family statement.
    /// Start running a file in the variable scope of the innermost frame.
    fn push_include(
        &mut self,
        frames: &mut Vec<CallFrame>,
        prog: Arc<Program>,
        dst: Reg,
        kind: IncludeKind,
        host: &mut dyn Host,
    ) -> Result<(), Diagnostic> {
        let new_unit = self.load_unit(prog)?;
        self.report_deprecations(new_unit, host);
        let new_ref = FuncRef {
            unit: new_unit,
            func: FuncId(0),
        };
        let new_code = Arc::clone(&self.units[new_unit.0]);
        let new_chunk = &new_code.functions[0];
        let mut new_regs = vec![Value::Undefined; new_chunk.register_count as usize];
        // Share caller's variable scope (unwrapping nested includes to the enclosing scope).
        let mut scope_idx = frames.len() - 1;
        while scope_idx > 0 && frames[scope_idx].shares_scope {
            scope_idx -= 1;
        }
        let caller_this = self.current_this_object(frames);
        let caller_called = frames.last().and_then(|f| f.called_class.clone());
        let caller_declaring = frames.last().and_then(|f| f.declaring_class.clone());
        let caller_declaring_id = frames
            .last()
            .map_or(ClassId::NONE, |f| f.declaring_class_id);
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
        self.hoist_classes(frames, new_unit, host)?;
        self.bind_frame_superglobals(new_ref, &mut new_regs, false);
        let mut frame = CallFrame::new(new_ref, new_regs);
        frame.return_dst = Some(dst);
        // Without `return`, a file yields 1 and evaluated code null.
        frame.is_include = kind != IncludeKind::Eval;
        frame.shares_scope = true;
        frame.called_class = caller_called;
        frame.declaring_class = caller_declaring;
        frame.declaring_class_id = caller_declaring_id;
        self.push_frame(frames, frame);
        Ok(())
    }

    /// Clear the per-request include-directory resolution cache after any filesystem mutation.
    #[inline]
    pub(crate) fn invalidate_path_cache(&mut self) {
        self.resolved_dirs.clear();
    }

    /// Canonicalize an include path, reusing canonical parent directories within this request.
    fn canonicalize_include(&mut self, path: &Path) -> PathBuf {
        if path.is_absolute()
            && let (Some(parent), Some(fname)) = (path.parent(), path.file_name())
            && matches!(
                path.components().next_back(),
                Some(std::path::Component::Normal(_))
            )
        {
            let canon_dir = if let Some(cached) = self.resolved_dirs.get(parent) {
                Some(cached.clone())
            } else if let Ok(canon) = fs::canonicalize(parent) {
                if self.resolved_dirs.len() < 512 {
                    self.resolved_dirs
                        .insert(parent.to_path_buf(), canon.clone());
                }
                Some(canon)
            } else {
                None
            };
            if let Some(dir) = canon_dir {
                let candidate = dir.join(fname);
                if let Ok(meta) = fs::symlink_metadata(&candidate)
                    && !meta.file_type().is_symlink()
                {
                    return candidate;
                }
            }
        }
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn load_include(
        &mut self,
        frames: &[CallFrame],
        raw: &str,
        kind: IncludeKind,
        unit_id: UnitId,
        line: Option<u32>,
        host: &mut dyn Host,
    ) -> Result<Loaded, Diagnostic> {
        let resolved = self.resolve_include_path(unit_id, raw);
        let canonical = self.canonicalize_include(&resolved);
        let once = matches!(kind, IncludeKind::IncludeOnce | IncludeKind::RequireOnce);
        if once && self.included_files.contains(&canonical) {
            return Ok(Loaded::Value(Value::Bool(true)));
        }
        self.note_dependency(&resolved);
        if let Some(dir) = self.units[unit_id.0]
            .source_path
            .as_deref()
            .and_then(Path::parent)
        {
            // Would be found first if it existed.
            self.note_dependency(&dir.join(raw));
        }
        let err = match self.load_code(&canonical) {
            Ok(compiled) => return Ok(Loaded::Code(compiled)),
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
            let msg = format!("Failed opening required '{raw}' (include_path='.:')");
            let exc = self.alloc_exc(b"Error", msg, unit_id, line);
            self.locate_throwable(frames, exc);
            return Err(self.raise(exc));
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
        if let Some(rid) = frames[frame_idx].extra_vars().and_then(|ev| ev.get(name)) {
            self.heap.retain_ref(rid);
            return rid;
        }
        let rid = self.heap.alloc_ref(Value::Undefined);
        frames[frame_idx].cold_mut().extra_vars.insert(name, rid);
        self.heap.retain_ref(rid);
        rid
    }

    /// Borrow a register/argument `Vec<Value>` from the bounded per-VM pool, resized to `len`
    /// filled with `Value::Undefined`.
    #[inline]
    pub(crate) fn take_reg_vec(&mut self, len: usize) -> Vec<Value> {
        if let Some(mut v) = self.free_reg_vecs.pop() {
            v.clear();
            v.resize(len, Value::Undefined);
            v
        } else if len == 0 {
            Vec::new()
        } else {
            vec![Value::Undefined; len]
        }
    }

    /// Bytes held in internal VM caches and reusable freelists (excluded from
    /// `memory_get_usage(false)`, included in `memory_get_usage(true)` and `memory_limit`).
    pub(crate) fn internal_cache_bytes(&self) -> usize {
        let mut bytes = self.free_reg_vecs.capacity() * std::mem::size_of::<Vec<Value>>();
        for v in &self.free_reg_vecs {
            bytes += v.capacity() * std::mem::size_of::<Value>();
        }
        bytes += self.const_strings.capacity() * std::mem::size_of::<Vec<Option<PhpStr>>>();
        for table in &self.const_strings {
            bytes += table.capacity() * std::mem::size_of::<Option<PhpStr>>();
            for entry in table.iter().flatten() {
                if entry.len() > 1 {
                    // `RcInner<Vec<u8>>` header (two `usize` refcounts + `Vec<u8>`) plus buffer.
                    bytes += 2 * std::mem::size_of::<usize>()
                        + std::mem::size_of::<Vec<u8>>()
                        + entry.capacity();
                }
            }
        }
        bytes += self.prop_ic.capacity() * std::mem::size_of::<PropIcEntry>();
        bytes += self.method_ic.capacity() * std::mem::size_of::<MethodIcEntry>();
        bytes += self.static_ic.capacity() * std::mem::size_of::<StaticIcEntry>();
        bytes += self.call_ic.capacity() * std::mem::size_of::<CallIcEntry>();
        bytes += self.new_ic.capacity() * std::mem::size_of::<NewIcEntry>();
        bytes += self.instof_ic.capacity() * std::mem::size_of::<InstOfIcEntry>();
        bytes
    }

    /// Release all heap handles in `regs` and return the buffer to the bounded pool if small.
    #[inline]
    pub(crate) fn recycle_reg_vec(&mut self, mut regs: Vec<Value>) {
        for v in regs.drain(..) {
            if v.is_heap_handle() {
                self.heap.release_value(&v);
            }
        }
        if self.free_reg_vecs.len() < MAX_FREE_REG_VECS
            && regs.capacity() > 0
            && regs.capacity() <= MAX_POOLED_REGS
        {
            self.free_reg_vecs.push(regs);
        }
    }

    /// Release everything a popped frame still owns. Frames that completed normally have already
    /// handed over their generator and constructed object.
    fn release_frame(&mut self, frame: CallFrame) {
        self.recycle_reg_vec(frame.regs);
        if let Some(inst) = frame.ctor_return_obj {
            if !inst.is_clone {
                self.heap.suppress_destructor(inst.oid);
            }
            self.heap.release_object(inst.oid);
        }
        let Some(cold) = frame.cold else {
            return;
        };
        for fs in cold.foreach_stack.into_iter().rev() {
            self.heap.release_value(&fs.handle());
        }
        for v in cold.finally_stack.iter().filter_map(PendingAction::handle) {
            self.heap.release_value(&v);
        }
        self.release_all(cold.extra_args);
        for cell in cold.closure_statics {
            self.heap.release_ref(cell);
        }
        for (_, cell) in cold.extra_vars.ordered() {
            self.heap.release_ref(cell);
        }
        if let Some(gid) = cold.active_generator
            && self.heap.is_generator_live(gid)
        {
            self.heap.generator_mut(gid).status = GeneratorStatus::Closed;
        }
    }

    /// Consume a temporary.
    pub(crate) fn take_temp(&mut self, frames: &mut [CallFrame], reg: Reg) -> Value {
        let slot = &mut frames.last_mut().unwrap().regs[reg.0 as usize];
        match std::mem::replace(slot, Value::Undefined) {
            Value::Undefined => Value::Null,
            r @ Value::Ref(_) => {
                let v = self.heap.clone_deref(&r);
                self.heap.release_value(&r);
                match v {
                    Value::Undefined => Value::Null,
                    v => v,
                }
            }
            v => v,
        }
    }

    /// Value of a variable about to be indexed. Strings are moved out rather than copied;
    /// `return_container` puts them back.
    fn borrow_container(&mut self, frames: &mut [CallFrame], reg: Reg) -> Value {
        let slot = &mut frames.last_mut().unwrap().regs[reg.0 as usize];
        match slot {
            Value::Bytes(_) => std::mem::replace(slot, Value::Undefined),
            Value::Ref(rid) if matches!(self.heap.ref_val(*rid), Value::Bytes(_)) => {
                self.heap.take_ref_val(*rid)
            }
            v => {
                let v = v.clone();
                self.heap.clone_deref(&v)
            }
        }
    }

    fn return_container(&mut self, frames: &mut [CallFrame], reg: Reg, taken: bool, val: Value) {
        if taken || !matches!(val, Value::Bytes(_)) {
            self.heap.release_value(&val);
            return;
        }
        self.assign_var_slot(frames, reg, val);
    }

    /// Array literal under construction.
    fn literal_array(&self, frames: &[CallFrame], reg: Reg) -> ArrayId {
        match self
            .heap
            .deref_value(&frames.last().unwrap().regs[reg.0 as usize])
        {
            Value::Array(id) => *id,
            _ => unreachable!("array literals start with NewArray"),
        }
    }

    fn is_iterable(&self, val: &Value) -> bool {
        match val {
            Value::Array(_) | Value::Generator(_) => true,
            Value::Object(oid) => {
                self.class_is_instance_of(&self.heap.object(*oid).class_name, b"Traversable")
            }
            _ => false,
        }
    }

    /// Properties of an object as an `(array)` cast shows them: names of non-public ones are
    /// prefixed with their class or `*` between NUL bytes.
    pub(crate) fn mangled_properties(&mut self, oid: ObjectId) -> PhpArray {
        let object = self.heap.object(oid).clone();
        let class = self.class_def(&object.class_name).cloned();
        let mut arr = PhpArray::new();
        let view = self.date_view(oid);
        for (key, value) in object.iter_props() {
            if view.is_some() && crate::date::is_state(&object, key) {
                continue;
            }
            if matches!(value, Value::Undefined) {
                continue;
            }
            let def = class
                .as_ref()
                .and_then(|c| c.properties.iter().find(|p| p.key == key));
            let owner: Option<&[u8]> = match def {
                Some(d) if d.visibility == Visibility::Private => Some(&d.owner_class),
                Some(d) if d.visibility == Visibility::Protected => Some(b"*"),
                _ => None,
            };
            let name = match owner {
                Some(owner) => [
                    b"\0".as_slice(),
                    owner,
                    b"\0",
                    def.map_or(key, |d| &d.name[..]),
                ]
                .concat(),
                None => key.to_vec(),
            };
            let value = self.heap.clone_deref(value);
            arr.insert(ArrayKey::from_value(&Value::bytes(name)), value);
        }
        for (name, value) in view.into_iter().flatten() {
            arr.insert(ArrayKey::bytes(name), value);
        }
        arr
    }

    /// What PHP shows of a date object in place of its private state.
    pub(crate) fn date_view(&self, oid: ObjectId) -> Option<Vec<(Vec<u8>, Value)>> {
        let class = &self.heap.object(oid).class_name;
        let is_date = [&b"DateTimeInterface"[..], b"DateTimeZone", b"DateInterval"]
            .iter()
            .any(|c| self.class_is_instance_of(class, c));
        is_date
            .then(|| crate::date::view(self.heap.object(oid)))
            .flatten()
    }

    /// Array of references to the properties of an object visible from the current scope.
    pub(crate) fn property_references(&mut self, frames: &[CallFrame], oid: ObjectId) -> Value {
        let ckey = normalize_class_name(&self.heap.object(oid).class_name);
        let mut arr = PhpArray::new();
        for key in self.heap.object(oid).prop_keys() {
            let def = self.find_prop_def(&ckey, &key);
            let visible = def
                .as_ref()
                .is_none_or(|p| self.can_access(frames, &p.owner_class, p.visibility));
            let cur = self.heap.object(oid).get_prop(&key).cloned();
            let rid = match cur {
                _ if !visible => continue,
                None | Some(Value::Undefined) => continue,
                Some(Value::Ref(rid)) => rid,
                Some(v) => {
                    let rid = self.heap.alloc_ref(v);
                    self.heap
                        .object_mut(oid)
                        .set_prop(key.clone(), Value::Ref(rid));
                    rid
                }
            };
            self.heap.retain_ref(rid);
            let name = def.map_or(key, |d| d.name.clone());
            arr.insert(ArrayKey::from_value(&Value::bytes(name)), Value::Ref(rid));
        }
        Value::Array(self.heap.alloc_array(arr))
    }

    fn var_slot(&self, func: FuncRef, name: &[u8]) -> Option<Reg> {
        let slots = &self.chunk(func).var_slots;
        slots.iter().find(|(n, _)| n == name).map(|(_, r)| *r)
    }

    /// Frame whose variable table holds `name`: included files share that of the includer.
    fn scope_of(&self, frames: &[CallFrame], name: &[u8]) -> usize {
        let mut idx = frames.len() - 1;
        while idx > 0
            && (frames[idx].is_scratch || frames[idx].shares_scope)
            && (frames[idx].is_scratch || self.var_slot(frames[idx].func_ref, name).is_none())
        {
            idx -= 1;
        }
        idx
    }

    /// Current value of a variable by name, owned; `Undefined` if there is none.
    pub(crate) fn find_var(&mut self, frames: &[CallFrame], name: &[u8]) -> Value {
        if let Some(&cell) = self.superglobals.get(name) {
            self.note_request_data();
            return self.heap.clone_deref(&Value::Ref(cell));
        }
        if name == b"this" {
            let this = self.current_this_object(frames);
            return match this {
                Some(oid) => {
                    self.heap.retain_object(oid);
                    Value::Object(oid)
                }
                None => Value::Undefined,
            };
        }
        let f = &frames[self.scope_of(frames, name)];
        let raw = match self.var_slot(f.func_ref, name) {
            Some(r) => f.regs[r.0 as usize].clone(),
            None => match f.extra_vars().and_then(|ev| ev.get(name)) {
                Some(cell) => Value::Ref(cell),
                None => return Value::Undefined,
            },
        };
        self.heap.clone_deref(&raw)
    }

    #[inline]
    fn check_defined(&mut self, frames: &[CallFrame], host: &mut dyn Host, slot: Reg) {
        if matches!(
            self.heap
                .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
            Value::Undefined
        ) {
            self.warn_undefined(frames, host, slot);
        }
    }

    /// Like [`Self::check_defined`], also running any registered error handler before an
    /// instruction that might otherwise throw a type/value error first (e.g. `Return`).
    /// Returns `Ok(true)` if the error handler called `exit()`.
    #[inline]
    fn check_defined_deliver(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        slot: Reg,
    ) -> Result<bool, Diagnostic> {
        if matches!(
            self.heap
                .deref_value(&frames.last().unwrap().regs[slot.0 as usize]),
            Value::Undefined
        ) {
            self.warn_undefined(frames, host, slot);
            if !self.pending_errors.is_empty() && !self.in_error_handler {
                self.deliver_errors(frames, host)?;
                if self.exiting.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    #[inline]
    fn check_binary_defined(
        &mut self,
        frames: &[CallFrame],
        host: &mut dyn Host,
        lhs: Reg,
        rhs: Reg,
    ) {
        self.check_defined(frames, host, lhs);
        self.check_defined(frames, host, rhs);
    }

    /// Warn about reading an unset variable, unless the register is not a variable at all.
    fn warn_undefined(&mut self, frames: &[CallFrame], host: &mut dyn Host, slot: Reg) {
        let f = frames.last().unwrap();
        let slots = &self.chunk(f.func_ref).var_slots;
        let Some((name, _)) = slots.iter().find(|(_, r)| *r == slot) else {
            return;
        };
        let msg = format!("Undefined variable ${}", String::from_utf8_lossy(name));
        self.notice(frames, host, E_WARNING, msg);
    }

    /// `++$x` and the like.
    fn step_var(
        &mut self,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        dst: Option<Reg>,
        slot: Reg,
        inc: bool,
        pre: bool,
    ) -> Result<(), Diagnostic> {
        if let Value::Int(n) = frames.last().unwrap().regs[slot.0 as usize]
            && let Some(next) = n.checked_add(if inc { 1 } else { -1 })
        {
            frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Int(next);
            if let Some(dst) = dst {
                self.write_temp(frames, dst, Value::Int(if pre { next } else { n }));
            }
            return Ok(());
        }
        let old = self.read_deref(frames, slot);
        if matches!(old, Value::Undefined) {
            self.warn_undefined(frames, host, slot);
        }
        let (new, out) = self.step_value(frames, host, old, inc, pre)?;
        self.assign_var_slot(frames, slot, new);
        if let Some(dst) = dst {
            self.write_temp(frames, dst, out);
        } else {
            self.heap.release_value(&out);
        }
        Ok(())
    }

    /// Like [`Self::find_var`], checking `memory_limit` before cloning a large string.
    pub(crate) fn checked_find_var(
        &mut self,
        frames: &[CallFrame],
        name: &[u8],
    ) -> Result<Value, Diagnostic> {
        if let Some(&cell) = self.superglobals.get(name) {
            self.note_request_data();
            let bytes = self.value_copy_bytes(&Value::Ref(cell));
            if bytes >= 4096 {
                self.reserve_memory(frames, bytes)?;
            }
            return Ok(self.heap.clone_deref(&Value::Ref(cell)));
        }
        if name == b"this" {
            let this = self.current_this_object(frames);
            return Ok(match this {
                Some(oid) => {
                    self.heap.retain_object(oid);
                    Value::Object(oid)
                }
                None => Value::Undefined,
            });
        }
        let f = &frames[self.scope_of(frames, name)];
        let bytes = match self.var_slot(f.func_ref, name) {
            Some(r) => self.value_copy_bytes(&f.regs[r.0 as usize]),
            None => match f.extra_vars().and_then(|ev| ev.get(name)) {
                Some(cell) => self.value_copy_bytes(&Value::Ref(cell)),
                None => return Ok(Value::Undefined),
            },
        };
        if bytes >= 4096 {
            self.reserve_memory(frames, bytes)?;
        }
        Ok(self.find_var(frames, name))
    }

    /// Bytes directly owned by `val` that cloning it would duplicate (0 for CoW `PhpStr`).
    #[inline]
    pub(crate) fn value_copy_bytes(&self, _val: &Value) -> usize {
        0
    }

    /// Fail before cloning `val` if it holds a large byte string that would exceed `memory_limit`.
    #[inline]
    pub(crate) fn reserve_copy(
        &mut self,
        frames: &[CallFrame],
        val: &Value,
    ) -> Result<(), Diagnostic> {
        let bytes = self.value_copy_bytes(val);
        if bytes >= 4096 {
            self.reserve_memory(frames, bytes)?;
        }
        Ok(())
    }

    /// Shallow bytes needed to copy `PhpArray` on CoW separation (entries only; `PhpStr` shares).
    pub(crate) fn array_copy_bytes(&self, id: ArrayId) -> usize {
        self.heap
            .array(id)
            .len()
            .saturating_mul(crate::budget::ELEMENT)
    }

    /// Shallow bytes needed to clone an `ObjectInstance` (properties only; `PhpStr` shares).
    pub(crate) fn object_copy_bytes(&self, oid: ObjectId) -> usize {
        self.heap
            .object(oid)
            .prop_len()
            .saturating_mul(crate::budget::ELEMENT)
    }

    /// Guard a temporary operand copy: fail if `memory_limit` is already exceeded, or if this
    /// copy would approach the allocator's hard abort ceiling.
    #[inline]
    pub(crate) fn reserve_operand_copy(
        &mut self,
        frames: &[CallFrame],
        bytes: usize,
    ) -> Result<(), Diagnostic> {
        if bytes >= 4096
            && (self.meter.would_exceed_memory(0) || self.meter.would_hit_hard_ceiling(bytes))
        {
            return Err(self.limit_error(frames, LimitKind::Memory, bytes));
        }
        Ok(())
    }

    /// Like [`Self::read_deref`], checking memory limits before cloning a large string.
    #[inline]
    pub(crate) fn checked_read_deref(
        &mut self,
        frames: &[CallFrame],
        reg: Reg,
    ) -> Result<Value, Diagnostic> {
        let bytes = self.value_copy_bytes(&frames.last().unwrap().regs[reg.0 as usize]);
        self.reserve_operand_copy(frames, bytes)?;
        Ok(self.read_deref(frames, reg))
    }

    #[inline]
    pub(crate) fn read_deref(&mut self, frames: &[CallFrame], reg: Reg) -> Value {
        let raw = &frames.last().unwrap().regs[reg.0 as usize];
        self.heap.clone_deref(raw)
    }

    #[inline]
    fn write_temp(&mut self, frames: &mut [CallFrame], reg: Reg, val: Value) {
        let slot = &mut frames.last_mut().unwrap().regs[reg.0 as usize];
        if matches!(
            slot,
            Value::Undefined
                | Value::Null
                | Value::Bool(_)
                | Value::Int(_)
                | Value::Float(_)
                | Value::Resource(_)
        ) {
            *slot = val;
            return;
        }
        let old = std::mem::replace(slot, val);
        self.heap.release_value(&old);
    }

    fn rebind_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let top = frames.len() - 1;
        if !frames[top].shares_scope
            && matches!(
                frames[top].regs[slot.0 as usize],
                Value::Undefined
                    | Value::Null
                    | Value::Bool(_)
                    | Value::Int(_)
                    | Value::Float(_)
                    | Value::Resource(_)
            )
        {
            frames[top].regs[slot.0 as usize] = val;
            return;
        }
        let old = std::mem::replace(&mut frames[top].regs[slot.0 as usize], val);
        self.heap.release_value(&old);
        if !frames[top].shares_scope {
            return;
        }
        let unit = Arc::clone(&self.units[frames[top].func_ref.unit.0]);
        let slots = &unit.functions[frames[top].func_ref.func.0 as usize].var_slots;
        let Some((name, _)) = slots.iter().find(|(_, r)| *r == slot) else {
            return;
        };
        let cell = match &mut frames[top].regs[slot.0 as usize] {
            Value::Ref(cell) => *cell,
            v => {
                let cell = self.heap.alloc_ref(std::mem::replace(v, Value::Undefined));
                *v = Value::Ref(cell);
                cell
            }
        };
        self.share_variable(frames, top, name, cell);
    }

    /// Make `name` refer to `cell` in the frames below `idx` that share its variables.
    fn share_variable(
        &mut self,
        frames: &mut [CallFrame],
        mut idx: usize,
        name: &[u8],
        cell: RefId,
    ) {
        while frames[idx].shares_scope && idx > 0 {
            idx -= 1;
            let frame = &mut frames[idx];
            let old = match self.var_slot(frame.func_ref, name) {
                Some(r) => std::mem::replace(&mut frame.regs[r.0 as usize], Value::Ref(cell)),
                None if frame.shares_scope => continue,
                None => frame
                    .cold_mut()
                    .extra_vars
                    .insert(name, cell)
                    .map_or(Value::Undefined, Value::Ref),
            };
            self.heap.retain_ref(cell);
            self.heap.release_value(&old);
        }
    }

    #[inline]
    pub(crate) fn assign_var_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let f = frames.last_mut().unwrap();
        let cell = &mut f.regs[slot.0 as usize];
        if !f.shares_scope
            && matches!(
                cell,
                Value::Undefined
                    | Value::Null
                    | Value::Bool(_)
                    | Value::Int(_)
                    | Value::Float(_)
                    | Value::Resource(_)
            )
        {
            *cell = val;
            return;
        }
        if let Value::Ref(rid) = *cell {
            self.heap.set_ref_val(rid, val);
        } else {
            self.rebind_slot(frames, slot, val);
        }
    }

    pub(crate) fn ensure_var_ref(&mut self, frames: &mut [CallFrame], slot: Reg) -> RefId {
        if let Value::Ref(rid) = frames.last().unwrap().regs[slot.0 as usize] {
            // A variable an included file shares with its includer, not assigned so far.
            if matches!(self.heap.ref_val(rid), Value::Undefined) {
                self.heap.set_ref_val(rid, Value::Null);
            }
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

    pub(crate) fn separate_var_array_clean(
        &mut self,
        frames: &mut [CallFrame],
        slot: Reg,
    ) -> Result<ArrayId, Diagnostic> {
        let raw = frames.last().unwrap().regs[slot.0 as usize].clone();
        match raw {
            Value::Array(id) => {
                if self.heap.array_refcount(id) > 1 {
                    let bytes = self.array_copy_bytes(id);
                    self.reserve_memory(frames, bytes)?;
                }
                let sep = self.heap.separate_array(id);
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(sep);
                Ok(sep)
            }
            Value::Ref(rid) => match self.heap.ref_val(rid).clone() {
                Value::Array(id) => {
                    if self.heap.array_refcount(id) == 1 {
                        Ok(id)
                    } else {
                        let bytes = self.array_copy_bytes(id);
                        self.reserve_memory(frames, bytes)?;
                        self.heap.retain_array(id);
                        let sep = self.heap.separate_array(id);
                        self.heap.set_ref_val(rid, Value::Array(sep));
                        Ok(sep)
                    }
                }
                _ => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.heap.set_ref_val(rid, Value::Array(id));
                    Ok(id)
                }
            },
            old => {
                let id = self.heap.alloc_array(PhpArray::new());
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(id);
                self.heap.release_value(&old);
                Ok(id)
            }
        }
    }

    pub(crate) fn ensure_array_pos_ref(&mut self, array_id: ArrayId, pos: usize) -> RefId {
        if let Some(Value::Ref(rid)) = self.heap.array(array_id).val_at(pos) {
            return *rid;
        }
        let existing = self
            .heap
            .array(array_id)
            .val_at(pos)
            .expect("live entry")
            .clone();
        let rid = self.heap.alloc_ref(existing);
        *self
            .heap
            .array_mut(array_id)
            .val_mut_at(pos)
            .expect("live entry") = Value::Ref(rid);
        rid
    }

    /// Owned argument values with their names, expanding `...$iterable`.
    #[allow(clippy::type_complexity)]
    fn unpack_call_args(
        &mut self,
        frames: &mut Vec<CallFrame>,
        spec: &CallSpec,
        caller_unit: UnitId,
        host: &mut dyn Host,
    ) -> Result<Vec<(Option<Vec<u8>>, Value)>, Diagnostic> {
        let names = Arc::clone(&self.units[caller_unit.0]);
        let mut out: Vec<(Option<Vec<u8>>, Value)> = Vec::with_capacity(spec.args.len());
        for arg in &spec.args {
            if !arg.unpack {
                let name = arg.name.map(|nc| unit_bytes(&names, nc).to_vec());
                let v = self.arg_value(frames, host, arg);
                out.push((name, v));
                continue;
            }
            let src = self.take_temp(frames, arg.reg);
            let items = if self.is_iterable(&src) {
                self.iterate_all(frames, host, src)
            } else {
                let given = given_type_name(&src, &self.heap);
                self.heap.release_value(&src);
                let msg = format!("Only arrays and Traversables can be unpacked, {given} given");
                Err(self.raise_error(frames, b"TypeError", msg))
            };
            let items = match items {
                Ok(items) => items,
                Err(diag) => {
                    self.release_all(out.into_iter().map(|(_, v)| v));
                    return Err(diag);
                }
            };
            for (k, v) in items {
                match k {
                    Value::Bytes(b) => out.push((Some(b.into_vec()), v)),
                    k => {
                        self.heap.release_value(&k);
                        out.push((None, v));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Owned value of an argument passed by value.
    fn arg_value(
        &mut self,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        arg: &crate::bytecode::CallArg,
    ) -> Value {
        let f = frames.last().unwrap();
        if matches!(
            self.heap.deref_value(&f.regs[arg.reg.0 as usize]),
            Value::Undefined
        ) {
            if let Some(slot) = arg.ref_slot
                && !f.is_scratch
            {
                self.warn_undefined(frames, host, slot);
            }
            return Value::Null;
        }
        if arg.is_temp() {
            self.take_temp(frames, arg.reg)
        } else {
            self.read_deref(frames, arg.reg)
        }
    }

    /// Whether an object converts to a string.
    pub(crate) fn is_stringable(&self, val: &Value) -> bool {
        let Value::Object(oid) = val else {
            return false;
        };
        let key = normalize_class_name(&self.heap.object(*oid).class_name);
        self.find_method(&key, b"__tostring").is_some()
    }

    /// Conversions of arguments that run code or give notices, before types are checked.
    fn soften_args(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        callee: &FunctionChunk,
        bound: &mut BoundArgs,
        strict: bool,
    ) -> Result<(), Diagnostic> {
        if strict {
            return Ok(());
        }
        for (param, arg) in callee.params.iter().zip(&mut bound.params) {
            let (Some(hint), Some(v)) = (&param.type_hint, arg) else {
                continue;
            };
            match self.heap.deref_value(v).clone() {
                obj @ Value::Object(_)
                    if crate::native::takes_text(hint)
                        && self.coerce_typed(&obj, hint, false, None, None).is_none()
                        && self.is_stringable(&obj) =>
                {
                    self.heap.retain_value(&obj);
                    let text = Value::bytes(self.stringify(frames, obj, host)?);
                    if let Value::Ref(cell) = v {
                        self.heap.set_ref_val(*cell, text);
                    } else {
                        self.heap.release_value(v);
                        *v = text;
                    }
                }
                given @ (Value::Float(_) | Value::Bytes(_))
                    if crate::native::is_int(hint)
                        && self.coerce_typed(&given, hint, false, None, None).is_some() =>
                {
                    self.warn_lossy_int(frames, host, &given);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Match argument values to the parameters of a function.
    #[allow(clippy::type_complexity)]
    fn bind_values(
        &mut self,
        callee: &FunctionChunk,
        args: Vec<(Option<Vec<u8>>, Value)>,
    ) -> Result<BoundArgs, String> {
        let variadic_idx = callee.params.iter().position(|p| p.variadic);
        let mut bound = BoundArgs {
            params: vec![None; callee.params.len()],
            extra: Vec::new(),
            surplus: Vec::new(),
            passed: args.len(),
        };
        let mut pos_idx = 0usize;
        let mut error = None;
        let mut args = args.into_iter();
        for (name, v) in args.by_ref() {
            let p_idx = if let Some(name) = name {
                let found = callee
                    .params
                    .iter()
                    .position(|p| p.name == name && !p.variadic);
                match found {
                    Some(i) if bound.params[i].is_some() => {
                        self.heap.release_value(&v);
                        let name = String::from_utf8_lossy(&name);
                        error = Some(format!(
                            "Named parameter ${name} overwrites previous argument"
                        ));
                        break;
                    }
                    Some(i) => i,
                    None if variadic_idx.is_some() => {
                        bound.extra.push((Some(name), v));
                        continue;
                    }
                    None => {
                        self.heap.release_value(&v);
                        let name = String::from_utf8_lossy(&name);
                        error = Some(format!("Unknown named parameter ${name}"));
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
                bound.surplus.push(v);
                continue;
            };
            bound.params[p_idx] = Some(v);
        }
        if let Some(msg) = error {
            self.release_all(args.map(|(_, v)| v));
            self.release_bound_args(bound);
            return Err(msg);
        }
        Ok(bound)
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
    ) -> Result<(), Diagnostic> {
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
            let exc = self.reject_call(target.new_instance, b"Error", msg, &site);
            return Err(self.raise(exc));
        }

        let mut copy_bytes = 0usize;
        if let Some(frame) = frames.last() {
            for arg in &spec.args {
                if !arg.is_temp() {
                    copy_bytes = copy_bytes
                        .saturating_add(self.value_copy_bytes(&frame.regs[arg.reg.0 as usize]));
                }
            }
        }
        if let Some(cid) = target.closure {
            for v in &self.heap.closure(cid).captures {
                copy_bytes = copy_bytes.saturating_add(self.value_copy_bytes(v));
            }
        }
        if copy_bytes >= 4096
            && let Err(diag) = self.reserve_memory(frames, copy_bytes)
        {
            self.abandon_instance(target.new_instance);
            return Err(diag);
        }

        let unit = Arc::clone(&self.units[target.func_ref.unit.0]);
        let callee = &unit.functions[target.func_ref.func.0 as usize];

        // Direct fast path: plain positional call with exact types writes directly into a pooled
        // callee register buffer, avoiding `BoundArgs`, `regs` allocation, and `FrameCold`.
        let fast_eligible = target.closure.is_none()
            && !callee.is_generator
            && !callee.keeps_extra_args
            && callee.superglobal_slots.is_empty()
            && callee.argv_slot.is_none()
            && callee.argc_slot.is_none()
            && spec.args.len() <= callee.params.len()
            && callee.params.iter().enumerate().all(|(i, p)| {
                !p.by_ref
                    && !p.variadic
                    && if let Some(arg) = spec.args.get(i) {
                        if arg.unpack || arg.name.is_some() {
                            return false;
                        }
                        let Some(caller) = frames.last() else {
                            return false;
                        };
                        let v = self.heap.deref_value(&caller.regs[arg.reg.0 as usize]);
                        if matches!(v, Value::Undefined) {
                            return false;
                        }
                        match &p.type_hint {
                            None | Some(TypeHint::Mixed) => true,
                            Some(TypeHint::Int) => matches!(v, Value::Int(_)),
                            Some(TypeHint::Float) => matches!(v, Value::Float(_)),
                            Some(TypeHint::String) => matches!(v, Value::Bytes(_)),
                            Some(TypeHint::Bool) => matches!(v, Value::Bool(_)),
                            Some(TypeHint::Array) => matches!(v, Value::Array(_)),
                            Some(TypeHint::Object) => matches!(v, Value::Object(_)),
                            Some(TypeHint::Nullable(inner)) => match inner.as_ref() {
                                TypeHint::Int => matches!(v, Value::Null | Value::Int(_)),
                                TypeHint::Float => matches!(v, Value::Null | Value::Float(_)),
                                TypeHint::String => matches!(v, Value::Null | Value::Bytes(_)),
                                TypeHint::Bool => matches!(v, Value::Null | Value::Bool(_)),
                                TypeHint::Array => matches!(v, Value::Null | Value::Array(_)),
                                TypeHint::Object => matches!(v, Value::Null | Value::Object(_)),
                                _ => false,
                            },
                            _ => false,
                        }
                    } else {
                        p.default_const.is_some()
                    }
            });

        if fast_eligible {
            let mut regs = self.take_reg_vec(callee.register_count as usize);
            if let (Some(ts), Some(oid)) = (callee.this_slot, target.this_obj) {
                self.heap.retain_object(oid);
                regs[ts.0 as usize] = Value::Object(oid);
            }
            for (i, param) in callee.params.iter().enumerate() {
                let slot = param.slot.0 as usize;
                regs[slot] = if let Some(arg) = spec.args.get(i) {
                    if arg.is_temp() {
                        self.take_temp(frames, arg.reg)
                    } else {
                        self.read_deref(frames, arg.reg)
                    }
                } else {
                    self.const_value(target.func_ref.unit, param.default_const.unwrap())
                };
            }
            let mut frame = CallFrame::new(target.func_ref, regs);
            frame.called_class = target.called_class;
            frame.declaring_class = target.declaring_class;
            frame.declaring_class_id = target.declaring_class_id;
            frame.ctor_return_obj = target.new_instance;
            frame.passed = spec.args.len();
            frame.return_dst = Some(return_dst);
            self.push_frame(frames, frame);
            return Ok(());
        }

        let plain = spec.args.iter().all(|a| !a.unpack && a.name.is_none());
        let bound = if plain {
            self.bind_plain_args(frames, host, callee, spec)
        } else {
            match self.unpack_call_args(frames, spec, caller_unit, host) {
                Ok(args) => {
                    let args = self.reference_named_args(frames, callee, spec, args);
                    self.bind_values(callee, args)
                }
                Err(diag) => {
                    self.abandon_instance(target.new_instance);
                    return Err(diag);
                }
            }
        };
        let mut bound = match bound {
            Ok(b) => b,
            Err(msg) => {
                let exc = self.reject_call(target.new_instance, b"Error", msg, &site);
                return Err(self.raise(exc));
            }
        };

        if let Err(diag) = self.soften_args(frames, host, callee, &mut bound, caller_strict) {
            self.release_bound_args(bound);
            self.abandon_instance(target.new_instance);
            return Err(diag);
        }
        let mut frame = self
            .build_frame(target, bound, caller_strict, &site)
            .map_err(|exc| self.raise(exc))?;
        if callee.is_generator {
            let v = self.suspend_new_generator(frame);
            self.write_temp(frames, return_dst, v);
            return Ok(());
        }
        frame.return_dst = Some(return_dst);
        self.push_frame(frames, frame);
        Ok(())
    }
    /// Bind positional arguments without going through a list of values.
    fn bind_plain_args(
        &mut self,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        callee: &FunctionChunk,
        spec: &CallSpec,
    ) -> Result<BoundArgs, String> {
        let mut bound = BoundArgs {
            params: vec![None; callee.params.len()],
            extra: Vec::new(),
            surplus: Vec::new(),
            passed: spec.args.len(),
        };
        for (i, arg) in spec.args.iter().enumerate() {
            let param = callee.params.get(i).or_else(|| callee.params.last());
            let by_ref = param.is_some_and(|p| p.by_ref && (i < callee.params.len() || p.variadic));
            let val = if by_ref {
                let Some(slot) = arg.ref_slot else {
                    self.release_bound_args(bound);
                    return Err(format!(
                        "{}(): Argument #{} (${}) could not be passed by reference",
                        String::from_utf8_lossy(&callee.name),
                        i + 1,
                        String::from_utf8_lossy(&param.expect("by-ref parameter").name)
                    ));
                };
                if arg.temporary {
                    let msg = "Only variables should be passed by reference".to_string();
                    self.notice(frames, host, E_NOTICE, msg);
                }
                let rid = self.ensure_var_ref(frames, slot);
                self.heap.retain_ref(rid);
                Value::Ref(rid)
            } else {
                self.arg_value(frames, host, arg)
            };
            match param {
                Some(p) if p.variadic && i + 1 >= callee.params.len() => {
                    bound.extra.push((None, val));
                }
                Some(_) if i < callee.params.len() => bound.params[i] = Some(val),
                _ if callee.keeps_extra_args => bound.surplus.push(val),
                _ => self.heap.release_value(&val),
            }
        }
        Ok(bound)
    }

    /// Replace the values of named arguments for by-reference parameters by references.
    #[allow(clippy::type_complexity)]
    fn reference_named_args(
        &mut self,
        frames: &mut [CallFrame],
        callee: &FunctionChunk,
        spec: &CallSpec,
        mut args: Vec<(Option<Vec<u8>>, Value)>,
    ) -> Vec<(Option<Vec<u8>>, Value)> {
        if !callee.params.iter().any(|p| p.by_ref) {
            return args;
        }
        // Positions correspond up to the first unpacked argument.
        let direct = spec.args.iter().take_while(|a| !a.unpack);
        for (i, (arg, (name, v))) in direct.zip(args.iter_mut()).enumerate() {
            let param = match name {
                Some(n) => callee.params.iter().find(|p| p.name == *n),
                None => callee.params.get(i),
            };
            if let Some(slot) = arg.ref_slot
                && param.is_some_and(|p| p.by_ref)
                && !arg.temporary
            {
                let rid = self.ensure_var_ref(frames, slot);
                self.heap.retain_ref(rid);
                self.heap.release_value(v);
                *v = Value::Ref(rid);
            }
        }
        args
    }

    /// Drop an object whose constructor will not run.
    fn abandon_instance(&mut self, new_instance: Option<NewInstance>) {
        if let Some(inst) = new_instance {
            if !inst.is_clone {
                self.heap.suppress_destructor(inst.oid);
            }
            self.heap.release_object(inst.oid);
        }
    }

    fn release_bound_args(&mut self, bound: BoundArgs) {
        self.release_all(bound.params.into_iter().flatten());
        self.release_all(bound.extra.into_iter().map(|(_, v)| v));
        self.release_all(bound.surplus);
    }

    /// Abandon a call before its frame exists.
    fn reject_call(
        &mut self,
        new_instance: Option<NewInstance>,
        class: &[u8],
        msg: String,
        site: &CallSite,
    ) -> ObjectId {
        self.abandon_instance(new_instance);
        self.alloc_exc(class, msg, site.unit, site.line)
    }

    /// Wrap the frame of a generator function call into a not-yet-started generator object.
    fn suspend_new_generator(&mut self, mut frame: CallFrame) -> Value {
        let mut g = GeneratorObject::new(frame.func_ref, std::mem::take(&mut frame.regs));
        g.called_class = frame.called_class.take();
        g.declaring_class = frame.declaring_class.take();
        if let Some(mut cold) = frame.cold.take() {
            g.closure_statics = std::mem::take(&mut cold.closure_statics);
            self.release_all(std::mem::take(&mut cold.extra_args));
        }
        Value::Generator(self.heap.alloc_generator(g))
    }

    /// Build a ready-to-run frame: bind `$this`, captures and type-checked arguments.
    fn build_frame(
        &mut self,
        target: Callee,
        bound: BoundArgs,
        strict: bool,
        site: &CallSite,
    ) -> Result<CallFrame, ObjectId> {
        let unit = Arc::clone(&self.units[target.func_ref.unit.0]);
        let callee = &unit.functions[target.func_ref.func.0 as usize];
        let mut regs = self.take_reg_vec(callee.register_count as usize);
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
        let surplus = bound.surplus;
        let internal = self.is_internal(target.func_ref.unit);
        let mut failure: Option<(&[u8], String)> = None;
        // Arguments that never made it into a parameter, for the stack trace.
        let mut refused = Vec::new();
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
                    if site.from_user_code && !internal {
                        msg.push_str(&format!(", called in {}", vm.describe_site(site)));
                    }
                    failure.get_or_insert((b"TypeError", msg));
                    refused.push(raw);
                    return None;
                }
                vm.heap.release_value(&raw);
                coerced
            };

            if param.variadic {
                let mut arr = PhpArray::new();
                for (i, (name, raw)) in std::mem::take(&mut extra).into_iter().enumerate() {
                    let val = if param.by_ref && matches!(raw, Value::Ref(_)) {
                        raw
                    } else if let Some(val) = check(self, raw, p_idx + i + 1) {
                        val
                    } else {
                        continue;
                    };
                    match name {
                        Some(n) => {
                            arr.insert(ArrayKey::bytes(n), val);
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
                let declared = callee.params.iter().filter(|p| !p.variadic).count();
                let bound_kind = if required == declared {
                    "exactly"
                } else {
                    "at least"
                };
                let place = if site.from_user_code {
                    format!(" in {}", self.describe_site(site))
                } else {
                    String::new()
                };
                let internal_msg = format!(
                    "{}() expects {bound_kind} {required} argument{}, {passed} given",
                    String::from_utf8_lossy(&callee.name),
                    if required == 1 { "" } else { "s" }
                );
                failure = Some((
                    b"ArgumentCountError",
                    if internal {
                        internal_msg
                    } else {
                        format!(
                            "Too few arguments to function {}(), {passed} passed{place} and {bound_kind} {required} expected",
                            String::from_utf8_lossy(&callee.name)
                        )
                    },
                ));
            }
            if failure.is_some() {
                break;
            }
        }
        let accepted = callee.params.len();
        if internal
            && failure.is_none()
            && passed > accepted
            && !callee.params.iter().any(|p| p.variadic)
        {
            let optional = callee.params.iter().any(|p| p.default_const.is_some());
            let msg = format!(
                "{}() expects {} {accepted} argument{}, {passed} given",
                String::from_utf8_lossy(&callee.name),
                if optional { "at most" } else { "exactly" },
                if accepted == 1 { "" } else { "s" }
            );
            failure = Some((b"ArgumentCountError", msg));
        }

        if let Some((class, msg)) = failure {
            let mut shown = Vec::new();
            for p in &callee.params {
                let v = &mut regs[p.slot.0 as usize];
                if !matches!(v, Value::Undefined) {
                    shown.push(std::mem::replace(v, Value::Undefined));
                }
            }
            let defaults = shown.split_off(passed.min(shown.len()));
            self.release_all(defaults);
            shown.extend(refused);
            shown.extend(args.flatten());
            shown.extend(extra.into_iter().map(|(_, v)| v));
            shown.extend(surplus);
            self.release_all(regs);
            for cell in closure_statics {
                self.heap.release_ref(cell);
            }
            let exc = self.reject_call(target.new_instance, class, msg, site);
            if !internal {
                // The error is one of the function, not of its caller.
                self.set_location(exc, target.func_ref.unit, Some(callee.line));
            }
            self.note_rejected_call(exc, &callee.name, &target, shown);
            return Err(exc);
        }

        let mut frame = CallFrame::new(target.func_ref, regs);
        frame.called_class = target.called_class;
        frame.declaring_class = target.declaring_class;
        frame.declaring_class_id = target.declaring_class_id;
        frame.ctor_return_obj = target.new_instance;
        frame.passed = passed;
        if !closure_statics.is_empty() || !surplus.is_empty() {
            let cold = frame.cold_mut();
            cold.closure_statics = closure_statics;
            cold.extra_args = surplus;
        }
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

    /// Unwind to the innermost handler for `exc_id` above `stop_depth`, consuming the exception.
    ///
    /// Without a handler this is a fatal error at the outermost level, or an `Err` with
    /// `pending_throw` set when native code has to be unwound first.
    fn throw_exception(
        &mut self,
        frames: &mut Vec<CallFrame>,
        exc_id: ObjectId,
        throw_pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        self.throw_value(frames, Value::Object(exc_id), throw_pc, stop_depth)
    }

    fn throw_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        thrown: Value,
        throw_pc: usize,
        stop_depth: usize,
    ) -> Result<(), Diagnostic> {
        let thrown_class = match &thrown {
            Value::Object(oid) => {
                self.locate_throwable(frames, *oid);
                self.heap.object(*oid).class_name.clone()
            }
            _ => PhpStr::from_slice(b"Throwable"),
        };
        let mut pc = throw_pc as u32;
        // Whether nothing but the script itself is running.
        let main = self.main_depth == Some(stop_depth) && self.native_depth == 1;

        while frames.len() > stop_depth {
            let func_ref = frames.last().unwrap().func_ref;
            let unit = Arc::clone(&self.units[func_ref.unit.0]);
            for region in &unit.functions[func_ref.func.0 as usize].exception_regions {
                let handler = region
                    .catches
                    .iter()
                    .filter(|_| pc >= region.try_start && pc < region.try_end)
                    .find(|c| self.class_is_instance_of(&thrown_class, &c.class_name));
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
                    frame
                        .cold_mut()
                        .finally_stack
                        .push(PendingAction::Throw(thrown));
                    frame.pc = entry as usize;
                    return Ok(());
                }
            }

            if main && frames.len() == 1 {
                // The exception handler, shutdown functions, and destructors still see the
                // global variables.
                break;
            }
            let popped = self.pop_frame(frames).expect("active frame");
            self.release_frame(popped);
            if let Some(caller) = frames.last() {
                pc = caller.cur_pc as u32;
            }
        }

        if stop_depth > 0 && !main {
            return Err(self.raise_value(thrown));
        }
        self.threw = true;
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
    ) -> ObjectId {
        let msg = match err {
            ValueError::DivisionByZero => "Division by zero",
            ValueError::ModuloByZero => "Modulo by zero",
        };
        self.alloc_exc(b"DivisionByZeroError", msg.to_string(), unit_id, line)
    }

    /// Invoke an already-resolved built-in from the `CallNamed` inline cache without lowercasing,
    /// hashing, or copying its name for stack traces.
    pub(super) fn invoke_resolved_native(
        &mut self,
        native: &'static crate::native::Native,
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        if spec.args.iter().any(|a| a.unpack) {
            return self.invoke_builtin(native.name.as_bytes(), spec, frames, host, unit_id, line);
        }
        if self.trial.is_some() {
            self.check_trial_call(native.name.as_bytes(), spec, frames)?;
        }
        let inlined = native.inlined || (native.name == "strlen" && spec.args.len() == 1);
        if inlined {
            return self.call_native(native, spec, frames, host, unit_id, line);
        }
        self.traced_static(frames, native.name.as_bytes(), |vm, frames| {
            let done = vm
                .call_native(native, spec, frames, host, unit_id, line)
                .inspect_err(|_| vm.note_fatal(frames))?;
            if let BuiltinOutcome::Throw(exc) = &done {
                vm.locate_throwable(frames, *exc);
            }
            Ok(done)
        })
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
            let mut args = self.unpack_call_args(frames, spec, unit_id, host)?;
            let direct = spec
                .args
                .iter()
                .take_while(|a| !a.unpack && a.name.is_none());
            for (i, (arg, (_, v))) in direct.zip(args.iter_mut()).enumerate() {
                if let Some(slot) = arg.ref_slot
                    && !arg.temporary
                    && crate::native::takes_ref(name, i) == Some(true)
                {
                    let rid = self.ensure_var_ref(frames, slot);
                    self.heap.retain_ref(rid);
                    self.heap.release_value(v);
                    *v = Value::Ref(rid);
                }
            }
            let values = match crate::native::place_named_args(name, args) {
                Ok(v) => v,
                Err((msg, args)) => {
                    self.release_all(args);
                    return Err(self.error(frames, msg));
                }
            };
            let v = self.invoke_builtin_with_values(frames, name, values, host)?;
            return Ok(BuiltinOutcome::Value(v));
        }
        // PHP compiles these to instructions, so they have no frame of their own.
        let inlined = match name {
            b"call_user_func" | b"call_user_func_array" => true,
            b"strlen" => spec.args.len() == 1,
            _ => false,
        };
        if inlined {
            return self.try_invoke_builtin(name, spec, frames, host, unit_id, line);
        }
        let outcome = self.traced(frames, Some(name), |vm, frames| {
            let done = vm
                .try_invoke_builtin(name, spec, frames, host, unit_id, line)
                .inspect_err(|_| vm.note_fatal(frames))?;
            if let BuiltinOutcome::Throw(exc) = &done {
                vm.locate_throwable(frames, *exc);
            }
            Ok::<_, Diagnostic>(done)
        })?;
        match outcome {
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
        if self.trial.is_some() {
            self.check_trial_call(&lower, spec, frames)?;
        }
        match crate::native::lookup(&lower) {
            Some(native) => self.call_native(native, spec, frames, host, unit_id, line),
            None => Ok(BuiltinOutcome::Undefined),
        }
    }

    /// Run a function of `stdlib::DISPATCHED_FUNCTIONS` with checked arguments.
    pub(crate) fn dispatch_builtin(
        &mut self,
        lower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<BuiltinOutcome, Diagnostic> {
        if let Some(outcome) =
            self.try_invoke_stdlib_builtin(lower, spec, frames, host, unit_id, line)?
        {
            return Ok(outcome);
        }
        let val = match lower {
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
                let key = normalize_class_name(&cname);
                let found = if autoload {
                    self.ensure_class_loaded(frames, &cname, host)?
                } else {
                    self.load_builtin_class(&key, host)
                        || self.load_preloaded_class(frames, &key, host)?
                };
                let interface = lower == b"interface_exists";
                let found = match self.classes.get(&key).filter(|_| found) {
                    Some(c) if interface => c.kind == ClassKind::Interface,
                    Some(c) => !matches!(c.kind, ClassKind::Interface | ClassKind::Trait),
                    None => !interface && is_builtin_class(&cname),
                };
                Ok(Value::Bool(found))
            }
            b"strlen" => {
                let len = spec.args.first().map_or(0, |a| {
                    match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[a.reg.0 as usize])
                    {
                        Value::Bytes(b) => b.len() as i64,
                        other => other.to_echo_bytes(&self.heap).len() as i64,
                    }
                });
                Ok(Value::Int(len))
            }
            b"defined" => {
                let cname = spec
                    .args
                    .first()
                    .map(|x| {
                        frames.last().unwrap().regs[x.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                Ok(Value::Bool(self.constant(&cname).is_some()))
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
                Ok(Value::Bool(crate::search::find(&hay, &needle).is_some()))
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
    Code(Result<Arc<Program>, Diagnostic>),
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

/// Function computing a constant that is not known at compile time.
fn thunk_ref(unit: &Program, unit_id: UnitId, cid: ConstId) -> Option<FuncRef> {
    match unit.constants[cid.0 as usize] {
        Constant::Thunk(func) => Some(FuncRef {
            unit: unit_id,
            func,
        }),
        _ => None,
    }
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
pub(crate) fn uninstantiable_kind(kind: ClassKind) -> Option<&'static str> {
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
        "pdostatement" => &["iteratoraggregate", "traversable"],
        "reflectionclass" | "reflectionparameter" | "reflectionproperty" => {
            &["reflector", "stringable"]
        }
        "reflectionmethod" => &["reflectionfunctionabstract", "reflector", "stringable"],
        "reflectionnamedtype" => &["reflectiontype", "stringable"],
        "reflectionattribute" => &["reflector"],
        _ => &[],
    }
}

/// Whether a name consists of the characters PHP accepts in class names. Autoloaders turn names
/// into paths, so nothing else may reach them.
pub(crate) fn is_class_name(name: &[u8]) -> bool {
    let part = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\\') || *b >= 0x80;
    !name.is_empty() && name.iter().all(part)
}

pub(crate) fn is_builtin_class(name: &[u8]) -> bool {
    let key = normalize_class_name(name);
    !builtin_class_ancestors(&key).is_empty()
        || crate::prelude::file_of(&key).is_some()
        || matches!(
            key.as_str(),
            "pdo" | "stdclass" | "closure" | "weakreference"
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

#[cfg(test)]
mod tests {
    use super::CallFrame;

    #[test]
    fn call_frame_is_compact() {
        assert!(
            std::mem::size_of::<CallFrame>() <= 128,
            "CallFrame grew to {} bytes (expected <= 128)",
            std::mem::size_of::<CallFrame>()
        );
    }
}
