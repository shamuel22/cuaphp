//! Sessions, kept in one file each.
//!
//! cuaPHP is stricter than PHP's defaults in two ways: an ID sent by a client is used only if this
//! server created it, and the cookie is `HttpOnly`.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::heap::{ArrayKey, PhpArray};
use crate::http::prepare_session_dir;
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::{Value, given_type_name};
use crate::vm::{E_NOTICE, Vm};

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("header_remove(?string $name = null)", |vm, c| {
        if !vm.http.headers_sent {
            let name = c.given(0).then(|| c.text(0));
            let headers = &mut vm.http.headers;
            headers.retain(|(k, _)| name.as_ref().is_some_and(|n| !k.eq_ignore_ascii_case(n)));
        }
        Ok(Value::Null)
    }),
    ("session_start(array $options = [])", session_start),
    ("session_status()", |vm, _| {
        Ok(Value::Int(if vm.http.session.active { 2 } else { 1 }))
    }),
    ("session_id(?string $id = null)", |vm, c| {
        if c.given(0) {
            if refuse(vm, c, "Session ID") {
                return Ok(Value::Bool(false));
            }
            let old = std::mem::replace(&mut vm.http.session.id, c.text(0));
            return Ok(string(old));
        }
        Ok(string(vm.http.session.id.as_str()))
    }),
    ("session_create_id(string $prefix = \"\")", session_create_id),
    ("session_regenerate_id(bool $delete_old_session = false)", regenerate),
    ("session_name(?string $name = null)", session_name),
    ("session_save_path(?string $path = null)", session_save_path),
    ("session_module_name(?string $module = null)", |vm, c| {
        if c.given(0) && c.text(0) != "files" {
            let name = c.text(0);
            c.warn(vm, format!("Session handler module \"{name}\" cannot be found"));
            return Ok(Value::Bool(false));
        }
        Ok(string("files"))
    }),
    ("session_get_cookie_params()", cookie_params),
    ("session_set_cookie_params(array|int $lifetime_or_options, ?string $path = null, ?string $domain = null, ?bool $secure = null, ?bool $httponly = null)", set_cookie_params),
    ("session_cache_limiter(?string $value = null)", |vm, c| {
        setting(vm, c, "session.cache_limiter", "Session cache limiter")
    }),
    ("session_cache_expire(?int $value = null)", |vm, c| {
        let old = vm.ini.number("session.cache_expire");
        if c.given(0) && !refuse(vm, c, "Session cache expiration") {
            let minutes = c.int(0, 0).to_string();
            vm.ini.set("session.cache_expire", &minutes);
        }
        Ok(Value::Int(old))
    }),
    ("session_write_close()", close),
    ("session_commit()", close),
    // Sessions are written at the end of the script anyway.
    ("session_register_shutdown()", |_, _| Ok(Value::Null)),
    ("session_abort()", |vm, _| {
        let was_active = vm.http.session.active;
        vm.http.session.leave();
        Ok(Value::Bool(was_active))
    }),
    ("session_reset()", |vm, c| {
        Ok(Value::Bool(vm.http.session.active && load(vm, c)?))
    }),
    ("session_unset()", |vm, _| {
        let active = vm.http.session.active;
        if active {
            vm.set_superglobal_array(b"_SESSION", PhpArray::new());
        }
        Ok(Value::Bool(active))
    }),
    ("session_destroy()", |vm, c| {
        if !vm.http.session.active {
            c.warn(vm, "Trying to destroy uninitialized session");
            return Ok(Value::Bool(false));
        }
        vm.http.session.destroy(&vm.http.session_dir);
        Ok(Value::Bool(true))
    }),
    ("session_encode()", session_encode),
    ("session_decode(string $data)", session_decode),
    ("session_gc()", |vm, c| {
        if !vm.http.session.active {
            c.warn(vm, "Session cannot be garbage collected when there is no active session");
            return Ok(Value::Bool(false));
        }
        Ok(Value::Int(collect(vm)))
    }),
];

/// The session of one request.
#[derive(Debug, Clone, Default)]
pub(crate) struct Session {
    id: String,
    pub(crate) active: bool,
    /// Where `session_start()` was called, for messages.
    started: String,
    /// Exclusive lock, held while the session is active.
    lock: Option<Arc<File>>,
}

