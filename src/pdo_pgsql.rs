//! Pure safe-Rust PostgreSQL v3.0 wire protocol client (`#![forbid(unsafe_code)]`).
//!
//! Connects directly over TCP (with optional TLS via audited `cuaphp-openssl`) to a real PostgreSQL
//! server, supporting:
//! - Startup handshake (trust, cleartext password, MD5, and pure safe-Rust SCRAM-SHA-256 auth)
//! - TLS negotiation (`sslmode=disable|allow|prefer|require|verify-ca|verify-full`, `sslrootcert`)
//! - Extended Query Protocol (`Parse` + `Bind` + `Describe` + `Execute` + `Sync`)
//! - Simple Query Protocol (`BEGIN`, `COMMIT`, `ROLLBACK`, DDL batches)
//! - Exact SQLSTATE extraction (e.g. `23505` unique violation, `40001` serialization)
//! - Explicit uncertain-COMMIT reporting (`SQLSTATE 08006`) without automatic retry

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cuaphp_openssl::{TlsStream, VerifyMode};

use crate::ext_hash::{
    base64_decode, base64_encode, hmac_algo, md5, os_random_bytes, sha256, to_hex,
};

/// PostgreSQL SSL negotiation mode (matches libpq `sslmode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgSslMode {
    Disable,
    Allow,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl PgSslMode {
    pub fn parse(mode: &str) -> Result<Self, PgError> {
        match mode {
            "disable" => Ok(Self::Disable),
            "allow" => Ok(Self::Allow),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            "verify-ca" => Ok(Self::VerifyCa),
            "verify-full" => Ok(Self::VerifyFull),
            other => Err(PgError::new(
                "08006",
                format!("invalid sslmode value: \"{other}\""),
            )),
        }
    }
}

/// How a server may ask for the password (libpq `require_auth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthMethod {
    /// The server asks for nothing.
    None,
    Password,
    Md5,
    Scram,
}

/// Authentication methods the connection string accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireAuth(Vec<AuthMethod>);

impl RequireAuth {
    /// A list such as `scram-sha-256,md5`, or `!password`, which accepts all others.
    pub fn parse(list: &str) -> Result<Option<Self>, PgError> {
        use AuthMethod::{Md5, None as Nothing, Password, Scram};
        if list.trim().is_empty() {
            return Ok(None);
        }
        let invalid = || {
            let message = format!("invalid or unsupported require_auth value: \"{list}\"");
            PgError::new("08006", message)
        };
        let mut named = Vec::new();
        let mut negated = None;
        for item in list.split(',') {
            let (not, name) = match item.trim().strip_prefix('!') {
                Some(name) => (true, name),
                None => (false, item.trim()),
            };
            if negated.replace(not).is_some_and(|before| before != not) {
                return Err(invalid());
            }
            named.push(match name {
                "none" => Nothing,
                "password" => Password,
                "md5" => Md5,
                "scram-sha-256" => Scram,
                _ => return Err(invalid()),
            });
        }
        if negated == Some(true) {
            let all = [Nothing, Password, Md5, Scram];
            named = all.into_iter().filter(|m| !named.contains(m)).collect();
        }
        Ok(Some(Self(named)))
    }
}

#[derive(Debug, Clone)]
pub struct PgTlsOptions {
    pub mode: PgSslMode,
    pub root_cert: Option<PathBuf>,
    pub require_auth: Option<RequireAuth>,
}

impl PgTlsOptions {
    fn verify_mode(&self) -> VerifyMode {
        match self.mode {
            PgSslMode::VerifyFull => VerifyMode::VerifyFull,
            PgSslMode::VerifyCa => VerifyMode::VerifyCa,
            // As in libpq: whoever names a root certificate wants it checked.
            PgSslMode::Require if self.root_cert.is_some() => VerifyMode::VerifyCa,
            _ => VerifyMode::None,
        }
    }
}

impl Default for PgTlsOptions {
    fn default() -> Self {
        Self {
            mode: PgSslMode::Prefer,
            root_cert: None,
            require_auth: None,
        }
    }
}

enum Transport {
    Plain(TcpStream),
    Tls(TlsStream),
}

/// Longest wait for a server that is being connected to.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Connection whose blocking calls end at a deadline.
struct PgStream {
    transport: Transport,
    /// Second handle on the same socket, to set timeouts below TLS.
    socket: TcpStream,
    deadline: Option<Instant>,
}

impl PgStream {
    /// Time a blocking call may take; an error once the deadline has passed.
    fn time_left(&self) -> io::Result<Option<Duration>> {
        let left = self
            .deadline
            .map(|d| d.saturating_duration_since(Instant::now()));
        if left.is_some_and(|d| d.is_zero()) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "execution time limit reached",
            ));
        }
        Ok(left)
    }

    fn set_deadline(&mut self, deadline: Option<Instant>) {
        if self.deadline.is_some() && deadline.is_none() {
            let _ = self.socket.set_read_timeout(None);
            let _ = self.socket.set_write_timeout(None);
        }
        self.deadline = deadline;
    }
}

