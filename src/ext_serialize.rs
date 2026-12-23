//! `serialize()` and `unserialize()`.

use std::collections::HashMap;

use crate::bytecode::ClassKind;
use crate::heap::{ArrayId, ArrayKey, ObjectId, ObjectInstance, PhpArray, normalize_class_name};
use crate::native::{Call, Fail, NativeDecl, NativeResult, string};
use crate::tables::PropMap;
use crate::value::{Value, format_php_float_repr, given_type_name};
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("serialize(mixed $value)", serialize),
    (
        "unserialize(string $data, array $options = [])",
        unserialize,
    ),
];

/// Nesting beyond which PHP gives up on input (`unserialize_max_depth`).
const MAX_DEPTH: usize = 4096;
const INCOMPLETE: &[u8] = b"__PHP_Incomplete_Class";
const INCOMPLETE_NAME: &[u8] = b"__PHP_Incomplete_Class_Name";

// --- Writing ---

#[derive(PartialEq, Eq, Hash)]
enum Identity {
    Object(ObjectId),
    Cell(crate::heap::RefId),
}

struct Writer {
    out: Vec<u8>,
    /// Number of the last value, as `r:` and `R:` count them.
    count: usize,
    seen: HashMap<Identity, usize>,
    /// Results of `__serialize()` and `__sleep()`, kept until the end: their objects must not be
    /// replaced by others with the same identity.
    held: Vec<Value>,
}

fn serialize(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut w = Writer {
        out: Vec::new(),
        count: 0,
        seen: HashMap::new(),
        held: Vec::new(),
    };
    let v = c.args[0].clone();
    let result = write(vm, c, &mut w, &v, 0);
    let held = std::mem::take(&mut w.held);
    vm.release_all(held);
    result.map(|()| Value::bytes(w.out))
}

fn write_text(out: &mut Vec<u8>, text: &[u8]) {
    out.extend(format!("s:{}:\"", text.len()).into_bytes());
    out.extend_from_slice(text);
    out.extend_from_slice(b"\";");
}

fn write_key(out: &mut Vec<u8>, key: &ArrayKey) {
    match key {
        ArrayKey::Int(n) => out.extend(format!("i:{n};").into_bytes()),
        ArrayKey::Bytes(b) => write_text(out, b),
    }
}

fn write_head(out: &mut Vec<u8>, class: &[u8], n: usize) {
    out.extend(format!("O:{}:\"", class.len()).into_bytes());
    out.extend_from_slice(class);
    out.extend(format!("\":{n}:{{").into_bytes());
}

fn write(vm: &mut Vm, c: &mut Call, w: &mut Writer, v: &Value, depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Err(c.throw(vm, b"Error", "Maximum nesting level of serialize() reached"));
    }
    vm.reserve_memory(c.frames, w.out.len())?;
    w.count += 1;
    let shared = matches!(v, Value::Ref(id) if vm.heap.ref_refcount(*id) > 1);
    let inner = vm.heap.deref_value(v).clone();
    let identity = match (&inner, v) {
        (Value::Object(oid), _) => Some(Identity::Object(*oid)),
        (_, Value::Ref(id)) if shared => Some(Identity::Cell(*id)),
        _ => None,
    };
    if let Some(identity) = identity {
        if let Some(&n) = w.seen.get(&identity) {
            let kind = if shared {
                w.count -= 1;
                'R'
            } else {
                'r'
            };
            w.out.extend(format!("{kind}:{n};").into_bytes());
            return Ok(());
        }
        w.seen.insert(identity, w.count);
    }
    match &inner {
        Value::Null | Value::Undefined => w.out.extend_from_slice(b"N;"),
        Value::Bool(b) => w.out.extend(format!("b:{};", u8::from(*b)).into_bytes()),
        Value::Int(n) => w.out.extend(format!("i:{n};").into_bytes()),
        Value::Float(f) => w
            .out
            .extend(format!("d:{};", format_php_float_repr(*f)).into_bytes()),
        Value::Bytes(b) => write_text(&mut w.out, b),
        Value::Resource(_) => w.out.extend_from_slice(b"i:0;"),
        Value::Array(id) => {
            let live = vm.heap.array(*id).raw_entries().iter().flatten();
            let items: Vec<_> = live.cloned().collect();
            w.out.extend(format!("a:{}:{{", items.len()).into_bytes());
            write_items(vm, c, w, &items, depth)?;
        }
        Value::Object(oid) => write_object(vm, c, w, *oid, depth)?,
        other => {
            let msg = format!(
                "Serialization of '{}' is not allowed",
                given_type_name(other, &vm.heap)
            );
            return Err(c.throw(vm, b"Exception", msg));
        }
    }
    Ok(())
}

