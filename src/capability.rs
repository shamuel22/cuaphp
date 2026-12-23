//! What a script may touch on the host.
//!
//! The **classic** profile imposes nothing beyond the operating system's own permissions, as
//! PHP does. The **restricted** profile denies files, network, and environment variables unless
//! they are listed. PHPX implements no function that starts processes, in either profile.
//!
//! These checks run inside the process that executes the script. They limit what correct engine
//! code will do for a script; they are not a sandbox for hostile code. Mutually distrusting
//! applications need separate OS users, containers, or virtual machines.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// Allowlist of the restricted profile. Paths are canonical and cover everything below them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    /// `host:port`, or `host` for any port.
    net: Vec<String>,
    env: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `None` is the classic profile.
    restricted: Option<Allowlist>,
}

/// How a file is opened for writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    /// `r+`: must exist.
    Update,
    /// `w`
    Truncate,
    /// `a`
    Append,
    /// `x`: must not exist.
    CreateNew,
    /// `c`
    Create,
}

fn denied(what: &str, target: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("restricted profile denies {what} \"{target}\""),
    )
}

const ENOENT: i32 = 2;
const EEXIST: i32 = 17;

fn refused(path: &Path, write: bool) -> io::Error {
    let what = if write { "writing" } else { "reading" };
    denied(what, &path.display().to_string())
}

/// A file, directory, or directory entry that passed the check. In the restricted profile it is
/// reached through an open descriptor, so exchanging a link or a directory afterwards has no
/// effect. Use it as a path while it lives.
#[derive(Debug)]
pub(crate) struct Checked {
    path: PathBuf,
    /// Where it was when it was checked; `None` in the classic profile.
    real: Option<PathBuf>,
    _held: Option<File>,
}

impl Checked {
    fn unrestricted(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            real: None,
            _held: None,
        }
    }

    /// The canonical path.
    pub(crate) fn real_path(&self) -> io::Result<PathBuf> {
        match &self.real {
            Some(real) => Ok(real.clone()),
            None => fs::canonicalize(&self.path),
        }
    }
}

impl AsRef<Path> for Checked {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

/// Refer to a file without opening it for reading or writing. Follows links.
fn hold(path: &Path) -> io::Result<File> {
    const O_PATH: i32 = 0o10_000_000;
    OpenOptions::new()
        .read(true)
        .custom_flags(O_PATH)
        .open(path)
}

/// Resolves to the very file that is open, whatever has happened to its name.
fn descriptor_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn opened_path(file: &File) -> io::Result<PathBuf> {
    fs::read_link(descriptor_path(file))
}

/// Descriptor, device, and inode of every regular file this process has open.
fn open_files() -> io::Result<Vec<(std::ffi::OsString, u64, u64)>> {
    let entries = fs::read_dir("/proc/self/fd")?.flatten();
    let file = |e: fs::DirEntry| {
        let meta = fs::metadata(e.path()).ok().filter(fs::Metadata::is_file)?;
        Some((e.file_name(), meta.dev(), meta.ino()))
    };
    Ok(entries.filter_map(file).collect())
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

impl Capabilities {
    pub fn classic() -> Self {
        Self::default()
    }

    /// Restricted profile. Every listed path must exist.
    pub fn restricted(
        read: &[PathBuf],
        write: &[PathBuf],
        net: Vec<String>,
        env: Vec<String>,
    ) -> io::Result<Self> {
        let canonical = |paths: &[PathBuf]| -> io::Result<Vec<PathBuf>> {
            paths
                .iter()
                .map(|p| {
                    fs::canonicalize(p)
                        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))
                })
                .collect()
        };
        Ok(Self {
            restricted: Some(Allowlist {
                read: canonical(read)?,
                write: canonical(write)?,
                net: net.iter().map(|n| n.to_ascii_lowercase()).collect(),
                env,
            }),
        })
    }

    /// The allowlist as `(read, write, net, env)`; `None` for the classic profile.
    #[allow(clippy::type_complexity)]
    pub(crate) fn export(&self) -> Option<(&[PathBuf], &[PathBuf], &[String], &[String])> {
        self.restricted
            .as_ref()
            .map(|l| (&l.read[..], &l.write[..], &l.net[..], &l.env[..]))
    }

    /// Rebuild an exported allowlist, whose paths are already canonical.
    pub(crate) fn import(
        read: Vec<PathBuf>,
        write: Vec<PathBuf>,
        net: Vec<String>,
        env: Vec<String>,
    ) -> Self {
        Self {
            restricted: Some(Allowlist {
                read,
                write,
                net,
                env,
            }),
        }
    }

