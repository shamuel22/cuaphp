//! Safe-Rust PDO core (`PDO`, `PDOStatement`, `PDOException`) supporting:
//! - SQLite 3 (via audited `phpx-pdo-sqlite` FFI boundary crate)
//! - Real PostgreSQL (via pure safe-Rust `pdo_pgsql` v3.0 wire protocol)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use phpx_pdo_sqlite::{SqliteConnection, SqliteError, SqliteValue};

use crate::bytecode::{CallSpec, UnitId};
use crate::capability::Capabilities;
use crate::heap::{ArrayKey, NativeHandle, ObjectId, ObjectInstance, PhpArray, RefId};
use crate::host::Host;
use crate::pdo_pgsql::{PgConnection, PgError, PgSslMode, PgTlsOptions, PgValue, RequireAuth};
use crate::stdlib::BuiltinOutcome;
use crate::value::{Value, given_type_name};
use crate::vm::{CallFrame, Vm};

pub const PDO_FETCH_ASSOC: i64 = 2;
pub const PDO_FETCH_NUM: i64 = 3;
pub const PDO_FETCH_BOTH: i64 = 4;
pub const PDO_FETCH_OBJ: i64 = 5;
pub const PDO_FETCH_COLUMN: i64 = 7;
pub const PDO_FETCH_KEY_PAIR: i64 = 12;
pub const PDO_ATTR_ERRMODE: i64 = 3;
pub const PDO_ATTR_DRIVER_NAME: i64 = 16;
pub const PDO_ATTR_DEFAULT_FETCH_MODE: i64 = 19;
pub const PDO_ERRMODE_SILENT: i64 = 0;
pub const PDO_ERRMODE_WARNING: i64 = 1;
pub const PDO_ERRMODE_EXCEPTION: i64 = 2;
pub const PDO_PARAM_NULL: i64 = 0;
pub const PDO_PARAM_INT: i64 = 1;
pub const PDO_PARAM_STR: i64 = 2;
pub const PDO_PARAM_BOOL: i64 = 5;

#[derive(Debug, Clone)]
pub(crate) enum DbValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

impl DbValue {
    fn from_php(val: &Value, heap: &crate::heap::Heap) -> Self {
        match heap.deref_value(val) {
            Value::Undefined | Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int(n) => Self::Int(*n),
            Value::Float(f) => Self::Float(*f),
            Value::Bytes(b) => Self::Bytes(b.clone()),
            other => Self::Bytes(other.to_echo_bytes(heap)),
        }
    }

