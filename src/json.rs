//! JSON encoding and decoding.
//!
//! Neither direction recurses, so the depth a script asks for is not limited by the native stack,
//! and both ask for room before their results grow.

use std::collections::HashSet;

use crate::bytecode::{ClassKind, Visibility};
use crate::heap::normalize_class_name;
use crate::heap::{ArrayId, ArrayKey, Heap, ObjectId, ObjectInstance, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, string};
use crate::value::{Number, Value, format_php_float_json, parse_strict_numeric_string};
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "json_encode(mixed $value, int $flags = 0, int $depth = 512)",
        json_encode_call,
    ),
    (
        "json_decode(string $json, ?bool $associative = null, int $depth = 512, int $flags = 0)",
        json_decode_call,
    ),
    (
        "json_validate(string $json, int $depth = 512, int $flags = 0)",
        json_validate,
    ),
    ("json_last_error()", |vm, _| {
        Ok(Value::Int(vm.last_json_error))
    }),
    ("json_last_error_msg()", |vm, _| {
        Ok(string(message(vm.last_json_error)))
    }),
];

const HEX_TAG: i64 = 1;
const HEX_AMP: i64 = 2;
const HEX_APOS: i64 = 4;
const HEX_QUOT: i64 = 8;
const FORCE_OBJECT: i64 = 16;
const NUMERIC_CHECK: i64 = 32;
const UNESCAPED_SLASHES: i64 = 64;
const PRETTY_PRINT: i64 = 128;
const UNESCAPED_UNICODE: i64 = 256;
const PARTIAL_OUTPUT_ON_ERROR: i64 = 512;
const PRESERVE_ZERO_FRACTION: i64 = 1024;
const UNESCAPED_LINE_TERMINATORS: i64 = 2048;
const OBJECT_AS_ARRAY: i64 = 1;
const BIGINT_AS_STRING: i64 = 2;
const INVALID_UTF8_IGNORE: i64 = 1 << 20;
const INVALID_UTF8_SUBSTITUTE: i64 = 1 << 21;
const THROW_ON_ERROR: i64 = 1 << 22;

/// Values of the `JSON_ERROR_*` constants.
const DEPTH: i64 = 1;
const STATE_MISMATCH: i64 = 2;
const CTRL_CHAR: i64 = 3;
const SYNTAX: i64 = 4;
const UTF8: i64 = 5;
const RECURSION: i64 = 6;
const INF_OR_NAN: i64 = 7;
const UNSUPPORTED_TYPE: i64 = 8;
const INVALID_PROPERTY_NAME: i64 = 9;
const UTF16: i64 = 10;
const NON_BACKED_ENUM: i64 = 11;

fn message(code: i64) -> &'static str {
    match code {
        0 => "No error",
        DEPTH => "Maximum stack depth exceeded",
        STATE_MISMATCH => "State mismatch (invalid or malformed JSON)",
        CTRL_CHAR => "Control character error, possibly incorrectly encoded",
        SYNTAX => "Syntax error",
        UTF8 => "Malformed UTF-8 characters, possibly incorrectly encoded",
        RECURSION => "Recursion detected",
        INF_OR_NAN => "Inf and NaN cannot be JSON encoded",
        UNSUPPORTED_TYPE => "Type is not supported",
        INVALID_PROPERTY_NAME => "The decoded property name is invalid",
        UTF16 => "Single unpaired UTF-16 surrogate in unicode escape",
        NON_BACKED_ENUM => "Non-backed enums have no default serialization",
        _ => "Unknown error",
    }
}

/// Why encoding or decoding ended early.
pub(crate) enum Stop {
    /// One of the `JSON_ERROR_*` codes.
    Json(i64),
    Fail(Fail),
}

impl From<Fail> for Stop {
    fn from(fail: Fail) -> Self {
        Self::Fail(fail)
    }
}

// --- Encoding ---

/// What encoding needs from its surroundings.
trait Source {
    fn heap(&mut self) -> &mut Heap;
    /// Fail unless `bytes` more may be allocated.
    fn room(&mut self, bytes: usize) -> Result<(), Stop>;
    /// What to encode for an object.
    fn open(&mut self, oid: ObjectId) -> Result<Open, Stop>;
    /// Owned values of the properties encoding shows.
    fn properties(&mut self, oid: ObjectId) -> Vec<(Vec<u8>, Value)>;
}

enum Open {
    /// Owned value that stands for the object.
    Value(Value),
    /// Owned property values.
    Properties(Vec<(Vec<u8>, Value)>),
}