fn write_items(
    vm: &mut Vm,
    c: &mut Call,
    w: &mut Writer,
    items: &[(ArrayKey, Value)],
    depth: usize,
) -> Result<(), Fail> {
    for (k, v) in items {
        write_key(&mut w.out, k);
        write(vm, c, w, v, depth + 1)?;
    }
    w.out.push(b'}');
    Ok(())
}

fn write_object(
    vm: &mut Vm,
    c: &mut Call,
    w: &mut Writer,
    oid: ObjectId,
    depth: usize,
) -> Result<(), Fail> {
    let class = vm.heap.object(oid).class_name.clone();
    let def = vm.class_def(&class).cloned();
    let shown =
        String::from_utf8_lossy(class.split(|b| *b == 0).next().unwrap_or(&class)).into_owned();
    let refused = class.contains(&0) || vm.heap.native_handle(oid).is_some();
    if refused || is_unserializable(vm, &class) {
        let msg = format!("Serialization of '{shown}' is not allowed");
        return Err(c.throw(vm, b"Exception", msg));
    }
    if let Some(def) = &def {
        if def.kind == ClassKind::Enum {
            let case = vm.heap.object(oid).props.get(b"name").cloned();
            let case = case.map_or_else(Vec::new, |v| v.to_echo_bytes(&vm.heap));
            let name = [&class[..], b":", &case].concat();
            w.out.extend(format!("E:{}:\"", name.len()).into_bytes());
            w.out.extend_from_slice(&name);
            w.out.extend_from_slice(b"\";");
            return Ok(());
        }
        if def.methods.contains_key(b"__serialize".as_slice()) {
            let data = vm.call_object_method(c.frames, oid, b"__serialize", Vec::new(), c.host)?;
            w.held.push(data.clone());
            let Value::Array(id) = data else {
                let msg = format!("{shown}::__serialize() must return an array");
                return Err(c.throw(vm, b"TypeError", msg));
            };
            let live = vm.heap.array(id).raw_entries().iter().flatten();
            let items: Vec<_> = live.cloned().collect();
            write_head(&mut w.out, &class, items.len());
            return write_items(vm, c, w, &items, depth);
        }
    }
    let props = vm.mangled_properties(oid);
    let mut items: Vec<_> = props.raw_entries().iter().flatten().cloned().collect();
    w.held.extend(items.iter().map(|(_, v)| v.clone()));
    // The copy above does not show which values are references.
    let object = vm.heap.object(oid).clone();
    let present = object.prop_order.iter().filter_map(|k| object.props.get(k));
    let present = present.filter(|v| !matches!(v, Value::Undefined));
    for (item, v) in items.iter_mut().zip(present) {
        item.1 = v.clone();
    }
    if let Some(def) = &def {
        let key =
            |k: &ArrayKey| property_key(Some(def.as_ref()), &k.to_value().to_echo_bytes(&vm.heap));
        items.retain(|(k, _)| !is_internal_state(def, &key(k)));
    }
    if let Some(def) = &def
        && def.methods.contains_key(b"__sleep".as_slice())
    {
        let names = vm.call_object_method(c.frames, oid, b"__sleep", Vec::new(), c.host)?;
        w.held.push(names.clone());
        let Value::Array(id) = names else {
            let msg = format!(
                "{shown}::__sleep() should return an array only containing the names of instance-variables to serialize"
            );
            c.warn(vm, msg);
            w.out.extend_from_slice(b"N;");
            return Ok(());
        };
        let live = vm.heap.array(id).raw_entries().iter().flatten();
        let names: Vec<_> = live.map(|(_, v)| v.to_echo_bytes(&vm.heap)).collect();
        // Properties may have changed in `__sleep()`.
        let props = vm.mangled_properties(oid);
        items = props.raw_entries().iter().flatten().cloned().collect();
        w.held.extend(items.iter().map(|(_, v)| v.clone()));
        let own = [b"\0", &class[..], b"\0"].concat();
        let mut chosen = Vec::new();
        for name in names {
            let candidates = [
                name.clone(),
                [&own[..], &name].concat(),
                [b"\0*\0", &name[..]].concat(),
            ];
            let found = items.iter().find(|(k, _)| {
                matches!(k, ArrayKey::Bytes(b) if candidates.iter().any(|c| c.as_slice() == b.as_slice()))
                    || *k == ArrayKey::from_value(&Value::bytes(name.clone()))
            });
            match found {
                Some(item) => chosen.push(item.clone()),
                None => {
                    let msg = format!(
                        "\"{}\" returned as member variable from __sleep() but does not exist",
                        String::from_utf8_lossy(&name)
                    );
                    c.warn(vm, msg);
                }
            }
        }
        items = chosen;
    }
    if class.eq_ignore_ascii_case(INCOMPLETE) {
        let at = items
            .iter()
            .position(|(k, _)| matches!(k, ArrayKey::Bytes(b) if b == INCOMPLETE_NAME));
        if let Some((_, v)) = at.map(|i| items.remove(i)) {
            write_head(&mut w.out, &v.to_echo_bytes(&vm.heap), items.len());
            return write_items(vm, c, w, &items, depth);
        }
    }
    write_head(&mut w.out, &class, items.len());
    write_items(vm, c, w, &items, depth)
}

