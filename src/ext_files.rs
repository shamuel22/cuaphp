//! File metadata, directories, links, paths, and CSV records.

use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;

use crate::budget::ELEMENT;
use crate::ext_fs::{Backend, Stream, change, describe, find, permitted, read_line, with_stream};
use crate::ext_string::{csv_options, csv_record};
use crate::heap::{ArrayKey, PhpArray};
use crate::native::{Call, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::{E_WARNING, Vm};

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("stat(string $filename)", |vm, c| stat(vm, c, true)),
    ("lstat(string $filename)", |vm, c| stat(vm, c, false)),
    ("fstat(mixed $stream)", |vm, c| with_stream(vm, c, |vm, _, s| Ok(match &s.backend {
        Backend::File(f) => f.metadata().map_or(Value::Bool(false), |m| stat_array(vm, &m)),
        // What PHP reports for memory streams.
        Backend::Memory(m) => {
            let mode = if s.is_writable() { 0o100666 } else { 0o100444 };
            let size = m.get_ref().len() as i64;
            stat_fields(vm, [12, 0, mode, 1, 0, 0, -1, size, 0, 0, 0, -1, -1])
        }
        _ => Value::Bool(false),
    }))),
    ("fileperms(string $filename)", |vm, c| property(vm, c, |m| i64::from(m.mode()))),
    ("fileinode(string $filename)", |vm, c| property(vm, c, |m| m.ino() as i64)),
    ("fileowner(string $filename)", |vm, c| property(vm, c, |m| i64::from(m.uid()))),
    ("filegroup(string $filename)", |vm, c| property(vm, c, |m| i64::from(m.gid()))),
    ("fileatime(string $filename)", |vm, c| property(vm, c, MetadataExt::atime)),
    ("filectime(string $filename)", |vm, c| property(vm, c, MetadataExt::ctime)),
    ("filetype(string $filename)", filetype),
    ("is_executable(string $filename)", |vm, c| {
        let p = c.text(0);
        let ok = !p.is_empty()
            && matches!(find(vm, c, &p), Ok(Some(f)) if fs::metadata(&f).is_ok_and(|m| m.mode() & 0o111 != 0));
        Ok(Value::Bool(ok))
    }),
    ("clearstatcache(bool $clear_realpath_cache = false, string $filename = \"\")", |_, _| Ok(Value::Null)),
    ("chmod(string $filename, int $permissions)", |vm, c| {
        let (p, mode) = (c.text(0), c.int(1, 0) as u32 & 0o7777);
        let found = vm.caps.object(Path::new(&p), true);
        let changed = found.and_then(|f| fs::set_permissions(&f, fs::Permissions::from_mode(mode)));
        change(vm, c, &[&p], changed)
    }),
    ("symlink(string $target, string $link)", |vm, c| {
        let (target, link) = (c.text(0), c.text(1));
        // A relative target starts from the directory of the link.
        let from = Path::new(&link).parent().unwrap_or(Path::new("")).join(&target);
        if !permitted(vm, c, &from.to_string_lossy(), false) {
            return Ok(Value::Bool(false));
        }
        let at = vm.caps.entry(Path::new(&link), true);
        plain_change(vm, c, at.and_then(|at| std::os::unix::fs::symlink(&target, &at)))
    }),
    ("link(string $target, string $link)", |vm, c| {
        let (target, link) = (c.text(0), c.text(1));
        let at = |path: &str| vm.caps.entry(Path::new(path), true);
        let linked = at(&target).and_then(|old| fs::hard_link(&old, at(&link)?));
        plain_change(vm, c, linked)
    }),
    ("readlink(string $path)", |vm, c| {
        let p = c.text(0);
        if !permitted(vm, c, &p, false) {
            return Ok(Value::Bool(false));
        }
        Ok(match vm.caps.entry(Path::new(&p), false).and_then(fs::read_link) {
            Ok(to) => Value::Bytes(to.into_os_string().into_vec()),
            Err(e) => {
                c.warn(vm, describe(&e));
                Value::Bool(false)
            }
        })
    }),
    ("opendir(string $directory, mixed $context = null)", opendir),
    ("readdir(mixed $dir_handle)", |vm, c| with_stream(vm, c, |vm, c, s| match &mut s.backend {
        Backend::Dir(names, at) => {
            *at += 1;
            Ok(names.get(*at - 1).map_or(Value::Bool(false), |n| string(n.clone())))
        }
        _ => not_a_directory(vm, c),
    })),
    ("rewinddir(mixed $dir_handle)", |vm, c| with_stream(vm, c, |vm, c, s| match &mut s.backend {
        Backend::Dir(_, at) => {
            *at = 0;
            Ok(Value::Null)
        }
        _ => not_a_directory(vm, c),
    })),
    ("closedir(mixed $dir_handle)", |vm, c| {
        with_stream(vm, c, |vm, c, s| match &s.backend {
            Backend::Dir(..) => Ok(Value::Null),
            _ => not_a_directory(vm, c),
        })?;
        if let Value::Resource(id) = c.args[0] {
            vm.streams.remove(&id);
        }
        Ok(Value::Null)
    }),
    ("glob(string $pattern, int $flags = 0)", glob),
    ("fnmatch(string $pattern, string $filename, int $flags = 0)", |_, c| {
        Ok(Value::Bool(matches(c.bytes(0), c.bytes(1), c.int(2, 0))))
    }),
    ("pathinfo(string $path, int $flags = PATHINFO_ALL)", pathinfo),
    ("fpassthru(mixed $stream)", |vm, c| {
        let rest = c.invoke_held(vm, "stream_get_contents")?;
        let Value::Bytes(rest) = rest else { return Ok(Value::Int(0)) };
        c.write(vm, &rest)?;
        Ok(Value::Int(rest.len() as i64))
    }),
    ("fgetcsv(mixed $stream, ?int $length = null, string $separator = \",\", string $enclosure = \"\\\"\", string $escape = \"\\\\\")", fgetcsv),
    ("fputcsv(mixed $stream, array $fields, string $separator = \",\", string $enclosure = \"\\\"\", string $escape = \"\\\\\", string $eol = \"\\n\")", fputcsv),
    ("disk_free_space(string $directory)", |_, _| Ok(Value::Bool(false))),
];