/// An array or object being written.
struct Level {
    items: Items,
    /// Next item, or position in the array's entries.
    next: usize,
    list: bool,
    written: bool,
    /// Owned handles that count as "inside" until the level ends.
    within: Vec<Value>,
}

enum Items {
    Array(ArrayId),
    Properties(Vec<(Vec<u8>, Value)>),
}

struct Encoder<'a, S: Source> {
    source: &'a mut S,
    flags: i64,
    depth: usize,
    out: Vec<u8>,
    levels: Vec<Level>,
    arrays: HashSet<ArrayId>,
    objects: HashSet<ObjectId>,
    /// First error passed over because of `JSON_PARTIAL_OUTPUT_ON_ERROR`.
    error: i64,
}

/// Bytes written between checks for room.
const STRIDE: usize = 64 * 1024;

impl<S: Source> Encoder<'_, S> {
    fn has(&self, flag: i64) -> bool {
        self.flags & flag != 0
    }

    /// Report an error; with partial output, write `instead` and go on.
    fn problem(&mut self, code: i64, instead: &[u8]) -> Result<(), Stop> {
        if !self.has(PARTIAL_OUTPUT_ON_ERROR) {
            return Err(Stop::Json(code));
        }
        self.error = code;
        self.out.extend_from_slice(instead);
        Ok(())
    }

    /// Make sure that growing the output by a stride cannot exceed the limits.
    fn make_room(&mut self) -> Result<(), Stop> {
        if self.out.capacity() - self.out.len() < STRIDE {
            let more = self.out.len().max(STRIDE);
            self.source.room(self.out.len() + more)?;
            self.out.reserve(more);
        }
        Ok(())
    }

    fn new_line(&mut self) {
        if self.has(PRETTY_PRINT) {
            self.out.push(b'\n');
            self.out
                .resize(self.out.len() + 4 * self.levels.len(), b' ');
        }
    }

    /// Encode an owned value.
    fn run(&mut self, value: Value) -> Result<(), Stop> {
        self.start(value)?;
        while !self.levels.is_empty() {
            match self.next_item()? {
                Some(v) => self.start(v)?,
                None => self.finish_level()?,
            }
        }
        Ok(())
    }

    /// Write separator and name of the next item of the innermost level and return its value.
    fn next_item(&mut self) -> Result<Option<Value>, Stop> {
        let Some(level) = self.levels.last_mut() else {
            return Ok(None);
        };
        let (name, value) = match &mut level.items {
            Items::Array(id) => {
                let entries = self.source.heap().array(*id).raw_entries();
                let rest = entries.get(level.next..).unwrap_or_default();
                let Some(skip) = rest.iter().position(Option::is_some) else {
                    return Ok(None);
                };
                level.next += skip + 1;
                let Some((k, v)) = rest[skip].clone() else {
                    return Ok(None);
                };
                let name = (!level.list).then(|| match k {
                    ArrayKey::Int(n) => n.to_string().into_bytes(),
                    ArrayKey::Bytes(b) => b.clone(),
                });
                (name, self.source.heap().clone_deref(&v))
            }
            Items::Properties(props) => {
                let Some((name, value)) = props.get_mut(level.next) else {
                    return Ok(None);
                };
                level.next += 1;
                let value = std::mem::replace(value, Value::Null);
                (Some(std::mem::take(name)), value)
            }
        };
        if std::mem::replace(&mut level.written, true) {
            self.out.push(b',');
        }
        self.new_line();
        if let Some(name) = name {
            if let Err(stop) = self.text(&name, b"\"\"") {
                self.source.heap().release_value(&value);
                return Err(stop);
            }
            self.out.push(b':');
            if self.has(PRETTY_PRINT) {
                self.out.push(b' ');
            }
        }
        Ok(Some(value))
    }

    fn finish_level(&mut self) -> Result<(), Stop> {
        let too_deep = self.levels.len() > self.depth;
        let Some(level) = self.levels.pop() else {
            return Ok(());
        };
        self.new_line();
        self.out.push(if level.list { b']' } else { b'}' });
        self.release(level);
        if too_deep {
            self.problem(DEPTH, b"")?;
        }
        Ok(())
    }

    fn release(&mut self, level: Level) {
        for v in &level.within {
            match v {
                Value::Array(id) => self.arrays.remove(id),
                Value::Object(id) => self.objects.remove(id),
                _ => false,
            };
            self.source.heap().release_value(v);
        }
        if let Items::Properties(props) = level.items {
            for (_, v) in props {
                self.source.heap().release_value(&v);
            }
        }
    }

    /// Write an owned scalar, or open a level for an owned array or object.
    fn start(&mut self, mut value: Value) -> Result<(), Stop> {
        // Objects that stand for each other through `jsonSerialize()`.
        let mut within = Vec::new();
        let result = loop {
            if let Err(stop) = self.make_room() {
                self.source.heap().release_value(&value);
                break Err(stop);
            }
            let oid = match value {
                Value::Array(id) => break self.open_array(id, &mut within),
                Value::Object(oid) => oid,
                Value::Ref(_) => {
                    let inner = self.source.heap().clone_deref(&value);
                    self.source.heap().release_value(&value);
                    value = inner;
                    continue;
                }
                other => break self.scalar(other),
            };
            if self.objects.contains(&oid) && within.last() != Some(&value) {
                self.source.heap().release_value(&value);
                break self.problem(RECURSION, b"null");
            }
            let again = !self.objects.insert(oid);
            if again {
                // `jsonSerialize()` returned the object itself: its properties are meant.
                self.source.heap().release_value(&value);
                break self.open_properties(oid, &mut within);
            }
            within.push(value);
            match self.source.open(oid) {
                Err(Stop::Json(code)) => break self.problem(code, b"0"),
                Err(stop) => break Err(stop),
                Ok(Open::Value(v)) => value = v,
                Ok(Open::Properties(props)) => break self.push_properties(props, &mut within),
            }
        };
        if !within.is_empty() {
            self.release(Level {
                items: Items::Properties(Vec::new()),
                next: 0,
                list: false,
                written: false,
                within,
            });
        }
        result
    }

    fn open_array(&mut self, id: ArrayId, within: &mut Vec<Value>) -> Result<(), Stop> {
        let value = Value::Array(id);
        let arr = self.source.heap().array(id);
        let empty = arr.is_empty();
        let list = !self.has(FORCE_OBJECT) && array_is_list(self.source.heap().array(id));
        if empty {
            self.source.heap().release_value(&value);
            self.out.extend_from_slice(if list { b"[]" } else { b"{}" });
            return Ok(());
        }
        if !self.arrays.insert(id) {
            self.source.heap().release_value(&value);
            return self.problem(RECURSION, b"null");
        }
        within.push(value);
        self.push_level(Items::Array(id), list, within)
    }

    fn open_properties(&mut self, oid: ObjectId, within: &mut Vec<Value>) -> Result<(), Stop> {
        let props = self.source.properties(oid);
        self.push_properties(props, within)
    }

    fn push_properties(
        &mut self,
        props: Vec<(Vec<u8>, Value)>,
        within: &mut Vec<Value>,
    ) -> Result<(), Stop> {
        if props.is_empty() {
            self.out.extend_from_slice(b"{}");
            return Ok(());
        }
        self.push_level(Items::Properties(props), false, within)
    }

    fn push_level(
        &mut self,
        items: Items,
        list: bool,
        within: &mut Vec<Value>,
    ) -> Result<(), Stop> {
        self.levels.push(Level {
            items,
            next: 0,
            list,
            written: false,
            within: std::mem::take(within),
        });
        if self.levels.len() > self.depth && !self.has(PARTIAL_OUTPUT_ON_ERROR) {
            return Err(Stop::Json(DEPTH));
        }
        self.out.push(if list { b'[' } else { b'{' });
        Ok(())
    }

    fn scalar(&mut self, value: Value) -> Result<(), Stop> {
        match &value {
            Value::Undefined | Value::Null => self.out.extend_from_slice(b"null"),
            Value::Bool(true) => self.out.extend_from_slice(b"true"),
            Value::Bool(false) => self.out.extend_from_slice(b"false"),
            Value::Int(n) => self.out.extend_from_slice(n.to_string().as_bytes()),
            Value::Float(f) => return self.float(*f),
            Value::Bytes(b) => {
                if self.has(NUMERIC_CHECK) {
                    match parse_strict_numeric_string(b) {
                        Some(Number::Int(n)) => {
                            self.out.extend_from_slice(n.to_string().as_bytes());
                            return Ok(());
                        }
                        Some(Number::Float(f)) if f.is_finite() => return self.float(f),
                        _ => {}
                    }
                }
                return self.text(b, b"null");
            }
            Value::Resource(_) => return self.problem(UNSUPPORTED_TYPE, b"null"),
            _ => {
                self.source.heap().release_value(&value);
                self.out.extend_from_slice(b"{}");
            }
        }
        Ok(())
    }

    fn float(&mut self, f: f64) -> Result<(), Stop> {
        if !f.is_finite() {
            return self.problem(INF_OR_NAN, b"0");
        }
        let text = format_php_float_json(f);
        self.out.extend_from_slice(text.as_bytes());
        if self.has(PRESERVE_ZERO_FRACTION) && !text.contains(['.', 'e']) {
            self.out.extend_from_slice(b".0");
        }
        Ok(())
    }

    /// Write a string, or `instead` if it is not UTF-8 and partial output is wanted.
    fn text(&mut self, bytes: &[u8], instead: &[u8]) -> Result<(), Stop> {
        let start = self.out.len();
        self.out.push(b'"');
        let mut rest = bytes;
        while !rest.is_empty() {
            self.make_room()?;
            // A stride of input that ends between characters; escapes take up to six times that.
            let mut end = rest.len().min(STRIDE / 8);
            while end < rest.len() && end > 0 && rest[end] & 0xc0 == 0x80 {
                end -= 1;
            }
            let (chunk, tail) = rest.split_at(if end == 0 { rest.len() } else { end });
            rest = tail;
            for part in chunk.utf8_chunks() {
                self.escape(part.valid());
                if part.invalid().is_empty() || self.has(INVALID_UTF8_IGNORE) {
                    continue;
                }
                if !self.has(INVALID_UTF8_SUBSTITUTE) {
                    self.out.truncate(start);
                    return self.problem(UTF8, instead);
                }
                self.escape("\u{fffd}");
            }
        }
        self.out.push(b'"');
        Ok(())
    }

    fn escape(&mut self, text: &str) {
        for ch in text.chars() {
            let short: &[u8] = match ch {
                '"' if self.has(HEX_QUOT) => b"\\u0022",
                '"' => b"\\\"",
                '\\' => b"\\\\",
                '/' if !self.has(UNESCAPED_SLASHES) => b"\\/",
                '<' if self.has(HEX_TAG) => b"\\u003C",
                '>' if self.has(HEX_TAG) => b"\\u003E",
                '&' if self.has(HEX_AMP) => b"\\u0026",
                '\'' if self.has(HEX_APOS) => b"\\u0027",
                '\x08' => b"\\b",
                '\x0c' => b"\\f",
                '\n' => b"\\n",
                '\r' => b"\\r",
                '\t' => b"\\t",
                ' '..='\x7f' => {
                    self.out.push(ch as u8);
                    continue;
                }
                _ => b"",
            };
            if !short.is_empty() {
                self.out.extend_from_slice(short);
                continue;
            }
            let line_end = matches!(ch, '\u{2028}' | '\u{2029}');
            let raw = ch > '\x7f'
                && self.has(UNESCAPED_UNICODE)
                && (!line_end || self.has(UNESCAPED_LINE_TERMINATORS));
            if raw {
                let mut buf = [0; 4];
                self.out
                    .extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                continue;
            }
            for unit in ch.encode_utf16(&mut [0; 2]) {
                self.out
                    .extend_from_slice(format!("\\u{unit:04x}").as_bytes());
            }
        }
    }
}

