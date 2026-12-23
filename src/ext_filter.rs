//! `ext-filter`: validation and clean-up of strings.

use std::net::IpAddr;

use crate::heap::{ArrayKey, PhpArray};
use crate::native::{
    Call, Fail, MAX_NESTING, NativeDecl, NativeResult, TOO_NESTED, array_value, string,
};
use crate::value::Value;
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "filter_var(mixed $value, int $filter = FILTER_DEFAULT, array|int $options = 0)",
        filter_var,
    ),
    (
        "filter_var_array(array $array, array|int $options = FILTER_DEFAULT, bool $add_empty = true)",
        filter_var_array,
    ),
    ("filter_list()", |vm, _| {
        let mut out = PhpArray::new();
        for (name, _) in FILTERS {
            out.push(string(*name));
        }
        Ok(array_value(vm, out))
    }),
    ("filter_id(string $name)", |_, c| {
        let known = FILTERS
            .iter()
            .find(|(name, _)| name.as_bytes() == c.bytes(0));
        Ok(known.map_or(Value::Bool(false), |(_, id)| Value::Int(*id)))
    }),
];

const FILTERS: &[(&str, i64)] = &[
    ("int", INT),
    ("boolean", BOOL),
    ("float", FLOAT),
    ("validate_regexp", REGEXP),
    ("validate_domain", DOMAIN),
    ("validate_url", URL),
    ("validate_email", EMAIL),
    ("validate_ip", IP),
    ("validate_mac", MAC),
    ("string", STRIP),
    ("stripped", STRIP),
    ("encoded", ENCODED),
    ("special_chars", SPECIAL_CHARS),
    ("full_special_chars", FULL_SPECIAL_CHARS),
    ("unsafe_raw", RAW),
    ("email", CLEAN_EMAIL),
    ("url", CLEAN_URL),
    ("number_int", CLEAN_INT),
    ("number_float", CLEAN_FLOAT),
    ("add_slashes", ADD_SLASHES),
    ("callback", CALLBACK),
];

const INT: i64 = 257;
const BOOL: i64 = 258;
const FLOAT: i64 = 259;
const REGEXP: i64 = 272;
const URL: i64 = 273;
const EMAIL: i64 = 274;
const IP: i64 = 275;
const MAC: i64 = 276;
const DOMAIN: i64 = 277;
const STRIP: i64 = 513;
const ENCODED: i64 = 514;
const SPECIAL_CHARS: i64 = 515;
const RAW: i64 = 516;
const CLEAN_EMAIL: i64 = 517;
const CLEAN_URL: i64 = 518;
const CLEAN_INT: i64 = 519;
const CLEAN_FLOAT: i64 = 520;
const FULL_SPECIAL_CHARS: i64 = 522;
const ADD_SLASHES: i64 = 523;
const CALLBACK: i64 = 1024;

const ALLOW_OCTAL: i64 = 1;
const ALLOW_HEX: i64 = 2;
const STRIP_LOW: i64 = 4;
const STRIP_HIGH: i64 = 8;
const ENCODE_LOW: i64 = 16;
const ENCODE_HIGH: i64 = 32;
const ENCODE_AMP: i64 = 64;
const NO_ENCODE_QUOTES: i64 = 128;
const EMPTY_STRING_NULL: i64 = 256;
const STRIP_BACKTICK: i64 = 512;
const ALLOW_FRACTION: i64 = 4096;
const ALLOW_THOUSAND: i64 = 8192;
const ALLOW_SCIENTIFIC: i64 = 16384;
const PATH_REQUIRED: i64 = 1 << 18;
const QUERY_REQUIRED: i64 = 1 << 19;
/// `FILTER_FLAG_IPV4`, `FILTER_FLAG_HOSTNAME`, and `FILTER_FLAG_EMAIL_UNICODE`.
const IPV4: i64 = 1 << 20;
const IPV6: i64 = 1 << 21;
const NO_RES_RANGE: i64 = 1 << 22;
const NO_PRIV_RANGE: i64 = 1 << 23;
const REQUIRE_ARRAY: i64 = 1 << 24;
const REQUIRE_SCALAR: i64 = 1 << 25;
const FORCE_ARRAY: i64 = 1 << 26;
const NULL_ON_FAILURE: i64 = 1 << 27;
const THROW_ON_FAILURE: i64 = 1 << 28;
const GLOBAL_RANGE: i64 = 1 << 29;