impl Session {
    /// Whether the session is still the one that held `lock`. User code that runs while a session
    /// is encoded or decoded can close it and choose another ID or directory.
    fn holds(&self, lock: Option<&Arc<File>>) -> bool {
        let same = |(a, b): (&Arc<File>, &Arc<File>)| Arc::ptr_eq(a, b);
        self.active && self.lock.as_ref().zip(lock).is_some_and(same)
    }

    /// Stop using the session. Its ID stays, so that it can be started again.
    fn leave(&mut self) {
        self.active = false;
        self.lock = None;
    }

    fn destroy(&mut self, dir: &Path) {
        remove(dir, &self.id);
        self.leave();
        self.id.clear();
    }
}

/// A file of a session, which only a valid ID may name.
fn session_file(dir: &Path, id: &str, suffix: &str) -> std::io::Result<PathBuf> {
    if !is_valid_id(id) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(dir.join(format!("sess_{id}{suffix}")))
}

fn data_path(dir: &Path, id: &str) -> std::io::Result<PathBuf> {
    session_file(dir, id, "")
}

fn lock_path(dir: &Path, id: &str) -> std::io::Result<PathBuf> {
    session_file(dir, id, ".lock")
}

/// Delete a session whose lock is held.
fn remove(dir: &Path, id: &str) {
    let _ = data_path(dir, id).and_then(fs::remove_file);
    let _ = lock_path(dir, id).and_then(fs::remove_file);
}

/// IDs become file names: nothing but these characters may pass.
fn is_valid_id(id: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b',';
    (1..=200).contains(&id.len()) && id.bytes().all(plain)
}

fn new_id() -> std::io::Result<String> {
    let random = crate::ext_hash::os_random_bytes(16).map_err(std::io::Error::other)?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

/// Warn and return true if a session is active, when `what` cannot change.
fn refuse(vm: &mut Vm, c: &mut Call, what: &str) -> bool {
    if vm.http.session.active {
        let started = &vm.http.session.started;
        let msg = format!("{what} cannot be changed when a session is active{started}");
        c.warn(vm, msg);
        return true;
    }
    if vm.http.is_web && vm.http.headers_sent {
        let msg = format!("{what} cannot be changed after headers have already been sent");
        c.warn(vm, msg);
        return true;
    }
    false
}

/// Return a directive and change it if there is an argument.
fn setting(vm: &mut Vm, c: &mut Call, name: &str, what: &str) -> NativeResult {
    let old = string(vm.ini.get(name).unwrap_or(""));
    if c.given(0) {
        if refuse(vm, c, what) {
            return Ok(Value::Bool(false));
        }
        let new = c.text(0);
        vm.ini.set(name, &new);
    }
    Ok(old)
}

fn session_start(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if vm.http.session.active {
        let started = &vm.http.session.started;
        let msg = format!(
            "session_start(): Ignoring session_start() because a session is already active{started}"
        );
        c.raise(vm, E_NOTICE, msg);
        return Ok(Value::Bool(true));
    }
    if vm.http.is_web && vm.http.headers_sent {
        c.warn(
            vm,
            "Session cannot be started after headers have already been sent",
        );
        return Ok(Value::Bool(false));
    }
    let mut read_and_close = false;
    if let Some(Value::Array(id)) = c.args.first() {
        let options = vm.heap.array(*id).clone();
        for (key, value) in options.raw_entries().iter().flatten() {
            let ArrayKey::Bytes(key) = key else { continue };
            let key = String::from_utf8_lossy(key).into_owned();
            let value = vm.heap.deref_value(value).clone();
            if !matches!(value, Value::Bytes(_) | Value::Int(_) | Value::Bool(_)) {
                let given = given_type_name(&value, &vm.heap);
                let msg = format!(
                    "session_start(): Option \"{key}\" must be of type string|int|bool, {given} given"
                );
                return Err(c.throw(vm, b"TypeError", msg));
            }
            if key == "read_and_close" {
                read_and_close = value.to_bool(&vm.heap);
                continue;
            }
            let text = String::from_utf8_lossy(&value.to_echo_bytes(&vm.heap)).into_owned();
            if vm.ini.set(&format!("session.{key}"), &text).is_none() {
                c.warn(vm, format!("Setting option \"{key}\" failed"));
            }
        }
    }

    let mut from_cookie = false;
    if vm.http.session.id.is_empty() {
        let name = ArrayKey::Bytes(vm.ini.get("session.name").unwrap_or("").into());
        let sent = vm
            .read_superglobal_array(b"_COOKIE")
            .and_then(|a| a.get(&name));
        if let Some(Value::Bytes(id)) = sent.map(|v| vm.heap.deref_value(v)) {
            let id = String::from_utf8_lossy(id).into_owned();
            // Only IDs this server created, so that nobody can choose another user's.
            if data_path(&vm.http.session_dir, &id).is_ok_and(|p| p.is_file()) {
                vm.http.session.id = id;
                from_cookie = true;
            }
        }
    } else if !is_valid_id(&vm.http.session.id) {
        vm.http.session.id.clear();
    }
    if !open(vm, c)? || !load(vm, c)? {
        vm.http.session.leave();
        return Ok(Value::Bool(false));
    }
    if !from_cookie {
        send_cookie(vm, c);
    }
    limit_caching(vm, c);
    let file = vm.units.get(c.unit.0).and_then(|u| u.source_path.clone());
    vm.http.session.started = match (file, c.line) {
        (Some(file), Some(line)) => format!(" (started from {} on line {line})", file.display()),
        _ => String::new(),
    };
    let (chance, of) = (
        vm.ini.number("session.gc_probability"),
        vm.ini.number("session.gc_divisor").max(1),
    );
    let roll = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::from(d.subsec_nanos() / 64));
    if roll % of < chance {
        collect(vm);
    }
    if read_and_close {
        vm.http.session.leave();
    }
    Ok(Value::Bool(true))
}

