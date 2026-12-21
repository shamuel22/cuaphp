use std::cmp::Ordering;

/// Core PHP runtime value representation.
///
/// Crucially:
/// - `Undefined` is distinct from `Null`.
/// - `Bytes` stores arbitrary raw bytes (including NUL and invalid UTF-8), never Rust `String`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

/// Result of a numeric operation that can fail with a PHP error (e.g., division by zero).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueError {
    DivisionByZero,
    ModuloByZero,
}

impl Value {
    /// PHP boolean coercion rules.
    pub fn to_bool(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0,
            Self::Bytes(b) => !b.is_empty() && b != b"0",
        }
    }

    /// PHP integer coercion rules.
    pub fn to_int(&self) -> i64 {
        match self {
            Self::Undefined | Self::Null | Self::Bool(false) => 0,
            Self::Bool(true) => 1,
            Self::Int(n) => *n,
            Self::Float(f) => {
                if f.is_nan() || f.is_infinite() {
                    0
                } else {
                    *f as i64
                }
            }
            Self::Bytes(b) => match parse_leading_number(b) {
                Some(Number::Int(n)) => n,
                Some(Number::Float(f)) => f as i64,
                None => 0,
            },
        }
    }

    /// Convert a value to raw output bytes for `echo`.
    pub fn to_echo_bytes(&self) -> Vec<u8> {
        match self {
            Self::Undefined | Self::Null => Vec::new(),
            Self::Bool(true) => b"1".to_vec(),
            Self::Bool(false) => Vec::new(),
            Self::Int(n) => n.to_string().into_bytes(),
            Self::Float(f) => format_php_float(*f).into_bytes(),
            Self::Bytes(b) => b.clone(),
        }
    }

    /// Format value matching official PHP CLI `var_dump()`.
    pub fn var_dump_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_var_dump(&mut out, 0);
        out
    }

    pub fn write_var_dump(&self, out: &mut Vec<u8>, indent: usize) {
        for _ in 0..indent {
            out.push(b' ');
        }
        match self {
            Self::Undefined | Self::Null => out.extend_from_slice(b"NULL\n"),
            Self::Bool(true) => out.extend_from_slice(b"bool(true)\n"),
            Self::Bool(false) => out.extend_from_slice(b"bool(false)\n"),
            Self::Int(n) => out.extend_from_slice(format!("int({n})\n").as_bytes()),
            Self::Float(f) => {
                out.extend_from_slice(format!("float({})\n", format_php_float(*f)).as_bytes());
            }
            Self::Bytes(b) => {
                out.extend_from_slice(format!("string({}) \"", b.len()).as_bytes());
                out.extend_from_slice(b);
                out.extend_from_slice(b"\"\n");
            }
        }
    }

    /// Central PHP numeric coercion for arithmetic operators.
    fn to_number(&self) -> Number {
        match self {
            Self::Undefined | Self::Null | Self::Bool(false) => Number::Int(0),
            Self::Bool(true) => Number::Int(1),
            Self::Int(n) => Number::Int(*n),
            Self::Float(f) => Number::Float(*f),
            Self::Bytes(b) => parse_leading_number(b).unwrap_or(Number::Int(0)),
        }
    }

    /// PHP addition (`+`) with 64-bit integer overflow promotion to float.
    pub fn php_add(&self, rhs: &Self) -> Self {
        match (self.to_number(), rhs.to_number()) {
            (Number::Int(a), Number::Int(b)) => match a.checked_add(b) {
                Some(sum) => Self::Int(sum),
                None => Self::Float((a as f64) + (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() + b.as_f64()),
        }
    }

    /// PHP subtraction (`-`) with 64-bit integer overflow promotion to float.
    pub fn php_sub(&self, rhs: &Self) -> Self {
        match (self.to_number(), rhs.to_number()) {
            (Number::Int(a), Number::Int(b)) => match a.checked_sub(b) {
                Some(diff) => Self::Int(diff),
                None => Self::Float((a as f64) - (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() - b.as_f64()),
        }
    }

    /// PHP multiplication (`*`) with 64-bit integer overflow promotion to float.
    pub fn php_mul(&self, rhs: &Self) -> Self {
        match (self.to_number(), rhs.to_number()) {
            (Number::Int(a), Number::Int(b)) => match a.checked_mul(b) {
                Some(prod) => Self::Int(prod),
                None => Self::Float((a as f64) * (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() * b.as_f64()),
        }
    }

    /// PHP division (`/`): returns `Int` when exact integer quotient fits in `i64`, else `Float`.
    pub fn php_div(&self, rhs: &Self) -> Result<Self, ValueError> {
        match (self.to_number(), rhs.to_number()) {
            (Number::Int(a), Number::Int(b)) => {
                if b == 0 {
                    return Err(ValueError::DivisionByZero);
                }
                if a == i64::MIN && b == -1 {
                    return Ok(Self::Float((a as f64) / (b as f64)));
                }
                if a % b == 0 {
                    Ok(Self::Int(a / b))
                } else {
                    Ok(Self::Float((a as f64) / (b as f64)))
                }
            }
            (a, b) => {
                let bf = b.as_f64();
                if bf == 0.0 {
                    return Err(ValueError::DivisionByZero);
                }
                Ok(Self::Float(a.as_f64() / bf))
            }
        }
    }

    /// PHP integer modulo (`%`).
    pub fn php_mod(&self, rhs: &Self) -> Result<Self, ValueError> {
        let a = self.to_int();
        let b = rhs.to_int();
        if b == 0 {
            return Err(ValueError::ModuloByZero);
        }
        if a == i64::MIN && b == -1 {
            return Ok(Self::Int(0));
        }
        Ok(Self::Int(a % b))
    }

    /// PHP unary plus (`+`).
    pub fn php_plus(&self) -> Self {
        match self.to_number() {
            Number::Int(n) => Self::Int(n),
            Number::Float(f) => Self::Float(f),
        }
    }

    /// PHP unary negation (`-`).
    pub fn php_neg(&self) -> Self {
        match self.to_number() {
            Number::Int(n) => match n.checked_neg() {
                Some(neg) => Self::Int(neg),
                None => Self::Float(-(n as f64)),
            },
            Number::Float(f) => Self::Float(-f),
        }
    }

    /// PHP increment (`++`).
    pub fn php_inc(&self) -> Self {
        match self {
            Self::Undefined | Self::Null => Self::Int(1),
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => match n.checked_add(1) {
                Some(v) => Self::Int(v),
                None => Self::Float((*n as f64) + 1.0),
            },
            Self::Float(f) => Self::Float(*f + 1.0),
            Self::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Int(n)) => Self::Int(n).php_inc(),
                Some(Number::Float(f)) => Self::Float(f + 1.0),
                None => Self::Bytes(b.clone()),
            },
        }
    }

    /// PHP decrement (`--`).
    pub fn php_dec(&self) -> Self {
        match self {
            Self::Undefined | Self::Null => Self::Null,
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => match n.checked_sub(1) {
                Some(v) => Self::Int(v),
                None => Self::Float((*n as f64) - 1.0),
            },
            Self::Float(f) => Self::Float(*f - 1.0),
            Self::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Int(n)) => Self::Int(n).php_dec(),
                Some(Number::Float(f)) => Self::Float(f - 1.0),
                None => Self::Bytes(b.clone()),
            },
        }
    }

    /// PHP string concatenation (`.`).
    pub fn php_concat(&self, rhs: &Self) -> Self {
        let mut out = self.to_echo_bytes();
        out.extend_from_slice(&rhs.to_echo_bytes());
        Self::Bytes(out)
    }

    /// PHP strict equality (`===`).
    pub fn php_identical(&self, rhs: &Self) -> bool {
        match (self.normalize_undef(), rhs.normalize_undef()) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            _ => false,
        }
    }

    /// PHP 8.5 loose equality (`==`).
    ///
    /// Implements PHP 8+ string-to-number semantics: `0 == "text"` is `false`,
    /// `"08" == 8` is `true`, and `"08" == "8"` is `true`.
    pub fn php_eq(&self, rhs: &Self) -> bool {
        match (self.normalize_undef(), rhs.normalize_undef()) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), b) => *a == b.to_bool(),
            (a, Self::Bool(b)) => a.to_bool() == *b,
            (Self::Null, Self::Bytes(b)) | (Self::Bytes(b), Self::Null) => b.is_empty(),
            (Self::Null, Self::Int(n)) | (Self::Int(n), Self::Null) => *n == 0,
            (Self::Null, Self::Float(f)) | (Self::Float(f), Self::Null) => *f == 0.0,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Int(a), Self::Float(b)) | (Self::Float(b), Self::Int(a)) => (*a as f64) == *b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Int(a), Self::Bytes(b)) | (Self::Bytes(b), Self::Int(a)) => {
                match parse_strict_numeric_string(b) {
                    Some(Number::Int(bn)) => *a == bn,
                    Some(Number::Float(bf)) => (*a as f64) == bf,
                    None => false,
                }
            }
            (Self::Float(a), Self::Bytes(b)) | (Self::Bytes(b), Self::Float(a)) => {
                match parse_strict_numeric_string(b) {
                    Some(Number::Int(bn)) => *a == (bn as f64),
                    Some(Number::Float(bf)) => *a == bf,
                    None => false,
                }
            }
            (Self::Bytes(a), Self::Bytes(b)) => {
                if let (Some(na), Some(nb)) = (
                    parse_strict_numeric_string(a),
                    parse_strict_numeric_string(b),
                ) {
                    compare_numbers(na, nb) == Some(Ordering::Equal)
                } else {
                    a == b
                }
            }
            _ => false,
        }
    }

    /// PHP 8.5 relational comparison returning `Option<Ordering>` (`None` for NaN).
    pub fn php_cmp(&self, rhs: &Self) -> Option<Ordering> {
        match (self.normalize_undef(), rhs.normalize_undef()) {
            (Self::Null, Self::Null) => Some(Ordering::Equal),
            (Self::Bool(a), b) => Some(a.cmp(&b.to_bool())),
            (a, Self::Bool(b)) => Some(a.to_bool().cmp(b)),
            (Self::Null, Self::Bytes(b)) => Some(b"".as_slice().cmp(b.as_slice())),
            (Self::Bytes(a), Self::Null) => Some(a.as_slice().cmp(b"".as_slice())),
            (Self::Null, Self::Int(b)) => Some(0i64.cmp(b)),
            (Self::Int(a), Self::Null) => Some(a.cmp(&0)),
            (Self::Null, Self::Float(b)) => 0.0f64.partial_cmp(b),
            (Self::Float(a), Self::Null) => a.partial_cmp(&0.0),
            (Self::Int(a), Self::Int(b)) => Some(a.cmp(b)),
            (Self::Int(a), Self::Float(b)) => (*a as f64).partial_cmp(b),
            (Self::Float(a), Self::Int(b)) => a.partial_cmp(&(*b as f64)),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(b),
            (Self::Int(a), Self::Bytes(b)) => match parse_strict_numeric_string(b) {
                Some(nb) => compare_numbers(Number::Int(*a), nb),
                None => Some(a.to_string().as_bytes().cmp(b.as_slice())),
            },
            (Self::Bytes(a), Self::Int(b)) => match parse_strict_numeric_string(a) {
                Some(na) => compare_numbers(na, Number::Int(*b)),
                None => Some(a.as_slice().cmp(b.to_string().as_bytes())),
            },
            (Self::Float(a), Self::Bytes(b)) => match parse_strict_numeric_string(b) {
                Some(nb) => compare_numbers(Number::Float(*a), nb),
                None => Some(format_php_float(*a).as_bytes().cmp(b.as_slice())),
            },
            (Self::Bytes(a), Self::Float(b)) => match parse_strict_numeric_string(a) {
                Some(na) => compare_numbers(na, Number::Float(*b)),
                None => Some(a.as_slice().cmp(format_php_float(*b).as_bytes())),
            },
            (Self::Bytes(a), Self::Bytes(b)) => {
                if let (Some(na), Some(nb)) = (
                    parse_strict_numeric_string(a),
                    parse_strict_numeric_string(b),
                ) {
                    compare_numbers(na, nb)
                } else {
                    Some(a.as_slice().cmp(b.as_slice()))
                }
            }
            _ => None,
        }
    }

    fn normalize_undef(&self) -> &Self {
        match self {
            Self::Undefined => &Self::Null,
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(f) => f,
        }
    }
}

