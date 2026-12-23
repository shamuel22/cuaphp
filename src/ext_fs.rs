//! Files and streams. Every host access goes through [`crate::capability::Capabilities`].

use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::capability::{Checked, WriteMode};
use crate::heap::{ArrayKey, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "file_get_contents(string $filename, bool $use_include_path = false, mixed $context = null, int $offset = 0, ?int $length = null)",
        file_get_contents,
    ),
    (
        "file_put_contents(string $filename, mixed $data, int $flags = 0)",
        file_put_contents,
    ),
    ("file(string $filename, int $flags = 0)", file),
    ("readfile(string $filename)", readfile),
    (
        "fopen(string $filename, string $mode, bool $use_include_path = false, mixed $context = null)",
        fopen,
    ),
    ("fclose(mixed $stream)", fclose),
    ("fread(mixed $stream, int $length)", fread),
    ("fgets(mixed $stream, ?int $length = null)", fgets),
    ("fgetc(mixed $stream)", fgetc),
    (
        "fwrite(mixed $stream, string $data, ?int $length = null)",
        fwrite,
    ),
    (
        "fputs(mixed $stream, string $data, ?int $length = null)",
        fwrite,
    ),
    ("feof(mixed $stream)", feof),
    ("fflush(mixed $stream)", fflush),
    ("fseek(mixed $stream, int $offset, int $whence = 0)", fseek),
    ("ftell(mixed $stream)", ftell),
    ("rewind(mixed $stream)", rewind),
    ("ftruncate(mixed $stream, int $size)", ftruncate),
    ("flock(mixed $stream, int $operation)", flock),
    (
        "stream_get_contents(mixed $stream, ?int $length = null, int $offset = -1)",
        stream_get_contents,
    ),
    ("stream_get_meta_data(mixed $stream)", stream_get_meta_data),
    (
        "stream_get_line(mixed $stream, int $length, string $ending = \"\")",
        stream_get_line,
    ),
    ("stream_isatty(mixed $stream)", stream_isatty),
    ("stream_is_local(mixed $stream)", |vm, c| {
        // Remote streams do not exist.
        match &c.args[0] {
            Value::Resource(_) => with_stream(vm, c, |_, _, _| Ok(Value::Bool(true))),
            _ => Ok(Value::Bool(!c.text(0).contains("://"))),
        }
    }),
    ("stream_supports_lock(mixed $stream)", |vm, c| {
        with_stream(vm, c, |_, _, s| {
            Ok(Value::Bool(matches!(s.backend, Backend::File(_))))
        })
    }),
    ("is_resource(mixed $value)", is_resource),
    ("get_resource_type(mixed $resource)", get_resource_type),
    ("get_resource_id(mixed $resource)", get_resource_id),
    ("file_exists(string $filename)", |vm, c| {
        stat_bool(vm, c, |_| true)
    }),
    ("is_file(string $filename)", |vm, c| {
        stat_bool(vm, c, fs::Metadata::is_file)
    }),
    ("is_dir(string $filename)", |vm, c| {
        stat_bool(vm, c, fs::Metadata::is_dir)
    }),
    ("is_link(string $filename)", is_link),
    ("is_readable(string $filename)", is_readable),
    ("is_writable(string $filename)", is_writable),
    ("is_writeable(string $filename)", is_writable),
    ("filesize(string $filename)", |vm, c| {
        stat_int(vm, c, |m| m.len() as i64)
    }),
    ("filemtime(string $filename)", |vm, c| {
        stat_int(vm, c, |m| {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64)
        })
    }),
    ("unlink(string $filename)", unlink),
    ("rename(string $from, string $to)", rename),
    ("copy(string $from, string $to)", copy),
    (
        "mkdir(string $directory, int $permissions = 0777, bool $recursive = false)",
        mkdir,
    ),
    ("rmdir(string $directory)", rmdir),
    ("touch(string $filename)", touch),
    ("tempnam(string $directory, string $prefix)", tempnam),
    (
        "scandir(string $directory, int $sorting_order = 0)",
        scandir,
    ),
    ("realpath(string $path)", realpath),
];

const LOCK_EX_FLAG: i64 = 2;
const FILE_APPEND: i64 = 8;

/// What a stream reads from and writes to.
#[derive(Debug)]
pub(crate) enum Backend {
    File(File),
    Memory(io::Cursor<Vec<u8>>),
    /// The script's output (`php://output`) or the process's stdout.
    Output,
    Stderr,
    /// Names in a directory, and how many have been read.
    Dir(Vec<Vec<u8>>, usize),
}

