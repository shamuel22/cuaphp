//! Audited minimal FFI wrapper around system `libsqlite3`.
//!
//! Keeps core `phpx` 100% `#![forbid(unsafe_code)]` while providing real,
//! transactional SQLite 3 execution with prepared statements and SQLSTATE mapping.

mod confined;

use std::cell::Cell;
use std::ffi::{CStr, CString, OsStr, c_char, c_double, c_int, c_void};
use std::fs::File;
use std::ptr;
use std::rc::Rc;
use std::time::Instant;

#[repr(C)]
struct sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct sqlite3_stmt {
    _private: [u8; 0],
}

const SQLITE_OK: c_int = 0;
const SQLITE_PERM: c_int = 3;
const SQLITE_CANTOPEN: c_int = 14;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_CONSTRAINT: c_int = 19;

const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

const SQLITE_LIMIT_ATTACHED: c_int = 7;

const SQLITE_DENY: c_int = 1;
/// Authorizer action: a `PRAGMA`, named by the third argument.
const SQLITE_PRAGMA: c_int = 19;
/// Authorizer action: a statement calls the function named by the fourth argument.
const SQLITE_FUNCTION: c_int = 31;

/// SQLite virtual machine instructions between two deadline checks.
const PROGRESS_OPS: c_int = 10_000;
/// Wait for another connection's lock: PDO's default.
const BUSY_TIMEOUT_MS: c_int = 60_000;

const SQLITE_INTEGER: c_int = 1;
const SQLITE_FLOAT: c_int = 2;
const SQLITE_TEXT: c_int = 3;
const SQLITE_BLOB: c_int = 4;
const SQLITE_NULL: c_int = 5;

/// `SQLITE_TRANSIENT` tells SQLite to make its own private copy of bound buffers immediately.
const SQLITE_TRANSIENT: isize = -1;

