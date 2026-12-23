//! Framed messages between the supervisor and a worker over a Unix socket pair.
//!
//! A frame is a tag byte, a little-endian `u32` payload length, and the payload. Both ends are
//! the same executable, but the supervisor still bounds and validates everything a worker sends:
//! a worker that misbehaves must not take the service down with it.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::budget::LimitKind;
use crate::capability::Capabilities;
use crate::codecache::CodeCacheMode;
use crate::http::{Completion, Request, RequestEnv};
use crate::ini::IniSettings;
use crate::vm::startup::StartupConfig;

/// Payload beyond which output is split over several frames.
pub(crate) const MAX_CHUNK: usize = 64 * 1024;

pub(crate) const TAG_CONFIG: u8 = b'C';
pub(crate) const TAG_READY: u8 = b'Y';
pub(crate) const TAG_REQUEST: u8 = b'R';
/// The client of the request with this sequence number is gone.
pub(crate) const TAG_ABORT: u8 = b'A';
pub(crate) const TAG_HEAD: u8 = b'H';
pub(crate) const TAG_BODY: u8 = b'B';
pub(crate) const TAG_LOG: u8 = b'L';
pub(crate) const TAG_END: u8 = b'E';
/// Coalesced head + buffered body + end in a single frame for complete responses <= `MAX_CHUNK`.
pub(crate) const TAG_FULL: u8 = b'F';

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("invalid frame: {what}"))
}

pub(crate) fn write_frame(w: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| invalid("too large"))?;
    // The usual frame goes out in one write. A large one is not worth another copy.
    let (first, rest) = payload.split_at(payload.len().min(MAX_CHUNK));
    let mut frame = Vec::with_capacity(5 + first.len());
    frame.push(tag);
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(first);
    w.write_all(&frame)?;
    w.write_all(rest)
}

/// Read one frame of at most `max` payload bytes. `None` at a clean end of stream.
pub(crate) fn read_frame(r: &mut impl Read, max: usize) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > max {
        return Err(invalid("too large"));
    }
    let mut payload = Vec::new();
    r.take(len as u64).read_to_end(&mut payload)?;
    if payload.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some((head[0], payload)))
}

/// Payload builder.
#[derive(Default)]
struct Encoder(Vec<u8>);

impl Encoder {
    fn u64(&mut self, n: u64) -> &mut Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
        self
    }

    fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }

    fn path(&mut self, p: &Path) -> &mut Self {
        use std::os::unix::ffi::OsStrExt;
        self.bytes(p.as_os_str().as_bytes())
    }

    fn pairs<'a>(&mut self, items: impl ExactSizeIterator<Item = (&'a str, &'a str)>) -> &mut Self {
        self.u64(items.len() as u64);
        for (k, v) in items {
            self.str(k).str(v);
        }
        self
    }
}

struct Decoder<'a>(&'a [u8]);

impl<'a> Decoder<'a> {
    fn u64(&mut self) -> io::Result<u64> {
        let (n, rest) = self
            .0
            .split_first_chunk::<8>()
            .ok_or_else(|| invalid("truncated"))?;
        self.0 = rest;
        Ok(u64::from_le_bytes(*n))
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = usize::try_from(self.u64()?).map_err(|_| invalid("length"))?;
        let (b, rest) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| invalid("truncated"))?;
        self.0 = rest;
        Ok(b)
    }

    fn string(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| invalid("text"))
    }

    fn path(&mut self) -> io::Result<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        Ok(Path::new(std::ffi::OsStr::from_bytes(self.bytes()?)).to_path_buf())
    }

    fn list<T>(&mut self, item: impl Fn(&mut Self) -> io::Result<T>) -> io::Result<Vec<T>> {
        // Not preallocated: the count comes from the peer.
        let n = self.u64()?;
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(item(self)?);
        }
        Ok(out)
    }

    fn pairs(&mut self) -> io::Result<Vec<(String, String)>> {
        self.list(|d| Ok((d.string()?, d.string()?)))
    }
}