#[derive(Debug)]
pub(crate) struct Stream {
    pub(crate) backend: Backend,
    readable: bool,
    writable: bool,
    append: bool,
    /// Bytes read ahead from `backend` and not consumed yet.
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    /// Name and mode it was opened with.
    uri: String,
    mode: String,
}

const READ_CHUNK: usize = 8192;

impl Stream {
    pub(crate) fn new(backend: Backend, readable: bool, writable: bool) -> Self {
        Self {
            backend,
            readable,
            writable,
            append: false,
            buf: Vec::new(),
            pos: 0,
            eof: false,
            uri: String::new(),
            mode: "r".to_string(),
        }
    }

    fn named(mut self, uri: &str, mode: &str) -> Self {
        self.uri = uri.to_string();
        self.mode = mode.to_string();
        self
    }

    pub(crate) fn is_writable(&self) -> bool {
        self.writable
    }

    /// Read more data; false at end of file.
    fn fill(&mut self) -> io::Result<bool> {
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let start = self.buf.len();
        self.buf.resize(start + READ_CHUNK, 0);
        let res = match &mut self.backend {
            Backend::File(f) => f.read(&mut self.buf[start..]),
            Backend::Memory(m) => m.read(&mut self.buf[start..]),
            Backend::Output | Backend::Stderr | Backend::Dir(..) => Ok(0),
        };
        let n = *res.as_ref().unwrap_or(&0);
        self.buf.truncate(start + n);
        if res? == 0 {
            self.eof = true;
            return Ok(false);
        }
        Ok(true)
    }

    /// The rest of the current line with its end; empty at the end of the file.
    pub(crate) fn line(&mut self) -> Vec<u8> {
        let mut scanned = 0;
        loop {
            let window = &self.buf[self.pos..];
            if let Some(i) = window[scanned..].iter().position(|b| *b == b'\n') {
                return self.take(scanned + i + 1);
            }
            scanned = window.len();
            if !matches!(self.fill(), Ok(true)) {
                return self.take(usize::MAX);
            }
        }
    }

    fn available(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let end = self.pos.saturating_add(n).min(self.buf.len());
        let out = self.buf[self.pos..end].to_vec();
        self.pos = end;
        out
    }

    /// Position the script sees, which trails the backend's by the read-ahead.
    fn tell(&mut self) -> io::Result<u64> {
        let raw = match &mut self.backend {
            Backend::File(f) => f.stream_position()?,
            Backend::Memory(m) => m.position(),
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        Ok(raw.saturating_sub(self.available() as u64))
    }

    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Current(d) => SeekFrom::Current(d - self.available() as i64),
            other => other,
        };
        let at = match &mut self.backend {
            Backend::File(f) => f.seek(to)?,
            Backend::Memory(m) => m.seek(to)?,
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        self.buf.clear();
        self.pos = 0;
        self.eof = false;
        Ok(at)
    }
}

/// Error text as PHP prints it (`strerror`, without Rust's error number suffix).
pub(crate) fn describe(e: &io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_string()
}

fn failed_to_open(vm: &mut Vm, c: &mut Call, path: &str, e: &io::Error) {
    let what = describe(e);
    let msg = format!("{}({path}): Failed to open stream: {what}", c.name);
    c.raise(vm, crate::vm::E_WARNING, msg);
}

/// Open for reading, warning on failure.
fn open_input(vm: &mut Vm, c: &mut Call, path: &str) -> Result<Option<Stream>, Fail> {
    if path == "php://input" {
        let body = io::Cursor::new(vm.raw_request_body.clone());
        return Ok(Some(Stream::new(Backend::Memory(body), true, false)));
    }
    if path.is_empty() {
        return Err(c.throw(vm, b"ValueError", "Path must not be empty"));
    }
    if let Some((scheme, _)) = path.split_once("://") {
        let msg = format!(
            "{}(): Unable to find the wrapper \"{scheme}\" - did you forget to enable it when you configured PHP?",
            c.name
        );
        c.raise(vm, crate::vm::E_WARNING, msg);
        failed_to_open(vm, c, path, &io::ErrorKind::NotFound.into());
        return Ok(None);
    }
    match vm.caps.open_read(Path::new(path)) {
        Ok(f) => Ok(Some(Stream::new(Backend::File(f), true, false))),
        Err(e) => {
            failed_to_open(vm, c, path, &e);
            Ok(None)
        }
    }
}