// --- Reading ---

/// Where a value that `R:` may refer to is stored.
#[derive(Clone)]
enum Place {
    Root,
    Element(ArrayId, ArrayKey),
    Property(ObjectId, Vec<u8>),
}

struct Reader {
    text: Vec<u8>,
    at: usize,
    root: Value,
    places: Vec<Place>,
    /// Calls to make when everything has been read, with the data of `__unserialize()`.
    pending: Vec<(ObjectId, Option<ArrayId>)>,
    allowed: Option<Vec<Vec<u8>>>,
    max_depth: usize,
    /// Values that later ones have replaced. `places` may still point into them.
    replaced: Vec<Value>,
    /// Array that takes the internal state of built-in classes, which data must not set.
    ignored: Option<ArrayId>,
}

enum Bad {
    Input,
    Fail(Fail),
}

impl From<Fail> for Bad {
    fn from(f: Fail) -> Self {
        Self::Fail(f)
    }
}

impl From<crate::host::Diagnostic> for Bad {
    fn from(d: crate::host::Diagnostic) -> Self {
        Self::Fail(d.into())
    }
}

impl Reader {
    fn expect(&mut self, text: &[u8]) -> Result<(), Bad> {
        if !self.text[self.at..].starts_with(text) {
            return Err(Bad::Input);
        }
        self.at += text.len();
        Ok(())
    }

    fn until(&mut self, end: u8) -> Result<&str, Bad> {
        let rest = &self.text[self.at..];
        let n = rest
            .iter()
            .take(64)
            .position(|b| *b == end)
            .ok_or(Bad::Input)?;
        self.at += n + 1;
        std::str::from_utf8(&self.text[self.at - n - 1..self.at - 1]).map_err(|_| Bad::Input)
    }

    fn size(&mut self) -> Result<usize, Bad> {
        let text = self.until(b':')?;
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Bad::Input);
        }
        text.parse().map_err(|_| Bad::Input)
    }

    fn quoted(&mut self) -> Result<Vec<u8>, Bad> {
        let n = self.size()?;
        self.expect(b"\"")?;
        let end = self.at.checked_add(n).filter(|e| *e <= self.text.len());
        let end = end.ok_or(Bad::Input)?;
        let text = self.text[self.at..end].to_vec();
        self.at = end;
        self.expect(b"\"")?;
        Ok(text)
    }

    fn key(&mut self) -> Result<ArrayKey, Bad> {
        match self.text.get(self.at..self.at + 2) {
            Some(b"i:") => {
                self.at += 2;
                let n = self.until(b';')?.parse().map_err(|_| Bad::Input)?;
                Ok(ArrayKey::Int(n))
            }
            Some(b"s:") => {
                self.at += 2;
                let text = self.quoted()?;
                self.expect(b";")?;
                Ok(ArrayKey::bytes(text))
            }
            _ => Err(Bad::Input),
        }
    }

    fn stored(&self, vm: &Vm, place: &Place) -> Option<Value> {
        match place {
            Place::Root => Some(self.root.clone()),
            Place::Element(id, key) => vm.heap.array(*id).get(key).cloned(),
            Place::Property(oid, key) => vm.heap.object(*oid).props.get(key).cloned(),
        }
    }

    /// Put an owned value in its place.
    fn store(&mut self, vm: &mut Vm, place: &Place, v: Value) {
        let old = match place {
            Place::Root => Some(std::mem::replace(&mut self.root, v)),
            Place::Element(id, key) => vm.heap.array_mut(*id).insert(key.clone(), v),
            Place::Property(oid, key) => {
                let object = vm.heap.object_mut(*oid);
                if !object.props.contains_key(key) {
                    object.prop_order.push(key.clone());
                }
                object.props.insert(key.clone(), v)
            }
        };
        self.replaced.extend(old);
    }

    /// Place for a value that is read and then forgotten.
    fn ignored(&mut self, vm: &mut Vm) -> Place {
        let id = *self
            .ignored
            .get_or_insert_with(|| vm.heap.alloc_array(PhpArray::new()));
        Place::Element(id, ArrayKey::Int(vm.heap.array(id).len() as i64))
    }
}