/// One filter with its settings. The options are borrowed from the call's arguments.
struct Rule {
    filter: i64,
    flags: i64,
    options: Option<Value>,
}

impl Rule {
    fn has(&self, flag: i64) -> bool {
        self.flags & flag != 0
    }

    fn option(&self, vm: &Vm, name: &str) -> Option<Value> {
        let Some(Value::Array(id)) = self.options else {
            return None;
        };
        let v = vm.heap.array(id).get(&ArrayKey::Bytes(name.into()))?;
        Some(vm.heap.deref_value(v).clone())
    }
}

/// A filter, flags, or an array with `filter`, `flags`, and `options`, as a rule.
fn rule_of(vm: &Vm, filter: i64, spec: &Value) -> Rule {
    let mut rule = Rule {
        filter,
        flags: 0,
        options: None,
    };
    match vm.heap.deref_value(spec) {
        Value::Array(id) => {
            let arr = vm.heap.array(*id);
            let get = |name: &str| {
                let v = arr.get(&ArrayKey::Bytes(name.into()))?;
                Some(vm.heap.deref_value(v).clone())
            };
            if let Some(f) = get("filter") {
                rule.filter = f.to_int(&vm.heap);
            }
            rule.flags = get("flags").map_or(0, |f| f.to_int(&vm.heap));
            rule.options = get("options");
        }
        v => rule.flags = v.to_int(&vm.heap),
    }
    rule
}

fn filter_var(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let spec = if c.has(2) {
        c.args[2].clone()
    } else {
        Value::Int(0)
    };
    let rule = rule_of(vm, c.int(1, RAW), &spec);
    if rule.has(NULL_ON_FAILURE) && rule.has(THROW_ON_FAILURE) {
        let what = "cannot use both FILTER_NULL_ON_FAILURE and FILTER_THROW_ON_FAILURE";
        return Err(c.value_error(vm, 2, "options", what));
    }
    let value = c.args[0].clone();
    apply(vm, c, &value, &rule)
}

fn filter_var_array(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Value::Array(input) = c.args[0] else {
        return Ok(Value::Null);
    };
    let entries = |vm: &Vm, id| -> Vec<(ArrayKey, Value)> {
        let entries = vm.heap.array(id).raw_entries().iter().flatten();
        entries.cloned().collect()
    };
    let specs = match c.args.get(1) {
        Some(Value::Array(id)) => entries(vm, *id),
        _ => {
            let rule = Value::Int(c.int(1, RAW));
            let input = entries(vm, input);
            input.into_iter().map(|(k, _)| (k, rule.clone())).collect()
        }
    };
    let add_empty = c.boolean(2, true);
    let mut out = PhpArray::new();
    for (key, spec) in specs {
        let problem = match &key {
            ArrayKey::Int(_) => "must contain only string keys",
            ArrayKey::Bytes(b) if b.is_empty() => "cannot contain empty keys",
            ArrayKey::Bytes(_) => "",
        };
        let result = if !problem.is_empty() && matches!(c.args.get(1), Some(Value::Array(_))) {
            Err(c.value_error(vm, 1, "options", problem))
        } else if let Some(v) = vm.heap.array(input).get(&key).cloned() {
            let rule = match vm.heap.deref_value(&spec) {
                Value::Array(_) => rule_of(vm, RAW, &spec),
                v => Rule {
                    filter: v.to_int(&vm.heap),
                    flags: 0,
                    options: None,
                },
            };
            apply(vm, c, &v, &rule)
        } else if add_empty {
            Ok(Value::Null)
        } else {
            continue;
        };
        match result {
            Ok(v) => {
                out.insert(key, v);
            }
            Err(fail) => {
                let done = array_value(vm, out);
                vm.heap.release_value(&done);
                return Err(fail);
            }
        }
    }
    Ok(array_value(vm, out))
}