/// Owned values of the properties `shown` selects, in order.
fn plain_properties(
    heap: &mut Heap,
    oid: ObjectId,
    shown: &dyn Fn(&[u8]) -> bool,
) -> Vec<(Vec<u8>, Value)> {
    let object = heap.object(oid);
    let props: Vec<_> = object
        .prop_order
        .iter()
        .filter(|k| shown(k))
        .filter_map(|k| Some((k.clone(), object.props.get(k)?.clone())))
        .filter(|(_, v)| !matches!(v, Value::Undefined))
        .collect();
    props
        .into_iter()
        .map(|(k, v)| (k, heap.clone_deref(&v)))
        .collect()
}

/// Encode an owned value. Returns the text and the error that partial output passed over.
fn encode<S: Source>(
    source: &mut S,
    value: Value,
    flags: i64,
    depth: usize,
) -> Result<(Vec<u8>, i64), Stop> {
    let mut encoder = Encoder {
        source,
        flags,
        depth,
        out: Vec::new(),
        levels: Vec::new(),
        arrays: HashSet::new(),
        objects: HashSet::new(),
        error: 0,
    };
    let done = encoder.run(value);
    while let Some(level) = encoder.levels.pop() {
        encoder.release(level);
    }
    done?;
    let mut out = encoder.out;
    out.shrink_to_fit();
    Ok((out, encoder.error))
}