/// What a worker needs to know before its first request.
#[derive(Debug, Clone, Default)]
pub(crate) struct WorkerConfig {
    pub(crate) env: RequestEnv,
    pub(crate) max_body: usize,
    /// Process address space ceiling.
    pub(crate) memory: usize,
    pub(crate) code_cache: CodeCacheMode,
    pub(crate) startup: StartupConfig,
}

pub(crate) fn encode_config(cfg: &WorkerConfig) -> Vec<u8> {
    let mut e = Encoder::default();
    let env = &cfg.env;
    e.str(&env.host).u64(u64::from(env.port));
    e.path(&env.doc_root);
    e.path(env.router.as_deref().unwrap_or(Path::new("")));
    e.path(&env.session_dir);
    e.pairs(env.ini.configured().collect::<Vec<_>>().into_iter());
    let caps = env.caps.export();
    e.u64(u64::from(caps.is_some()));
    if let Some((read, write, net, vars)) = caps {
        for paths in [read, write] {
            e.u64(paths.len() as u64);
            for p in paths {
                e.path(p);
            }
        }
        for words in [net, vars] {
            e.u64(words.len() as u64);
            for w in words {
                e.str(w);
            }
        }
    }
    let wall = env.wall_time.map_or(0, |d| d.as_micros() as u64);
    e.u64(wall).u64(cfg.max_body as u64).u64(cfg.memory as u64);
    let none = Path::new("");
    match &cfg.code_cache {
        CodeCacheMode::Off => e.u64(0),
        CodeCacheMode::Memory => e.u64(1),
        CodeCacheMode::Disk(dir) => e.u64(2).path(dir),
    };
    e.path(cfg.startup.preload.as_deref().unwrap_or(none));
    e.path(cfg.startup.bootstrap.as_deref().unwrap_or(none));
    e.u64(u64::from(cfg.startup.snapshot));
    e.0
}

pub(crate) fn decode_config(payload: &[u8]) -> io::Result<WorkerConfig> {
    let mut d = Decoder(payload);
    let host = d.string()?;
    let port = u16::try_from(d.u64()?).map_err(|_| invalid("port"))?;
    let doc_root = d.path()?;
    let router = Some(d.path()?).filter(|p| !p.as_os_str().is_empty());
    let session_dir = d.path()?;
    let mut ini = IniSettings::default();
    for (k, v) in d.pairs()? {
        ini.configure(&k, &v);
    }
    let caps = if d.u64()? == 1 {
        Capabilities::import(
            d.list(Decoder::path)?,
            d.list(Decoder::path)?,
            d.list(Decoder::string)?,
            d.list(Decoder::string)?,
        )
    } else {
        Capabilities::classic()
    };
    let wall = d.u64()?;
    Ok(WorkerConfig {
        env: RequestEnv {
            host,
            port,
            doc_root,
            router,
            session_dir,
            ini,
            caps: Arc::new(caps),
            wall_time: (wall > 0).then(|| Duration::from_micros(wall)),
            ..RequestEnv::default()
        },
        max_body: d.u64()? as usize,
        memory: d.u64()? as usize,
        code_cache: match d.u64()? {
            0 => CodeCacheMode::Off,
            1 => CodeCacheMode::Memory,
            2 => CodeCacheMode::Disk(d.path()?),
            _ => return Err(invalid("code cache")),
        },
        startup: StartupConfig {
            preload: Some(d.path()?).filter(|p| !p.as_os_str().is_empty()),
            bootstrap: Some(d.path()?).filter(|p| !p.as_os_str().is_empty()),
            snapshot: d.u64()? != 0,
        },
    })
}

pub(crate) fn encode_request(seq: u64, r: &Request) -> Vec<u8> {
    let mut e = Encoder::default();
    e.u64(seq);
    for s in [
        &r.method,
        &r.uri,
        &r.path,
        &r.query,
        &r.protocol,
        &r.remote_addr,
    ] {
        e.str(s);
    }
    e.pairs(
        r.headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>()
            .into_iter(),
    );
    e.0.reserve_exact(8 + r.body.len());
    e.bytes(&r.body);
    e.0
}

