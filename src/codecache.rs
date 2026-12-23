//! Cache of compiled files (`--code-cache`).
//!
//! In memory, a program is found by its file: path, device, inode, size, and modification and
//! change times. On disk it is found by content: the name of an entry is the SHA-256 of
//! everything the bytecode depends on, so an entry is never wrong, only unused. An entry read
//! from disk must be complete, belong to this user alone, carry the right checksum, decode in
//! full, and pass the bytecode verifier; otherwise it is deleted and the file is compiled.

use std::collections::HashMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::bytecode::{Program, verify_program};
use crate::capability::Capabilities;
use crate::ext_hash::{sha256, to_hex};
use crate::host::Diagnostic;
use crate::ini::IniSettings;
use crate::source::SourceFile;

/// Changes whenever the layout of an entry or the meaning of its bytes does. The build
/// fingerprint covers forgotten bumps.
const FORMAT: u32 = 3;
const MAGIC: &[u8; 8] = b"CUAPHP\r\n";
/// Magic, key, checksum of the payload, payload length.
const HEADER: usize = 8 + 32 + 32 + 8;
const EXTENSION: &str = "cphpc";
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
/// Programs a process keeps. Files beyond that are still read from disk entries.
const MAX_MEMORY: usize = 64 * 1024 * 1024;
/// Size at which a service trims the directory when it starts.
const MAX_DISK: u64 = 512 * 1024 * 1024;
/// Age after which a file's times are trusted to tell that it has not changed: a write within
/// the clock granularity of the previous one leaves the same times.
const SETTLED: Duration = Duration::from_secs(2);
/// Directives that change what a source file compiles to.
const COMPILE_DIRECTIVES: [&str; 3] = ["default_charset", "short_open_tag", "zend.assertions"];

/// Where compiled files are kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CodeCacheMode {
    #[default]
    Off,
    Memory,
    /// In memory and in this directory.
    Disk(PathBuf),
}

/// Identity of a file's content, as far as the file system tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileId {
    pub(crate) fn of(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }

    /// Whether any later change is bound to alter the times. Asked before reading the file.
    pub(crate) fn settled(&self) -> bool {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return false;
        };
        let (secs, nanos) = self.mtime.max(self.ctime);
        let changed = Duration::new(secs.max(0) as u64, nanos.clamp(0, 999_999_999) as u32);
        now.checked_sub(changed).is_some_and(|age| age > SETTLED)
    }
}

#[derive(Debug)]
struct Entry {
    /// `None` if the file has to be read again to know whether it changed.
    id: Option<FileId>,
    hash: [u8; 32],
    program: Arc<Program>,
    bytes: usize,
}

#[derive(Debug, Default)]
struct Known {
    files: HashMap<PathBuf, Entry>,
    bytes: usize,
}

#[derive(Debug)]
pub(crate) struct CodeCache {
    dir: Option<PathBuf>,
    /// Digest of everything but the file that decides what it compiles to.
    engine: [u8; 32],
    known: Mutex<Known>,
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut all = Vec::new();
    for p in parts {
        all.extend_from_slice(&(p.len() as u64).to_le_bytes());
        all.extend_from_slice(p);
    }
    sha256(&all)
}

fn refuse(dir: &Path, why: &str) -> io::Error {
    io::Error::other(format!("code cache {}: {why}", dir.display()))
}

/// Whether only the user running this process can have written `m`.
fn is_private(m: &Metadata) -> bool {
    m.uid() == cuaphp_os::effective_uid() && m.mode() & 0o077 == 0
}

/// Create or check a cache directory.
fn prepare_dir(dir: &Path, caps: &Capabilities) -> io::Result<PathBuf> {
    if !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| refuse(dir, &e.to_string()))?;
    }
    let real = fs::canonicalize(dir).map_err(|e| refuse(dir, &e.to_string()))?;
    let meta = fs::metadata(&real)?;
    if !meta.is_dir() {
        return Err(refuse(dir, "not a directory"));
    }
    if !is_private(&meta) {
        return Err(refuse(
            dir,
            "must belong to the user running cphp and have mode 0700",
        ));
    }
    if caps.is_restricted() && caps.check_path(&real, true).is_ok() {
        return Err(refuse(dir, "scripts may write to it (--allow-write)"));
    }
    Ok(real)
}

