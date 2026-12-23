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

    /// Resolve `path` (symlinks included) and check it. The last component may be missing.
    pub fn check_path(&self, path: &Path, write: bool) -> io::Result<()> {
        if self.restricted.is_none() {
            return Ok(());
        }
        let refuse = || {
            let what = if write { "writing" } else { "reading" };
            denied(what, &path.display().to_string())
        };
        let real = match fs::canonicalize(path) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A dangling link would be created at its target, which was not checked.
                if fs::symlink_metadata(path).is_ok() {
                    return Err(refuse());
                }
                resolve_missing(path).ok_or_else(refuse)?
            }
            Err(_) => return Err(refuse()),
        };
        if self.may(&real, write) {
            Ok(())
        } else {
            Err(refuse())
        }
    }

    /// Check the file actually opened, so that swapping a link after `check_path` gains nothing.
    fn check_open(&self, file: File, path: &Path, write: bool) -> io::Result<File> {
        if self.restricted.is_none() {
            return Ok(file);
        }
        let real = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        if self.may(&real, write) {
            Ok(file)
        } else {
            Err(denied("opening", &path.display().to_string()))
        }
    }

    pub fn open_read(&self, path: &Path) -> io::Result<File> {
        self.check_path(path, false)?;
        self.check_open(File::open(path)?, path, false)
    }

    pub fn open_write(&self, path: &Path, mode: WriteMode, read: bool) -> io::Result<File> {
        self.check_path(path, true)?;
        let mut opts = OpenOptions::new();
        opts.read(read);
        match mode {
            WriteMode::Update => opts.write(true),
            // Truncation waits until the opened file has been checked.
            WriteMode::Truncate | WriteMode::Create => {
                opts.write(true).create(true).truncate(false)
            }
            WriteMode::Append => opts.append(true).create(true),
            WriteMode::CreateNew => opts.write(true).create_new(true),
        };
        let file = self.check_open(opts.open(path)?, path, true)?;
        if mode == WriteMode::Truncate && file.metadata()?.is_file() {
            file.set_len(0)?;
        }
        Ok(file)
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