/// A heap on its own, without classes.
struct Plain<'a>(&'a mut Heap);

impl Source for Plain<'_> {
    fn heap(&mut self) -> &mut Heap {
        self.0
    }

    fn room(&mut self, _: usize) -> Result<(), Stop> {
        Ok(())
    }

    fn open(&mut self, oid: ObjectId) -> Result<Open, Stop> {
        Ok(Open::Properties(self.properties(oid)))
    }

    fn properties(&mut self, oid: ObjectId) -> Vec<(Vec<u8>, Value)> {
        plain_properties(self.0, oid, &|_| true)
    }
}

/// Encode an array of a heap that belongs to no VM. Fails for data JSON cannot represent.
pub fn encode_array(id: ArrayId, heap: &mut Heap) -> Option<Vec<u8>> {
    heap.retain_value(&Value::Array(id));
    match encode(&mut Plain(heap), Value::Array(id), 0, 512) {
        Ok((out, _)) => Some(out),
        Err(_) => None,
    }
}

struct Script<'a, 'b, 'c> {
    vm: &'a mut Vm,
    c: &'a mut Call<'b, 'c>,
}

impl Source for Script<'_, '_, '_> {
    fn heap(&mut self) -> &mut Heap {
        &mut self.vm.heap
    }

    fn room(&mut self, bytes: usize) -> Result<(), Stop> {
        let reserved = self.vm.reserve_memory(self.c.frames, bytes);
        reserved.map_err(|diag| Stop::Fail(diag.into()))
    }

    fn open(&mut self, oid: ObjectId) -> Result<Open, Stop> {
        let name = self.vm.heap.object(oid).class_name.clone();
        let def = self.vm.classes.get(&normalize_class_name(&name)).cloned();
        let Some(def) = def else {
            return Ok(Open::Properties(self.properties(oid)));
        };
        if self.vm.class_is_instance_of(&name, b"JsonSerializable")
            && let Some(method) = def.methods.get(b"jsonserialize".as_slice()).cloned()
        {
            let value = self.vm.invoke_method_returning_value(
                self.c.frames,
                method,
                Some(oid),
                name,
                Vec::new(),
                self.c.host,
            );
            return match value {
                Ok(v) => Ok(Open::Value(v)),
                Err(diag) => Err(Stop::Fail(diag.into())),
            };
        }
        if def.kind == ClassKind::Enum {
            let backing = self.vm.heap.object(oid).props.get(b"value".as_slice());
            return match backing.cloned() {
                Some(v) if def.enum_backing.is_some() => {
                    Ok(Open::Value(self.vm.heap.clone_deref(&v)))
                }
                _ => Err(Stop::Json(NON_BACKED_ENUM)),
            };
        }
        if let Some(storage) = self.vm.array_object_storage(oid) {
            let entries: Vec<_> = match storage {
                Value::Array(id) => {
                    let entries = self.vm.heap.array(id).raw_entries().iter().flatten();
                    entries.cloned().collect()
                }
                _ => Vec::new(),
            };
            let props = entries.into_iter().map(|(k, v)| {
                let name = k.to_value().to_echo_bytes(&self.vm.heap);
                (name, self.vm.heap.clone_deref(&v))
            });
            return Ok(Open::Properties(props.collect()));
        }
        Ok(Open::Properties(self.properties(oid)))
    }

    fn properties(&mut self, oid: ObjectId) -> Vec<(Vec<u8>, Value)> {
        let name = normalize_class_name(&self.vm.heap.object(oid).class_name);
        let def = self.vm.classes.get(&name).cloned();
        plain_properties(&mut self.vm.heap, oid, &|key| {
            let props = def.iter().flat_map(|d| &d.properties);
            let known = props.into_iter().find(|p| p.key == key);
            known.is_none_or(|p| p.visibility == Visibility::Public)
        })
    }
}