fn not_a_directory(vm: &mut Vm, c: &Call) -> NativeResult {
    let msg = format!(
        "{}(): Argument #1 ($dir_handle) must be a valid Directory resource",
        c.name
    );
    Err(c.throw(vm, b"TypeError", msg))
}

/// `change` for functions whose warnings do not name the path.
fn plain_change(vm: &mut Vm, c: &mut Call, result: io::Result<()>) -> NativeResult {
    if let Err(e) = &result {
        c.warn(vm, describe(e));
    }
    Ok(Value::Bool(result.is_ok()))
}

fn stat_array(vm: &mut Vm, m: &fs::Metadata) -> Value {
    let fields = [
        m.dev() as i64,
        m.ino() as i64,
        i64::from(m.mode()),
        m.nlink() as i64,
        i64::from(m.uid()),
        i64::from(m.gid()),
        m.rdev() as i64,
        m.size() as i64,
        m.atime(),
        m.mtime(),
        m.ctime(),
        m.blksize() as i64,
        m.blocks() as i64,
    ];
    stat_fields(vm, fields)
}

fn stat_fields(vm: &mut Vm, fields: [i64; 13]) -> Value {
    let names = [
        "dev", "ino", "mode", "nlink", "uid", "gid", "rdev", "size", "atime", "mtime", "ctime",
        "blksize", "blocks",
    ];
    let mut out = PhpArray::new();
    for n in fields {
        out.push(Value::Int(n));
    }
    for (name, n) in names.into_iter().zip(fields) {
        out.insert(ArrayKey::Bytes(name.into()), Value::Int(n));
    }
    array_value(vm, out)
}

