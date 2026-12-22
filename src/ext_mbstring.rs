//! `ext-mbstring` for the Unicode encodings, ASCII, and the common Latin code pages.
//!
//! Strings are decoded to code points, worked on, and encoded again. Other encodings are refused
//! as unknown rather than treated as UTF-8.

use crate::heap::ArrayId;
use crate::heap::{ArrayKey, PhpArray};
use crate::native::{
    Call, Fail, MAX_NESTING, NativeDecl, NativeResult, TOO_NESTED, array_value, string,
};
use crate::value::Value;
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("mb_language(?string $language = null)", |vm, c| {
        if !c.given(0) {
            return Ok(string("neutral"));
        }
        match c.bytes(0).to_ascii_lowercase().as_slice() {
            b"neutral" | b"uni" | b"universal" => Ok(Value::Bool(true)),
            _ => {
                let what = format!("must be a valid language, \"{}\" given", c.text(0));
                Err(c.value_error(vm, 0, "language", &what))
            }
        }
    }),
    ("mb_internal_encoding(?string $encoding = null)", |vm, c| {
        if !c.given(0) {
            return Ok(string(vm.mb.encoding.name()));
        }
        vm.mb.encoding = encoding(vm, c, 0, "encoding")?;
        Ok(Value::Bool(true))
    }),
    (
        "mb_substitute_character(string|int|null $substitute_character = null)",
        substitute_character,
    ),
    (
        "mb_detect_order(array|string|null $encoding = null)",
        |vm, c| {
            if c.given(0) {
                vm.mb.order = encoding_list(vm, c, 0, "encoding")?;
                return Ok(Value::Bool(true));
            }
            let mut out = PhpArray::new();
            for e in &vm.mb.order {
                out.push(string(e.name()));
            }
            Ok(array_value(vm, out))
        },
    ),
    ("mb_list_encodings()", |vm, _| {
        let mut out = PhpArray::new();
        for (_, name, _) in ENCODINGS {
            out.push(string(*name));
        }
        Ok(array_value(vm, out))
    }),
    ("mb_encoding_aliases(string $encoding)", |vm, c| {
        let e = encoding(vm, c, 0, "encoding")?;
        let mut out = PhpArray::new();
        for (known, _, aliases) in ENCODINGS {
            if *known == e {
                for alias in *aliases {
                    out.push(string(*alias));
                }
            }
        }
        Ok(array_value(vm, out))
    }),
    (
        "mb_strlen(string $string, ?string $encoding = null)",
        |vm, c| {
            let s = decoded(vm, c, 0, 1)?;
            Ok(Value::Int(s.len() as i64))
        },
    ),
    (
        "mb_substr(string $string, int $start, ?int $length = null, ?string $encoding = null)",
        |vm, c| {
            let e = encoding(vm, c, 3, "encoding")?;
            let s = decoded(vm, c, 0, 3)?;
            let (start, end) = range(s.len(), c.int(1, 0), c.given(2).then(|| c.int(2, 0)));
            Ok(encoded(vm, e, &s[start..end]))
        },
    ),
    (
        "mb_strcut(string $string, int $start, ?int $length = null, ?string $encoding = null)",
        strcut,
    ),
    (
        "mb_str_split(string $string, int $length = 1, ?string $encoding = null)",
        str_split,
    ),
    (
        "mb_strpos(string $haystack, string $needle, int $offset = 0, ?string $encoding = null)",
        |vm, c| position(vm, c, false, false),
    ),
    (
        "mb_strrpos(string $haystack, string $needle, int $offset = 0, ?string $encoding = null)",
        |vm, c| position(vm, c, true, false),
    ),
    (
        "mb_stripos(string $haystack, string $needle, int $offset = 0, ?string $encoding = null)",
        |vm, c| position(vm, c, false, true),
    ),
    (
        "mb_strripos(string $haystack, string $needle, int $offset = 0, ?string $encoding = null)",
        |vm, c| position(vm, c, true, true),
    ),
    (
        "mb_strstr(string $haystack, string $needle, bool $before_needle = false, ?string $encoding = null)",
        |vm, c| part(vm, c, false, false),
    ),
    (
        "mb_strrchr(string $haystack, string $needle, bool $before_needle = false, ?string $encoding = null)",
        |vm, c| part(vm, c, true, false),
    ),
    (
        "mb_stristr(string $haystack, string $needle, bool $before_needle = false, ?string $encoding = null)",
        |vm, c| part(vm, c, false, true),
    ),
    (
        "mb_strrichr(string $haystack, string $needle, bool $before_needle = false, ?string $encoding = null)",
        |vm, c| part(vm, c, true, true),
    ),
    (
        "mb_substr_count(string $haystack, string $needle, ?string $encoding = null)",
        |vm, c| {
            let (hay, needle) = (decoded(vm, c, 0, 2)?, decoded(vm, c, 1, 2)?);
            if needle.is_empty() {
                return Err(c.value_error(vm, 1, "needle", "must not be empty"));
            }
            let (mut count, mut at) = (0, 0);
            while let Some(i) = find(&hay[at..], &needle) {
                count += 1;
                at += i + needle.len();
            }
            Ok(Value::Int(count))
        },
    ),
    (
        "mb_strtoupper(string $string, ?string $encoding = null)",
        |vm, c| case(vm, c, UPPER, 1),
    ),
    (
        "mb_strtolower(string $string, ?string $encoding = null)",
        |vm, c| case(vm, c, LOWER, 1),
    ),
    (
        "mb_convert_case(string $string, int $mode, ?string $encoding = null)",
        |vm, c| {
            let mode = c.int(1, 0);
            if !(UPPER..=FOLD_SIMPLE).contains(&mode) {
                let what = "must be one of the MB_CASE_* constants";
                return Err(c.value_error(vm, 1, "mode", what));
            }
            case(vm, c, mode, 2)
        },
    ),
    (
        "mb_ucfirst(string $string, ?string $encoding = null)",
        |vm, c| first(vm, c, TITLE),
    ),
    (
        "mb_lcfirst(string $string, ?string $encoding = null)",
        |vm, c| first(vm, c, LOWER),
    ),
    (
        "mb_trim(string $string, ?string $characters = null, ?string $encoding = null)",
        |vm, c| trim(vm, c, true, true),
    ),
    (
        "mb_ltrim(string $string, ?string $characters = null, ?string $encoding = null)",
        |vm, c| trim(vm, c, true, false),
    ),
    (
        "mb_rtrim(string $string, ?string $characters = null, ?string $encoding = null)",
        |vm, c| trim(vm, c, false, true),
    ),
    (
        "mb_str_pad(string $string, int $length, string $pad_string = \" \", int $pad_type = STR_PAD_RIGHT, ?string $encoding = null)",
        str_pad,
    ),
    (
        "mb_strwidth(string $string, ?string $encoding = null)",
        |vm, c| {
            let s = decoded(vm, c, 0, 1)?;
            Ok(Value::Int(s.iter().map(|ch| width(*ch)).sum()))
        },
    ),
    (
        "mb_strimwidth(string $string, int $start, int $width, string $trim_marker = \"\", ?string $encoding = null)",
        strimwidth,
    ),
    (
        "mb_check_encoding(array|string|null $value = null, ?string $encoding = null)",
        check_encoding,
    ),
    (
        "mb_scrub(string $string, ?string $encoding = null)",
        |vm, c| {
            let e = encoding(vm, c, 1, "encoding")?;
            let s = decoded(vm, c, 0, 1)?;
            Ok(encoded(vm, e, &s))
        },
    ),
    (
        "mb_detect_encoding(string $string, array|string|null $encodings = null, bool $strict = false)",
        detect_encoding,
    ),
    (
        "mb_convert_encoding(array|string $string, string $to_encoding, array|string|null $from_encoding = null)",
        convert_encoding,
    ),
    (
        "mb_ord(string $string, ?string $encoding = null)",
        |vm, c| {
            if c.bytes(0).is_empty() {
                return Err(c.value_error(vm, 0, "string", "must not be empty"));
            }
            Ok(match decoded(vm, c, 0, 1)?.first() {
                Some(&BAD) | None => Value::Bool(false),
                Some(ch) => Value::Int(i64::from(*ch)),
            })
        },
    ),
    (
        "mb_chr(int $codepoint, ?string $encoding = null)",
        |vm, c| {
            let e = encoding(vm, c, 1, "encoding")?;
            let ch = u32::try_from(c.int(0, 0)).ok().and_then(char::from_u32);
            let mut out = Vec::new();
            Ok(match ch {
                Some(ch) if e.write(ch as u32, &mut out) => Value::Bytes(out),
                _ => Value::Bool(false),
            })
        },
    ),
];