type Authorizer = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
) -> c_int;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        pp_db: *mut *mut sqlite3,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut sqlite3) -> c_int;
    fn sqlite3_busy_timeout(db: *mut sqlite3, ms: c_int) -> c_int;
    fn sqlite3_limit(db: *mut sqlite3, id: c_int, new_val: c_int) -> c_int;
    fn sqlite3_set_authorizer(
        db: *mut sqlite3,
        callback: Option<Authorizer>,
        arg: *mut c_void,
    ) -> c_int;
    fn sqlite3_progress_handler(
        db: *mut sqlite3,
        n_ops: c_int,
        callback: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
        arg: *mut c_void,
    );
    fn sqlite3_prepare_v2(
        db: *mut sqlite3,
        z_sql: *const c_char,
        n_byte: c_int,
        pp_stmt: *mut *mut sqlite3_stmt,
        pz_tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_null(stmt: *mut sqlite3_stmt, idx: c_int) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut sqlite3_stmt, idx: c_int, val: i64) -> c_int;
    fn sqlite3_bind_double(stmt: *mut sqlite3_stmt, idx: c_int, val: c_double) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut sqlite3_stmt,
        idx: c_int,
        val: *const c_char,
        n: c_int,
        destructor: isize,
    ) -> c_int;
    fn sqlite3_bind_blob(
        stmt: *mut sqlite3_stmt,
        idx: c_int,
        val: *const c_void,
        n: c_int,
        destructor: isize,
    ) -> c_int;
    fn sqlite3_step(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_finalize(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_column_count(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_column_name(stmt: *mut sqlite3_stmt, idx: c_int) -> *const c_char;
    fn sqlite3_column_type(stmt: *mut sqlite3_stmt, idx: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut sqlite3_stmt, idx: c_int) -> i64;
    fn sqlite3_column_double(stmt: *mut sqlite3_stmt, idx: c_int) -> c_double;
    fn sqlite3_column_blob(stmt: *mut sqlite3_stmt, idx: c_int) -> *const c_void;
    fn sqlite3_column_bytes(stmt: *mut sqlite3_stmt, idx: c_int) -> c_int;
    fn sqlite3_changes(db: *mut sqlite3) -> c_int;
    fn sqlite3_last_insert_rowid(db: *mut sqlite3) -> i64;
    fn sqlite3_errmsg(db: *mut sqlite3) -> *const c_char;
    fn sqlite3_errcode(db: *mut sqlite3) -> c_int;
    fn sqlite3_get_autocommit(db: *mut sqlite3) -> c_int;
}

/// Typed SQLite parameter or column value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqliteValue {
    Null,
    Int(i64),
    Float(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

/// Structured SQLite error with SQLSTATE mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteError {
    pub sqlstate: String,
    pub code: i32,
    pub message: String,
}

/// Result of executing a single SQLite statement.
#[derive(Debug, Clone)]
pub struct SqliteQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqliteValue>>,
    pub affected_rows: i64,
}

/// Safe owned handle to a `sqlite3*` database connection.
pub struct SqliteConnection {
    db: *mut sqlite3,
    /// Read by `past_deadline` through a raw pointer while a statement runs. Shared rather than
    /// boxed, because a box that moves with the connection would claim to be the only access.
    deadline: Rc<Cell<Option<Instant>>>,
    /// Used by SQLite until `db` is closed. Fields are dropped after `drop` has closed it.
    _layer: Option<confined::Confined>,
}

/// SQLite progress callback: a nonzero result interrupts the statement.
///
/// # Safety
/// `arg` must point to a live `Cell<Option<Instant>>` of the current thread.
unsafe extern "C" fn past_deadline(arg: *mut c_void) -> c_int {
    // SAFETY: guaranteed by the caller; see `set_deadline`.
    let deadline = unsafe { &*arg.cast::<Cell<Option<Instant>>>() }.get();
    c_int::from(deadline.is_some_and(|d| Instant::now() >= d))
}

/// SQLite authorizer callback. Refuses `fts3_tokenizer()`, which takes and returns raw pointers:
/// SQLite accepts them from bound parameters even where the function is switched off. Also refuses
/// the pragmas whose settings belong to the whole process, and so to later requests.
///
/// # Safety
/// `pragma` and `function` must be null or a NUL-terminated string that is valid during the call.
unsafe extern "C" fn authorize(
    _arg: *mut c_void,
    action: c_int,
    pragma: *const c_char,
    function: *const c_char,
    _database: *const c_char,
    _source: *const c_char,
) -> c_int {
    let (name, refused): (_, &[&str]) = match action {
        SQLITE_FUNCTION => (function, &["fts3_tokenizer"]),
        SQLITE_PRAGMA => (
            pragma,
            &[
                "hard_heap_limit",
                "soft_heap_limit",
                "temp_store_directory",
                "data_store_directory",
            ],
        ),
        _ => return SQLITE_OK,
    };
    if name.is_null() {
        return SQLITE_OK;
    }
    // SAFETY: not null, and guaranteed by the caller.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    if refused
        .iter()
        .any(|r| name.eq_ignore_ascii_case(r.as_bytes()))
    {
        SQLITE_DENY
    } else {
        SQLITE_OK
    }
}

impl SqliteConnection {
    /// Open a SQLite database file or `:memory:`.
    pub fn open(path: &str) -> Result<Self, SqliteError> {
        let c_path = CString::new(path).map_err(|_| SqliteError {
            sqlstate: "HY000".to_string(),
            code: 21,
            message: "SQLite path contains interior NUL byte".to_string(),
        })?;
        Self::open_with(&c_path, None)
    }

    /// Open the database `name` in the directory `dir`, which may be open with `O_PATH`. The
    /// connection reaches that file and its side files only, does not follow links, and stays in
    /// the directory if that is moved or replaced.
    pub fn open_confined(dir: File, name: &OsStr) -> Result<Self, SqliteError> {
        let layer = confined::Confined::new(dir, name).map_err(|message| SqliteError {
            sqlstate: "HY000".to_string(),
            code: SQLITE_CANTOPEN,
            message: message.to_string(),
        })?;
        let path = layer.database().to_owned();
        Self::open_with(&path, Some(layer))
    }

    fn open_with(path: &CStr, layer: Option<confined::Confined>) -> Result<Self, SqliteError> {
        let mut db: *mut sqlite3 = ptr::null_mut();
        let vfs = layer.as_ref().map_or(ptr::null(), |l| l.name().as_ptr());
        // SAFETY: `path` and `vfs` are valid C strings, or null for the default layer; `db` is a
        // valid out-pointer. `layer` lives until the handle is closed, here or in `drop`.
        let rc = unsafe {
            sqlite3_open_v2(
                path.as_ptr(),
                &mut db,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
                vfs,
            )
        };
        if rc != SQLITE_OK {
            let msg = if !db.is_null() {
                // SAFETY: `db` is not null: SQLite returns a handle even for a failed open.
                let m = unsafe { read_errmsg(db) };
                // SAFETY: closed once, not used afterwards.
                unsafe { sqlite3_close_v2(db) };
                m
            } else {
                format!("sqlite3_open_v2 failed with code {rc}")
            };
            return Err(SqliteError {
                sqlstate: map_sqlstate(rc),
                code: rc,
                message: msg,
            });
        }
        // SAFETY: `db` is a live open connection handle.
        unsafe {
            sqlite3_busy_timeout(db, BUSY_TIMEOUT_MS);
        }
        let conn = Self {
            db,
            deadline: Rc::new(Cell::new(None)),
            _layer: layer,
        };
        // SAFETY: `db` is open. The callback uses no argument, and SQLite passes it C strings.
        let rc = unsafe { sqlite3_set_authorizer(db, Some(authorize), ptr::null_mut()) };
        if rc != SQLITE_OK {
            return Err(conn.last_error(rc));
        }
        Ok(conn)
    }

    /// Interrupt statements, and stop waiting for locks, once `deadline` has passed.
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        if deadline.is_none() && self.deadline.get().is_none() {
            return;
        }
        self.deadline.set(deadline);
        let busy = deadline.map_or(BUSY_TIMEOUT_MS, |d| {
            // Rounded up: a wait that ends before the deadline would look like an ordinary lock
            // error, which PHP code can catch.
            let left = d.saturating_duration_since(Instant::now()).as_millis() + 1;
            c_int::try_from(left).map_or(BUSY_TIMEOUT_MS, |ms| ms.min(BUSY_TIMEOUT_MS))
        });
        let arg = Rc::as_ptr(&self.deadline).cast_mut();
        // SAFETY: `self.db` is open. The callback only runs inside calls on `self.db`,
        // on this thread, and only reads. The connection is closed before the cell is dropped.
        unsafe {
            sqlite3_busy_timeout(self.db, busy);
            sqlite3_progress_handler(self.db, PROGRESS_OPS, Some(past_deadline), arg.cast());
        }
    }

    /// Refuse `ATTACH` and every form of `VACUUM`, which can open other files.
    pub fn forbid_attach(&mut self) {
        // SAFETY: `self.db` is a live open connection handle.
        unsafe {
            sqlite3_limit(self.db, SQLITE_LIMIT_ATTACHED, 0);
        }
    }

    /// Execute one or more semicolon-separated SQL statements without bound parameters.
    pub fn exec_batch(&mut self, sql: &str) -> Result<i64, SqliteError> {
        let mut rest = sql.as_bytes();
        let mut last_changes = 0i64;
        while !rest.is_empty() {
            let rest_len = c_int::try_from(rest.len()).map_err(|_| SqliteError {
                sqlstate: "HY000".to_string(),
                code: 18,
                message: "SQL statement exceeds maximum 32-bit length".to_string(),
            })?;
            let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
            let mut tail: *const c_char = ptr::null();
            // SAFETY: `self.db` is open, the text is valid for the given length, and the out-pointers
            // are live locals.
            let rc = unsafe {
                sqlite3_prepare_v2(
                    self.db,
                    rest.as_ptr().cast::<c_char>(),
                    rest_len,
                    &mut stmt,
                    &mut tail,
                )
            };
            if rc != SQLITE_OK {
                return Err(self.last_error(rc));
            }
            if !stmt.is_null() {
                let step_rc = loop {
                    // SAFETY: `stmt` is prepared and not finalized.
                    let s = unsafe { sqlite3_step(stmt) };
                    if s == SQLITE_ROW {
                        continue;
                    }
                    break s;
                };
                if step_rc != SQLITE_DONE {
                    let err = self.last_error(step_rc);
                    // SAFETY: `stmt` is finalized once and not used afterwards.
                    unsafe { sqlite3_finalize(stmt) };
                    return Err(err);
                }
                // SAFETY: `stmt` is finalized once and not used afterwards.
                unsafe { sqlite3_finalize(stmt) };
                // SAFETY: `self.db` is open.
                last_changes = i64::from(unsafe { sqlite3_changes(self.db) });
            }
            if tail.is_null() {
                break;
            }
            let consumed = (tail as usize).saturating_sub(rest.as_ptr() as usize);
            if consumed == 0 || consumed >= rest.len() {
                break;
            }
            rest = &rest[consumed..];
        }
        Ok(last_changes)
    }

    /// Compile `sql` without running it, reporting syntax and schema errors.
    pub fn check(&mut self, sql: &str) -> Result<(), SqliteError> {
        let bytes = sql.as_bytes();
        let sql_len = c_int::try_from(bytes.len()).map_err(|_| SqliteError {
            sqlstate: "HY000".to_string(),
            code: 18,
            message: "SQL statement exceeds maximum 32-bit length".to_string(),
        })?;
        let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
        // SAFETY: `self.db` is open, `bytes` is valid for `sql_len` bytes, `stmt` is a valid
        // out-pointer. Finalizing a NULL statement is a no-op.
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.db,
                bytes.as_ptr().cast::<c_char>(),
                sql_len,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(self.last_error(rc));
        }
        // SAFETY: `stmt` was just prepared and is finalized exactly once.
        unsafe { sqlite3_finalize(stmt) };
        Ok(())
    }

    /// Prepare, bind 1-based positional parameters, execute, and collect all rows.
    pub fn execute_bound(
        &mut self,
        sql: &str,
        params: &[SqliteValue],
    ) -> Result<SqliteQueryResult, SqliteError> {
        let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
        let bytes = sql.as_bytes();
        let sql_len = c_int::try_from(bytes.len()).map_err(|_| SqliteError {
            sqlstate: "HY000".to_string(),
            code: 18,
            message: "SQL statement exceeds maximum 32-bit length".to_string(),
        })?;
        // SAFETY: `self.db` is open, the text is valid for the given length, and the out-pointers
        // are live locals.
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.db,
                bytes.as_ptr().cast::<c_char>(),
                sql_len,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(self.last_error(rc));
        }
        if stmt.is_null() {
            return Ok(SqliteQueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: 0,
            });
        }

        // Bind positional parameters (1-based).
        for (i, val) in params.iter().enumerate() {
            let idx = c_int::try_from(i + 1).map_err(|_| {
                // SAFETY: `stmt` is finalized once and not used afterwards.
                unsafe { sqlite3_finalize(stmt) };
                SqliteError {
                    sqlstate: "HY000".to_string(),
                    code: 25,
                    message: "Parameter index exceeds 32-bit range".to_string(),
                }
            })?;
            let brc = match val {
                // SAFETY: `stmt` is prepared; SQLite checks the index.
                SqliteValue::Null => unsafe { sqlite3_bind_null(stmt, idx) },
                // SAFETY: `stmt` is prepared; SQLite checks the index.
                SqliteValue::Int(n) => unsafe { sqlite3_bind_int64(stmt, idx, *n) },
                // SAFETY: `stmt` is prepared; SQLite checks the index.
                SqliteValue::Float(f) => unsafe { sqlite3_bind_double(stmt, idx, *f) },
                SqliteValue::Text(b) => {
                    let blen = c_int::try_from(b.len()).map_err(|_| {
                        // SAFETY: `stmt` is finalized once and not used afterwards.
                        unsafe { sqlite3_finalize(stmt) };
                        SqliteError {
                            sqlstate: "HY000".to_string(),
                            code: 18,
                            message: "Bound text exceeds maximum 32-bit length".to_string(),
                        }
                    })?;
                    // SAFETY: as above; the bytes are valid for `blen`, and `SQLITE_TRANSIENT` has them copied.
                    unsafe {
                        sqlite3_bind_text(
                            stmt,
                            idx,
                            b.as_ptr().cast::<c_char>(),
                            blen,
                            SQLITE_TRANSIENT,
                        )
                    }
                }
                SqliteValue::Blob(b) => {
                    let blen = c_int::try_from(b.len()).map_err(|_| {
                        // SAFETY: `stmt` is finalized once and not used afterwards.
                        unsafe { sqlite3_finalize(stmt) };
                        SqliteError {
                            sqlstate: "HY000".to_string(),
                            code: 18,
                            message: "Bound blob exceeds maximum 32-bit length".to_string(),
                        }
                    })?;
                    // SAFETY: as above; the bytes are valid for `blen`, and `SQLITE_TRANSIENT` has them copied.
                    unsafe {
                        sqlite3_bind_blob(
                            stmt,
                            idx,
                            b.as_ptr().cast::<c_void>(),
                            blen,
                            SQLITE_TRANSIENT,
                        )
                    }
                }
            };
            if brc != SQLITE_OK {
                let err = self.last_error(brc);
                // SAFETY: `stmt` is finalized once and not used afterwards.
                unsafe { sqlite3_finalize(stmt) };
                return Err(err);
            }
        }

        // SAFETY: `stmt` is prepared and not finalized.
        let col_count = unsafe { sqlite3_column_count(stmt) } as usize;
        let mut columns = Vec::with_capacity(col_count);
        for c in 0..col_count {
            // SAFETY: `stmt` is live and the index is below its column count.
            let ptr_name = unsafe { sqlite3_column_name(stmt, c as c_int) };
            let name = if ptr_name.is_null() {
                format!("{c}")
            } else {
                // SAFETY: a non-null name is NUL-terminated and copied before the next call on `stmt`.
                unsafe { CStr::from_ptr(ptr_name) }
                    .to_string_lossy()
                    .into_owned()
            };
            columns.push(name);
        }

        let mut rows = Vec::new();
        loop {
            // SAFETY: `stmt` is prepared and not finalized.
            let step_rc = unsafe { sqlite3_step(stmt) };
            match step_rc {
                SQLITE_ROW => {
                    let mut row = Vec::with_capacity(col_count);
                    for c in 0..col_count {
                        let ci = c as c_int;
                        // SAFETY: the last step returned a row, and the index is below the column count.
                        let cty = unsafe { sqlite3_column_type(stmt, ci) };
                        let val = match cty {
                            SQLITE_NULL => SqliteValue::Null,
                            SQLITE_INTEGER => {
                                // SAFETY: as above.
                                SqliteValue::Int(unsafe { sqlite3_column_int64(stmt, ci) })
                            }
                            SQLITE_FLOAT => {
                                // SAFETY: as above.
                                SqliteValue::Float(unsafe { sqlite3_column_double(stmt, ci) })
                            }
                            SQLITE_TEXT | SQLITE_BLOB => {
                                // SAFETY: as above. This also settles the encoding, so the pointer below has this length.
                                let len = unsafe { sqlite3_column_bytes(stmt, ci) }.max(0) as usize;
                                // SAFETY: as above.
                                let ptr_b = unsafe { sqlite3_column_blob(stmt, ci) };
                                let slice = if len == 0 || ptr_b.is_null() {
                                    Vec::new()
                                } else {
                                    // SAFETY: the pointer is valid for `len` bytes until the next call on `stmt`; the bytes are
                                    // copied before that.
                                    unsafe { std::slice::from_raw_parts(ptr_b.cast::<u8>(), len) }
                                        .to_vec()
                                };
                                if cty == SQLITE_TEXT {
                                    SqliteValue::Text(slice)
                                } else {
                                    SqliteValue::Blob(slice)
                                }
                            }
                            _ => SqliteValue::Null,
                        };
                        row.push(val);
                    }
                    rows.push(row);
                }
                SQLITE_DONE => break,
                other => {
                    let err = self.last_error(other);
                    // SAFETY: `stmt` is finalized once and not used afterwards.
                    unsafe { sqlite3_finalize(stmt) };
                    return Err(err);
                }
            }
        }

        // SAFETY: `stmt` is finalized once and not used afterwards.
        let fin_rc = unsafe { sqlite3_finalize(stmt) };
        if fin_rc != SQLITE_OK {
            return Err(self.last_error(fin_rc));
        }

        let affected_rows = if col_count == 0 {
            // SAFETY: `self.db` is open.
            i64::from(unsafe { sqlite3_changes(self.db) })
        } else {
            rows.len() as i64
        };

        Ok(SqliteQueryResult {
            columns,
            rows,
            affected_rows,
        })
    }

    pub fn last_insert_rowid(&self) -> i64 {
        // SAFETY: `self.db` is open.
        unsafe { sqlite3_last_insert_rowid(self.db) }
    }

    pub fn in_transaction(&self) -> bool {
        // SAFETY: `self.db` is open.
        unsafe { sqlite3_get_autocommit(self.db) == 0 }
    }

    fn last_error(&self, fallback_rc: c_int) -> SqliteError {
        // SAFETY: `self.db` is open.
        let code = unsafe { sqlite3_errcode(self.db) };
        let effective = if code == SQLITE_OK { fallback_rc } else { code };
        // SAFETY: `self.db` is open.
        let message = unsafe { read_errmsg(self.db) };
        SqliteError {
            sqlstate: map_sqlstate(effective),
            code: effective,
            message,
        }
    }
}

