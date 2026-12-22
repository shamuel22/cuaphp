use std::sync::Arc;

use crate::bytecode::Visibility;
use crate::heap::{ArrayKey, ClassDef, Heap, ObjectInstance, PhpArray, normalize_class_name};
use crate::tables::NameMap;
use crate::value::{Value, format_php_float_json};

pub const JSON_HEX_TAG: i64 = 1;
pub const JSON_UNESCAPED_SLASHES: i64 = 64;
pub const JSON_PRETTY_PRINT: i64 = 128;
pub const JSON_UNESCAPED_UNICODE: i64 = 256;
pub const JSON_THROW_ON_ERROR: i64 = 4_194_304;

/// Encode a PHP `Value` to JSON bytes matching PHP 8.5 `json_encode()` semantics.
/// When `classes` is supplied, only `public` (and dynamic) object properties are serialized,
/// preventing disclosure of `private` / `protected` properties.
pub fn json_encode(val: &Value, flags: i64, heap: &Heap) -> Result<Vec<u8>, String> {
    json_encode_with_classes(val, flags, heap, None)
}

pub fn json_encode_with_classes(
    val: &Value,
    flags: i64,
    heap: &Heap,
    classes: Option<&NameMap<String, Arc<ClassDef>>>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    encode_value(val, flags, heap, classes, &mut out, 0, 0)?;
    Ok(out)
}

fn encode_value(
    val: &Value,
    flags: i64,
    heap: &Heap,
    classes: Option<&NameMap<String, Arc<ClassDef>>>,
    out: &mut Vec<u8>,
    depth: usize,
    indent: usize,
) -> Result<(), String> {
    if depth > 512 {
        return Err("Maximum stack depth exceeded".to_string());
    }
    let pretty = (flags & JSON_PRETTY_PRINT) != 0;
    match heap.deref_value(val) {
        Value::Resource(_) => return Err("Type is not supported".to_string()),
        Value::Undefined | Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::Float(f) => {
            if !f.is_finite() {
                return Err("Inf and NaN cannot be JSON encoded".to_string());
            }
            out.extend_from_slice(format_php_float_json(*f).as_bytes());
        }
        Value::Bytes(b) => encode_string(b, flags, out)?,
        Value::Array(id) => {
            let arr = heap.array(*id);
            let is_list = array_is_list(arr);
            if arr.is_empty() {
                out.extend_from_slice(b"[]");
                return Ok(());
            }
            if is_list {
                out.push(b'[');
                let mut first = true;
                for (_, v) in arr.raw_entries().iter().flatten() {
                    if !first {
                        out.push(b',');
                    }
                    first = false;
                    if pretty {
                        out.push(b'\n');
                        push_indent(out, indent + 4);
                    }
                    encode_value(v, flags, heap, classes, out, depth + 1, indent + 4)?;
                }
                if pretty {
                    out.push(b'\n');
                    push_indent(out, indent);
                }
                out.push(b']');
            } else {
                out.push(b'{');
                let mut first = true;
                for (k, v) in arr.raw_entries().iter().flatten() {
                    if !first {
                        out.push(b',');
                    }
                    first = false;
                    if pretty {
                        out.push(b'\n');
                        push_indent(out, indent + 4);
                    }
                    match k {
                        ArrayKey::Int(n) => {
                            encode_string(n.to_string().as_bytes(), flags, out)?;
                        }
                        ArrayKey::Bytes(b) => encode_string(b, flags, out)?,
                    }
                    out.push(b':');
                    if pretty {
                        out.push(b' ');
                    }
                    encode_value(v, flags, heap, classes, out, depth + 1, indent + 4)?;
                }
                if pretty {
                    out.push(b'\n');
                    push_indent(out, indent);
                }
                out.push(b'}');
            }
        }
        Value::Object(id) => {
            let obj = heap.object(*id);
            let cdef = classes.and_then(|map| map.get(&normalize_class_name(&obj.class_name)));
            let live: Vec<(&Vec<u8>, &Value)> = obj
                .prop_order
                .iter()
                .filter(|k| {
                    // Never leak private/protected properties into JSON!
                    cdef.and_then(|c| c.properties.iter().find(|p| &p.key == *k))
                        .is_none_or(|p| p.visibility == Visibility::Public)
                })
                .filter_map(|k| obj.props.get(k).map(|v| (k, v)))
                .filter(|(_, v)| !matches!(v, Value::Undefined))
                .collect();
            if live.is_empty() {
                out.extend_from_slice(b"{}");
                return Ok(());
            }
            out.push(b'{');
            for (i, (k, v)) in live.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                if pretty {
                    out.push(b'\n');
                    push_indent(out, indent + 4);
                }
                encode_string(k, flags, out)?;
                out.push(b':');
                if pretty {
                    out.push(b' ');
                }
                encode_value(v, flags, heap, classes, out, depth + 1, indent + 4)?;
            }
            if pretty {
                out.push(b'\n');
                push_indent(out, indent);
            }
            out.push(b'}');
        }
        Value::Closure(_) | Value::Generator(_) | Value::WeakRef(_) => {
            out.extend_from_slice(b"{}");
        }
        Value::Ref(_) => unreachable!(),
    }
    Ok(())
}