/// Settings of one request.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    encoding: Encoding,
    order: Vec<Encoding>,
    substitute: Substitute,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            encoding: Encoding::Utf8,
            order: vec![Encoding::Ascii, Encoding::Utf8],
            substitute: Substitute::Char('?' as u32),
        }
    }
}

/// What stands for a character the target encoding does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Substitute {
    Nothing,
    Char(u32),
    /// `U+20AC`
    Long,
    /// `&#x20AC;`
    Entity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Ascii,
    Bytes,
    Latin1,
    Latin9,
    Windows1252,
    Utf16,
    Utf16Be,
    Utf16Le,
    Utf32,
    Utf32Be,
    Utf32Le,
}

type EncodingNames = (Encoding, &'static str, &'static [&'static str]);

const ENCODINGS: &[EncodingNames] = &[
    (Encoding::Bytes, "8bit", &["binary"]),
    (Encoding::Utf32, "UTF-32", &["utf32"]),
    (Encoding::Utf32Be, "UTF-32BE", &[]),
    (Encoding::Utf32Le, "UTF-32LE", &[]),
    (Encoding::Utf16, "UTF-16", &["utf16"]),
    (Encoding::Utf16Be, "UTF-16BE", &[]),
    (Encoding::Utf16Le, "UTF-16LE", &[]),
    (Encoding::Utf8, "UTF-8", &["utf8"]),
    (
        Encoding::Ascii,
        "ASCII",
        &[
            "ANSI_X3.4-1968",
            "iso-ir-6",
            "ANSI_X3.4-1986",
            "ISO_646.irv:1991",
            "US-ASCII",
            "ISO646-US",
            "us",
            "IBM367",
            "cp367",
            "csASCII",
        ],
    ),
    (Encoding::Windows1252, "Windows-1252", &["cp1252"]),
    (Encoding::Latin1, "ISO-8859-1", &["ISO8859-1", "latin1"]),
    (Encoding::Latin9, "ISO-8859-15", &["ISO8859-15"]),
];

/// Stands for bytes that are no character of their encoding.
const BAD: u32 = u32::MAX;

/// Code points of the bytes 0x80 to 0x9f in Windows-1252; 0 if not assigned.
const WINDOWS_1252: [u16; 32] = [
    0x20ac, 0, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039,
    0x0152, 0, 0x017d, 0, 0, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x02dc,
    0x2122, 0x0161, 0x203a, 0x0153, 0, 0x017e, 0x0178,
];

/// Where ISO-8859-15 differs from ISO-8859-1.
const LATIN_9: [(u8, u32); 8] = [
    (0xa4, 0x20ac),
    (0xa6, 0x0160),
    (0xa8, 0x0161),
    (0xb4, 0x017d),
    (0xb8, 0x017e),
    (0xbc, 0x0152),
    (0xbd, 0x0153),
    (0xbe, 0x0178),
];

impl Encoding {
    fn find(name: &[u8]) -> Option<Self> {
        let same = |n: &str| n.as_bytes().eq_ignore_ascii_case(name);
        let found = ENCODINGS
            .iter()
            .find(|(_, n, aliases)| same(n) || aliases.iter().any(|a| same(a)));
        found.map(|(e, _, _)| *e)
    }

    fn name(self) -> &'static str {
        let known = ENCODINGS.iter().find(|(e, _, _)| *e == self);
        known.map_or("", |(_, name, _)| name)
    }

    fn read(self, bytes: &[u8]) -> Vec<u32> {
        let single = |f: &dyn Fn(u8) -> u32| bytes.iter().map(|b| f(*b)).collect();
        match self {
            Self::Utf8 => {
                let mut out = Vec::with_capacity(bytes.len());
                for chunk in bytes.utf8_chunks() {
                    out.extend(chunk.valid().chars().map(u32::from));
                    if !chunk.invalid().is_empty() {
                        out.push(BAD);
                    }
                }
                out
            }
            Self::Ascii => single(&|b| if b < 0x80 { u32::from(b) } else { BAD }),
            Self::Bytes => single(&|b| if b < 0x80 { u32::from(b) } else { BAD }),
            Self::Latin1 => single(&|b| u32::from(b)),
            Self::Latin9 => single(&|b| {
                let special = LATIN_9.iter().find(|(byte, _)| *byte == b);
                special.map_or(u32::from(b), |(_, ch)| *ch)
            }),
            Self::Windows1252 => single(&|b| match b {
                0x80..=0x9f => match WINDOWS_1252[usize::from(b - 0x80)] {
                    0 => BAD,
                    ch => u32::from(ch),
                },
                b => u32::from(b),
            }),
            Self::Utf16 | Self::Utf16Be | Self::Utf16Le => {
                let (little, bytes) = match (self, bytes) {
                    (Self::Utf16, [0xff, 0xfe, rest @ ..]) => (true, rest),
                    (Self::Utf16, [0xfe, 0xff, rest @ ..]) => (false, rest),
                    _ => (self == Self::Utf16Le, bytes),
                };
                let units = bytes.chunks_exact(2).map(|p| {
                    let pair = [p[0], p[1]];
                    if little {
                        u16::from_le_bytes(pair)
                    } else {
                        u16::from_be_bytes(pair)
                    }
                });
                let mut out: Vec<u32> = char::decode_utf16(units)
                    .map(|r| r.map_or(BAD, u32::from))
                    .collect();
                if bytes.len() % 2 != 0 {
                    out.push(BAD);
                }
                out
            }
            Self::Utf32 | Self::Utf32Be | Self::Utf32Le => {
                let (little, bytes) = match (self, bytes) {
                    (Self::Utf32, [0xff, 0xfe, 0, 0, rest @ ..]) => (true, rest),
                    (Self::Utf32, [0, 0, 0xfe, 0xff, rest @ ..]) => (false, rest),
                    _ => (self == Self::Utf32Le, bytes),
                };
                let mut out: Vec<u32> = bytes
                    .chunks_exact(4)
                    .map(|q| {
                        let quad = [q[0], q[1], q[2], q[3]];
                        let n = if little {
                            u32::from_le_bytes(quad)
                        } else {
                            u32::from_be_bytes(quad)
                        };
                        char::from_u32(n).map_or(BAD, u32::from)
                    })
                    .collect();
                if bytes.len() % 4 != 0 {
                    out.push(BAD);
                }
                out
            }
        }
    }

    /// Append a character. Returns false if the encoding does not have it.
    fn write(self, ch: u32, out: &mut Vec<u8>) -> bool {
        let Some(c) = char::from_u32(ch) else {
            return false;
        };
        let byte = match self {
            Self::Utf8 => {
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                return true;
            }
            Self::Utf16 | Self::Utf16Be | Self::Utf16Le => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.extend(if self == Self::Utf16Le {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    });
                }
                return true;
            }
            Self::Utf32 | Self::Utf32Be | Self::Utf32Le => {
                out.extend(if self == Self::Utf32Le {
                    ch.to_le_bytes()
                } else {
                    ch.to_be_bytes()
                });
                return true;
            }
            Self::Ascii => u8::try_from(ch).ok().filter(|b| *b < 0x80),
            Self::Bytes | Self::Latin1 => u8::try_from(ch).ok(),
            Self::Latin9 => match LATIN_9.iter().find(|(_, special)| *special == ch) {
                Some((b, _)) => Some(*b),
                None => {
                    let replaced = |b: &u8| LATIN_9.iter().any(|(byte, _)| byte == b);
                    u8::try_from(ch).ok().filter(|b| !replaced(b))
                }
            },
            Self::Windows1252 => match WINDOWS_1252.iter().position(|w| u32::from(*w) == ch) {
                Some(i) if ch != 0 => Some(0x80 + i as u8),
                _ => u8::try_from(ch).ok().filter(|b| !(0x80..=0x9f).contains(b)),
            },
        };
        out.extend(byte);
        byte.is_some()
    }
}

