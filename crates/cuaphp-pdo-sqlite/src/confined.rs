//! A SQLite file system layer (VFS) that reaches one database and nothing else.
//!
//! SQLite opens and deletes files on its own: the journal, the write-ahead log, and files that a
//! journal names. The default layer takes every name as it comes. This one accepts the name of
//! the database, with or without the suffix of a side file, and passes the call on. The name goes
//! through the descriptor of an open directory, so it stays in that directory whatever happens to
//! the path that led there.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{SQLITE_CANTOPEN, SQLITE_OK, SQLITE_PERM};

/// From this version on, SQLite never follows a link in the last component of a name it opens.
const NOFOLLOW_VERSION: c_int = 3_031_000;

#[repr(C)]
struct sqlite3_file {
    methods: *const c_void,
}

type Unused = Option<unsafe extern "C" fn()>;

/// `sqlite3_vfs`, version 3.
#[repr(C)]
#[derive(Clone, Copy)]
struct sqlite3_vfs {
    version: c_int,
    file_size: c_int,
    max_pathname: c_int,
    next: *mut sqlite3_vfs,
    name: *const c_char,
    app_data: *mut c_void,
    open: Option<
        unsafe extern "C" fn(
            *mut sqlite3_vfs,
            *const c_char,
            *mut sqlite3_file,
            c_int,
            *mut c_int,
        ) -> c_int,
    >,
    delete: Option<unsafe extern "C" fn(*mut sqlite3_vfs, *const c_char, c_int) -> c_int>,
    access:
        Option<unsafe extern "C" fn(*mut sqlite3_vfs, *const c_char, c_int, *mut c_int) -> c_int>,
    full_pathname:
        Option<unsafe extern "C" fn(*mut sqlite3_vfs, *const c_char, c_int, *mut c_char) -> c_int>,
    /// Libraries, randomness, clocks, and system calls, which name no database files.
    others: [Unused; 12],
}

unsafe extern "C" {
    fn sqlite3_libversion_number() -> c_int;
    fn sqlite3_vfs_find(name: *const c_char) -> *mut sqlite3_vfs;
    fn sqlite3_vfs_register(vfs: *mut sqlite3_vfs, make_default: c_int) -> c_int;
    fn sqlite3_vfs_unregister(vfs: *mut sqlite3_vfs) -> c_int;
}

/// What the callbacks need. Never changes after registration.
struct Scope {
    /// SQLite's own layer, which does the work.
    system: *mut sqlite3_vfs,
    database: CString,
}

impl Scope {
    fn allows(&self, name: &[u8]) -> bool {
        name.strip_prefix(self.database.as_bytes())
            .is_some_and(|side| matches!(side, b"" | b"-journal" | b"-wal" | b"-shm"))
    }

    /// # Safety
    /// `name` must be null or a NUL-terminated string.
    unsafe fn allows_c(&self, name: *const c_char) -> bool {
        // SAFETY: not null, and guaranteed by the caller.
        !name.is_null() && self.allows(unsafe { CStr::from_ptr(name) }.to_bytes())
    }
}

/// # Safety
/// `vfs` must be the registered layer of a live [`Confined`]. The scope lives as long as it.
unsafe fn scope<'a>(vfs: *mut sqlite3_vfs) -> &'a Scope {
    // SAFETY: `app_data` points to the `Scope` that `Confined::new` allocated, which is only read.
    unsafe { &*(*vfs).app_data.cast::<Scope>() }
}

/// # Safety
/// Called by SQLite: `vfs` is a registered [`Confined`], `file` has room for `file_size` bytes,
/// and `name` is null or a string that outlives the file.
unsafe extern "C" fn open(
    vfs: *mut sqlite3_vfs,
    name: *const c_char,
    file: *mut sqlite3_file,
    flags: c_int,
    out_flags: *mut c_int,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let scope = unsafe { scope(vfs) };
    // SAFETY: guaranteed by the caller. Without a name, SQLite makes a private temporary file.
    let allowed = name.is_null() || unsafe { scope.allows_c(name) };
    // SAFETY: `system` is SQLite's layer, which is never unregistered.
    match unsafe { (*scope.system).open } {
        // SAFETY: the arguments are SQLite's own, and `file_size` is that of `system`.
        Some(next) if allowed => unsafe { next(scope.system, name, file, flags, out_flags) },
        _ => {
            // SAFETY: `file` is valid. Null tells SQLite that there is nothing to close.
            unsafe { (*file).methods = ptr::null() };
            SQLITE_CANTOPEN
        }
    }
}