/// Read up to `limit` bytes, failing before the memory limit is passed.
fn read_all(
    vm: &mut Vm,
    c: &mut Call,
    s: &mut Stream,
    limit: Option<usize>,
) -> Result<io::Result<Vec<u8>>, Fail> {
    let size = match &s.backend {
        Backend::File(f) => f.metadata().map_or(0, |m| m.len() as usize),
        _ => 0,
    };
    vm.reserve_memory(c.frames, size.min(limit.unwrap_or(usize::MAX)))?;
    let want = limit.unwrap_or(usize::MAX);
    let mut out = s.take(want);
    while out.len() < want {
        match s.fill() {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => return Ok(Err(e)),
        }
        if out.len() + READ_CHUNK > out.capacity() {
            // The vector is about to double.
            vm.reserve_memory(c.frames, out.capacity())?;
        }
        out.extend_from_slice(&s.take(want - out.len()));
    }
    Ok(Ok(out))
}

fn file_get_contents(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let limit = match c.int(4, -1) {
        n if c.given(4) && n < 0 => {
            return Err(c.value_error(vm, 4, "length", "must be greater than or equal to 0"));
        }
        n => usize::try_from(n).ok(),
    };
    let Some(mut s) = open_input(vm, c, &path)? else {
        return Ok(Value::Bool(false));
    };
    let offset = c.int(3, 0).max(0) as u64;
    if offset > 0 && s.seek(SeekFrom::Start(offset)).is_err() {
        c.warn(vm, "Failed to seek to position in the stream");
        return Ok(Value::Bool(false));
    }
    match read_all(vm, c, &mut s, limit)? {
        Ok(b) => Ok(Value::Bytes(b)),
        Err(e) => {
            let msg = format!("read of {READ_CHUNK} bytes failed with {}", describe(&e));
            c.warn(vm, msg);
            Ok(string(""))
        }
    }
}

fn file_put_contents(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let flags = c.int(2, 0);
    let data = match &c.args[1] {
        Value::Array(id) => {
            let arr = vm.heap.array(*id);
            let mut all = Vec::new();
            for (_, v) in arr.raw_entries().iter().flatten() {
                all.extend_from_slice(&v.to_echo_bytes(&vm.heap));
            }
            all
        }
        v => v.to_echo_bytes(&vm.heap),
    };
    if path.is_empty() {
        return Err(c.throw(vm, b"ValueError", "Path must not be empty"));
    }
    if path == "php://output" || path == "php://stdout" {
        let _ = vm.write_output(&data, c.host);
        return Ok(Value::Int(data.len() as i64));
    }
    let mode = if flags & FILE_APPEND != 0 {
        WriteMode::Append
    } else if flags & LOCK_EX_FLAG != 0 {
        // Truncate only once the lock is held.
        WriteMode::Create
    } else {
        WriteMode::Truncate
    };
    let written = vm
        .caps
        .open_write(Path::new(&path), mode, false)
        .and_then(|mut f| {
            if flags & LOCK_EX_FLAG != 0 {
                f.lock()?;
                if mode == WriteMode::Create {
                    f.set_len(0)?;
                }
            }
            f.write_all(&data)
        });
    match written {
        Ok(()) => Ok(Value::Int(data.len() as i64)),
        Err(e) => {
            failed_to_open(vm, c, &path, &e);
            Ok(Value::Bool(false))
        }
    }
}

fn file(vm: &mut Vm, c: &mut Call) -> NativeResult {
    const IGNORE_NEW_LINES: i64 = 2;
    const SKIP_EMPTY_LINES: i64 = 4;
    let path = c.text(0);
    let flags = c.int(1, 0);
    let Some(mut s) = open_input(vm, c, &path)? else {
        return Ok(Value::Bool(false));
    };
    let Ok(data) = read_all(vm, c, &mut s, None)? else {
        return Ok(Value::Bool(false));
    };
    let mut out = PhpArray::new();
    for line in data.split_inclusive(|b| *b == b'\n') {
        let mut line = line;
        if flags & IGNORE_NEW_LINES != 0 {
            line = line.strip_suffix(b"\n").unwrap_or(line);
            line = line.strip_suffix(b"\r").unwrap_or(line);
            if flags & SKIP_EMPTY_LINES != 0 && line.is_empty() {
                continue;
            }
        }
        out.push(string(line));
    }
    Ok(array_value(vm, out))
}

fn readfile(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let Some(mut s) = open_input(vm, c, &path)? else {
        return Ok(Value::Bool(false));
    };
    let mut total = 0;
    while let Ok(true) = s.fill() {
        let chunk = s.take(usize::MAX - s.pos);
        total += chunk.len();
        vm.emit_output(&chunk, c)?;
    }
    Ok(Value::Int(total as i64))
}