    fn to_php(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => Value::Int(*n),
            Self::Float(f) => Value::Float(*f),
            Self::Bytes(b) => Value::Bytes(b.clone()),
        }
    }

    fn to_sqlite(&self) -> SqliteValue {
        match self {
            Self::Null => SqliteValue::Null,
            Self::Bool(b) => SqliteValue::Int(i64::from(*b)),
            Self::Int(n) => SqliteValue::Int(*n),
            Self::Float(f) => SqliteValue::Float(*f),
            Self::Bytes(b) => SqliteValue::Text(b.clone()),
        }
    }

    fn from_sqlite(v: SqliteValue) -> Self {
        match v {
            SqliteValue::Null => Self::Null,
            SqliteValue::Int(n) => Self::Int(n),
            SqliteValue::Float(f) => Self::Float(f),
            SqliteValue::Text(b) | SqliteValue::Blob(b) => Self::Bytes(b),
        }
    }

    fn to_pg(&self) -> PgValue {
        match self {
            Self::Null => PgValue::Null,
            Self::Bool(b) => PgValue::Bool(*b),
            Self::Int(n) => PgValue::Int(*n),
            Self::Float(f) => PgValue::Float(*f),
            Self::Bytes(b) => PgValue::Text(b.clone()),
        }
    }

    fn from_pg(v: PgValue) -> Self {
        match v {
            PgValue::Null => Self::Null,
            PgValue::Bool(b) => Self::Bool(b),
            PgValue::Int(n) => Self::Int(n),
            PgValue::Float(f) => Self::Float(f),
            PgValue::Text(b) => Self::Bytes(b),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DbError {
    pub sqlstate: String,
    /// Complete `PDOException` message.
    pub message: String,
    /// Driver-specific code and message, as in `errorInfo[1]` and `errorInfo[2]`.
    pub driver: Option<(i64, String)>,
}

impl DbError {
    fn new(sqlstate: &str, message: impl Into<String>) -> Self {
        Self {
            sqlstate: sqlstate.to_string(),
            message: message.into(),
            driver: None,
        }
    }

    /// The connection was dropped underneath the PHP object.
    fn closed() -> Self {
        Self::new("08003", "SQLSTATE[08003]: PDO connection is closed")
    }
}

impl From<SqliteError> for DbError {
    fn from(e: SqliteError) -> Self {
        let kind = if e.sqlstate == "23000" {
            "Integrity constraint violation"
        } else {
            "General error"
        };
        Self {
            message: format!("SQLSTATE[{}]: {kind}: {} {}", e.sqlstate, e.code, e.message),
            sqlstate: e.sqlstate,
            driver: Some((i64::from(e.code), e.message)),
        }
    }
}

impl From<PgError> for DbError {
    fn from(e: PgError) -> Self {
        Self {
            message: format!("SQLSTATE[{}]: {}", e.sqlstate, e.message),
            sqlstate: e.sqlstate,
            // libpq reports PGRES_FATAL_ERROR (7) for every failed command.
            driver: Some((7, e.message)),
        }
    }
}

pub(crate) struct QueryRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbValue>>,
    pub affected_rows: i64,
}

pub(crate) enum PdoBackend {
    Sqlite(SqliteConnection),
    Postgres(PgConnection),
}

impl PdoBackend {
    /// End blocking operations at the request's wall deadline.
    fn set_deadline(&mut self, deadline: Option<Instant>) {
        match self {
            Self::Sqlite(c) => c.set_deadline(deadline),
            Self::Postgres(c) => c.set_deadline(deadline),
        }
    }

    fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    fn exec(&mut self, sql: &str) -> Result<i64, DbError> {
        match self {
            Self::Sqlite(c) => Ok(c.exec_batch(sql)?),
            Self::Postgres(c) => Ok(c.simple_query(sql)?.affected_rows),
        }
    }

    /// Report syntax errors at `prepare()` time where the backend can do so without a round trip.
    fn check(&mut self, sql: &str) -> Result<(), DbError> {
        match self {
            Self::Sqlite(c) => Ok(c.check(sql)?),
            Self::Postgres(_) => Ok(()),
        }
    }

    fn begin(&mut self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(c) => {
                c.exec_batch("BEGIN")?;
                Ok(())
            }
            Self::Postgres(c) => {
                c.simple_query("BEGIN")?;
                Ok(())
            }
        }
    }

    fn commit(&mut self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(c) => {
                c.exec_batch("COMMIT")?;
                Ok(())
            }
            Self::Postgres(c) => Ok(c.commit()?),
        }
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(c) => {
                c.exec_batch("ROLLBACK")?;
                Ok(())
            }
            Self::Postgres(c) => {
                c.simple_query("ROLLBACK")?;
                Ok(())
            }
        }
    }

    fn in_transaction(&self) -> bool {
        match self {
            Self::Sqlite(c) => c.in_transaction(),
            Self::Postgres(c) => c.in_transaction(),
        }
    }

    fn quote(&self, text: &str) -> String {
        match self {
            Self::Sqlite(_) => format!("'{}'", text.replace('\'', "''")),
            Self::Postgres(c) => c.quote(text),
        }
    }

    fn last_insert_id(&mut self, name: Option<&str>) -> Result<String, DbError> {
        match self {
            Self::Sqlite(c) => Ok(c.last_insert_rowid().to_string()),
            Self::Postgres(c) => {
                let sql = if let Some(seq) = name {
                    format!("SELECT CURRVAL({})", c.quote(seq))
                } else {
                    "SELECT LASTVAL()".to_string()
                };
                let res = c.simple_query(&sql)?;
                if let Some(first) = res.rows.first().and_then(|r| r.first()) {
                    match first {
                        PgValue::Int(n) => Ok(n.to_string()),
                        PgValue::Text(b) => Ok(String::from_utf8_lossy(b).into_owned()),
                        _ => Ok("0".to_string()),
                    }
                } else {
                    Ok("0".to_string())
                }
            }
        }
    }

    fn execute_bound(&mut self, sql: &str, params: &[DbValue]) -> Result<QueryRows, DbError> {
        match self {
            Self::Sqlite(c) => {
                let s_params: Vec<SqliteValue> = params.iter().map(DbValue::to_sqlite).collect();
                let res = c.execute_bound(sql, &s_params)?;
                let rows = res
                    .rows
                    .into_iter()
                    .map(|r| r.into_iter().map(DbValue::from_sqlite).collect())
                    .collect();
                Ok(QueryRows {
                    columns: res.columns,
                    rows,
                    affected_rows: res.affected_rows,
                })
            }
            Self::Postgres(c) => {
                let p_params: Vec<PgValue> = params.iter().map(DbValue::to_pg).collect();
                let res = c.execute_bound(sql, &p_params)?;
                let rows = res
                    .rows
                    .into_iter()
                    .map(|r| r.into_iter().map(DbValue::from_pg).collect())
                    .collect();
                Ok(QueryRows {
                    columns: res.columns,
                    rows,
                    affected_rows: res.affected_rows,
                })
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum BoundParam {
    Value(DbValue),
    Ref(RefId),
}

pub(crate) struct PdoStmtState {
    pub conn_id: i64,
    pub sql: String,
    pub positional_binds: HashMap<usize, BoundParam>,
    pub named_binds: HashMap<String, BoundParam>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbValue>>,
    pub cursor: usize,
    pub affected_rows: i64,
    /// Mode of `fetch()` calls that do not name one.
    pub fetch_mode: i64,
    /// `None` until executed; then the outcome of the last operation.
    pub last_result: Option<Result<(), DbError>>,
}

/// A live database connection, shared by its `PDO` object and that object's statements.
pub(crate) struct PdoConn {
    backend: PdoBackend,
    /// PHP objects keeping the connection open.
    owners: usize,
    errmode: i64,
    default_fetch: i64,
    last_result: Option<Result<(), DbError>>,
}

#[derive(Default)]
pub(crate) struct PdoRegistry {
    next_conn_id: i64,
    next_stmt_id: i64,
    connections: HashMap<i64, PdoConn>,
    statements: HashMap<i64, PdoStmtState>,
}

impl PdoRegistry {
    pub(crate) fn is_empty(&self) -> bool {
        self.connections.is_empty() && self.statements.is_empty()
    }

    pub fn collect_roots(&self, out: &mut Vec<Value>) {
        for st in self.statements.values() {
            for bp in st.positional_binds.values().chain(st.named_binds.values()) {
                if let BoundParam::Ref(rid) = bp {
                    out.push(Value::Ref(*rid));
                }
            }
        }
    }

    pub fn clear_returning_refs(&mut self) -> Vec<RefId> {
        let mut refs = Vec::new();
        for st in self.statements.values() {
            for bp in st.positional_binds.values().chain(st.named_binds.values()) {
                if let BoundParam::Ref(rid) = bp {
                    refs.push(*rid);
                }
            }
        }
        self.statements.clear();
        self.connections.clear();
        refs
    }

    fn add_conn(&mut self, conn: PdoConn) -> i64 {
        self.next_conn_id += 1;
        let id = self.next_conn_id;
        self.connections.insert(id, conn);
        id
    }

    fn add_stmt(&mut self, stmt: PdoStmtState) -> i64 {
        if let Some(conn) = self.connections.get_mut(&stmt.conn_id) {
            conn.owners += 1;
        }
        self.next_stmt_id += 1;
        let id = self.next_stmt_id;
        self.statements.insert(id, stmt);
        id
    }

    /// Drop one owner of a connection. The last one closes it, rolling back any open transaction.
    pub fn release_connection(&mut self, id: i64) {
        let Some(conn) = self.connections.get_mut(&id) else {
            return;
        };
        conn.owners = conn.owners.saturating_sub(1);
        if conn.owners == 0
            && let Some(mut conn) = self.connections.remove(&id)
            && conn.backend.in_transaction()
        {
            // Closing the handle discards the transaction even if this fails.
            let _ = conn.backend.rollback();
        }
    }

    pub fn release_statement_returning_refs(&mut self, id: i64) -> Vec<RefId> {
        let mut refs = Vec::new();
        if let Some(stmt) = self.statements.remove(&id) {
            for bp in stmt
                .positional_binds
                .values()
                .chain(stmt.named_binds.values())
            {
                if let BoundParam::Ref(rid) = bp {
                    refs.push(*rid);
                }
            }
            self.release_connection(stmt.conn_id);
        }
        refs
    }
}

/// Where a PDO operation was called, for error reporting.
struct PdoCall {
    conn_id: i64,
    stmt_id: Option<i64>,
    func: String,
    unit_id: UnitId,
    line: Option<u32>,
}

impl Vm {
    pub(crate) fn pdo_class_const(&self, name: &[u8]) -> Option<Value> {
        match name {
            b"FETCH_ASSOC" => Some(Value::Int(PDO_FETCH_ASSOC)),
            b"FETCH_NUM" => Some(Value::Int(PDO_FETCH_NUM)),
            b"FETCH_BOTH" => Some(Value::Int(PDO_FETCH_BOTH)),
            b"FETCH_OBJ" => Some(Value::Int(PDO_FETCH_OBJ)),
            b"FETCH_COLUMN" => Some(Value::Int(PDO_FETCH_COLUMN)),
            b"FETCH_KEY_PAIR" => Some(Value::Int(PDO_FETCH_KEY_PAIR)),
            b"ATTR_DEFAULT_FETCH_MODE" => Some(Value::Int(PDO_ATTR_DEFAULT_FETCH_MODE)),
            b"ATTR_DRIVER_NAME" => Some(Value::Int(PDO_ATTR_DRIVER_NAME)),
            b"ERR_NONE" => Some(Value::Bytes(b"00000".to_vec())),
            b"ATTR_ERRMODE" => Some(Value::Int(PDO_ATTR_ERRMODE)),
            b"ERRMODE_SILENT" => Some(Value::Int(PDO_ERRMODE_SILENT)),
            b"ERRMODE_WARNING" => Some(Value::Int(PDO_ERRMODE_WARNING)),
            b"ERRMODE_EXCEPTION" => Some(Value::Int(PDO_ERRMODE_EXCEPTION)),
            b"PARAM_NULL" => Some(Value::Int(PDO_PARAM_NULL)),
            b"PARAM_INT" => Some(Value::Int(PDO_PARAM_INT)),
            b"PARAM_STR" => Some(Value::Int(PDO_PARAM_STR)),
            b"PARAM_BOOL" => Some(Value::Int(PDO_PARAM_BOOL)),
            _ => None,
        }
    }

    pub(crate) fn construct_pdo(
        &mut self,
        spec: &CallSpec,
        frames: &[CallFrame],
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let dsn = self.pdo_arg_string(spec, frames, 0);
        let user = self.pdo_arg_string(spec, frames, 1);
        let pass = self.pdo_arg_string(spec, frames, 2);

        let deadline = self.meter.wall_deadline();
        let opened = open_backend(&dsn, user, pass, &self.caps, deadline);
        self.clock_moved();
        let backend = match opened {
            Ok(b) => b,
            // The constructor throws regardless of the error mode.
            Err(err) => return self.pdo_throw(&err, unit_id, line),
        };
        let mut conn = PdoConn {
            backend,
            owners: 1,
            errmode: PDO_ERRMODE_EXCEPTION,
            default_fetch: PDO_FETCH_BOTH,
            last_result: None,
        };
        if let Some(opts) = spec.args.get(3)
            && let Value::Array(aid) = *self
                .heap
                .deref_value(&frames.last().unwrap().regs[opts.reg.0 as usize])
        {
            for (k, v) in self.heap.array(aid).raw_entries().iter().flatten() {
                let ArrayKey::Int(attr) = k else {
                    continue;
                };
                let val = self.heap.deref_value(v);
                if let Err((class, msg)) = set_conn_attribute(&mut conn, *attr, val, &self.heap) {
                    let msg = format!("PDO::__construct(): {msg}");
                    return BuiltinOutcome::Throw(self.alloc_exc(class, msg, unit_id, line));
                }
            }
        }

        let conn_id = self.pdo.add_conn(conn);
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"PDO".to_vec(),
            prop_order: Vec::new(),
            props: crate::tables::PropMap::new(),
            destroyed: false,
        });
        self.heap
            .attach_native(oid, NativeHandle::PdoConnection(conn_id));
        BuiltinOutcome::Value(Value::Object(oid))
    }

    /// Record a failed operation and report it according to the connection's error mode.
    fn pdo_fail(&mut self, call: &PdoCall, err: DbError, host: &mut dyn Host) -> BuiltinOutcome {
        let mut errmode = PDO_ERRMODE_EXCEPTION;
        if let Some(conn) = self.pdo.connections.get_mut(&call.conn_id) {
            errmode = conn.errmode;
            if call.stmt_id.is_none() {
                conn.last_result = Some(Err(err.clone()));
            }
        }
        if let Some(st) = call.stmt_id.and_then(|id| self.pdo.statements.get_mut(&id)) {
            st.last_result = Some(Err(err.clone()));
        }
        match errmode {
            PDO_ERRMODE_SILENT => {}
            PDO_ERRMODE_WARNING => {
                let msg = format!("{}(): {}", call.func, err.message);
                self.emit_warning(host, msg, call.unit_id, call.line);
            }
            _ => return self.pdo_throw(&err, call.unit_id, call.line),
        }
        BuiltinOutcome::Value(Value::Bool(false))
    }

    /// Run an operation on the call's connection, reporting failures per the error mode.
    fn pdo_run<T>(
        &mut self,
        call: &PdoCall,
        host: &mut dyn Host,
        op: impl FnOnce(&mut PdoBackend) -> Result<T, DbError>,
    ) -> Result<T, BuiltinOutcome> {
        let deadline = self.meter.wall_deadline();
        self.clock_moved();
        let result = match self.pdo.connections.get_mut(&call.conn_id) {
            Some(conn) => {
                conn.backend.set_deadline(deadline);
                op(&mut conn.backend)
            }
            None => Err(DbError::closed()),
        };
        match result {
            Ok(v) => {
                if let Some(st) = call.stmt_id.and_then(|id| self.pdo.statements.get_mut(&id)) {
                    st.last_result = Some(Ok(()));
                } else if let Some(conn) = self.pdo.connections.get_mut(&call.conn_id) {
                    conn.last_result = Some(Ok(()));
                }
                Ok(v)
            }
            Err(e) => Err(self.pdo_fail(call, e, host)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_pdo_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let Some(NativeHandle::PdoConnection(conn_id)) = self.heap.native_handle(oid) else {
            return self.pdo_throw(&DbError::closed(), unit_id, line);
        };
        let call_as = |name: &str| PdoCall {
            conn_id,
            stmt_id: None,
            func: format!("PDO::{name}"),
            unit_id,
            line,
        };

        match mlower {
            b"setattribute" => {
                let attr = self.pdo_arg_int(spec, frames, 0).unwrap_or(0);
                let val = spec.args.get(1).map_or(Value::Null, |a| {
                    self.heap
                        .deref_value(&frames.last().unwrap().regs[a.reg.0 as usize])
                        .clone()
                });
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                match set_conn_attribute(conn, attr, &val, &self.heap) {
                    Ok(known) => BuiltinOutcome::Value(Value::Bool(known)),
                    Err((class, msg)) => {
                        let msg = format!("PDO::setAttribute(): {msg}");
                        BuiltinOutcome::Throw(self.alloc_exc(class, msg, unit_id, line))
                    }
                }
            }
            b"getattribute" => {
                let attr = self.pdo_arg_int(spec, frames, 0).unwrap_or(0);
                let known = self.pdo.connections.get(&conn_id).and_then(|c| match attr {
                    PDO_ATTR_ERRMODE => Some(Value::Int(c.errmode)),
                    PDO_ATTR_DEFAULT_FETCH_MODE => Some(Value::Int(c.default_fetch)),
                    PDO_ATTR_DRIVER_NAME => Some(Value::Bytes(
                        if c.backend.is_postgres() {
                            b"pgsql".as_slice()
                        } else {
                            b"sqlite"
                        }
                        .to_vec(),
                    )),
                    _ => None,
                });
                match known {
                    Some(v) => BuiltinOutcome::Value(v),
                    None => self.pdo_fail(
                        &call_as("getAttribute"),
                        DbError::new(
                            "IM001",
                            "SQLSTATE[IM001]: Driver does not support this function: driver does not support that attribute",
                        ),
                        host,
                    ),
                }
            }
            b"errorcode" => {
                let last = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .and_then(|c| c.last_result.as_ref());
                BuiltinOutcome::Value(error_code(last))
            }
            b"errorinfo" => {
                let last = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .and_then(|c| c.last_result.as_ref());
                let info = error_info(last);
                BuiltinOutcome::Value(Value::Array(self.heap.alloc_array(info)))
            }
            b"exec" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                match self.pdo_run(&call_as("exec"), host, |c| c.exec(&sql)) {
                    Ok(n) => BuiltinOutcome::Value(Value::Int(n)),
                    Err(out) => out,
                }
            }
            b"begintransaction" | b"commit" | b"rollback" => {
                let active = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .is_some_and(|c| c.backend.in_transaction());
                let starting = mlower == b"begintransaction";
                if active == starting {
                    // A usage error, thrown whatever the error mode.
                    let msg = if starting {
                        "There is already an active transaction"
                    } else {
                        "There is no active transaction"
                    };
                    return self.pdo_throw(&DbError::new("0", msg), unit_id, line);
                }
                let done = match mlower {
                    b"commit" => self.pdo_run(&call_as("commit"), host, PdoBackend::commit),
                    b"rollback" => self.pdo_run(&call_as("rollBack"), host, PdoBackend::rollback),
                    _ => self.pdo_run(&call_as("beginTransaction"), host, PdoBackend::begin),
                };
                match done {
                    Ok(()) => BuiltinOutcome::Value(Value::Bool(true)),
                    Err(out) => out,
                }
            }
            b"intransaction" => {
                let active = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .is_some_and(|c| c.backend.in_transaction());
                BuiltinOutcome::Value(Value::Bool(active))
            }
            b"lastinsertid" => {
                let seq = Some(self.pdo_arg_string(spec, frames, 0)).filter(|s| !s.is_empty());
                match self.pdo_run(&call_as("lastInsertId"), host, |c| {
                    c.last_insert_id(seq.as_deref())
                }) {
                    Ok(id) => BuiltinOutcome::Value(Value::Bytes(id.into_bytes())),
                    Err(out) => out,
                }
            }
            b"prepare" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                if let Err(out) = self.pdo_run(&call_as("prepare"), host, |c| c.check(&sql)) {
                    return out;
                }
                BuiltinOutcome::Value(self.make_pdo_stmt_obj(conn_id, sql, None))
            }
            b"quote" => {
                let raw = self.pdo_arg_string(spec, frames, 0);
                match self.pdo_run(&call_as("quote"), host, |c| Ok(c.quote(&raw))) {
                    Ok(quoted) => BuiltinOutcome::Value(Value::Bytes(quoted.into_bytes())),
                    Err(out) => out,
                }
            }
            b"query" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                let mode = self.pdo_arg_int(spec, frames, 1);
                if let Some(m) = mode
                    && let Err(out) = self.check_fetch_mode("PDO::query", m, unit_id, line)
                {
                    return out;
                }
                match self.pdo_run(&call_as("query"), host, |c| c.execute_bound(&sql, &[])) {
                    Ok(rows) => {
                        let stmt = self.make_pdo_stmt_obj(conn_id, sql, Some(rows));
                        if let (Some(m), Value::Object(oid)) = (mode, &stmt)
                            && let Some(NativeHandle::PdoStatement(id)) =
                                self.heap.native_handle(*oid)
                            && let Some(st) = self.pdo.statements.get_mut(&id)
                            && m != 0
                        {
                            st.fetch_mode = m;
                        }
                        BuiltinOutcome::Value(stmt)
                    }
                    Err(out) => out,
                }
            }
            _ => BuiltinOutcome::Undefined,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_pdo_stmt_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
        host: &mut dyn Host,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let Some(NativeHandle::PdoStatement(stmt_id)) = self.heap.native_handle(oid) else {
            return self.pdo_throw(&DbError::closed(), unit_id, line);
        };
        let Some(st) = self.pdo.statements.get(&stmt_id) else {
            return self.pdo_throw(&DbError::closed(), unit_id, line);
        };
        let conn_id = st.conn_id;
        let default_mode = st.fetch_mode;

        match mlower {
            b"bindvalue" | b"bindparam" => {
                let is_param = mlower == b"bindparam";
                let Some(p_arg) = spec.args.first() else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                let key_val = self.read_deref(frames, p_arg.reg);
                let bound = if is_param {
                    let Some(src_slot) = spec.args.get(1).and_then(|a| a.ref_slot) else {
                        self.heap.release_value(&key_val);
                        return BuiltinOutcome::Throw(self.alloc_exc(
                            b"Error",
                            "PDOStatement::bindParam(): Argument #2 ($var) cannot be passed by reference"
                                .to_string(),
                            unit_id,
                            line,
                        ));
                    };
                    let rid = self.ensure_var_ref(frames, src_slot);
                    self.heap.retain_ref(rid);
                    BoundParam::Ref(rid)
                } else {
                    let val_php = spec
                        .args
                        .get(1)
                        .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                    let db_val = DbValue::from_php(&val_php, &self.heap);
                    self.heap.release_value(&val_php);
                    BoundParam::Value(db_val)
                };
                let mut bad_index = false;
                let mut replaced_ref: Option<RefId> = None;
                if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                    match &key_val {
                        Value::Int(n) => match usize::try_from(*n) {
                            Ok(idx) if idx > 0 => {
                                if let Some(BoundParam::Ref(old_r)) =
                                    st.positional_binds.insert(idx, bound)
                                {
                                    replaced_ref = Some(old_r);
                                }
                            }
                            _ => {
                                bad_index = true;
                                if let BoundParam::Ref(r) = bound {
                                    replaced_ref = Some(r);
                                }
                            }
                        },
                        _ => {
                            let s = String::from_utf8_lossy(&key_val.to_echo_bytes(&self.heap))
                                .into_owned();
                            let normalized = s.strip_prefix(':').unwrap_or(&s).to_string();
                            if let Some(BoundParam::Ref(old_r)) =
                                st.named_binds.insert(normalized, bound)
                            {
                                replaced_ref = Some(old_r);
                            }
                        }
                    }
                } else if let BoundParam::Ref(r) = bound {
                    replaced_ref = Some(r);
                }
                if let Some(r) = replaced_ref {
                    self.heap.release_ref(r);
                }
                self.heap.release_value(&key_val);
                if bad_index {
                    let func = if is_param { "bindParam" } else { "bindValue" };
                    let msg = format!(
                        "PDOStatement::{func}(): Argument #1 ($param) must be greater than or equal to 1"
                    );
                    return BuiltinOutcome::Throw(self.alloc_exc(
                        b"ValueError",
                        msg,
                        unit_id,
                        line,
                    ));
                }
                BuiltinOutcome::Value(Value::Bool(true))
            }
            b"execute" => {
                if let Some(first) = spec.args.first() {
                    let av = self.read_deref(frames, first.reg);
                    if let Value::Array(aid) = av {
                        // Parameters passed here replace all earlier bindings.
                        let mut positional = HashMap::new();
                        let mut named = HashMap::new();
                        for (k, v) in self.heap.array(aid).raw_entries().iter().flatten() {
                            let bound = BoundParam::Value(DbValue::from_php(v, &self.heap));
                            match k {
                                ArrayKey::Bytes(b) => {
                                    let s = String::from_utf8_lossy(b);
                                    named.insert(s.strip_prefix(':').unwrap_or(&s).into(), bound);
                                }
                                ArrayKey::Int(n) => {
                                    // An out-of-range key becomes an extra bind, reported below.
                                    let idx = usize::try_from(*n).map_or(usize::MAX, |n| n + 1);
                                    positional.insert(idx, bound);
                                }
                            }
                        }
                        let mut old_refs = Vec::new();
                        if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                            for bp in st.positional_binds.values().chain(st.named_binds.values()) {
                                if let BoundParam::Ref(r) = bp {
                                    old_refs.push(*r);
                                }
                            }
                            st.positional_binds = positional;
                            st.named_binds = named;
                        }
                        for r in old_refs {
                            self.heap.release_ref(r);
                        }
                    }
                    self.heap.release_value(&av);
                }

                let call = PdoCall {
                    conn_id,
                    stmt_id: Some(stmt_id),
                    func: "PDOStatement::execute".to_string(),
                    unit_id,
                    line,
                };
                let is_pg = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .is_some_and(|c| c.backend.is_postgres());
                let st = &self.pdo.statements[&stmt_id];
                let resolved_pos: HashMap<usize, DbValue> = st
                    .positional_binds
                    .iter()
                    .map(|(&idx, bp)| {
                        let dv = match bp {
                            BoundParam::Value(v) => v.clone(),
                            BoundParam::Ref(rid) => {
                                DbValue::from_php(self.heap.ref_val(*rid), &self.heap)
                            }
                        };
                        (idx, dv)
                    })
                    .collect();
                let resolved_named: HashMap<String, DbValue> = st
                    .named_binds
                    .iter()
                    .map(|(k, bp)| {
                        let dv = match bp {
                            BoundParam::Value(v) => v.clone(),
                            BoundParam::Ref(rid) => {
                                DbValue::from_php(self.heap.ref_val(*rid), &self.heap)
                            }
                        };
                        (k.clone(), dv)
                    })
                    .collect();
                let rewritten =
                    rewrite_sql_placeholders(&st.sql, is_pg, &resolved_pos, &resolved_named);
                let (sql, params) = match rewritten {
                    Ok(pair) => pair,
                    Err(e) => return self.pdo_fail(&call, e, host),
                };
                match self.pdo_run(&call, host, |c| c.execute_bound(&sql, &params)) {
                    Ok(qr) => {
                        if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                            st.columns = qr.columns;
                            st.rows = qr.rows;
                            st.cursor = 0;
                            st.affected_rows = qr.affected_rows;
                        }
                        BuiltinOutcome::Value(Value::Bool(true))
                    }
                    Err(out) => out,
                }
            }
            b"setfetchmode" => {
                let mode = self.pdo_arg_int(spec, frames, 0).unwrap_or(0);
                if let Err(out) =
                    self.check_fetch_mode("PDOStatement::setFetchMode", mode, unit_id, line)
                {
                    return out;
                }
                if let Some(st) = self.pdo.statements.get_mut(&stmt_id)
                    && mode != 0
                {
                    st.fetch_mode = mode;
                }
                BuiltinOutcome::Value(Value::Bool(true))
            }
            b"fetch" | b"fetchobject" => {
                let mode = if mlower == b"fetchobject" {
                    if !spec.args.is_empty() {
                        return self.pdo_throw(
                            &DbError::new(
                                "0",
                                "PDOStatement::fetchObject(): custom classes are not supported",
                            ),
                            unit_id,
                            line,
                        );
                    }
                    PDO_FETCH_OBJ
                } else {
                    let mode = self.pdo_arg_int(spec, frames, 0).unwrap_or(0);
                    if let Err(out) =
                        self.check_fetch_mode("PDOStatement::fetch", mode, unit_id, line)
                    {
                        return out;
                    }
                    if mode == 0 { default_mode } else { mode }
                };
                let next_row = self.pdo.statements.get_mut(&stmt_id).and_then(|st| {
                    let row = st.rows.get(st.cursor).cloned()?;
                    st.cursor += 1;
                    Some((st.columns.clone(), row))
                });
                BuiltinOutcome::Value(match next_row {
                    Some((cols, row)) => self.pdo_row_value(&cols, &row, mode, 0),
                    None => Value::Bool(false),
                })
            }
            b"fetchall" => {
                let mode = self.pdo_arg_int(spec, frames, 0).unwrap_or(0);
                if let Err(out) =
                    self.check_fetch_mode("PDOStatement::fetchAll", mode, unit_id, line)
                {
                    return out;
                }
                let mode = if mode == 0 { default_mode } else { mode };
                let column = self.pdo_arg_int(spec, frames, 1).unwrap_or(0).max(0) as usize;
                let rows = self.pdo_drain_rows(stmt_id, mode, column);
                BuiltinOutcome::Value(Value::Array(self.heap.alloc_array(rows)))
            }
            b"fetchcolumn" => {
                let col_idx = self.pdo_arg_int(spec, frames, 0).unwrap_or(0).max(0) as usize;
                let cell = self.pdo.statements.get_mut(&stmt_id).and_then(|st| {
                    let val = st.rows.get(st.cursor)?.get(col_idx).cloned();
                    st.cursor += 1;
                    val
                });
                BuiltinOutcome::Value(cell.map_or(Value::Bool(false), |v| v.to_php()))
            }
            b"rowcount" => {
                BuiltinOutcome::Value(Value::Int(self.pdo.statements[&stmt_id].affected_rows))
            }
            b"columncount" => BuiltinOutcome::Value(Value::Int(
                self.pdo.statements[&stmt_id].columns.len() as i64,
            )),
            b"closecursor" => {
                if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                    st.rows.clear();
                    st.cursor = 0;
                }
                BuiltinOutcome::Value(Value::Bool(true))
            }
            b"errorcode" => BuiltinOutcome::Value(error_code(
                self.pdo.statements[&stmt_id].last_result.as_ref(),
            )),
            b"errorinfo" => {
                let info = error_info(self.pdo.statements[&stmt_id].last_result.as_ref());
                BuiltinOutcome::Value(Value::Array(self.heap.alloc_array(info)))
            }
            _ => BuiltinOutcome::Undefined,
        }
    }

    /// Refuse fetch modes this driver does not implement instead of returning another shape.
    fn check_fetch_mode(
        &mut self,
        func: &str,
        mode: i64,
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Result<(), BuiltinOutcome> {
        if mode == 0 || is_supported_fetch_mode(mode) {
            return Ok(());
        }
        let msg = format!("{func}(): Fetch mode {mode} is not supported");
        Err(BuiltinOutcome::Throw(self.alloc_exc(
            b"ValueError",
            msg,
            unit_id,
            line,
        )))
    }

    /// Convert one row to the PHP value produced by a fetch mode.
    fn pdo_row_value(
        &mut self,
        cols: &[String],
        row: &[DbValue],
        mode: i64,
        column: usize,
    ) -> Value {
        match mode {
            PDO_FETCH_COLUMN => row.get(column).map_or(Value::Bool(false), DbValue::to_php),
            PDO_FETCH_OBJ => {
                let mut prop_order: Vec<Vec<u8>> = Vec::with_capacity(row.len());
                let mut props = crate::tables::PropMap::with_capacity(row.len());
                for (name, val) in cols.iter().zip(row) {
                    let name = name.as_bytes().to_vec();
                    if props.insert(name.clone(), val.to_php()).is_none() {
                        prop_order.push(name);
                    }
                }
                Value::Object(self.heap.alloc_object(ObjectInstance {
                    class_name: b"stdClass".to_vec(),
                    prop_order,
                    props,
                    destroyed: false,
                }))
            }
            _ => Value::Array(self.heap.alloc_array(build_php_row(cols, row, mode))),
        }
    }

    /// Fetch every remaining row of a statement.
    fn pdo_drain_rows(&mut self, stmt_id: i64, mode: i64, column: usize) -> PhpArray {
        let mut out = PhpArray::new();
        let Some(st) = self.pdo.statements.get_mut(&stmt_id) else {
            return out;
        };
        let cols = st.columns.clone();
        let start = st.cursor.min(st.rows.len());
        let rows = st.rows.split_off(start);
        for row in rows {
            if mode == PDO_FETCH_KEY_PAIR {
                if let [key, val, ..] = row.as_slice() {
                    out.insert(ArrayKey::from_value(&key.to_php()), val.to_php());
                }
            } else {
                let v = self.pdo_row_value(&cols, &row, mode, column);
                out.push(v);
            }
        }
        out
    }

    /// Rows yielded by `foreach ($statement as $row)`.
    pub(crate) fn pdo_statement_rows(&mut self, oid: ObjectId) -> PhpArray {
        let Some(NativeHandle::PdoStatement(id)) = self.heap.native_handle(oid) else {
            return PhpArray::new();
        };
        let mode = self
            .pdo
            .statements
            .get(&id)
            .map_or(PDO_FETCH_BOTH, |s| s.fetch_mode);
        self.pdo_drain_rows(id, mode, 0)
    }

    fn make_pdo_stmt_obj(&mut self, conn_id: i64, sql: String, result: Option<QueryRows>) -> Value {
        let fetch_mode = self
            .pdo
            .connections
            .get(&conn_id)
            .map_or(PDO_FETCH_BOTH, |c| c.default_fetch);
        let mut props = crate::tables::PropMap::new();
        props.insert(
            b"queryString".to_vec(),
            Value::Bytes(sql.clone().into_bytes()),
        );
        let last_result = result.is_some().then_some(Ok(()));
        let result = result.unwrap_or(QueryRows {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: 0,
        });
        let stmt_id = self.pdo.add_stmt(PdoStmtState {
            conn_id,
            sql,
            positional_binds: HashMap::new(),
            named_binds: HashMap::new(),
            columns: result.columns,
            rows: result.rows,
            cursor: 0,
            affected_rows: result.affected_rows,
            fetch_mode,
            last_result,
        });
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"PDOStatement".to_vec(),
            prop_order: vec![b"queryString".to_vec()],
            props,
            destroyed: false,
        });
        self.heap
            .attach_native(oid, NativeHandle::PdoStatement(stmt_id));
        Value::Object(oid)
    }

    fn pdo_throw(&mut self, err: &DbError, unit_id: UnitId, line: Option<u32>) -> BuiltinOutcome {
        let eid = self.alloc_exc(b"PDOException", err.message.clone(), unit_id, line);
        let code = match err.sqlstate.as_str() {
            "0" => Value::Int(0),
            state => Value::Bytes(state.as_bytes().to_vec()),
        };
        self.store_property(eid, b"code".to_vec(), code);
        BuiltinOutcome::Throw(eid)
    }

    fn pdo_arg_int(&self, spec: &CallSpec, frames: &[CallFrame], idx: usize) -> Option<i64> {
        let arg = spec.args.get(idx)?;
        let reg = &frames.last().unwrap().regs[arg.reg.0 as usize];
        match self.heap.deref_value(reg) {
            Value::Null | Value::Undefined => None,
            v => Some(v.to_int(&self.heap)),
        }
    }

    fn pdo_arg_string(&self, spec: &CallSpec, frames: &[CallFrame], idx: usize) -> String {
        spec.args
            .get(idx)
            .map(|a| {
                String::from_utf8_lossy(
                    &frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap),
                )
                .into_owned()
            })
            .unwrap_or_default()
    }
}