/// Filter a value, or each element of an array if the flags allow one.
fn apply(vm: &mut Vm, c: &mut Call, value: &Value, rule: &Rule) -> NativeResult {
    let value = vm.heap.deref_value(value).clone();
    let wants_array = rule.has(REQUIRE_ARRAY) || rule.has(FORCE_ARRAY);
    if let Value::Array(id) = value {
        if !wants_array && (rule.filter != CALLBACK || rule.has(REQUIRE_SCALAR)) {
            return failure(vm, c, rule, "array");
        }
        return elements(vm, c, id, rule, &mut Vec::new());
    }
    if rule.has(REQUIRE_ARRAY) {
        return failure(vm, c, rule, "scalar");
    }
    let result = one(vm, c, &value, rule)?;
    if !rule.has(FORCE_ARRAY) {
        return Ok(result);
    }
    let mut out = PhpArray::new();
    out.push(result);
    Ok(array_value(vm, out))
}

fn elements(
    vm: &mut Vm,
    c: &mut Call,
    id: crate::heap::ArrayId,
    rule: &Rule,
    path: &mut Vec<crate::heap::ArrayId>,
) -> NativeResult {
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
    for (key, value) in entries {
        let result = match vm.heap.deref_value(&value).clone() {
            Value::Array(inner) if path.contains(&inner) => {
                vm.heap.retain_array(inner);
                Ok(Value::Array(inner))
            }
            Value::Array(inner) => elements(vm, c, inner, rule, path),
            v => one(vm, c, &v, rule),
        };
        match result {
            Ok(v) => {
                out.insert(key, v);
            }
            Err(fail) => {
                let done = array_value(vm, out);
                vm.heap.release_value(&done);
                return Err(fail);
            }
        }
    }
    path.pop();
    Ok(array_value(vm, out))
}

/// Result for a value that does not pass.
fn failure(vm: &mut Vm, c: &mut Call, rule: &Rule, shown: &str) -> NativeResult {
    if let Some(v) = rule.option(vm, "default") {
        vm.heap.retain_value(&v);
        return Ok(v);
    }
    if rule.has(THROW_ON_FAILURE) {
        let known = FILTERS.iter().find(|(_, id)| *id == rule.filter);
        let name = known.map_or("unknown", |(name, _)| name);
        let msg = format!("filter validation failed: filter {name} not satisfied by {shown}");
        return Err(c.throw(vm, b"Filter\\FilterFailedException", msg));
    }
    Ok(if rule.has(NULL_ON_FAILURE) {
        Value::Null
    } else {
        Value::Bool(false)
    })
}

/// Filter a value that is not an array.
fn one(vm: &mut Vm, c: &mut Call, value: &Value, rule: &Rule) -> NativeResult {
    if rule.filter == CALLBACK {
        let Some(callback) = rule.options.clone() else {
            let msg = format!("{}(): Option must be a valid callback", c.name);
            return Err(c.throw(vm, b"TypeError", msg));
        };
        let text = value.to_echo_bytes(&vm.heap);
        return c.invoke(vm, &callback, vec![Value::bytes(text)]);
    }
    if !FILTERS.iter().any(|(_, id)| *id == rule.filter) {
        c.warn(vm, format!("Unknown filter with ID {}", rule.filter));
        return Ok(Value::Bool(false));
    }
    let text = match value {
        Value::Object(_) if !vm.is_stringable(value) => {
            return failure(vm, c, rule, "object");
        }
        Value::Object(_) => {
            let args = vec![value.clone()];
            vm.heap.retain_value(value);
            match c.invoke(vm, &string("strval"), args)? {
                Value::Bytes(b) => b.into_vec(),
                _ => Vec::new(),
            }
        }
        v => v.to_echo_bytes(&vm.heap),
    };
    let result = match rule.filter {
        INT => integer(vm, trim(&text), rule).map(Value::Int),
        BOOL => boolean(trim(&text)).map(Value::Bool),
        FLOAT => float(vm, c, trim(&text), rule)?.map(Value::Float),
        REGEXP => {
            let Some(Value::Bytes(pattern)) = rule.option(vm, "regexp") else {
                let msg = format!("{}(): \"regexp\" option is missing", c.name);
                return Err(c.throw(vm, b"ValueError", msg));
            };
            let args = vec![Value::Bytes(pattern), Value::bytes(text.clone())];
            let found = c.invoke(vm, &string("preg_match"), args)?;
            matches!(found, Value::Int(1..)).then(|| Value::bytes(text.clone()))
        }
        DOMAIN => is_domain(&text, rule.has(IPV4)).then(|| Value::bytes(text.clone())),
        URL => is_url(vm, c, trim(&text), rule)?.then(|| Value::bytes(trim(&text).to_vec())),
        EMAIL => is_email(trim(&text), rule.has(IPV4)).then(|| Value::bytes(trim(&text).to_vec())),
        IP => is_ip(trim(&text), rule).then(|| Value::bytes(trim(&text).to_vec())),
        MAC => {
            let separator = match rule.option(vm, "separator") {
                Some(Value::Bytes(b)) if b.len() == 1 => Some(b[0]),
                Some(_) => {
                    let msg = format!(
                        "{}(): \"separator\" option must be one character long",
                        c.name
                    );
                    return Err(c.throw(vm, b"ValueError", msg));
                }
                None => None,
            };
            is_mac(trim(&text), separator).then(|| Value::bytes(trim(&text).to_vec()))
        }
        FULL_SPECIAL_CHARS => {
            // `ENT_QUOTES` or `ENT_NOQUOTES`
            let quotes = if rule.has(NO_ENCODE_QUOTES) { 0 } else { 3 };
            let args = vec![Value::bytes(text), Value::Int(quotes)];
            return c.invoke(vm, &string("htmlentities"), args);
        }
        _ => {
            vm.reserve_memory(c.frames, text.len().saturating_mul(6))
                .map_err(Fail::from)?;
            return Ok(clean(&text, rule));
        }
    };
    match result {
        Some(v) => Ok(v),
        None => {
            let shown = format!("'{}'", String::from_utf8_lossy(&text));
            failure(vm, c, rule, &shown)
        }
    }
}

