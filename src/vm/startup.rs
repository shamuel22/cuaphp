//! Work done before a script starts and shared between scripts.
//!
//! * `--preload=FILE` runs a file once and keeps the functions and classes it declares, as
//!   compiled code and nothing else. Each script links a class when it first uses it, with static
//!   properties and constants of its own.
//! * `--bootstrap=FILE` runs a file at the start of every script, in its global scope. With
//!   `--snapshot` it runs once, and every script starts from a copy of the state it left.
//!
//! Both keep something only after a trial run that proves it depends on nothing but files, which
//! are checked again before every use. The proof is by exclusion: built-in functions and classes
//! not known to be pure end the trial *before* they run, so a trial has no effects either.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{CallFrame, Vm, is_builtin_class};
use crate::budget::{ExecutionBudget, Meter};
use crate::bytecode::{CallSpec, FuncId, FuncRef, IncludeKind, Program, Reg, UnitId};
use crate::codecache::{CodeCache, FileId};
use crate::heap::PhpArray;
use crate::host::{Diagnostic, Host};
use crate::http::HttpContext;
use crate::source::SourceFile;
use crate::value::Value;
use crate::vm::ExecOutcome;

/// Longest trial run. A worker may make one between two requests.
const TRIAL_TIME: Duration = Duration::from_secs(2);
/// Longer than the granularity of file times on Linux file systems.
const CLOCK_TICK: Duration = Duration::from_millis(20);

