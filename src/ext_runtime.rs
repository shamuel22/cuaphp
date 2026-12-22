//! Error handling, configuration, resource limits, and process functions.

use std::time::Duration;

use crate::bytecode::ClassKind;
use crate::heap::{ArrayKey, PhpArray};
use crate::ini::IniSettings;
use crate::native::{Call, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::{
    E_ALL, E_DEPRECATED, E_USER_DEPRECATED, E_USER_ERROR, E_USER_NOTICE, E_USER_WARNING, Vm,
};

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("ini_get(string $option)", ini_get),
    (
        "ini_set(string $option, string|int|float|bool|null $value)",
        ini_set,
    ),
    ("ini_restore(string $option)", ini_restore),
    (
        "ini_get_all(?string $extension = null, bool $details = true)",
        ini_get_all,
    ),
    ("set_time_limit(int $seconds)", set_time_limit),
    ("error_reporting(?int $error_level = null)", error_reporting),
    (
        "trigger_error(string $message, int $error_level = E_USER_NOTICE)",
        trigger_error,
    ),
    (
        "user_error(string $message, int $error_level = E_USER_NOTICE)",
        trigger_error,
    ),
    (
        "set_error_handler(?callable $callback, int $error_levels = E_ALL)",
        set_error_handler,
    ),
    ("restore_error_handler()", restore_error_handler),
    (
        "set_exception_handler(?callable $callback)",
        set_exception_handler,
    ),
    ("restore_exception_handler()", restore_exception_handler),
    ("error_get_last()", error_get_last),
    ("error_clear_last()", error_clear_last),
    (
        "error_log(string $message, int $message_type = 0)",
        error_log,
    ),
    (
        "memory_get_usage(bool $real_usage = false)",
        memory_get_usage,
    ),
    (
        "memory_get_peak_usage(bool $real_usage = false)",
        memory_get_peak_usage,
    ),
    ("memory_reset_peak_usage()", memory_reset_peak_usage),
    ("gc_enable()", |vm, _| {
        vm.gc_enabled = true;
        Ok(Value::Null)
    }),
    ("gc_disable()", |vm, _| {
        vm.gc_enabled = false;
        Ok(Value::Null)
    }),
    ("spl_autoload_functions()", |vm, _| {
        let mut out = PhpArray::new();
        for cb in vm.autoloaders.clone() {
            vm.heap.retain_value(&cb);
            out.push(cb);
        }
        Ok(array_value(vm, out))
    }),
    (
        "spl_autoload_register(?callable $callback = null, bool $throw = true, bool $prepend = false)",
        autoload_register,
    ),
    (
        "spl_autoload_unregister(callable $callback)",
        autoload_unregister,
    ),
    ("get_declared_classes()", |vm, _| {
        Ok(declared(vm, |k| {
            !matches!(k, ClassKind::Interface | ClassKind::Trait)
        }))
    }),
    ("get_declared_interfaces()", |vm, _| {
        Ok(declared(vm, |k| k == ClassKind::Interface))
    }),
    ("get_declared_traits()", |vm, _| {
        Ok(declared(vm, |k| k == ClassKind::Trait))
    }),
    (
        "json_validate(string $json, int $depth = 512, int $flags = 0)",
        json_validate,
    ),
    (
        "getopt(string $short_options, array $long_options = [], mixed &$rest_index = null)",
        getopt,
    ),
    ("getdate(?int $timestamp = null)", getdate),
    ("checkdate(int $month, int $day, int $year)", checkdate),
    ("idate(string $format, ?int $timestamp = null)", |vm, c| {
        if c.bytes(0).len() != 1 {
            return Err(c.value_error(vm, 0, "format", "must be one character"));
        }
        if !b"BdhHiILmNosStUwWyYzZ".contains(&c.bytes(0)[0]) {
            return Err(c.value_error(vm, 0, "format", "must be a valid date format token"));
        }
        let args = c
            .args
            .iter()
            .filter(|v| !matches!(v, Value::Undefined | Value::Null));
        let args = args.cloned().collect();
        let v = c.invoke(vm, &string("date"), args)?;
        Ok(Value::Int(v.to_int(&vm.heap)))
    }),
    (
        "parse_ini_string(string $ini_string, bool $process_sections = false, int $scanner_mode = INI_SCANNER_NORMAL)",
        |vm, c| {
            let text = c.text(0);
            parse_ini(vm, c, &text)
        },
    ),
    (
        "parse_ini_file(string $filename, bool $process_sections = false, int $scanner_mode = INI_SCANNER_NORMAL)",
        |vm, c| {
            if c.bytes(0).is_empty() {
                return Err(c.value_error(vm, 0, "filename", "must not be empty"));
            }
            match c.invoke_held(vm, "file_get_contents")? {
                Value::Bytes(text) => parse_ini(vm, c, &String::from_utf8_lossy(&text)),
                _ => Ok(Value::Bool(false)),
            }
        },
    ),
    ("get_include_path()", |vm, _| {
        Ok(string(vm.ini.get("include_path").unwrap_or(".")))
    }),
    ("get_cfg_var(string $option)", |vm, c| {
        let name = c.text(0);
        let v = vm
            .ini
            .configured()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| string(v));
        Ok(v.unwrap_or(Value::Bool(false)))
    }),
    ("php_ini_loaded_file()", |_, _| Ok(Value::Bool(false))),
    ("php_ini_scanned_files()", |_, _| Ok(Value::Bool(false))),
    ("gethostname()", |_, _| {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname");
        Ok(name.map_or(Value::Bool(false), |n| string(n.trim())))
    }),
    ("getmyuid()", |_, _| {
        Ok(Value::Int(phpx_os::effective_uid().into()))
    }),
    ("gettimeofday(bool $as_float = false)", |vm, c| {
        let now = crate::ext_date::now_unix_float();
        if c.boolean(0, false) {
            return Ok(Value::Float(now));
        }
        let mut out = PhpArray::new();
        for (k, v) in [
            ("sec", now as i64),
            ("usec", (now.fract() * 1e6) as i64),
            ("minuteswest", 0),
            ("dsttime", 0),
        ] {
            out.insert(ArrayKey::Bytes(k.into()), Value::Int(v));
        }
        Ok(array_value(vm, out))
    }),
    ("get_included_files()", included_files),
    ("get_required_files()", included_files),
    ("gc_enabled()", |vm, _| Ok(Value::Bool(vm.gc_enabled))),
    ("getmypid()", |_, _| {
        Ok(Value::Int(i64::from(std::process::id())))
    }),
    ("sleep(int $seconds)", sleep),
    ("usleep(int $microseconds)", usleep),
    ("flush()", flush),
    ("connection_aborted()", |_, c| {
        Ok(Value::Int(i64::from(c.host.client_aborted())))
    }),
    ("connection_status()", |_, c| {
        Ok(Value::Int(i64::from(c.host.client_aborted())))
    }),
    ("ignore_user_abort(?bool $enable = null)", ignore_user_abort),
    (
        "setlocale(int $category, mixed $locales, mixed ...$rest)",
        setlocale,
    ),
    (
        "getenv(?string $name = null, bool $local_only = false)",
        getenv,
    ),
];