/// Encoding named by argument `i`, or the internal one.
fn encoding(vm: &mut Vm, c: &Call, i: usize, param: &str) -> Result<Encoding, Fail> {
    if !c.given(i) {
        return Ok(vm.mb.encoding);
    }
    Encoding::find(c.bytes(i)).ok_or_else(|| {
        let what = format!("must be a valid encoding, \"{}\" given", c.text(i));
        c.value_error(vm, i, param, &what)
    })
}

/// Encodings of a list or comma-separated string in argument `i`.
fn encoding_list(vm: &mut Vm, c: &mut Call, i: usize, param: &str) -> Result<Vec<Encoding>, Fail> {
    let names: Vec<Vec<u8>> = match &c.args[i] {
        Value::Array(id) => {
            let entries = vm.heap.array(*id).raw_entries().iter().flatten();
            let values: Vec<_> = entries.map(|(_, v)| v.clone()).collect();
            let mut names = Vec::with_capacity(values.len());
            for v in &values {
                names.push(crate::ext_array::text(vm, c, v)?);
            }
            names
        }
        v => {
            let text = v.to_echo_bytes(&vm.heap);
            let names = text.split(|b| *b == b',');
            names.map(|n| n.trim_ascii().to_vec()).collect()
        }
    };
    let mut out = Vec::new();
    for name in &names {
        if name.eq_ignore_ascii_case(b"auto") {
            for e in [Encoding::Ascii, Encoding::Utf8] {
                if !out.contains(&e) {
                    out.push(e);
                }
            }
            continue;
        }
        let Some(e) = Encoding::find(name) else {
            let name = String::from_utf8_lossy(name);
            let what = format!("contains invalid encoding \"{name}\"");
            return Err(c.value_error(vm, i, param, &what));
        };
        out.push(e);
    }
    if out.is_empty() {
        return Err(c.value_error(vm, i, param, "must specify at least one encoding"));
    }
    Ok(out)
}