fn unserialize(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut allowed = None;
    let mut max_depth = MAX_DEPTH;
    if let Some(Value::Array(id)) = c.args.get(1) {
        let options = vm.heap.array(*id).clone();
        if let Some(v) = options.get(&ArrayKey::bytes(b"allowed_classes".to_vec())) {
            allowed = match vm.heap.deref_value(v) {
                Value::Array(id) => {
                    let live = vm.heap.array(*id).raw_entries().iter().flatten();
                    Some(
                        live.map(|(_, v)| v.to_echo_bytes(&vm.heap).to_ascii_lowercase())
                            .collect(),
                    )
                }
                Value::Bool(true) => None,
                Value::Bool(false) => Some(Vec::new()),
                v => {
                    let msg = format!(
                        "unserialize(): Option \"allowed_classes\" must be of type array|bool, {} given",
                        given_type_name(v, &vm.heap)
                    );
                    return Err(c.throw(vm, b"TypeError", msg));
                }
            };
        }
        if let Some(v) = options.get(&ArrayKey::bytes(b"max_depth".to_vec())) {
            match vm.heap.deref_value(v) {
                Value::Int(n) if *n >= 0 => {
                    max_depth = if *n == 0 {
                        MAX_DEPTH
                    } else {
                        (*n as usize).min(MAX_DEPTH)
                    };
                }
                Value::Int(_) => {
                    let msg =
                        "unserialize(): Option \"max_depth\" must be greater than or equal to 0";
                    return Err(c.throw(vm, b"ValueError", msg));
                }
                v => {
                    let msg = format!(
                        "unserialize(): Option \"max_depth\" must be of type int, {} given",
                        given_type_name(v, &vm.heap)
                    );
                    return Err(c.throw(vm, b"TypeError", msg));
                }
            }
        }
    }
    let mut r = Reader {
        text: c.bytes(0).to_vec(),
        at: 0,
        root: Value::Null,
        places: Vec::new(),
        pending: Vec::new(),
        allowed,
        max_depth,
        replaced: Vec::new(),
        ignored: None,
    };
    let mut result = read(vm, c, &mut r, Place::Root, 0);
    for (oid, data) in std::mem::take(&mut r.pending) {
        let mut run = || -> Result<(), Fail> {
            let (method, args): (&[u8], _) = match data {
                Some(id) => {
                    vm.heap.retain_array(id);
                    (b"__unserialize", vec![Value::Array(id)])
                }
                None => (b"__wakeup", Vec::new()),
            };
            let v = vm.call_object_method(c.frames, oid, method, args, c.host)?;
            vm.heap.release_value(&v);
            Ok(())
        };
        if result.is_ok() {
            if let Err(e) = run() {
                result = Err(Bad::Fail(e));
                vm.heap.suppress_destructor(oid);
            }
        } else {
            vm.heap.suppress_destructor(oid);
        }
        if let Some(id) = data {
            vm.heap.release_array(id);
        }
        vm.heap.release_object(oid);
    }
    vm.release_all(std::mem::take(&mut r.replaced));
    if let Some(id) = r.ignored {
        vm.heap.release_array(id);
    }
    let root = std::mem::replace(&mut r.root, Value::Null);
    match result {
        Ok(()) => {
            if r.at < r.text.len() {
                let msg = format!(
                    "Extra data starting at offset {} of {} bytes",
                    r.at,
                    r.text.len()
                );
                c.warn(vm, msg);
            }
            let v = vm.heap.clone_deref(&root);
            vm.heap.release_value(&root);
            Ok(v)
        }
        Err(e) => {
            vm.heap.release_value(&root);
            match e {
                Bad::Fail(f) => Err(f),
                Bad::Input => {
                    let msg = format!(
                        "Error at offset {} of {} bytes",
                        r.at.min(r.text.len()),
                        r.text.len()
                    );
                    c.warn(vm, msg);
                    Ok(Value::Bool(false))
                }
            }
        }
    }
}