/// Lock the session, with a new ID if it has none, and mark it active.
fn open(vm: &mut Vm, c: &mut Call) -> Result<bool, Fail> {
    let dir = vm.http.session_dir.clone();
    let failed = |vm: &mut Vm, c: &mut Call, e: std::io::Error| {
        let why = crate::ext_fs::describe(&e);
        let msg = format!("Failed to open session in {}: {why}", dir.display());
        c.warn(vm, msg);
        Ok(false)
    };
    if let Err(e) = prepare_session_dir(&dir) {
        return failed(vm, c, e);
    }
    if vm.http.session.id.is_empty() {
        match new_id() {
            Ok(id) => vm.http.session.id = id,
            Err(e) => return failed(vm, c, e),
        }
    }
    let path = match lock_path(&dir, &vm.http.session.id) {
        Ok(path) => path,
        Err(e) => return failed(vm, c, e),
    };
    let mut pause = Duration::from_micros(200);
    loop {
        let file = match create(&path, false) {
            Ok(f) => f,
            Err(e) => return failed(vm, c, e),
        };
        match file.try_lock() {
            Ok(()) => {
                // Whoever held the lock may have deleted the session, and the file with it.
                let same = file
                    .metadata()
                    .is_ok_and(|held| fs::metadata(&path).is_ok_and(|now| now.ino() == held.ino()));
                if same {
                    vm.http.session.lock = Some(Arc::new(file));
                    vm.http.session.active = true;
                    return Ok(true);
                }
            }
            Err(fs::TryLockError::WouldBlock) => {
                // Another request of this session. Waiting counts towards the time limit.
                crate::ext_runtime::wait(vm, pause);
                vm.after_wait(c.frames)?;
                pause = (pause * 2).min(Duration::from_millis(10));
            }
            Err(fs::TryLockError::Error(e)) => return failed(vm, c, e),
        }
    }
}

fn create(path: &Path, new: bool) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .create_new(new)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