/// Metadata of the file argument 0 names, with PHP's warning if there is none.
fn metadata(vm: &mut Vm, c: &mut Call, follow: bool) -> Option<fs::Metadata> {
    let path = c.text(0);
    if path.is_empty() {
        return None;
    }
    let target = find(vm, c, &path).ok()?;
    let (found, how) = if follow {
        (target.and_then(|f| fs::metadata(&f).ok()), "stat")
    } else {
        let entry = vm.caps.entry(Path::new(&path), false);
        (entry.and_then(fs::symlink_metadata).ok(), "Lstat")
    };
    if found.is_none() {
        c.warn(vm, format!("{how} failed for {path}"));
    }
    found
}

fn stat(vm: &mut Vm, c: &mut Call, follow: bool) -> NativeResult {
    let found = metadata(vm, c, follow);
    Ok(found.map_or(Value::Bool(false), |m| stat_array(vm, &m)))
}

fn property(vm: &mut Vm, c: &mut Call, get: fn(&fs::Metadata) -> i64) -> NativeResult {
    let found = metadata(vm, c, true);
    Ok(found.map_or(Value::Bool(false), |m| Value::Int(get(&m))))
}

fn filetype(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Some(m) = metadata(vm, c, false) else {
        return Ok(Value::Bool(false));
    };
    let t = m.file_type();
    Ok(string(match () {
        () if t.is_symlink() => "link",
        () if t.is_dir() => "dir",
        () if t.is_file() => "file",
        () if t.is_fifo() => "fifo",
        () if t.is_char_device() => "char",
        () if t.is_block_device() => "block",
        () if t.is_socket() => "socket",
        () => "unknown",
    }))
}

// --- Directories ---

fn opendir(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let dir = c.text(0);
    if dir.is_empty() {
        return Err(c.throw(vm, b"ValueError", "Path must not be empty"));
    }
    let found = vm.caps.object(Path::new(&dir), false);
    match found.and_then(|f| fs::read_dir(&f)) {
        Ok(entries) => {
            let mut names = vec![b".".to_vec(), b"..".to_vec()];
            names.extend(entries.flatten().map(|e| e.file_name().into_vec()));
            vm.reserve_memory(c.frames, names.len() * 64)?;
            Ok(vm.add_stream(Stream::new(Backend::Dir(names, 0), false, false)))
        }
        Err(e) => {
            let msg = format!("opendir({dir}): Failed to open directory: {}", describe(&e));
            c.raise(vm, E_WARNING, msg);
            Ok(Value::Bool(false))
        }
    }
}

const FNM_NOESCAPE: i64 = 2;
const FNM_PATHNAME: i64 = 1;
const FNM_PERIOD: i64 = 4;
const FNM_CASEFOLD: i64 = 16;

