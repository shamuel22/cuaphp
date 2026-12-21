//! Safe-Rust PDO core (`PDO`, `PDOStatement`, `PDOException`) supporting:
//! - SQLite 3 (via audited `phpx-pdo-sqlite` FFI boundary crate)
//! - Real PostgreSQL (via pure safe-Rust `pdo_pgsql` v3.0 wire protocol)

use std::collections::HashMap;

use phpx_pdo_sqlite::{SqliteConnection, SqliteError, SqliteValue};

use crate::bytecode::{CallSpec, UnitId};
use crate::heap::{ArrayKey, ExceptionObject, ObjectId, ObjectInstance, PhpArray};
use crate::pdo_pgsql::{PgConnection, PgError, PgValue};
use crate::stdlib::BuiltinOutcome;
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

pub const PDO_FETCH_ASSOC: i64 = 2;
pub const PDO_FETCH_NUM: i64 = 3;
pub const PDO_FETCH_BOTH: i64 = 4;
pub const PDO_ATTR_ERRMODE: i64 = 3;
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
    pub message: String,
}

impl From<SqliteError> for DbError {
    fn from(e: SqliteError) -> Self {
        let message = format!("SQLSTATE[{}]: {}", e.sqlstate, e.message);
        Self {
            sqlstate: e.sqlstate,
            message,
        }
    }
}