pub(crate) fn decode_request(payload: &[u8]) -> io::Result<(u64, Request)> {
    let mut d = Decoder(payload);
    let seq = d.u64()?;
    Ok((
        seq,
        Request {
            method: d.string()?,
            uri: d.string()?,
            path: d.string()?,
            query: d.string()?,
            protocol: d.string()?,
            remote_addr: d.string()?,
            headers: d.pairs()?.into_iter().collect(),
            body: d.bytes()?.to_vec(),
        },
    ))
}

/// Status, headers, and body length when it is already known.
pub(crate) struct Head {
    pub(crate) status: u16,
    pub(crate) length: Option<usize>,
    pub(crate) headers: Vec<(String, String)>,
}

pub(crate) fn encode_head(
    status: u16,
    length: Option<usize>,
    headers: &[(String, String)],
) -> Vec<u8> {
    let mut e = Encoder::default();
    e.u64(u64::from(status));
    e.u64(length.map_or(u64::MAX, |n| n as u64));
    e.pairs(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    e.0
}

pub(crate) fn decode_head(payload: &[u8]) -> io::Result<Head> {
    let mut d = Decoder(payload);
    let status = u16::try_from(d.u64()?)
        .ok()
        .filter(|s| (100..=999).contains(s))
        .ok_or_else(|| invalid("status"))?;
    let length = Some(d.u64()?)
        .filter(|n| *n != u64::MAX)
        .map(|n| n as usize);
    let headers = d.pairs()?;
    let unsafe_byte = |b: u8| matches!(b, b'\r' | b'\n' | 0);
    if headers
        .iter()
        .any(|(k, v)| k.bytes().chain(v.bytes()).any(unsafe_byte))
    {
        return Err(invalid("header"));
    }
    Ok(Head {
        status,
        length,
        headers,
    })
}

/// End of a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) completion: Completion,
    /// Why the worker must not serve another request.
    pub(crate) retire: Option<String>,
}

pub(crate) fn encode_end(end: &End) -> Vec<u8> {
    let mut e = Encoder::default();
    let limit = match end.completion.limit {
        None => 0,
        Some(LimitKind::Steps) => 1,
        Some(LimitKind::Memory) => 2,
        Some(LimitKind::CpuTime) => 3,
        Some(LimitKind::WallTime) => 4,
    };
    e.u64(limit)
        .u64(u64::from(end.completion.internal_error))
        .u64(end.completion.peak_memory as u64)
        .str(end.retire.as_deref().unwrap_or(""));
    e.0
}

pub(crate) fn decode_end(payload: &[u8]) -> io::Result<End> {
    let mut d = Decoder(payload);
    let limit = match d.u64()? {
        0 => None,
        1 => Some(LimitKind::Steps),
        2 => Some(LimitKind::Memory),
        3 => Some(LimitKind::CpuTime),
        4 => Some(LimitKind::WallTime),
        _ => return Err(invalid("limit")),
    };
    Ok(End {
        completion: Completion {
            limit,
            internal_error: d.u64()? != 0,
            peak_memory: d.u64()? as usize,
        },
        retire: Some(d.string()?).filter(|s| !s.is_empty()),
    })
}

/// Complete buffered response (head, body, and end metadata) sent in a single IPC frame.
pub(crate) struct FullResponse {
    pub(crate) head: Head,
    pub(crate) body: Vec<u8>,
    pub(crate) end: End,
}