impl Drop for SqliteConnection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: `self.db` was opened by `sqlite3_open_v2` and is closed once here.
            unsafe {
                sqlite3_close_v2(self.db);
            }
            self.db = ptr::null_mut();
        }
    }
}

/// # Safety
/// `db` must be a handle SQLite has returned and that has not been closed.
unsafe fn read_errmsg(db: *mut sqlite3) -> String {
    // SAFETY: guaranteed by the caller.
    let ptr_msg = unsafe { sqlite3_errmsg(db) };
    if ptr_msg.is_null() {
        "unknown SQLite error".to_string()
    } else {
        // SAFETY: a non-null message is NUL-terminated and copied at once.
        unsafe { CStr::from_ptr(ptr_msg) }
            .to_string_lossy()
            .into_owned()
    }
}

fn map_sqlstate(code: c_int) -> String {
    let primary = code & 0xff;
    match primary {
        SQLITE_CONSTRAINT => "23000".to_string(),
        _ => "HY000".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_memory_transactions_and_unique_constraint() {
        let mut conn = SqliteConnection::open(":memory:").expect("open memory db");
        conn.exec_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, sku TEXT UNIQUE, qty INT);")
            .expect("create table");
        conn.exec_batch("BEGIN").expect("begin");
        assert!(conn.in_transaction());
        conn.execute_bound(
            "INSERT INTO items (sku, qty) VALUES (?, ?)",
            &[SqliteValue::Text(b"SKU-1".to_vec()), SqliteValue::Int(10)],
        )
        .expect("insert 1");
        assert_eq!(conn.last_insert_rowid(), 1);
        conn.exec_batch("COMMIT").expect("commit");
        assert!(!conn.in_transaction());

        // Duplicate unique key produces SQLSTATE 23000
        let dup = conn.execute_bound(
            "INSERT INTO items (sku, qty) VALUES (?, ?)",
            &[SqliteValue::Text(b"SKU-1".to_vec()), SqliteValue::Int(5)],
        );
        let err = dup.expect_err("expected unique violation");
        assert_eq!(err.sqlstate, "23000");

        let res = conn
            .execute_bound(
                "SELECT sku, qty FROM items WHERE id = ?",
                &[SqliteValue::Int(1)],
            )
            .expect("select");
        assert_eq!(res.columns, vec!["sku", "qty"]);
        assert_eq!(res.rows.len(), 1);
        assert_eq!(res.rows[0][0], SqliteValue::Text(b"SKU-1".to_vec()));
        assert_eq!(res.rows[0][1], SqliteValue::Int(10));
    }

    /// The function takes and returns raw pointers. Statements are only compiled here.
    #[test]
    fn tokenizer_pointers_are_out_of_reach() {
        let mut conn = SqliteConnection::open(":memory:").expect("open memory db");
        for sql in [
            "SELECT fts3_tokenizer(?)",
            "SELECT fts3_tokenizer(?, ?)",
            "SELECT FTS3_Tokenizer(?, ?)",
            "SELECT 1 WHERE \"fts3_tokenizer\"(?, ?) IS NULL",
        ] {
            conn.check(sql).expect_err(sql);
        }
        conn.exec_batch("CREATE TABLE t (a); CREATE VIEW v AS SELECT fts3_tokenizer(a, a) FROM t")
            .and_then(|_| conn.check("SELECT * FROM v"))
            .expect_err("through a view");
        conn.check("SELECT upper(a), count(*) FROM t")
            .expect("other functions");
        // Full-text search itself still works, where the library has it.
        if conn
            .exec_batch("CREATE VIRTUAL TABLE f USING fts4(x, tokenize=porter)")
            .is_ok()
        {
            conn.exec_batch("INSERT INTO f VALUES ('running')")
                .expect("insert");
            let found = conn.execute_bound("SELECT x FROM f WHERE f MATCH 'run'", &[]);
            assert_eq!(found.expect("search").rows.len(), 1);
        }
    }

    /// They would outlive the connection, and in a worker the request.
    #[test]
    fn settings_of_the_whole_process_are_out_of_reach() {
        let mut conn = SqliteConnection::open(":memory:").expect("open memory db");
        for sql in [
            "PRAGMA hard_heap_limit = 1000000",
            "PRAGMA Soft_Heap_Limit = 1000000",
            "PRAGMA temp_store_directory = '/tmp'",
            "PRAGMA data_store_directory = '/tmp'",
            "SELECT * FROM pragma_soft_heap_limit(1000000)",
            "SELECT * FROM pragma_hard_heap_limit(1000000)",
        ] {
            conn.exec_batch(sql).expect_err(sql);
        }
        for sql in ["PRAGMA cache_size = 100", "PRAGMA foreign_keys = on"] {
            conn.exec_batch(sql).expect(sql);
        }
    }
}
