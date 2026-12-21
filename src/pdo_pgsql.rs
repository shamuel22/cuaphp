//! Pure safe-Rust PostgreSQL v3.0 wire protocol client (`#![forbid(unsafe_code)]`).
//!
//! Connects directly over TCP to a real PostgreSQL server, supporting:
//! - Startup handshake (trust & cleartext password auth)
//! - Extended Query Protocol (`Parse` + `Bind` + `Describe` + `Execute` + `Sync`)
//! - Simple Query Protocol (`BEGIN`, `COMMIT`, `ROLLBACK`, DDL batches)
//! - Exact SQLSTATE extraction (e.g. `23505` unique violation, `40001` serialization)
//! - Explicit uncertain-COMMIT reporting (`SQLSTATE 08006`) without automatic retry

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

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
    stream: TcpStream,
    in_tx: bool,
    dead: bool,
}

impl PgConnection {
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        dbname: &str,
    ) -> Result<Self, PgError> {
        reject_nul("User name", user)?;
        reject_nul("Password", password)?;
        reject_nul("Database name", dbname)?;
        let addr = format!("{host}:{port}");
        let mut stream = TcpStream::connect(&addr).map_err(|e| PgError {
            sqlstate: "08006".to_string(),
            message: format!("PostgreSQL connect failed ({addr}): {e}"),
            uncertain_commit: false,
        })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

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
                        0 => {} // AuthenticationOk
                        3 => {
                            // CleartextPassword
                            let mut pw = password.as_bytes().to_vec();
                            pw.push(0);
                            conn.write_message(b'p', &pw, false)?;
                        }
                        other => {
                            return Err(PgError {
                                sqlstate: "08004".to_string(),
                                message: format!(
                                    "Unsupported PostgreSQL auth method code {other} (use trust or password auth)"
                                ),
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

fn push_msg(out: &mut Vec<u8>, tag: u8, payload: &[u8]) -> Result<(), PgError> {
    let len = wire_i32(payload.len().saturating_add(4))?;
    out.push(tag);
    out.extend_from_slice(&len);
    out.extend_from_slice(payload);
    Ok(())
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
}