/// Read the session's data into `$_SESSION`, creating the file of a new one.
fn load(vm: &mut Vm, c: &mut Call) -> Result<bool, Fail> {
    let Ok(path) = data_path(&vm.http.session_dir, &vm.http.session.id) else {
        return Ok(false);
    };
    let lock = vm.http.session.lock.clone();
    let data = match fs::metadata(&path) {
        Ok(meta) => {
            vm.reserve_memory(c.frames, usize::try_from(meta.len()).unwrap_or(usize::MAX))?;
            fs::read(&path).unwrap_or_default()
        }
        Err(_) => {
            let _ = create(&path, true);
            Vec::new()
        }
    };
    let mut content = PhpArray::new();
    if !data.is_empty() {
        let value = c.invoke(vm, &string("unserialize"), vec![Value::bytes(data)])?;
        if !vm.http.session.holds(lock.as_ref()) {
            vm.heap.release_value(&value);
            c.warn(vm, "Session was closed while its data was decoded");
            return Ok(false);
        }
        let Value::Array(id) = value else {
            vm.heap.release_value(&value);
            // Before the warning, whose handler can close the session.
            vm.http.session.destroy(&vm.http.session_dir);
            c.warn(
                vm,
                "Failed to decode session object. Session has been destroyed",
            );
            return Ok(false);
        };
        content = vm.heap.array(id).clone();
        for (_, v) in content.raw_entries().iter().flatten() {
            vm.heap.retain_value(v);
        }
        vm.heap.release_array(id);
    }
    vm.set_superglobal_array(b"_SESSION", content);
    Ok(true)
}

/// Write `$_SESSION` to the session's file.
fn save(vm: &mut Vm, c: &mut Call) -> Result<(), Fail> {
    // A script that overwrote `$_SESSION` with something else loses nothing.
    let Some(content) = vm.read_superglobal_array(b"_SESSION").cloned() else {
        return Ok(());
    };
    for (_, v) in content.raw_entries().iter().flatten() {
        vm.heap.retain_value(v);
    }
    let content = array_value(vm, content);
    let lock = vm.http.session.lock.clone();
    let text = c.invoke(vm, &string("serialize"), vec![content])?;
    if !vm.http.session.holds(lock.as_ref()) {
        c.warn(vm, "Session was closed while its data was encoded");
        return Ok(());
    }
    let Value::Bytes(text) = text else {
        return Ok(());
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (dir, id) = (&vm.http.session_dir, &vm.http.session.id);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let suffix = format!(".{}-{unique}.tmp", std::process::id());
    // Readers see the old data or the new, never a part of it.
    let written = session_file(dir, id, &suffix).and_then(|temporary| {
        create(&temporary, true)
            .and_then(|mut f| f.write_all(&text))
            .and_then(|()| fs::rename(&temporary, data_path(dir, id)?))
            .inspect_err(|_| {
                let _ = fs::remove_file(&temporary);
            })
    });
    if let Err(e) = written {
        let why = crate::ext_fs::describe(&e);
        c.warn(vm, format!("Failed to write session data: {why}"));
    }
    Ok(())
}

fn close(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !vm.http.session.active {
        return Ok(Value::Bool(false));
    }
    let saved = save(vm, c);
    vm.http.session.leave();
    saved.map(|()| Value::Bool(true))
}

fn regenerate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let problem = if !vm.http.session.active {
        "when there is no active session"
    } else if vm.http.is_web && vm.http.headers_sent {
        "after headers have already been sent"
    } else {
        ""
    };
    if !problem.is_empty() {
        c.warn(vm, format!("Session ID cannot be regenerated {problem}"));
        return Ok(Value::Bool(false));
    }
    if c.boolean(0, false) {
        vm.http.session.destroy(&vm.http.session_dir);
    } else {
        save(vm, c)?;
        vm.http.session.leave();
        vm.http.session.id.clear();
    }
    if !open(vm, c)? {
        return Ok(Value::Bool(false));
    }
    let _ = data_path(&vm.http.session_dir, &vm.http.session.id).and_then(|p| create(&p, true));
    send_cookie(vm, c);
    Ok(Value::Bool(true))
}