pub fn array_is_list(arr: &PhpArray) -> bool {
    let mut entries = arr.raw_entries().iter().flatten().enumerate();
    entries.all(|(expected, (k, _))| *k == ArrayKey::Int(expected as i64))
}

// --- Decoding ---

/// An array or object being read, whose children are owned.
enum Node {
    List(PhpArray),
    Map(PhpArray, Vec<u8>),
    Object(ObjectInstance, Vec<u8>),
}

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    flags: i64,
    depth: usize,
}

/// Decode a document. `room` tells whether decoding may go on; it is asked as values are created.
fn decode(
    bytes: &[u8],
    flags: i64,
    depth: usize,
    heap: &mut Heap,
    room: &mut dyn FnMut() -> bool,
) -> Result<Value, Option<i64>> {
    let mut decoder = Decoder {
        bytes,
        pos: 0,
        flags,
        depth,
    };
    let mut nodes = Vec::new();
    let result = decoder.document(&mut nodes, heap, room);
    for node in nodes {
        let children: Vec<Value> = match node {
            Node::List(arr) | Node::Map(arr, _) => {
                let entries = arr.raw_entries().iter().flatten();
                entries.map(|(_, v)| v.clone()).collect()
            }
            Node::Object(object, _) => object.props.into_values().collect(),
        };
        for v in children {
            heap.release_value(&v);
        }
    }
    result
}

