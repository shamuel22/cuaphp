//! Minimal, audited OpenSSL TLS client FFI boundary for cuaPHP.
//!
//! All `unsafe` FFI calls to system `libssl`/`libcrypto` are isolated inside this crate so the
//! core `cphp` crate maintains `#![forbid(unsafe_code)]`.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_ulong, c_void};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::ptr;

#[repr(C)]
#[allow(non_camel_case_types)]
struct SSL_METHOD {
    _private: [u8; 0],
}

#[repr(C)]
#[allow(non_camel_case_types)]
struct SSL_CTX {
    _private: [u8; 0],
}

#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
struct SSL {
    _private: [u8; 0],
}

const SSL_VERIFY_NONE: c_int = 0;
const SSL_VERIFY_PEER: c_int = 1;
const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;
const TLS1_2_VERSION: c_long = 0x0303;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const TLSEXT_NAMETYPE_HOST_NAME: c_long = 0;
const SSL_ERROR_ZERO_RETURN: c_int = 6;
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;
const SSL_ERROR_SYSCALL: c_int = 5;
const X509_V_OK: c_long = 0;

#[link(name = "ssl")]
#[link(name = "crypto")]
unsafe extern "C" {
    fn TLS_client_method() -> *const SSL_METHOD;
    fn SSL_CTX_new(method: *const SSL_METHOD) -> *mut SSL_CTX;
    fn SSL_CTX_free(ctx: *mut SSL_CTX);
    fn SSL_CTX_set_default_verify_paths(ctx: *mut SSL_CTX) -> c_int;
    fn SSL_CTX_load_verify_locations(
        ctx: *mut SSL_CTX,
        ca_file: *const c_char,
        ca_path: *const c_char,
    ) -> c_int;
    fn SSL_CTX_set_verify(ctx: *mut SSL_CTX, mode: c_int, callback: *const c_void);
    fn SSL_CTX_ctrl(ctx: *mut SSL_CTX, cmd: c_int, larg: c_long, parg: *mut c_void) -> c_long;
    fn SSL_new(ctx: *mut SSL_CTX) -> *mut SSL;
    fn SSL_free(ssl: *mut SSL);
    fn SSL_set_fd(ssl: *mut SSL, fd: c_int) -> c_int;
    fn SSL_ctrl(ssl: *mut SSL, cmd: c_int, larg: c_long, parg: *mut c_void) -> c_long;
    fn SSL_set1_host(ssl: *mut SSL, hostname: *const c_char) -> c_int;
    fn SSL_connect(ssl: *mut SSL) -> c_int;
    fn SSL_read(ssl: *mut SSL, buf: *mut c_void, num: c_int) -> c_int;
    fn SSL_write(ssl: *mut SSL, buf: *const c_void, num: c_int) -> c_int;
    fn SSL_shutdown(ssl: *mut SSL) -> c_int;
    fn SSL_get_error(ssl: *const SSL, ret: c_int) -> c_int;
    fn SSL_get_verify_result(ssl: *const SSL) -> c_long;
    fn ERR_get_error() -> c_ulong;
    fn ERR_clear_error();
    fn ERR_error_string_n(e: c_ulong, buf: *mut c_char, len: usize);
}

/// TLS peer verification policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyMode {
    /// Encrypt transport without validating server certificate chain (matches `sslmode=require`).
    None,
    /// Validate server certificate chain against trusted CA store (`sslmode=verify-ca`).
    VerifyCa,
    /// Validate server certificate chain AND match hostname/SAN (`sslmode=verify-full`).
    VerifyFull,
}

#[derive(Debug, Clone)]
pub struct TlsError {
    pub message: String,
}

impl std::fmt::Display for TlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TlsError {}

