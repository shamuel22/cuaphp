//! `printf()` and its relatives.

use crate::native::{Call, Fail, NativeDecl, NativeResult};
use crate::value::{Value, format_php_float_repr, format_significant};
use crate::vm::Vm;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("sprintf(string $format, mixed ...$values)", |vm, c| Ok(Value::bytes(rest(vm, c, 0)?))),
    ("vsprintf(string $format, array $values)", |vm, c| Ok(Value::bytes(listed(vm, c, 0)?))),
    ("printf(string $format, mixed ...$values)", |vm, c| {
        let out = rest(vm, c, 0)?;
        c.write(vm, &out)?;
        Ok(Value::Int(out.len() as i64))
    }),
    ("vprintf(string $format, array $values)", |vm, c| {
        let out = listed(vm, c, 0)?;
        c.write(vm, &out)?;
        Ok(Value::Int(out.len() as i64))
    }),
    ("fprintf(mixed $stream, string $format, mixed ...$values)", |vm, c| {
        let out = rest(vm, c, 1)?;
        put(vm, c, out)
    }),
    ("vfprintf(mixed $stream, string $format, array $values)", |vm, c| {
        let out = listed(vm, c, 1)?;
        put(vm, c, out)
    }),
];

fn put(vm: &mut Vm, c: &mut Call, out: Vec<u8>) -> NativeResult {
    let n = out.len() as i64;
    vm.heap.retain_value(&c.args[0]);
    let written = c.invoke(
        vm,
        &Value::bytes(b"fwrite".to_vec()),
        vec![c.args[0].clone(), Value::bytes(out)],
    )?;
    Ok(if matches!(written, Value::Bool(false)) {
        written
    } else {
        Value::Int(n)
    })
}

/// Format with the arguments after the format string at `at`.
fn rest(vm: &mut Vm, c: &mut Call, at: usize) -> Result<Vec<u8>, Fail> {
    let args = c.args[at + 1..].to_vec();
    format(vm, c, at, &args, at as i64 + 1)
}

/// Format with the array after the format string at `at`.
fn listed(vm: &mut Vm, c: &mut Call, at: usize) -> Result<Vec<u8>, Fail> {
    let Value::Array(id) = c.args[at + 1] else {
        return Ok(Vec::new());
    };
    let live = vm.heap.array(id).raw_entries().iter().flatten();
    let args: Vec<Value> = live.map(|(_, v)| v.clone()).collect();
    format(vm, c, at, &args, -1)
}

struct Reader<'a> {
    fmt: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> u8 {
        self.fmt.get(self.at).copied().unwrap_or(0)
    }

    /// Digits as an `int`, or `None` if they exceed it.
    fn number(&mut self) -> Option<usize> {
        let mut n = 0usize;
        while self.peek().is_ascii_digit() {
            n = n
                .saturating_mul(10)
                .saturating_add(usize::from(self.peek() - b'0'));
            self.at += 1;
        }
        (n < i32::MAX as usize).then_some(n)
    }

    /// `n$`, as an index.
    fn position(&mut self) -> Result<Option<usize>, String> {
        let digits = self.fmt[self.at..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits == 0 || self.fmt.get(self.at + digits) != Some(&b'$') {
            return Ok(None);
        }
        let n = self.number();
        self.at += 1;
        match n {
            Some(n) if n > 0 => Ok(Some(n - 1)),
            _ => Err(format!(
                "Argument number specifier must be greater than zero and less than {}",
                i32::MAX
            )),
        }
    }
}

struct Pad {
    width: usize,
    with: u8,
    left: bool,
}

/// Append with padding. Zeros go between the sign and the digits.
fn append(out: &mut Vec<u8>, text: &[u8], pad: &Pad, number: bool) {
    let missing = pad.width.saturating_sub(text.len());
    if pad.left {
        out.extend_from_slice(text);
        out.resize(out.len() + missing, pad.with);
        return;
    }
    let sign = number && pad.with == b'0' && matches!(text.first(), Some(b'-' | b'+'));
    let (sign, digits) = text.split_at(usize::from(sign));
    out.extend_from_slice(sign);
    out.resize(out.len() + missing, pad.with);
    out.extend_from_slice(digits);
}

