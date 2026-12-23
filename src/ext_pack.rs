//! Binary and textual encodings: `pack()`, `sscanf()`, quoted-printable, uuencode, and INI text.

use crate::heap::{ArrayKey, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::Vm;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("pack(string $format, mixed ...$values)", pack),
    ("unpack(string $format, string $string, int $offset = 0)", unpack),
    ("sscanf(string $string, string $format, mixed &...$vars)", sscanf),
    ("quoted_printable_encode(string $string)", |_, c| Ok(string(quoted_printable(c.bytes(0))))),
    ("quoted_printable_decode(string $string)", |_, c| Ok(string(from_quoted_printable(c.bytes(0))))),
    ("convert_uuencode(string $string)", |_, c| Ok(string(uuencode(c.bytes(0))))),
    ("convert_uudecode(string $string)", |vm, c| match uudecode(c.bytes(0)) {
        Some(out) => Ok(Value::bytes(out)),
        None => {
            c.warn(vm, "Argument #1 ($data) is not a valid uuencoded string");
            Ok(Value::Bool(false))
        }
    }),
    ("inet_pton(string $ip)", |vm, c| match c.text(0).parse() {
        Ok(std::net::IpAddr::V4(ip)) => Ok(string(ip.octets())),
        Ok(std::net::IpAddr::V6(ip)) => Ok(string(ip.octets())),
        Err(_) => {
            c.warn(vm, "Unrecognized address format");
            Ok(Value::Bool(false))
        }
    }),
    ("inet_ntop(string $ip)", |_, c| {
        let ip = c.bytes(0);
        let v4 = <[u8; 4]>::try_from(ip).map(|b| std::net::Ipv4Addr::from(b).to_string());
        let v6 = <[u8; 16]>::try_from(ip).map(|b| std::net::Ipv6Addr::from(b).to_string());
        Ok(v4.or(v6).map_or(Value::Bool(false), string))
    }),
    ("escapeshellarg(string $arg)", |vm, c| {
        if c.bytes(0).contains(&0) {
            return Err(c.value_error(vm, 0, "arg", "must not contain any null bytes"));
        }
        let quoted = c.text(0).replace('\'', "'\\''");
        Ok(string(format!("'{quoted}'")))
    }),
];

// --- pack() ---

/// `(code, repeat, name)` items of a format; a repeat of -1 is `*`, -2 none given.
fn format_items(format: &[u8], named: bool) -> Vec<(u8, i64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < format.len() {
        let code = format[i];
        i += 1;
        let repeat = if format.get(i) == Some(&b'*') {
            i += 1;
            -1
        } else {
            let start = i;
            while format.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            let digits = std::str::from_utf8(&format[start..i]).unwrap_or_default();
            if digits.is_empty() {
                -2
            } else {
                digits.parse().unwrap_or(i64::from(i32::MAX))
            }
        };
        let mut name = Vec::new();
        if named {
            while i < format.len() && format[i] != b'/' {
                name.push(format[i]);
                i += 1;
            }
            i += 1;
        }
        out.push((code, repeat, name));
    }
    out
}

/// Size of a number's encoding, whether it is little-endian, signed, and a float.
fn number_layout(code: u8) -> Option<(usize, bool, bool, bool)> {
    Some(match code {
        b'c' => (1, true, true, false),
        b'C' => (1, true, false, false),
        b's' => (2, true, true, false),
        b'S' | b'v' => (2, true, false, false),
        b'n' => (2, false, false, false),
        b'i' | b'l' => (4, true, true, false),
        b'I' | b'L' | b'V' => (4, true, false, false),
        b'N' => (4, false, false, false),
        b'q' => (8, true, true, false),
        b'Q' | b'P' => (8, true, false, false),
        b'J' => (8, false, false, false),
        b'f' | b'g' => (4, true, true, true),
        b'G' => (4, false, true, true),
        b'd' | b'e' => (8, true, true, true),
        b'E' => (8, false, true, true),
        _ => return None,
    })
}

