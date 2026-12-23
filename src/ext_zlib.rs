//! `ext-zlib` functions on strings, over the audited `cuaphp-zlib` boundary.

use cuaphp_zlib::{InflateError, ZlibFormat, compress, decompress};

use crate::native::{Call, NativeDecl, NativeResult};
use crate::value::Value;
use crate::vm::Vm;

const RAW: i64 = -15;
const DEFLATE: i64 = 15;
const GZIP: i64 = 31;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "gzcompress(string $data, int $level = -1, int $encoding = ZLIB_ENCODING_DEFLATE)",
        |vm, c| encode(vm, c, 1, 2, DEFLATE),
    ),
    (
        "gzdeflate(string $data, int $level = -1, int $encoding = ZLIB_ENCODING_RAW)",
        |vm, c| encode(vm, c, 1, 2, RAW),
    ),
    (
        "gzencode(string $data, int $level = -1, int $encoding = ZLIB_ENCODING_GZIP)",
        |vm, c| encode(vm, c, 1, 2, GZIP),
    ),
    (
        "zlib_encode(string $data, int $encoding, int $level = -1)",
        |vm, c| encode(vm, c, 2, 1, DEFLATE),
    ),
    (
        "gzuncompress(string $data, int $max_length = 0)",
        |vm, c| decode(vm, c, ZlibFormat::Zlib),
    ),
    ("gzinflate(string $data, int $max_length = 0)", |vm, c| {
        decode(vm, c, ZlibFormat::RawDeflate)
    }),
    ("gzdecode(string $data, int $max_length = 0)", |vm, c| {
        decode(vm, c, ZlibFormat::Gzip)
    }),
    ("zlib_decode(string $data, int $max_length = 0)", |vm, c| {
        let format = match c.bytes(0) {
            [0x1f, 0x8b, ..] => ZlibFormat::Gzip,
            [a, b, ..] if a & 15 == 8 && (u32::from(*a) << 8 | u32::from(*b)) % 31 == 0 => {
                ZlibFormat::Zlib
            }
            _ => ZlibFormat::RawDeflate,
        };
        decode(vm, c, format)
    }),
];

fn encode(vm: &mut Vm, c: &mut Call, level: usize, encoding: usize, usual: i64) -> NativeResult {
    let n = c.int(level, -1);
    if !(-1..=9).contains(&n) {
        return Err(c.value_error(vm, level, "level", "must be between -1 and 9"));
    }
    let format = match c.int(encoding, usual) {
        RAW => ZlibFormat::RawDeflate,
        DEFLATE => ZlibFormat::Zlib,
        GZIP => ZlibFormat::Gzip,
        _ => {
            let what =
                "must be one of ZLIB_ENCODING_RAW, ZLIB_ENCODING_GZIP, or ZLIB_ENCODING_DEFLATE";
            return Err(c.value_error(vm, encoding, "encoding", what));
        }
    };
    let len = c.bytes(0).len();
    vm.reserve_memory(c.frames, len + len / 1000 + 1024)?;
    match compress(c.bytes(0), format, n as i32) {
        Ok(out) => Ok(Value::Bytes(out)),
        Err(msg) => {
            c.warn(vm, msg);
            Ok(Value::Bool(false))
        }
    }
}

fn decode(vm: &mut Vm, c: &mut Call, format: ZlibFormat) -> NativeResult {
    let Ok(max) = usize::try_from(c.int(1, 0)) else {
        let what = "must be greater than or equal to 0";
        return Err(c.value_error(vm, 1, "max_length", what));
    };
    let mut out_of_memory = false;
    let mut checked = 0;
    let result = decompress(c.bytes(0), format, &mut |len| {
        if max > 0 && len > max {
            return false;
        }
        // The output doubles its space when it is full.
        if len > checked {
            checked = len * 2;
            out_of_memory = vm.meter.would_exceed_memory(checked);
        }
        !out_of_memory
    });
    if out_of_memory {
        return Err(crate::native::Fail::Abort(vm.limit_error(
            c.frames,
            crate::budget::LimitKind::Memory,
            checked.max(4096),
        )));
    }
    match result {
        Ok(out) => Ok(Value::Bytes(out)),
        Err(InflateError::Data) => {
            c.warn(vm, "data error");
            Ok(Value::Bool(false))
        }
        Err(InflateError::Refused) => {
            c.warn(vm, "insufficient memory");
            Ok(Value::Bool(false))
        }
    }
}