/// Decode a document into arrays, with default limits.
pub fn decode_array(bytes: &[u8], heap: &mut Heap) -> Option<Value> {
    decode(bytes, OBJECT_AS_ARRAY, 512, heap, &mut || true).ok()
}

impl Decoder<'_> {
    fn has(&self, flag: i64) -> bool {
        self.flags & flag != 0
    }

    /// Next byte that is not white space.
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
        self.bytes.get(self.pos).copied()
    }

    /// Error for a token that cannot be here.
    fn unexpected(&mut self) -> i64 {
        match self.peek() {
            Some(b) if b < 0x20 => CTRL_CHAR,
            Some(b) if b >= 0x80 => {
                let rest = &self.bytes[self.pos..self.bytes.len().min(self.pos + 4)];
                match rest.utf8_chunks().next() {
                    Some(first) if !first.valid().is_empty() => SYNTAX,
                    _ => UTF8,
                }
            }
            Some(b'"') => self.string().err().unwrap_or(SYNTAX),
            _ => SYNTAX,
        }
    }

    fn document(
        &mut self,
        nodes: &mut Vec<Node>,
        heap: &mut Heap,
        room: &mut dyn FnMut() -> bool,
    ) -> Result<Value, Option<i64>> {
        let mut count = 0u32;
        loop {
            count = count.wrapping_add(1);
            if count.is_multiple_of(256) && !room() {
                return Err(None);
            }
            // A value starts here.
            let mut value = match self.peek() {
                Some(open @ (b'[' | b'{')) => {
                    self.pos += 1;
                    if nodes.len() + 1 >= self.depth {
                        return Err(Some(DEPTH));
                    }
                    let close = if open == b'[' { b']' } else { b'}' };
                    let node = if open == b'[' {
                        Node::List(PhpArray::new())
                    } else if self.has(OBJECT_AS_ARRAY) {
                        Node::Map(PhpArray::new(), Vec::new())
                    } else {
                        let object = ObjectInstance {
                            class_name: b"stdClass".to_vec(),
                            prop_order: Vec::new(),
                            props: crate::tables::PropMap::new(),
                            destroyed: false,
                        };
                        Node::Object(object, Vec::new())
                    };
                    nodes.push(node);
                    if self.peek() != Some(close) {
                        self.name(nodes)?;
                        continue;
                    }
                    self.pos += 1;
                    close_node(nodes, heap)
                }
                _ => self.scalar()?,
            };
            // A value ends here.
            loop {
                let Some(node) = nodes.last_mut() else {
                    if self.peek().is_some() {
                        let code = self.unexpected();
                        heap.release_value(&value);
                        return Err(Some(code));
                    }
                    return Ok(value);
                };
                let old = match node {
                    Node::List(arr) => {
                        arr.push(value);
                        None
                    }
                    Node::Map(arr, name) => {
                        let name = Value::Bytes(std::mem::take(name));
                        arr.insert(ArrayKey::from_value(&name), value)
                    }
                    Node::Object(object, name) => {
                        let name = std::mem::take(name);
                        if !object.props.contains_key(&name) {
                            object.prop_order.push(name.clone());
                        }
                        object.props.insert(name, value)
                    }
                };
                let list = matches!(node, Node::List(_));
                if let Some(old) = old {
                    heap.release_value(&old);
                }
                match self.peek() {
                    Some(b',') => {
                        self.pos += 1;
                        self.name(nodes)?;
                        break;
                    }
                    Some(b @ (b']' | b'}')) => {
                        if (b == b']') != list {
                            return Err(Some(STATE_MISMATCH));
                        }
                        self.pos += 1;
                        value = close_node(nodes, heap);
                    }
                    _ => return Err(Some(self.unexpected())),
                }
            }
        }
    }

    /// Read `"name":` if the innermost node is an object.
    fn name(&mut self, nodes: &mut [Node]) -> Result<(), i64> {
        let (name, object) = match nodes.last_mut() {
            Some(Node::Map(_, name)) => (name, false),
            Some(Node::Object(_, name)) => (name, true),
            _ => return Ok(()),
        };
        if self.peek() != Some(b'"') {
            return Err(self.unexpected());
        }
        *name = self.string()?;
        if object && name.first() == Some(&0) {
            return Err(INVALID_PROPERTY_NAME);
        }
        if self.peek() != Some(b':') {
            return Err(self.unexpected());
        }
        self.pos += 1;
        Ok(())
    }

    fn scalar(&mut self) -> Result<Value, i64> {
        let first = self.peek();
        if first == Some(b'"') {
            return self.string().map(Value::Bytes);
        }
        if matches!(first, Some(b'-' | b'0'..=b'9')) {
            return self.number();
        }
        let rest = &self.bytes[self.pos..];
        for (word, value) in [
            (&b"null"[..], Value::Null),
            (b"true", Value::Bool(true)),
            (b"false", Value::Bool(false)),
        ] {
            if rest.starts_with(word) {
                self.pos += word.len();
                return Ok(value);
            }
        }
        Err(self.unexpected())
    }

    fn digits(&mut self) -> bool {
        let start = self.pos;
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn number(&mut self) -> Result<Value, i64> {
        let start = self.pos;
        if self.bytes[start] == b'-' {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'0') {
            self.pos += 1;
        } else if !self.digits() {
            return Err(SYNTAX);
        }
        let mut end = self.pos;
        if self.bytes.get(end) == Some(&b'.') {
            self.pos += 1;
            if self.digits() {
                end = self.pos;
            }
        }
        self.pos = end;
        if matches!(self.bytes.get(end), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits() {
                end = self.pos;
            }
            self.pos = end;
        }
        let text = std::str::from_utf8(&self.bytes[start..end]).map_err(|_| SYNTAX)?;
        if !text.contains(['.', 'e', 'E']) {
            if let Ok(n) = text.parse() {
                return Ok(Value::Int(n));
            }
            if self.has(BIGINT_AS_STRING) {
                return Ok(string(text));
            }
        }
        text.parse().map(Value::Float).map_err(|_| SYNTAX)
    }

    fn string(&mut self) -> Result<Vec<u8>, i64> {
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let rest = &self.bytes[self.pos..];
            let run = rest
                .iter()
                .position(|b| matches!(b, b'"' | b'\\' | 0..=0x1f))
                .ok_or(CTRL_CHAR)?;
            for part in rest[..run].utf8_chunks() {
                out.extend_from_slice(part.valid().as_bytes());
                if part.invalid().is_empty() || self.has(INVALID_UTF8_IGNORE) {
                    continue;
                }
                if !self.has(INVALID_UTF8_SUBSTITUTE) {
                    return Err(UTF8);
                }
                out.extend_from_slice("\u{fffd}".as_bytes());
            }
            self.pos += run + 1;
            match rest[run] {
                b'"' => return Ok(out),
                b'\\' => self.escape(&mut out)?,
                _ => return Err(CTRL_CHAR),
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), i64> {
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err(SYNTAX);
        };
        self.pos += 1;
        out.push(match b {
            b'"' | b'\\' | b'/' => b,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => {
                let mut units = vec![self.hex4().ok_or(SYNTAX)?];
                if (0xd800..0xdc00).contains(&units[0])
                    && self.bytes[self.pos..].starts_with(b"\\u")
                {
                    self.pos += 2;
                    units.push(self.hex4().ok_or(SYNTAX)?);
                }
                let text = String::from_utf16(&units).map_err(|_| UTF16)?;
                out.extend_from_slice(text.as_bytes());
                return Ok(());
            }
            _ => return Err(SYNTAX),
        });
        Ok(())
    }

    fn hex4(&mut self) -> Option<u16> {
        let digits = self.bytes.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        digits
            .iter()
            .try_fold(0, |n, b| Some(n << 4 | (*b as char).to_digit(16)? as u16))
    }
}

