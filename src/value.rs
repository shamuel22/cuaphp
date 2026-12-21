use std::cmp::Ordering;

use crate::heap::{
    ArrayId, ArrayKey, ClosureId, ExceptionId, GeneratorId, Heap, ObjectId, RefId, WeakRefId,
};

/// Core PHP runtime value representation.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    Array(ArrayId),
    Ref(RefId),
    Closure(ClosureId),
    Exception(ExceptionId),
    Object(ObjectId),
    Generator(GeneratorId),
    WeakRef(WeakRefId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueError {
    DivisionByZero,
    ModuloByZero,
}

impl Value {
    pub fn to_bool(&self, heap: &Heap) -> bool {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0,
            Self::Bytes(b) => !b.is_empty() && b != b"0",
            Self::Array(id) => !heap.array(*id).is_empty(),
            Self::Closure(_)
            | Self::Exception(_)
            | Self::Object(_)
            | Self::Generator(_)
            | Self::WeakRef(_) => true,
            Self::Ref(_) => unreachable!("deref_value unwraps Ref"),
        }
    }

    pub fn to_int(&self, heap: &Heap) -> i64 {
        match heap.deref_value(self) {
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
            Self::Array(id) => i64::from(!heap.array(*id).is_empty()),
            Self::Closure(_)
            | Self::Exception(_)
            | Self::Object(_)
            | Self::Generator(_)
            | Self::WeakRef(_) => 1,
            Self::Ref(_) => unreachable!(),
        }
    }

    pub fn to_float(&self, heap: &Heap) -> f64 {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null | Self::Bool(false) => 0.0,
            Self::Bool(true) => 1.0,
            Self::Int(n) => *n as f64,
            Self::Float(f) => *f,
            Self::Bytes(b) => match parse_leading_number(b) {
                Some(Number::Int(n)) => n as f64,
                Some(Number::Float(f)) => f,
                None => 0.0,
            },
            Self::Array(id) => {
                if heap.array(*id).is_empty() {
                    0.0
                } else {
                    1.0
                }
            }
            Self::Closure(_)
            | Self::Exception(_)
            | Self::Object(_)
            | Self::Generator(_)
            | Self::WeakRef(_) => 1.0,
            Self::Ref(_) => unreachable!(),
        }
    }

    pub fn to_echo_bytes(&self, heap: &Heap) -> Vec<u8> {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null => Vec::new(),
            Self::Bool(true) => b"1".to_vec(),
            Self::Bool(false) => Vec::new(),
            Self::Int(n) => n.to_string().into_bytes(),
            Self::Float(f) => format_php_float(*f).into_bytes(),
            Self::Bytes(b) => b.clone(),
            Self::Array(_) => b"Array".to_vec(),
            Self::Closure(_) => b"Closure".to_vec(),
            Self::Exception(id) => heap.exception(*id).message.clone(),
            Self::Object(id) => heap.object(*id).class_name.clone(),
            Self::Generator(_) => b"Generator".to_vec(),
            Self::WeakRef(_) => b"WeakReference".to_vec(),
            Self::Ref(_) => unreachable!(),
        }
    }

    pub fn print_r_bytes(&self, heap: &Heap) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_print_r(heap, &mut out, 0);
        out
    }

    pub fn write_print_r(&self, heap: &Heap, out: &mut Vec<u8>, indent: usize) {
        match heap.deref_value(self) {
            Self::Array(id) => {
                let arr = heap.array(*id);
                out.extend_from_slice(b"Array\n");
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b"(\n");
                for (k, v) in arr.raw_entries().iter().flatten() {
                    for _ in 0..(indent + 4) {
                        out.push(b' ');
                    }
                    out.push(b'[');
                    match k {
                        ArrayKey::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
                        ArrayKey::Bytes(b) => out.extend_from_slice(b),
                    }
                    out.extend_from_slice(b"] => ");
                    v.write_print_r(heap, out, indent + 8);
                    out.push(b'\n');
                }
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b")\n");
            }
            Self::Object(id) => {
                let obj = heap.object(*id);
                out.extend_from_slice(&obj.class_name);
                out.extend_from_slice(b" Object\n");
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b"(\n");
                for pname in &obj.prop_order {
                    if let Some(v) = obj.props.get(pname) {
                        for _ in 0..(indent + 4) {
                            out.push(b' ');
                        }
                        out.push(b'[');
                        out.extend_from_slice(pname);
                        out.extend_from_slice(b"] => ");
                        v.write_print_r(heap, out, indent + 8);
                        out.push(b'\n');
                    }
                }
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b")\n");
            }
            other => {
                out.extend_from_slice(&other.to_echo_bytes(heap));
            }
        }
    }

    pub fn var_dump_bytes(&self, heap: &Heap) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_var_dump(heap, &mut out, 0, false);
        out
    }

    pub fn write_var_dump(&self, heap: &Heap, out: &mut Vec<u8>, indent: usize, is_ref: bool) {
        for _ in 0..indent {
            out.push(b' ');
        }
        if is_ref {
            out.push(b'&');
        }
        match self {
            Self::Ref(id) => {
                heap.ref_val(*id).write_var_dump(heap, out, 0, false);
            }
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
            Self::Array(id) => {
                let arr = heap.array(*id);
                out.extend_from_slice(format!("array({}) {{\n", arr.len()).as_bytes());
                for (k, v) in arr.raw_entries().iter().flatten() {
                    for _ in 0..(indent + 2) {
                        out.push(b' ');
                    }
                    match k {
                        ArrayKey::Int(n) => {
                            out.extend_from_slice(format!("[{n}]=>\n").as_bytes());
                        }
                        ArrayKey::Bytes(b) => {
                            out.extend_from_slice(b"[\"");
                            out.extend_from_slice(b);
                            out.extend_from_slice(b"\"]=>\n");
                        }
                    }
                    match v {
                        Self::Ref(rid) => {
                            heap.ref_val(*rid)
                                .write_var_dump(heap, out, indent + 2, false);
                        }
                        other => other.write_var_dump(heap, out, indent + 2, false),
                    }
                }
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b"}\n");
            }
            Self::Object(id) => {
                let obj = heap.object(*id);
                let live_props: Vec<(&Vec<u8>, &Value)> = obj
                    .prop_order
                    .iter()
                    .filter_map(|k| obj.props.get(k).map(|v| (k, v)))
                    .collect();
                out.extend_from_slice(
                    format!(
                        "object({})#{} ({}) {{\n",
                        String::from_utf8_lossy(&obj.class_name),
                        id.index + 1,
                        live_props.len()
                    )
                    .as_bytes(),
                );
                for (pname, pval) in live_props {
                    for _ in 0..(indent + 2) {
                        out.push(b' ');
                    }
                    out.extend_from_slice(b"[\"");
                    out.extend_from_slice(pname);
                    out.extend_from_slice(b"\"]=>\n");
                    pval.write_var_dump(heap, out, indent + 2, false);
                }
                for _ in 0..indent {
                    out.push(b' ');
                }
                out.extend_from_slice(b"}\n");
            }
            Self::Closure(_) => out.extend_from_slice(b"object(Closure)#1 (0) {\n}\n"),
            Self::Generator(id) => {
                out.extend_from_slice(
                    format!("object(Generator)#{} (0) {{\n}}\n", id.index + 1).as_bytes(),
                );
            }
            Self::WeakRef(id) => {
                out.extend_from_slice(
                    format!("object(WeakReference)#{} (0) {{\n}}\n", id.index + 1).as_bytes(),
                );
            }
            Self::Exception(id) => {
                let exc = heap.exception(*id);
                out.extend_from_slice(
                    format!(
                        "object({})#{} (0) {{\n}}\n",
                        String::from_utf8_lossy(&exc.class_name),
                        id.index + 1
                    )
                    .as_bytes(),
                );
            }
        }
    }

    fn to_number(&self, heap: &Heap) -> Number {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null | Self::Bool(false) => Number::Int(0),
            Self::Bool(true) => Number::Int(1),
            Self::Int(n) => Number::Int(*n),
            Self::Float(f) => Number::Float(*f),
            Self::Bytes(b) => parse_leading_number(b).unwrap_or(Number::Int(0)),
            _ => Number::Int(0),
        }
    }

    pub fn php_add(&self, rhs: &Self, heap: &Heap) -> Self {
        match (self.to_number(heap), rhs.to_number(heap)) {
            (Number::Int(a), Number::Int(b)) => match a.checked_add(b) {
                Some(sum) => Self::Int(sum),
                None => Self::Float((a as f64) + (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() + b.as_f64()),
        }
    }

    pub fn php_sub(&self, rhs: &Self, heap: &Heap) -> Self {
        match (self.to_number(heap), rhs.to_number(heap)) {
            (Number::Int(a), Number::Int(b)) => match a.checked_sub(b) {
                Some(diff) => Self::Int(diff),
                None => Self::Float((a as f64) - (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() - b.as_f64()),
        }
    }

    pub fn php_mul(&self, rhs: &Self, heap: &Heap) -> Self {
        match (self.to_number(heap), rhs.to_number(heap)) {
            (Number::Int(a), Number::Int(b)) => match a.checked_mul(b) {
                Some(prod) => Self::Int(prod),
                None => Self::Float((a as f64) * (b as f64)),
            },
            (a, b) => Self::Float(a.as_f64() * b.as_f64()),
        }
    }

    pub fn php_div(&self, rhs: &Self, heap: &Heap) -> Result<Self, ValueError> {
        match (self.to_number(heap), rhs.to_number(heap)) {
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

    pub fn php_mod(&self, rhs: &Self, heap: &Heap) -> Result<Self, ValueError> {
        let a = self.to_int(heap);
        let b = rhs.to_int(heap);
        if b == 0 {
            return Err(ValueError::ModuloByZero);
        }
        if a == i64::MIN && b == -1 {
            return Ok(Self::Int(0));
        }
        Ok(Self::Int(a % b))
    }

    pub fn php_plus(&self, heap: &Heap) -> Self {
        match self.to_number(heap) {
            Number::Int(n) => Self::Int(n),
            Number::Float(f) => Self::Float(f),
        }
    }

    pub fn php_neg(&self, heap: &Heap) -> Self {
        match self.to_number(heap) {
            Number::Int(n) => match n.checked_neg() {
                Some(neg) => Self::Int(neg),
                None => Self::Float(-(n as f64)),
            },
            Number::Float(f) => Self::Float(-f),
        }
    }

    pub fn php_inc(&self, heap: &Heap) -> Self {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null => Self::Int(1),
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => match n.checked_add(1) {
                Some(v) => Self::Int(v),
                None => Self::Float((*n as f64) + 1.0),
            },
            Self::Float(f) => Self::Float(*f + 1.0),
            Self::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Int(n)) => Self::Int(n).php_inc(heap),
                Some(Number::Float(f)) => Self::Float(f + 1.0),
                None => Self::Bytes(b.clone()),
            },
            other => other.clone(),
        }
    }

    pub fn php_dec(&self, heap: &Heap) -> Self {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null => Self::Null,
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => match n.checked_sub(1) {
                Some(v) => Self::Int(v),
                None => Self::Float((*n as f64) - 1.0),
            },
            Self::Float(f) => Self::Float(*f - 1.0),
            Self::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Int(n)) => Self::Int(n).php_dec(heap),
                Some(Number::Float(f)) => Self::Float(f - 1.0),
                None => Self::Bytes(b.clone()),
            },
            other => other.clone(),
        }
    }

    pub fn php_concat(&self, rhs: &Self, heap: &Heap) -> Self {
        let mut out = self.to_echo_bytes(heap);
        out.extend_from_slice(&rhs.to_echo_bytes(heap));
        Self::Bytes(out)
    }

    pub fn php_identical(&self, rhs: &Self, heap: &Heap) -> bool {
        match (self.normalize(heap), rhs.normalize(heap)) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => {
                if a == b {
                    return true;
                }
                let arr_a = heap.array(*a);
                let arr_b = heap.array(*b);
                if arr_a.len() != arr_b.len() {
                    return false;
                }
                let it_a = arr_a.raw_entries().iter().flatten();
                let it_b = arr_b.raw_entries().iter().flatten();
                it_a.zip(it_b)
                    .all(|((ka, va), (kb, vb))| ka == kb && va.php_identical(vb, heap))
            }
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Closure(a), Self::Closure(b)) => a == b,
            (Self::Generator(a), Self::Generator(b)) => a == b,
            (Self::WeakRef(a), Self::WeakRef(b)) => a == b,
            (Self::Exception(a), Self::Exception(b)) => a == b,
            _ => false,
        }
    }

    pub fn php_eq(&self, rhs: &Self, heap: &Heap) -> bool {
        match (self.normalize(heap), rhs.normalize(heap)) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), b) => *a == b.to_bool(heap),
            (a, Self::Bool(b)) => a.to_bool(heap) == *b,
            (Self::Null, Self::Bytes(b)) | (Self::Bytes(b), Self::Null) => b.is_empty(),
            (Self::Null, Self::Int(n)) | (Self::Int(n), Self::Null) => *n == 0,
            (Self::Null, Self::Float(f)) | (Self::Float(f), Self::Null) => *f == 0.0,
            (Self::Null, Self::Array(id)) | (Self::Array(id), Self::Null) => {
                heap.array(*id).is_empty()
            }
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
            (Self::Array(a), Self::Array(b)) => {
                if a == b {
                    return true;
                }
                let arr_a = heap.array(*a);
                let arr_b = heap.array(*b);
                if arr_a.len() != arr_b.len() {
                    return false;
                }
                arr_a
                    .raw_entries()
                    .iter()
                    .flatten()
                    .all(|(ka, va)| arr_b.get(ka).is_some_and(|vb| va.php_eq(vb, heap)))
            }
            (Self::Object(a), Self::Object(b)) => {
                if a == b {
                    return true;
                }
                let oa = heap.object(*a);
                let ob = heap.object(*b);
                oa.class_name.eq_ignore_ascii_case(&ob.class_name)
                    && oa.props.len() == ob.props.len()
                    && oa
                        .props
                        .iter()
                        .all(|(k, va)| ob.props.get(k).is_some_and(|vb| va.php_eq(vb, heap)))
            }
            (Self::Closure(a), Self::Closure(b)) => a == b,
            (Self::Generator(a), Self::Generator(b)) => a == b,
            (Self::WeakRef(a), Self::WeakRef(b)) => a == b,
            (Self::Exception(a), Self::Exception(b)) => a == b,
            _ => false,
        }
    }

    pub fn php_cmp(&self, rhs: &Self, heap: &Heap) -> Option<Ordering> {
        match (self.normalize(heap), rhs.normalize(heap)) {
            (Self::Null, Self::Null) => Some(Ordering::Equal),
            (Self::Bool(a), b) => Some(a.cmp(&b.to_bool(heap))),
            (a, Self::Bool(b)) => Some(a.to_bool(heap).cmp(b)),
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

    pub fn type_name(&self, heap: &Heap) -> &'static str {
        match heap.deref_value(self) {
            Self::Undefined | Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Bytes(_) => "string",
            Self::Array(_) => "array",
            Self::Closure(_) => "Closure",
            Self::Object(_) => "object",
            Self::Generator(_) => "Generator",
            Self::WeakRef(_) => "WeakReference",
            Self::Exception(_) => "object",
            Self::Ref(_) => unreachable!(),
        }
    }

    fn normalize<'a>(&'a self, heap: &'a Heap) -> &'a Self {
        match heap.deref_value(self) {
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

/// Coerce or strictly validate a PHP value against a parameter/property/return type hint.
pub fn check_or_coerce_type(
    val: &Value,
    hint: &crate::bytecode::TypeHint,
    strict: bool,
    heap: &Heap,
) -> Result<Value, String> {
    use crate::bytecode::TypeHint;

    let inner = heap.deref_value(val);
    match hint {
        TypeHint::Mixed => Ok(inner.clone()),
        TypeHint::Null => match inner {
            Value::Null | Value::Undefined => Ok(Value::Null),
            _ => Err(format!("expected null, {} given", val.type_name(heap))),
        },
        TypeHint::Void => match inner {
            Value::Null | Value::Undefined => Ok(Value::Null),
            _ => Err(format!("expected void, {} given", val.type_name(heap))),
        },
        TypeHint::Object => match inner {
            Value::Object(_)
            | Value::Closure(_)
            | Value::Generator(_)
            | Value::WeakRef(_)
            | Value::Exception(_) => Ok(inner.clone()),
            _ => Err(format!(
                "must be of type object, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Nullable(sub) => {
            if matches!(inner, Value::Null | Value::Undefined) {
                Ok(Value::Null)
            } else {
                check_or_coerce_type(inner, sub, strict, heap)
            }
        }
        TypeHint::Union(members) => {
            // Try exact/strict match across union members first, then coercive match if !strict.
            for m in members {
                if let Ok(v) = check_or_coerce_type(inner, m, true, heap) {
                    return Ok(v);
                }
            }
            if !strict {
                for m in members {
                    if let Ok(v) = check_or_coerce_type(inner, m, false, heap) {
                        return Ok(v);
                    }
                }
            }
            Err(format!(
                "does not match union type, {} given",
                val.type_name(heap)
            ))
        }
        TypeHint::Int => match inner {
            Value::Int(n) => Ok(Value::Int(*n)),
            _ if strict => Err(format!(
                "must be of type int, {} given",
                val.type_name(heap)
            )),
            Value::Bool(b) => Ok(Value::Int(i64::from(*b))),
            Value::Float(f) if f.is_finite() => Ok(Value::Int(*f as i64)),
            Value::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(Number::Int(n)) => Ok(Value::Int(n)),
                Some(Number::Float(f)) if f.is_finite() => Ok(Value::Int(f as i64)),
                _ => Err("must be of type int, string given".to_string()),
            },
            _ => Err(format!(
                "must be of type int, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Float => match inner {
            Value::Float(f) => Ok(Value::Float(*f)),
            Value::Int(n) => Ok(Value::Float(*n as f64)),
            _ if strict => Err(format!(
                "must be of type float, {} given",
                val.type_name(heap)
            )),
            Value::Bool(b) => Ok(Value::Float(if *b { 1.0 } else { 0.0 })),
            Value::Bytes(b) => match parse_strict_numeric_string(b) {
                Some(n) => Ok(Value::Float(n.as_f64())),
                None => Err("must be of type float, string given".to_string()),
            },
            _ => Err(format!(
                "must be of type float, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::String => match inner {
            Value::Bytes(b) => Ok(Value::Bytes(b.clone())),
            _ if strict => Err(format!(
                "must be of type string, {} given",
                val.type_name(heap)
            )),
            Value::Int(n) => Ok(Value::Bytes(n.to_string().into_bytes())),
            Value::Float(f) => Ok(Value::Bytes(format_php_float(*f).into_bytes())),
            Value::Bool(true) => Ok(Value::Bytes(b"1".to_vec())),
            Value::Bool(false) => Ok(Value::Bytes(Vec::new())),
            _ => Err(format!(
                "must be of type string, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Bool => match inner {
            Value::Bool(b) => Ok(Value::Bool(*b)),
            _ if strict => Err(format!(
                "must be of type bool, {} given",
                val.type_name(heap)
            )),
            Value::Int(_) | Value::Float(_) | Value::Bytes(_) => {
                Ok(Value::Bool(inner.to_bool(heap)))
            }
            _ => Err(format!(
                "must be of type bool, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Array => match inner {
            Value::Array(id) => Ok(Value::Array(*id)),
            _ => Err(format!(
                "must be of type array, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Callable => match inner {
            Value::Closure(id) => Ok(Value::Closure(*id)),
            Value::Bytes(b) => Ok(Value::Bytes(b.clone())),
            Value::Array(id) => Ok(Value::Array(*id)),
            _ => Err(format!(
                "must be of type callable, {} given",
                val.type_name(heap)
            )),
        },
        TypeHint::Named(class_name) => match inner {
            Value::Exception(id)
                if crate::heap::exception_matches_catch(
                    &heap.exception(*id).class_name,
                    class_name,
                ) =>
            {
                Ok(Value::Exception(*id))
            }
            Value::Object(id) => {
                // Full inheritance/interface check is also enforced in VM; exact match fast path here.
                let obj = heap.object(*id);
                if crate::heap::normalize_class_name(&obj.class_name)
                    == crate::heap::normalize_class_name(class_name)
                {
                    Ok(Value::Object(*id))
                } else {
                    // Defer full class-table check to VM caller when needed; accept Object here if caller validates.
                    Ok(Value::Object(*id))
                }
            }
            Value::Generator(_) if crate::heap::normalize_class_name(class_name) == "generator" => {
                Ok(inner.clone())
            }
            _ => Err(format!(
                "must be of type {}, {} given",
                String::from_utf8_lossy(class_name),
                val.type_name(heap)
            )),
        },
    }
}