/// Shell pattern matching, as `fnmatch()` of the C library does it.
fn matches(pattern: &[u8], text: &[u8], flags: i64) -> bool {
    let fold = |b: u8| match flags & FNM_CASEFOLD {
        0 => b,
        _ => b.to_ascii_lowercase(),
    };
    // Where to go on when a match fails: after the last `*`, with one more byte consumed by it.
    let mut retry: Option<(usize, usize)> = None;
    let (mut p, mut t) = (0, 0);
    let hidden = |t: usize| {
        let start = t == 0 || (flags & FNM_PATHNAME != 0 && text[t - 1] == b'/');
        flags & FNM_PERIOD != 0 && start && text.get(t) == Some(&b'.')
    };
    loop {
        let step = match (pattern.get(p), text.get(t)) {
            (None, None) => return true,
            (Some(b'*'), _) if !hidden(t) => {
                p += 1;
                retry = Some((p, t));
                continue;
            }
            (Some(b'?'), Some(&b)) if !hidden(t) && !(b == b'/' && flags & FNM_PATHNAME != 0) => {
                Some(1)
            }
            (Some(b'['), Some(&b)) if !hidden(t) && !(b == b'/' && flags & FNM_PATHNAME != 0) => {
                match class(&pattern[p + 1..], fold(b), &fold) {
                    Some((true, len)) => Some(len + 1),
                    Some((false, _)) => None,
                    None => (b == b'[').then_some(1),
                }
            }
            (Some(b'\\'), Some(&b)) if flags & FNM_NOESCAPE == 0 => match pattern.get(p + 1) {
                Some(&lit) => (fold(lit) == fold(b)).then_some(2),
                None => (b == b'\\').then_some(1),
            },
            (Some(&lit), Some(&b)) => (fold(lit) == fold(b)).then_some(1),
            _ => None,
        };
        match (step, retry) {
            (Some(n), _) => {
                p += n;
                t += 1;
            }
            (None, Some((after, from))) => {
                if from >= text.len() || (text[from] == b'/' && flags & FNM_PATHNAME != 0) {
                    return false;
                }
                retry = Some((after, from + 1));
                (p, t) = (after, from + 1);
            }
            (None, None) => return false,
        }
    }
}

/// Whether a byte is in a bracket expression (given without its `[`), and the length of that.
fn class(expr: &[u8], b: u8, fold: &impl Fn(u8) -> u8) -> Option<(bool, usize)> {
    let negated = matches!(expr.first(), Some(b'!' | b'^'));
    let start = usize::from(negated);
    let mut i = start;
    let mut found = false;
    loop {
        let low = *expr.get(i)?;
        if low == b']' && i > start {
            return Some((found != negated, i + 1));
        }
        if low == b'[' && expr.get(i + 1) == Some(&b':') {
            let len = expr[i + 2..].windows(2).position(|w| w == b":]")?;
            let test: fn(&u8) -> bool = match &expr[i + 2..i + 2 + len] {
                b"alpha" => u8::is_ascii_alphabetic,
                b"digit" => u8::is_ascii_digit,
                b"alnum" => u8::is_ascii_alphanumeric,
                b"upper" => u8::is_ascii_uppercase,
                b"lower" => u8::is_ascii_lowercase,
                b"space" => u8::is_ascii_whitespace,
                b"punct" => u8::is_ascii_punctuation,
                b"xdigit" => u8::is_ascii_hexdigit,
                _ => |_| false,
            };
            found |= test(&b);
            i += len + 4;
            continue;
        }
        let escaped = low == b'\\' && i + 1 < expr.len();
        i += usize::from(escaped);
        let low = expr[i];
        i += 1;
        let mut high = low;
        if expr.get(i) == Some(&b'-') && expr.get(i + 1).is_some_and(|&h| h != b']') {
            high = expr[i + 1];
            i += 2;
        }
        found |= (fold(low)..=fold(high)).contains(&b);
    }
}