pub fn array_is_list(arr: &PhpArray) -> bool {
    for (expected, (k, _)) in arr.raw_entries().iter().flatten().enumerate() {
        if *k != ArrayKey::Int(expected as i64) {
            return false;
        }
    }
    true
}

fn push_indent(out: &mut Vec<u8>, spaces: usize) {
    for _ in 0..spaces {
        out.push(b' ');
    }
}

fn encode_string(bytes: &[u8], flags: i64, out: &mut Vec<u8>) -> Result<(), String> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| "Malformed UTF-8 characters, possibly incorrectly encoded".to_string())?;
    let unescaped_slashes = (flags & JSON_UNESCAPED_SLASHES) != 0;
    let unescaped_unicode = (flags & JSON_UNESCAPED_UNICODE) != 0;
    let hex_tag = (flags & JSON_HEX_TAG) != 0;

    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '/' if !unescaped_slashes => out.extend_from_slice(b"\\/"),
            '<' if hex_tag => out.extend_from_slice(b"\\u003C"),
            '>' if hex_tag => out.extend_from_slice(b"\\u003E"),
            '\x08' => out.extend_from_slice(b"\\b"),
            '\x0c' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c if !unescaped_unicode && (c as u32) > 0x7f => {
                let mut buf = [0u16; 2];
                for code_unit in c.encode_utf16(&mut buf) {
                    out.extend_from_slice(format!("\\u{code_unit:04x}").as_bytes());
                }
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
    Ok(())
}