/// Code points of string argument `i`, whose encoding is argument `e`.
fn decoded(vm: &mut Vm, c: &Call, i: usize, e: usize) -> Result<Vec<u32>, Fail> {
    let e = encoding(vm, c, e, "encoding")?;
    vm.reserve_memory(c.frames, c.bytes(i).len().saturating_mul(4))?;
    Ok(e.read(c.bytes(i)))
}

fn encode_text(vm: &Vm, e: Encoding, text: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text {
        if e.write(*ch, &mut out) {
            continue;
        }
        let write = |s: &str, out: &mut Vec<u8>| {
            s.chars().for_each(|c| {
                e.write(c as u32, out);
            });
        };
        match vm.mb.substitute {
            Substitute::Nothing => {}
            Substitute::Char(s) => {
                if !e.write(s, &mut out) {
                    write("?", &mut out);
                }
            }
            Substitute::Long if *ch != BAD => write(&format!("U+{ch:X}"), &mut out),
            Substitute::Entity if *ch != BAD => write(&format!("&#x{ch:X};"), &mut out),
            _ => write("?", &mut out),
        }
    }
    out
}

fn encoded(vm: &Vm, e: Encoding, text: &[u32]) -> Value {
    Value::Bytes(encode_text(vm, e, text))
}

fn substitute_character(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let value = match &c.args.first() {
        None | Some(Value::Undefined | Value::Null) => {
            return Ok(match vm.mb.substitute {
                Substitute::Nothing => string("none"),
                Substitute::Long => string("long"),
                Substitute::Entity => string("entity"),
                Substitute::Char(n) => Value::Int(i64::from(n)),
            });
        }
        Some(Value::Bytes(name)) => match name.to_ascii_lowercase().as_slice() {
            b"none" => Some(Substitute::Nothing),
            b"long" => Some(Substitute::Long),
            b"entity" => Some(Substitute::Entity),
            _ => {
                let what = "must be \"none\", \"long\", \"entity\" or a valid codepoint";
                return Err(c.value_error(vm, 0, "substitute_character", what));
            }
        },
        Some(v) => u32::try_from(v.to_int(&vm.heap))
            .ok()
            .filter(|n| char::from_u32(*n).is_some())
            .map(Substitute::Char),
    };
    match value {
        Some(s) => {
            vm.mb.substitute = s;
            Ok(Value::Bool(true))
        }
        None => Err(c.value_error(vm, 0, "substitute_character", "is not a valid codepoint")),
    }
}

/// The part of `len` items that `substr()` takes for a start and a length.
fn range(len: usize, start: i64, length: Option<i64>) -> (usize, usize) {
    let from = |n: i64, base: usize| {
        if n < 0 {
            len.saturating_sub(n.unsigned_abs() as usize).max(base)
        } else {
            base.saturating_add(n as usize).min(len)
        }
    };
    let start = from(start, 0);
    (start, length.map_or(len, |n| from(n, start)))
}

fn strcut(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let e = encoding(vm, c, 3, "encoding")?;
    let bytes = c.bytes(0);
    let start = c.int(1, 0);
    if start > bytes.len() as i64 {
        return Ok(string(""));
    }
    let (start, end) = range(bytes.len(), start, c.given(2).then(|| c.int(2, 0)));
    let align = |mut i: usize| {
        match e {
            Encoding::Utf8 => {
                while i > 0 && i < bytes.len() && bytes[i] & 0xc0 == 0x80 {
                    i -= 1;
                }
            }
            Encoding::Utf16 | Encoding::Utf16Be | Encoding::Utf16Le => i -= i % 2,
            Encoding::Utf32 | Encoding::Utf32Be | Encoding::Utf32Le => i -= i % 4,
            _ => {}
        }
        i
    };
    let start = align(start);
    let end = align(match usize::try_from(c.int(2, 0)) {
        Ok(n) if c.given(2) => start.saturating_add(n).min(bytes.len()),
        _ => end,
    });
    Ok(string(&bytes[start..end.max(start)]))
}

fn str_split(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let e = encoding(vm, c, 2, "encoding")?;
    let Some(length) = usize::try_from(c.int(1, 1)).ok().filter(|n| *n > 0) else {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    };
    let count = c.bytes(0).len().div_ceil(length);
    vm.reserve_memory(c.frames, count.saturating_mul(80))?;
    let mut out = PhpArray::new();
    if e == Encoding::Utf8 {
        // By the length the first byte promises, so that damaged text stays as it is.
        let mut rest = c.bytes(0);
        while !rest.is_empty() {
            let mut end = 0;
            for _ in 0..length {
                end += match rest.get(end) {
                    None => break,
                    Some(0xc2..=0xdf) => 2,
                    Some(0xe0..=0xef) => 3,
                    Some(0xf0..=0xf7) => 4,
                    Some(_) => 1,
                };
            }
            let (part, tail) = rest.split_at(end.min(rest.len()));
            out.push(string(part));
            rest = tail;
        }
        return Ok(array_value(vm, out));
    }
    let s = decoded(vm, c, 0, 2)?;
    for part in s.chunks(length) {
        out.push(encoded(vm, e, part));
    }
    Ok(array_value(vm, out))
}

// --- Searching ---

fn find(hay: &[u32], needle: &[u32]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [first, ..] => {
            let mut at = 0;
            loop {
                at += hay[at..].iter().position(|ch| ch == first)?;
                if hay[at..].starts_with(needle) {
                    return Some(at);
                }
                at += 1;
            }
        }
    }
}