fn format(
    vm: &mut Vm,
    c: &mut Call,
    at: usize,
    args: &[Value],
    extra: i64,
) -> Result<Vec<u8>, Fail> {
    let fmt = c.bytes(at).to_vec();
    let mut r = Reader { fmt: &fmt, at: 0 };
    let mut out = Vec::with_capacity(fmt.len());
    let mut next = 0;
    let mut missing: Option<usize> = None;
    let bad = |vm: &mut Vm, c: &Call, msg: String| Err(c.throw(vm, b"ValueError", msg));
    while r.at < fmt.len() {
        if fmt[r.at] != b'%' {
            out.push(fmt[r.at]);
            r.at += 1;
            continue;
        }
        r.at += 1;
        if r.peek() == b'%' {
            out.push(b'%');
            r.at += 1;
            continue;
        }
        let mut pad = Pad {
            width: 0,
            with: b' ',
            left: false,
        };
        let (mut plus, mut precision, mut index) = (false, None::<i64>, None);
        if !r.peek().is_ascii_alphabetic() {
            index = match r.position() {
                Ok(i) => i,
                Err(msg) => return bad(vm, c, msg),
            };
            loop {
                match r.peek() {
                    b @ (b' ' | b'0') => pad.with = b,
                    b'-' => pad.left = true,
                    b'+' => plus = true,
                    b'\'' => {
                        if r.at + 1 >= fmt.len() {
                            return bad(vm, c, "Missing padding character".into());
                        }
                        r.at += 1;
                        pad.with = r.peek();
                    }
                    _ => break,
                }
                r.at += 1;
            }
            let mut star = |vm: &mut Vm,
                            c: &Call,
                            r: &mut Reader,
                            what: &str,
                            min: i64|
             -> Result<Option<i64>, Fail> {
                r.at += 1;
                let i = match r.position() {
                    Ok(i) => i,
                    Err(msg) => return Err(c.throw(vm, b"ValueError", msg)),
                };
                let i = i.unwrap_or_else(|| {
                    next += 1;
                    next - 1
                });
                match args.get(i).map(|v| vm.heap.deref_value(v)) {
                    None => {
                        missing = missing.max(Some(i));
                        Ok(None)
                    }
                    Some(Value::Int(n)) if (min..=i64::from(i32::MAX)).contains(n) => Ok(Some(*n)),
                    Some(Value::Int(_)) => {
                        let msg = format!("{what} must be between {min} and {}", i32::MAX);
                        Err(c.throw(vm, b"ValueError", msg))
                    }
                    Some(_) => {
                        Err(c.throw(vm, b"ValueError", format!("{what} must be an integer")))
                    }
                }
            };
            if r.peek() == b'*' {
                match star(vm, c, &mut r, "Width", 0)? {
                    Some(n) => pad.width = n as usize,
                    None => continue,
                }
            } else if r.peek().is_ascii_digit() {
                match r.number() {
                    Some(n) => pad.width = n,
                    None => return bad(vm, c, format!("Width must be between 0 and {}", i32::MAX)),
                }
            }
            if r.peek() == b'.' {
                r.at += 1;
                if r.peek() == b'*' {
                    match star(vm, c, &mut r, "Precision", -1)? {
                        Some(n) => precision = Some(n),
                        None => continue,
                    }
                } else {
                    match r.number() {
                        Some(n) => precision = Some(n as i64),
                        None => {
                            return bad(
                                vm,
                                c,
                                format!("Precision must be between 0 and {}", i32::MAX),
                            );
                        }
                    }
                }
            }
        }
        if r.peek() == b'l' {
            r.at += 1;
        }
        let kind = r.peek();
        let ended = r.at >= fmt.len();
        let index = index.unwrap_or_else(|| {
            next += 1;
            next - 1
        });
        let Some(arg) = args.get(index) else {
            missing = missing.max(Some(index));
            r.at += usize::from(!ended);
            continue;
        };
        r.at += 1;
        if precision == Some(-1) && !matches!(kind, b'g' | b'G' | b'h' | b'H') {
            return bad(
                vm,
                c,
                "Precision -1 is only supported for %g, %G, %h and %H".into(),
            );
        }
        vm.reserve_memory(c.frames, out.len() + pad.width)?;
        let int = |vm: &Vm| arg.to_int(&vm.heap);
        match kind {
            b's' => {
                let v = vm.heap.clone_deref(arg);
                let mut text = vm.stringify(c.frames, v, c.host)?;
                if let Some(n) = precision {
                    text.truncate(n as usize);
                }
                append(&mut out, &text, &pad, false);
            }
            b'd' => {
                let n = int(vm);
                let text = if plus && n >= 0 {
                    format!("+{n}")
                } else {
                    n.to_string()
                };
                append(&mut out, text.as_bytes(), &pad, true);
            }
            b'u' => append(
                &mut out,
                (int(vm) as u64).to_string().as_bytes(),
                &pad,
                false,
            ),
            b'x' => append(&mut out, format!("{:x}", int(vm)).as_bytes(), &pad, false),
            b'X' => append(&mut out, format!("{:X}", int(vm)).as_bytes(), &pad, false),
            b'o' => append(&mut out, format!("{:o}", int(vm)).as_bytes(), &pad, false),
            b'b' => append(&mut out, format!("{:b}", int(vm)).as_bytes(), &pad, false),
            b'c' => out.push(int(vm) as u8),
            b'%' => out.push(b'%'),
            b'e' | b'E' | b'f' | b'F' | b'g' | b'G' | b'h' | b'H' => {
                let mut precision = precision;
                if precision > Some(53) {
                    c.raise(
                        vm,
                        crate::vm::E_NOTICE,
                        format!("{}(): Requested precision of {} digits was truncated to PHP maximum of 53 digits", c.name, precision.unwrap_or(0)),
                    );
                    precision = Some(53);
                }
                let f = arg.to_float(&vm.heap);
                let text = float(f, kind, precision, plus);
                append(&mut out, text.as_bytes(), &pad, f.is_finite());
            }
            0 if ended => return bad(vm, c, "Missing format specifier at end of string".into()),
            other => {
                return bad(
                    vm,
                    c,
                    format!("Unknown format specifier \"{}\"", other as char),
                );
            }
        }
    }
    if let Some(i) = missing {
        if extra < 0 {
            let msg = format!(
                "The arguments array must contain {} items, {} given",
                i + 1,
                args.len()
            );
            return bad(vm, c, msg);
        }
        let msg = format!(
            "{} arguments are required, {} given",
            i as i64 + 1 + extra,
            args.len() as i64 + extra
        );
        return Err(c.throw(vm, b"ArgumentCountError", msg));
    }
    Ok(out)
}

