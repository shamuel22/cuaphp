//! Built-ins on plain values: extremes, integer conversion, version numbers.

use crate::native::string;
use std::cmp::Ordering;

use crate::native::{Call, NativeDecl, NativeResult};
use crate::value::{Value, given_type_name};
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("php_uname(string $mode = \"a\")", php_uname),
    ("phpversion(?string $extension = null)", phpversion),
    ("function_exists(string $function)", function_exists),
    ("max(mixed $value, mixed ...$values)", |vm, c| {
        extreme(vm, c, Ordering::Greater)
    }),
    ("min(mixed $value, mixed ...$values)", |vm, c| {
        extreme(vm, c, Ordering::Less)
    }),
    ("intval(mixed $value, int $base = 10)", intval),
    (
        "version_compare(string $version1, string $version2, ?string $operator = null)",
        version_compare,
    ),
    ("ctype_alnum(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_alphanumeric())
    }),
    ("ctype_alpha(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_alphabetic())
    }),
    ("ctype_cntrl(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_control())
    }),
    ("ctype_digit(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_digit())
    }),
    ("ctype_graph(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_graphic())
    }),
    ("ctype_lower(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_lowercase())
    }),
    ("ctype_print(mixed $text)", |vm, c| {
        ctype(vm, c, |b| matches!(b, b' '..=b'~'))
    }),
    ("ctype_punct(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_punctuation())
    }),
    ("ctype_space(mixed $text)", |vm, c| {
        ctype(vm, c, |b| matches!(b, b' ' | 9..=13))
    }),
    ("ctype_upper(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_uppercase())
    }),
    ("ctype_xdigit(mixed $text)", |vm, c| {
        ctype(vm, c, |b| b.is_ascii_hexdigit())
    }),
];

/// First argument, or element of the only argument, that no other one exceeds in direction `want`.
fn extreme(vm: &mut Vm, c: &mut Call, want: Ordering) -> NativeResult {
    let values: Vec<Value> = if c.args.len() > 1 {
        c.args.clone()
    } else {
        let Value::Array(id) = vm.heap.deref_value(&c.args[0]) else {
            let given = given_type_name(&c.args[0], &vm.heap);
            let msg = format!(
                "{}(): Argument #1 ($value) must be of type array, {given} given",
                c.name
            );
            return Err(c.throw(vm, b"TypeError", msg));
        };
        let entries = vm.heap.array(*id).raw_entries();
        entries.iter().flatten().map(|(_, v)| v.clone()).collect()
    };
    let mut values = values.iter();
    let Some(mut best) = values.next() else {
        return Err(c.value_error(vm, 0, "value", "must contain at least one element"));
    };
    for v in values {
        if v.php_cmp(best, &vm.heap) == Some(want) {
            best = v;
        }
    }
    let best = best.clone();
    vm.finish_compare(c.frames)?;
    Ok(vm.heap.clone_deref(&best))
}

fn php_uname(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mode = if c.given(0) {
        c.text(0)
    } else {
        "a".to_string()
    };
    // The kernel's own words, without a library call.
    let read = |name: &str| {
        let text = std::fs::read_to_string(format!("/proc/sys/kernel/{name}"));
        text.map_or_else(|_| "unknown".to_string(), |t| t.trim().to_string())
    };
    let field = |c| match c {
        's' => read("ostype"),
        'n' => read("hostname"),
        'r' => read("osrelease"),
        'v' => read("version"),
        _ => std::env::consts::ARCH.to_string(),
    };
    match mode.as_str() {
        "a" => Ok(string(
            ["s", "n", "r", "v", "m"]
                .map(|m| field(m.chars().next().unwrap_or('m')))
                .join(" "),
        )),
        "s" | "n" | "r" | "v" | "m" => Ok(string(field(mode.chars().next().unwrap_or('m')))),
        _ => {
            let what = "must be one of \"a\", \"m\", \"n\", \"r\", \"s\", or \"v\"";
            Err(c.value_error(vm, 0, "mode", what))
        }
    }
}

fn phpversion(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let _ = &vm;
    let known = !c.has(0) || {
        let name = c.text(0);
        crate::phpinfo::extension_names().any(|n| n.eq_ignore_ascii_case(&name))
    };
    Ok(if known {
        string("8.5.14")
    } else {
        Value::Bool(false)
    })
}

fn function_exists(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.bytes(0).to_ascii_lowercase();
    let name = name.strip_prefix(b"\\").unwrap_or(&name);
    // Names with two underscores are the engine's own helpers.
    let found = vm.user_function(name).is_some()
        || !name.starts_with(b"__") && crate::stdlib::is_builtin_function(name);
    Ok(Value::Bool(found))
}

fn intval(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let base = c.int(1, 10);
    if base == 10 || !matches!(c.args[0], Value::Bytes(_)) {
        return Ok(Value::Int(c.args[0].to_int(&vm.heap)));
    }
    Ok(Value::Int(parse_int(c.bytes(0), base)))
}