fn find_last(hay: &[u32], needle: &[u32]) -> Option<usize> {
    let last = hay.len().checked_sub(needle.len())?;
    (0..=last).rev().find(|i| hay[*i..].starts_with(needle))
}

fn fold(text: &mut [u32]) {
    for ch in text {
        *ch = change_simple(*ch, FOLD_SIMPLE);
    }
}

/// Haystack and needle, both folded if case does not matter.
fn operands(vm: &mut Vm, c: &mut Call, ignore_case: bool) -> Result<(Vec<u32>, Vec<u32>), Fail> {
    let (mut hay, mut needle) = (decoded(vm, c, 0, 3)?, decoded(vm, c, 1, 3)?);
    if ignore_case {
        fold(&mut hay);
        fold(&mut needle);
    }
    Ok((hay, needle))
}

fn position(vm: &mut Vm, c: &mut Call, last: bool, ignore_case: bool) -> NativeResult {
    let (hay, needle) = operands(vm, c, ignore_case)?;
    let offset = c.int(2, 0);
    if offset.unsigned_abs() > hay.len() as u64 {
        let what = "must be contained in argument #1 ($haystack)";
        return Err(c.value_error(vm, 2, "offset", what));
    }
    let away = offset.unsigned_abs() as usize;
    let found = match (last, offset < 0) {
        (false, false) => find(&hay[away..], &needle).map(|i| i + away),
        (false, true) => {
            let from = hay.len() - away;
            find(&hay[from..], &needle).map(|i| i + from)
        }
        (true, false) => find_last(&hay[away..], &needle).map(|i| i + away),
        (true, true) => {
            // The match may start at the offset and go on past it.
            let end = (hay.len() - away)
                .saturating_add(needle.len())
                .min(hay.len());
            find_last(&hay[..end], &needle)
        }
    };
    Ok(found.map_or(Value::Bool(false), |i| Value::Int(i as i64)))
}

fn part(vm: &mut Vm, c: &mut Call, last: bool, ignore_case: bool) -> NativeResult {
    let e = encoding(vm, c, 3, "encoding")?;
    let (hay, needle) = operands(vm, c, ignore_case)?;
    let found = if last {
        find_last(&hay, &needle)
    } else {
        find(&hay, &needle)
    };
    let Some(at) = found else {
        return Ok(Value::Bool(false));
    };
    let text = decoded(vm, c, 0, 3)?;
    let text = if c.boolean(2, false) {
        &text[..at]
    } else {
        &text[at..]
    };
    Ok(encoded(vm, e, text))
}

// --- Case ---

const UPPER: i64 = 0;
const LOWER: i64 = 1;
const TITLE: i64 = 2;
const FOLD: i64 = 3;
const UPPER_SIMPLE: i64 = 4;
const TITLE_SIMPLE: i64 = 6;
const FOLD_SIMPLE: i64 = 7;

/// Title-case form of the characters where it is not the upper-case form.
fn title_form(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "Ss",
        'Ǆ' | 'ǅ' | 'ǆ' => "ǅ",
        'Ǉ' | 'ǈ' | 'ǉ' => "ǈ",
        'Ǌ' | 'ǋ' | 'ǌ' => "ǋ",
        'Ǳ' | 'ǲ' | 'ǳ' => "ǲ",
        'ﬀ' => "Ff",
        'ﬁ' => "Fi",
        'ﬂ' => "Fl",
        'ﬃ' => "Ffi",
        'ﬄ' => "Ffl",
        'ﬅ' | 'ﬆ' => "St",
        _ => return None,
    })
}

fn change(ch: u32, mode: i64, out: &mut Vec<u32>) {
    let Some(c) = char::from_u32(ch) else {
        out.push(ch);
        return;
    };
    match mode {
        UPPER => out.extend(c.to_uppercase().map(u32::from)),
        LOWER => out.extend(c.to_lowercase().map(u32::from)),
        TITLE => match title_form(c) {
            Some(form) => out.extend(form.chars().map(u32::from)),
            None if greek_title(ch).is_some() => out.extend(greek_title(ch)),
            // Georgian letters have an upper case that titles do not use.
            None if ('ა'..='ჿ').contains(&c) => out.push(ch),
            None => {
                let armenian = matches!(c, 'և' | 'ﬓ'..='ﬗ');
                for (i, upper) in c.to_uppercase().enumerate() {
                    if i > 0 && armenian {
                        out.extend(upper.to_lowercase().map(u32::from));
                    } else if i > 0 && upper == 'Ι' {
                        // The iota stays below its letter.
                        out.push(0x345);
                    } else {
                        out.push(upper as u32);
                    }
                }
            }
        },
        FOLD => match c {
            'ẞ' | 'ß' => out.extend(['s' as u32; 2]),
            // Cherokee folds to its upper case, unlike all others.
            'Ꭰ'..='Ᏽ' => out.push(ch),
            'ᏸ'..='ᏽ' | 'ꭰ'..='ꮿ' => out.extend(c.to_uppercase().map(u32::from)),
            _ => {
                let upper: Vec<char> = c.to_uppercase().collect();
                // Characters like the long s meet their relatives through the upper case.
                let lower = |c: &char| c.to_lowercase().map(u32::from).collect::<Vec<_>>();
                if upper.len() > 1 && greek_title(ch) == Some(ch) && (0x1f80..0x2000).contains(&ch)
                {
                    upper.iter().for_each(|u| out.extend(lower(u)));
                } else if upper.len() == 1 && c.to_lowercase().eq([c]) && c != 'ı' {
                    out.extend(lower(&upper[0]));
                } else if upper.len() > 1 && c.to_lowercase().eq([c]) {
                    upper.iter().for_each(|u| out.extend(lower(u)));
                } else {
                    out.extend(lower(&c));
                }
            }
        },
        simple => out.push(change_simple(ch, simple)),
    }
}

/// Title-case form of a Greek vowel with iota below.
fn greek_title(ch: u32) -> Option<u32> {
    match ch {
        0x1f80..=0x1faf => Some(ch | 8),
        0x1fb3 | 0x1fc3 | 0x1ff3 => Some(ch + 9),
        0x1fbc | 0x1fcc | 0x1ffc => Some(ch),
        _ => None,
    }
}