fn trim(text: &[u8]) -> &[u8] {
    let blank = |b: &u8| matches!(b, b' ' | b'\t' | b'\r' | b'\x0b' | b'\n');
    let start = text.iter().position(|b| !blank(b)).unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|b| !blank(b))
        .map_or(start, |i| i + 1);
    &text[start..end]
}

// --- Validation ---

fn integer(vm: &Vm, text: &[u8], rule: &Rule) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let digits = |s: &str, base: u32| s.chars().all(|c| c.is_digit(base)) && !s.is_empty();
    let hex = text.strip_prefix("0x").or(text.strip_prefix("0X"));
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let n = if let Some(hex) = hex.filter(|_| rule.has(ALLOW_HEX)) {
        digits(hex, 16).then(|| u64::from_str_radix(hex, 16).ok())?? as i64
    } else if text.len() > 1 && text.starts_with('0') && rule.has(ALLOW_OCTAL) {
        let octal = text[1..].trim_start_matches(['o', 'O']);
        if text.len() - octal.len() > 2 || !digits(octal, 8) {
            return None;
        }
        u64::from_str_radix(octal, 8).ok()? as i64
    } else if digits(unsigned, 10) && (unsigned == "0" || !unsigned.starts_with('0')) {
        text.parse().ok()?
    } else {
        return None;
    };
    let min = rule.option(vm, "min_range").map(|v| v.to_int(&vm.heap));
    let max = rule.option(vm, "max_range").map(|v| v.to_int(&vm.heap));
    (min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)).then_some(n)
}

fn boolean(text: &[u8]) -> Option<bool> {
    match text.to_ascii_lowercase().as_slice() {
        b"1" | b"true" | b"on" | b"yes" => Some(true),
        b"0" | b"false" | b"off" | b"no" | b"" => Some(false),
        _ => None,
    }
}

