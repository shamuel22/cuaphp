//! Types, classes, objects, and other functions about the running program.

use crate::bytecode::{ClassKind, Visibility};
use crate::heap::{ArrayKey, PhpArray, normalize_class_name};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::{Value, given_type_name};
use crate::vm::Vm;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("is_integer(mixed $value)", |_, c| Ok(Value::Bool(matches!(c.args[0], Value::Int(_))))),
    ("is_long(mixed $value)", |_, c| Ok(Value::Bool(matches!(c.args[0], Value::Int(_))))),
    ("is_double(mixed $value)", |_, c| Ok(Value::Bool(matches!(c.args[0], Value::Float(_))))),
    ("is_scalar(mixed $value)", |_, c| Ok(Value::Bool(matches!(c.args[0], Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Bytes(_))))),
    ("is_iterable(mixed $value)", |vm, c| Ok(Value::Bool(matches!(c.args[0], Value::Array(_)) || instance_of(vm, &c.args[0], b"Traversable")))),
    ("is_countable(mixed $value)", |vm, c| Ok(Value::Bool(matches!(c.args[0], Value::Array(_)) || instance_of(vm, &c.args[0], b"Countable")))),
    ("is_callable(mixed $value, bool $syntax_only = false, mixed &$callable_name = null)", is_callable),
    ("floatval(mixed $value)", |vm, c| Ok(Value::Float(c.args[0].to_float(&vm.heap)))),
    ("doubleval(mixed $value)", |vm, c| Ok(Value::Float(c.args[0].to_float(&vm.heap)))),
    ("settype(mixed &$var, string $type)", settype),
    ("get_debug_type(mixed $value)", debug_type),
    ("get_object_vars(object $object)", get_object_vars),
    ("get_mangled_object_vars(object $object)", |vm, c| {
        let Value::Object(oid) = c.args[0] else { return Ok(Value::Bool(false)) };
        let props = vm.mangled_properties(oid);
        Ok(array_value(vm, props))
    }),
    ("get_class_vars(string $class)", get_class_vars),
    ("get_class_methods(object|string $object_or_class)", get_class_methods),
    ("get_parent_class(object|string $object_or_class = UNKNOWN)", get_parent_class),
    ("get_called_class()", |vm, c| {
        match c.frames.last().and_then(|f| f.called_class.clone()) {
            Some(name) => Ok(string(name)),
            None => Err(c.throw(vm, b"Error", "get_called_class() must be called from within a class")),
        }
    }),
    ("is_a(mixed $object_or_class, string $class, bool $allow_string = false)", |vm, c| is_a(vm, c, false)),
    ("is_subclass_of(mixed $object_or_class, string $class, bool $allow_string = true)", |vm, c| is_a(vm, c, true)),
    ("class_parents(mixed $object_or_class, bool $autoload = true)", |vm, c| relatives(vm, c, Relation::Parents)),
    ("class_implements(mixed $object_or_class, bool $autoload = true)", |vm, c| relatives(vm, c, Relation::Interfaces)),
    ("class_uses(mixed $object_or_class, bool $autoload = true)", |vm, c| relatives(vm, c, Relation::Traits)),
    ("method_exists(mixed $object_or_class, string $method)", method_exists),
    ("property_exists(mixed $object_or_class, string $property)", property_exists),
    ("define(string $constant_name, mixed $value, bool $case_insensitive = false)", define),
    ("trait_exists(string $trait, bool $autoload = true)", |vm, c| {
        let name = c.bytes(0).to_vec();
        let known = if c.boolean(1, true) { vm.ensure_class_loaded(c.frames, &name, c.host)? } else { true };
        Ok(Value::Bool(known && vm.class_def(&name).is_some_and(|d| d.kind == ClassKind::Trait)))
    }),
    ("constant(string $name)", constant),
    ("get_defined_vars()", |vm, c| {
        let vars = vm.visible_variables(c.frames);
        Ok(array_value(vm, vars))
    }),
    ("get_defined_constants(bool $categorize = false)", |vm, _| {
        let mut out = PhpArray::new();
        for (name, v) in crate::constants::all() {
            out.insert(ArrayKey::Bytes(name.into()), v);
        }
        let mut own: Vec<_> = vm.constants.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        own.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, v) in own {
            let v = vm.heap.clone_deref(&v);
            out.insert(ArrayKey::bytes(name), v);
        }
        Ok(array_value(vm, out))
    }),
    ("get_extension_funcs(string $extension)", |_, _| Ok(Value::Bool(false))),
    ("get_error_handler()", |vm, _| {
        let v = vm.error_handlers.last().cloned().unwrap_or(Value::Null);
        Ok(vm.heap.clone_deref(&v))
    }),
    ("get_exception_handler()", |vm, _| {
        let v = vm.exception_handlers.last().cloned().unwrap_or(Value::Null);
        Ok(vm.heap.clone_deref(&v))
    }),
    ("forward_static_call(callable $callback, mixed ...$args)", |vm, c| {
        let (f, args) = (c.args[0].clone(), c.args[1..].to_vec());
        let args = args.iter().map(|v| vm.heap.clone_deref(v)).collect();
        c.invoke(vm, &f, args)
    }),
    ("forward_static_call_array(callable $callback, array $args)", |vm, c| {
        let args = c.args.iter().map(|v| vm.heap.clone_deref(v)).collect();
        c.invoke(vm, &string("call_user_func_array"), args)
    }),
    ("assert(mixed $assertion, mixed $description = null)", assert),
];