fn included_files(vm: &mut Vm, _: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for p in &vm.included_order {
        out.push(string(p.to_string_lossy().as_bytes()));
    }
    Ok(array_value(vm, out))
}

fn ini_get(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let v = vm.ini.get(&c.text(0)).map(string);
    Ok(v.unwrap_or(Value::Bool(false)))
}

fn ini_set(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.text(0);
    let value = String::from_utf8_lossy(&c.args[1].to_echo_bytes(&vm.heap)).into_owned();
    let Some(old) = vm.ini.set(&name, &value) else {
        return Ok(Value::Bool(false));
    };
    apply_ini(vm, &name);
    Ok(string(old))
}

/// Make a changed directive take effect.
fn apply_ini(vm: &mut Vm, name: &str) {
    match name {
        "memory_limit" => vm.update_memory_limit(),
        "max_execution_time" => vm.update_time_limit(),
        "date.timezone" => {
            vm.default_timezone = vm.ini.get(name).unwrap_or("UTC").to_string();
        }
        _ => {}
    }
}

fn ini_restore(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.text(0);
    vm.ini.restore(&name);
    apply_ini(vm, &name);
    Ok(Value::Null)
}

fn ini_get_all(vm: &mut Vm, _: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for name in IniSettings::names() {
        let v = vm.ini.get(name).map_or(Value::Null, string);
        out.insert(ArrayKey::Bytes(name.into()), v);
    }
    Ok(array_value(vm, out))
}