fn fopen(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let mode: String = c.text(1).chars().filter(|m| !"bte".contains(*m)).collect();
    if vm.streams.len() >= vm.stream_limit() {
        let msg = format!(
            "{}({path}): Failed to open stream: Too many open files",
            c.name
        );
        c.raise(vm, crate::vm::E_WARNING, msg);
        return Ok(Value::Bool(false));
    }
    let plus = mode.ends_with('+');
    let write_mode = match mode.trim_end_matches('+') {
        "r" if !plus => None,
        "r" => Some(WriteMode::Update),
        "w" => Some(WriteMode::Truncate),
        "a" => Some(WriteMode::Append),
        "x" => Some(WriteMode::CreateNew),
        "c" => Some(WriteMode::Create),
        _ => {
            let msg = format!(
                "{}({path}): Failed to open stream: `{}' is not a valid mode for fopen",
                c.name,
                c.text(1)
            );
            c.raise(vm, crate::vm::E_WARNING, msg);
            return Ok(Value::Bool(false));
        }
    };
    let special = match path.as_str() {
        "php://memory" => Some((Backend::Memory(io::Cursor::default()), true)),
        p if p == "php://temp" || p.starts_with("php://temp/") => {
            Some((Backend::Memory(io::Cursor::default()), true))
        }
        "php://output" | "php://stdout" => Some((Backend::Output, false)),
        "php://stderr" => Some((Backend::Stderr, false)),
        _ => None,
    };
    let stream = if let Some((backend, readable)) = special {
        // Memory can be opened for reading only; it is then empty.
        let writable = !readable || write_mode.is_some();
        let mut s = Stream::new(backend, readable, writable);
        s.append = readable && write_mode == Some(WriteMode::Append);
        s
    } else if let Some(wm) = write_mode {
        if path.is_empty() {
            return Err(c.throw(vm, b"ValueError", "Path must not be empty"));
        }
        match vm.caps.open_write(Path::new(&path), wm, plus) {
            Ok(f) => {
                let mut s = Stream::new(Backend::File(f), plus, true);
                s.append = wm == WriteMode::Append;
                s
            }
            Err(e) => {
                failed_to_open(vm, c, &path, &e);
                return Ok(Value::Bool(false));
            }
        }
    } else {
        match open_input(vm, c, &path)? {
            Some(s) => s,
            None => return Ok(Value::Bool(false)),
        }
    };
    Ok(vm.add_stream(stream.named(&path, &c.text(1))))
}

fn stream_get_meta_data(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |vm, _, s| {
        let (mut wrapper, mut mode) = ("PHP", s.mode.clone());
        let (kind, seekable) = match &s.backend {
            Backend::File(f) => {
                if !s.uri.starts_with("php://") {
                    wrapper = "plainfile";
                }
                ("STDIO", f.metadata().is_ok_and(|m| m.is_file()))
            }
            Backend::Memory(_) => {
                mode = match (s.writable, s.append) {
                    (false, _) => "rb",
                    (true, false) => "w+b",
                    (true, true) => "a+b",
                }
                .to_string();
                let kind = match s.uri.as_str() {
                    "php://input" => "Input",
                    "php://memory" => "MEMORY",
                    _ => "TEMP",
                };
                (kind, true)
            }
            Backend::Output if s.uri == "php://output" => {
                mode = "wb".to_string();
                ("Output", false)
            }
            Backend::Output | Backend::Stderr => ("STDIO", false),
            Backend::Dir(..) => {
                wrapper = "plainfile";
                ("dir", true)
            }
        };
        let mut out = PhpArray::new();
        let mut set = |k: &str, v| {
            out.insert(ArrayKey::Bytes(k.into()), v);
        };
        if kind != "TEMP" {
            set("timed_out", Value::Bool(false));
            set("blocked", Value::Bool(true));
            set("eof", Value::Bool(s.eof && s.available() == 0));
        }
        set("wrapper_type", string(wrapper));
        set("stream_type", string(kind));
        set("mode", string(mode));
        set("unread_bytes", Value::Int(s.available() as i64));
        set("seekable", Value::Bool(seekable));
        if !s.uri.is_empty() {
            set("uri", string(s.uri.as_str()));
        }
        Ok(array_value(vm, out))
    })
}