/// Whether a value is an object of a class, or of one that extends or implements it.
fn instance_of(vm: &Vm, v: &Value, class: &[u8]) -> bool {
    match v {
        Value::Object(oid) => vm.class_is_instance_of(&vm.heap.object(*oid).class_name, class),
        Value::Generator(_) => vm.class_is_instance_of(b"Generator", class),
        Value::Closure(_) => class.eq_ignore_ascii_case(b"Closure"),
        _ => false,
    }
}

/// Class an "object or class name" argument refers to.
fn class_of(vm: &mut Vm, c: &mut Call, autoload: bool) -> Result<Option<Vec<u8>>, Fail> {
    Ok(match &c.args[0] {
        Value::Object(oid) => Some(vm.heap.object(*oid).class_name.clone()),
        Value::Closure(_) => Some(b"Closure".to_vec()),
        Value::Generator(_) => Some(b"Generator".to_vec()),
        Value::Bytes(name) => {
            let name = name.strip_prefix(b"\\").unwrap_or(name).to_vec();
            if autoload {
                vm.ensure_class_loaded(c.frames, &name, c.host)?;
            }
            match vm.class_def(&name) {
                Some(d) => Some(d.name.clone()),
                None => crate::vm::is_builtin_class(&name).then_some(name),
            }
        }
        _ => None,
    })
}

fn is_callable(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let v = c.args[0].clone();
    let shape = match &v {
        Value::Bytes(_) => true,
        Value::Array(id) => {
            let arr = vm.heap.array(*id);
            let at = |i| arr.get(&ArrayKey::Int(i)).map(|v| vm.heap.deref_value(v));
            arr.len() == 2
                && matches!(at(0), Some(Value::Object(_) | Value::Bytes(_)))
                && matches!(at(1), Some(Value::Bytes(_)))
        }
        _ => false,
    };
    if c.has(2) {
        let name = match &v {
            Value::Bytes(b) => b.to_vec(),
            Value::Closure(_) => b"Closure::__invoke".to_vec(),
            Value::Object(oid) => [&vm.heap.object(*oid).class_name[..], b"::__invoke"].concat(),
            Value::Array(id) if shape => {
                let arr = vm.heap.array(*id);
                let at = |i| arr.get(&ArrayKey::Int(i)).map(|v| vm.heap.deref_value(v));
                let class = match at(0) {
                    Some(Value::Object(oid)) => vm.heap.object(*oid).class_name.clone(),
                    Some(v) => v.to_echo_bytes(&vm.heap),
                    None => Vec::new(),
                };
                let method = at(1).map_or_else(Vec::new, |v| v.to_echo_bytes(&vm.heap));
                [&class[..], b"::", &method].concat()
            }
            v => v.to_echo_bytes(&vm.heap),
        };
        c.assign(vm, 2, string(name));
    }
    if c.boolean(1, false) && shape {
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(vm.is_callable_from(c.frames, &v, c.host)?))
}