impl CodeCache {
    pub(crate) fn open(
        mode: &CodeCacheMode,
        ini: &IniSettings,
        caps: &Capabilities,
    ) -> io::Result<Option<Arc<Self>>> {
        let dir = match mode {
            CodeCacheMode::Off => return Ok(None),
            CodeCacheMode::Memory => None,
            CodeCacheMode::Disk(dir) => Some(prepare_dir(dir, caps)?),
        };
        let profile: &[u8] = if caps.is_restricted() {
            b"restricted"
        } else {
            b"classic"
        };
        let format = FORMAT.to_string();
        let mut parts: Vec<&[u8]> = vec![
            format.as_bytes(),
            env!("CUAPHP_BUILD_ID").as_bytes(),
            crate::PHP_VERSION.as_bytes(),
            profile,
        ];
        for name in COMPILE_DIRECTIVES {
            parts.push(name.as_bytes());
            parts.push(ini.get(name).unwrap_or("").as_bytes());
        }
        parts.extend(crate::phpinfo::extension_names().map(|n| n.as_bytes()));
        Ok(Some(Arc::new(Self {
            dir,
            engine: digest(&parts),
            known: Mutex::default(),
        })))
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Memory held by the programs, which outlive the scripts that loaded them.
    pub(crate) fn bytes(&self) -> usize {
        self.known().bytes
    }

    /// Program of a file that has not changed since it was read.
    pub(crate) fn unchanged(&self, path: &Path, id: FileId) -> Option<Arc<Program>> {
        let known = self.known();
        let entry = known.files.get(path).filter(|e| e.id == Some(id))?;
        Some(Arc::clone(&entry.program))
    }

    /// Program of a file with the given content, compiled only if no copy is found. `id` is the
    /// file's identity if it can be trusted to change with the content.
    pub(crate) fn program(
        &self,
        source: &SourceFile,
        id: Option<FileId>,
    ) -> Result<Arc<Program>, Diagnostic> {
        let hash = sha256(source.bytes());
        if let Some(entry) = self.known().files.get_mut(source.path())
            && entry.hash == hash
        {
            entry.id = id;
            return Ok(Arc::clone(&entry.program));
        }
        let before = cuaphp_os::thread_live_bytes();
        let key = digest(&[&self.engine, source.path().as_os_str().as_bytes(), &hash]);
        let program = match self.read_entry(&key, source.path()) {
            Some(p) => Arc::new(p),
            None => {
                let program = crate::compile_verified(source)?;
                self.write_entry(&key, &program);
                program
            }
        };
        let bytes = (cuaphp_os::thread_live_bytes() - before).max(0) as usize;
        let mut known = self.known();
        if let Some(old) = known.files.remove(source.path()) {
            known.bytes -= old.bytes;
        }
        if known.bytes + bytes <= MAX_MEMORY {
            known.bytes += bytes;
            let entry = Entry {
                id,
                hash,
                program: Arc::clone(&program),
                bytes,
            };
            known.files.insert(source.path().to_path_buf(), entry);
        }
        Ok(program)
    }

    // --- Directory ---

    fn entry_path(&self, key: &[u8; 32]) -> Option<PathBuf> {
        let name = String::from_utf8(to_hex(key)).ok()?;
        Some(self.dir.as_ref()?.join(name).with_extension(EXTENSION))
    }

    fn read_entry(&self, key: &[u8; 32], source: &Path) -> Option<Program> {
        let path = self.entry_path(key)?;
        let mut file = File::open(&path).ok()?;
        let program =
            read_program(&mut file, key).filter(|p| p.source_path.as_deref() == Some(source));
        if program.is_none() {
            let _ = fs::remove_file(&path);
        }
        program
    }

    /// Failing to write only costs the next process a compilation.
    fn write_entry(&self, key: &[u8; 32], program: &Program) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let Some(path) = self.entry_path(key) else {
            return;
        };
        let payload = crate::codec::encode(program);
        let mut data = Vec::with_capacity(HEADER + payload.len());
        data.extend_from_slice(MAGIC);
        data.extend_from_slice(key);
        data.extend_from_slice(&sha256(&payload));
        data.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        data.extend_from_slice(&payload);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}-{seq}.tmp", std::process::id()));
        // Readers see a complete entry or none. After a power loss the checksum decides.
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut f| f.write_all(&data))
            .and_then(|()| fs::rename(&temp, &path));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
    }

    /// Delete abandoned temporary files, and the oldest entries of a directory grown too large.
    pub(crate) fn trim(&self) {
        let Some(entries) = self.dir.as_ref().and_then(|d| fs::read_dir(d).ok()) else {
            return;
        };
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        let mut found = Vec::new();
        for path in entries.flatten().map(|e| e.path()) {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let time = meta.modified().unwrap_or(UNIX_EPOCH);
            match path.extension().and_then(|e| e.to_str()) {
                Some(EXTENSION) => found.push((time, meta.len(), path)),
                Some("tmp") if time < hour_ago => drop(fs::remove_file(path)),
                _ => {}
            }
        }
        let mut total: u64 = found.iter().map(|f| f.1).sum();
        if total <= MAX_DISK {
            return;
        }
        found.sort();
        for (_, len, path) in found {
            if total <= MAX_DISK / 2 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
    }
}

fn read_program(file: &mut File, key: &[u8; 32]) -> Option<Program> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !is_private(&meta) || meta.len() > MAX_ENTRY {
        return None;
    }
    let mut data = Vec::with_capacity(meta.len() as usize + 1);
    file.take(MAX_ENTRY).read_to_end(&mut data).ok()?;
    let rest = data.strip_prefix(MAGIC)?.strip_prefix(key)?;
    let (sum, rest) = rest.split_first_chunk::<32>()?;
    let (len, payload) = rest.split_first_chunk::<8>()?;
    if u64::from_le_bytes(*len) != payload.len() as u64 || sha256(payload) != *sum {
        return None;
    }
    let program = crate::codec::decode(payload)?;
    verify_program(&program).ok()?;
    Some(program)
}