/// Built-in functions whose result depends on nothing but their arguments and the state of the
/// VM, and whose only effect is on that state. Sorted.
const PURE_FUNCTIONS: &[&str] = &[
    "abs",
    "acos",
    "acosh",
    "addcslashes",
    "addslashes",
    "array_all",
    "array_any",
    "array_change_key_case",
    "array_chunk",
    "array_column",
    "array_combine",
    "array_count_values",
    "array_diff",
    "array_diff_assoc",
    "array_diff_key",
    "array_diff_uassoc",
    "array_diff_ukey",
    "array_fill",
    "array_fill_keys",
    "array_filter",
    "array_find",
    "array_find_key",
    "array_first",
    "array_flip",
    "array_intersect",
    "array_intersect_assoc",
    "array_intersect_key",
    "array_intersect_uassoc",
    "array_intersect_ukey",
    "array_is_list",
    "array_key_exists",
    "array_key_first",
    "array_key_last",
    "array_keys",
    "array_last",
    "array_map",
    "array_merge",
    "array_merge_recursive",
    "array_multisort",
    "array_pad",
    "array_pop",
    "array_product",
    "array_push",
    "array_reduce",
    "array_replace",
    "array_replace_recursive",
    "array_reverse",
    "array_search",
    "array_shift",
    "array_slice",
    "array_splice",
    "array_sum",
    "array_udiff",
    "array_udiff_assoc",
    "array_udiff_uassoc",
    "array_uintersect",
    "array_uintersect_assoc",
    "array_uintersect_uassoc",
    "array_unique",
    "array_unshift",
    "array_values",
    "array_walk",
    "array_walk_recursive",
    "arsort",
    "asin",
    "asinh",
    "asort",
    "atan",
    "atan2",
    "atanh",
    "base64_decode",
    "base64_encode",
    "base_convert",
    "basename",
    "bin2hex",
    "bindec",
    "boolval",
    "call_user_func",
    "call_user_func_array",
    "ceil",
    "checkdate",
    "chop",
    "chr",
    "chunk_split",
    "class_alias",
    "class_exists",
    "class_implements",
    "class_parents",
    "class_uses",
    "compact",
    "constant",
    "convert_uudecode",
    "convert_uuencode",
    "cos",
    "cosh",
    "count",
    "count_chars",
    "crc32",
    "ctype_alnum",
    "ctype_alpha",
    "ctype_cntrl",
    "ctype_digit",
    "ctype_graph",
    "ctype_lower",
    "ctype_print",
    "ctype_punct",
    "ctype_space",
    "ctype_upper",
    "ctype_xdigit",
    "current",
    "date_default_timezone_get",
    "date_default_timezone_set",
    "decbin",
    "dechex",
    "decoct",
    "define",
    "defined",
    "deg2rad",
    "dirname",
    "doubleval",
    "end",
    "enum_exists",
    "error_reporting",
    "escapeshellarg",
    "exp",
    "explode",
    "expm1",
    "extension_loaded",
    "extract",
    "fdiv",
    "filter_id",
    "filter_list",
    "floatval",
    "floor",
    "fmod",
    "fnmatch",
    "forward_static_call",
    "forward_static_call_array",
    "fpow",
    "func_get_arg",
    "func_get_args",
    "func_num_args",
    "function_exists",
    "get_called_class",
    "get_class",
    "get_class_methods",
    "get_class_vars",
    "get_debug_type",
    "get_defined_constants",
    "get_defined_vars",
    "get_extension_funcs",
    "get_html_translation_table",
    "get_mangled_object_vars",
    "get_object_vars",
    "get_parent_class",
    "getrandmax",
    "gettype",
    "gzcompress",
    "gzdecode",
    "gzdeflate",
    "gzencode",
    "gzinflate",
    "gzuncompress",
    "hash",
    "hash_algos",
    "hash_equals",
    "hash_hmac",
    "hash_hmac_algos",
    "hash_pbkdf2",
    "hex2bin",
    "hexdec",
    "html_entity_decode",
    "htmlentities",
    "htmlspecialchars",
    "htmlspecialchars_decode",
    "http_build_query",
    "hypot",
    "implode",
    "in_array",
    "inet_ntop",
    "inet_pton",
    "ini_get",
    "ini_restore",
    "ini_set",
    "intdiv",
    "interface_exists",
    "intval",
    "ip2long",
    "is_a",
    "is_array",
    "is_bool",
    "is_callable",
    "is_countable",
    "is_double",
    "is_finite",
    "is_float",
    "is_infinite",
    "is_int",
    "is_integer",
    "is_iterable",
    "is_long",
    "is_nan",
    "is_null",
    "is_numeric",
    "is_object",
    "is_scalar",
    "is_string",
    "is_subclass_of",
    "iterator_apply",
    "iterator_count",
    "iterator_to_array",
    "join",
    "json_decode",
    "json_encode",
    "json_last_error",
    "json_last_error_msg",
    "json_validate",
    "key",
    "key_exists",
    "krsort",
    "ksort",
    "lcfirst",
    "levenshtein",
    "log",
    "log10",
    "log1p",
    "long2ip",
    "ltrim",
    "max",
    "mb_check_encoding",
    "mb_chr",
    "mb_convert_case",
    "mb_convert_encoding",
    "mb_detect_encoding",
    "mb_encoding_aliases",
    "mb_lcfirst",
    "mb_list_encodings",
    "mb_ltrim",
    "mb_ord",
    "mb_rtrim",
    "mb_scrub",
    "mb_str_pad",
    "mb_str_split",
    "mb_strcut",
    "mb_strimwidth",
    "mb_stripos",
    "mb_stristr",
    "mb_strlen",
    "mb_strpos",
    "mb_strrchr",
    "mb_strrichr",
    "mb_strripos",
    "mb_strrpos",
    "mb_strstr",
    "mb_strtolower",
    "mb_strtoupper",
    "mb_strwidth",
    "mb_substr",
    "mb_substr_count",
    "mb_trim",
    "mb_ucfirst",
    "md5",
    "method_exists",
    "min",
    "mt_getrandmax",
    "natcasesort",
    "natsort",
    "next",
    "nl2br",
    "number_format",
    "ob_end_clean",
    "ob_get_clean",
    "ob_get_contents",
    "ob_get_level",
    "ob_start",
    "octdec",
    "ord",
    "pack",
    "parse_ini_string",
    "parse_str",
    "parse_url",
    "password_algos",
    "password_get_info",
    "password_needs_rehash",
    "password_verify",
    "pathinfo",
    "php_sapi_name",
    "phpversion",
    "pi",
    "pos",
    "pow",
    "preg_filter",
    "preg_grep",
    "preg_last_error",
    "preg_last_error_msg",
    "preg_match",
    "preg_match_all",
    "preg_quote",
    "preg_replace",
    "preg_replace_callback",
    "preg_replace_callback_array",
    "preg_split",
    "prev",
    "property_exists",
    "quoted_printable_decode",
    "quoted_printable_encode",
    "quotemeta",
    "rad2deg",
    "range",
    "rawurldecode",
    "rawurlencode",
    "register_shutdown_function",
    "reset",
    "restore_error_handler",
    "restore_exception_handler",
    "round",
    "rsort",
    "rtrim",
    "serialize",
    "set_error_handler",
    "set_exception_handler",
    "sha1",
    "similar_text",
    "sin",
    "sinh",
    "sizeof",
    "sort",
    "soundex",
    "spl_autoload_functions",
    "spl_autoload_register",
    "spl_object_hash",
    "spl_object_id",
    "sprintf",
    "sqrt",
    "sscanf",
    "str_contains",
    "str_decrement",
    "str_ends_with",
    "str_getcsv",
    "str_increment",
    "str_ireplace",
    "str_pad",
    "str_repeat",
    "str_replace",
    "str_rot13",
    "str_split",
    "str_starts_with",
    "str_word_count",
    "strcasecmp",
    "strchr",
    "strcmp",
    "strcoll",
    "strcspn",
    "strip_tags",
    "stripcslashes",
    "stripos",
    "stripslashes",
    "stristr",
    "strlen",
    "strnatcasecmp",
    "strnatcmp",
    "strncasecmp",
    "strncmp",
    "strpbrk",
    "strpos",
    "strrchr",
    "strrev",
    "strripos",
    "strrpos",
    "strspn",
    "strstr",
    "strtolower",
    "strtoupper",
    "strtr",
    "strval",
    "substr",
    "substr_compare",
    "substr_count",
    "substr_replace",
    "tan",
    "tanh",
    "trait_exists",
    "trim",
    "uasort",
    "ucfirst",
    "ucwords",
    "uksort",
    "unpack",
    "unserialize",
    "urldecode",
    "urlencode",
    "usort",
    "utf8_decode",
    "utf8_encode",
    "version_compare",
    "vsprintf",
    "wordwrap",
    "zlib_decode",
    "zlib_encode",
];