/// # Safety
/// Called by SQLite: `vfs` is a registered [`Confined`] and `name` a string.
unsafe extern "C" fn delete(vfs: *mut sqlite3_vfs, name: *const c_char, sync: c_int) -> c_int {
    // SAFETY: guaranteed by the caller.
    let scope = unsafe { scope(vfs) };
    // SAFETY: as in `open`.
    match unsafe { (*scope.system).delete } {
        // SAFETY: the arguments are SQLite's own.
        Some(next) if unsafe { scope.allows_c(name) } => unsafe { next(scope.system, name, sync) },
        _ => SQLITE_PERM,
    }
}

/// # Safety
/// Called by SQLite: `vfs` is a registered [`Confined`], `name` a string, and `out` valid.
unsafe extern "C" fn access(
    vfs: *mut sqlite3_vfs,
    name: *const c_char,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let scope = unsafe { scope(vfs) };
    // SAFETY: as in `open`.
    match unsafe { (*scope.system).access } {
        // SAFETY: the arguments are SQLite's own.
        Some(next) if unsafe { scope.allows_c(name) } => unsafe {
            next(scope.system, name, flags, out)
        },
        // An error, not "missing": SQLite would discard a journal whose other half is missing.
        _ => SQLITE_PERM,
    }
}

/// The name is already final. SQLite's own function would resolve the descriptor to a path.
///
/// # Safety
/// Called by SQLite: `vfs` is a registered [`Confined`], `name` a string, and `out` has room for
/// `size` bytes.
unsafe extern "C" fn full_pathname(
    vfs: *mut sqlite3_vfs,
    name: *const c_char,
    size: c_int,
    out: *mut c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let database = unsafe { scope(vfs) }.database.as_bytes_with_nul();
    // SAFETY: guaranteed by the caller.
    let same = !name.is_null() && unsafe { CStr::from_ptr(name) }.to_bytes_with_nul() == database;
    if !same || usize::try_from(size).map_or(true, |size| size < database.len()) {
        return SQLITE_CANTOPEN;
    }
    // SAFETY: `out` has room for the text and its NUL, and is SQLite's buffer, not ours.
    unsafe { ptr::copy_nonoverlapping(database.as_ptr().cast::<c_char>(), out, database.len()) };
    SQLITE_OK
}

/// The layer of one connection. Must outlive it.
pub(crate) struct Confined {
    vfs: *mut sqlite3_vfs,
    scope: *mut Scope,
    name: CString,
    /// Keeps the number in the name of the database valid.
    _dir: File,
}