impl Read for PgStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            self.socket.set_read_timeout(Some(left))?;
        }
        match &mut self.transport {
            Transport::Plain(s) => s.read(buf),
            Transport::Tls(s) => s.read(buf),
        }
    }
}

impl Write for PgStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            self.socket.set_write_timeout(Some(left))?;
        }
        match &mut self.transport {
            Transport::Plain(s) => s.write(buf),
            Transport::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.transport {
            Transport::Plain(s) => s.flush(),
            Transport::Tls(s) => s.flush(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PgValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgError {
    pub sqlstate: String,
    pub message: String,
    pub uncertain_commit: bool,
}

impl PgError {
    fn new(sqlstate: &str, message: impl Into<String>) -> Self {
        Self {
            sqlstate: sqlstate.to_string(),
            message: message.into(),
            uncertain_commit: false,
        }
    }
}

/// Largest server message accepted; PostgreSQL itself caps field values at 1 GiB.
const MAX_SERVER_MESSAGE: usize = 1 << 30;

/// Encode a byte length as the protocol's `Int32`, refusing values that would wrap.
fn wire_i32(len: usize) -> Result<[u8; 4], PgError> {
    i32::try_from(len).map(i32::to_be_bytes).map_err(|_| {
        PgError::new(
            "54000",
            format!("PostgreSQL message of {len} bytes exceeds the protocol limit"),
        )
    })
}

/// Encode a parameter count as the protocol's `Int16`.
fn wire_i16(count: usize) -> Result<[u8; 2], PgError> {
    i16::try_from(count).map(i16::to_be_bytes).map_err(|_| {
        PgError::new(
            "54023",
            format!("{count} bound parameters exceed the PostgreSQL limit of 32767"),
        )
    })
}

/// Protocol strings are NUL-terminated, so an embedded NUL would start a new field.
fn reject_nul(what: &str, s: &str) -> Result<(), PgError> {
    if s.contains('\0') {
        return Err(PgError::new(
            "22021",
            format!("{what} must not contain NUL bytes"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PgQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<PgValue>>,
    pub affected_rows: i64,
}

pub struct PgConnection {
    stream: PgStream,
    in_tx: bool,
    dead: bool,
    /// The server's `standard_conforming_strings`: a backslash in a literal is just that.
    standard_strings: bool,
}

/// Whether to answer a server that asks for the password this way.
fn check_auth_method(
    method: AuthMethod,
    required: Option<&RequireAuth>,
    private: bool,
) -> Result<(), PgError> {
    let why = match required {
        Some(list) if !list.0.contains(&method) => {
            "PostgreSQL server asked for an authentication method that require_auth does not allow"
        }
        None if method == AuthMethod::Password && !private => {
            "PostgreSQL server asked for the password in clear text on a connection that is not verified; use sslmode=verify-full, or require_auth=password to allow it"
        }
        _ => return Ok(()),
    };
    Err(PgError::new("08004", why))
}

/// How far the server has got with authentication.
#[derive(PartialEq, Eq)]
enum AuthState {
    Start,
    /// The password was sent, as the server asked.
    Sent,
    /// SCRAM is under way, and the server has not proved yet that it knows the password.
    Scram,
    ScramDone,
}

impl PgConnection {
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        dbname: &str,
    ) -> Result<Self, PgError> {
        Self::connect_with_tls(
            host,
            port,
            user,
            password,
            dbname,
            &PgTlsOptions::default(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn connect_with_tls(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        dbname: &str,
        tls: &PgTlsOptions,
        deadline: Option<Instant>,
    ) -> Result<Self, PgError> {
        reject_nul("User name", user)?;
        reject_nul("Password", password)?;
        reject_nul("Database name", dbname)?;
        let addr = format!("{host}:{port}");
        let give_up = Instant::now() + CONNECT_TIMEOUT;
        let handshake_deadline = deadline.map_or(give_up, |d| d.min(give_up));
        let connect_error = |e: io::Error| {
            PgError::new("08006", format!("PostgreSQL connect failed ({addr}): {e}"))
        };
        let tcp = connect_tcp(&addr, handshake_deadline).map_err(connect_error)?;
        let socket = tcp.try_clone().map_err(connect_error)?;
        let transport = negotiate_pg_tls(tcp, host, tls)?;
        let mut stream = PgStream {
            transport,
            socket,
            deadline: Some(handshake_deadline),
        };

        // StartupMessage: Int32(len) + Int32(196608 = v3.0) + key\0val\0... + \0
        let mut body = Vec::new();
        body.extend_from_slice(&196_608i32.to_be_bytes());
        body.extend_from_slice(b"user\0");
        body.extend_from_slice(user.as_bytes());
        body.push(0);
        if !dbname.is_empty() {
            body.extend_from_slice(b"database\0");
            body.extend_from_slice(dbname.as_bytes());
            body.push(0);
        }
        body.extend_from_slice(b"client_encoding\0UTF8\0");
        body.push(0);

        let total_len = wire_i32(body.len() + 4)?;
        stream
            .write_all(&total_len)
            .and_then(|()| stream.write_all(&body))
            .and_then(|()| stream.flush())
            .map_err(|e| PgError {
                sqlstate: "08006".to_string(),
                message: format!("PostgreSQL startup write failed: {e}"),
                uncertain_commit: false,
            })?;

        let mut conn = Self {
            stream,
            in_tx: false,
            dead: false,
            standard_strings: false,
        };

        let mut scram: Option<ScramState> = None;
        let mut state = AuthState::Start;
        // Whether others can read what is sent, or answer in the server's place.
        let private = match &conn.stream.transport {
            Transport::Tls(_) => !matches!(tls.verify_mode(), VerifyMode::None),
            Transport::Plain(tcp) => tcp.peer_addr().is_ok_and(|a| a.ip().is_loopback()),
        };
        let accept = |method: AuthMethod, state: &AuthState| {
            if *state != AuthState::Start {
                let why = "PostgreSQL server changed the authentication method half-way";
                return Err(PgError::new("08004", why));
            }
            check_auth_method(method, tls.require_auth.as_ref(), private)
        };

        // Authentication & startup response loop until ReadyForQuery ('Z')
        loop {
            let (tag, payload) = conn.read_message(false)?;
            match tag {
                b'R' => {
                    if payload.len() < 4 {
                        return Err(PgError {
                            sqlstate: "08P01".to_string(),
                            message: "Malformed Authentication message".to_string(),
                            uncertain_commit: false,
                        });
                    }
                    let auth_code =
                        i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    match auth_code {
                        0 => match state {
                            AuthState::Start => accept(AuthMethod::None, &state)?,
                            AuthState::Scram => {
                                return Err(PgError::new(
                                    "08P01",
                                    "PostgreSQL server ended SCRAM authentication without proving its identity",
                                ));
                            }
                            AuthState::Sent | AuthState::ScramDone => {}
                        },
                        3 => {
                            accept(AuthMethod::Password, &state)?;
                            state = AuthState::Sent;
                            // CleartextPassword
                            let mut pw = password.as_bytes().to_vec();
                            pw.push(0);
                            conn.write_message(b'p', &pw, false)?;
                        }
                        5 => {
                            accept(AuthMethod::Md5, &state)?;
                            state = AuthState::Sent;
                            // AuthenticationMD5Password: 4-byte salt follows
                            if payload.len() < 8 {
                                return Err(PgError::new("08P01", "Malformed MD5 auth challenge"));
                            }
                            let salt = &payload[4..8];
                            let mut inner_in = Vec::with_capacity(password.len() + user.len());
                            inner_in.extend_from_slice(password.as_bytes());
                            inner_in.extend_from_slice(user.as_bytes());
                            let inner_hex = to_hex(&md5(&inner_in));
                            let mut outer_in = Vec::with_capacity(inner_hex.len() + 4);
                            outer_in.extend_from_slice(&inner_hex);
                            outer_in.extend_from_slice(salt);
                            let mut resp = b"md5".to_vec();
                            resp.extend_from_slice(&to_hex(&md5(&outer_in)));
                            resp.push(0);
                            conn.write_message(b'p', &resp, false)?;
                        }
                        10 => {
                            accept(AuthMethod::Scram, &state)?;
                            state = AuthState::Scram;
                            // AuthenticationSASL: NUL-separated list of mechanisms
                            let mechs = &payload[4..];
                            let supports_scram =
                                mechs.split(|&b| b == 0).any(|m| m == b"SCRAM-SHA-256");
                            if !supports_scram {
                                return Err(PgError::new(
                                    "08004",
                                    "PostgreSQL server offered no supported SASL mechanism (SCRAM-SHA-256 required)",
                                ));
                            }
                            let (exchange, initial_msg) = ScramState::start()?;
                            scram = Some(exchange);
                            let mut resp = Vec::new();
                            resp.extend_from_slice(b"SCRAM-SHA-256\0");
                            resp.extend_from_slice(&wire_i32(initial_msg.len())?);
                            resp.extend_from_slice(&initial_msg);
                            conn.write_message(b'p', &resp, false)?;
                        }
                        11 => {
                            // AuthenticationSASLContinue
                            let Some(st) = scram.as_mut() else {
                                return Err(PgError::new(
                                    "08P01",
                                    "Unexpected AuthenticationSASLContinue",
                                ));
                            };
                            let client_final = st.handle_server_first(&payload[4..], password)?;
                            conn.write_message(b'p', &client_final, false)?;
                        }
                        12 => {
                            // AuthenticationSASLFinal
                            let Some(st) = scram.take() else {
                                return Err(PgError::new(
                                    "08P01",
                                    "Unexpected AuthenticationSASLFinal",
                                ));
                            };
                            st.verify_server_final(&payload[4..])?;
                            state = AuthState::ScramDone;
                        }
                        other => {
                            return Err(PgError {
                                sqlstate: "08004".to_string(),
                                message: format!("Unsupported PostgreSQL auth method code {other}"),
                                uncertain_commit: false,
                            });
                        }
                    }
                }
                b'S' | b'K' | b'N' => {} // ParameterStatus, BackendKeyData, NoticeResponse
                b'E' => return Err(parse_error_response(&payload, false)),
                b'Z' => {
                    conn.update_tx_status(&payload);
                    break;
                }
                _ => {}
            }
        }
        Ok(conn)
    }

    /// Text as an SQL literal, as the server will read it.
    pub fn quote(&self, text: &str) -> String {
        let text = text.replace('\'', "''");
        if self.standard_strings {
            format!("'{text}'")
        } else {
            format!("'{}'", text.replace('\\', "\\\\"))
        }
    }

    /// Make blocking calls fail once `deadline` has passed. The connection is unusable after
    /// that, because the server's answer is still pending on it.
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.stream.set_deadline(deadline);
    }

    pub fn in_transaction(&self) -> bool {
        self.in_tx && !self.dead
    }

    /// Execute a simple query string (used for DDL, `BEGIN`, `ROLLBACK`, etc.).
    pub fn simple_query(&mut self, sql: &str) -> Result<PgQueryResult, PgError> {
        self.simple_query_inner(sql, false)
    }

    /// Execute `COMMIT` with explicit uncertain-outcome detection on connection drop.
    /// Never automatically retries `COMMIT`!
    pub fn commit(&mut self) -> Result<(), PgError> {
        let res = self.simple_query_inner("COMMIT", true);
        if res.is_err() {
            self.in_tx = false;
        }
        res.map(|_| ())
    }

    fn simple_query_inner(&mut self, sql: &str, is_commit: bool) -> Result<PgQueryResult, PgError> {
        if self.dead {
            return Err(PgError {
                sqlstate: "08006".to_string(),
                message: "PostgreSQL connection is closed".to_string(),
                uncertain_commit: is_commit,
            });
        }
        reject_nul("SQL text", sql)?;
        let mut payload = sql.as_bytes().to_vec();
        payload.push(0);
        self.write_message(b'Q', &payload, is_commit)?;

        let mut col_names = Vec::new();
        let mut col_oids = Vec::new();
        let mut rows = Vec::new();
        let mut affected_rows = 0i64;
        let mut first_err: Option<PgError> = None;

        loop {
            let (tag, msg) = self.read_message(is_commit)?;
            match tag {
                b'T' => {
                    let (names, oids) = parse_row_description(&msg);
                    col_names = names;
                    col_oids = oids;
                }
                b'D' => {
                    rows.push(parse_data_row(&msg, &col_oids));
                }
                b'C' => {
                    affected_rows = parse_command_complete_count(&msg);
                }
                b'E' => {
                    if first_err.is_none() {
                        first_err = Some(parse_error_response(&msg, is_commit));
                    }
                }
                b'Z' => {
                    self.update_tx_status(&msg);
                    break;
                }
                _ => {}
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        if !col_names.is_empty() && affected_rows == 0 {
            affected_rows = rows.len() as i64;
        }
        Ok(PgQueryResult {
            columns: col_names,
            rows,
            affected_rows,
        })
    }

    /// Execute a parameterized query using PostgreSQL Extended Query Protocol (`$1`, `$2`, ...).
    pub fn execute_bound(
        &mut self,
        sql: &str,
        params: &[PgValue],
    ) -> Result<PgQueryResult, PgError> {
        if self.dead {
            return Err(PgError {
                sqlstate: "08006".to_string(),
                message: "PostgreSQL connection is closed".to_string(),
                uncertain_commit: false,
            });
        }

        reject_nul("SQL text", sql)?;

        // 1. Parse (unnamed prepared statement "")
        let mut parse_msg = Vec::new();
        parse_msg.push(0); // statement name ""
        parse_msg.extend_from_slice(sql.as_bytes());
        parse_msg.push(0);
        parse_msg.extend_from_slice(&0i16.to_be_bytes()); // let PG infer parameter types

        // 2. Bind (unnamed portal "", unnamed statement "")
        let mut bind_msg = Vec::new();
        bind_msg.push(0); // portal ""
        bind_msg.push(0); // statement ""
        bind_msg.extend_from_slice(&0i16.to_be_bytes()); // all params text format (0)
        bind_msg.extend_from_slice(&wire_i16(params.len())?);
        for p in params {
            let text: std::borrow::Cow<'_, [u8]> = match p {
                PgValue::Null => {
                    bind_msg.extend_from_slice(&(-1i32).to_be_bytes());
                    continue;
                }
                PgValue::Bool(true) => b"true".into(),
                PgValue::Bool(false) => b"false".into(),
                PgValue::Int(n) => n.to_string().into_bytes().into(),
                PgValue::Float(f) => format!("{f}").into_bytes().into(),
                PgValue::Text(b) => b.as_slice().into(),
            };
            bind_msg.extend_from_slice(&wire_i32(text.len())?);
            bind_msg.extend_from_slice(&text);
        }
        bind_msg.extend_from_slice(&0i16.to_be_bytes()); // all result columns text format

        // 3. Describe Portal ""
        let desc_msg = vec![b'P', 0];

        // 4. Execute Portal "" (0 = unlimited rows)
        let mut exec_msg = Vec::new();
        exec_msg.push(0);
        exec_msg.extend_from_slice(&0i32.to_be_bytes());

        // Write Parse + Bind + Describe + Execute + Sync in one pipeline
        let mut batch = Vec::new();
        push_msg(&mut batch, b'P', &parse_msg)?;
        push_msg(&mut batch, b'B', &bind_msg)?;
        push_msg(&mut batch, b'D', &desc_msg)?;
        push_msg(&mut batch, b'E', &exec_msg)?;
        push_msg(&mut batch, b'S', &[])?;

        if let Err(e) = self
            .stream
            .write_all(&batch)
            .and_then(|()| self.stream.flush())
        {
            self.dead = true;
            self.in_tx = false;
            return Err(PgError {
                sqlstate: "08006".to_string(),
                message: format!("PostgreSQL write error: {e}"),
                uncertain_commit: false,
            });
        }

        let mut col_names = Vec::new();
        let mut col_oids = Vec::new();
        let mut rows = Vec::new();
        let mut affected_rows = 0i64;
        let mut first_err: Option<PgError> = None;

        loop {
            let (tag, msg) = self.read_message(false)?;
            match tag {
                b'1' | b'2' | b'n' | b's' | b'N' | b'I' => {}
                b'T' => {
                    let (names, oids) = parse_row_description(&msg);
                    col_names = names;
                    col_oids = oids;
                }
                b'D' => {
                    rows.push(parse_data_row(&msg, &col_oids));
                }
                b'C' => {
                    affected_rows = parse_command_complete_count(&msg);
                }
                b'E' => {
                    if first_err.is_none() {
                        first_err = Some(parse_error_response(&msg, false));
                    }
                }
                b'Z' => {
                    self.update_tx_status(&msg);
                    break;
                }
                _ => {}
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        if !col_names.is_empty() && affected_rows == 0 {
            affected_rows = rows.len() as i64;
        }
        Ok(PgQueryResult {
            columns: col_names,
            rows,
            affected_rows,
        })
    }

    fn write_message(&mut self, tag: u8, payload: &[u8], is_commit: bool) -> Result<(), PgError> {
        let mut buf = Vec::with_capacity(5 + payload.len());
        push_msg(&mut buf, tag, payload)?;
        self.stream
            .write_all(&buf)
            .and_then(|()| self.stream.flush())
            .map_err(|e| {
                self.dead = true;
                self.in_tx = false;
                PgError {
                    sqlstate: "08006".to_string(),
                    message: if is_commit {
                        format!(
                            "COMMIT outcome uncertain: connection dropped during COMMIT ({e}); transaction not retried"
                        )
                    } else {
                        format!("PostgreSQL write error: {e}")
                    },
                    uncertain_commit: is_commit,
                }
            })
    }

    fn read_message(&mut self, is_commit: bool) -> Result<(u8, Vec<u8>), PgError> {
        let mut header = [0u8; 5];
        if let Err(e) = self.stream.read_exact(&mut header) {
            self.dead = true;
            self.in_tx = false;
            return Err(PgError {
                sqlstate: "08006".to_string(),
                message: if is_commit {
                    format!(
                        "COMMIT outcome uncertain: connection dropped during COMMIT ({e}); transaction not retried"
                    )
                } else {
                    format!("PostgreSQL read error: {e}")
                },
                uncertain_commit: is_commit,
            });
        }
        let tag = header[0];
        let len = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        let payload_len = usize::try_from(len).ok().and_then(|n| n.checked_sub(4));
        let Some(payload_len) = payload_len.filter(|n| *n <= MAX_SERVER_MESSAGE) else {
            self.dead = true;
            self.in_tx = false;
            return Err(PgError {
                sqlstate: "08P01".to_string(),
                message: format!("Invalid PostgreSQL message length {len}"),
                uncertain_commit: is_commit,
            });
        };
        // Grow with the bytes that arrive, not with the length the server announces.
        let mut payload = Vec::new();
        let received = (&mut self.stream)
            .take(payload_len as u64)
            .read_to_end(&mut payload)
            .and_then(|n| {
                if n == payload_len {
                    Ok(())
                } else {
                    Err(std::io::ErrorKind::UnexpectedEof.into())
                }
            });
        if let Err(e) = received {
            self.dead = true;
            self.in_tx = false;
            return Err(PgError {
                sqlstate: "08006".to_string(),
                message: if is_commit {
                    format!(
                        "COMMIT outcome uncertain: connection dropped during COMMIT ({e}); transaction not retried"
                    )
                } else {
                    format!("PostgreSQL payload read error: {e}")
                },
                uncertain_commit: is_commit,
            });
        }
        if tag == b'S'
            && let Some(value) = payload.strip_prefix(b"standard_conforming_strings\0")
        {
            self.standard_strings = value == b"on\0";
        }
        Ok((tag, payload))
    }

    fn update_tx_status(&mut self, payload: &[u8]) {
        if let Some(&status) = payload.first() {
            self.in_tx = matches!(status, b'T' | b'E');
        }
    }
}

impl Drop for PgConnection {
    fn drop(&mut self) {
        if !self.dead {
            let _ = self.stream.write_all(&[b'X', 0, 0, 0, 4]);
            let _ = self.stream.flush();
        }
    }
}

fn connect_tcp(addr: &str, deadline: Instant) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "host has no address");
    for a in addr.to_socket_addrs()? {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match TcpStream::connect_timeout(&a, left) {
            Ok(tcp) => {
                tcp.set_nodelay(true)?;
                // For the TLS negotiation, which reads the socket directly.
                tcp.set_read_timeout(Some(left))?;
                tcp.set_write_timeout(Some(left))?;
                return Ok(tcp);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn push_msg(out: &mut Vec<u8>, tag: u8, payload: &[u8]) -> Result<(), PgError> {
    let len = wire_i32(payload.len().saturating_add(4))?;
    out.push(tag);
    out.extend_from_slice(&len);
    out.extend_from_slice(payload);
    Ok(())
}

fn negotiate_pg_tls(
    mut tcp: TcpStream,
    host: &str,
    tls: &PgTlsOptions,
) -> Result<Transport, PgError> {
    match tls.mode {
        PgSslMode::Disable => return Ok(Transport::Plain(tcp)),
        PgSslMode::Allow => return Ok(Transport::Plain(tcp)),
        PgSslMode::Prefer | PgSslMode::Require | PgSslMode::VerifyCa | PgSslMode::VerifyFull => {}
    }

    // PostgreSQL SSLRequest: Int32(8) + Int32(80877103 = 1234.5679)
    let mut ssl_req = [0u8; 8];
    ssl_req[0..4].copy_from_slice(&8i32.to_be_bytes());
    ssl_req[4..8].copy_from_slice(&80_877_103i32.to_be_bytes());
    tcp.write_all(&ssl_req)
        .and_then(|()| tcp.flush())
        .map_err(|e| PgError::new("08006", format!("PostgreSQL SSLRequest write failed: {e}")))?;

    let mut reply = [0u8; 1];
    tcp.read_exact(&mut reply)
        .map_err(|e| PgError::new("08006", format!("PostgreSQL SSLRequest read failed: {e}")))?;

    match reply[0] {
        b'S' => {
            let tls_stream =
                TlsStream::connect(tcp, host, tls.verify_mode(), tls.root_cert.as_deref())
                    .map_err(|e| {
                        PgError::new("08006", format!("PostgreSQL TLS failed: {}", e.message))
                    })?;
            Ok(Transport::Tls(tls_stream))
        }
        b'N' => {
            if matches!(tls.mode, PgSslMode::Prefer) {
                Ok(Transport::Plain(tcp))
            } else {
                Err(PgError::new(
                    "08006",
                    "PostgreSQL server does not support SSL, but sslmode requires TLS",
                ))
            }
        }
        other => Err(PgError::new(
            "08P01",
            format!("Unexpected PostgreSQL SSLRequest response byte: {other:#x}"),
        )),
    }
}

struct ScramState {
    client_nonce: String,
    client_first_bare: String,
    expected_server_sig: Vec<u8>,
}

impl ScramState {
    fn start() -> Result<(Self, Vec<u8>), PgError> {
        let rand = os_random_bytes(18)
            .map_err(|e| PgError::new("08006", format!("SCRAM CSPRNG failed: {e}")))?;
        let client_nonce = String::from_utf8(base64_encode(&rand))
            .map_err(|_| PgError::new("08006", "SCRAM nonce encoding failed"))?;
        let client_first_bare = format!("n=,r={client_nonce}");
        let client_first_msg = format!("n,,{client_first_bare}");
        Ok((
            Self {
                client_nonce,
                client_first_bare,
                expected_server_sig: Vec::new(),
            },
            client_first_msg.into_bytes(),
        ))
    }

    fn handle_server_first(
        &mut self,
        server_first_bytes: &[u8],
        password: &str,
    ) -> Result<Vec<u8>, PgError> {
        let server_first = std::str::from_utf8(server_first_bytes)
            .map_err(|_| PgError::new("08P01", "Invalid UTF-8 in SCRAM server-first-message"))?;
        let mut full_nonce: Option<&str> = None;
        let mut salt_b64: Option<&str> = None;
        let mut iterations: Option<u32> = None;
        for part in server_first.split(',') {
            if let Some(v) = part.strip_prefix("r=") {
                full_nonce = Some(v);
            } else if let Some(v) = part.strip_prefix("s=") {
                salt_b64 = Some(v);
            } else if let Some(v) = part.strip_prefix("i=") {
                iterations = v.parse::<u32>().ok();
            }
        }
        let full_nonce = full_nonce
            .filter(|n| n.starts_with(&self.client_nonce) && n.len() > self.client_nonce.len())
            .ok_or_else(|| PgError::new("08P01", "Invalid or mismatched SCRAM server nonce"))?;
        let salt = salt_b64
            .and_then(|s| base64_decode(s.as_bytes()))
            .ok_or_else(|| PgError::new("08P01", "Invalid SCRAM salt"))?;
        let iterations = iterations
            .filter(|&i| (1..=1_000_000).contains(&i))
            .ok_or_else(|| PgError::new("08P01", "Invalid SCRAM iteration count"))?;

        let salted_password = pbkdf2_hmac_sha256(password.as_bytes(), &salt, iterations);
        let client_key = hmac_sha256(&salted_password, b"Client Key");
        let stored_key = sha256(&client_key);
        let client_final_no_proof = format!("c=biws,r={full_nonce}");
        let auth_message = format!(
            "{},{},{}",
            self.client_first_bare, server_first, client_final_no_proof
        );
        let client_sig = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut client_proof = [0u8; 32];
        for i in 0..32 {
            client_proof[i] = client_key[i] ^ client_sig[i];
        }
        let server_key = hmac_sha256(&salted_password, b"Server Key");
        self.expected_server_sig = hmac_sha256(&server_key, auth_message.as_bytes()).to_vec();

        let proof_b64 = String::from_utf8(base64_encode(&client_proof))
            .map_err(|_| PgError::new("08006", "SCRAM proof encoding failed"))?;
        Ok(format!("{client_final_no_proof},p={proof_b64}").into_bytes())
    }

    fn verify_server_final(self, server_final_bytes: &[u8]) -> Result<(), PgError> {
        if self.expected_server_sig.is_empty() {
            return Err(PgError::new("08P01", "Unexpected AuthenticationSASLFinal"));
        }
        let server_final = std::str::from_utf8(server_final_bytes)
            .map_err(|_| PgError::new("08P01", "Invalid UTF-8 in SCRAM server-final-message"))?;
        let sig_b64 = server_final
            .split(',')
            .find_map(|p| p.strip_prefix("v="))
            .ok_or_else(|| PgError::new("08P01", "Missing SCRAM server verifier"))?;
        let got = base64_decode(sig_b64.as_bytes())
            .ok_or_else(|| PgError::new("08P01", "Malformed SCRAM server verifier"))?;
        if got.len() != self.expected_server_sig.len() {
            return Err(PgError::new("28P01", "SCRAM server signature mismatch"));
        }
        let mut diff = 0u8;
        for (a, b) in got.iter().zip(self.expected_server_sig.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(PgError::new("28P01", "SCRAM server signature mismatch"));
        }
        Ok(())
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let raw = hmac_algo("sha256", key, data).expect("sha256 hmac supported");
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    out
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut first_input = Vec::with_capacity(salt.len() + 4);
    first_input.extend_from_slice(salt);
    first_input.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first_input);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn parse_row_description(payload: &[u8]) -> (Vec<String>, Vec<u32>) {
    if payload.len() < 2 {
        return (Vec::new(), Vec::new());
    }
    let count = i16::from_be_bytes([payload[0], payload[1]]).max(0) as usize;
    let mut names = Vec::with_capacity(count);
    let mut oids = Vec::with_capacity(count);
    let mut pos = 2usize;
    for _ in 0..count {
        let Some(nul) = payload[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let name = String::from_utf8_lossy(&payload[pos..pos + nul]).into_owned();
        pos += nul + 1;
        // 18 bytes follow name: table_oid(4), attr_num(2), type_oid(4), type_size(2), type_mod(4), format(2)
        if pos + 18 > payload.len() {
            break;
        }
        let type_oid = u32::from_be_bytes([
            payload[pos + 6],
            payload[pos + 7],
            payload[pos + 8],
            payload[pos + 9],
        ]);
        pos += 18;
        names.push(name);
        oids.push(type_oid);
    }
    (names, oids)
}

fn parse_data_row(payload: &[u8], col_oids: &[u32]) -> Vec<PgValue> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = i16::from_be_bytes([payload[0], payload[1]]).max(0) as usize;
    let mut row = Vec::with_capacity(count);
    let mut pos = 2usize;
    for col_idx in 0..count {
        if pos + 4 > payload.len() {
            break;
        }
        let flen = i32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]);
        pos += 4;
        if flen < 0 {
            row.push(PgValue::Null);
            continue;
        }
        let ulen = flen as usize;
        if pos + ulen > payload.len() {
            break;
        }
        let raw = &payload[pos..pos + ulen];
        pos += ulen;
        let oid = col_oids.get(col_idx).copied().unwrap_or(25);
        let val = match oid {
            16 => PgValue::Bool(raw == b"t" || raw == b"true"),
            20 | 21 | 23 => std::str::from_utf8(raw)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .map_or_else(|| PgValue::Text(raw.to_vec()), PgValue::Int),
            700 | 701 => std::str::from_utf8(raw)
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .map_or_else(|| PgValue::Text(raw.to_vec()), PgValue::Float),
            _ => PgValue::Text(raw.to_vec()),
        };
        row.push(val);
    }
    row
}

fn parse_command_complete_count(payload: &[u8]) -> i64 {
    let trimmed = payload.strip_suffix(&[0]).unwrap_or(payload);
    let tag = String::from_utf8_lossy(trimmed);
    tag.split_whitespace()
        .last()
        .and_then(|tok| tok.parse::<i64>().ok())
        .unwrap_or(0)
}

fn parse_error_response(payload: &[u8], uncertain_commit: bool) -> PgError {
    let mut sqlstate = "HY000".to_string();
    let mut message = "PostgreSQL error".to_string();
    let mut pos = 0usize;
    while pos < payload.len() {
        let code = payload[pos];
        pos += 1;
        if code == 0 {
            break;
        }
        let Some(nul) = payload[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let text = String::from_utf8_lossy(&payload[pos..pos + nul]).into_owned();
        pos += nul + 1;
        match code {
            b'C' => sqlstate = text,
            b'M' => message = text,
            _ => {}
        }
    }
    PgError {
        sqlstate,
        message,
        uncertain_commit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_lengths_are_checked_instead_of_wrapping() {
        assert_eq!(wire_i16(32_767).unwrap(), [0x7f, 0xff]);
        assert_eq!(wire_i16(32_768).unwrap_err().sqlstate, "54023");
        assert_eq!(wire_i16(65_537).unwrap_err().sqlstate, "54023");
        assert_eq!(wire_i32(5).unwrap(), [0, 0, 0, 5]);
        assert_eq!(
            wire_i32(i32::MAX as usize + 1).unwrap_err().sqlstate,
            "54000"
        );
        assert_eq!(wire_i32((1usize << 32) + 8).unwrap_err().sqlstate, "54000");
    }

    #[test]
    fn nul_bytes_cannot_smuggle_protocol_fields() {
        assert!(reject_nul("SQL text", "SELECT 1").is_ok());
        assert_eq!(
            reject_nul("User name", "app\0database\0admin")
                .unwrap_err()
                .sqlstate,
            "22021"
        );
    }

    #[test]
    fn passwords_are_only_sent_as_allowed() {
        use AuthMethod::{Md5, None as Nothing, Password, Scram};
        let allowed = |list: &str, private| {
            let list = RequireAuth::parse(list).unwrap();
            [Nothing, Password, Md5, Scram]
                .map(|m| check_auth_method(m, list.as_ref(), private).is_ok())
        };
        // In clear text only if nobody can listen, or if the connection string says so.
        assert_eq!(allowed("", true), [true, true, true, true]);
        assert_eq!(allowed("", false), [true, false, true, true]);
        assert_eq!(allowed("password", false), [false, true, false, false]);
        assert_eq!(allowed("scram-sha-256", true), [false, false, false, true]);
        assert_eq!(
            allowed("md5, scram-sha-256", true),
            [false, false, true, true]
        );
        assert_eq!(allowed("!password,!md5", true), [true, false, false, true]);
        for list in ["password,!md5", "gss", "SCRAM", "password,"] {
            assert!(RequireAuth::parse(list).is_err(), "{list}");
        }
    }

    #[test]
    fn a_named_root_certificate_is_checked() {
        let verify = |mode, cert: Option<&str>| {
            let options = PgTlsOptions {
                mode,
                root_cert: cert.map(PathBuf::from),
                require_auth: None,
            };
            options.verify_mode()
        };
        assert!(matches!(verify(PgSslMode::Require, None), VerifyMode::None));
        let with = verify(PgSslMode::Require, Some("ca.pem"));
        assert!(matches!(with, VerifyMode::VerifyCa));
        let full = verify(PgSslMode::VerifyFull, Some("ca.pem"));
        assert!(matches!(full, VerifyMode::VerifyFull));
    }
}