fn read(vm: &mut Vm, c: &mut Call, r: &mut Reader, place: Place, depth: usize) -> Result<(), Bad> {
    let start = r.at;
    let result = read_value(vm, c, r, place, depth);
    // An error in a simple value is reported where the value starts.
    let nested = match r.text.get(start) {
        Some(b'a' | b'O') => true,
        Some(b'r' | b'R') => r.text[..r.at].ends_with(b";"),
        _ => false,
    };
    if matches!(result, Err(Bad::Input)) && !nested {
        r.at = start;
    }
    result
}

fn read_value(
    vm: &mut Vm,
    c: &mut Call,
    r: &mut Reader,
    place: Place,
    depth: usize,
) -> Result<(), Bad> {
    if r.places.len().is_multiple_of(1024) {
        vm.after_wait(c.frames)?;
    }
    if depth > r.max_depth {
        let msg = format!(
            "Maximum depth of {} exceeded. The depth limit can be changed using the max_depth unserialize() option or the unserialize_max_depth ini setting",
            r.max_depth
        );
        c.warn(vm, msg);
        return Err(Bad::Input);
    }
    let kind = *r.text.get(r.at).ok_or(Bad::Input)?;
    if kind == b'N' {
        r.expect(b"N;")?;
        r.places.push(place.clone());
        r.store(vm, &place, Value::Null);
        return Ok(());
    }
    if r.text.get(r.at + 1) != Some(&b':') {
        return Err(Bad::Input);
    }
    r.at += 2;
    if kind != b'R' {
        r.places.push(place.clone());
    }
    match kind {
        b'b' => {
            let v = match r.until(b';')? {
                "0" => false,
                "1" => true,
                _ => return Err(Bad::Input),
            };
            r.store(vm, &place, Value::Bool(v));
        }
        b'i' => {
            let n = r.until(b';')?.parse().map_err(|_| Bad::Input)?;
            r.store(vm, &place, Value::Int(n));
        }
        b'd' => {
            let f = match r.until(b';')? {
                "INF" => f64::INFINITY,
                "-INF" => f64::NEG_INFINITY,
                "NAN" => f64::NAN,
                t if t
                    .bytes()
                    .any(|b| b.is_ascii_alphabetic() && !matches!(b, b'e' | b'E')) =>
                {
                    return Err(Bad::Input);
                }
                t => t.parse().map_err(|_| Bad::Input)?,
            };
            r.store(vm, &place, Value::Float(f));
        }
        b's' => {
            let text = r.quoted()?;
            r.expect(b";")?;
            r.store(vm, &place, Value::bytes(text));
        }
        b'r' | b'R' => {
            let n: usize = r.until(b';')?.parse().map_err(|_| Bad::Input)?;
            let from = n.checked_sub(1).and_then(|i| r.places.get(i)).cloned();
            let from = from.ok_or(Bad::Input)?;
            let v = r.stored(vm, &from).ok_or(Bad::Input)?;
            if kind == b'r' {
                let v = vm.heap.deref_value(&v).clone();
                if !matches!(v, Value::Object(_)) {
                    return Err(Bad::Input);
                }
                vm.heap.retain_value(&v);
                r.store(vm, &place, v);
                return Ok(());
            }
            let cell = match v {
                Value::Ref(cell) => cell,
                v => {
                    vm.heap.retain_value(&v);
                    let cell = vm.heap.alloc_ref(v);
                    r.store(vm, &from, Value::Ref(cell));
                    cell
                }
            };
            vm.heap.retain_ref(cell);
            r.store(vm, &place, Value::Ref(cell));
        }
        b'a' => {
            let n = r.size()?;
            r.expect(b"{")?;
            let id = vm.heap.alloc_array(PhpArray::new());
            r.store(vm, &place, Value::Array(id));
            read_elements(vm, c, r, id, n, depth)?;
        }
        b'E' => {
            let name = r.quoted()?;
            r.expect(b";")?;
            let i = name.iter().position(|b| *b == b':').ok_or(Bad::Input)?;
            let (class, case) = (&name[..i], &name[i + 1..]);
            // As in PHP, `allowed_classes` is about objects, not enums.
            if !is_written_class_name(class) {
                return Err(Bad::Input);
            }
            let found = vm.ensure_class_loaded(c.frames, class, c.host)?;
            let def = vm
                .class_def(class)
                .filter(|d| found && d.kind == ClassKind::Enum)
                .cloned();
            let Some(def) = def else {
                let msg = if found {
                    format!("Class '{}' is not an enum", String::from_utf8_lossy(class))
                } else {
                    format!("Class '{}' not found", String::from_utf8_lossy(class))
                };
                c.warn(vm, msg);
                return Err(Bad::Input);
            };
            let Some((_, _, oid)) = def.enum_cases.iter().find(|(n, _, _)| n == case) else {
                let msg = format!(
                    "Undefined constant {}::{}",
                    String::from_utf8_lossy(class),
                    String::from_utf8_lossy(case)
                );
                c.warn(vm, msg);
                return Err(Bad::Input);
            };
            vm.heap.retain_object(*oid);
            r.store(vm, &place, Value::Object(*oid));
        }
        b'O' => read_object(vm, c, r, &place, depth)?,
        _ => return Err(Bad::Input),
    }
    Ok(())
}