/// Change of case that keeps the number of characters.
fn change_simple(ch: u32, mode: i64) -> u32 {
    let special = match (mode, ch) {
        (UPPER_SIMPLE, _) => greek_title(ch).unwrap_or(0),
        (FOLD_SIMPLE, 0x130) => ch,
        (FOLD_SIMPLE, 0x1f80..=0x1faf) => ch & !8,
        (FOLD_SIMPLE, 0x1fbc | 0x1fcc | 0x1ffc) => ch - 9,
        (FOLD_SIMPLE, 0x1e9e) => 0xdf,
        (FOLD_SIMPLE, 0x1fd3) => 0x390,
        (FOLD_SIMPLE, 0x1fe3) => 0x3b0,
        (FOLD_SIMPLE, 0xfb05) => 0xfb06,
        _ => 0,
    };
    if special != 0 {
        return special;
    }
    let mut out = Vec::new();
    let full = mode - UPPER_SIMPLE;
    change(ch, full, &mut out);
    match (out.as_slice(), ch) {
        ([one], _) => *one,
        (_, 0x130) if full != UPPER => 'i' as u32,
        _ => ch,
    }
}

fn is_cased(c: char) -> bool {
    c.is_lowercase() || c.is_uppercase() || title_form(c).is_some()
}

/// Whether a character may stand inside a word without ending it.
fn is_ignorable(c: char) -> bool {
    matches!(
        c,
        '\'' | '.' | ':' | '^' | '`' | '\u{a8}' | '\u{ad}' | '\u{af}' | '\u{b4}' | '\u{b7}'
            | '\u{b8}' | '\u{2b0}'..='\u{36f}' | '\u{2018}' | '\u{2019}' | '\u{2024}'
            | '\u{2027}' | '\u{200b}'..='\u{200f}'
    )
}

fn convert(text: &[u32], mode: i64) -> Vec<u32> {
    let mut out = Vec::with_capacity(text.len());
    let char_at = |ch: &u32| char::from_u32(*ch);
    let mut in_word = false;
    for (i, ch) in text.iter().enumerate() {
        let c = char_at(ch);
        let mut wanted = mode;
        if mode == TITLE || mode == TITLE_SIMPLE {
            if in_word {
                wanted = mode - TITLE + LOWER;
            }
            if let Some(c) = c.filter(|c| !is_ignorable(*c)) {
                in_word = is_cased(c);
            }
        }
        // A sigma at the end of a word has a form of its own.
        if *ch == 'Σ' as u32 && wanted == LOWER {
            let cased = |side: Option<char>| side.is_some_and(is_cased);
            let skip = |ch: &&u32| char_at(ch).is_some_and(is_ignorable);
            let before = text[..i].iter().rev().find(|c| !skip(c)).and_then(char_at);
            let after = text[i + 1..].iter().find(|c| !skip(c)).and_then(char_at);
            if cased(before) && !cased(after) {
                out.push('ς' as u32);
                continue;
            }
        }
        change(*ch, wanted, &mut out);
    }
    out
}

fn case(vm: &mut Vm, c: &mut Call, mode: i64, at: usize) -> NativeResult {
    let e = encoding(vm, c, at, "encoding")?;
    let s = decoded(vm, c, 0, at)?;
    Ok(encoded(vm, e, &convert(&s, mode)))
}

fn first(vm: &mut Vm, c: &mut Call, mode: i64) -> NativeResult {
    let e = encoding(vm, c, 1, "encoding")?;
    let s = decoded(vm, c, 0, 1)?;
    let Some((head, rest)) = s.split_first() else {
        return Ok(string(""));
    };
    let mut out = Vec::with_capacity(s.len());
    change(*head, mode, &mut out);
    if out == [*head] {
        return Ok(string(c.bytes(0)));
    }
    out.extend_from_slice(rest);
    Ok(encoded(vm, e, &out))
}

// --- Layout ---

fn trim(vm: &mut Vm, c: &mut Call, left: bool, right: bool) -> NativeResult {
    let e = encoding(vm, c, 2, "encoding")?;
    let s = decoded(vm, c, 0, 2)?;
    let wanted = c.given(1).then(|| decoded(vm, c, 1, 2)).transpose()?;
    let blank = |ch: &u32| match &wanted {
        Some(set) => set.contains(ch),
        None => matches!(
            ch,
            0 | 9..=13 | 0x20 | 0x85 | 0xa0 | 0x1680 | 0x180e | 0x2000..=0x200a | 0x2028 | 0x2029
                | 0x202f | 0x205f | 0x3000
        ),
    };
    let start = if left {
        s.iter().position(|ch| !blank(ch)).unwrap_or(s.len())
    } else {
        0
    };
    let end = if right {
        s.iter().rposition(|ch| !blank(ch)).map_or(start, |i| i + 1)
    } else {
        s.len()
    };
    Ok(encoded(vm, e, &s[start..end.max(start)]))
}

fn str_pad(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let e = encoding(vm, c, 4, "encoding")?;
    let s = decoded(vm, c, 0, 4)?;
    let length = c.int(1, 0);
    let kind = c.int(3, 1);
    let pad = if c.has(2) {
        decoded(vm, c, 2, 4)?
    } else {
        vec![0x20]
    };
    if pad.is_empty() {
        return Err(c.value_error(vm, 2, "pad_string", "must not be empty"));
    }
    if !(0..=2).contains(&kind) {
        let what = "must be STR_PAD_LEFT, STR_PAD_RIGHT, or STR_PAD_BOTH";
        return Err(c.value_error(vm, 3, "pad_type", what));
    }
    let missing = usize::try_from(length).unwrap_or(0).saturating_sub(s.len());
    vm.reserve_memory(c.frames, missing.saturating_mul(8))?;
    let left = match kind {
        0 => missing,
        1 => 0,
        _ => missing / 2,
    };
    let fill = |n: usize| pad.iter().copied().cycle().take(n);
    let out: Vec<u32> = fill(left)
        .chain(s.iter().copied())
        .chain(fill(missing - left))
        .collect();
    Ok(encoded(vm, e, &out))
}