fn set_time_limit(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let secs = c.int(0, 0).max(0).to_string();
    let ok = vm.ini.set("max_execution_time", &secs).is_some();
    vm.update_time_limit();
    Ok(Value::Bool(ok))
}

fn error_reporting(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let old = vm
        .handler_reporting
        .unwrap_or_else(|| vm.ini.error_reporting());
    if c.given(0) {
        let new = c.int(0, E_ALL);
        vm.ini.set("error_reporting", &new.to_string());
        if vm.handler_reporting.is_some() {
            vm.handler_reporting = Some(new);
        }
    }
    Ok(Value::Int(old))
}

fn trigger_error(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let level = c.int(1, E_USER_NOTICE);
    // Built-in classes written in PHP report as the engine does.
    let internal = c
        .frames
        .last()
        .is_some_and(|f| vm.is_internal(f.func_ref.unit));
    if internal && (level == crate::vm::E_WARNING || level == E_DEPRECATED) {
        let msg = c.text(0);
        c.raise(vm, level, msg);
        return Ok(Value::Bool(true));
    }
    if !matches!(
        level,
        E_USER_ERROR | E_USER_WARNING | E_USER_NOTICE | E_USER_DEPRECATED
    ) {
        return Err(c.value_error(
            vm,
            1,
            "error_level",
            "must be one of E_USER_ERROR, E_USER_WARNING, E_USER_NOTICE, or E_USER_DEPRECATED",
        ));
    }
    let msg = c.text(0);
    if level == E_USER_ERROR {
        let note = "Passing E_USER_ERROR to trigger_error() is deprecated since 8.4, throw an exception or call exit with a string message instead";
        c.raise(vm, E_DEPRECATED, note.to_string());
        vm.note_fatal(c.frames);
    }
    c.raise(vm, level, msg);
    if level == E_USER_ERROR
        && vm
            .error_handlers
            .last()
            .is_none_or(|h| matches!(h, Value::Null))
    {
        vm.request_exit(255);
    }
    Ok(Value::Bool(true))
}

fn set_error_handler(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let prev = vm.error_handlers.last().cloned().unwrap_or(Value::Null);
    vm.heap.retain_value(&prev);
    vm.error_handlers
        .push(std::mem::replace(&mut c.args[0], Value::Null));
    vm.error_handler_masks.push(c.int(1, E_ALL));
    Ok(prev)
}

fn restore_error_handler(vm: &mut Vm, _: &mut Call) -> NativeResult {
    if let Some(old) = vm.error_handlers.pop() {
        vm.heap.release_value(&old);
        vm.error_handler_masks.pop();
    }
    Ok(Value::Bool(true))
}

fn set_exception_handler(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let prev = vm.exception_handlers.last().cloned().unwrap_or(Value::Null);
    vm.heap.retain_value(&prev);
    vm.exception_handlers
        .push(std::mem::replace(&mut c.args[0], Value::Null));
    Ok(prev)
}

fn restore_exception_handler(vm: &mut Vm, _: &mut Call) -> NativeResult {
    if let Some(old) = vm.exception_handlers.pop() {
        vm.heap.release_value(&old);
    }
    Ok(Value::Bool(true))
}