fn glob(vm: &mut Vm, c: &mut Call) -> NativeResult {
    const MARK: i64 = 2;
    const NOSORT: i64 = 4;
    const NOCHECK: i64 = 16;
    const NOESCAPE: i64 = 64;
    const BRACE: i64 = 1024;
    const ONLYDIR: i64 = 1 << 30;
    let flags = c.int(1, 0);
    let mut patterns = vec![c.bytes(0).to_vec()];
    if flags & BRACE != 0 {
        patterns = braces(&patterns[0], 0);
    }
    let mut out = PhpArray::new();
    let mut found_any = false;
    for pattern in &patterns {
        let mut found: Vec<Vec<u8>> = vec![match pattern.first() {
            Some(b'/') => b"/".to_vec(),
            _ => Vec::new(),
        }];
        let parts: Vec<&[u8]> = pattern
            .split(|&b| b == b'/')
            .filter(|p| !p.is_empty())
            .collect();
        for (n, part) in parts.iter().enumerate() {
            let last = n + 1 == parts.len();
            let magic = part.iter().any(|b| b"*?[\\".contains(b));
            let mut next = Vec::new();
            for base in found {
                let joined = |name: &[u8]| {
                    let mut path = base.clone();
                    path.extend_from_slice(name);
                    if !last {
                        path.push(b'/');
                    }
                    path
                };
                if !magic {
                    let path = joined(part);
                    if fs::symlink_metadata(std::ffi::OsStr::from_bytes(&path)).is_ok() {
                        next.push(path);
                    }
                    continue;
                }
                let dir: &[u8] = if base.is_empty() { b"." } else { &base };
                let dir = Path::new(std::ffi::OsStr::from_bytes(dir));
                let Ok(listed) = vm.caps.object(dir, false) else {
                    continue;
                };
                let how = FNM_PERIOD
                    | if flags & NOESCAPE != 0 {
                        FNM_NOESCAPE
                    } else {
                        0
                    };
                let entries = fs::read_dir(&listed).into_iter().flatten().flatten();
                let mut names: Vec<_> = entries.map(|e| e.file_name().into_vec()).collect();
                if part.first() == Some(&b'.') {
                    names.extend([b".".to_vec(), b"..".to_vec()]);
                }
                names.retain(|name| matches(part, name, how));
                next.extend(
                    names
                        .iter()
                        .map(|n| joined(n))
                        .filter(|p| last || Path::new(std::ffi::OsStr::from_bytes(p)).is_dir()),
                );
            }
            found = next;
        }
        found.retain(|p| {
            let path = Path::new(std::ffi::OsStr::from_bytes(p));
            !p.is_empty()
                && (flags & ONLYDIR == 0 || path.is_dir())
                && vm.caps.check_path(path, false).is_ok()
        });
        if flags & NOSORT == 0 {
            found.sort();
        }
        found_any |= !found.is_empty();
        for mut path in found {
            if flags & MARK != 0 && Path::new(std::ffi::OsStr::from_bytes(&path)).is_dir() {
                path.push(b'/');
            }
            out.push(Value::Bytes(path));
        }
    }
    if !found_any && flags & NOCHECK != 0 {
        out.push(string(c.bytes(0)));
    }
    Ok(array_value(vm, out))
}

/// The patterns `{a,b}` stands for.
fn braces(pattern: &[u8], depth: usize) -> Vec<Vec<u8>> {
    let Some(open) = pattern
        .iter()
        .position(|&b| b == b'{')
        .filter(|_| depth < 16)
    else {
        return vec![pattern.to_vec()];
    };
    let (mut level, mut start) = (0, open + 1);
    let mut choices = Vec::new();
    for i in open..pattern.len() {
        match pattern[i] {
            b'{' => level += 1,
            b',' if level == 1 => {
                choices.push(&pattern[start..i]);
                start = i + 1;
            }
            b'}' => {
                level -= 1;
                if level == 0 {
                    choices.push(&pattern[start..i]);
                    let whole = choices
                        .iter()
                        .map(|ch| [&pattern[..open], ch, &pattern[i + 1..]].concat());
                    return whole
                        .flat_map(|p| braces(&p, depth + 1))
                        .take(4096)
                        .collect();
                }
            }
            _ => {}
        }
    }
    vec![pattern.to_vec()]
}

// --- Paths ---