fn stream_get_line(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let max = match c.int(1, 0) {
        0 => usize::MAX,
        n => match usize::try_from(n) {
            Ok(n) => n,
            Err(_) => {
                let rule = "must be greater than or equal to 0";
                return Err(c.value_error(vm, 1, "length", rule));
            }
        },
    };
    let end = c.bytes(2).to_vec();
    with_stream(vm, c, |vm, c, s| {
        if !s.readable {
            return not_readable(vm, c);
        }
        let mut scanned: usize = 0;
        loop {
            let window = &s.buf[s.pos..];
            if !end.is_empty() {
                // The delimiter may have arrived in two pieces.
                let from = scanned.saturating_sub(end.len() - 1);
                let found = window[from..]
                    .windows(end.len())
                    .position(|w| w == end.as_slice());
                if let Some(i) = found.map(|i| from + i).filter(|i| *i <= max) {
                    let line = s.take(i);
                    s.take(end.len());
                    return Ok(Value::Bytes(line));
                }
            }
            scanned = window.len();
            if scanned >= max {
                return Ok(Value::Bytes(s.take(max)));
            }
            vm.reserve_memory(c.frames, scanned)?;
            if !matches!(s.fill(), Ok(true)) {
                let rest = s.take(max);
                let done = rest.is_empty();
                return Ok(if done {
                    Value::Bool(false)
                } else {
                    Value::Bytes(rest)
                });
            }
        }
    })
}

fn stream_isatty(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, s| {
        Ok(Value::Bool(match &s.backend {
            Backend::File(f) => f.is_terminal(),
            Backend::Output if s.uri != "php://output" => io::stdout().is_terminal(),
            Backend::Stderr => io::stderr().is_terminal(),
            _ => false,
        }))
    })
}

impl Vm {
    pub(crate) fn add_stream(&mut self, stream: Stream) -> Value {
        let id = self.next_stream_id;
        self.next_stream_id += 1;
        self.streams.insert(id, stream);
        Value::Resource(id)
    }

    /// Define `STDIN`, `STDOUT` and `STDERR`, which only the CLI has.
    pub fn define_std_streams(&mut self) {
        // Reading "/dev/stdin" would reopen the file; a duplicate shares its position.
        use std::os::fd::AsFd;
        let stdin = io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map(|fd| Stream::new(Backend::File(File::from(fd)), true, false));
        let stdin = stdin
            .unwrap_or_else(|_| Stream::new(Backend::Memory(io::Cursor::default()), true, false));
        for (name, s) in [
            ("STDIN", stdin.named("php://stdin", "r")),
            (
                "STDOUT",
                Stream::new(Backend::Output, false, true).named("php://stdout", "wb"),
            ),
            (
                "STDERR",
                Stream::new(Backend::Stderr, false, true).named("php://stderr", "wb"),
            ),
        ] {
            let v = self.add_stream(s);
            self.constants.insert(name.into(), v);
        }
    }

    /// Print from a native function.
    pub(crate) fn emit_output(&mut self, bytes: &[u8], c: &mut Call) -> Result<(), Fail> {
        self.write_output(bytes, c.host).map_err(|e| {
            Fail::Abort(crate::host::Diagnostic::runtime_error(
                format!("stdout write error: {e}"),
                None,
                c.line,
            ))
        })
    }
}

/// Take the stream out of the table for the duration of `op`, so `op` can use the VM.
pub(crate) fn with_stream<T>(
    vm: &mut Vm,
    c: &mut Call,
    op: impl FnOnce(&mut Vm, &mut Call, &mut Stream) -> Result<T, Fail>,
) -> Result<T, Fail> {
    let id = match &c.args[0] {
        Value::Resource(id) => *id,
        other => {
            let msg = format!(
                "{}(): Argument #1 ($stream) must be of type resource, {} given",
                c.name,
                crate::value::given_type_name(other, &vm.heap)
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
    };
    let Some(mut s) = vm.streams.remove(&id) else {
        let msg = format!(
            "{}(): Argument #1 ($stream) must be an open stream resource",
            c.name
        );
        return Err(c.throw(vm, b"TypeError", msg));
    };
    let res = op(vm, c, &mut s);
    vm.streams.insert(id, s);
    res
}

fn fclose(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, _| Ok(()))?;
    if let Value::Resource(id) = c.args[0] {
        vm.streams.remove(&id);
    }
    Ok(Value::Bool(true))
}

fn not_readable(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let msg = format!(
        "{}(): Read of {READ_CHUNK} bytes failed with errno=9 Bad file descriptor",
        c.name
    );
    c.raise(vm, crate::vm::E_NOTICE, msg);
    Ok(Value::Bool(false))
}

fn fread(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let len = c.int(1, 0);
    if len <= 0 {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    }
    with_stream(vm, c, |vm, c, s| {
        if !s.readable {
            return not_readable(vm, c);
        }
        Ok(read_all(vm, c, s, Some(len as usize))?.map_or(Value::Bool(false), Value::Bytes))
    })
}

fn stream_get_contents(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let limit = usize::try_from(c.int(1, -1)).ok();
    let offset = c.int(2, -1);
    with_stream(vm, c, |vm, c, s| {
        if offset >= 0 && s.seek(SeekFrom::Start(offset as u64)).is_err() {
            return Ok(Value::Bool(false));
        }
        Ok(read_all(vm, c, s, limit)?.map_or(Value::Bool(false), Value::Bytes))
    })
}

fn fgets(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if c.given(1) && c.int(1, 0) <= 0 {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    }
    let max = if c.given(1) {
        (c.int(1, 0) - 1) as usize
    } else {
        usize::MAX
    };
    with_stream(vm, c, |vm, c, s| {
        if !s.readable {
            return not_readable(vm, c);
        }
        let mut scanned = 0;
        loop {
            let window = &s.buf[s.pos..];
            if let Some(i) = window[scanned..].iter().position(|b| *b == b'\n') {
                return Ok(Value::Bytes(s.take((scanned + i + 1).min(max))));
            }
            scanned = window.len();
            if scanned >= max {
                return Ok(Value::Bytes(s.take(max)));
            }
            vm.reserve_memory(c.frames, scanned)?;
            if !matches!(s.fill(), Ok(true)) {
                let rest = s.take(max);
                return Ok(if rest.is_empty() {
                    Value::Bool(false)
                } else {
                    Value::Bytes(rest)
                });
            }
        }
    })
}

fn fgetc(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, s| {
        if s.available() == 0 && !matches!(s.fill(), Ok(true)) {
            return Ok(Value::Bool(false));
        }
        Ok(Value::Bytes(s.take(1)))
    })
}