/// Functions that are pure as long as the file or directory they name does not change. Sorted.
const FILE_FUNCTIONS: &[&str] = &[
    "file",
    "file_exists",
    "file_get_contents",
    "is_dir",
    "is_file",
    "realpath",
    "scandir",
];

/// Record of a trial run.
#[derive(Debug, Default)]
pub(crate) struct Trial {
    files: HashMap<PathBuf, Option<FileId>>,
    /// First thing that rules out keeping the result.
    blocker: Option<String>,
}

impl Trial {
    fn block(&mut self, why: String) {
        self.blocker.get_or_insert(why);
    }
}

/// Files the results of trials depend on, `None` for those that did not exist.
#[derive(Debug, Default)]
struct Dependencies(Vec<(PathBuf, Option<FileId>)>);

fn identify(path: &Path) -> Option<FileId> {
    fs::metadata(path).ok().map(|m| FileId::of(&m))
}

/// Functions and classes declared by a preload file.
#[derive(Debug)]
pub(crate) struct Preloaded {
    units: Vec<Arc<Program>>,
    /// Lowercase name -> position in `units` and in that unit's table.
    functions: HashMap<Vec<u8>, (usize, FuncId)>,
    classes: HashMap<String, (usize, u32)>,
}

/// State left by a bootstrap file. Never run: only copied.
struct Snapshot {
    vm: Vm,
    globals: CallFrame,
}

/// What to prepare before the first script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupConfig {
    pub preload: Option<PathBuf>,
    pub bootstrap: Option<PathBuf>,
    pub snapshot: bool,
}

/// Prepared startup work, shared by the scripts of a process.
#[derive(Default)]
pub(crate) struct Startup {
    pub(crate) code_cache: Option<Arc<CodeCache>>,
    bootstrap: Option<PathBuf>,
    preloaded: Option<Arc<Preloaded>>,
    snapshot: Option<Box<Snapshot>>,
    files: Dependencies,
    /// Why something asked for is not in use.
    pub(crate) notes: Vec<String>,
}