fn float(vm: &mut Vm, c: &Call, text: &[u8], rule: &Rule) -> Result<Option<f64>, Fail> {
    let one_char = |name: &str, usual: &[u8], vm: &mut Vm| match rule.option(vm, name) {
        Some(v) => {
            let b = v.to_echo_bytes(&vm.heap);
            let bad = if name == "decimal" {
                b.len() != 1
            } else {
                b.is_empty()
            };
            if bad {
                let what = if name == "decimal" {
                    "must be one character long"
                } else {
                    "cannot be empty"
                };
                let msg = format!("{}(): \"{name}\" option {what}", c.name);
                return Err(c.throw(vm, b"ValueError", msg));
            }
            Ok(b)
        }
        None => Ok(usual.to_vec()),
    };
    let decimal = one_char("decimal", b".", vm)?;
    let thousand = one_char("thousand", b"',.", vm)?;
    let (sign, rest) = match text {
        [b @ (b'+' | b'-'), rest @ ..] => (*b, rest),
        _ => (b'+', text),
    };
    let exponent = rest.iter().position(|b| matches!(b, b'e' | b'E'));
    let (mantissa, exponent) = rest.split_at(exponent.unwrap_or(rest.len()));
    let point = mantissa.iter().position(|b| *b == decimal[0]);
    let (whole, fraction) = mantissa.split_at(point.unwrap_or(mantissa.len()));
    let mut number = vec![sign];
    if rule.has(ALLOW_THOUSAND) && whole.iter().any(|b| thousand.contains(b)) {
        let groups: Vec<&[u8]> = whole.split(|b| thousand.contains(b)).collect();
        if !(1..=3).contains(&groups[0].len()) || groups[1..].iter().any(|g| g.len() != 3) {
            return Ok(None);
        }
        number.extend(groups.concat());
    } else {
        number.extend_from_slice(whole);
    }
    let digits = number.len() - 1 + fraction.len().saturating_sub(1);
    if digits == 0 || exponent.len() == 1 {
        return Ok(None);
    }
    if !fraction.is_empty() {
        number.push(b'.');
        number.extend_from_slice(&fraction[1..]);
    }
    number.extend_from_slice(exponent);
    let plain = |b: &u8| b.is_ascii_digit() || b"+-.eE".contains(b);
    if !number.iter().all(plain) {
        return Ok(None);
    }
    let parsed = std::str::from_utf8(&number)
        .ok()
        .and_then(|s| s.parse().ok());
    let Some(n) = parsed.filter(|n: &f64| n.is_finite()) else {
        return Ok(None);
    };
    let bound = |name| rule.option(vm, name).map(|v| v.to_float(&vm.heap));
    let fits =
        bound("min_range").is_none_or(|m| n >= m) && bound("max_range").is_none_or(|m| n <= m);
    Ok(fits.then_some(n))
}

/// Host name syntax, or with `strict` off only the lengths of its labels.
fn is_domain(name: &[u8], strict: bool) -> bool {
    let name = name.strip_suffix(b".").unwrap_or(name);
    if name.is_empty() && !strict {
        return true;
    }
    if name.len() > 253 {
        return false;
    }
    name.split(|b| *b == b'.').all(|label| {
        let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
        (1..=63).contains(&label.len())
            && (!strict
                || edge(label.first())
                    && edge(label.last())
                    && label
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || *b == b'-'))
    })
}

fn is_url(vm: &mut Vm, c: &mut Call, text: &[u8], rule: &Rule) -> Result<bool, Fail> {
    if text.is_empty() || !text.iter().all(is_url_char) {
        return Ok(false);
    }
    let args = vec![Value::bytes(text.to_vec())];
    let parts = c.invoke(vm, &string("parse_url"), args)?;
    let Value::Array(id) = parts else {
        return Ok(false);
    };
    let part = |name: &str| {
        let v = vm.heap.array(id).get(&ArrayKey::Bytes(name.into()))?;
        Some(v.to_echo_bytes(&vm.heap))
    };
    let scheme = part("scheme");
    let host = part("host");
    let user_ok = |name: &str| {
        let allowed = |b: &u8| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:%".contains(b);
        part(name).is_none_or(|v| v.iter().all(allowed))
    };
    let host_ok = match scheme.as_deref() {
        Some(b"http" | b"https") => host.as_deref().is_some_and(|h| {
            let v6 = h.strip_prefix(b"[").and_then(|h| h.strip_suffix(b"]"));
            match v6.and_then(|h| std::str::from_utf8(h).ok()) {
                Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
                None => {
                    is_domain(h, false) && {
                        let labels = h.strip_suffix(b".").unwrap_or(h);
                        labels.split(|b| *b == b'.').all(|l| {
                            let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
                            edge(l.first())
                                && edge(l.last())
                                && l.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
                        })
                    }
                }
            }
        }),
        Some(b"mailto" | b"news" | b"file") => true,
        Some(_) => host.is_some(),
        None => false,
    };
    let ok = host_ok
        && user_ok("user")
        && user_ok("pass")
        && (!rule.has(PATH_REQUIRED) || part("path").is_some())
        && (!rule.has(QUERY_REQUIRED) || part("query").is_some());
    vm.heap.release_value(&parts);
    Ok(ok)
}

