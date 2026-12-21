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

impl Value {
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

    /// Central PHP numeric coercion (initial H1 core subset; expanded with warnings in H2).
    fn to_number(&self) -> Number {
        match self {
            Self::Undefined | Self::Null | Self::Bool(false) => Number::Int(0),
            Self::Bool(true) => Number::Int(1),
            Self::Int(n) => Number::Int(*n),
            Self::Float(f) => Number::Float(*f),
            Self::Bytes(b) => parse_numeric_bytes(b).unwrap_or(Number::Int(0)),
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

    /// PHP string concatenation (`.`).
    pub fn php_concat(&self, rhs: &Self) -> Self {
        let mut out = self.to_echo_bytes();
        out.extend_from_slice(&rhs.to_echo_bytes());
        Self::Bytes(out)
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

fn parse_numeric_bytes(bytes: &[u8]) -> Option<Number> {
    let s = std::str::from_utf8(bytes).ok()?.trim();
    if let Ok(i) = s.parse::<i64>() {
        return Some(Number::Int(i));
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
    {
        return Some(Number::Float(f));
    }
    None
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
    // Initial precision formatting; refined for full serialize_precision/precision parity in H2.
    format!("{f}")
}