impl std::fmt::Debug for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Startup")
            .field("bootstrap", &self.bootstrap)
            .field("preloaded", &self.preloaded.is_some())
            .field("snapshot", &self.snapshot.is_some())
            .finish_non_exhaustive()
    }
}

/// Host of a trial run: output cannot be kept.
#[derive(Default)]
struct TrialHost {
    wrote: Vec<u8>,
}

impl Host for TrialHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.wrote.extend(bytes.iter().take(200));
        Ok(())
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.write_stdout(bytes)
    }
}

impl Startup {
    /// Prepare what `config` asks for. `new_vm` makes a VM configured like those of the scripts.
    pub(crate) fn prepare(
        config: &StartupConfig,
        code_cache: Option<Arc<CodeCache>>,
        new_vm: &dyn Fn() -> Vm,
    ) -> Self {
        let mut startup = Self {
            code_cache,
            bootstrap: config.bootstrap.clone(),
            ..Self::default()
        };
        if let Some(file) = &config.preload {
            let vm = startup.equip(new_vm());
            match startup.preload(vm, file) {
                Ok(p) => startup.preloaded = Some(Arc::new(p)),
                Err(why) => startup.notes.push(format!("preload disabled: {why}")),
            }
        }
        if let Some(file) = config.bootstrap.as_ref().filter(|_| config.snapshot) {
            let vm = startup.equip(new_vm());
            match startup.snapshot(vm, file) {
                Ok(s) => startup.snapshot = Some(Box::new(s)),
                Err(why) => startup.notes.push(format!("snapshot disabled: {why}")),
            }
        }
        startup
    }

    /// Whether every file the trial runs depended on is as it was then. That includes trials
    /// that failed: the file may have been fixed.
    pub(crate) fn is_current(&self) -> bool {
        self.files.0.iter().all(|(path, id)| identify(path) == *id)
    }

    fn equip(&self, mut vm: Vm) -> Vm {
        vm.code_cache = self.code_cache.clone();
        vm.preloaded = self.preloaded.clone().map(|p| (p, 0));
        vm
    }

    /// Run a file on a VM of its own, up to the point where its effects would be kept.
    fn trial(&mut self, mut vm: Vm, file: &Path) -> Result<(Vm, CallFrame), String> {
        let budget = &mut vm.budget;
        budget.wall_time = Some(budget.wall_time.map_or(TRIAL_TIME, |t| t.min(TRIAL_TIME)));
        vm.trial = Some(Box::default());
        vm.report_fatals = false;
        let mut host = TrialHost::default();
        let mut frames = vm.begin()?;
        vm.note_dependency(file);
        let outcome = match vm.load_code(file) {
            Ok(Ok(program)) => vm.run_in_globals(&mut frames, program, &mut host),
            Ok(Err(diag)) => Err(diag),
            Err(e) => {
                let why = format!("{}: {e}", file.display());
                Err(vm.end_trial(why))
            }
        };
        let trial = vm.trial.take().unwrap_or_default();
        // Two writes within one tick of the clock leave the same times. Once a tick has passed,
        // every later write shows.
        if trial.files.values().flatten().any(|id| !id.settled()) {
            std::thread::sleep(CLOCK_TICK);
        }
        let stable = trial.files.iter().all(|(path, id)| identify(path) == *id);
        self.files.0.extend(trial.files);
        if !stable {
            return Err("its files are being written to".to_string());
        }
        if let Some(why) = trial.blocker {
            return Err(why);
        }
        if let Err(diag) = outcome {
            return Err(diag.message);
        }
        if !host.wrote.is_empty() {
            let text = String::from_utf8_lossy(&host.wrote);
            return Err(format!("it produces output: {}", text.trim()));
        }
        if let Some(why) = vm.unfinished_state(&frames) {
            return Err(why.to_string());
        }
        Ok((vm, frames.remove(0)))
    }