/// Decode RFC 8259 JSON bytes into PHP values (`associative = true` -> `PhpArray`, else `stdClass`).
pub fn json_decode(bytes: &[u8], associative: bool, heap: &mut Heap) -> Result<Value, String> {
    let mut parser = JsonParser {
        bytes,
        pos: 0,
        associative,
        depth: 0,
    };
    parser.skip_ws();
    let val = parser.parse_value(heap)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        heap.release_value(&val);
        return Err("Syntax error".to_string());
    }
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    associative: bool,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, heap: &mut Heap) -> Result<Value, String> {
        if self.depth >= 512 {
            return Err("Maximum stack depth exceeded".to_string());
        }
        self.depth += 1;
        let res = self.parse_value_inner(heap);
        self.depth -= 1;
        res
    }

    fn parse_value_inner(&mut self, heap: &mut Heap) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(Value::Null)
                } else {
                    Err("Syntax error".to_string())
                }
            }
            Some(b't') => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(Value::Bool(true))
                } else {
                    Err("Syntax error".to_string())
                }
            }
            Some(b'f') => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(Value::Bool(false))
                } else {
                    Err("Syntax error".to_string())
                }
            }
            Some(b'"') => Ok(Value::Bytes(self.parse_string()?)),
            Some(b'[') => self.parse_array(heap),
            Some(b'{') => self.parse_object(heap),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err("Syntax error".to_string()),
        }
    }

    fn parse_array(&mut self, heap: &mut Heap) -> Result<Value, String> {
        self.pos += 1; // `[`
        let mut arr = PhpArray::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(heap.alloc_array(arr)));
        }
        loop {
            let v = self.parse_value(heap)?;
            arr.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    for (_, ev) in arr.raw_entries().iter().flatten() {
                        heap.release_value(ev);
                    }
                    return Err("Syntax error".to_string());
                }
            }
        }
        Ok(Value::Array(heap.alloc_array(arr)))
    }

    fn parse_object(&mut self, heap: &mut Heap) -> Result<Value, String> {
        self.pos += 1; // `{`
        self.skip_ws();
        if self.associative {
            let mut arr = PhpArray::new();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Value::Array(heap.alloc_array(arr)));
            }
            loop {
                self.skip_ws();
                if self.peek() != Some(b'"') {
                    for (_, ev) in arr.raw_entries().iter().flatten() {
                        heap.release_value(ev);
                    }
                    return Err("Syntax error".to_string());
                }
                let k = self.parse_string()?;
                self.skip_ws();
                if self.peek() != Some(b':') {
                    for (_, ev) in arr.raw_entries().iter().flatten() {
                        heap.release_value(ev);
                    }
                    return Err("Syntax error".to_string());
                }
                self.pos += 1;
                let v = self.parse_value(heap)?;
                let akey = ArrayKey::from_value(&Value::Bytes(k));
                if let Some(old) = arr.insert(akey, v) {
                    heap.release_value(&old);
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => {
                        for (_, ev) in arr.raw_entries().iter().flatten() {
                            heap.release_value(ev);
                        }
                        return Err("Syntax error".to_string());
                    }
                }
            }
            Ok(Value::Array(heap.alloc_array(arr)))
        } else {
            let mut prop_order = Vec::new();
            let mut props = crate::tables::PropMap::new();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Value::Object(heap.alloc_object(ObjectInstance {
                    class_name: b"stdClass".to_vec(),
                    prop_order,
                    props,
                    destroyed: false,
                })));
            }
            loop {
                self.skip_ws();
                if self.peek() != Some(b'"') {
                    for v in props.into_values() {
                        heap.release_value(&v);
                    }
                    return Err("Syntax error".to_string());
                }
                let k = self.parse_string()?;
                self.skip_ws();
                if self.peek() != Some(b':') {
                    for v in props.into_values() {
                        heap.release_value(&v);
                    }
                    return Err("Syntax error".to_string());
                }
                self.pos += 1;
                let v = self.parse_value(heap)?;
                if !props.contains_key(&k) {
                    prop_order.push(k.clone());
                }
                if let Some(old) = props.insert(k, v) {
                    heap.release_value(&old);
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => {
                        for v in props.into_values() {
                            heap.release_value(&v);
                        }
                        return Err("Syntax error".to_string());
                    }
                }
            }
            Ok(Value::Object(heap.alloc_object(ObjectInstance {
                class_name: b"stdClass".to_vec(),
                prop_order,
                props,
                destroyed: false,
            })))
        }
    }

    fn parse_string(&mut self) -> Result<Vec<u8>, String> {
        self.pos += 1; // opening `"`
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b < 0x20 {
                return Err("Control character error".to_string());
            }
            if b == b'\\' {
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err("Syntax error".to_string());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xd800..=0xdbff).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err("Malformed UTF-16 surrogate".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err("Malformed UTF-16 surrogate".to_string());
                            }
                            let cp = 0x10000
                                + ((u32::from(code) - 0xd800) << 10)
                                + (u32::from(low) - 0xdc00);
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "Invalid Unicode scalar".to_string())?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| "Invalid Unicode scalar".to_string())?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                    }
                    _ => return Err("Syntax error".to_string()),
                }
            } else {
                out.push(b);
            }
        }
        Err("Syntax error".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "Syntax error".to_string())?;
        self.pos += 4;
        let s = std::str::from_utf8(slice).map_err(|_| "Syntax error".to_string())?;
        u16::from_str_radix(s, 16).map_err(|_| "Syntax error".to_string())
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut is_float = false;
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("Syntax error".to_string()),
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("Syntax error".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("Syntax error".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "Syntax error".to_string())?;
        if !is_float && let Ok(i) = s.parse::<i64>() {
            return Ok(Value::Int(i));
        }
        let f = s.parse::<f64>().map_err(|_| "Syntax error".to_string())?;
        Ok(Value::Float(f))
    }
}