/// Columns a character takes in East Asian text (Unicode's classes W and F).
fn width(ch: u32) -> i64 {
    const WIDE: [(u32, u32); 123] = [
        (0x1100, 0x115f),
        (0x231a, 0x231b),
        (0x2329, 0x232a),
        (0x23e9, 0x23ec),
        (0x23f0, 0x23f0),
        (0x23f3, 0x23f3),
        (0x25fd, 0x25fe),
        (0x2614, 0x2615),
        (0x2630, 0x2637),
        (0x2648, 0x2653),
        (0x267f, 0x267f),
        (0x268a, 0x268f),
        (0x2693, 0x2693),
        (0x26a1, 0x26a1),
        (0x26aa, 0x26ab),
        (0x26bd, 0x26be),
        (0x26c4, 0x26c5),
        (0x26ce, 0x26ce),
        (0x26d4, 0x26d4),
        (0x26ea, 0x26ea),
        (0x26f2, 0x26f3),
        (0x26f5, 0x26f5),
        (0x26fa, 0x26fa),
        (0x26fd, 0x26fd),
        (0x2705, 0x2705),
        (0x270a, 0x270b),
        (0x2728, 0x2728),
        (0x274c, 0x274c),
        (0x274e, 0x274e),
        (0x2753, 0x2755),
        (0x2757, 0x2757),
        (0x2795, 0x2797),
        (0x27b0, 0x27b0),
        (0x27bf, 0x27bf),
        (0x2b1b, 0x2b1c),
        (0x2b50, 0x2b50),
        (0x2b55, 0x2b55),
        (0x2e80, 0x2e99),
        (0x2e9b, 0x2ef3),
        (0x2f00, 0x2fd5),
        (0x2ff0, 0x303e),
        (0x3041, 0x3096),
        (0x3099, 0x30ff),
        (0x3105, 0x312f),
        (0x3131, 0x318e),
        (0x3190, 0x31e5),
        (0x31ef, 0x321e),
        (0x3220, 0x3247),
        (0x3250, 0xa48c),
        (0xa490, 0xa4c6),
        (0xa960, 0xa97c),
        (0xac00, 0xd7a3),
        (0xf900, 0xfaff),
        (0xfe10, 0xfe19),
        (0xfe30, 0xfe52),
        (0xfe54, 0xfe66),
        (0xfe68, 0xfe6b),
        (0xff01, 0xff60),
        (0xffe0, 0xffe6),
        (0x16fe0, 0x16fe4),
        (0x16ff0, 0x16ff6),
        (0x17000, 0x18cd5),
        (0x18cff, 0x18d1e),
        (0x18d80, 0x18df2),
        (0x1aff0, 0x1aff3),
        (0x1aff5, 0x1affb),
        (0x1affd, 0x1affe),
        (0x1b000, 0x1b122),
        (0x1b132, 0x1b132),
        (0x1b150, 0x1b152),
        (0x1b155, 0x1b155),
        (0x1b164, 0x1b167),
        (0x1b170, 0x1b2fb),
        (0x1d300, 0x1d356),
        (0x1d360, 0x1d376),
        (0x1f004, 0x1f004),
        (0x1f0cf, 0x1f0cf),
        (0x1f18e, 0x1f18e),
        (0x1f191, 0x1f19a),
        (0x1f200, 0x1f202),
        (0x1f210, 0x1f23b),
        (0x1f240, 0x1f248),
        (0x1f250, 0x1f251),
        (0x1f260, 0x1f265),
        (0x1f300, 0x1f320),
        (0x1f32d, 0x1f335),
        (0x1f337, 0x1f37c),
        (0x1f37e, 0x1f393),
        (0x1f3a0, 0x1f3ca),
        (0x1f3cf, 0x1f3d3),
        (0x1f3e0, 0x1f3f0),
        (0x1f3f4, 0x1f3f4),
        (0x1f3f8, 0x1f43e),
        (0x1f440, 0x1f440),
        (0x1f442, 0x1f4fc),
        (0x1f4ff, 0x1f53d),
        (0x1f54b, 0x1f54e),
        (0x1f550, 0x1f567),
        (0x1f57a, 0x1f57a),
        (0x1f595, 0x1f596),
        (0x1f5a4, 0x1f5a4),
        (0x1f5fb, 0x1f64f),
        (0x1f680, 0x1f6c5),
        (0x1f6cc, 0x1f6cc),
        (0x1f6d0, 0x1f6d2),
        (0x1f6d5, 0x1f6d8),
        (0x1f6dc, 0x1f6df),
        (0x1f6eb, 0x1f6ec),
        (0x1f6f4, 0x1f6fc),
        (0x1f7e0, 0x1f7eb),
        (0x1f7f0, 0x1f7f0),
        (0x1f90c, 0x1f93a),
        (0x1f93c, 0x1f945),
        (0x1f947, 0x1f9ff),
        (0x1fa70, 0x1fa7c),
        (0x1fa80, 0x1fa8a),
        (0x1fa8e, 0x1fac6),
        (0x1fac8, 0x1fac8),
        (0x1facd, 0x1fadc),
        (0x1fadf, 0x1faea),
        (0x1faef, 0x1faf8),
        (0x20000, 0x2fffd),
        (0x30000, 0x3fffd),
    ];
    let next = WIDE.partition_point(|(from, _)| *from <= ch);
    if next > 0 && ch <= WIDE[next - 1].1 {
        2
    } else {
        1
    }
}