fn settype(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let v = c.args[0].clone();
    let kind = c.text(1).to_ascii_lowercase();
    let new = match kind.as_str() {
        "int" | "integer" => Value::Int(v.to_int(&vm.heap)),
        "float" | "double" => Value::Float(v.to_float(&vm.heap)),
        "bool" | "boolean" => Value::Bool(v.to_bool(&vm.heap)),
        "string" => {
            let v = vm.heap.clone_deref(&v);
            string(vm.stringify(c.frames, v, c.host)?)
        }
        "null" => Value::Null,
        "array" => {
            let v = vm.heap.clone_deref(&v);
            vm.cast_to_array(v)
        }
        "object" => {
            let v = vm.heap.clone_deref(&v);
            vm.cast_to_object(v)
        }
        "resource" => {
            return Err(c.throw(vm, b"ValueError", "Cannot convert to resource type"));
        }
        _ => return Err(c.value_error(vm, 1, "type", "must be a valid type")),
    };
    c.assign(vm, 0, new);
    Ok(Value::Bool(true))
}

fn get_object_vars(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Value::Object(oid) = c.args[0] else {
        return Ok(array_value(vm, PhpArray::new()));
    };
    let object = vm.heap.object(oid).clone();
    let class = vm.class_def(&object.class_name).cloned();
    let mut out = PhpArray::new();
    // PHP shows no properties of dates and zones here, unlike in a cast.
    let view = vm.date_view(oid).map(|v| match &v[..] {
        [(name, _), ..] if name == b"from_string" => v,
        _ => Vec::new(),
    });
    for key in &object.prop_order {
        if view.is_some() && crate::date::is_state(&object, key) {
            continue;
        }
        let Some(v) = object
            .props
            .get(key)
            .filter(|v| !matches!(v, Value::Undefined))
        else {
            continue;
        };
        let def = class
            .as_ref()
            .and_then(|d| d.properties.iter().find(|p| p.key == *key));
        let name = match def {
            Some(d) if !vm.can_access(c.frames, &d.owner_class, d.visibility) => continue,
            Some(d) => d.name.clone(),
            None => key.clone(),
        };
        let v = crate::ext_array::keep(vm, v);
        out.insert(ArrayKey::from_value(&Value::bytes(name)), v);
    }
    for (name, v) in view.into_iter().flatten() {
        out.insert(ArrayKey::bytes(name), v);
    }
    Ok(array_value(vm, out))
}

fn get_class_vars(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Some(name) = class_of(vm, c, true)? else {
        return Ok(Value::Bool(false));
    };
    let Some(class) = vm.class_def(&name).cloned() else {
        return Ok(array_value(vm, PhpArray::new()));
    };
    vm.resolve_class_thunks(c.frames, &class, c.host)?;
    let mut out = PhpArray::new();
    for statics in [false, true] {
        for p in class.properties.iter().filter(|p| p.is_static == statics) {
            if !vm.can_access(c.frames, &p.owner_class, p.visibility) {
                continue;
            }
            let v = match class.static_props.get(&p.name) {
                Some(cell) if statics => Value::Ref(*cell),
                _ => p.default_value.clone(),
            };
            let v = match vm.heap.clone_deref(&v) {
                Value::Undefined => continue,
                v => v,
            };
            out.insert(ArrayKey::bytes(p.name.clone()), v);
        }
    }
    Ok(array_value(vm, out))
}

fn get_class_methods(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Some(name) = class_of(vm, c, true)? else {
        let msg = format!(
            "get_class_methods(): Argument #1 ($object_or_class) must be an object or a valid class name, {} given",
            given_type_name(&c.args[0], &vm.heap)
        );
        return Err(c.throw(vm, b"TypeError", msg));
    };
    let mut out = PhpArray::new();
    let Some(class) = vm.class_def(&name).cloned() else {
        return Ok(array_value(vm, out));
    };
    // Those a class declares itself come before the ones it inherits.
    let mut ancestry = vec![class.name.clone()];
    let mut at = class.clone();
    while let Some(parent) = at.parent.as_ref().and_then(|p| vm.class_def(p)).cloned() {
        ancestry.push(parent.name.clone());
        at = parent;
    }
    let mut methods: Vec<_> = class.methods.values().cloned().collect();
    methods.sort_by_key(|m| {
        let age = ancestry.iter().position(|n| *n == m.owner_class);
        (
            age.unwrap_or(usize::MAX),
            m.func_ref.unit.0,
            m.func_ref.func.0,
        )
    });
    for m in methods {
        if vm.can_access(c.frames, &m.owner_class, m.visibility) {
            out.push(string(m.name.clone()));
        }
    }
    Ok(array_value(vm, out))
}