impl Confined {
    /// For the database `file` in `dir`, which may be open with `O_PATH`.
    pub(crate) fn new(dir: File, file: &std::ffi::OsStr) -> Result<Self, &'static str> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if file.is_empty() || file.as_bytes().contains(&b'/') || file == "." || file == ".." {
            return Err("not a file name");
        }
        // SAFETY: no preconditions.
        if unsafe { sqlite3_libversion_number() } < NOFOLLOW_VERSION {
            return Err("the restricted profile needs SQLite 3.31 or later");
        }
        let mut database = format!("/proc/self/fd/{}/", dir.as_raw_fd()).into_bytes();
        database.extend_from_slice(file.as_bytes());
        let database = CString::new(database).map_err(|_| "the path contains a NUL byte")?;
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = CString::new(format!("cuaphp-confined-{number}")).expect("no NUL");
        // SAFETY: null asks for the default layer. SQLite initializes itself first.
        let system = unsafe { sqlite3_vfs_find(ptr::null()) };
        // SAFETY: not null, so it is a registered layer, and every version has this field.
        if system.is_null() || unsafe { (*system).version } < 3 {
            return Err("SQLite has no file system layer of a known version");
        }
        let scope = Box::into_raw(Box::new(Scope { system, database }));
        // SAFETY: a layer of version 3 has all fields of the structure. The functions in `others`
        // are SQLite's own, which do not use the layer they are passed.
        let vfs = sqlite3_vfs {
            version: 3,
            next: ptr::null_mut(),
            name: name.as_ptr(),
            app_data: scope.cast(),
            open: Some(open),
            delete: Some(delete),
            access: Some(access),
            full_pathname: Some(full_pathname),
            ..unsafe { *system }
        };
        let vfs = Box::into_raw(Box::new(vfs));
        let this = Self {
            vfs,
            scope,
            name,
            _dir: dir,
        };
        // SAFETY: the structure and what it points to live until `drop` has unregistered it.
        if unsafe { sqlite3_vfs_register(vfs, 0) } != SQLITE_OK {
            return Err("SQLite refused the file system layer");
        }
        Ok(this)
    }

    /// The name of the layer, for `sqlite3_open_v2`.
    pub(crate) fn name(&self) -> &CStr {
        &self.name
    }

    /// The name of the database within the layer.
    pub(crate) fn database(&self) -> &CStr {
        // SAFETY: allocated in `new`, freed in `drop`, and never written to.
        unsafe { &(*self.scope).database }
    }
}