/// Turn the innermost node into a value.
fn close_node(nodes: &mut Vec<Node>, heap: &mut Heap) -> Value {
    match nodes.pop() {
        Some(Node::List(arr) | Node::Map(arr, _)) => Value::Array(heap.alloc_array(arr)),
        Some(Node::Object(object, _)) => Value::Object(heap.alloc_object(object)),
        None => Value::Null,
    }
}

// --- Functions ---

/// Record an error, or throw it.
fn fail(vm: &mut Vm, c: &Call, code: i64, flags: i64, instead: Value) -> NativeResult {
    if flags & THROW_ON_ERROR == 0 {
        vm.last_json_error = code;
        return Ok(instead);
    }
    let fail = c.throw(vm, b"JsonException", message(code));
    if let Fail::Throw(exc) = &fail {
        let object = vm.heap.object_mut(*exc);
        object.props.insert(b"code".to_vec(), Value::Int(code));
    }
    Err(fail)
}

fn json_encode_call(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let flags = c.int(1, 0);
    let depth = usize::try_from(c.int(2, 512)).unwrap_or(0);
    let value = std::mem::replace(&mut c.args[0], Value::Null);
    // With partial output, exceptions are not thrown.
    let throwing = flags & (THROW_ON_ERROR | PARTIAL_OUTPUT_ON_ERROR) == THROW_ON_ERROR;
    if !throwing {
        vm.last_json_error = 0;
    }
    match encode(&mut Script { vm, c }, value, flags, depth) {
        Ok((out, error)) => {
            if !throwing {
                vm.last_json_error = error;
            }
            Ok(Value::Bytes(out))
        }
        Err(Stop::Fail(fail)) => Err(fail),
        Err(Stop::Json(code)) => {
            let flags = if throwing { flags } else { 0 };
            fail(vm, c, code, flags, Value::Bool(false))
        }
    }
}