fn send_cookie(vm: &mut Vm, c: &mut Call) {
    let ini = |name: &str| vm.ini.get(name).unwrap_or("").to_string();
    let on = |name: &str| !matches!(vm.ini.get(name), None | Some("" | "0"));
    let name = ini("session.name");
    let mut cookie = format!("{name}={}", vm.http.session.id);
    let lifetime = vm.ini.number("session.cookie_lifetime");
    if lifetime > 0 {
        let date = http_date(crate::date::now_unix_secs().saturating_add(lifetime));
        cookie += &format!("; expires={date}; Max-Age={lifetime}");
    }
    for (label, name) in [
        ("path", "session.cookie_path"),
        ("domain", "session.cookie_domain"),
    ] {
        let value = ini(name);
        if !value.is_empty() {
            cookie += &format!("; {label}={value}");
        }
    }
    for (label, name) in [
        ("secure", "session.cookie_secure"),
        ("Partitioned", "session.cookie_partitioned"),
        ("HttpOnly", "session.cookie_httponly"),
    ] {
        if on(name) {
            cookie += &format!("; {label}");
        }
    }
    let same_site = ini("session.cookie_samesite");
    if !same_site.is_empty() {
        cookie += &format!("; SameSite={same_site}");
    }
    let prefix = format!("{name}=");
    vm.http
        .headers
        .retain(|(k, v)| !(k.eq_ignore_ascii_case("set-cookie") && v.starts_with(&prefix)));
    let header = format!("Set-Cookie: {cookie}");
    if let Err(msg) = vm.http.add_header(&header, false, None) {
        c.warn(vm, msg);
    }
}

fn http_date(ts: i64) -> String {
    crate::date::utc_date("D, d M Y H:i:s \\G\\M\\T", ts)
}

/// Headers that keep shared caches from storing personal pages (`session.cache_limiter`).
fn limit_caching(vm: &mut Vm, c: &mut Call) {
    const PAST: &str = "Expires: Thu, 19 Nov 1981 08:52:00 GMT";
    let seconds = vm.ini.number("session.cache_expire").saturating_mul(60);
    let mut headers = match vm.ini.get("session.cache_limiter").unwrap_or("") {
        "nocache" => vec![
            PAST.to_string(),
            "Cache-Control: no-store, no-cache, must-revalidate".to_string(),
            "Pragma: no-cache".to_string(),
        ],
        "private" => vec![
            PAST.to_string(),
            format!("Cache-Control: private, max-age={seconds}"),
        ],
        "private_no_expire" => vec![format!("Cache-Control: private, max-age={seconds}")],
        "public" => {
            let until = crate::date::now_unix_secs().saturating_add(seconds);
            vec![
                format!("Expires: {}", http_date(until)),
                format!("Cache-Control: public, max-age={seconds}"),
            ]
        }
        _ => return,
    };
    if headers.len() < 3 {
        let main = c.frames.first().map_or(c.unit, |f| f.func_ref.unit);
        let path = vm.units.get(main.0).and_then(|u| u.source_path.as_ref());
        if let Some(changed) = path.and_then(|p| fs::metadata(p).ok()).map(|m| m.mtime()) {
            headers.push(format!("Last-Modified: {}", http_date(changed)));
        }
    }
    for header in headers {
        if let Err(msg) = vm.http.add_header(&header, true, None) {
            c.warn(vm, msg);
        }
    }
}

fn session_create_id(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let prefix = c.text(0);
    if !prefix.is_empty() && !is_valid_id(&prefix) {
        let rule = "Prefix cannot contain special characters. Only the A-Z, a-z, 0-9, \"-\", and \",\" characters are allowed";
        c.warn(vm, rule);
        return Ok(Value::Bool(false));
    }
    match new_id() {
        Ok(id) => Ok(string(prefix + &id)),
        Err(_) => {
            c.warn(vm, "Failed to create new ID");
            Ok(Value::Bool(false))
        }
    }
}

fn session_name(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let old = vm.ini.get("session.name").unwrap_or("").to_string();
    if c.given(0) {
        if refuse(vm, c, "Session name") {
            return Ok(Value::Bool(false));
        }
        let new = c.text(0);
        if vm.ini.set("session.name", &new).is_none() {
            c.warn(vm, format!("session.name \"{new}\" must not be numeric, empty, contain null bytes or any of the following characters \"=,;.[ \\t\\r\\n\\013\\014\""));
        }
    }
    Ok(string(old))
}

fn session_save_path(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let old = vm.http.session_dir.to_string_lossy().into_owned();
    if c.given(0) {
        if refuse(vm, c, "Session save path") {
            return Ok(Value::Bool(false));
        }
        let new = PathBuf::from(c.text(0));
        if let Err(e) = vm.caps.check_path(&new, true) {
            let why = crate::ext_fs::describe(&e);
            c.warn(vm, format!("Cannot use {}: {why}", new.display()));
            return Ok(Value::Bool(false));
        }
        vm.http.session_dir = new;
    }
    Ok(string(old))
}