impl Drop for Confined {
    fn drop(&mut self) {
        // SAFETY: the connection is closed, so once SQLite has taken the layer off its list, nothing
        // refers to it. Unregistering an unregistered layer does nothing. Both pointers come from
        // `Box::into_raw` and are freed once.
        unsafe {
            sqlite3_vfs_unregister(self.vfs);
            drop(Box::from_raw(self.vfs));
            drop(Box::from_raw(self.scope));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SqliteConnection, SqliteValue};
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    fn setup(name: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("cuaphp_confined_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for dir in ["in", "out"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        fs::write(base.join("out/keep"), "keep").unwrap();
        base
    }

    fn connect(dir: &Path, name: &str) -> Result<SqliteConnection, crate::SqliteError> {
        SqliteConnection::open_confined(File::open(dir).unwrap(), OsStr::new(name))
    }

    fn count(conn: &mut SqliteConnection) -> SqliteValue {
        let found = conn.execute_bound("SELECT count(*) FROM t", &[]).unwrap();
        found.rows[0][0].clone()
    }

    fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_database_and_its_side_files_are_reached() {
        let base = setup("scope");
        let dir = File::open(base.join("in")).unwrap();
        let layer = Confined::new(dir, OsStr::new("a.db")).unwrap();
        let own = layer.database().to_str().unwrap().to_string();
        let call = |name: &str| {
            let name = CString::new(name).unwrap();
            let mut found = -1;
            // SAFETY: the layer is registered, and the arguments are live.
            unsafe {
                let seen = access(layer.vfs, name.as_ptr(), 0, &mut found);
                (seen, found, delete(layer.vfs, name.as_ptr(), 0))
            }
        };
        for side in ["", "-journal", "-wal", "-shm"] {
            fs::write(base.join(format!("in/a.db{side}")), "x").unwrap();
            assert_eq!(call(&format!("{own}{side}")), (SQLITE_OK, 1, SQLITE_OK));
        }
        assert!(names(&base.join("in")).is_empty());
        fs::write(base.join("in/b.db"), "x").unwrap();
        let outside = base.join("out/keep").display().to_string();
        let near = own.replace("a.db", "b.db");
        for name in [
            &outside,
            &near,
            &format!("{own}-journal/../../out/keep"),
            &format!("{own}-other"),
            "",
        ] {
            assert_eq!(call(name), (SQLITE_PERM, -1, SQLITE_PERM), "{name}");
        }
        assert_eq!(names(&base.join("in")), ["b.db"]);
        assert_eq!(fs::read(base.join("out/keep")).unwrap(), b"keep");
        for name in ["", ".", "..", "../out/keep", "x/y"] {
            let dir = File::open(base.join("in")).unwrap();
            assert!(Confined::new(dir, OsStr::new(name)).is_err(), "{name}");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn databases_work_in_every_journal_mode() {
        let base = setup("modes");
        for mode in ["delete", "truncate", "persist", "wal", "memory", "off"] {
            let name = format!("{mode}.db");
            let mut one = connect(&base.join("in"), &name).unwrap();
            let set = one.execute_bound(&format!("PRAGMA journal_mode = {mode}"), &[]);
            assert_eq!(
                set.unwrap().rows[0][0],
                SqliteValue::Text(mode.as_bytes().to_vec())
            );
            one.exec_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1)")
                .unwrap();
            // A second connection, with a layer and a directory of its own, shares the locks.
            let mut two = connect(&base.join("in"), &name).unwrap();
            two.exec_batch("BEGIN; INSERT INTO t VALUES (2); COMMIT")
                .unwrap();
            // Large enough to need temporary files.
            two.exec_batch("SELECT count(*) FROM (SELECT a, randomblob(9) b FROM t ORDER BY b)")
                .unwrap();
            assert_eq!(count(&mut one), SqliteValue::Int(2), "{mode}");
            drop((one, two));
            let mut again = SqliteConnection::open(base.join("in").join(&name).to_str().unwrap());
            assert_eq!(count(again.as_mut().unwrap()), SqliteValue::Int(2));
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn interrupted_transactions_are_rolled_back() {
        let base = setup("recovery");
        let path = base.join("out/a.db");
        let mut conn = SqliteConnection::open(path.to_str().unwrap()).unwrap();
        conn.exec_batch(
            "PRAGMA cache_size = 1; CREATE TABLE t (a); INSERT INTO t VALUES (zeroblob(9000));
             BEGIN; WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
             INSERT INTO t SELECT randomblob(3000) FROM n",
        )
        .unwrap();
        // The state a killed process leaves: some of the pages, and the journal to undo them.
        for name in ["a.db", "a.db-journal"] {
            fs::copy(base.join("out").join(name), base.join("in").join(name)).unwrap();
        }
        let mut found = connect(&base.join("in"), "a.db").unwrap();
        assert_eq!(count(&mut found), SqliteValue::Int(1));
        assert_eq!(names(&base.join("in")), ["a.db"]);
        drop((conn, found));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn exchanged_directories_and_links_are_not_followed() {
        let base = setup("exchange");
        let mut conn = connect(&base.join("in"), "a.db").unwrap();
        conn.exec_batch("PRAGMA journal_mode = persist; CREATE TABLE t (a)")
            .unwrap();
        fs::rename(base.join("in"), base.join("moved")).unwrap();
        symlink(base.join("out"), base.join("in")).unwrap();
        conn.exec_batch("INSERT INTO t VALUES (1)").unwrap();
        assert_eq!(names(&base.join("out")), ["keep"]);
        assert_eq!(names(&base.join("moved")), ["a.db", "a.db-journal"]);
        drop(conn);
        // Links in place of the database or its journal.
        let dir = base.join("moved");
        fs::remove_file(dir.join("a.db-journal")).unwrap();
        symlink(base.join("out/keep"), dir.join("a.db-journal")).unwrap();
        symlink(base.join("out/new"), dir.join("b.db")).unwrap();
        let _ = connect(&dir, "a.db").and_then(|mut c| c.exec_batch("INSERT INTO t VALUES (2)"));
        let _ = connect(&dir, "b.db").and_then(|mut c| c.exec_batch("CREATE TABLE t (a)"));
        assert_eq!(names(&base.join("out")), ["keep"]);
        assert_eq!(fs::read(base.join("out/keep")).unwrap(), b"keep");
        fs::remove_dir_all(base).unwrap();
    }
}
