//! HTTP load generator for the benchmarks. Every response is checked against the expected body;
//! nothing that fails counts as throughput.
//!
//! usage: loadgen <host:port> <path> <connections> <seconds> <expected body file>
//!                [<arrivals per second>]
//!
//! Without a rate, each connection sends its next request when it has the previous response
//! (closed loop). With one, requests are due at fixed times whatever the server does, and latency
//! counts from the time a request was due (open loop). Prints one JSON object.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Client {
    addr: String,
    conn: Option<BufReader<TcpStream>>,
}

impl Client {
    /// Status and body.
    fn get(&mut self, request: &[u8]) -> std::io::Result<(u16, Vec<u8>)> {
        if self.conn.is_none() {
            let s = TcpStream::connect(&self.addr)?;
            s.set_nodelay(true)?;
            s.set_read_timeout(Some(Duration::from_secs(30)))?;
            self.conn = Some(BufReader::new(s));
        }
        let result = self.exchange(request);
        if !matches!(result, Ok((_, _, true))) {
            self.conn = None;
        }
        result.map(|(status, body, _)| (status, body))
    }

    fn exchange(&mut self, request: &[u8]) -> std::io::Result<(u16, Vec<u8>, bool)> {
        let conn = self.conn.as_mut().expect("connected");
        conn.get_mut().write_all(request)?;
        let bad = || std::io::Error::other("bad response");
        let (mut status, mut length, mut chunked, mut keep) = (0, None, false, true);
        let mut line = String::new();
        loop {
            line.clear();
            if conn.read_line(&mut line)? == 0 {
                return Err(bad());
            }
            let l = line.trim_end();
            if l.is_empty() {
                break;
            }
            if status == 0 {
                status = l
                    .split(' ')
                    .nth(1)
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(bad)?;
                continue;
            }
            let (k, v) = l.split_once(':').ok_or_else(bad)?;
            match (k.to_ascii_lowercase().as_str(), v.trim()) {
                ("content-length", v) => length = v.parse::<usize>().ok(),
                ("transfer-encoding", "chunked") => chunked = true,
                ("connection", "close") => keep = false,
                _ => {}
            }
        }
        let mut body = Vec::new();
        if chunked {
            loop {
                line.clear();
                conn.read_line(&mut line)?;
                let n = usize::from_str_radix(line.trim_end(), 16).map_err(|_| bad())?;
                let at = body.len();
                body.resize(at + n + 2, 0);
                conn.read_exact(&mut body[at..])?;
                body.truncate(at + n);
                if n == 0 {
                    break;
                }
            }
        } else if let Some(n) = length {
            body.resize(n, 0);
            conn.read_exact(&mut body)?;
        } else {
            conn.read_to_end(&mut body)?;
            keep = false;
        }
        Ok((status, body, keep))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [addr, path, connections, seconds, expected, rate @ ..] = args.as_slice() else {
        eprintln!("usage: loadgen <host:port> <path> <connections> <seconds> <body file> [rate]");
        std::process::exit(2);
    };
    let connections: u64 = connections.parse().expect("connections");
    let run = Duration::from_secs_f64(seconds.parse().expect("seconds"));
    let expected = std::fs::read(expected).expect("expected body");
    let rate: Option<f64> = rate.first().map(|r| r.parse().expect("rate"));
    let request = format!("GET {path} HTTP/1.1\r\nHost: bench\r\n\r\n").into_bytes();
    let next = AtomicU64::new(0);
    let start = Instant::now();
    let results: Vec<(Vec<u64>, u64, u64)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..connections)
            .map(|_| {
                scope.spawn(|| {
                    let addr = addr.clone();
                    let mut client = Client { addr, conn: None };
                    let (mut ok, mut wrong, mut failed) = (Vec::new(), 0, 0);
                    loop {
                        let mut due = Instant::now();
                        if let Some(rate) = rate {
                            let n = next.fetch_add(1, Ordering::Relaxed);
                            due = start + Duration::from_secs_f64(n as f64 / rate);
                            std::thread::sleep(due.saturating_duration_since(Instant::now()));
                        }
                        if due.duration_since(start) >= run || start.elapsed() >= run * 2 {
                            return (ok, wrong, failed);
                        }
                        match client.get(&request) {
                            Ok((200, body)) if body == expected => {
                                ok.push(due.elapsed().as_nanos() as u64 / 1000);
                            }
                            Ok(_) => wrong += 1,
                            Err(_) => failed += 1,
                        }
                    }
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("client"))
            .collect()
    });
    let elapsed = start.elapsed().as_secs_f64();
    let wrong: u64 = results.iter().map(|r| r.1).sum();
    let failed: u64 = results.iter().map(|r| r.2).sum();
    let mut times: Vec<u64> = results.into_iter().flat_map(|r| r.0).collect();
    times.sort_unstable();
    let at = |q: f64| {
        let i = (times.len() as f64 * q) as usize;
        times
            .get(i.min(times.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0)
    };
    println!(
        "{{\"ok\":{},\"wrong\":{wrong},\"failed\":{failed},\"seconds\":{elapsed:.3},\"rps\":{:.1},\
         \"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"max_us\":{}}}",
        times.len(),
        times.len() as f64 / elapsed,
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
    );
}