fn pack(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let items = format_items(c.bytes(0), false);
    let mut out: Vec<u8> = Vec::new();
    let mut next = 1;
    for (code, repeat, _) in items {
        let shown = char::from(code);
        let fail = |vm: &mut Vm, c: &Call, what: String| {
            Err(c.throw(vm, b"ValueError", format!("Type {shown}: {what}")))
        };
        match code {
            b'a' | b'A' | b'Z' | b'h' | b'H' => {
                if next >= c.args.len() {
                    return fail(vm, c, "not enough arguments".into());
                }
                let v = vm.heap.clone_deref(&c.args[next]);
                next += 1;
                let text = vm.stringify(c.frames, v, c.host)?;
                if matches!(code, b'h' | b'H') {
                    let mut n = match repeat {
                        -1 => text.len(),
                        -2 => 1,
                        n => n as usize,
                    };
                    if n > text.len() {
                        c.warn(vm, format!("Type {shown}: not enough characters in string"));
                        n = text.len();
                    }
                    let mut nibbles = Vec::with_capacity(n);
                    for &b in &text[..n] {
                        nibbles.push(match char::from(b).to_digit(16) {
                            Some(d) => d as u8,
                            None => {
                                // A warning costs far more than the digit it is about.
                                vm.spend(c.frames, 1024)?;
                                c.warn(
                                    vm,
                                    format!("Type {shown}: illegal hex digit {}", char::from(b)),
                                );
                                0
                            }
                        });
                    }
                    for pair in nibbles.chunks(2) {
                        let (a, b) = (pair[0], *pair.get(1).unwrap_or(&0));
                        out.push(if code == b'h' { b << 4 | a } else { a << 4 | b });
                    }
                    continue;
                }
                let n = match repeat {
                    -1 => text.len() + usize::from(code == b'Z'),
                    -2 => 1,
                    n => n as usize,
                };
                vm.reserve_memory(c.frames, n)?;
                let kept = text
                    .len()
                    .min(if code == b'Z' { n.saturating_sub(1) } else { n });
                out.extend_from_slice(&text[..kept]);
                out.resize(out.len() + n - kept, if code == b'A' { b' ' } else { 0 });
            }
            b'x' | b'X' | b'@' => {
                let n = match repeat {
                    -1 => {
                        c.warn(vm, format!("Type {shown}: '*' ignored"));
                        1
                    }
                    -2 => 1,
                    n => n as usize,
                };
                match code {
                    b'x' => {
                        vm.reserve_memory(c.frames, out.len() + n)?;
                        out.resize(out.len() + n, 0);
                    }
                    b'X' => {
                        if n > out.len() {
                            c.warn(vm, "Type X: outside of string");
                        }
                        out.truncate(out.len().saturating_sub(n));
                    }
                    _ => {
                        vm.reserve_memory(c.frames, n)?;
                        out.resize(n, 0);
                    }
                }
            }
            _ => {
                let Some((size, little, _, float)) = number_layout(code) else {
                    return fail(vm, c, "unknown format code".into());
                };
                let left = c.args.len() - next;
                let n = match repeat {
                    -1 => left,
                    -2 => 1,
                    n => n as usize,
                };
                if n > left {
                    return fail(vm, c, "too few arguments".into());
                }
                for _ in 0..n {
                    let v = c.args[next].clone();
                    next += 1;
                    let mut bytes = if float {
                        let f = v.to_float(&vm.heap);
                        if size == 4 {
                            (f as f32).to_le_bytes().to_vec()
                        } else {
                            f.to_le_bytes().to_vec()
                        }
                    } else {
                        v.to_int(&vm.heap).to_le_bytes()[..size].to_vec()
                    };
                    if !little {
                        bytes.reverse();
                    }
                    out.extend(bytes);
                }
            }
        }
    }
    if next < c.args.len() {
        let n = c.args.len() - next;
        c.warn(vm, format!("{n} arguments unused"));
    }
    Ok(Value::bytes(out))
}