/// Cookie attributes: name in the array, directive, and whether it is a flag.
const COOKIE: [(&str, &str, bool); 7] = [
    ("lifetime", "session.cookie_lifetime", false),
    ("path", "session.cookie_path", false),
    ("domain", "session.cookie_domain", false),
    ("secure", "session.cookie_secure", true),
    ("partitioned", "session.cookie_partitioned", true),
    ("httponly", "session.cookie_httponly", true),
    ("samesite", "session.cookie_samesite", false),
];

fn cookie_params(vm: &mut Vm, _: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for (key, name, flag) in COOKIE {
        let text = vm.ini.get(name).unwrap_or("");
        let value = match key {
            "lifetime" => Value::Int(vm.ini.number(name)),
            _ if flag => Value::Bool(!matches!(text, "" | "0")),
            _ => string(text),
        };
        out.insert(ArrayKey::Bytes(key.into()), value);
    }
    Ok(array_value(vm, out))
}

fn set_cookie_params(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if refuse(vm, c, "Session cookie parameters") {
        return Ok(Value::Bool(false));
    }
    let mut new: Vec<(&str, String)> = Vec::new();
    let text = |vm: &Vm, v: &Value| {
        let bytes = vm.heap.deref_value(v).to_echo_bytes(&vm.heap);
        String::from_utf8_lossy(&bytes).into_owned()
    };
    if let Value::Array(id) = &c.args[0] {
        if c.args.len() > 1 && (1..c.args.len()).any(|i| c.given(i)) {
            let rule = "must be null when argument #1 ($lifetime_or_options) is an array";
            return Err(c.value_error(vm, 1, "path", rule));
        }
        let options = vm.heap.array(*id).clone();
        for (key, value) in options.raw_entries().iter().flatten() {
            let key = match key {
                ArrayKey::Bytes(k) => String::from_utf8_lossy(k).into_owned(),
                ArrayKey::Int(_) => {
                    let rule = "Argument #1 ($lifetime_or_options) cannot contain numeric keys";
                    c.warn(vm, rule);
                    continue;
                }
            };
            match COOKIE.iter().find(|a| a.0.eq_ignore_ascii_case(&key)) {
                Some((_, name, _)) => new.push((name, text(vm, value))),
                None => c.warn(
                    vm,
                    format!(
                        "Argument #1 ($lifetime_or_options) contains an unrecognized key \"{key}\""
                    ),
                ),
            }
        }
        if new.is_empty() {
            let rule = "must contain at least 1 valid key";
            return Err(c.value_error(vm, 0, "lifetime_or_options", rule));
        }
    } else {
        let names = ["lifetime", "path", "domain", "secure", "httponly"];
        for (i, key) in names.into_iter().enumerate().filter(|(i, _)| c.given(*i)) {
            let name = COOKIE.iter().find(|a| a.0 == key).expect("listed above").1;
            new.push((name, text(vm, &c.args[i])));
        }
    }
    for (name, value) in new {
        if vm.ini.set(name, &value).is_none() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

fn session_encode(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !vm.http.session.active {
        c.warn(vm, "Cannot encode non-existent session");
        return Ok(Value::Bool(false));
    }
    let content = vm.read_superglobal_array(b"_SESSION").cloned();
    let mut out = Vec::new();
    for (key, value) in content.unwrap_or_default().raw_entries().iter().flatten() {
        let key = match key {
            ArrayKey::Bytes(k) => k,
            ArrayKey::Int(n) => {
                c.warn(vm, format!("Skipping numeric key {n}"));
                continue;
            }
        };
        if key.contains(&b'|') {
            let key = String::from_utf8_lossy(key);
            let msg = format!("Failed to write session data. Data contains invalid key \"{key}\"");
            c.warn(vm, msg);
            return Ok(Value::Bool(false));
        }
        let value = vm.heap.deref_value(value).clone();
        vm.heap.retain_value(&value);
        if let Value::Bytes(text) = c.invoke(vm, &string("serialize"), vec![value])? {
            out.extend_from_slice(key);
            out.push(b'|');
            out.extend_from_slice(&text);
        }
    }
    Ok(if out.is_empty() {
        Value::Bool(false)
    } else {
        Value::bytes(out)
    })
}

fn session_decode(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !vm.http.session.active {
        let msg = "Session data cannot be decoded when there is no active session";
        c.warn(vm, msg);
        return Ok(Value::Bool(false));
    }
    let data = c.bytes(0).to_vec();
    let mut content = vm
        .read_superglobal_array(b"_SESSION")
        .cloned()
        .unwrap_or_default();
    for (_, v) in content.raw_entries().iter().flatten() {
        vm.heap.retain_value(v);
    }
    let mut at = 0;
    while at < data.len() {
        let bar = data[at..].iter().position(|b| *b == b'|').map(|i| at + i);
        let Some((bar, end)) = bar.and_then(|b| Some((b, value_end(&data, b + 1)?))) else {
            vm.set_superglobal_array(b"_SESSION", PhpArray::new());
            for (_, v) in content.raw_entries().iter().flatten() {
                vm.heap.release_value(v);
            }
            c.warn(
                vm,
                "Failed to decode session object. Session has been destroyed",
            );
            vm.http.session.destroy(&vm.http.session_dir);
            return Ok(Value::Bool(false));
        };
        let text = Value::bytes(data[bar + 1..end].to_vec());
        let value = c.invoke(vm, &string("unserialize"), vec![text])?;
        if let Some(old) = content.insert(ArrayKey::bytes(data[at..bar].to_vec()), value) {
            vm.heap.release_value(&old);
        }
        at = end;
    }
    vm.set_superglobal_array(b"_SESSION", content);
    Ok(Value::Bool(true))
}

/// Where the serialized value at `at` ends.
fn value_end(data: &[u8], mut at: usize) -> Option<usize> {
    let find = |from: usize, byte: u8| {
        let rest = data.get(from..)?;
        rest.iter().position(|b| *b == byte).map(|i| from + i)
    };
    // `s:3:"abc"` and `O:3:"abc"`: the position after the closing quote.
    let quoted = |at: usize| {
        let colon = find(at + 2, b':')?;
        let len: usize = std::str::from_utf8(&data[at + 2..colon])
            .ok()?
            .parse()
            .ok()?;
        colon
            .checked_add(3)?
            .checked_add(len)
            .filter(|end| *end <= data.len())
    };
    let mut depth = 0usize;
    loop {
        match data.get(at)? {
            b'N' | b'b' | b'i' | b'd' | b'r' | b'R' => at = find(at, b';')? + 1,
            b's' | b'E' => at = quoted(at)? + 1,
            b'a' => {
                at = find(at, b'{')? + 1;
                depth += 1;
            }
            b'O' => {
                at = find(quoted(at)?, b'{')? + 1;
                depth += 1;
            }
            b'}' if depth > 0 => {
                at += 1;
                depth -= 1;
            }
            _ => return None,
        }
        if depth == 0 {
            return (at <= data.len()).then_some(at);
        }
    }
}

/// Delete sessions not written for `session.gc_maxlifetime` seconds, and return their number.
fn collect(vm: &Vm) -> i64 {
    let dir = &vm.http.session_dir;
    let age = u64::try_from(vm.ini.number("session.gc_maxlifetime")).unwrap_or(0);
    let Some(limit) = SystemTime::now().checked_sub(Duration::from_secs(age)) else {
        return 0;
    };
    let is_old = |path: &Path| {
        let changed = fs::metadata(path).and_then(|m| m.modified());
        changed.is_ok_and(|t| t < limit)
    };
    let mut deleted = 0;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("sess_").filter(|_| is_old(&entry.path())) else {
            continue;
        };
        if rest.ends_with(".tmp") {
            // Left by a process that was killed while writing.
            let _ = fs::remove_file(entry.path());
            continue;
        }
        let id = rest.strip_suffix(".lock").unwrap_or(rest);
        if !is_valid_id(id) || id == vm.http.session.id {
            continue;
        }
        let Ok(data) = data_path(dir, id) else {
            continue;
        };
        // In use, or used again since: leave it.
        let lock = lock_path(dir, id).and_then(|p| create(&p, false));
        let Some(_held) = lock.ok().filter(|f| f.try_lock().is_ok()) else {
            continue;
        };
        let exists = data.exists();
        if !exists || is_old(&data) {
            remove(dir, id);
            deleted += i64::from(exists);
        }
    }
    deleted
}