fn error_get_last(vm: &mut Vm, _: &mut Call) -> NativeResult {
    let Some(e) = vm.last_error.clone() else {
        return Ok(Value::Null);
    };
    let file = e.file.map(|p| p.to_string_lossy().into_owned());
    let mut out = PhpArray::new();
    for (k, v) in [
        ("type", Value::Int(e.level)),
        ("message", string(e.message)),
        ("file", string(file.unwrap_or_default())),
        ("line", Value::Int(i64::from(e.line))),
    ] {
        out.insert(ArrayKey::Bytes(k.into()), v);
    }
    Ok(array_value(vm, out))
}

fn error_clear_last(vm: &mut Vm, _: &mut Call) -> NativeResult {
    vm.last_error = None;
    Ok(Value::Null)
}

fn error_log(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if c.int(1, 0) != 0 && c.int(1, 0) != 4 {
        c.warn(vm, "only message types 0 and 4 are supported");
        return Ok(Value::Bool(false));
    }
    let mut msg = c.bytes(0).to_vec();
    msg.push(b'\n');
    Ok(Value::Bool(c.host.write_stderr(&msg).is_ok()))
}

fn memory_get_usage(vm: &mut Vm, _: &mut Call) -> NativeResult {
    Ok(Value::Int(vm.meter.memory_used() as i64))
}

fn memory_get_peak_usage(vm: &mut Vm, _: &mut Call) -> NativeResult {
    Ok(Value::Int(vm.meter.memory_peak() as i64))
}

fn memory_reset_peak_usage(_: &mut Vm, _: &mut Call) -> NativeResult {
    phpx_os::reset_thread_peak();
    Ok(Value::Null)
}

/// Sleep, waking at the wall deadline. The next budget check then ends the script.
fn wait(vm: &mut Vm, d: Duration) {
    std::thread::sleep(vm.meter.bounded_wait(d));
    vm.clock_moved();
}

fn sleep(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Ok(secs) = u64::try_from(c.int(0, 0)) else {
        return Err(c.value_error(vm, 0, "seconds", "must be greater than or equal to 0"));
    };
    wait(vm, Duration::from_secs(secs));
    Ok(Value::Int(0))
}

fn usleep(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Ok(us) = u64::try_from(c.int(0, 0)) else {
        return Err(c.value_error(vm, 0, "microseconds", "must be greater than or equal to 0"));
    };
    wait(vm, Duration::from_micros(us));
    Ok(Value::Null)
}

fn flush(vm: &mut Vm, c: &mut Call) -> NativeResult {
    vm.flush_response(c.host)?;
    Ok(Value::Null)
}

fn ignore_user_abort(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let old = vm.ini.get("ignore_user_abort") == Some("1");
    if c.given(0) {
        let v = if c.boolean(0, false) { "1" } else { "0" };
        vm.ini.set("ignore_user_abort", v);
    }
    Ok(Value::Int(i64::from(old)))
}

/// Only the "C"/"POSIX" locales exist: PHPX formats nothing by locale, so accepting another
/// name would be a lie. PHP also returns false for locales the system lacks.
fn setlocale(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut wanted = Vec::new();
    for v in &c.args[1..] {
        match v {
            Value::Array(id) => wanted.extend(
                vm.heap
                    .array(*id)
                    .raw_entries()
                    .iter()
                    .flatten()
                    .map(|(_, v)| v.to_echo_bytes(&vm.heap)),
            ),
            v => wanted.push(v.to_echo_bytes(&vm.heap)),
        }
    }
    for loc in wanted {
        match loc.as_slice() {
            b"0" => return Ok(string(vm.locale.clone())),
            b"" | b"C" => vm.locale = b"C".to_vec(),
            b"POSIX" | b"C.UTF-8" | b"C.utf8" => vm.locale = loc,
            _ => continue,
        }
        return Ok(string(vm.locale.clone()));
    }
    Ok(Value::Bool(false))
}

fn getenv(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if c.given(0) {
        return Ok(vm
            .caps
            .env_var(&c.text(0))
            .map_or(Value::Bool(false), string));
    }
    let mut out = PhpArray::new();
    for (k, v) in std::env::vars_os() {
        let k = k.to_string_lossy().into_owned();
        if vm.caps.may_read_env(&k) {
            let v = string(v.to_string_lossy().into_owned());
            out.insert(ArrayKey::from_value(&string(k)), v);
        }
    }
    Ok(array_value(vm, out))
}