fn fwrite(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut data = c.bytes(1).to_vec();
    if c.given(2) {
        data.truncate(c.int(2, 0).max(0) as usize);
    }
    with_stream(vm, c, |vm, c, s| {
        if !s.writable {
            let msg = format!(
                "fwrite(): Write of {} bytes failed with errno=9 Bad file descriptor",
                data.len()
            );
            c.raise(vm, crate::vm::E_NOTICE, msg);
            return Ok(Value::Bool(false));
        }
        if s.available() > 0 && !s.append {
            // Writes happen at the position the script sees.
            let _ = s.seek(SeekFrom::Current(0));
        }
        let res = match &mut s.backend {
            Backend::File(f) => f.write_all(&data),
            Backend::Memory(m) => {
                vm.reserve_memory(c.frames, data.len())?;
                if s.append {
                    let end = m.get_ref().len() as u64;
                    m.set_position(end);
                }
                m.write_all(&data)
            }
            Backend::Output => vm.write_output(&data, c.host),
            Backend::Stderr => c.host.write_stderr(&data),
            Backend::Dir(..) => Err(io::ErrorKind::Unsupported.into()),
        };
        Ok(match res {
            Ok(()) => Value::Int(data.len() as i64),
            Err(_) => Value::Bool(false),
        })
    })
}

fn feof(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, s| {
        Ok(Value::Bool(s.eof && s.available() == 0))
    })
}

fn fflush(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, _| Ok(Value::Bool(true)))
}

fn fseek(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let off = c.int(1, 0);
    let to = match c.int(2, 0) {
        0 => u64::try_from(off).ok().map(SeekFrom::Start),
        1 => Some(SeekFrom::Current(off)),
        2 => Some(SeekFrom::End(off)),
        _ => None,
    };
    with_stream(vm, c, |_, _, s| {
        let ok = to.is_some_and(|to| s.seek(to).is_ok());
        Ok(Value::Int(if ok { 0 } else { -1 }))
    })
}

fn ftell(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, s| {
        Ok(s.tell()
            .map_or(Value::Bool(false), |p| Value::Int(p as i64)))
    })
}

fn rewind(vm: &mut Vm, c: &mut Call) -> NativeResult {
    with_stream(vm, c, |_, _, s| {
        Ok(Value::Bool(s.seek(SeekFrom::Start(0)).is_ok()))
    })
}

fn ftruncate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Ok(size) = usize::try_from(c.int(1, 0)) else {
        return Err(c.value_error(vm, 1, "size", "must be greater than or equal to 0"));
    };
    with_stream(vm, c, |vm, c, s| {
        let ok = match &mut s.backend {
            Backend::File(f) if s.writable => f.set_len(size as u64).is_ok(),
            Backend::Memory(m) => {
                vm.reserve_memory(c.frames, size)?;
                m.get_mut().resize(size, 0);
                true
            }
            _ => false,
        };
        Ok(Value::Bool(ok))
    })
}