/// Integer at the start of `text`, saturating. Base 0 tells the base by the prefix.
fn parse_int(text: &[u8], base: i64) -> i64 {
    let mut rest = text.trim_ascii_start();
    let negative = rest.first() == Some(&b'-');
    if matches!(rest.first(), Some(b'-' | b'+')) {
        rest = &rest[1..];
    }
    let prefix = match rest {
        [b'0', b'x' | b'X', ..] => Some((16, 2)),
        [b'0', b'b' | b'B', ..] => Some((2, 2)),
        [b'0', b'o' | b'O', ..] => Some((8, 2)),
        [b'0', ..] if base == 0 => Some((8, 0)),
        _ => None,
    };
    let base = match prefix {
        Some((b, skip)) if base == 0 || base == b => {
            rest = &rest[skip..];
            b
        }
        _ if base == 0 => 10,
        _ => base,
    };
    if !(2..=36).contains(&base) {
        return 0;
    }
    let mut n: i64 = 0;
    for b in rest {
        let Some(digit) = (*b as char).to_digit(base as u32) else {
            break;
        };
        // Accumulated as a negative number, which has the wider range.
        n = n.saturating_mul(base).saturating_sub(i64::from(digit));
    }
    if negative { n } else { n.saturating_neg() }
}

/// Parts of a version: runs of digits and runs of letters; anything else separates them.
fn version_parts(version: &[u8]) -> Vec<&[u8]> {
    version
        .chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit() && is_part(*a) == is_part(*b))
        .filter(|part| is_part(part[0]))
        .collect()
}

fn is_part(b: u8) -> bool {
    !matches!(b, b'-' | b'_' | b'+' | b'.')
}

/// Rank of a part: `other < dev < alpha < beta < RC < number < patch level`.
fn rank(part: &[u8]) -> i32 {
    const FORMS: [(&[u8], i32); 8] = [
        (b"dev", 0),
        (b"alpha", 1),
        (b"beta", 2),
        (b"RC", 3),
        (b"rc", 3),
        (b"pl", 5),
        (b"a", 1),
        (b"b", 2),
    ];
    if part[0].is_ascii_digit() {
        return 4;
    }
    if part == b"p" {
        return 5;
    }
    FORMS
        .iter()
        .find(|(form, _)| part.starts_with(form))
        .map_or(-1, |(_, rank)| *rank)
}

fn compare_versions(a: &[u8], b: &[u8]) -> Ordering {
    let (a, b) = (version_parts(a), version_parts(b));
    for (x, y) in a.iter().zip(&b) {
        let order = if x[0].is_ascii_digit() && y[0].is_ascii_digit() {
            let trim = |n: &[u8]| {
                let zeros = n.iter().take_while(|d| **d == b'0').count();
                (n.len() - zeros, n[zeros..].to_vec())
            };
            trim(x).cmp(&trim(y))
        } else {
            rank(x).cmp(&rank(y))
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    // A longer version is newer if it goes on with a number, and older if with "beta" and such.
    let beyond = |rest: Option<&&[u8]>| {
        rest.map_or(Ordering::Equal, |part| match rank(part) {
            4 => Ordering::Greater,
            r => r.cmp(&4),
        })
    };
    beyond(a.get(b.len())).then(beyond(b.get(a.len())).reverse())
}

fn version_compare(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let order = compare_versions(c.bytes(0), c.bytes(1));
    if !c.given(2) {
        return Ok(Value::Int(order as i64));
    }
    let holds = match c.bytes(2) {
        b"<" | b"lt" => order.is_lt(),
        b"<=" | b"le" => order.is_le(),
        b">" | b"gt" => order.is_gt(),
        b">=" | b"ge" => order.is_ge(),
        b"==" | b"eq" => order.is_eq(),
        b"!=" | b"<>" | b"ne" => order.is_ne(),
        _ => {
            return Err(c.value_error(vm, 2, "operator", "must be a valid comparison operator"));
        }
    };
    Ok(Value::Bool(holds))
}

fn ctype(vm: &mut Vm, c: &mut Call, wanted: fn(u8) -> bool) -> NativeResult {
    if let Value::Bytes(text) = &c.args[0] {
        return Ok(Value::Bool(
            !text.is_empty() && text.iter().all(|b| wanted(*b)),
        ));
    }
    let given = given_type_name(&c.args[0], &vm.heap);
    let msg = format!(
        "{}(): Argument of type {given} will be interpreted as string in the future",
        c.name
    );
    c.raise(vm, crate::vm::E_DEPRECATED, msg);
    let Value::Int(n) = c.args[0] else {
        return Ok(Value::Bool(false));
    };
    // Small numbers are the codes of characters; -128 to -1 are those of signed bytes.
    Ok(Value::Bool(match n {
        0..=255 => wanted(n as u8),
        -128..=-1 => wanted((n + 256) as u8),
        n => n.to_string().bytes().all(wanted),
    }))
}