fn autoload_register(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !c.given(0) {
        // The default loader looks for files on the include path, which PHPX does not have.
        return Ok(Value::Bool(true));
    }
    let f = c.args[0].clone();
    if vm.autoloaders.iter().any(|a| same_callback(vm, a, &f)) {
        return Ok(Value::Bool(true));
    }
    let f = std::mem::replace(&mut c.args[0], Value::Null);
    let at = if c.boolean(2, false) {
        0
    } else {
        vm.autoloaders.len()
    };
    vm.autoloaders.insert(at, f);
    Ok(Value::Bool(true))
}

fn autoload_unregister(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let f = c.args[0].clone();
    let at = vm.autoloaders.iter().position(|a| same_callback(vm, a, &f));
    if let Some(at) = at {
        let old = vm.autoloaders.remove(at);
        vm.heap.release_value(&old);
    }
    Ok(Value::Bool(at.is_some()))
}

fn same_callback(vm: &Vm, a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Bytes(a), Value::Bytes(b)) => a.eq_ignore_ascii_case(b),
        _ => a.php_identical(b, &vm.heap),
    }
}

/// Names of the declared classes of some kind, in order of declaration.
fn declared(vm: &mut Vm, wanted: fn(ClassKind) -> bool) -> Value {
    let mut out = PhpArray::new();
    for name in vm.declared_names(wanted) {
        out.push(Value::Bytes(name));
    }
    array_value(vm, out)
}

fn json_validate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let depth = if c.has(1) { c.int(1, 512) } else { 512 };
    if depth < 1 {
        return Err(c.value_error(vm, 1, "depth", "must be greater than 0"));
    }
    let flags = c.int(2, 0);
    if flags & !(1 << 20) != 0 {
        let what = "must be a valid flag (allowed flags: JSON_INVALID_UTF8_IGNORE)";
        return Err(c.value_error(vm, 2, "flags", what));
    }
    let args = vec![
        Value::Bytes(c.bytes(0).to_vec()),
        Value::Bool(true),
        Value::Int(depth),
        Value::Int(flags),
    ];
    let v = c.invoke(vm, &string("json_decode"), args)?;
    vm.heap.release_value(&v);
    Ok(Value::Bool(vm.last_json_error == 0))
}