fn flock(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let op = c.int(1, 0);
    let deadline = vm.meter.wall_deadline();
    with_stream(vm, c, |_, _, s| {
        let Backend::File(f) = &s.backend else {
            return Ok(Value::Bool(false));
        };
        let try_once = || match op & 3 {
            1 => f.try_lock_shared().is_ok(),
            2 => f.try_lock().is_ok(),
            3 => f.unlock().is_ok(),
            _ => false,
        };
        let block = op & 4 == 0 && matches!(op & 3, 1 | 2);
        let mut ok = try_once();
        // Poll instead of blocking in the kernel so the wall deadline applies.
        while !ok && block && deadline.is_none_or(|d| std::time::Instant::now() < d) {
            std::thread::sleep(std::time::Duration::from_millis(5));
            ok = try_once();
        }
        Ok(Value::Bool(ok))
    })
}

fn is_resource(vm: &mut Vm, c: &mut Call) -> NativeResult {
    Ok(Value::Bool(
        matches!(&c.args[0], Value::Resource(id) if vm.streams.contains_key(id)),
    ))
}

fn get_resource_type(vm: &mut Vm, c: &mut Call) -> NativeResult {
    match &c.args[0] {
        Value::Resource(id) if vm.streams.contains_key(id) => Ok(string("stream")),
        Value::Resource(_) => Ok(string("Unknown")),
        _ => Err(c.throw(
            vm,
            b"TypeError",
            "get_resource_type(): Argument #1 ($resource) must be of type resource",
        )),
    }
}

fn get_resource_id(vm: &mut Vm, c: &mut Call) -> NativeResult {
    match &c.args[0] {
        Value::Resource(id) => Ok(Value::Int(*id)),
        _ => Err(c.throw(
            vm,
            b"TypeError",
            "get_resource_id(): Argument #1 ($resource) must be of type resource",
        )),
    }
}

/// Check a path before a metadata operation, warning when the profile denies it.
pub(crate) fn permitted(vm: &mut Vm, c: &mut Call, path: &str, write: bool) -> bool {
    match vm.caps.check_path(Path::new(path), write) {
        Ok(()) => true,
        Err(e) => {
            c.warn(vm, describe(&e));
            false
        }
    }
}

/// The file a path leads to, for reading its metadata. `None` if it is missing. Warns and fails
/// when the profile denies it.
pub(crate) fn find(vm: &mut Vm, c: &mut Call, path: &str) -> Result<Option<Checked>, Refused> {
    match vm.caps.object(Path::new(path), false) {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            c.warn(vm, describe(&e));
            Err(Refused)
        }
    }
}

/// The profile denied access, and the script has been told.
pub(crate) struct Refused;

fn stat_bool(vm: &mut Vm, c: &mut Call, test: impl Fn(&fs::Metadata) -> bool) -> NativeResult {
    let path = c.text(0);
    let ok = !path.is_empty()
        && matches!(find(vm, c, &path), Ok(Some(f)) if fs::metadata(&f).is_ok_and(|m| test(&m)));
    Ok(Value::Bool(ok))
}

fn stat_int(vm: &mut Vm, c: &mut Call, get: impl Fn(&fs::Metadata) -> i64) -> NativeResult {
    let path = c.text(0);
    let Ok(found) = find(vm, c, &path) else {
        return Ok(Value::Bool(false));
    };
    match found.and_then(|f| fs::metadata(&f).ok()) {
        Some(m) => Ok(Value::Int(get(&m))),
        None => {
            c.warn(vm, format!("stat failed for {path}"));
            Ok(Value::Bool(false))
        }
    }
}

fn is_link(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let ok = permitted(vm, c, &path, false)
        && vm
            .caps
            .entry(Path::new(&path), false)
            .and_then(fs::symlink_metadata)
            .is_ok_and(|m| m.is_symlink());
    Ok(Value::Bool(ok))
}

fn is_readable(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let ok = matches!(find(vm, c, &path),
        Ok(Some(f)) if File::open(&f).is_ok() || fs::read_dir(&f).is_ok());
    Ok(Value::Bool(ok))
}

fn is_writable(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let path = c.text(0);
    let Ok(found) = vm.caps.object(Path::new(&path), true) else {
        return Ok(Value::Bool(false));
    };
    let Ok(meta) = fs::metadata(&found) else {
        return Ok(Value::Bool(false));
    };
    let ok = if meta.is_dir() {
        phpx_os::may_write(found.as_ref())
    } else {
        fs::OpenOptions::new().write(true).open(&found).is_ok()
    };
    Ok(Value::Bool(ok))
}