fn unpack(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let items = format_items(c.bytes(0), true);
    let all = c.bytes(1).to_vec();
    let offset = usize::try_from(c.int(2, 0))
        .ok()
        .filter(|o| *o <= all.len());
    let Some(offset) = offset else {
        return Err(c.value_error(vm, 2, "offset", "must be contained in argument #2 ($data)"));
    };
    let data = &all[offset..];
    let mut at = 0usize;
    let mut out = PhpArray::new();
    for (code, repeat, name) in items {
        let shown = char::from(code);
        // Size of one element, and how many there are to read.
        let (size, mut count) = match code {
            b'a' | b'A' | b'Z' | b'h' | b'H' => {
                let left = data.len().saturating_sub(at);
                let nibbles = matches!(code, b'h' | b'H');
                let size = match repeat {
                    -1 => left,
                    -2 => 1,
                    n if nibbles => (n as usize).div_ceil(2),
                    n => n as usize,
                };
                (size, 1)
            }
            b'X' | b'x' | b'@' => (0, 1),
            _ => match number_layout(code) {
                Some((size, ..)) => (size, repeat),
                None => {
                    let msg = format!("Invalid format type {shown}");
                    return Err(c.throw(vm, b"ValueError", msg));
                }
            },
        };
        let single = count == -2;
        if single {
            count = 1;
        }
        match code {
            b'X' | b'x' | b'@' => {
                let n = match repeat {
                    -1 => {
                        c.warn(vm, format!("Type {shown}: '*' ignored"));
                        1
                    }
                    -2 => 1,
                    n => n as usize,
                };
                let to = match code {
                    b'X' => at.checked_sub(n),
                    b'x' => Some(at + n),
                    _ => Some(n),
                };
                match to.filter(|to| *to <= data.len()) {
                    Some(to) => at = to,
                    None if code == b'x' => {
                        let have = data.len() - at;
                        c.warn(vm, format!("Type x: not enough input values, need {n} values but only {have} {} provided", if have == 1 { "was" } else { "were" }));
                        return Ok(Value::Bool(false));
                    }
                    None => {
                        c.warn(vm, format!("Type {shown}: outside of string"));
                        at = if code == b'X' { 0 } else { data.len() };
                    }
                }
                continue;
            }
            _ => {}
        }
        let mut n = 0i64;
        while count == -1 || n < count {
            let Some(raw) = data.get(at..at + size) else {
                if count == -1 {
                    break;
                }
                let have = data.len() - at;
                let msg = format!(
                    "Type {shown}: not enough input values, need {size} values but only {have} {} provided",
                    if have == 1 { "was" } else { "were" }
                );
                c.warn(vm, msg);
                return Ok(Value::Bool(false));
            };
            vm.reserve_memory(c.frames, raw.len().max(4096))?;
            at += size;
            n += 1;
            let v = match code {
                b'a' => string(raw),
                b'A' => {
                    let blank = |b: &u8| matches!(b, 0 | b' ' | b'\t' | b'\r' | b'\n');
                    let end = raw.iter().rposition(|b| !blank(b)).map_or(0, |i| i + 1);
                    string(&raw[..end])
                }
                b'Z' => string(raw.split(|b| *b == 0).next().unwrap_or_default()),
                b'h' | b'H' => {
                    let mut hex = Vec::new();
                    for b in raw {
                        let (a, b) = if code == b'h' {
                            (b & 15, b >> 4)
                        } else {
                            (b >> 4, b & 15)
                        };
                        hex.extend(
                            [a, b].map(|d| char::from_digit(d.into(), 16).unwrap_or('0') as u8),
                        );
                    }
                    if repeat >= 0 {
                        hex.truncate(repeat as usize);
                    } else if repeat == -2 {
                        hex.truncate(1);
                    }
                    Value::bytes(hex)
                }
                _ => {
                    let (_, little, signed, float) = number_layout(code).expect("checked above");
                    let mut wide = [0u8; 8];
                    for (i, b) in raw.iter().enumerate() {
                        wide[if little { i } else { size - 1 - i }] = *b;
                    }
                    let bits = u64::from_le_bytes(wide);
                    match (float, size) {
                        (true, 4) => Value::Float(f32::from_bits(bits as u32).into()),
                        (true, _) => Value::Float(f64::from_bits(bits)),
                        _ if signed => {
                            let unused = 64 - 8 * size as u32;
                            Value::Int((bits << unused) as i64 >> unused)
                        }
                        _ => Value::Int(bits as i64),
                    }
                }
            };
            let key = match (
                name.is_empty(),
                single || matches!(code, b'a' | b'A' | b'Z' | b'h' | b'H'),
            ) {
                (true, _) => ArrayKey::Int(n),
                (false, true) => ArrayKey::from_value(&Value::bytes(name.clone())),
                (false, false) => {
                    let name = [&name[..], n.to_string().as_bytes()].concat();
                    ArrayKey::from_value(&Value::bytes(name))
                }
            };
            out.insert(key, v);
            vm.reserve_memory(c.frames, 64)?;
        }
    }
    Ok(array_value(vm, out))
}