/// `getopt()`: options of the command line, in the order they were given.
fn getopt(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let short = c.bytes(0).to_vec();
    let long: Vec<Vec<u8>> = match c.args.get(1) {
        Some(Value::Array(id)) => {
            let live = vm.heap.array(*id).raw_entries().iter().flatten();
            live.map(|(_, v)| v.to_echo_bytes(&vm.heap)).collect()
        }
        _ => Vec::new(),
    };
    // 0: no value, 1: required, 2: optional.
    let colons = |rest: &[u8]| rest.iter().take(2).take_while(|b| **b == b':').count();
    let args: Vec<Vec<u8>> = vm.cli_args.iter().map(|a| a.clone().into_bytes()).collect();
    let mut found: Vec<(Vec<u8>, Value)> = Vec::new();
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if arg == b"--" {
            i += 1;
            break;
        }
        if let Some(body) = arg.strip_prefix(b"--") {
            let eq = body.iter().position(|b| *b == b'=');
            let name = &body[..eq.unwrap_or(body.len())];
            let spec = long.iter().find_map(|l| {
                let bare = l.iter().position(|b| *b == b':').unwrap_or(l.len());
                (&l[..bare] == name).then(|| colons(&l[bare..]))
            });
            i += 1;
            match (spec, eq) {
                (None, _) => {}
                (Some(0), _) => found.push((name.to_vec(), Value::Bool(false))),
                (Some(_), Some(eq)) => found.push((name.to_vec(), string(&body[eq + 1..]))),
                (Some(1), None) => {
                    if let Some(v) = args.get(i) {
                        found.push((name.to_vec(), string(v.clone())));
                        i += 1;
                    }
                }
                (Some(_), None) => found.push((name.to_vec(), Value::Bool(false))),
            }
            continue;
        }
        let Some(mut body) = arg.strip_prefix(b"-").filter(|b| !b.is_empty()) else {
            break;
        };
        i += 1;
        while let Some((&letter, rest)) = body.split_first() {
            body = rest;
            let at = short.iter().position(|b| *b == letter && letter != b':');
            let Some(spec) = at.map(|at| colons(&short[at + 1..])) else {
                continue;
            };
            let v = match spec {
                0 => Value::Bool(false),
                _ if !rest.is_empty() => {
                    body = b"";
                    string(rest.strip_prefix(b"=").unwrap_or(rest))
                }
                1 => match args.get(i) {
                    Some(v) => {
                        i += 1;
                        string(v.clone())
                    }
                    None => continue,
                },
                _ => Value::Bool(false),
            };
            found.push((vec![letter], v));
        }
    }
    let mut out = PhpArray::new();
    for (name, v) in found {
        let key = ArrayKey::from_value(&Value::Bytes(name));
        match out.get(&key).cloned() {
            None => {
                out.insert(key, v);
            }
            Some(Value::Array(list)) => {
                vm.heap.array_mut(list).push(v);
            }
            Some(first) => {
                let mut list = PhpArray::new();
                list.push(first);
                list.push(v);
                let list = array_value(vm, list);
                out.insert(key, list);
            }
        }
    }
    if c.args.len() > 2 {
        c.assign(vm, 2, Value::Int(i as i64));
    }
    Ok(array_value(vm, out))
}

fn getdate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let ts = if c.given(0) {
        c.int(0, 0)
    } else {
        crate::ext_date::now_unix_secs()
    };
    let mut out = PhpArray::new();
    for (name, format, number) in [
        ("seconds", "s", true),
        ("minutes", "i", true),
        ("hours", "G", true),
        ("mday", "j", true),
        ("wday", "w", true),
        ("mon", "n", true),
        ("year", "Y", true),
        ("yday", "z", true),
        ("weekday", "l", false),
        ("month", "F", false),
    ] {
        let v = c.invoke(vm, &string("date"), vec![string(format), Value::Int(ts)])?;
        let v = if number {
            Value::Int(v.to_int(&vm.heap))
        } else {
            v
        };
        out.insert(ArrayKey::Bytes(name.into()), v);
    }
    out.insert(ArrayKey::Int(0), Value::Int(ts));
    Ok(array_value(vm, out))
}

fn checkdate(_: &mut Vm, c: &mut Call) -> NativeResult {
    let (m, d, y) = (c.int(0, 0), c.int(1, 0), c.int(2, 0));
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    Ok(Value::Bool(
        (1..=32767).contains(&y) && (1..=days).contains(&d),
    ))
}