fn read_elements(
    vm: &mut Vm,
    c: &mut Call,
    r: &mut Reader,
    id: ArrayId,
    n: usize,
    depth: usize,
) -> Result<(), Bad> {
    for _ in 0..n {
        let key = match r.key()? {
            ArrayKey::Bytes(b) => ArrayKey::from_value(&Value::Bytes(b)),
            key => key,
        };
        read(vm, c, r, Place::Element(id, key), depth + 1)?;
    }
    r.expect(b"}")
}

fn read_object(
    vm: &mut Vm,
    c: &mut Call,
    r: &mut Reader,
    place: &Place,
    depth: usize,
) -> Result<(), Bad> {
    let start = r.at - 2;
    let written = r.quoted()?;
    if !is_written_class_name(&written) {
        r.at = start;
        return Err(Bad::Input);
    }
    r.expect(b":")?;
    let n = r.size()?;
    r.expect(b"{")?;
    let permitted = match &r.allowed {
        Some(list) => list.contains(&written.to_ascii_lowercase()),
        None => true,
    };
    // Autoloaders are not asked for classes that PHP itself has.
    let known = permitted
        && if crate::vm::is_builtin_class(&written) {
            vm.load_builtin_class(&normalize_class_name(&written), c.host)
        } else {
            vm.ensure_class_loaded(c.frames, &written, c.host)?
        };
    let def = if known {
        vm.class_def(&written).cloned()
    } else {
        None
    };
    let plain = written.eq_ignore_ascii_case(b"stdClass") && permitted;
    let object = match &def {
        Some(def) => {
            if def.kind == ClassKind::Enum {
                let msg = format!(
                    "Unserialization of enum '{}' is not allowed",
                    String::from_utf8_lossy(&def.name)
                );
                return Err(c.throw(vm, b"Exception", msg).into());
            }
            if crate::vm::uninstantiable_kind(def.kind).is_some() {
                return Err(Bad::Input);
            }
            if is_unserializable(vm, &def.name) {
                let msg = format!(
                    "Unserialization of '{}' is not allowed",
                    String::from_utf8_lossy(&def.name)
                );
                return Err(c.throw(vm, b"Exception", msg).into());
            }
            vm.resolve_class_thunks(c.frames, def, c.host)?;
            vm.allocate_instance(def)
        }
        None if !plain && permitted && crate::vm::is_builtin_class(&written) => {
            let msg = format!(
                "Unserialization of '{}' is not allowed",
                String::from_utf8_lossy(&written)
            );
            return Err(c.throw(vm, b"Exception", msg).into());
        }
        None => {
            let mut object = ObjectInstance {
                class_name: if plain {
                    b"stdClass".to_vec()
                } else {
                    INCOMPLETE.to_vec()
                },
                prop_order: Vec::new(),
                props: PropMap::new(),
                destroyed: false,
            };
            if !plain {
                object.prop_order.push(INCOMPLETE_NAME.to_vec());
                object
                    .props
                    .insert(INCOMPLETE_NAME.to_vec(), string(written.clone()));
            }
            vm.heap.alloc_object(object)
        }
    };
    r.store(vm, place, Value::Object(object));
    let has = |name: &[u8]| def.as_ref().is_some_and(|d| d.methods.contains_key(name));
    if has(b"__unserialize") {
        let data = vm.heap.alloc_array(PhpArray::new());
        vm.heap.retain_object(object);
        // Called for the innermost objects first, as in PHP.
        let result = read_elements(vm, c, r, data, n, depth);
        r.pending.push((object, Some(data)));
        return result;
    }
    for _ in 0..n {
        let name = r.key()?.to_value().to_echo_bytes(&vm.heap);
        let key = property_key(def.as_deref(), &name);
        if def.as_deref().is_some_and(|d| is_internal_state(d, &key)) {
            let place = r.ignored(vm);
            read(vm, c, r, place, depth + 1)?;
            continue;
        }
        if let Some(d) = &def
            && let Some(p) = d.properties.iter().find(|p| p.key == key)
            && let Some(hint) = &p.type_hint
        {
            read(vm, c, r, Place::Property(object, key.clone()), depth + 1)?;
            let v = vm
                .heap
                .object(object)
                .props
                .get(&key)
                .cloned()
                .unwrap_or(Value::Null);
            if vm
                .coerce_typed(&v, hint, true, Some(&p.owner_class), Some(&d.name))
                .is_none()
            {
                let msg = format!(
                    "Cannot assign {} to property {}::${} of type {}",
                    given_type_name(&v, &vm.heap),
                    String::from_utf8_lossy(&d.name),
                    String::from_utf8_lossy(&p.name),
                    crate::value::type_hint_display(hint)
                );
                return Err(c.throw(vm, b"TypeError", msg).into());
            }
            continue;
        }
        read(vm, c, r, Place::Property(object, key), depth + 1)?;
    }
    r.expect(b"}")?;
    if has(b"__wakeup") {
        vm.heap.retain_object(object);
        r.pending.push((object, None));
    }
    Ok(())
}