    pub fn is_restricted(&self) -> bool {
        self.restricted.is_some()
    }

    /// Also allow reading `path` and everything below it (the script's own directory, the document
    /// root, or one startup file).
    pub fn allow_read(&mut self, path: &Path) {
        if let Some(list) = &mut self.restricted
            && let Ok(p) = fs::canonicalize(path)
        {
            list.read.push(p);
        }
    }

    fn may(&self, real: &Path, write: bool) -> bool {
        let Some(list) = &self.restricted else {
            return true;
        };
        let within = |roots: &[PathBuf]| roots.iter().any(|r| real.starts_with(r));
        within(&list.write) || (!write && within(&list.read))
    }

    /// Resolve `path` (symlinks included) and check it. The last components may be missing.
    ///
    /// This only answers the question. To act on the file, use [`Self::object`] or
    /// [`Self::entry`]: by the time a path is resolved again, it can lead elsewhere.
    pub fn check_path(&self, path: &Path, write: bool) -> io::Result<()> {
        match self.object(path, write) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result.map(drop),
        }
    }

    /// The existing file or directory `path` leads to, links followed. `NotFound` means that the
    /// profile allows the path but nothing is there.
    pub(crate) fn object(&self, path: &Path, write: bool) -> io::Result<Checked> {
        if self.restricted.is_none() {
            return Ok(Checked::unrestricted(path));
        }
        let refuse = || refused(path, write);
        match hold(path) {
            Ok(file) => {
                let real = opened_path(&file)?;
                if !self.may(&real, write) {
                    return Err(refuse());
                }
                Ok(Checked {
                    path: descriptor_path(&file),
                    real: Some(real),
                    _held: Some(file),
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A dangling link would be created at its target, which was not checked.
                if fs::symlink_metadata(path).is_ok() {
                    return Err(refuse());
                }
                let real = resolve_missing(path).ok_or_else(refuse)?;
                Err(if self.may(&real, write) { e } else { refuse() })
            }
            Err(_) => Err(refuse()),
        }
    }

    /// The name `path` in its directory, whether or not it exists: what is created, removed, or
    /// renamed. A link in the last component is not followed.
    pub(crate) fn entry(&self, path: &Path, write: bool) -> io::Result<Checked> {
        if self.restricted.is_none() {
            return Ok(Checked::unrestricted(path));
        }
        let refuse = || refused(path, write);
        let Some(name) = path.file_name() else {
            // `/`, or ends in `..`.
            let real = fs::canonicalize(path).map_err(|_| refuse())?;
            if real.file_name().is_some() {
                return self.entry(&real, write);
            }
            let root = self.may(&real, write).then(|| Checked::unrestricted(&real));
            return root.ok_or_else(refuse);
        };
        let dir = match hold(parent_of(path)) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.check_path(path, write)?;
                return Err(e);
            }
            Err(_) => return Err(refuse()),
        };
        let real = opened_path(&dir)?.join(name);
        if !self.may(&real, write) {
            return Err(refuse());
        }
        Ok(Checked {
            path: descriptor_path(&dir).join(name),
            real: Some(real),
            _held: Some(dir),
        })
    }

    pub fn open_read(&self, path: &Path) -> io::Result<File> {
        File::open(self.object(path, false)?)
    }

    pub fn open_write(&self, path: &Path, mode: WriteMode, read: bool) -> io::Result<File> {
        let mut opts = OpenOptions::new();
        opts.read(read);
        match mode {
            WriteMode::Append => opts.append(true),
            _ => opts.write(true),
        };
        if self.restricted.is_none() {
            match mode {
                WriteMode::Update => &mut opts,
                WriteMode::Truncate | WriteMode::Create | WriteMode::Append => opts.create(true),
                WriteMode::CreateNew => opts.create_new(true),
            };
            let file = opts.open(path)?;
            if mode == WriteMode::Truncate && file.metadata()?.is_file() {
                file.set_len(0)?;
            }
            return Ok(file);
        }
        // Another process may create or remove the file between the two steps.
        for _ in 0..16 {
            match self.object(path, true) {
                Ok(_) if mode == WriteMode::CreateNew => {
                    return Err(io::Error::from_raw_os_error(EEXIST));
                }
                Ok(found) => {
                    let file = opts.open(&found)?;
                    if mode == WriteMode::Truncate && file.metadata()?.is_file() {
                        file.set_len(0)?;
                    }
                    return Ok(file);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && mode != WriteMode::Update => {}
                Err(e) => return Err(e),
            }
            // `create_new` does not follow a link that has appeared in the meantime.
            match opts.clone().create_new(true).open(self.entry(path, true)?) {
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists && mode != WriteMode::CreateNew => {
                }
                result => return result,
            }
        }
        Err(refused(path, true))
    }

    /// Create a directory and, if asked, the missing ones above it.
    pub(crate) fn create_dir(&self, path: &Path, mode: u32, recursive: bool) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.mode(mode);
        if self.restricted.is_none() {
            return builder.recursive(recursive).create(path);
        }
        let mut missing = vec![path];
        // Each step creates one directory or finds one more that is missing.
        for _ in 0..=2 * path.components().count() {
            let Some(&next) = missing.last() else {
                return Ok(());
            };
            match self.entry(next, true).and_then(|at| builder.create(at)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && recursive => {
                    let above = next.parent().filter(|p| !p.as_os_str().is_empty());
                    missing.push(above.ok_or(e)?);
                    continue;
                }
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists || missing.len() == 1 => {
                    return Err(e);
                }
                _ => {}
            }
            missing.pop();
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(ENOENT))
        }
    }

    /// Have a library open the file `path` leads to, creating it if it is missing. `open` gets the
    /// resolved path and must not follow links. Fails if it opened any other file.
    pub(crate) fn open_elsewhere<T, E: From<io::Error>>(
        &self,
        path: &Path,
        open: impl FnOnce(&Path) -> Result<T, E>,
    ) -> Result<T, E> {
        let found = match self.object(path, true) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut new = OpenOptions::new();
                new.write(true).create_new(true).mode(0o644);
                match new.open(self.entry(path, true)?) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                    _ => self.object(path, true)?,
                }
            }
            found => found?,
        };
        let Some(real) = &found.real else {
            return open(path);
        };
        // Holding the file with `O_PATH` leaves its POSIX locks alone.
        let meta = fs::metadata(&found)?;
        let before = open_files()?;
        let opened = open(real)?;
        // Other threads may open files too, and a library may use a descriptor it already has. What
        // must not happen is that it opened something, and not this file.
        let new = open_files()?.into_iter().filter(|f| !before.contains(f));
        let mut same = new
            .map(|f| (f.1, f.2) == (meta.dev(), meta.ino()))
            .peekable();
        if same.peek().is_some() && !same.any(|same| same) {
            return Err(refused(path, true).into());
        }
        Ok(opened)
    }

    pub fn check_net(&self, host: &str, port: u16) -> io::Result<()> {
        let Some(list) = &self.restricted else {
            return Ok(());
        };
        let host = host.to_ascii_lowercase();
        let full = format!("{host}:{port}");
        if list.net.iter().any(|n| *n == host || *n == full) {
            Ok(())
        } else {
            Err(denied("connecting to", &full))
        }
    }

    pub fn may_read_env(&self, name: &str) -> bool {
        self.restricted
            .as_ref()
            .is_none_or(|l| l.env.iter().any(|e| e == name))
    }

    /// Value of an environment variable the script may see.
    pub fn env_var(&self, name: &str) -> Option<String> {
        self.may_read_env(name)
            .then(|| std::env::var(name).ok())
            .flatten()
    }
}