fn get_parent_class(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = if c.has(0) {
        class_of(vm, c, true)?
    } else {
        c.frames.last().and_then(|f| f.declaring_class.clone())
    };
    let parent = name.and_then(|n| vm.class_def(&n)?.parent.clone());
    Ok(match parent {
        Some(p) => string(vm.class_def(&p).map_or(p, |d| d.name.clone())),
        None => Value::Bool(false),
    })
}

fn is_a(vm: &mut Vm, c: &mut Call, only_subclass: bool) -> NativeResult {
    let is_name = matches!(c.args[0], Value::Bytes(_));
    if is_name && !c.boolean(2, only_subclass) {
        return Ok(Value::Bool(false));
    }
    let Some(name) = class_of(vm, c, true)? else {
        return Ok(Value::Bool(false));
    };
    let target = c.bytes(1);
    let same = normalize_class_name(&name) == normalize_class_name(target);
    Ok(Value::Bool(if same {
        !only_subclass
    } else {
        vm.class_is_instance_of(&name, target)
    }))
}

#[derive(Clone, Copy, PartialEq)]
enum Relation {
    Parents,
    Interfaces,
    Traits,
}

/// Interfaces in PHP's order: the parent's, those the class names, then those they extend.
fn interfaces(
    vm: &mut Vm,
    c: &mut Call,
    class: &[u8],
    found: &mut Vec<Vec<u8>>,
) -> Result<(), Fail> {
    let Some(d) = vm.class_def(class).cloned() else {
        return Ok(());
    };
    if let Some(parent) = &d.parent {
        interfaces(vm, c, parent, found)?;
    }
    let mut add = |name: &[u8]| {
        if !found.iter().any(|f| f == name) {
            found.push(name.to_vec());
        }
    };
    // Built into PHP, which adds this one first there.
    if matches!(d.name.as_slice(), b"Exception" | b"Error") {
        add(b"Stringable");
    }
    let mut named = Vec::new();
    for i in &d.interfaces {
        vm.ensure_class_loaded(c.frames, i, c.host)?;
        let i = vm
            .class_def(i)
            .map_or_else(|| i.clone(), |d| d.name.clone());
        add(&i);
        named.push(i);
    }
    if d.methods.contains_key(b"__tostring".as_slice()) {
        add(b"Stringable");
    }
    named.iter().try_for_each(|i| interfaces(vm, c, i, found))
}

fn relatives(vm: &mut Vm, c: &mut Call, what: Relation) -> NativeResult {
    let autoload = c.boolean(1, true);
    let Some(name) = class_of(vm, c, autoload)? else {
        if let Value::Bytes(name) = &c.args[0] {
            let loading = if autoload {
                " and could not be loaded"
            } else {
                ""
            };
            let msg = format!(
                "Class {} does not exist{loading}",
                String::from_utf8_lossy(name)
            );
            c.warn(vm, msg);
            return Ok(Value::Bool(false));
        }
        return Err(not_class_like(vm, c));
    };
    let mut found: Vec<Vec<u8>> = Vec::new();
    match what {
        Relation::Traits => found = vm.used_traits(&name),
        Relation::Parents => {
            let mut at = vm.class_def(&name).cloned();
            while let Some(parent) = at.and_then(|d| d.parent.clone()) {
                at = vm.class_def(&parent).cloned();
                found.push(at.as_ref().map_or(parent, |d| d.name.clone()));
            }
        }
        Relation::Interfaces => {
            interfaces(vm, c, &name, &mut found)?;
        }
    }
    let mut out = PhpArray::new();
    for name in found {
        out.insert(ArrayKey::bytes(name.clone()), string(name));
    }
    Ok(array_value(vm, out))
}

fn constant(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.bytes(0).to_vec();
    if let Some(i) = name.windows(2).position(|w| w == b"::") {
        return Ok(vm.class_constant(c.frames, c.host, &name[..i], &name[i + 2..])?);
    }
    let plain = name.strip_prefix(b"\\").unwrap_or(&name);
    match vm.constant(plain) {
        Some(v) => Ok(vm.heap.clone_deref(&v)),
        None => match plain.to_ascii_lowercase().as_slice() {
            b"true" => Ok(Value::Bool(true)),
            b"false" => Ok(Value::Bool(false)),
            b"null" => Ok(Value::Null),
            _ => {
                let msg = format!("Undefined constant \"{}\"", c.text(0));
                Err(c.throw(vm, b"Error", msg))
            }
        },
    }
}