/// Address as in RFC 5321 with dot-atoms or a quoted local part, and a domain of two or more
/// labels or an address literal.
fn is_email(text: &[u8], unicode: bool) -> bool {
    let Some(at) = text.iter().rposition(|b| *b == b'@') else {
        return false;
    };
    let (local, domain) = (&text[..at], &text[at + 1..]);
    if text.len() > 254 || !(1..=64).contains(&local.len()) {
        return false;
    }
    let letter = |b: &u8| b.is_ascii_alphanumeric() || unicode && *b >= 0x80;
    let atom = |part: &[u8]| {
        let allowed = |b: &u8| letter(b) || b"!#$%&'*+/=?^_`{|}~-".contains(b);
        !part.is_empty() && part.iter().all(allowed)
    };
    let quoted = |part: &[u8]| {
        let Some(inner) = part.strip_prefix(b"\"").and_then(|p| p.strip_suffix(b"\"")) else {
            return false;
        };
        let mut bytes = inner.iter();
        let mut ok = !inner.is_empty();
        while let Some(b) = bytes.next() {
            ok &= match b {
                b'\\' => bytes.next().is_some_and(u8::is_ascii),
                b'"' | 0 | b' ' | b'\t' | b'\n' | b'\r' => false,
                b => b.is_ascii(),
            };
        }
        ok
    };
    if !quoted(local) && !local.split(|b| *b == b'.').all(atom) {
        return false;
    }
    if let Some(literal) = domain.strip_prefix(b"[").and_then(|d| d.strip_suffix(b"]")) {
        let Ok(literal) = std::str::from_utf8(literal) else {
            return false;
        };
        return match literal.strip_prefix("IPv6:") {
            Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
            None => literal.parse::<std::net::Ipv4Addr>().is_ok(),
        };
    }
    let labels: Vec<&[u8]> = domain.split(|b| *b == b'.').collect();
    let label = |l: &&[u8]| {
        (1..=63).contains(&l.len())
            && l.first() != Some(&b'-')
            && l.last() != Some(&b'-')
            && l.iter().all(|b| letter(b) || *b == b'-')
    };
    let top = labels.last().and_then(|l| l.first());
    labels.len() > 1 && labels.iter().all(label) && top.is_some_and(|b| !b.is_ascii_digit())
}

fn is_ip(text: &[u8], rule: &Rule) -> bool {
    let parsed = std::str::from_utf8(text).ok().and_then(|s| s.parse().ok());
    let any = !rule.has(IPV4) && !rule.has(IPV6);
    let global = rule.has(GLOBAL_RANGE);
    let no_private = rule.has(NO_PRIV_RANGE) || global;
    let no_reserved = rule.has(NO_RES_RANGE) || global;
    match parsed {
        Some(IpAddr::V4(ip)) => {
            let [a, b, c, _] = ip.octets();
            let reserved = a == 0 || a >= 240 || a == 127 || (a, b) == (169, 254);
            let special = (a, b) == (100, 64)
                || a == 100 && (64..128).contains(&b)
                || matches!((a, b, c), (192, 0, 0 | 2) | (198, 51, 100) | (203, 0, 113))
                || a == 198 && (18..20).contains(&b);
            (any || rule.has(IPV4))
                && !(no_private && ip.is_private())
                && !(no_reserved && reserved)
                && !(global && special)
        }
        Some(IpAddr::V6(ip)) => {
            let s = ip.segments();
            let private = s[0] & 0xfe00 == 0xfc00;
            let reserved = ip.is_loopback()
                || ip.is_unspecified()
                || s[..5] == [0; 5] && s[5] == 0xffff
                || s[0] == 0x5f00
                || s[0] & 0xffc0 == 0xfe80
                || s[0] == 0x2001 && (0x10..0x20).contains(&s[1]);
            let special = s[0] == 0x0100 && s[1..4] == [0; 3]
                || s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0x0db8)
                || s[0] == 0x2002
                || s[..4] == [0x64, 0xff9b, 1, 0];
            (any || rule.has(IPV6))
                && !(no_private && private)
                && !(no_reserved && reserved)
                && !(global && special)
        }
        None => false,
    }
}