    fn preload(&mut self, vm: Vm, file: &Path) -> Result<Preloaded, String> {
        let (vm, _) = self.trial(vm, file)?;
        let mut at = HashMap::new();
        let mut units = Vec::new();
        for (i, unit) in vm.units.iter().enumerate() {
            if unit.source_path.is_some() {
                at.insert(UnitId(i), units.len());
                units.push(Arc::clone(unit));
            }
        }
        let functions = vm
            .fn_table
            .iter()
            .filter_map(|(name, f)| Some((name.clone(), (*at.get(&f.unit)?, f.func))))
            .collect();
        let classes = vm
            .declared_classes
            .iter()
            .filter_map(|(unit, idx)| {
                let unit_at = *at.get(unit)?;
                let key =
                    crate::heap::normalize_class_name(&units[unit_at].classes[*idx as usize].name);
                // Anonymous classes are declared by the expression that creates them.
                (!key.contains("@anonymous")).then_some((key, (unit_at, *idx)))
            })
            .collect();
        Ok(Preloaded {
            units,
            functions,
            classes,
        })
    }

    fn snapshot(&mut self, vm: Vm, file: &Path) -> Result<Snapshot, String> {
        let (vm, globals) = self.trial(vm, file)?;
        let snapshot = Snapshot { vm, globals };
        // Whatever cannot be copied is found out now, not by the first request.
        match snapshot.vm.duplicate(&snapshot.vm) {
            Some(_) => Ok(snapshot),
            None => Err("it leaves a generator or an operating system resource open".to_string()),
        }
    }

    /// Run a script on `vm`, which has its configuration and request data set.
    pub(crate) fn run(
        &self,
        vm: &mut Vm,
        program: Arc<Program>,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        let Some(file) = &self.bootstrap else {
            vm.preloaded = self.preloaded.clone().map(|p| (p, 0));
            return vm.execute_verified(program, host);
        };
        vm.meter = Meter::start(&vm.budget);
        let copy = self.snapshot.as_ref().and_then(|s| {
            let copy = s.vm.duplicate(vm)?;
            Some((copy, s.globals.duplicate()))
        });
        let mut frames;
        let mut result;
        if let Some((copy, globals)) = copy {
            vm.adopt(copy);
            frames = vec![globals];
            vm.bind_arguments(&mut frames[0]);
            result = Ok(ExecOutcome {
                exit_code: 0,
                steps_executed: vm.steps,
            });
        } else {
            vm.preloaded = self.preloaded.clone().map(|p| (p, 0));
            frames = vm
                .begin()
                .map_err(|why| Diagnostic::internal_error(why.to_string()))?;
            result = match vm.load_code(file) {
                Ok(Ok(boot)) => vm.run_in_globals(&mut frames, boot, host),
                Ok(Err(diag)) => Err(diag),
                Err(e) => Err(Diagnostic::runtime_error(
                    format!("Cannot read bootstrap file {}: {e}", file.display()),
                    None,
                    None,
                )),
            };
        }
        if result.is_ok() && vm.exiting.is_none() {
            result = vm.run_in_globals(&mut frames, program, host);
        }
        vm.shutdown(&mut frames, result, host)
    }
}

impl CallFrame {
    /// Copy of a frame that is not running anything.
    fn duplicate(&self) -> Self {
        let mut copy = Self::new(self.func_ref, self.regs.clone());
        if let Some(extra) = self.extra_vars() {
            copy.cold_mut().extra_vars = extra.clone();
        }
        copy
    }
}

impl Vm {
    pub(crate) fn set_code_cache(&mut self, cache: Option<Arc<CodeCache>>) {
        self.code_cache = cache;
    }

    // --- Global scope shared by a bootstrap file and the script ---

    /// Frame that holds the global variables and runs no code of its own.
    fn begin(&mut self) -> Result<Vec<CallFrame>, String> {
        self.meter = Meter::start(&self.budget);
        let empty = SourceFile::new(PathBuf::from("startup"), b"<?php ".to_vec());
        let mut program = crate::compile(&empty).map_err(|d| d.message)?;
        // Marks the unit as internal: it does not show up in traces.
        program.source_path = None;
        let main = FuncRef {
            unit: UnitId(self.units.len()),
            func: FuncId(0),
        };
        self.units.push(Arc::new(program));
        self.const_strings.push(Vec::new());
        self.load_preloaded_units();
        let registers = self.chunk(main).register_count.max(1) as usize;
        let mut frame = CallFrame::new(main, vec![Value::Undefined; registers]);
        self.bind_arguments(&mut frame);
        Ok(vec![frame])
    }

