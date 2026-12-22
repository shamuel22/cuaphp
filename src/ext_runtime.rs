//! Error handling, configuration, resource limits, and process functions.

use std::time::Duration;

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