/// Report a filesystem change, warning `func(path): reason` on failure.
pub(crate) fn change(
    vm: &mut Vm,
    c: &mut Call,
    paths: &[&str],
    result: io::Result<()>,
) -> NativeResult {
    match result {
        Ok(()) => Ok(Value::Bool(true)),
        Err(e) => {
            let msg = if c.name == "mkdir" {
                format!("mkdir(): {}", describe(&e))
            } else {
                format!("{}({}): {}", c.name, paths.join(","), describe(&e))
            };
            c.raise(vm, crate::vm::E_WARNING, msg);
            Ok(Value::Bool(false))
        }
    }
}

fn unlink(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let p = c.text(0);
    let removed = vm.caps.entry(Path::new(&p), true);
    let removed = removed.and_then(|at| fs::remove_file(&at));
    change(vm, c, &[&p], removed)
}

fn rename(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (from, to) = (c.text(0), c.text(1));
    let at = |path: &str| vm.caps.entry(Path::new(path), true);
    let renamed = at(&from).and_then(|old| fs::rename(&old, at(&to)?));
    change(vm, c, &[&from, &to], renamed)
}

fn copy(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (from, to) = (c.text(0), c.text(1));
    let res = vm.caps.open_read(Path::new(&from)).and_then(|mut src| {
        let mut dst = vm
            .caps
            .open_write(Path::new(&to), WriteMode::Truncate, false)?;
        io::copy(&mut src, &mut dst).map(|_| ())
    });
    match res {
        Ok(()) => Ok(Value::Bool(true)),
        Err(e) => {
            failed_to_open(vm, c, &from, &e);
            Ok(Value::Bool(false))
        }
    }
}

fn mkdir(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let p = c.text(0);
    let mode = (c.int(1, 0o777) & 0o7777) as u32;
    // Rust treats an existing directory as success when recursive; PHP does not.
    let recursive = c.boolean(2, false) && !Path::new(&p).exists();
    let created = vm.caps.create_dir(Path::new(&p), mode, recursive);
    change(vm, c, &[&p], created)
}

fn rmdir(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let p = c.text(0);
    let removed = vm.caps.entry(Path::new(&p), true);
    let removed = removed.and_then(|at| fs::remove_dir(&at));
    change(vm, c, &[&p], removed)
}

fn touch(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let p = c.text(0);
    let file = vm.caps.open_write(Path::new(&p), WriteMode::Append, false);
    let touched = file.and_then(|f| f.set_modified(std::time::SystemTime::now()));
    change(vm, c, &[&p], touched)
}

fn tempnam(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut dir = c.text(0);
    if dir.is_empty() || !Path::new(&dir).is_dir() {
        dir = std::env::temp_dir().display().to_string();
    }
    let prefix: String = c.text(1).chars().filter(|ch| *ch != '/').take(63).collect();
    for _ in 0..16 {
        let Ok(rand) = crate::ext_hash::os_random_bytes(4) else {
            break;
        };
        let suffix = String::from_utf8_lossy(&crate::ext_hash::to_hex(&rand)).into_owned();
        let path = Path::new(&dir).join(format!("{prefix}{}", &suffix[..6]));
        match vm.caps.open_write(&path, WriteMode::CreateNew, false) {
            Ok(f) => {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
                return Ok(string(path.display().to_string()));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                c.warn(vm, describe(&e));
                break;
            }
        }
    }
    Ok(Value::Bool(false))
}

fn scandir(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let dir = c.text(0);
    let listing = vm
        .caps
        .object(Path::new(&dir), false)
        .and_then(|found| fs::read_dir(&found));
    match listing {
        Ok(rd) => {
            let mut names = vec![b".".to_vec(), b"..".to_vec()];
            names.extend(
                rd.flatten()
                    .map(|e| std::os::unix::ffi::OsStringExt::into_vec(e.file_name())),
            );
            names.sort();
            if c.int(1, 0) == 1 {
                names.reverse();
            }
            let mut out = PhpArray::new();
            for n in names {
                out.push(Value::Bytes(n));
            }
            Ok(array_value(vm, out))
        }
        Err(e) => {
            let msg = format!("scandir({dir}): Failed to open directory: {}", describe(&e));
            c.raise(vm, crate::vm::E_WARNING, msg);
            c.warn(vm, "(errno 2): No such file or directory");
            Ok(Value::Bool(false))
        }
    }
}

fn realpath(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let p = c.text(0);
    let p = if p.is_empty() { ".".to_string() } else { p };
    let Ok(Some(found)) = find(vm, c, &p) else {
        return Ok(Value::Bool(false));
    };
    let real = found.real_path();
    Ok(real.map_or(Value::Bool(false), |r| string(r.display().to_string())))
}