fn assert(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let off = |v: Option<&str>| matches!(v, Some("0" | "-1" | ""));
    if off(vm.ini.get("zend.assertions")) || c.args[0].to_bool(&vm.heap) {
        return Ok(Value::Bool(true));
    }
    match c.args.get(1).cloned() {
        Some(v @ Value::Object(oid)) if instance_of(vm, &v, b"Throwable") => {
            vm.heap.retain_object(oid);
            Err(Fail::Throw(oid))
        }
        Some(v) if c.given(1) => {
            let v = vm.heap.clone_deref(&v);
            let text = vm.stringify(c.frames, v, c.host)?;
            Err(c.throw(vm, b"AssertionError", String::from_utf8_lossy(&text)))
        }
        _ => Err(c.throw(vm, b"AssertionError", "assert(false)")),
    }
}

fn method_exists(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let method = c.bytes(1).to_ascii_lowercase();
    let is_object = !matches!(c.args[0], Value::Bytes(_));
    let Some(class) = class_of(vm, c, true)? else {
        if is_object {
            return Err(not_class_like(vm, c));
        }
        return Ok(Value::Bool(false));
    };
    if class.eq_ignore_ascii_case(b"Closure") && method == b"__invoke" {
        return Ok(Value::Bool(is_object));
    }
    Ok(Value::Bool(
        match vm
            .class_def(&class)
            .and_then(|d| Some((d, d.methods.get(&method)?)))
        {
            // A private method of an ancestor is not one of the class.
            Some((d, m)) => {
                m.visibility != Visibility::Private || m.owner_class.eq_ignore_ascii_case(&d.name)
            }
            None => false,
        },
    ))
}

fn property_exists(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !matches!(
        c.args[0],
        Value::Bytes(_) | Value::Object(_) | Value::Closure(_) | Value::Generator(_)
    ) {
        return Err(not_class_like(vm, c));
    }
    let Some(class) = class_of(vm, c, true)? else {
        return Ok(Value::Bool(false));
    };
    let name = c.bytes(1);
    let declared = vm.class_def(&class).is_some_and(|d| {
        d.properties.iter().any(|p| {
            let own = p.owner_class.eq_ignore_ascii_case(&d.name);
            p.name == name && (own || p.visibility != Visibility::Private)
        })
    });
    let dynamic = match c.args[0] {
        Value::Object(oid) => vm.heap.object(oid).props.contains_key(name),
        _ => false,
    };
    Ok(Value::Bool(declared || dynamic))
}

fn not_class_like(vm: &mut Vm, c: &Call) -> Fail {
    let msg = format!(
        "{}(): Argument #1 ($object_or_class) must be of type object|string, {} given",
        c.name,
        given_type_name(&c.args[0], &vm.heap)
    );
    c.throw(vm, b"TypeError", msg)
}

fn define(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.bytes(0).to_vec();
    if name.windows(2).any(|w| w == b"::") {
        return Err(c.value_error(vm, 0, "constant_name", "cannot be a class constant"));
    }
    if c.boolean(2, false) {
        c.warn(vm, "Argument #3 ($case_insensitive) is ignored since declaration of case-insensitive constants is no longer supported");
    }
    let name = name.strip_prefix(b"\\").unwrap_or(&name).to_vec();
    if vm.constant(&name).is_some() || name == b"__COMPILER_HALT_OFFSET__" {
        let msg = format!(
            "Constant {} already defined, this will be an error in PHP 9",
            String::from_utf8_lossy(&name)
        );
        c.raise(vm, crate::vm::E_WARNING, msg);
        return Ok(Value::Bool(false));
    }
    let v = std::mem::replace(&mut c.args[1], Value::Null);
    vm.constants.insert(name, v);
    Ok(Value::Bool(true))
}

fn debug_type(vm: &mut Vm, c: &mut Call) -> NativeResult {
    Ok(string(match &c.args[0] {
        Value::Bool(_) => "bool".to_string(),
        Value::Resource(id) if vm.resource_kind(*id) == "Unknown" => {
            "resource (closed)".to_string()
        }
        Value::Resource(id) => format!("resource ({})", vm.resource_kind(*id)),
        v => match given_type_name(v, &vm.heap) {
            name if name.contains('\0') => name.split('\0').next().unwrap_or_default().to_string(),
            name => name,
        },
    }))
}