    /// Define `$argv` and `$argc`.
    fn bind_arguments(&mut self, globals: &mut CallFrame) {
        if self.cli_args.is_empty() {
            return;
        }
        let mut argv = PhpArray::new();
        for a in &self.cli_args {
            argv.push(Value::bytes(a.as_bytes()));
        }
        let argc = Value::Int(self.cli_args.len() as i64);
        let argv = Value::Array(self.heap.alloc_array(argv));
        for (name, v) in [(b"argv", argv), (b"argc", argc)] {
            let cell = self.heap.alloc_ref(v);
            if let Some(old) = globals.cold_mut().extra_vars.remove(name) {
                self.heap.release_ref(old);
            }
            globals.cold_mut().extra_vars.insert(name, cell);
        }
    }

    fn run_in_globals(
        &mut self,
        frames: &mut Vec<CallFrame>,
        program: Arc<Program>,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        self.push_include(frames, program, Reg(0), IncludeKind::Require, host)?;
        let outcome = self.run_main(frames, 1, host)?;
        let returned = std::mem::replace(&mut frames[0].regs[0], Value::Undefined);
        self.heap.release_value(&returned);
        Ok(outcome)
    }

    // --- Trial runs ---

    /// The result of a trial depends on this file, or on its absence.
    pub(super) fn note_dependency(&mut self, path: &Path) {
        if let Some(trial) = &mut self.trial {
            let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            let id = identify(&path);
            let first = *trial.files.entry(path.clone()).or_insert(id);
            if first != id {
                trial.block(format!("{} changed while it ran", path.display()));
            }
        }
    }

    /// A superglobal is being read.
    pub(super) fn note_request_data(&mut self) {
        if let Some(trial) = &mut self.trial {
            trial.block("it reads request data or the environment (superglobals)".to_string());
        }
    }

    fn end_trial(&mut self, why: String) -> Diagnostic {
        if let Some(trial) = &mut self.trial {
            trial.block(why.clone());
        }
        Diagnostic::limit_exceeded(why)
    }