/// Decode argument 0 after checking the depth, argument `at`.
fn decode_arg(
    vm: &mut Vm,
    c: &mut Call,
    at: usize,
    flags: i64,
) -> Result<Result<Value, i64>, Fail> {
    let depth = c.int(at, 512);
    if c.bytes(0).is_empty() {
        return Ok(Err(SYNTAX));
    }
    let what = match depth {
        i64::MIN..=0 => "must be greater than 0",
        1..=0x7fff_ffff => "",
        _ => "must be less than or equal to 2147483647",
    };
    if !what.is_empty() {
        return Err(c.value_error(vm, at, "depth", what));
    }
    let (heap, meter) = (&mut vm.heap, &vm.meter);
    let mut room = || !meter.would_exceed_memory(0);
    match decode(c.bytes(0), flags, depth as usize, heap, &mut room) {
        Ok(v) => Ok(Ok(v)),
        Err(Some(code)) => Ok(Err(code)),
        Err(None) => {
            let kind = crate::budget::LimitKind::Memory;
            Err(vm.limit_error(c.frames, kind, 0).into())
        }
    }
}

fn json_decode_call(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut flags = c.int(3, 0);
    if flags & THROW_ON_ERROR == 0 {
        vm.last_json_error = 0;
    }
    if c.given(1) {
        flags &= !OBJECT_AS_ARRAY;
        flags |= i64::from(c.boolean(1, false));
    }
    match decode_arg(vm, c, 2, flags)? {
        Ok(v) => Ok(v),
        Err(code) => fail(vm, c, code, flags, Value::Null),
    }
}

fn json_validate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let flags = c.int(2, 0);
    if flags & !INVALID_UTF8_IGNORE != 0 {
        let what = "must be a valid flag (allowed flags: JSON_INVALID_UTF8_IGNORE)";
        return Err(c.value_error(vm, 2, "flags", what));
    }
    vm.last_json_error = 0;
    match decode_arg(vm, c, 1, flags | OBJECT_AS_ARRAY)? {
        Ok(v) => {
            vm.heap.release_value(&v);
            Ok(Value::Bool(true))
        }
        Err(code) => fail(vm, c, code, 0, Value::Bool(false)),
    }
}

impl Vm {
    /// What an `ArrayObject` or `ArrayIterator` holds, if the object is one.
    pub(crate) fn array_object_storage(&self, oid: ObjectId) -> Option<Value> {
        let object = self.heap.object(oid);
        let def = self
            .classes
            .get(&normalize_class_name(&object.class_name))?;
        let storage = def.properties.iter().find(|p| {
            p.name == b"storage"
                && p.visibility == Visibility::Private
                && matches!(p.owner_class.as_slice(), b"ArrayObject" | b"ArrayIterator")
        })?;
        object.props.get(&storage.key).cloned()
    }
}
