//! Audited minimal FFI boundary to system `libz` (`-lz`).
//!
//! Provides gzip (`gzencode`/`gzdecode`), zlib (`gzcompress`/`gzuncompress`), and
//! raw deflate (`gzdeflate`/`gzinflate`) with bounded decompression protection.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::ptr;

const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_FINISH: c_int = 4;
const Z_DEFLATED: c_int = 8;
const Z_DEFAULT_STRATEGY: c_int = 0;
const MAX_DECOMPRESS_BYTES: usize = 64 * 1024 * 1024;
const ZLIB_VERSION: &[u8] = b"1.3.1\0";

#[repr(C)]
struct z_stream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    zalloc: *mut c_void,
    zfree: *mut c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

impl Default for z_stream {
    fn default() -> Self {
        Self {
            next_in: ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: ptr::null(),
            state: ptr::null_mut(),
            zalloc: ptr::null_mut(),
            zfree: ptr::null_mut(),
            opaque: ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
    }
}

#[link(name = "z")]
unsafe extern "C" {
    fn deflateInit2_(
        strm: *mut z_stream,
        level: c_int,
        method: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn deflate(strm: *mut z_stream, flush: c_int) -> c_int;
    fn deflateEnd(strm: *mut z_stream) -> c_int;
    fn inflateInit2_(
        strm: *mut z_stream,
        window_bits: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn inflate(strm: *mut z_stream, flush: c_int) -> c_int;
    fn inflateEnd(strm: *mut z_stream) -> c_int;
}

#[derive(Debug, Clone, Copy)]
pub enum ZlibFormat {
    Gzip,
    Zlib,
    RawDeflate,
}

fn input_len(data: &[u8]) -> Result<c_uint, String> {
    c_uint::try_from(data.len()).map_err(|_| "Input is larger than 4 GiB".to_string())
}

pub fn compress(data: &[u8], format: ZlibFormat, level: i32) -> Result<Vec<u8>, String> {
    let window_bits = match format {
        ZlibFormat::Gzip => 15 + 16,
        ZlibFormat::Zlib => 15,
        ZlibFormat::RawDeflate => -15,
    };
    let lvl = if level < 0 { -1 } else { level.clamp(0, 9) };
    let avail_in = input_len(data)?;
    let mut strm = z_stream::default();
    // SAFETY: `strm` is a zeroed stream, for which zlib uses its own allocator, and stays in place
    // until the matching `End` call: zlib keeps a pointer to it. The version is NUL-terminated,
    // and zlib checks the size of the structure.
    let rc = unsafe {
        deflateInit2_(
            &mut strm,
            lvl,
            Z_DEFLATED,
            window_bits,
            8,
            Z_DEFAULT_STRATEGY,
            ZLIB_VERSION.as_ptr().cast::<c_char>(),
            std::mem::size_of::<z_stream>() as c_int,
        )
    };
    if rc != Z_OK {
        return Err(format!("deflateInit2 failed with code {rc}"));
    }

    strm.next_in = data.as_ptr();
    strm.avail_in = avail_in;
    let mut out = Vec::with_capacity(data.len().max(64));
    let mut chunk = [0u8; 8192];

    loop {
        strm.next_out = chunk.as_mut_ptr();
        strm.avail_out = chunk.len() as c_uint;
        // SAFETY: `next_in` and `next_out` are valid for `avail_in` and `avail_out` bytes; zlib
        // moves them together. `data` and `chunk` outlive the call.
        let ret = unsafe { deflate(&mut strm, Z_FINISH) };
        let produced = chunk.len() - strm.avail_out as usize;
        out.extend_from_slice(&chunk[..produced]);
        if ret == Z_STREAM_END {
            break;
        }
        if ret != Z_OK {
            // SAFETY: initialized above, ended once, not used afterwards.
            unsafe { deflateEnd(&mut strm) };
            return Err(format!("deflate failed with code {ret}"));
        }
    }
    // SAFETY: initialized above, ended once, not used afterwards.
    unsafe { deflateEnd(&mut strm) };
    Ok(out)
}

pub fn decompress(data: &[u8], format: ZlibFormat) -> Result<Vec<u8>, String> {
    let window_bits = match format {
        ZlibFormat::Gzip => 15 + 32,
        ZlibFormat::Zlib => 15 + 32,
        ZlibFormat::RawDeflate => -15,
    };
    let avail_in = input_len(data)?;
    let mut strm = z_stream::default();
    // SAFETY: `strm` is a zeroed stream, for which zlib uses its own allocator, and stays in place
    // until the matching `End` call: zlib keeps a pointer to it. The version is NUL-terminated,
    // and zlib checks the size of the structure.
    let rc = unsafe {
        inflateInit2_(
            &mut strm,
            window_bits,
            ZLIB_VERSION.as_ptr().cast::<c_char>(),
            std::mem::size_of::<z_stream>() as c_int,
        )
    };
    if rc != Z_OK {
        return Err(format!("inflateInit2 failed with code {rc}"));
    }

    strm.next_in = data.as_ptr();
    strm.avail_in = avail_in;
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];

    loop {
        strm.next_out = chunk.as_mut_ptr();
        strm.avail_out = chunk.len() as c_uint;
        // SAFETY: `next_in` and `next_out` are valid for `avail_in` and `avail_out` bytes; zlib
        // moves them together. `data` and `chunk` outlive the call.
        let ret = unsafe { inflate(&mut strm, 0) };
        let produced = chunk.len() - strm.avail_out as usize;
        if out.len() + produced > MAX_DECOMPRESS_BYTES {
            // SAFETY: initialized above, ended once, not used afterwards.
            unsafe { inflateEnd(&mut strm) };
            return Err("Decompressed output exceeds safety limit".to_string());
        }
        out.extend_from_slice(&chunk[..produced]);
        if ret == Z_STREAM_END {
            break;
        }
        if ret != Z_OK {
            // SAFETY: initialized above, ended once, not used afterwards.
            unsafe { inflateEnd(&mut strm) };
            return Err(format!("inflate failed with code {ret}"));
        }
    }
    // SAFETY: initialized above, ended once, not used afterwards.
    unsafe { inflateEnd(&mut strm) };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_gzip_zlib_and_deflate() {
        let msg = b"PHPX safe-Rust runtime with audited zlib FFI boundary!".repeat(20);
        for fmt in [ZlibFormat::Gzip, ZlibFormat::Zlib, ZlibFormat::RawDeflate] {
            let enc = compress(&msg, fmt, 6).expect("compress");
            assert!(enc.len() < msg.len());
            let dec = decompress(&enc, fmt).expect("decompress");
            assert_eq!(dec, msg);
        }
    }
}