fn last_openssl_error(fallback: &str) -> String {
    let mut parts = Vec::new();
    loop {
        // SAFETY: `ERR_get_error` reads and pops from the thread-local OpenSSL error queue.
        let code = unsafe { ERR_get_error() };
        if code == 0 {
            break;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable memory of `buf.len()` bytes; OpenSSL always NUL-terminates.
        unsafe { ERR_error_string_n(code, buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
        let msg = CStr::from_bytes_until_nul(&buf)
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_else(|_| format!("openssl error {code:#x}"));
        parts.push(msg);
    }
    if parts.is_empty() {
        fallback.to_string()
    } else {
        parts.join("; ")
    }
}

/// Drops errors left by earlier calls, which `SSL_get_error` would otherwise blame on the next one.
fn clear_openssl_errors() {
    // SAFETY: only touches the calling thread's error queue.
    unsafe { ERR_clear_error() };
}

/// Why a call on a blocking socket has to be repeated. A signal interrupted it (`None`), or the
/// socket's timeout ran out: repeating it then would ignore the timeout.
fn retry_reason() -> Option<io::Error> {
    let error = io::Error::last_os_error();
    (error.kind() != io::ErrorKind::Interrupted).then(|| io::ErrorKind::WouldBlock.into())
}

/// Owned TLS client stream wrapping an already-connected `TcpStream`.
pub struct TlsStream {
    ssl: *mut SSL,
    ctx: *mut SSL_CTX,
    // Kept owned so the socket fd remains open for the lifetime of `ssl` and closes once on drop.
    _tcp: TcpStream,
}

// SAFETY: `TlsStream` exclusively owns its `SSL*`, `SSL_CTX*`, and `TcpStream` with no shared
// aliases; transferring ownership across threads is safe.
unsafe impl Send for TlsStream {}

impl TlsStream {
    /// Upgrade a connected TCP stream to TLS 1.2+ as a client.
    pub fn connect(
        tcp: TcpStream,
        hostname: &str,
        verify: VerifyMode,
        ca_file: Option<&Path>,
    ) -> Result<Self, TlsError> {
        let host_c = CString::new(hostname).map_err(|_| TlsError {
            message: "TLS hostname must not contain NUL bytes".to_string(),
        })?;

        // SAFETY: `TLS_client_method()` returns a static immutable method descriptor; `SSL_CTX_new`
        // returns a newly allocated context or NULL on failure.
        let ctx = unsafe {
            let method = TLS_client_method();
            SSL_CTX_new(method)
        };
        if ctx.is_null() {
            return Err(TlsError {
                message: last_openssl_error("SSL_CTX_new failed"),
            });
        }

        // Enforce TLS 1.2 minimum.
        // SAFETY: `ctx` is a valid non-null `SSL_CTX*`.
        let min_ok = unsafe {
            SSL_CTX_ctrl(
                ctx,
                SSL_CTRL_SET_MIN_PROTO_VERSION,
                TLS1_2_VERSION,
                ptr::null_mut(),
            )
        };
        if min_ok == 0 {
            // SAFETY: freeing owned `ctx` on error path.
            unsafe { SSL_CTX_free(ctx) };
            return Err(TlsError {
                message: last_openssl_error("Failed to enforce TLS 1.2 minimum"),
            });
        }

        if verify == VerifyMode::VerifyCa && ca_file.is_none() {
            // Anyone can get a certificate from a public authority. Without the host name, one of
            // those proves nothing. libpq refuses this combination too.
            // SAFETY: freeing owned `ctx` on error path.
            unsafe { SSL_CTX_free(ctx) };
            return Err(TlsError {
                message: "sslmode=verify-ca needs sslrootcert; use verify-full to trust the system's certificate authorities".to_string(),
            });
        }

        if matches!(verify, VerifyMode::VerifyCa | VerifyMode::VerifyFull) {
            if let Some(path) = ca_file {
                let path_str = path.to_str().ok_or_else(|| {
                    // SAFETY: freeing owned `ctx` on error path.
                    unsafe { SSL_CTX_free(ctx) };
                    TlsError {
                        message: "sslrootcert path is not valid UTF-8".to_string(),
                    }
                })?;
                let ca_c = CString::new(path_str).map_err(|_| {
                    // SAFETY: freeing owned `ctx` on error path.
                    unsafe { SSL_CTX_free(ctx) };
                    TlsError {
                        message: "sslrootcert path must not contain NUL bytes".to_string(),
                    }
                })?;
                // SAFETY: `ctx` and `ca_c` are valid non-null pointers.
                let rc = unsafe { SSL_CTX_load_verify_locations(ctx, ca_c.as_ptr(), ptr::null()) };
                if rc != 1 {
                    let msg = last_openssl_error("Failed to load sslrootcert");
                    // SAFETY: freeing owned `ctx` on error path.
                    unsafe { SSL_CTX_free(ctx) };
                    return Err(TlsError { message: msg });
                }
            } else {
                // SAFETY: `ctx` is valid non-null.
                let rc = unsafe { SSL_CTX_set_default_verify_paths(ctx) };
                if rc != 1 {
                    let msg = last_openssl_error("Failed to load default system CA certificates");
                    // SAFETY: freeing owned `ctx` on error path.
                    unsafe { SSL_CTX_free(ctx) };
                    return Err(TlsError { message: msg });
                }
            }
            // SAFETY: `ctx` is valid non-null; NULL callback uses OpenSSL's built-in verifier.
            unsafe { SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, ptr::null()) };
        } else {
            // SAFETY: `ctx` is valid non-null.
            unsafe { SSL_CTX_set_verify(ctx, SSL_VERIFY_NONE, ptr::null()) };
        }

        // SAFETY: `ctx` is valid non-null.
        let ssl = unsafe { SSL_new(ctx) };
        if ssl.is_null() {
            let msg = last_openssl_error("SSL_new failed");
            // SAFETY: freeing owned `ctx` on error path.
            unsafe { SSL_CTX_free(ctx) };
            return Err(TlsError { message: msg });
        }

        // Set SNI hostname when non-empty and not an IP literal.
        if !hostname.is_empty() && hostname.parse::<std::net::IpAddr>().is_err() {
            // SAFETY: `ssl` is valid non-null and `host_c` is a valid NUL-terminated string.
            let _ = unsafe {
                SSL_ctrl(
                    ssl,
                    SSL_CTRL_SET_TLSEXT_HOSTNAME,
                    TLSEXT_NAMETYPE_HOST_NAME,
                    host_c.as_ptr().cast_mut().cast::<c_void>(),
                )
            };
        }

        if verify == VerifyMode::VerifyFull {
            // SAFETY: `ssl` and `host_c` are valid non-null pointers.
            let ok = unsafe { SSL_set1_host(ssl, host_c.as_ptr()) };
            if ok != 1 {
                let msg = last_openssl_error("SSL_set1_host failed");
                // SAFETY: freeing owned `ssl` and `ctx`.
                unsafe {
                    SSL_free(ssl);
                    SSL_CTX_free(ctx);
                }
                return Err(TlsError { message: msg });
            }
        }

        // SAFETY: `ssl` is valid non-null and `tcp` stays alive inside `Self`.
        let fd_ok = unsafe { SSL_set_fd(ssl, tcp.as_raw_fd()) };
        if fd_ok != 1 {
            let msg = last_openssl_error("SSL_set_fd failed");
            // SAFETY: freeing owned `ssl` and `ctx`.
            unsafe {
                SSL_free(ssl);
                SSL_CTX_free(ctx);
            }
            return Err(TlsError { message: msg });
        }

        // SAFETY: `ssl` is configured with a live socket fd.
        let rc = unsafe { SSL_connect(ssl) };
        if rc != 1 {
            let msg = last_openssl_error("TLS handshake failed");
            // SAFETY: freeing owned `ssl` and `ctx`.
            unsafe {
                SSL_free(ssl);
                SSL_CTX_free(ctx);
            }
            return Err(TlsError { message: msg });
        }

        if matches!(verify, VerifyMode::VerifyCa | VerifyMode::VerifyFull) {
            // SAFETY: `ssl` has completed handshake.
            let vr = unsafe { SSL_get_verify_result(ssl) };
            if vr != X509_V_OK {
                // SAFETY: shutting down and freeing owned handles.
                unsafe {
                    SSL_shutdown(ssl);
                    SSL_free(ssl);
                    SSL_CTX_free(ctx);
                }
                return Err(TlsError {
                    message: format!("TLS certificate verification failed (X509_V_ERR={vr})"),
                });
            }
        }

        Ok(Self {
            ssl,
            ctx,
            _tcp: tcp,
        })
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        loop {
            clear_openssl_errors();
            // SAFETY: `self.ssl` is valid and `buf` has at least `len` writable bytes.
            let n = unsafe { SSL_read(self.ssl, buf.as_mut_ptr().cast::<c_void>(), len) };
            if n > 0 {
                return Ok(n as usize);
            }
            // SAFETY: `self.ssl` is valid.
            let err = unsafe { SSL_get_error(self.ssl, n) };
            match err {
                SSL_ERROR_ZERO_RETURN => return Ok(0),
                SSL_ERROR_WANT_READ | SSL_ERROR_WANT_WRITE => match retry_reason() {
                    None => continue,
                    Some(timeout) => return Err(timeout),
                },
                SSL_ERROR_SYSCALL => {
                    let os_err = io::Error::last_os_error();
                    if os_err.raw_os_error().unwrap_or(0) == 0 {
                        return Ok(0);
                    }
                    return Err(os_err);
                }
                _ => {
                    return Err(io::Error::other(last_openssl_error("SSL_read failed")));
                }
            }
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        loop {
            clear_openssl_errors();
            // SAFETY: `self.ssl` is valid and `buf` has at least `len` readable bytes.
            let n = unsafe { SSL_write(self.ssl, buf.as_ptr().cast::<c_void>(), len) };
            if n > 0 {
                return Ok(n as usize);
            }
            // SAFETY: `self.ssl` is valid.
            let err = unsafe { SSL_get_error(self.ssl, n) };
            match err {
                SSL_ERROR_WANT_READ | SSL_ERROR_WANT_WRITE => match retry_reason() {
                    None => continue,
                    Some(timeout) => return Err(timeout),
                },
                SSL_ERROR_SYSCALL => return Err(io::Error::last_os_error()),
                _ => {
                    return Err(io::Error::other(last_openssl_error("SSL_write failed")));
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for TlsStream {
    fn drop(&mut self) {
        // SAFETY: `self.ssl` and `self.ctx` are owned exclusively and freed once before `_tcp`
        // closes the underlying socket descriptor.
        unsafe {
            SSL_shutdown(self.ssl);
            SSL_free(self.ssl);
            SSL_CTX_free(self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn rejects_nul_in_hostname() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let tcp = TcpStream::connect(addr).unwrap();
        let err = TlsStream::connect(tcp, "bad\0host", VerifyMode::None, None)
            .err()
            .expect("must reject NUL");
        assert!(err.message.contains("NUL"));
    }

    #[test]
    fn handshake_fails_cleanly_against_plaintext_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.write_all(b"NOT TLS\r\n");
            }
        });
        let tcp = TcpStream::connect(addr).unwrap();
        let res = TlsStream::connect(tcp, "localhost", VerifyMode::None, None);
        assert!(res.is_err(), "plaintext peer must fail TLS handshake");
        let _ = server.join();
    }
}