pub(crate) fn encode_full(
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    end: &End,
) -> Vec<u8> {
    let mut e = Encoder::default();
    e.0.reserve(64 + body.len());
    e.u64(u64::from(status));
    e.pairs(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    e.bytes(body);
    let limit = match end.completion.limit {
        None => 0,
        Some(LimitKind::Steps) => 1,
        Some(LimitKind::Memory) => 2,
        Some(LimitKind::CpuTime) => 3,
        Some(LimitKind::WallTime) => 4,
    };
    e.u64(limit)
        .u64(u64::from(end.completion.internal_error))
        .u64(end.completion.peak_memory as u64)
        .str(end.retire.as_deref().unwrap_or(""));
    e.0
}

pub(crate) fn decode_full(payload: &[u8]) -> io::Result<FullResponse> {
    let mut d = Decoder(payload);
    let status = u16::try_from(d.u64()?)
        .ok()
        .filter(|s| (100..=999).contains(s))
        .ok_or_else(|| invalid("status"))?;
    let headers = d.pairs()?;
    let unsafe_byte = |b: u8| matches!(b, b'\r' | b'\n' | 0);
    if headers
        .iter()
        .any(|(k, v)| k.bytes().chain(v.bytes()).any(unsafe_byte))
    {
        return Err(invalid("header"));
    }
    let body = d.bytes()?.to_vec();
    let limit = match d.u64()? {
        0 => None,
        1 => Some(LimitKind::Steps),
        2 => Some(LimitKind::Memory),
        3 => Some(LimitKind::CpuTime),
        4 => Some(LimitKind::WallTime),
        _ => return Err(invalid("limit")),
    };
    let end = End {
        completion: Completion {
            limit,
            internal_error: d.u64()? != 0,
            peak_memory: d.u64()? as usize,
        },
        retire: Some(d.string()?).filter(|s| !s.is_empty()),
    };
    Ok(FullResponse {
        head: Head {
            status,
            length: Some(body.len()),
            headers,
        },
        body,
        end,
    })
}

pub(crate) fn encode_seq(seq: u64) -> Vec<u8> {
    seq.to_le_bytes().to_vec()
}

pub(crate) fn decode_seq(payload: &[u8]) -> io::Result<u64> {
    Decoder(payload).u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_reject_damage() {
        let req = Request {
            method: "POST".into(),
            uri: "/a?b=1".into(),
            path: "/a".into(),
            query: "b=1".into(),
            protocol: "HTTP/1.1".into(),
            remote_addr: "127.0.0.1".into(),
            headers: [("x".to_string(), "y".to_string())].into(),
            body: vec![0, 255, 10],
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, TAG_REQUEST, &encode_request(7, &req)).unwrap();
        let (tag, payload) = read_frame(&mut wire.as_slice(), 1 << 20).unwrap().unwrap();
        assert_eq!(tag, TAG_REQUEST);
        assert_eq!(decode_request(&payload).unwrap(), (7, req));
        assert!(read_frame(&mut wire.as_slice(), 10).is_err());
        for cut in 1..wire.len() {
            assert!(read_frame(&mut &wire[..cut], 1 << 20).is_err());
        }
        for cut in 0..payload.len() {
            assert!(decode_request(&payload[..cut]).is_err());
        }
        assert!(read_frame(&mut &b""[..], 10).unwrap().is_none());
        // A huge count without data must fail instead of allocating.
        assert!(decode_head(&[200, 0, 0, 0, 0, 0, 0, 0].repeat(3)).is_err());
        let split = vec![("A".to_string(), "x\r\nB: y".to_string())];
        assert!(decode_head(&encode_head(200, None, &split)).is_err());
        let end = End {
            completion: Completion {
                limit: Some(LimitKind::Memory),
                internal_error: false,
                peak_memory: 4096,
            },
            retire: Some("memory limit".to_string()),
        };
        let full = encode_full(
            200,
            &[("Content-Type".to_string(), "text/plain".to_string())],
            b"hello",
            &end,
        );
        let decoded = decode_full(&full).unwrap();
        assert_eq!(decoded.head.status, 200);
        assert_eq!(decoded.head.length, Some(5));
        assert_eq!(decoded.body, b"hello");
        assert_eq!(decoded.end, end);
        assert!(decode_full(&encode_full(200, &split, b"ok", &end)).is_err());
    }
}