fn float(f: f64, kind: u8, precision: Option<i64>, plus: bool) -> String {
    let signed = |text: String| {
        if plus && !text.starts_with('-') {
            format!("+{text}")
        } else {
            text
        }
    };
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f < 0.0 {
            "-Inf".into()
        } else if plus {
            "+Inf".into()
        } else {
            "Inf".into()
        };
    }
    let places = precision.unwrap_or(6).max(0) as usize;
    signed(match kind {
        b'f' | b'F' => {
            // PHP rounds before formatting.
            let f = crate::ext_math::round_to(f, places as i32, crate::ext_math::Rounding::HalfUp);
            let text = format!("{f:.places$}");
            match text.strip_prefix('-') {
                Some(t) if t.bytes().all(|b| matches!(b, b'0' | b'.')) => format!("-{t}"),
                _ => text,
            }
        }
        b'e' | b'E' => {
            let text = format!("{f:.places$e}");
            let (digits, exp) = text.split_once('e').unwrap_or((&text, "0"));
            let exp: i32 = exp.parse().unwrap_or(0);
            let e = if kind == b'E' { 'E' } else { 'e' };
            format!("{digits}{e}{exp:+}")
        }
        _ => {
            let text = match precision {
                Some(-1) => format_php_float_repr(f),
                p => format_significant(f, p.unwrap_or(6).max(1) as usize),
            };
            if kind.is_ascii_lowercase() {
                text.replace('E', "e")
            } else {
                text
            }
        }
    })
}