/// Whether serialized data may name this class.
fn is_written_class_name(name: &[u8]) -> bool {
    crate::vm::is_class_name(name) && name[0] != b'\\'
}

/// Classes that stand for something outside the data, such as a file.
fn is_unserializable(vm: &Vm, class: &[u8]) -> bool {
    [&b"SplFileInfo"[..], b"WeakMap"]
        .iter()
        .any(|c| vm.class_is_instance_of(class, c))
}

/// Whether a property is one that built-in classes keep for themselves and PHP does not have.
fn is_internal_state(def: &crate::heap::ClassDef, key: &[u8]) -> bool {
    def.properties.iter().any(|p| {
        p.key == key
            && p.name.starts_with(b"__")
            && p.visibility == crate::bytecode::Visibility::Private
            && crate::vm::is_builtin_class(&p.owner_class)
    })
}

/// Name a serialized property is stored under in an object.
fn property_key(def: Option<&crate::heap::ClassDef>, name: &[u8]) -> Vec<u8> {
    let Some(rest) = name.strip_prefix(b"\0") else {
        return match def {
            // The visibility may have changed since the data was written.
            Some(d) => match d
                .properties
                .iter()
                .rev()
                .find(|p| p.name == name && !p.is_static)
            {
                Some(p) => p.key.clone(),
                None => name.to_vec(),
            },
            None => name.to_vec(),
        };
    };
    let Some(i) = rest.iter().position(|b| *b == 0) else {
        return name.to_vec();
    };
    let (owner, plain) = (&rest[..i], &rest[i + 1..]);
    let Some(d) = def else {
        return name.to_vec();
    };
    let own = d
        .properties
        .iter()
        .filter(|p| p.name == plain && !p.is_static);
    let exact = own
        .clone()
        .find(|p| p.owner_class.eq_ignore_ascii_case(owner));
    exact
        .or_else(|| own.clone().next_back())
        .map_or_else(|| plain.to_vec(), |p| p.key.clone())
}