// --- sscanf() ---

/// One conversion of a `sscanf()` format.
struct Conversion {
    code: u8,
    width: usize,
    /// Read, but not stored.
    skip: bool,
    /// From `%2$s`.
    position: Option<usize>,
    set: Vec<u8>,
    negated: bool,
}

enum Piece {
    Space,
    Literal(u8),
    Convert(Conversion),
}

fn scan_format(vm: &mut Vm, c: &mut Call, format: &[u8]) -> Result<Vec<Piece>, Fail> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < format.len() {
        let b = format[i];
        i += 1;
        if b.is_ascii_whitespace() {
            out.push(Piece::Space);
            continue;
        }
        if b != b'%' {
            out.push(Piece::Literal(b));
            continue;
        }
        let mut conv = Conversion {
            code: 0,
            width: 0,
            skip: false,
            position: None,
            set: Vec::new(),
            negated: false,
        };
        if format.get(i) == Some(&b'*') {
            conv.skip = true;
            i += 1;
        }
        let digits = format[i..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let number = std::str::from_utf8(&format[i..i + digits])
            .unwrap_or_default()
            .parse()
            .unwrap_or(0);
        if digits > 0 && format.get(i + digits) == Some(&b'$') {
            conv.position = Some(number);
            i += digits + 1;
            let digits = format[i..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let text = std::str::from_utf8(&format[i..i + digits]).unwrap_or_default();
            conv.width = text.parse().unwrap_or(0);
            i += digits;
        } else {
            conv.width = number;
            i += digits;
        }
        while matches!(format.get(i), Some(b'l' | b'h' | b'L')) {
            i += 1;
        }
        let Some(&code) = format.get(i) else {
            return Err(c.throw(vm, b"ValueError", "Bad scan conversion character \"\0\""));
        };
        i += 1;
        conv.code = code;
        match code {
            b'%' => {
                out.push(Piece::Literal(b'%'));
                continue;
            }
            b'[' => {
                if format.get(i) == Some(&b'^') {
                    conv.negated = true;
                    i += 1;
                }
                let start = i;
                while let Some(&b) = format.get(i) {
                    if b == b']' && i > start {
                        break;
                    }
                    if b == b'-' && i > start && format.get(i + 1).is_some_and(|e| *e != b']') {
                        let (from, to) = (format[i - 1], format[i + 1]);
                        conv.set.extend(from.min(to)..=from.max(to));
                        i += 1;
                    } else {
                        conv.set.push(b);
                    }
                    i += 1;
                }
                if i >= format.len() {
                    return Err(c.throw(vm, b"ValueError", "Unmatched [ in format string"));
                }
                i += 1;
            }
            b'd' | b'D' | b'i' | b'o' | b'x' | b'X' | b'u' | b'f' | b'e' | b'E' | b'g' | b's'
            | b'c' | b'n' => {}
            other => {
                let msg = format!("Bad scan conversion character \"{}\"", char::from(other));
                return Err(c.throw(vm, b"ValueError", msg));
            }
        }
        out.push(Piece::Convert(conv));
    }
    Ok(out)
}

/// Read one value; `None` if the text does not start with one.
fn scan_one(conv: &Conversion, text: &[u8], at: &mut usize) -> Option<Value> {
    if !matches!(conv.code, b'c' | b'[' | b'n') {
        while text.get(*at).is_some_and(u8::is_ascii_whitespace) {
            *at += 1;
        }
    }
    let limit = if conv.width == 0 {
        usize::MAX
    } else {
        conv.width
    };
    let rest = &text[*at..];
    let rest = &rest[..rest.len().min(limit)];
    let run = |test: &dyn Fn(u8) -> bool| rest.iter().take_while(|b| test(**b)).count();
    let taken = match conv.code {
        b's' => run(&|b| !b.is_ascii_whitespace()),
        b'c' => conv.width.max(1).min(rest.len()),
        b'[' => run(&|b| conv.set.contains(&b) != conv.negated),
        b'f' | b'e' | b'E' | b'g' => {
            let mut n = usize::from(matches!(rest.first(), Some(b'+' | b'-')));
            let digits = |from: usize| {
                rest[from..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count()
            };
            let whole = digits(n);
            n += whole;
            let mut fraction = 0;
            if rest.get(n) == Some(&b'.') {
                fraction = digits(n + 1);
                n += 1 + fraction;
            }
            if whole + fraction == 0 {
                return None;
            }
            if matches!(rest.get(n), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(rest.get(n + 1), Some(b'+' | b'-')));
                if n + 1 + sign <= rest.len() {
                    let exp = digits(n + 1 + sign);
                    if exp > 0 {
                        n += 1 + sign + exp;
                    }
                }
            }
            let f = std::str::from_utf8(&rest[..n]).ok()?.parse().ok()?;
            *at += n;
            return Some(Value::Float(f));
        }
        _ => {
            let sign = usize::from(matches!(rest.first(), Some(b'+' | b'-')));
            let mut start = sign;
            let hex = matches!(rest.get(start..start + 2), Some(b"0x" | b"0X"));
            let base = match conv.code {
                b'x' | b'X' => 16,
                b'o' => 8,
                b'i' if hex => 16,
                b'i' if rest.get(start) == Some(&b'0') => 8,
                _ => 10,
            };
            if base == 16 && hex {
                start += 2;
            }
            let digit = |b: &&u8| char::from(**b).is_digit(base);
            let digits = rest[start..].iter().take_while(digit).count();
            if digits == 0 {
                return None;
            }
            let text = std::str::from_utf8(&rest[start..start + digits]).ok()?;
            let n = i64::from_str_radix(text, base).unwrap_or(i64::MAX);
            *at += start + digits;
            return Some(Value::Int(if rest[0] == b'-' {
                n.wrapping_neg()
            } else {
                n
            }));
        }
    };
    if taken == 0 {
        return None;
    }
    *at += taken;
    Some(string(&rest[..taken]))
}

fn sscanf(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (text, format) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    let pieces = scan_format(vm, c, &format)?;
    let vars = c.args.len() - 2;
    let stored = pieces
        .iter()
        .filter(|p| matches!(p, Piece::Convert(conv) if !conv.skip))
        .count();
    if vars > 0 && vars != stored {
        let msg = if vars < stored {
            "Different numbers of variable names and field specifiers"
        } else {
            "Variable is not assigned by any conversion specifiers"
        };
        return Err(c.throw(vm, b"ValueError", msg));
    }
    let mut results: Vec<Value> = vec![Value::Null; stored];
    let (mut at, mut next, mut done) = (0, 0, 0i64);
    let mut ended = false;
    for piece in &pieces {
        match piece {
            Piece::Space => {
                while text.get(at).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
            }
            Piece::Literal(b) => {
                if at >= text.len() {
                    ended = true;
                    break;
                }
                if text[at] != *b {
                    break;
                }
                at += 1;
            }
            Piece::Convert(conv) => {
                let slot = conv.position.map_or(next, |p| p.saturating_sub(1));
                if conv.code == b'n' {
                    if !conv.skip {
                        results[slot] = Value::Int(at as i64);
                        next += 1;
                        done += 1;
                    }
                    continue;
                }
                if at >= text.len() {
                    ended = true;
                    break;
                }
                let Some(v) = scan_one(conv, &text, &mut at) else {
                    ended = at >= text.len();
                    break;
                };
                if !conv.skip {
                    let Some(place) = results.get_mut(slot) else {
                        return Err(c.throw(
                            vm,
                            b"ValueError",
                            "\"%n$\" argument index out of range",
                        ));
                    };
                    *place = v;
                    next += 1;
                    done += 1;
                }
            }
        }
    }
    let nothing = ended && done == 0;
    if vars > 0 {
        for (i, v) in results.into_iter().enumerate() {
            if !matches!(v, Value::Null) {
                c.assign(vm, i + 2, v);
            }
        }
        return Ok(Value::Int(if nothing { -1 } else { done }));
    }
    if nothing {
        return Ok(Value::Int(-1));
    }
    let mut out = PhpArray::new();
    for v in results {
        out.push(v);
    }
    Ok(array_value(vm, out))
}

// --- Text encodings ---

fn quoted_printable(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut column = 0;
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        if b == b'\r' && text.get(i + 1) == Some(&b'\n') {
            out.extend_from_slice(b"\r\n");
            i += 2;
            column = 0;
            continue;
        }
        let blank_at_end = b == b' ' && text.get(i + 1) == Some(&b'\r');
        let encoded = b.is_ascii_control() || b == b'=' || b >= 0x80 || blank_at_end;
        let mut width = 1;
        if encoded {
            width = 3;
            // A UTF-8 sequence stays on one line.
            width += 3 * match b {
                0xc0..=0xdf => 1,
                0xe0..=0xef => 2,
                0xf0..=0xf4 => 3,
                _ => 0,
            };
        }
        if column + width > 75 {
            out.extend_from_slice(b"=\r\n");
            column = 0;
        }
        if encoded {
            out.extend(format!("={b:02X}").into_bytes());
            column += 3;
        } else {
            out.push(b);
            column += 1;
        }
        i += 1;
    }
    out
}