fn is_mac(text: &[u8], separator: Option<u8>) -> bool {
    let (found, groups, width) = match text.len() {
        14 => (text[4], 3, 4),
        17 => (text[2], 6, 2),
        _ => return false,
    };
    let known = if width == 4 {
        found == b'.'
    } else {
        matches!(found, b'-' | b':')
    };
    let parts: Vec<&[u8]> = text.split(|b| *b == found).collect();
    known
        && separator.is_none_or(|s| s == found)
        && parts.len() == groups
        && parts
            .iter()
            .all(|p| p.len() == width && p.iter().all(u8::is_ascii_hexdigit))
}

// --- Clean-up ---

fn is_url_char(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || b"$-_.+!*'(),{}|\\^~[]`<>#%\";/?:@&=".contains(b)
}

fn clean(text: &[u8], rule: &Rule) -> Value {
    let keep = |allowed: &dyn Fn(&u8) -> bool| {
        Value::bytes(
            text.iter()
                .copied()
                .filter(|b| allowed(b))
                .collect::<Vec<_>>(),
        )
    };
    let stripped: Vec<u8> = text
        .iter()
        .copied()
        .filter(|b| {
            !(*b < 32 && rule.has(STRIP_LOW)
                || *b > 127 && rule.has(STRIP_HIGH)
                || *b == b'`' && rule.has(STRIP_BACKTICK))
        })
        .collect();
    let encode = |text: &[u8], wanted: &dyn Fn(u8) -> bool| {
        let mut out = Vec::with_capacity(text.len());
        for b in text {
            if wanted(*b) {
                out.extend_from_slice(format!("&#{b};").as_bytes());
            } else {
                out.push(*b);
            }
        }
        out
    };
    let flagged = |b: u8| {
        b < 32 && rule.has(ENCODE_LOW)
            || b > 127 && rule.has(ENCODE_HIGH)
            || b == b'&' && rule.has(ENCODE_AMP)
    };
    match rule.filter {
        CLEAN_INT => keep(&|b| b.is_ascii_digit() || b"+-".contains(b)),
        CLEAN_FLOAT => keep(&|b| {
            b.is_ascii_digit()
                || b"+-".contains(b)
                || *b == b'.' && rule.has(ALLOW_FRACTION)
                || *b == b',' && rule.has(ALLOW_THOUSAND)
                || b"eE".contains(b) && rule.has(ALLOW_SCIENTIFIC)
        }),
        CLEAN_EMAIL => {
            keep(&|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-=?^_`{|}~@.[]".contains(b))
        }
        CLEAN_URL => keep(&is_url_char),
        SPECIAL_CHARS => Value::bytes(encode(&stripped, &|b| {
            b < 32 || b"'\"<>&".contains(&b) || flagged(b)
        })),
        ENCODED => {
            let mut out = Vec::with_capacity(text.len());
            for b in &stripped {
                if b.is_ascii_alphanumeric() || b"-._".contains(b) {
                    out.push(*b);
                } else {
                    out.extend_from_slice(format!("%{b:02X}").as_bytes());
                }
            }
            Value::bytes(out)
        }
        ADD_SLASHES => {
            let mut out = Vec::with_capacity(text.len());
            for b in text {
                match b {
                    0 => out.extend_from_slice(b"\\0"),
                    b'\'' | b'"' | b'\\' => out.extend_from_slice(&[b'\\', *b]),
                    b => out.push(*b),
                }
            }
            Value::bytes(out)
        }
        STRIP => {
            let quotes = !rule.has(NO_ENCODE_QUOTES);
            let encoded = encode(&stripped, &|b| quotes && b"'\"".contains(&b) || flagged(b));
            let mut out = Vec::with_capacity(encoded.len());
            let mut inside = false;
            for (i, b) in encoded.iter().enumerate() {
                match b {
                    b'<' if !inside => {
                        // "<" before white space is text.
                        inside = !encoded.get(i + 1).is_some_and(u8::is_ascii_whitespace);
                        if !inside {
                            out.push(*b);
                        }
                    }
                    b'>' if inside => inside = false,
                    0 => {}
                    b if !inside => out.push(*b),
                    _ => {}
                }
            }
            Value::bytes(out)
        }
        _ => {
            if text.is_empty() && rule.has(EMPTY_STRING_NULL) {
                return Value::Null;
            }
            Value::bytes(encode(&stripped, &flagged))
        }
    }
}