fn pathinfo(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let flags = c.int(1, 15);
    let path = c.bytes(0).to_vec();
    let end = path.iter().rposition(|&b| b != b'/').map_or(0, |i| i + 1);
    let base = path[..end]
        .rsplit(|&b| b == b'/')
        .next()
        .unwrap_or_default()
        .to_vec();
    let dot = base.iter().rposition(|&b| b == b'.');
    let mut out = PhpArray::new();
    let mut add = |name: &str, v: Value| {
        out.insert(ArrayKey::Bytes(name.into()), v);
    };
    if flags & 1 != 0 && !path.is_empty() {
        let dir = c.invoke(vm, &string("dirname"), vec![Value::Bytes(path)])?;
        add("dirname", dir);
    }
    if flags & 2 != 0 {
        add("basename", string(base.clone()));
    }
    if let Some(i) = dot
        && flags & 4 != 0
    {
        add("extension", string(&base[i + 1..]));
    }
    if flags & 8 != 0 {
        add("filename", string(&base[..dot.unwrap_or(base.len())]));
    }
    if flags == 15 {
        return Ok(array_value(vm, out));
    }
    let first = out.raw_entries().iter().flatten().next();
    Ok(first.map_or_else(|| string(""), |(_, v)| v.clone()))
}

// --- CSV ---

fn fgetcsv(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if c.given(1) && c.int(1, 0) < 0 {
        let what = format!("must be between 0 and {}", i64::MAX);
        return Err(c.value_error(vm, 1, "length", &what));
    }
    let (sep, quote, escape) = csv_options(vm, c, 2)?;
    let mut record = Vec::new();
    let mut max = match c.int(1, 0) {
        0 => usize::MAX,
        n => usize::try_from(n).unwrap_or(usize::MAX),
    };
    // A record goes on after a line break within quotes.
    let (mut quoted, mut field_start) = (false, true);
    let mut i = 0;
    loop {
        let line = with_stream(vm, c, |vm, c, s| read_line(vm, c, s, max))?;
        // Only the first line is cut at the given length.
        max = usize::MAX;
        vm.spend(c.frames, ELEMENT + line.len())?;
        if line.is_empty() {
            break;
        }
        record.extend(line);
        while i < record.len() {
            let b = record[i];
            let quote_next = record.get(i + 1) == Some(&quote);
            if !quoted {
                // Only a quote at the start of a field, perhaps after blanks, encloses it.
                quoted = b == quote && field_start;
                field_start = b == sep || field_start && matches!(b, b' ' | b'\t');
            } else if quote_next && (b == quote || escape == Some(b)) {
                i += 1;
            } else if b == quote {
                quoted = false;
            }
            i += 1;
        }
        if !quoted {
            break;
        }
    }
    if record.is_empty() {
        return Ok(Value::Bool(false));
    }
    if matches!(&record[..], b"\n" | b"\r" | b"\r\n") {
        let mut out = PhpArray::new();
        out.push(Value::Null);
        return Ok(array_value(vm, out));
    }
    csv_record(vm, c, &record, sep, quote, escape)
}

fn fputcsv(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (sep, quote, escape) = csv_options(vm, c, 2)?;
    let Value::Array(id) = c.args[1] else {
        return Ok(Value::Bool(false));
    };
    let fields: Vec<Value> = {
        let live = vm.heap.array(id).raw_entries().iter().flatten();
        live.map(|(_, v)| v.clone()).collect()
    };
    let mut line = Vec::new();
    for (i, v) in fields.iter().enumerate() {
        if i > 0 {
            line.push(sep);
        }
        let v = vm.heap.clone_deref(v);
        let text = vm.stringify(c.frames, v, c.host)?;
        let special = |b: &u8| {
            *b == sep
                || *b == quote
                || escape == Some(*b)
                || matches!(b, b'\n' | b'\r' | b'\t' | b' ')
        };
        if !text.iter().any(special) {
            line.extend(text);
            continue;
        }
        line.push(quote);
        let mut escaped = false;
        for b in text {
            if escape == Some(b) && escape != Some(quote) {
                escaped = true;
            } else if !escaped && b == quote {
                line.push(quote);
            } else {
                escaped = false;
            }
            line.push(b);
        }
        line.push(quote);
    }
    line.extend_from_slice(if c.has(5) { c.bytes(5) } else { b"\n" });
    vm.heap.retain_value(&c.args[0]);
    let args = vec![c.args[0].clone(), Value::Bytes(line)];
    c.invoke(vm, &string("fwrite"), args)
}