impl From<PgError> for DbError {
    fn from(e: PgError) -> Self {
        let message = format!("SQLSTATE[{}]: {}", e.sqlstate, e.message);
        Self {
            sqlstate: e.sqlstate,
            message,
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
    fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    fn exec(&mut self, sql: &str) -> Result<i64, DbError> {
        match self {
            Self::Sqlite(c) => Ok(c.exec_batch(sql)?),
            Self::Postgres(c) => Ok(c.simple_query(sql)?.affected_rows),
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

    fn last_insert_id(&mut self, name: Option<&str>) -> Result<String, DbError> {
        match self {
            Self::Sqlite(c) => Ok(c.last_insert_rowid().to_string()),
            Self::Postgres(c) => {
                let sql = if let Some(seq) = name {
                    format!("SELECT CURRVAL('{}')", seq.replace('\'', "''"))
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

pub(crate) struct PdoStmtState {
    pub conn_id: i64,
    pub sql: String,
    pub positional_binds: HashMap<usize, DbValue>,
    pub named_binds: HashMap<String, DbValue>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbValue>>,
    pub cursor: usize,
    pub affected_rows: i64,
}

#[derive(Default)]
pub(crate) struct PdoRegistry {
    next_conn_id: i64,
    next_stmt_id: i64,
    connections: HashMap<i64, PdoBackend>,
    statements: HashMap<i64, PdoStmtState>,
}

impl PdoRegistry {
    pub fn clear(&mut self) {
        self.statements.clear();
        self.connections.clear();
    }

    fn add_conn(&mut self, backend: PdoBackend) -> i64 {
        self.next_conn_id += 1;
        let id = self.next_conn_id;
        self.connections.insert(id, backend);
        id
    }

    fn add_stmt(&mut self, stmt: PdoStmtState) -> i64 {
        self.next_stmt_id += 1;
        let id = self.next_stmt_id;
        self.statements.insert(id, stmt);
        id
    }
}

impl Vm {
    pub(crate) fn pdo_class_const(&self, name: &[u8]) -> Option<Value> {
        match name {
            b"FETCH_ASSOC" => Some(Value::Int(PDO_FETCH_ASSOC)),
            b"FETCH_NUM" => Some(Value::Int(PDO_FETCH_NUM)),
            b"FETCH_BOTH" => Some(Value::Int(PDO_FETCH_BOTH)),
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

        let backend = if let Some(path) = dsn.strip_prefix("sqlite:") {
            match SqliteConnection::open(path) {
                Ok(conn) => PdoBackend::Sqlite(conn),
                Err(err) => return self.pdo_throw(DbError::from(err), unit_id, line),
            }
        } else if let Some(rest) = dsn.strip_prefix("pgsql:") {
            let mut host = "127.0.0.1".to_string();
            let mut port = 5432u16;
            let mut dbname = String::new();
            let mut eff_user = user;
            let mut eff_pass = pass;
            for part in rest.split(';') {
                let p = part.trim();
                if let Some((k, v)) = p.split_once('=') {
                    match k.trim().to_ascii_lowercase().as_str() {
                        "host" => host = v.trim().to_string(),
                        "port" => {
                            if let Ok(n) = v.trim().parse::<u16>() {
                                port = n;
                            }
                        }
                        "dbname" => dbname = v.trim().to_string(),
                        "user" if eff_user.is_empty() => eff_user = v.trim().to_string(),
                        "password" if eff_pass.is_empty() => eff_pass = v.trim().to_string(),
                        _ => {}
                    }
                }
            }
            if eff_user.is_empty() {
                eff_user = std::env::var("USER").unwrap_or_else(|_| "postgres".to_string());
            }
            match PgConnection::connect(&host, port, &eff_user, &eff_pass, &dbname) {
                Ok(conn) => PdoBackend::Postgres(conn),
                Err(err) => return self.pdo_throw(DbError::from(err), unit_id, line),
            }
        } else {
            return self.pdo_throw(
                DbError {
                    sqlstate: "IM002".to_string(),
                    message: format!("could not find driver for DSN '{dsn}'"),
                },
                unit_id,
                line,
            );
        };

        let conn_id = self.pdo.add_conn(backend);
        let mut props = HashMap::new();
        props.insert(b"__pdo_conn".to_vec(), Value::Int(conn_id));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"PDO".to_vec(),
            prop_order: vec![b"__pdo_conn".to_vec()],
            props,
            destroyed: false,
        });
        BuiltinOutcome::Value(Value::Object(oid))
    }

    pub(crate) fn call_pdo_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let conn_id = match self.heap.object(oid).props.get(b"__pdo_conn".as_slice()) {
            Some(Value::Int(id)) => *id,
            _ => {
                return self.pdo_throw(
                    DbError {
                        sqlstate: "08003".to_string(),
                        message: "PDO connection not initialized".to_string(),
                    },
                    unit_id,
                    line,
                );
            }
        };

        match mlower {
            b"setattribute" => BuiltinOutcome::Value(Value::Bool(true)),
            b"getattribute" => {
                let attr = spec.args.first().map_or(0, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                if attr == PDO_ATTR_ERRMODE {
                    BuiltinOutcome::Value(Value::Int(PDO_ERRMODE_EXCEPTION))
                } else {
                    BuiltinOutcome::Value(Value::Null)
                }
            }
            b"exec" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                match conn.exec(&sql) {
                    Ok(n) => BuiltinOutcome::Value(Value::Int(n)),
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"begintransaction" => {
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                if conn.in_transaction() {
                    return self.pdo_throw(
                        DbError {
                            sqlstate: "HY000".to_string(),
                            message: "There is already an active transaction".to_string(),
                        },
                        unit_id,
                        line,
                    );
                }
                match conn.begin() {
                    Ok(()) => BuiltinOutcome::Value(Value::Bool(true)),
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"commit" => {
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                if !conn.in_transaction() {
                    return self.pdo_throw(
                        DbError {
                            sqlstate: "HY000".to_string(),
                            message: "There is no active transaction".to_string(),
                        },
                        unit_id,
                        line,
                    );
                }
                match conn.commit() {
                    Ok(()) => BuiltinOutcome::Value(Value::Bool(true)),
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"rollback" => {
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                if !conn.in_transaction() {
                    return self.pdo_throw(
                        DbError {
                            sqlstate: "HY000".to_string(),
                            message: "There is no active transaction".to_string(),
                        },
                        unit_id,
                        line,
                    );
                }
                match conn.rollback() {
                    Ok(()) => BuiltinOutcome::Value(Value::Bool(true)),
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"intransaction" => {
                let active = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .is_some_and(PdoBackend::in_transaction);
                BuiltinOutcome::Value(Value::Bool(active))
            }
            b"lastinsertid" => {
                let seq = if spec.args.is_empty() {
                    None
                } else {
                    let s = self.pdo_arg_string(spec, frames, 0);
                    if s.is_empty() { None } else { Some(s) }
                };
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                match conn.last_insert_id(seq.as_deref()) {
                    Ok(id) => BuiltinOutcome::Value(Value::Bytes(id.into_bytes())),
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"prepare" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                let stmt_id = self.pdo.add_stmt(PdoStmtState {
                    conn_id,
                    sql,
                    positional_binds: HashMap::new(),
                    named_binds: HashMap::new(),
                    columns: Vec::new(),
                    rows: Vec::new(),
                    cursor: 0,
                    affected_rows: 0,
                });
                BuiltinOutcome::Value(self.make_pdo_stmt_obj(stmt_id))
            }
            b"quote" => {
                let raw = self.pdo_arg_string(spec, frames, 0);
                let escaped = raw.replace('\'', "''");
                BuiltinOutcome::Value(Value::Bytes(format!("'{escaped}'").into_bytes()))
            }
            b"query" => {
                let sql = self.pdo_arg_string(spec, frames, 0);
                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                match conn.execute_bound(&sql, &[]) {
                    Ok(qr) => {
                        let stmt_id = self.pdo.add_stmt(PdoStmtState {
                            conn_id,
                            sql,
                            positional_binds: HashMap::new(),
                            named_binds: HashMap::new(),
                            columns: qr.columns,
                            rows: qr.rows,
                            cursor: 0,
                            affected_rows: qr.affected_rows,
                        });
                        BuiltinOutcome::Value(self.make_pdo_stmt_obj(stmt_id))
                    }
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            _ => BuiltinOutcome::Value(Value::Null),
        }
    }

    pub(crate) fn call_pdo_stmt_method(
        &mut self,
        oid: ObjectId,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &mut [CallFrame],
        unit_id: UnitId,
        line: Option<u32>,
    ) -> BuiltinOutcome {
        let stmt_id = match self.heap.object(oid).props.get(b"__pdo_stmt".as_slice()) {
            Some(Value::Int(id)) => *id,
            _ => return BuiltinOutcome::Value(Value::Bool(false)),
        };

        match mlower {
            b"bindvalue" | b"bindparam" => {
                let Some(p_arg) = spec.args.first() else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };
                let key_val = self.read_deref(frames, p_arg.reg);
                let val_php = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let db_val = DbValue::from_php(&val_php, &self.heap);
                if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                    match &key_val {
                        Value::Int(n) => {
                            st.positional_binds.insert((*n).max(1) as usize, db_val);
                        }
                        _ => {
                            let s = String::from_utf8_lossy(&key_val.to_echo_bytes(&self.heap))
                                .into_owned();
                            let normalized = s.strip_prefix(':').unwrap_or(&s).to_string();
                            st.named_binds.insert(normalized, db_val);
                        }
                    }
                }
                self.heap.release_value(&key_val);
                self.heap.release_value(&val_php);
                BuiltinOutcome::Value(Value::Bool(true))
            }
            b"execute" => {
                let mut pos_override: Option<Vec<DbValue>> = None;
                let mut named_override: Option<HashMap<String, DbValue>> = None;

                if let Some(first) = spec.args.first() {
                    let av = self.read_deref(frames, first.reg);
                    if let Value::Array(aid) = av {
                        let entries: Vec<(ArrayKey, Value)> = self
                            .heap
                            .array(aid)
                            .raw_entries()
                            .iter()
                            .flatten()
                            .cloned()
                            .collect();
                        let has_named =
                            entries.iter().any(|(k, _)| matches!(k, ArrayKey::Bytes(_)));
                        if has_named {
                            let mut map = HashMap::new();
                            for (k, v) in entries {
                                let name = match k {
                                    ArrayKey::Bytes(b) => {
                                        let s = String::from_utf8_lossy(&b).into_owned();
                                        s.strip_prefix(':').unwrap_or(&s).to_string()
                                    }
                                    ArrayKey::Int(n) => n.to_string(),
                                };
                                map.insert(name, DbValue::from_php(&v, &self.heap));
                            }
                            named_override = Some(map);
                        } else {
                            let mut vec = Vec::with_capacity(entries.len());
                            for (_, v) in entries {
                                vec.push(DbValue::from_php(&v, &self.heap));
                            }
                            pos_override = Some(vec);
                        }
                        self.heap.release_array(aid);
                    } else {
                        self.heap.release_value(&av);
                    }
                }

                let Some((conn_id, sql, pos_binds, named_binds)) =
                    self.pdo.statements.get(&stmt_id).map(|s| {
                        (
                            s.conn_id,
                            s.sql.clone(),
                            s.positional_binds.clone(),
                            s.named_binds.clone(),
                        )
                    })
                else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };

                let Some(is_pg) = self
                    .pdo
                    .connections
                    .get(&conn_id)
                    .map(PdoBackend::is_postgres)
                else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };

                let (rewritten_sql, bound_values) = match rewrite_sql_placeholders(
                    &sql,
                    is_pg,
                    pos_override.as_deref(),
                    named_override.as_ref(),
                    &pos_binds,
                    &named_binds,
                ) {
                    Ok(pair) => pair,
                    Err(e) => return self.pdo_throw(e, unit_id, line),
                };

                let Some(conn) = self.pdo.connections.get_mut(&conn_id) else {
                    return BuiltinOutcome::Value(Value::Bool(false));
                };

                match conn.execute_bound(&rewritten_sql, &bound_values) {
                    Ok(qr) => {
                        if let Some(st) = self.pdo.statements.get_mut(&stmt_id) {
                            st.columns = qr.columns;
                            st.rows = qr.rows;
                            st.cursor = 0;
                            st.affected_rows = qr.affected_rows;
                        }
                        BuiltinOutcome::Value(Value::Bool(true))
                    }
                    Err(e) => self.pdo_throw(e, unit_id, line),
                }
            }
            b"fetch" => {
                let mode = spec.args.first().map_or(PDO_FETCH_BOTH, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                let next_row = self.pdo.statements.get_mut(&stmt_id).and_then(|st| {
                    if st.cursor < st.rows.len() {
                        let r = st.rows[st.cursor].clone();
                        st.cursor += 1;
                        Some((st.columns.clone(), r))
                    } else {
                        None
                    }
                });
                match next_row {
                    Some((cols, row)) => {
                        let arr = build_php_row(&cols, &row, mode);
                        BuiltinOutcome::Value(Value::Array(self.heap.alloc_array(arr)))
                    }
                    None => BuiltinOutcome::Value(Value::Bool(false)),
                }
            }
            b"fetchall" => {
                let mode = spec.args.first().map_or(PDO_FETCH_BOTH, |a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                });
                let remaining = self.pdo.statements.get_mut(&stmt_id).map(|st| {
                    let cols = st.columns.clone();
                    let rows = st.rows[st.cursor..].to_vec();
                    st.cursor = st.rows.len();
                    (cols, rows)
                });
                let mut outer = PhpArray::new();
                if let Some((cols, rows)) = remaining {
                    for row in rows {
                        let arr = build_php_row(&cols, &row, mode);
                        outer.push(Value::Array(self.heap.alloc_array(arr)));
                    }
                }
                BuiltinOutcome::Value(Value::Array(self.heap.alloc_array(outer)))
            }
            b"fetchcolumn" => {
                let col_idx = spec
                    .args
                    .first()
                    .map_or(0, |a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_int(&self.heap)
                    })
                    .max(0) as usize;
                let cell = self.pdo.statements.get_mut(&stmt_id).and_then(|st| {
                    if st.cursor < st.rows.len() {
                        let val = st.rows[st.cursor].get(col_idx).cloned();
                        st.cursor += 1;
                        val
                    } else {
                        None
                    }
                });
                BuiltinOutcome::Value(cell.map_or(Value::Bool(false), |v| v.to_php()))
            }
            b"rowcount" => {
                let rc = self
                    .pdo
                    .statements
                    .get(&stmt_id)
                    .map_or(0, |s| s.affected_rows);
                BuiltinOutcome::Value(Value::Int(rc))
            }
            _ => BuiltinOutcome::Value(Value::Null),
        }
    }

    fn make_pdo_stmt_obj(&mut self, stmt_id: i64) -> Value {
        let mut props = HashMap::new();
        props.insert(b"__pdo_stmt".to_vec(), Value::Int(stmt_id));
        let oid = self.heap.alloc_object(ObjectInstance {
            class_name: b"PDOStatement".to_vec(),
            prop_order: vec![b"__pdo_stmt".to_vec()],
            props,
            destroyed: false,
        });
        Value::Object(oid)
    }

    fn pdo_throw(&mut self, err: DbError, unit_id: UnitId, line: Option<u32>) -> BuiltinOutcome {
        let eid = self.heap.alloc_exception(ExceptionObject {
            class_name: b"PDOException".to_vec(),
            message: err.message.into_bytes(),
            code: err.sqlstate.into_bytes(),
            file: self.units[unit_id.0].source_path.clone(),
            line: line.unwrap_or(0),
        });
        BuiltinOutcome::Throw(eid)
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
/// comments, and PostgreSQL `::type` casts. Returns `SQLSTATE[HY093]` on missing bindings.
fn rewrite_sql_placeholders(
    sql: &str,
    is_pg: bool,
    pos_override: Option<&[DbValue]>,
    named_override: Option<&HashMap<String, DbValue>>,
    pos_binds: &HashMap<usize, DbValue>,
    named_binds: &HashMap<String, DbValue>,
) -> Result<(String, Vec<DbValue>), DbError> {
    let bytes = sql.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() + 16);
    let mut params = Vec::new();
    let mut i = 0usize;
    let mut pos_idx = 0usize;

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
            let val = if let Some(arr) = pos_override {
                arr.get(pos_idx - 1).cloned()
            } else {
                pos_binds.get(&pos_idx).cloned()
            };
            let Some(bound) = val else {
                return Err(DbError {
                    sqlstate: "HY093".to_string(),
                    message: format!(
                        "SQLSTATE[HY093]: Invalid parameter number: missing positional parameter #{pos_idx}"
                    ),
                });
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
            let val = named_override
                .and_then(|m| m.get(name))
                .or_else(|| named_binds.get(name))
                .cloned();
            let Some(bound) = val else {
                return Err(DbError {
                    sqlstate: "HY093".to_string(),
                    message: format!(
                        "SQLSTATE[HY093]: Invalid parameter number: parameter :{name} was not defined"
                    ),
                });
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

    let rewritten = String::from_utf8(out).map_err(|_| DbError {
        sqlstate: "HY000".to_string(),
        message: "SQLSTATE[HY000]: SQL query contains invalid UTF-8".to_string(),
    })?;
    Ok((rewritten, params))
}