/// Canonical form of a path whose trailing components do not exist yet.
fn resolve_missing(path: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        // `..` after a missing component cannot be resolved reliably.
        match cur.components().next_back()? {
            Component::Normal(name) => missing.push(name.to_os_string()),
            _ => return None,
        }
        let parent = match cur.parent() {
            Some(p) if p.as_os_str().is_empty() => Path::new("."),
            Some(p) => p,
            None => return None,
        };
        if let Ok(mut real) = fs::canonicalize(parent) {
            real.extend(missing.iter().rev());
            return Some(real);
        }
        cur = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::symlink;

    fn setup(name: &str) -> (PathBuf, Capabilities) {
        let base = std::env::temp_dir().join(format!("phpx_caps_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["ro", "rw", "secret"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        fs::write(base.join("ro/a.txt"), "a").unwrap();
        fs::write(base.join("secret/s.txt"), "s").unwrap();
        fs::write(base.join("noise"), "").unwrap();
        let caps = Capabilities::restricted(
            &[base.join("ro")],
            &[base.join("rw")],
            vec!["db.local:5432".into(), "127.0.0.1".into()],
            vec!["APP_ENV".into()],
        )
        .unwrap();
        (base, caps)
    }

    #[test]
    fn paths_links_and_traversal() {
        let (base, caps) = setup("paths");
        let mut s = String::new();
        caps.open_read(&base.join("ro/a.txt"))
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert_eq!(s, "a");
        for p in ["secret/s.txt", "ro/../secret/s.txt", "secret/none"] {
            let e = caps.open_read(&base.join(p)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{p}");
        }
        symlink(base.join("secret/s.txt"), base.join("rw/link")).unwrap();
        symlink(base.join("secret/new"), base.join("rw/dangling")).unwrap();
        symlink(base.join("secret"), base.join("rw/dir")).unwrap();
        for p in ["rw/link", "rw/dangling", "rw/dir/x", "rw/no/../../secret/x"] {
            let e = caps
                .open_write(&base.join(p), WriteMode::Truncate, false)
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{p}");
        }
        assert_eq!(fs::read(base.join("secret/s.txt")).unwrap(), b"s");
        assert!(!base.join("secret/new").exists());
        assert!(
            caps.open_write(&base.join("ro/a.txt"), WriteMode::Append, false)
                .is_err()
        );
        caps.open_write(&base.join("rw/new"), WriteMode::Truncate, false)
            .unwrap();
        caps.open_read(&base.join("rw/new")).unwrap();
        // A sibling sharing the prefix is not inside the allowed directory.
        fs::create_dir_all(base.join("ro2")).unwrap();
        fs::write(base.join("ro2/x"), "x").unwrap();
        assert!(caps.open_read(&base.join("ro2/x")).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    /// Exchange `rw/d` for a link to `secret` after the check, as a second process could.
    fn exchange(base: &Path) {
        fs::rename(base.join("rw/d"), base.join("rw/moved")).unwrap();
        symlink(base.join("secret"), base.join("rw/d")).unwrap();
    }

    #[test]
    fn checked_paths_cannot_be_exchanged() {
        let (base, caps) = setup("exchange");
        fs::create_dir(base.join("rw/d")).unwrap();
        for name in ["s.txt", "old"] {
            fs::write(base.join("rw/d").join(name), "mine").unwrap();
        }
        let entry = |name: &str| caps.entry(&base.join("rw/d").join(name), true).unwrap();
        let (gone, old, new, dir) = (entry("s.txt"), entry("old"), entry("new"), entry("sub"));
        let file = caps.object(&base.join("rw/d/s.txt"), true).unwrap();
        let listed = caps.object(&base.join("rw/d"), false).unwrap();
        exchange(&base);
        assert_eq!(fs::read(&file).unwrap(), b"mine");
        assert_eq!(fs::read_dir(&listed).unwrap().count(), 2);
        fs::remove_file(&gone).unwrap();
        fs::rename(&old, &new).unwrap();
        fs::create_dir(&dir).unwrap();
        let names = |dir: &str| {
            let entries = fs::read_dir(base.join(dir)).unwrap();
            let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        assert_eq!(names("secret"), ["s.txt"]);
        assert_eq!(fs::read(base.join("secret/s.txt")).unwrap(), b"s");
        assert_eq!(names("rw/moved"), ["new", "sub"]);
        // From now on the path leads outside, and every kind of access is refused.
        let path = base.join("rw/d/x");
        assert!(caps.entry(&path, true).is_err() && caps.object(&path, false).is_err());
        assert!(caps.create_dir(&path.join("y"), 0o777, true).is_err());
        for mode in [WriteMode::Create, WriteMode::CreateNew, WriteMode::Append] {
            assert!(caps.open_write(&path, mode, false).is_err());
        }
        assert_eq!(names("secret"), ["s.txt"]);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn files_opened_by_libraries_are_checked() {
        let (base, caps) = setup("library");
        let path = base.join("rw/db");
        let open = |p: &Path| File::open(p);
        caps.open_elsewhere(&path, open).unwrap();
        assert!(path.exists());
        // The library ends up with another file than the one that was checked.
        let other = base.join("secret/s.txt");
        let e = caps.open_elsewhere(&path, |_| open(&other)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(caps.open_elsewhere(&other, open).is_err());
        assert!(caps.open_elsewhere(&base.join("secret/new"), open).is_err());
        assert!(!base.join("secret/new").exists());
        // Files that other threads open meanwhile are not the library's.
        let mut noise = Vec::new();
        let noisy = caps.open_elsewhere(&path, |p| {
            noise.push(open(&base.join("noise")));
            open(p)
        });
        noisy.unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn network_and_environment() {
        let (base, caps) = setup("net");
        assert!(caps.check_net("DB.local", 5432).is_ok());
        assert!(caps.check_net("db.local", 80).is_err());
        assert!(caps.check_net("127.0.0.1", 80).is_ok());
        assert!(caps.check_net("evil.example", 5432).is_err());
        assert!(!caps.may_read_env("PATH") && caps.may_read_env("APP_ENV"));
        assert!(Capabilities::classic().check_net("any", 1).is_ok());
        fs::remove_dir_all(base).unwrap();
    }
}