fn compare_numbers(a: Number, b: Number) -> Option<Ordering> {
    match (a, b) {
        (Number::Int(x), Number::Int(y)) => Some(x.cmp(&y)),
        (x, y) => x.as_f64().partial_cmp(&y.as_f64()),
    }
}

/// PHP 8.5 strict numeric string parser (used for `==`, `<`, `is_numeric`, etc.).
/// Allows leading/trailing ASCII whitespace, optional sign, integer or float/scientific notation.
fn parse_strict_numeric_string(bytes: &[u8]) -> Option<Number> {
    let trimmed = trim_php_ascii_ws(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let s = std::str::from_utf8(trimmed).ok()?;
    let bytes_s = s.as_bytes();
    let mut i = 0;
    if matches!(bytes_s.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let digit_start = i;
    while matches!(bytes_s.get(i), Some(b'0'..=b'9')) {
        i += 1;
    }
    let has_int_digits = i > digit_start;
    let mut is_float = false;
    let mut has_frac_digits = false;
    if bytes_s.get(i) == Some(&b'.') {
        is_float = true;
        i += 1;
        let frac_start = i;
        while matches!(bytes_s.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
        has_frac_digits = i > frac_start;
    }
    if !has_int_digits && !has_frac_digits {
        return None;
    }
    if matches!(bytes_s.get(i), Some(b'e' | b'E')) {
        is_float = true;
        i += 1;
        if matches!(bytes_s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while matches!(bytes_s.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != bytes_s.len() {
        return None;
    }
    if !is_float && let Ok(n) = s.parse::<i64>() {
        return Some(Number::Int(n));
    }
    s.parse::<f64>().ok().map(Number::Float)
}

/// Leading numeric string parser for PHP arithmetic / `(int)` casts.
fn parse_leading_number(bytes: &[u8]) -> Option<Number> {
    if let Some(strict) = parse_strict_numeric_string(bytes) {
        return Some(strict);
    }
    let trimmed = trim_leading_php_ascii_ws(bytes);
    let mut i = 0;
    if matches!(trimmed.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let d1 = i;
    while matches!(trimmed.get(i), Some(b'0'..=b'9')) {
        i += 1;
    }
    let mut has_digits = i > d1;
    let mut is_float = false;
    if trimmed.get(i) == Some(&b'.') {
        is_float = true;
        i += 1;
        let d2 = i;
        while matches!(trimmed.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
        has_digits |= i > d2;
    }
    if !has_digits {
        return None;
    }
    let prefix = std::str::from_utf8(&trimmed[..i]).ok()?;
    if !is_float && let Ok(n) = prefix.parse::<i64>() {
        return Some(Number::Int(n));
    }
    prefix.parse::<f64>().ok().map(Number::Float)
}

fn trim_leading_php_ascii_ws(mut b: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = b.split_first() {
        if matches!(first, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            b = rest;
        } else {
            break;
        }
    }
    b
}

fn trim_php_ascii_ws(b: &[u8]) -> &[u8] {
    let mut b = trim_leading_php_ascii_ws(b);
    while let Some((&last, rest)) = b.split_last() {
        if matches!(last, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            b = rest;
        } else {
            break;
        }
    }
    b
}

fn format_php_float(f: f64) -> String {
    if f.is_nan() {
        return "NAN".to_string();
    }
    if f.is_infinite() {
        return if f.is_sign_negative() {
            "-INF".to_string()
        } else {
            "INF".to_string()
        };
    }
    format!("{f}")
}