fn from_quoted_printable(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if text[i] != b'=' {
            out.push(text[i]);
            i += 1;
            continue;
        }
        let hex = |at: usize| text.get(at).and_then(|b| char::from(*b).to_digit(16));
        if let (Some(a), Some(b)) = (hex(i + 1), hex(i + 2)) {
            out.push((a << 4 | b) as u8);
            i += 3;
            continue;
        }
        // A soft line break, possibly after blanks.
        let blanks = text[i + 1..]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        let end = i + 1 + blanks;
        i = match text.get(end) {
            None => end,
            Some(b'\r') if text.get(end + 1) == Some(&b'\n') => end + 2,
            Some(b'\r' | b'\n') => end + 1,
            Some(_) => {
                out.push(b'=');
                i + 1
            }
        };
    }
    out
}

fn uuencode(text: &[u8]) -> Vec<u8> {
    let digit = |d: u8| if d == 0 { b'`' } else { d + b' ' };
    let mut out = Vec::new();
    for line in text.chunks(45) {
        out.push(digit(line.len() as u8));
        for chunk in line.chunks(3) {
            let at = |i: usize| *chunk.get(i).unwrap_or(&0);
            let word = [
                at(0) >> 2,
                (at(0) & 3) << 4 | at(1) >> 4,
                (at(1) & 15) << 2 | at(2) >> 6,
                at(2) & 63,
            ];
            out.extend(word.map(digit));
        }
        out.push(b'\n');
    }
    if !text.is_empty() {
        out.extend_from_slice(b"`\n");
    }
    out
}

fn uudecode(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for line in text.split(|b| *b == b'\n') {
        let Some((&len, body)) = line.split_first() else {
            break;
        };
        let len = usize::from(len.wrapping_sub(b' ') & 63);
        if len == 0 {
            break;
        }
        let mut bytes = Vec::new();
        for chunk in body.chunks(4) {
            let at = |i: usize| chunk.get(i).map_or(0, |b| b.wrapping_sub(b' ') & 63);
            bytes.extend([
                at(0) << 2 | at(1) >> 4,
                at(1) << 4 | at(2) >> 2,
                at(2) << 6 | at(3),
            ]);
        }
        out.extend_from_slice(bytes.get(..len)?);
    }
    Some(out)
}