fn denied(e: std::io::Error) -> DbError {
    DbError::new("HY000", format!("SQLSTATE[HY000] [14] {e}"))
}

/// Options that change nothing here, or ask for what is done anyway.
fn is_harmless_option(name: &str, value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    match name {
        "application_name"
        | "fallback_application_name"
        | "connect_timeout"
        | "keepalives"
        | "keepalives_idle"
        | "keepalives_interval"
        | "keepalives_count"
        | "tcp_user_timeout"
        | "sslsni" => true,
        "client_encoding" => matches!(value.as_str(), "" | "auto" | "utf8" | "utf-8" | "unicode"),
        "sslcompression" => value != "1",
        "gssencmode" | "channel_binding" => matches!(value.as_str(), "" | "disable" | "prefer"),
        "sslnegotiation" => matches!(value.as_str(), "" | "postgres"),
        "target_session_attrs" => matches!(value.as_str(), "" | "any"),
        "load_balance_hosts" => matches!(value.as_str(), "" | "disable"),
        _ => value.is_empty(),
    }
}

/// Split a connection string of libpq: `keyword = value`, where a value may be quoted. As in PHP,
/// semicolons count as spaces.
fn parse_conninfo(text: &str) -> Result<Vec<(String, String)>, String> {
    let is_space = |c: &char| c.is_ascii_whitespace() || *c == ';';
    let mut chars = text.chars().peekable();
    let mut out = Vec::new();
    loop {
        while chars.next_if(is_space).is_some() {}
        if chars.peek().is_none() {
            return Ok(out);
        }
        let mut name = String::new();
        while let Some(c) = chars.next_if(|c| *c != '=' && !is_space(c)) {
            name.push(c);
        }
        while chars.next_if(is_space).is_some() {}
        if chars.next() != Some('=') {
            return Err(format!(
                "missing \"=\" after \"{name}\" in connection info string"
            ));
        }
        while chars.next_if(is_space).is_some() {}
        let mut value = String::new();
        if chars.next_if_eq(&'\'').is_some() {
            loop {
                match chars.next() {
                    Some('\'') => break,
                    Some('\\') => value.extend(chars.next()),
                    Some(';') => value.push(' '),
                    Some(c) => value.push(c),
                    None => {
                        return Err("unterminated quoted string in connection info string".into());
                    }
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| !is_space(c)) {
                match c {
                    '\\' => value.extend(chars.next()),
                    c => value.push(c),
                }
            }
        }
        out.push((name.to_ascii_lowercase(), value));
    }
}

fn open_backend(
    dsn: &str,
    user: String,
    pass: String,
    caps: &Capabilities,
    deadline: Option<Instant>,
) -> Result<PdoBackend, DbError> {
    if let Some(path) = dsn.strip_prefix("sqlite:") {
        if !caps.is_restricted() {
            return Ok(PdoBackend::Sqlite(SqliteConnection::open(path)?));
        }
        // An empty name is a private temporary database.
        if !path.is_empty() && path != ":memory:" {
            // Never interpreted as a URI, whatever the library's build options.
            if path.starts_with("file:") {
                let e = std::io::Error::other("restricted profile denies SQLite URI filenames");
                return Err(denied(e));
            }
            let (dir, name) = caps.place(Path::new(path)).map_err(denied)?;
            let mut conn = SqliteConnection::open_confined(dir, &name)?;
            conn.forbid_attach();
            return Ok(PdoBackend::Sqlite(conn));
        }
        let mut conn = SqliteConnection::open(path)?;
        // ATTACH and VACUUM INTO would open files that were not checked.
        conn.forbid_attach();
        return Ok(PdoBackend::Sqlite(conn));
    }
    let Some(rest) = dsn.strip_prefix("pgsql:") else {
        return Err(DbError::new(
            "IM002",
            format!("could not find driver for DSN '{dsn}'"),
        ));
    };
    let mut host = "127.0.0.1".to_string();
    let mut port = 5432u16;
    let mut dbname = String::new();
    let mut eff_user = user;
    let mut eff_pass = pass;
    // libpq's default would try TLS first; `prefer` also permits plaintext.
    let mut sslmode = caps
        .env_var("PGSSLMODE")
        .unwrap_or_else(|| "prefer".to_string());
    let mut sslrootcert: Option<PathBuf> = caps
        .env_var("PGSSLROOTCERT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut require_auth = caps.env_var("PGREQUIREAUTH").unwrap_or_default();
    let invalid = |why: String| DbError::new("08006", format!("SQLSTATE[08006] [7] {why}"));
    for (k, v) in parse_conninfo(rest).map_err(invalid)? {
        let v = v.as_str();
        match k.as_str() {
            "host" => host = v.to_string(),
            "port" => {
                port = v.parse().map_err(|_| {
                    DbError::new(
                        "08006",
                        format!("SQLSTATE[08006] [7] invalid port number: \"{v}\""),
                    )
                })?;
            }
            "dbname" => dbname = v.to_string(),
            "user" if eff_user.is_empty() => eff_user = v.to_string(),
            "password" if eff_pass.is_empty() => eff_pass = v.to_string(),
            "user" | "password" => {}
            "sslmode" => sslmode = v.to_ascii_lowercase(),
            "sslrootcert" => {
                if !v.is_empty() {
                    sslrootcert = Some(PathBuf::from(v));
                }
            }
            "require_auth" => require_auth = v.to_string(),
            _ if is_harmless_option(&k, v) => {}
            _ => {
                // Whoever sets an option relies on it, above all if it is about security.
                let why = format!("connection option \"{k}\" with this value is not supported");
                return Err(invalid(why));
            }
        }
    }
    let parsed_mode = PgSslMode::parse(&sslmode)?;
    let tls_opts = PgTlsOptions {
        mode: parsed_mode,
        root_cert: sslrootcert,
        require_auth: RequireAuth::parse(&require_auth)?,
    };
    if eff_user.is_empty() {
        eff_user = caps
            .env_var("USER")
            .unwrap_or_else(|| "postgres".to_string());
    }
    caps.check_net(&host, port).map_err(denied)?;
    if let Some(cert) = &tls_opts.root_cert {
        caps.check_path(cert, false).map_err(denied)?;
    }
    let conn = PgConnection::connect_with_tls(
        &host, port, &eff_user, &eff_pass, &dbname, &tls_opts, deadline,
    )?;
    Ok(PdoBackend::Postgres(conn))
}

fn is_supported_fetch_mode(mode: i64) -> bool {
    matches!(
        mode,
        PDO_FETCH_ASSOC
            | PDO_FETCH_NUM
            | PDO_FETCH_BOTH
            | PDO_FETCH_OBJ
            | PDO_FETCH_COLUMN
            | PDO_FETCH_KEY_PAIR
    )
}

/// Apply `PDO::setAttribute()`. `Ok(false)` means the driver does not know the attribute.
fn set_conn_attribute(
    conn: &mut PdoConn,
    attr: i64,
    val: &Value,
    heap: &crate::heap::Heap,
) -> Result<bool, (&'static [u8], String)> {
    if !matches!(attr, PDO_ATTR_ERRMODE | PDO_ATTR_DEFAULT_FETCH_MODE) {
        return Ok(false);
    }
    let n = match val {
        Value::Int(n) => *n,
        Value::Bool(b) => i64::from(*b),
        Value::Bytes(b) if !b.is_empty() && b.iter().all(u8::is_ascii_digit) => val.to_int(heap),
        other => {
            return Err((
                b"TypeError",
                format!(
                    "Attribute value must be of type int for selected attribute, {} given",
                    given_type_name(other, heap)
                ),
            ));
        }
    };
    if attr == PDO_ATTR_ERRMODE {
        if !(PDO_ERRMODE_SILENT..=PDO_ERRMODE_EXCEPTION).contains(&n) {
            return Err((
                b"ValueError",
                "Argument #2 ($value) Error mode must be one of the PDO::ERRMODE_* constants"
                    .to_string(),
            ));
        }
        conn.errmode = n;
    } else {
        if !is_supported_fetch_mode(n) {
            return Err((b"ValueError", format!("Fetch mode {n} is not supported")));
        }
        conn.default_fetch = n;
    }
    Ok(true)
}

fn error_code(last: Option<&Result<(), DbError>>) -> Value {
    match last {
        None => Value::Null,
        Some(Ok(())) => Value::Bytes(b"00000".to_vec()),
        Some(Err(e)) => Value::Bytes(e.sqlstate.clone().into_bytes()),
    }
}

fn error_info(last: Option<&Result<(), DbError>>) -> PhpArray {
    let (code, driver) = match last {
        None => ("", None),
        Some(Ok(())) => ("00000", None),
        Some(Err(e)) => (e.sqlstate.as_str(), e.driver.as_ref()),
    };
    let mut info = PhpArray::new();
    info.push(Value::Bytes(code.as_bytes().to_vec()));
    info.push(driver.map_or(Value::Null, |(n, _)| Value::Int(*n)));
    info.push(driver.map_or(Value::Null, |(_, m)| Value::Bytes(m.clone().into_bytes())));
    info
}

fn build_php_row(cols: &[String], row: &[DbValue], mode: i64) -> PhpArray {
    let mut arr = PhpArray::new();
    for (i, val) in row.iter().enumerate() {
        let php_val = val.to_php();
        match mode {
            PDO_FETCH_ASSOC => {
                if let Some(cname) = cols.get(i) {
                    arr.insert(ArrayKey::Bytes(cname.as_bytes().to_vec()), php_val);
                }
            }
            PDO_FETCH_NUM => {
                arr.insert(ArrayKey::Int(i as i64), php_val);
            }
            _ => {
                if let Some(cname) = cols.get(i) {
                    arr.insert(ArrayKey::Bytes(cname.as_bytes().to_vec()), php_val.clone());
                }
                arr.insert(ArrayKey::Int(i as i64), php_val);
            }
        }
    }
    arr
}

/// Rewrite `?` and `:named` SQL placeholders into `?` (SQLite) or `$1, $2, ...` (PostgreSQL),
/// preserving UTF-8 bytes intact, skipping single/double-quoted literals, `--` and `/* */`
/// comments, and PostgreSQL `::type` casts. Returns `SQLSTATE[HY093]` on missing or
/// surplus bindings.
fn rewrite_sql_placeholders(
    sql: &str,
    is_pg: bool,
    pos_binds: &HashMap<usize, DbValue>,
    named_binds: &HashMap<String, DbValue>,
) -> Result<(String, Vec<DbValue>), DbError> {
    let bytes = sql.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() + 16);
    let mut params = Vec::new();
    let mut i = 0usize;
    let mut pos_idx = 0usize;
    let mut used_names = std::collections::HashSet::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            out.push(b);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c);
                i += 1;
                if c == b'\'' {
                    if i < bytes.len() && bytes[i] == b'\'' {
                        out.push(b'\'');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if b == b'"' {
            out.push(b);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c);
                i += 1;
                if c == b'"' {
                    if i < bytes.len() && bytes[i] == b'"' {
                        out.push(b'"');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c);
                i += 1;
                if c == b'\n' {
                    break;
                }
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push(b'/');
            out.push(b'*');
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push(b'*');
                    out.push(b'/');
                    i += 2;
                    break;
                }
                out.push(bytes[i]);
                i += 1;
            }
            continue;
        }
        if b == b'?' {
            if is_pg && i + 1 < bytes.len() && bytes[i + 1] == b'?' {
                out.push(b'?');
                i += 2;
                continue;
            }
            pos_idx += 1;
            let Some(bound) = pos_binds.get(&pos_idx).cloned() else {
                return Err(DbError::new(
                    "HY093",
                    format!(
                        "SQLSTATE[HY093]: Invalid parameter number: missing positional parameter #{pos_idx}"
                    ),
                ));
            };
            params.push(bound);
            if is_pg {
                out.extend_from_slice(format!("${}", params.len()).as_bytes());
            } else {
                out.push(b'?');
            }
            i += 1;
            continue;
        }
        if b == b':' && i + 1 < bytes.len() && bytes[i + 1] == b':' {
            out.extend_from_slice(b"::");
            i += 2;
            continue;
        }
        if b == b':'
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let name = &sql[start..end];
            used_names.insert(name);
            let Some(bound) = named_binds.get(name).cloned() else {
                return Err(DbError::new(
                    "HY093",
                    format!(
                        "SQLSTATE[HY093]: Invalid parameter number: parameter :{name} was not defined"
                    ),
                ));
            };
            params.push(bound);
            if is_pg {
                out.extend_from_slice(format!("${}", params.len()).as_bytes());
            } else {
                out.push(b'?');
            }
            i = end;
            continue;
        }
        out.push(b);
        i += 1;
    }

    // A bind that matches no placeholder is a mistake in the query or the call.
    if pos_binds.keys().any(|i| *i > pos_idx)
        || named_binds.keys().any(|n| !used_names.contains(n.as_str()))
    {
        return Err(DbError::new(
            "HY093",
            "SQLSTATE[HY093]: Invalid parameter number: number of bound variables does not match number of tokens",
        ));
    }

    let rewritten = String::from_utf8(out).map_err(|_| {
        DbError::new(
            "HY000",
            "SQLSTATE[HY000]: SQL query contains invalid UTF-8".to_string(),
        )
    })?;
    Ok((rewritten, params))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_strings_follow_the_grammar_of_libpq() {
        let parse = |text: &str| {
            let options = parse_conninfo(text)?;
            let options = options.iter().map(|(k, v)| format!("{k}={v}"));
            Ok::<_, String>(options.collect::<Vec<_>>().join("|"))
        };
        for (text, expected) in [
            ("host=a;port=5;dbname=b", "host=a|port=5|dbname=b"),
            ("host=a port=5", "host=a|port=5"),
            (
                "sslmode = verify-full ; host= a",
                "sslmode=verify-full|host=a",
            ),
            ("password='a b=\\'c\\\\' user=x", "password=a b='c\\|user=x"),
            ("password=a\\ b", "password=a b"),
            ("user='' host=a", "user=|host=a"),
            (" ; ", ""),
        ] {
            assert_eq!(parse(text).as_deref(), Ok(expected), "{text}");
        }
        assert!(parse("host=a sslmode").unwrap_err().starts_with("missing"));
        assert!(parse("host='a").unwrap_err().starts_with("unterminated"));
    }
}