fn strimwidth(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let e = encoding(vm, c, 4, "encoding")?;
    let s = decoded(vm, c, 0, 4)?;
    let marker = decoded(vm, c, 3, 4)?;
    let total = |text: &[u32]| text.iter().map(|ch| width(*ch)).sum::<i64>();
    let (mut start, mut wanted) = (c.int(1, 0), c.int(2, 0));
    if start < 0 {
        start += s.len() as i64;
    }
    let Some(text) = usize::try_from(start).ok().and_then(|i| s.get(i..)) else {
        let what = "is out of range";
        return Err(c.value_error(vm, 1, "start", what));
    };
    if wanted < 0 {
        let msg =
            "mb_strimwidth(): passing a negative integer to argument #3 ($width) is deprecated";
        c.raise(vm, crate::vm::E_DEPRECATED, msg.to_string());
        wanted += total(&s) - start;
        if wanted < 0 {
            return Err(c.value_error(vm, 2, "width", "is out of range"));
        }
    }
    if total(text) <= wanted {
        return Ok(encoded(vm, e, text));
    }
    let room = wanted - total(&marker);
    let mut used = 0;
    let fits = text.iter().take_while(|ch| {
        used += width(**ch);
        used <= room
    });
    let mut out: Vec<u32> = fits.copied().collect();
    out.extend(marker);
    Ok(encoded(vm, e, &out))
}

// --- Conversion ---

fn check_encoding(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let e = encoding(vm, c, 1, "encoding")?;
    if !c.given(0) {
        let msg = "mb_check_encoding(): Calling mb_check_encoding() without argument is deprecated";
        c.raise(vm, crate::vm::E_DEPRECATED, msg.to_string());
        return Ok(Value::Bool(true));
    }
    let mut todo = vec![c.args[0].clone()];
    let mut seen = std::collections::HashSet::new();
    while let Some(v) = todo.pop() {
        let valid = |b: &[u8]| e == Encoding::Bytes || !e.read(b).contains(&BAD);
        match vm.heap.deref_value(&v) {
            Value::Bytes(b) if !valid(b) => return Ok(Value::Bool(false)),
            Value::Array(id) if seen.insert(*id) => {
                for (k, v) in vm.heap.array(*id).raw_entries().iter().flatten() {
                    if matches!(k, ArrayKey::Bytes(b) if !valid(b)) {
                        return Ok(Value::Bool(false));
                    }
                    todo.push(v.clone());
                }
            }
            _ => {}
        }
    }
    Ok(Value::Bool(true))
}

/// The most likely one of several encodings: the first without errors, or with the fewest.
fn detect(text: &[u8], candidates: &[Encoding], strict: bool) -> Option<Encoding> {
    let errors = |e: &Encoding| {
        let bad = e.read(text).iter().filter(|ch| **ch == BAD).count();
        if *e == Encoding::Bytes { 0 } else { bad }
    };
    let scored: Vec<(usize, Encoding)> = candidates.iter().map(|e| (errors(e), *e)).collect();
    let best = scored.iter().min_by_key(|(bad, _)| *bad)?;
    (best.0 == 0 || !strict).then_some(best.1)
}

fn detect_encoding(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let candidates = if c.given(1) {
        encoding_list(vm, c, 1, "encodings")?
    } else {
        vm.mb.order.clone()
    };
    vm.reserve_memory(c.frames, c.bytes(0).len().saturating_mul(4))?;
    let found = detect(c.bytes(0), &candidates, c.boolean(2, false));
    Ok(found.map_or(Value::Bool(false), |e| string(e.name())))
}

fn convert_encoding(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let to = encoding(vm, c, 1, "to_encoding")?;
    let from = if c.given(2) {
        encoding_list(vm, c, 2, "from_encoding")?
    } else {
        vec![vm.mb.encoding]
    };
    let value = c.args[0].clone();
    match convert_value(vm, c, &value, to, &from, &mut Vec::new())? {
        Some(v) => Ok(v),
        None => {
            c.warn(vm, "Unable to detect character encoding");
            Ok(Value::Bool(false))
        }
    }
}

fn convert_value(
    vm: &mut Vm,
    c: &mut Call,
    value: &Value,
    to: Encoding,
    from: &[Encoding],
    path: &mut Vec<ArrayId>,
) -> Result<Option<Value>, Fail> {
    let text = |vm: &mut Vm, c: &Call, b: &[u8]| -> Result<Option<Vec<u8>>, Fail> {
        vm.reserve_memory(c.frames, b.len().saturating_mul(8))?;
        let source = match from {
            [one] => Some(*one),
            many => detect(b, many, true),
        };
        let Some(source) = source else {
            return Ok(None);
        };
        let mut read = source.read(b);
        if source == Encoding::Bytes {
            // Bytes stand for themselves.
            read = b.iter().map(|b| u32::from(*b)).collect();
        }
        Ok(Some(encode_text(vm, to, &read)))
    };
    match vm.heap.deref_value(value).clone() {
        Value::Bytes(b) => Ok(text(vm, c, &b)?.map(Value::Bytes)),
        Value::Array(id) => {
            if path.contains(&id) {
                c.warn(vm, "Cannot convert recursively referenced values");
                return Ok(Some(array_value(vm, PhpArray::new())));
            }
            if path.len() >= MAX_NESTING {
                return Err(c.throw(vm, b"Error", TOO_NESTED));
            }
            vm.reserve_memory(c.frames, 4096)?;
            vm.after_wait(c.frames)?;
            path.push(id);
            let entries: Vec<_> = {
                let entries = vm.heap.array(id).raw_entries().iter().flatten();
                entries.cloned().collect()
            };
            let mut out = PhpArray::new();
            for (key, v) in entries {
                let key = match key {
                    ArrayKey::Bytes(b) => match text(vm, c, &b)? {
                        Some(b) => ArrayKey::from_value(&Value::Bytes(b)),
                        None => ArrayKey::Bytes(b),
                    },
                    key => key,
                };
                match convert_value(vm, c, &v, to, from, path) {
                    Ok(v) => {
                        out.insert(key, v.unwrap_or(Value::Bool(false)));
                    }
                    Err(fail) => {
                        let done = array_value(vm, out);
                        vm.heap.release_value(&done);
                        return Err(fail);
                    }
                }
            }
            path.pop();
            Ok(Some(array_value(vm, out)))
        }
        other => {
            vm.heap.retain_value(&other);
            Ok(Some(other))
        }
    }
}