    /// Refuse a call whose effects or result a trial cannot keep, before it runs.
    pub(super) fn check_trial_call(
        &mut self,
        name: &[u8],
        spec: &CallSpec,
        frames: &[CallFrame],
    ) -> Result<(), Diagnostic> {
        let name = String::from_utf8_lossy(name).into_owned();
        if PURE_FUNCTIONS.binary_search(&name.as_str()).is_ok() {
            return Ok(());
        }
        if FILE_FUNCTIONS.binary_search(&name.as_str()).is_ok()
            && let [arg] = spec.args.as_slice()
            && let Some(frame) = frames.last()
            && let Value::Bytes(path) = self.heap.deref_value(&frame.regs[arg.reg.0 as usize])
            && !path.windows(3).any(|w| w == b"://")
        {
            let path = PathBuf::from(std::ffi::OsStr::from_bytes(path));
            if !fs::metadata(&path).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
                self.note_dependency(&path);
                return Ok(());
            }
        }
        if crate::native::lookup(name.as_bytes()).is_none() {
            // An undefined function: let the call fail as usual.
            return Ok(());
        }
        // Functions behind the built-in date classes have no name a user would know.
        let why = match name.strip_prefix("__date") {
            Some(_) => "it creates a datetime object".to_string(),
            None => format!("it calls {name}()"),
        };
        Err(self.end_trial(why))
    }

    /// Refuse to create an object implemented natively.
    pub(crate) fn check_trial_object(&mut self, class: &str) -> Result<(), Diagnostic> {
        if self.trial.is_none()
            || class == "stdclass"
            || class.starts_with("reflection")
            || !is_builtin_class(class.as_bytes())
            || crate::prelude::file_of(class).is_some()
        {
            return Ok(());
        }
        Err(self.end_trial(format!("it creates a {class} object")))
    }

    /// Something that must not outlive the run that started it.
    fn unfinished_state(&self, frames: &[CallFrame]) -> Option<&'static str> {
        let found = [
            (self.exiting.is_some(), "it calls exit()"),
            (frames.len() != 1, "it did not run to its end"),
            (!self.ob_stack.is_empty(), "it leaves an output buffer open"),
            (!self.pdo.is_empty(), "it opens a database connection"),
            (
                self.streams.keys().any(|id| *id > 3),
                "it leaves a stream open",
            ),
            (
                self.http.session.active || !self.http.headers.is_empty(),
                "it starts a session or sends headers",
            ),
            (
                !self.pending_errors.is_empty()
                    || self.pending_throw.is_some()
                    || self.nested_return.is_some()
                    || !self.native_roots.is_empty()
                    || !self.native_calls.is_empty()
                    || !self.evaluating.is_empty()
                    || !self.magic_guards.is_empty()
                    || self.cloning.is_some()
                    || self.suppress_depth != 0
                    || self.destructors_disabled,
                "it did not come to rest",
            ),
        ];
        found.iter().find(|(is, _)| *is).map(|(_, why)| *why)
    }

    /// Independent copy of a VM at rest, for the script `target` is configured for. The struct
    /// is spelled out: a new field has to be classified here as state of the program, which is
    /// copied, or of the request, which is not.
    fn duplicate(&self, target: &Self) -> Option<Self> {
        let mut budget = target.budget;
        budget.memory_limit = self.ini.memory_limit();
        budget.cpu_time = self.ini.max_execution_time();
        Some(Self {
            // Program state.
            heap: self.heap.duplicate()?,
            units: self.units.clone(),
            fn_table: self.fn_table.clone(),
            fn_table_epoch: self.fn_table_epoch,
            classes: self.classes.clone(),
            classes_by_id: self.classes_by_id.clone(),
            autoloaders: self.autoloaders.clone(),
            constants: self.constants.clone(),
            superglobals: self.superglobals.clone(),
            last_json_error: self.last_json_error,
            mb: self.mb.clone(),
            date_problems: self.date_problems.clone(),
            shutdown_callbacks: self.shutdown_callbacks.clone(),
            error_handlers: self.error_handlers.clone(),
            error_handler_masks: self.error_handler_masks.clone(),
            exception_handlers: self.exception_handlers.clone(),
            default_timezone: self.default_timezone.clone(),
            last_pcre_error: self.last_pcre_error,
            fn_statics: self.fn_statics.clone(),
            const_arrays: self.const_arrays.clone(),
            const_strings: self.const_strings.clone(),
            included_files: self.included_files.clone(),
            included_order: self.included_order.clone(),
            ini: self.ini.clone(),
            gc_enabled: self.gc_enabled,
            gc_threshold: self.gc_threshold,
            prelude_units: self.prelude_units,
            preloaded: self.preloaded.clone(),
            declared_classes: self.declared_classes.clone(),
            last_error: self.last_error.clone(),
            locale: self.locale.clone(),
            random: Default::default(),
            strtok: self.strtok.clone(),
            last_uniqid: 0,
            // Configuration of the process.
            caps: Arc::clone(&target.caps),
            max_native_depth: target.max_native_depth,
            report_fatals: target.report_fatals,
            code_cache: target.code_cache.clone(),
            // The request: `adopt` keeps that of the VM it is given to.
            cli_args: Vec::new(),
            streams: HashMap::new(),
            next_stream_id: target.next_stream_id,
            raw_request_body: Vec::new(),
            http: HttpContext::default(),
            pdo: Default::default(),
            meter: Meter::start(&ExecutionBudget {
                memory_limit: None,
                ..budget
            }),
            budget,
            steps: 0,
            next_check: 0,
            // Empty in a VM at rest.
            ob_stack: Vec::new(),
            exiting: None,
            uncaught: None,
            nested_return: None,
            pending_throw: None,
            native_roots: Vec::new(),
            native_depth: 0,
            suppress_depth: 0,
            destructors_disabled: false,
            pending_errors: Vec::new(),
            handler_reporting: None,
            in_error_handler: false,
            native_calls: Vec::new(),
            rejected_call: None,
            magic_guards: HashSet::new(),
            evaluating: HashSet::new(),
            cloning: None,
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
        })
    }

    /// Become `copy`, keeping the request this VM was set up for.
    fn adopt(&mut self, mut copy: Self) {
        let names: Vec<Vec<u8>> = self.superglobals.keys().cloned().collect();
        for name in names {
            let array = self.move_superglobal(&name, &mut copy.heap);
            copy.set_superglobal_array(&name, array);
        }
        copy.cli_args = std::mem::take(&mut self.cli_args);
        copy.streams = std::mem::take(&mut self.streams);
        copy.raw_request_body = std::mem::take(&mut self.raw_request_body);
        copy.http = std::mem::take(&mut self.http);
        std::mem::swap(&mut copy.meter, &mut self.meter);
        // The limits are settings of the program. Making the copy has announced the deadlines of its
        // own meter, which is not the one in use now.
        copy.update_memory_limit();
        copy.update_time_limit();
        *self = copy;
    }

    /// Copy of a superglobal array for another heap.
    fn move_superglobal(&self, name: &[u8], to: &mut crate::heap::Heap) -> PhpArray {
        fn convert(vm: &Vm, v: &Value, to: &mut crate::heap::Heap) -> Value {
            match vm.heap.deref_value(v) {
                Value::Array(id) => {
                    let array = convert_array(vm, vm.heap.array(*id), to);
                    Value::Array(to.alloc_array(array))
                }
                scalar => scalar.clone(),
            }
        }
        fn convert_array(vm: &Vm, from: &PhpArray, to: &mut crate::heap::Heap) -> PhpArray {
            let mut out = PhpArray::new();
            for (k, v) in from.iter() {
                let v = convert(vm, v, to);
                out.insert(k.clone(), v);
            }
            out
        }
        self.read_superglobal_array(name)
            .map(|a| convert_array(self, a, to))
            .unwrap_or_default()
    }

    // --- Preloaded declarations ---

    pub(super) fn load_preloaded_units(&mut self) {
        if let Some((p, base)) = &mut self.preloaded {
            *base = self.units.len();
            self.units.extend(p.units.iter().cloned());
            self.const_strings.resize(self.units.len(), Vec::new());
        }
    }

    pub(super) fn preloaded_function(&self, lower: &[u8]) -> Option<FuncRef> {
        let (p, base) = self.preloaded.as_ref()?;
        let (unit, func) = *p.functions.get(lower)?;
        let unit = UnitId(base + unit);
        Some(FuncRef { unit, func })
    }

    pub(super) fn preloaded_class(&self, key: &str) -> Option<(UnitId, u32)> {
        let (p, base) = self.preloaded.as_ref()?;
        let (unit, idx) = *p.classes.get(key)?;
        Some((UnitId(base + unit), idx))
    }

    /// Function declared by PHP code, given its lowercase name.
    pub(crate) fn user_function(&self, lower: &[u8]) -> Option<FuncRef> {
        let own = self.fn_table.get(lower).copied();
        own.or_else(|| self.preloaded_function(lower))
    }

    pub(super) fn same_file(&self, a: UnitId, b: UnitId) -> bool {
        a != b && self.units[a.0].source_path == self.units[b.0].source_path
    }

    /// Link a preloaded class on first use. False if there is none of that name.
    pub(crate) fn load_preloaded_class(
        &mut self,
        frames: &mut Vec<CallFrame>,
        key: &str,
        host: &mut dyn Host,
    ) -> Result<bool, Diagnostic> {
        if self.classes.contains_key(key) {
            return Ok(true);
        }
        let Some((unit, idx)) = self.preloaded_class(key) else {
            return Ok(false);
        };
        self.register_class(frames, unit, idx, host, None)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_lists_are_sorted_and_exist() {
        for list in [PURE_FUNCTIONS, FILE_FUNCTIONS] {
            assert!(list.is_sorted());
            for name in list {
                let inlined = matches!(*name, "call_user_func" | "call_user_func_array");
                assert!(
                    inlined || crate::native::lookup(name.as_bytes()).is_some(),
                    "{name}"
                );
            }
        }
    }
}