/// `parse_ini_string()`, for the part of the format configuration files use.
fn parse_ini(vm: &mut Vm, c: &mut Call, text: &str) -> NativeResult {
    const RAW: i64 = 1;
    const TYPED: i64 = 2;
    let (sections, mode) = (c.boolean(1, false), c.int(2, 0));
    if !(0..=2).contains(&mode) {
        let what = "must be one of INI_SCANNER_NORMAL, INI_SCANNER_RAW, or INI_SCANNER_TYPED";
        return Err(c.value_error(vm, 2, "scanner_mode", what));
    }
    let mut out = PhpArray::new();
    let mut section: Option<ArrayKey> = None;
    let mut lines = text.lines().enumerate();
    while let Some((n, line)) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some(end) = rest.find(']') else {
                c.raise(vm, crate::vm::E_WARNING, format!("syntax error, unexpected end of file, expecting ']' in Unknown on line {}\n", n + 1));
                return Ok(Value::Bool(false));
            };
            if sections {
                let name = rest[..end].trim_matches(['"', '\'']);
                let key = ArrayKey::from_value(&string(name));
                if out.get(&key).is_none() {
                    let empty = array_value(vm, PhpArray::new());
                    out.insert(key.clone(), empty);
                }
                section = Some(key);
            }
            continue;
        }
        let (name, mut value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim().to_string()),
            None => (line, String::new()),
        };
        // A quoted value may go on for several lines.
        if mode != RAW && value.starts_with('"') {
            while value[1..].replace("\\\"", "").find('"').is_none() {
                let Some((_, more)) = lines.next() else { break };
                value.push('\n');
                value.push_str(more);
            }
        }
        let v = ini_value(vm, &value, mode == RAW, mode == TYPED);
        let target = match section.as_ref().and_then(|s| out.get(s)) {
            Some(Value::Array(id)) => Some(*id),
            _ => None,
        };
        let (base, sub) = match name.split_once('[') {
            Some((base, sub)) => (
                base.trim(),
                Some(sub.trim_end_matches(']').trim_matches(['"', '\''])),
            ),
            None => (name, None),
        };
        let key = ArrayKey::from_value(&string(base));
        let existing = match target {
            Some(id) => vm.heap.array(id).get(&key).cloned(),
            None => out.get(&key).cloned(),
        };
        let v = match sub {
            None => v,
            Some(sub) => {
                let (list, fresh) = match existing {
                    Some(Value::Array(id)) => (id, false),
                    _ => (vm.heap.alloc_array(PhpArray::new()), true),
                };
                let old = if sub.is_empty() {
                    vm.heap.array_mut(list).push(v);
                    None
                } else {
                    vm.heap
                        .array_mut(list)
                        .insert(ArrayKey::from_value(&string(sub)), v)
                };
                if let Some(old) = old {
                    vm.heap.release_value(&old);
                }
                if !fresh {
                    continue;
                }
                Value::Array(list)
            }
        };
        let old = match target {
            Some(id) => vm.heap.array_mut(id).insert(key, v),
            None => out.insert(key, v),
        };
        if let Some(old) = old {
            vm.heap.release_value(&old);
        }
    }
    Ok(array_value(vm, out))
}

fn ini_value(vm: &Vm, text: &str, raw: bool, typed: bool) -> Value {
    if let Some(rest) = text.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' if !raw && matches!(chars.peek(), Some('"' | '\\' | '\'')) => {
                    out.extend(chars.next());
                }
                ch => out.push(ch),
            }
        }
        return string(if raw { out } else { interpolate(vm, &out) });
    }
    if let Some(rest) = text.strip_prefix('\'') {
        return string(rest.split('\'').next().unwrap_or_default());
    }
    let bare = text.split(';').next().unwrap_or_default().trim_end();
    if raw {
        return string(bare);
    }
    let bare = interpolate(vm, bare);
    match bare.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" => {
            return if typed {
                Value::Bool(true)
            } else {
                string("1")
            };
        }
        "false" | "off" | "no" | "none" => {
            return if typed {
                Value::Bool(false)
            } else {
                string("")
            };
        }
        "null" => return if typed { Value::Null } else { string("") },
        _ => {}
    }
    if typed
        && let Ok(n) = bare.parse::<i64>()
        && n.to_string() == bare
    {
        return Value::Int(n);
    }
    match vm.constant(bare.as_bytes()) {
        Some(v) if !typed => string(v.to_echo_bytes(&vm.heap)),
        Some(v @ (Value::Int(_) | Value::Bool(_) | Value::Float(_) | Value::Bytes(_))) => v,
        _ => string(bare),
    }
}

/// Replace `${name}` by a directive or an environment variable.
fn interpolate(vm: &Vm, text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        let Some((name, tail)) = after.split_once('}') else {
            break;
        };
        let (name, default) = name.split_once(":-").unwrap_or((name, ""));
        out.push_str(before);
        let v = vm.ini.get(name).map(str::to_string);
        let v = v.or_else(|| vm.caps.env_var(name));
        out.push_str(v.as_deref().unwrap_or(default));
        rest = tail;
    }
    out + rest
}
