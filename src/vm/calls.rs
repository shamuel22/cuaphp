//! Calls, object creation, closures over callables, and expressions evaluated on first use.

use std::rc::Rc;

use super::{Callee, ResolvedCallable, is_builtin_class};
use super::{uninstantiable_kind, visibility_name};
use crate::bytecode::{
    CallArg, CallSpec, CalleeRef, ClassKind, FnName, FuncId, FuncRef, FunctionChunk, NameRef,
    Program, Reg, UnitId,
};
use crate::heap::{
    ArrayKey, ClassDef, ClosureId, ClosureObject, ForeachTarget, GeneratorStatus, NativeCallable,
    PhpArray, RefId, normalize_class_name,
};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::value::{Value, given_type_name};
use crate::vm::{CallFrame, E_WARNING, NewInstance, Resume, Vm};

type Res<T> = Result<T, Diagnostic>;

/// Code position of the instruction being executed.
pub(crate) struct At<'a> {
    pub(crate) unit: &'a Program,
    pub(crate) unit_id: UnitId,
    pub(crate) chunk: &'a FunctionChunk,
    pub(crate) line: Option<u32>,
}

fn lossy(b: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(b)
}

fn is_relative(class: &[u8]) -> bool {
    [b"self".as_slice(), b"parent", b"static"]
        .iter()
        .any(|k| class.eq_ignore_ascii_case(k))
}

/// Receives what an iterable yields. Returns whether to go on.
pub(crate) type Each<'a> =
    dyn FnMut(&mut Vm, &mut Vec<CallFrame>, &mut dyn Host, Value, Value) -> Res<bool> + 'a;

impl Vm {
    /// Write the result of a built-in to `dst`, or propagate its exception.
    pub(super) fn deliver(
        &mut self,
        frames: &mut [CallFrame],
        dst: Reg,
        outcome: BuiltinOutcome,
    ) -> Res<()> {
        match outcome {
            BuiltinOutcome::Value(v) => self.write_temp(frames, dst, v),
            BuiltinOutcome::Throw(exc) => return Err(self.raise(exc)),
            BuiltinOutcome::Undefined => self.write_temp(frames, dst, Value::Null),
        }
        Ok(())
    }

    /// Enter a user function; its return value goes to `dst`.
    #[allow(clippy::too_many_arguments)]
    fn call_user(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        callee: Callee,
        spec: &CallSpec,
        dst: Reg,
        host: &mut dyn Host,
    ) -> Res<()> {
        let strict = at.chunk.strict_types;
        self.push_user_call(frames, callee, spec, at.unit_id, dst, strict, at.line, host)
    }

    /// Stage `args` in a scratch frame, where built-ins read their arguments, and run `op`.
    pub(crate) fn with_staged_args<T>(
        &mut self,
        frames: &mut Vec<CallFrame>,
        args: Vec<Value>,
        op: impl FnOnce(&mut Self, &mut Vec<CallFrame>, &CallSpec) -> Res<T>,
    ) -> Res<T> {
        if frames.len() >= self.budget.max_call_depth {
            self.release_all(args);
            return Err(Diagnostic::limit_exceeded(format!(
                "Maximum call stack depth ({}) exceeded",
                self.budget.max_call_depth
            )));
        }
        let spec = CallSpec {
            args: (0..args.len() as u32)
                .map(|i| CallArg {
                    name: None,
                    reg: Reg(i),
                    ref_slot: Some(Reg(i)),
                    temporary: false,
                    unpack: false,
                })
                .collect(),
        };
        let mut scratch = match frames.last() {
            Some(f) => {
                let mut scratch = CallFrame::new(f.func_ref, args);
                scratch.pc = f.pc;
                scratch.cur_pc = f.cur_pc;
                scratch.called_class = f.called_class.clone();
                scratch.declaring_class = f.declaring_class.clone();
                scratch
            }
            None => CallFrame::new(
                FuncRef {
                    unit: UnitId(0),
                    func: FuncId(0),
                },
                args,
            ),
        };
        scratch.is_scratch = true;
        self.push_frame(frames, scratch);
        let res = op(self, frames, &spec);
        if let Some(scratch) = self.pop_frame(frames) {
            self.release_frame(scratch);
        }
        res
    }

    // --- Functions ---

    /// Function a call site refers to: user-defined, or the name of a built-in one.
    fn named_target(&self, name: &FnName) -> Result<FuncRef, Vec<u8>> {
        if let Some(f) = self.user_function(&name.lower) {
            return Ok(f);
        }
        match &name.fallback {
            Some(global) => match self.user_function(global) {
                Some(f) => Ok(f),
                None => Err(global.clone()),
            },
            None => Err(name.lower.clone()),
        }
    }

    pub(super) fn op_call_named(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        name: u32,
        call_spec: u32,
        host: &mut dyn Host,
    ) -> Res<()> {
        let spec = &at.chunk.call_specs[call_spec as usize];
        let name = &at.chunk.fn_names[name as usize];
        match self.named_target(name) {
            Ok(f) => self.call_user(frames, at, Callee::function(f), spec, dst, host),
            Err(builtin) => {
                if !crate::stdlib::is_builtin_function(&builtin) {
                    let msg = format!("Call to undefined function {}()", lossy(&name.display));
                    return Err(self.error(frames, msg));
                }
                let outcome =
                    self.invoke_builtin(&builtin, spec, frames, host, at.unit_id, at.line)?;
                self.drop_arg_temps(frames, spec);
                self.deliver(frames, dst, outcome)
            }
        }
    }

    /// Release the temporaries that held a finished call's arguments, so that they do not keep
    /// arrays shared until the end of the statement.
    fn drop_arg_temps(&mut self, frames: &mut [CallFrame], spec: &CallSpec) {
        for a in spec.args.iter().filter(|a| a.is_temp()) {
            self.write_temp(frames, a.reg, Value::Undefined);
        }
    }

    pub(super) fn op_call_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        callee: Reg,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let callee = self.read_deref(frames, callee);
        let res = self.call_value(frames, at, dst, &callee, spec, host);
        self.heap.release_value(&callee);
        res
    }

    fn call_value(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        callee: &Value,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        match self.resolve_callable(frames, callee, host)? {
            Ok(ResolvedCallable::User(target)) => {
                self.call_user(frames, at, target, spec, dst, host)
            }
            Ok(ResolvedCallable::Magic(target, method)) => {
                self.call_magic_method(frames, at, dst, target, method, spec, host)
            }
            Ok(ResolvedCallable::Builtin(name)) => {
                let outcome =
                    self.invoke_builtin(&name, spec, frames, host, at.unit_id, at.line)?;
                self.deliver(frames, dst, outcome)
            }
            Err(reason) => Err(self.error(frames, reason)),
        }
    }

    /// Call `__call()` or `__callStatic()` in place of `method`.
    #[allow(clippy::too_many_arguments)]
    fn call_magic_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        target: Callee,
        method: Vec<u8>,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let mut packed = PhpArray::new();
        for (name, v) in self.collect_args(frames, spec, at, host)? {
            match name {
                Some(n) => {
                    packed.insert(ArrayKey::bytes(n), v);
                }
                None => {
                    packed.push(v);
                }
            }
        }
        let args = vec![
            Value::bytes(method),
            Value::Array(self.heap.alloc_array(packed)),
        ];
        let v = self.invoke_callee(frames, target, args, host)?;
        self.write_temp(frames, dst, v);
        Ok(())
    }

    /// Owned argument values of a call, with `...` expanded.
    fn collect_args(
        &mut self,
        frames: &mut Vec<CallFrame>,
        spec: &CallSpec,
        at: &At<'_>,
        host: &mut dyn Host,
    ) -> Res<Vec<(Option<Vec<u8>>, Value)>> {
        self.unpack_call_args(frames, spec, at.unit_id, host)
    }

    // --- Objects ---

    /// Class named by an operand, with `self`, `parent` and `static` resolved.
    pub(super) fn class_target(
        &mut self,
        frames: &[CallFrame],
        at: &At<'_>,
        class: NameRef,
    ) -> Res<(Vec<u8>, Vec<u8>)> {
        let raw = self.class_operand(frames, at.unit, class)?;
        let resolved = self.resolve_runtime_class_keyword(frames, &raw);
        if is_relative(&resolved) {
            let word = lossy(&raw).to_ascii_lowercase();
            let has_scope = frames.last().is_some_and(|f| f.declaring_class.is_some());
            let msg = if word == "parent" && has_scope {
                "Cannot use \"parent\" when current class scope has no parent".to_string()
            } else {
                format!("Cannot use \"{word}\" when no class scope is active")
            };
            return Err(self.error(frames, msg));
        }
        Ok((raw, resolved))
    }

    fn class_not_found(&mut self, frames: &[CallFrame], class: &[u8]) -> Diagnostic {
        self.error(frames, format!("Class \"{}\" not found", lossy(class)))
    }

    pub(super) fn op_new(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        class: NameRef,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let (_, class) = self.class_target(frames, at, class)?;
        if normalize_class_name(&class) == "closure" {
            return Err(self.error(frames, "Instantiation of class Closure is not allowed"));
        }
        let builtin = self.traced(frames, None, |vm, frames| {
            let made =
                vm.try_construct_builtin_object(&class, spec, frames, host, at.unit_id, at.line)?;
            if let Some(BuiltinOutcome::Throw(exc)) = &made {
                vm.locate_throwable(frames, *exc);
            }
            Ok(made)
        })?;
        if let Some(outcome) = builtin {
            return self.deliver(frames, dst, outcome);
        }
        if !self.ensure_class_loaded(frames, &class, host)? {
            return Err(self.class_not_found(frames, &class));
        }
        let cdef = Rc::clone(&self.classes[&normalize_class_name(&class)]);
        if let Some(what) = uninstantiable_kind(cdef.kind) {
            let msg = format!("Cannot instantiate {what} {}", lossy(&cdef.name));
            return Err(self.error(frames, msg));
        }
        self.resolve_class_thunks(frames, &cdef, host)?;
        let ctor = cdef.methods.get(b"__construct".as_slice()).cloned();
        if let Some(m) = &ctor
            && !self.can_access(frames, &m.owner_class, m.visibility)
        {
            let msg = self.inaccessible_method_message(frames, m, &cdef.name, b"__construct");
            return Err(self.error(frames, msg));
        }
        let oid = self.allocate_instance(&cdef);
        if cdef.is_throwable {
            self.locate_throwable(frames, oid);
        }
        let Some(ctor) = ctor else {
            self.write_temp(frames, dst, Value::Object(oid));
            return Ok(());
        };
        let callee = Callee {
            new_instance: Some(NewInstance {
                oid,
                is_clone: false,
            }),
            ..Callee::method(&ctor, Some(oid), cdef.name.clone())
        };
        self.call_user(frames, at, callee, spec, dst, host)
    }

    pub(super) fn op_clone(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        src: Reg,
        host: &mut dyn Host,
    ) -> Res<()> {
        let val = self.read_deref(frames, src);
        let oid = match val {
            Value::Object(oid) => oid,
            Value::Closure(cid) => {
                let copy = self.copy_closure(cid);
                self.heap.release_closure(cid);
                let copy = self.heap.alloc_closure(copy);
                self.write_temp(frames, dst, Value::Closure(copy));
                return Ok(());
            }
            other => {
                let given = given_type_name(&other, &self.heap);
                let is_object = other.is_heap_handle() && !matches!(other, Value::Array(_));
                self.heap.release_value(&other);
                if is_object {
                    let msg = format!("Trying to clone an uncloneable object of class {given}");
                    return Err(self.error(frames, msg));
                }
                let msg =
                    format!("clone(): Argument #1 ($object) must be of type object, {given} given");
                return Err(self.raise_error(frames, b"TypeError", msg));
            }
        };
        let class = self.heap.object(oid).class_name.clone();
        let cdef = self.class_def(&class).cloned();
        let is_enum = cdef.as_ref().is_some_and(|c| c.kind == ClassKind::Enum);
        if is_enum || self.heap.native_handle(oid).is_some() {
            self.heap.release_object(oid);
            let msg = format!(
                "Trying to clone an uncloneable object of class {}",
                lossy(&class)
            );
            return Err(self.error(frames, msg));
        }
        let hook = cdef.and_then(|c| c.methods.get(b"__clone".as_slice()).cloned());
        if let Some(m) = &hook
            && !self.can_access(frames, &m.owner_class, m.visibility)
        {
            self.heap.release_object(oid);
            let msg = format!(
                "Call to {} {}::__clone() from {}",
                visibility_name(m.visibility),
                lossy(&class),
                match frames.last().and_then(|f| f.declaring_class.as_deref()) {
                    Some(c) => format!("scope {}", lossy(c)),
                    None => "global scope".to_string(),
                }
            );
            return Err(self.error(frames, msg));
        }
        let copy_bytes = self.object_copy_bytes(oid);
        if let Err(diag) = self.reserve_memory(frames, copy_bytes) {
            self.heap.release_object(oid);
            return Err(diag);
        }
        let mut copy = self.heap.object(oid).clone();
        copy.destroyed = false;
        for v in copy.props.values_mut() {
            // References shared with something else stay shared.
            match v {
                Value::Ref(rid) if self.heap.ref_refcount(*rid) > 1 => self.heap.retain_ref(*rid),
                _ => *v = self.heap.clone_deref(v),
            }
        }
        let new_oid = self.heap.alloc_object(copy);
        self.heap.release_object(oid);
        let Some(m) = hook else {
            self.write_temp(frames, dst, Value::Object(new_oid));
            return Ok(());
        };
        let callee = Callee {
            new_instance: Some(NewInstance {
                oid: new_oid,
                is_clone: true,
            }),
            ..Callee::method(&m, Some(new_oid), class)
        };
        self.call_user(
            frames,
            at,
            callee,
            &CallSpec { args: Vec::new() },
            dst,
            host,
        )
    }

    /// Second half of `clone($obj, [...])`.
    pub(super) fn op_assign_props(
        &mut self,
        frames: &mut Vec<CallFrame>,
        obj: Reg,
        props: Reg,
        host: &mut dyn Host,
    ) -> Res<()> {
        let props = self.read_deref(frames, props);
        let Value::Array(id) = props else {
            let given = given_type_name(&props, &self.heap);
            self.heap.release_value(&props);
            let msg = format!(
                "clone(): Argument #2 ($withProperties) must be of type array, {given} given"
            );
            return Err(self.raise_error(frames, b"TypeError", msg));
        };
        let entries: Vec<_> = self.heap.array(id).iter_cloned().collect();
        let target = self.read_deref(frames, obj);
        let outer = self.cloning.take();
        if let Value::Object(oid) = target {
            self.cloning = Some(oid);
        }
        let mut res = Ok(());
        for (k, v) in entries {
            let name = k.to_value().to_echo_bytes(&self.heap);
            let v = self.heap.clone_deref(&v);
            match self.assign_property(frames, host, &target, &name, v) {
                Ok(v) => self.heap.release_value(&v),
                Err(diag) => {
                    res = Err(diag);
                    break;
                }
            }
        }
        self.cloning = outer;
        self.heap.release_value(&target);
        self.heap.release_array(id);
        res
    }

    // --- Methods ---

    #[allow(clippy::too_many_arguments)]
    pub(super) fn op_call_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        obj: Reg,
        method: NameRef,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let mname = self.method_name(frames, at, method)?;
        let obj = self.read_deref(frames, obj);
        let res = self.call_method(frames, at, dst, &obj, mname, spec, host);
        self.heap.release_value(&obj);
        res
    }

    fn method_name(
        &mut self,
        frames: &mut [CallFrame],
        at: &At<'_>,
        method: NameRef,
    ) -> Res<Vec<u8>> {
        match method {
            NameRef::Const(c) => Ok(super::unit_bytes(at.unit, c).to_vec()),
            NameRef::Reg(r) => match self.read_deref(frames, r) {
                Value::Bytes(b) => Ok(b.into_vec()),
                other => {
                    self.heap.release_value(&other);
                    Err(self.error(frames, "Method name must be a string"))
                }
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        obj: &Value,
        mname: Vec<u8>,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let mlower = mname.to_ascii_lowercase();
        let oid = match obj {
            Value::Object(oid) => *oid,
            Value::Closure(cid) => {
                return self
                    .call_closure_method(frames, at, dst, *cid, &mname, &mlower, spec, host);
            }
            Value::Generator(gid) => {
                let v = self.traced(frames, None, |vm, frames| {
                    vm.call_generator_method(frames, *gid, &mname, &mlower, spec, host)
                })?;
                self.write_temp(frames, dst, v);
                return Ok(());
            }
            Value::WeakRef(wid) => {
                if mlower != b"get" {
                    return Err(self.undefined_method(frames, b"WeakReference", &mname));
                }
                let v = self
                    .heap
                    .weak_ref_get(*wid)
                    .map_or(Value::Null, Value::Object);
                self.heap.retain_value(&v);
                self.write_temp(frames, dst, v);
                return Ok(());
            }
            other => {
                let given = given_type_name(other, &self.heap);
                let msg = format!("Call to a member function {}() on {given}", lossy(&mname));
                return Err(self.error(frames, msg));
            }
        };
        let class = self.heap.object(oid).class_name.clone();
        let ckey = normalize_class_name(&class);
        let found = self.find_method(&ckey, &mlower);
        if found.is_none() {
            let builtin = self.traced(frames, None, |vm, frames| {
                let done = vm.try_call_builtin_object_method(
                    oid, &class, &mlower, spec, frames, host, at.unit_id, at.line,
                )?;
                if let Some(BuiltinOutcome::Throw(exc)) = &done {
                    vm.locate_throwable(frames, *exc);
                }
                Ok(done)
            })?;
            if let Some(outcome) = builtin {
                return self.deliver(frames, dst, outcome);
            }
        }
        // A private method of the calling class is meant even if a subclass has one of that name.
        let scope = frames.last().and_then(|f| f.declaring_class.clone());
        let own_private = scope
            .filter(|s| !s.eq_ignore_ascii_case(&class) && self.class_is_instance_of(&class, s))
            .and_then(|s| {
                let m = self.find_method(&normalize_class_name(&s), &mlower)?;
                let private = m.visibility == crate::bytecode::Visibility::Private;
                (private && m.owner_class.eq_ignore_ascii_case(&s)).then_some(m)
            });
        let found = own_private.or(found);
        if let Some(m) = &found
            && self.can_access(frames, &m.owner_class, m.visibility)
        {
            let this_obj = (!m.is_static).then_some(oid);
            let callee = Callee::method(m, this_obj, class);
            return self.call_user(frames, at, callee, spec, dst, host);
        }
        if let Some(m) = self.find_method(&ckey, b"__call") {
            let callee = Callee::method(&m, Some(oid), class);
            return self.call_magic_method(frames, at, dst, callee, mname, spec, host);
        }
        Err(match &found {
            Some(m) => {
                let msg = self.inaccessible_method_message(frames, m, &class, &mname);
                self.error(frames, msg)
            }
            None => self.undefined_method(frames, &class, &mname),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn op_call_static(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        class: NameRef,
        method: NameRef,
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let mname = self.method_name(frames, at, method)?;
        let mlower = mname.to_ascii_lowercase();
        let (raw, class) = self.class_target(frames, at, class)?;
        match (normalize_class_name(&class).as_str(), mlower.as_slice()) {
            ("weakreference", b"create") => {
                let arg = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let Value::Object(oid) = arg else {
                    let given = given_type_name(&arg, &self.heap);
                    self.heap.release_value(&arg);
                    let msg = format!(
                        "WeakReference::create(): Argument #1 ($object) must be of type object, {given} given"
                    );
                    return Err(self.raise_error(frames, b"TypeError", msg));
                };
                let wid = self.heap.alloc_weak_ref(oid);
                self.heap.release_object(oid);
                self.write_temp(frames, dst, Value::WeakRef(wid));
                return Ok(());
            }
            ("closure", b"bind" | b"fromcallable") => {
                return self.call_closure_static(frames, at, dst, &mlower, spec, host);
            }
            _ => {}
        }
        let this = self.current_this_object(frames);
        if !self.ensure_class_loaded(frames, &class, host)? {
            return Err(if is_builtin_class(&class) {
                self.undefined_method(frames, &class, &mname)
            } else {
                self.class_not_found(frames, &class)
            });
        }
        let ckey = normalize_class_name(&class);
        let cdef = Rc::clone(&self.classes[&ckey]);
        if cdef.kind == ClassKind::Enum
            && let Some(v) = self.call_enum_static(frames, &cdef, &mlower, spec)?
        {
            self.write_temp(frames, dst, v);
            return Ok(());
        }
        let called = if is_relative(&raw) {
            frames.last().and_then(|f| f.called_class.clone())
        } else {
            None
        }
        .unwrap_or_else(|| cdef.name.clone());
        let found = self.find_method(&ckey, &mlower);
        // `$this` flows into `parent::m()`, `self::m()` and `Ancestor::m()` calls.
        let this = this.filter(|oid| {
            self.class_is_instance_of(&self.heap.object(*oid).class_name, &cdef.name)
        });
        if let Some(m) = &found
            && self.can_access(frames, &m.owner_class, m.visibility)
        {
            if m.is_abstract {
                let msg = format!(
                    "Cannot call abstract method {}::{}()",
                    lossy(&m.owner_class),
                    lossy(&m.name)
                );
                return Err(self.error(frames, msg));
            }
            if !m.is_static && this.is_none() {
                let msg = format!(
                    "Non-static method {}::{}() cannot be called statically",
                    lossy(&m.owner_class),
                    lossy(&m.name)
                );
                return Err(self.error(frames, msg));
            }
            let this = this.filter(|_| !m.is_static);
            let scope = match this {
                Some(oid) => self.heap.object(oid).class_name.clone(),
                None => called,
            };
            let callee = Callee::method(m, this, scope);
            return self.call_user(frames, at, callee, spec, dst, host);
        }
        let magic = this
            .and_then(|_| self.find_method(&ckey, b"__call"))
            .or_else(|| self.find_method(&ckey, b"__callstatic"));
        if let Some(m) = magic {
            let callee = Callee::method(&m, this.filter(|_| !m.is_static), called);
            return self.call_magic_method(frames, at, dst, callee, mname, spec, host);
        }
        Err(match &found {
            Some(m) => {
                let msg = self.inaccessible_method_message(frames, m, &cdef.name, &mname);
                self.error(frames, msg)
            }
            None if mlower == b"__construct" => self.error(frames, "Cannot call constructor"),
            None => self.undefined_method(frames, &cdef.name, &mname),
        })
    }

    /// `cases()`, `from()` and `tryFrom()` of an enum.
    fn call_enum_static(
        &mut self,
        frames: &mut [CallFrame],
        cdef: &ClassDef,
        mlower: &[u8],
        spec: &CallSpec,
    ) -> Res<Option<Value>> {
        if mlower == b"cases" {
            let mut arr = PhpArray::new();
            for (_, _, oid) in &cdef.enum_cases {
                self.heap.retain_object(*oid);
                arr.push(Value::Object(*oid));
            }
            return Ok(Some(Value::Array(self.heap.alloc_array(arr))));
        }
        let (Some(backing), b"from" | b"tryfrom") = (&cdef.enum_backing, mlower) else {
            return Ok(None);
        };
        let arg = spec
            .args
            .first()
            .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
        let strict = frames
            .last()
            .is_some_and(|f| self.chunk(f.func_ref).strict_types);
        let Some(needle) = self.coerce_typed(&arg, backing, strict, None, None) else {
            let given = given_type_name(&arg, &self.heap);
            self.heap.release_value(&arg);
            let msg = format!(
                "{}::{}(): Argument #1 ($value) must be of type {}, {given} given",
                lossy(&cdef.name),
                if mlower == b"from" { "from" } else { "tryFrom" },
                crate::value::type_hint_display(backing)
            );
            return Err(self.raise_error(frames, b"TypeError", msg));
        };
        let found = cdef.enum_cases.iter().find_map(|(_, value, oid)| {
            let value = value.as_ref()?;
            value.php_identical(&needle, &self.heap).then_some(*oid)
        });
        self.heap.release_value(&arg);
        if let Some(oid) = found {
            self.heap.retain_object(oid);
            return Ok(Some(Value::Object(oid)));
        }
        if mlower == b"tryfrom" {
            return Ok(Some(Value::Null));
        }
        let shown = match &needle {
            Value::Bytes(b) => format!("\"{}\"", lossy(b)),
            v => lossy(&v.to_echo_bytes(&self.heap)).into_owned(),
        };
        let msg = format!(
            "{shown} is not a valid backing value for enum {}",
            lossy(&cdef.name)
        );
        Err(self.raise_error(frames, b"ValueError", msg))
    }

    // --- Closures ---

    /// Closure over whatever a call to the resolved callable would run.
    fn closure_over(&mut self, target: ResolvedCallable) -> Value {
        let (callee, native) = match target {
            ResolvedCallable::User(c) => (c, None),
            ResolvedCallable::Magic(c, method) => (c, Some(NativeCallable::Magic(method))),
            ResolvedCallable::Builtin(name) => (
                Callee::function(FuncRef {
                    unit: UnitId(0),
                    func: FuncId(0),
                }),
                Some(NativeCallable::Function(name)),
            ),
        };
        if let Some(cid) = callee.closure {
            self.heap.retain_closure(cid);
            return Value::Closure(cid);
        }
        if let Some(oid) = callee.this_obj {
            self.heap.retain_object(oid);
        }
        Value::Closure(self.heap.alloc_closure(ClosureObject {
            func_ref: callee.func_ref,
            captures: Vec::new(),
            bound_this: callee.this_obj,
            called_class: callee.called_class,
            declaring_class: callee.declaring_class,
            statics: Vec::new(),
            native,
        }))
    }

    pub(super) fn op_make_callable(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        callee: CalleeRef,
        host: &mut dyn Host,
    ) -> Res<()> {
        let val = match callee {
            CalleeRef::Named(n) => {
                let name = &at.chunk.fn_names[n as usize];
                let target = match self.named_target(name) {
                    Ok(f) => ResolvedCallable::User(Callee::function(f)),
                    Err(builtin) if crate::stdlib::is_builtin_function(&builtin) => {
                        ResolvedCallable::Builtin(builtin)
                    }
                    Err(_) => {
                        let msg = format!("Call to undefined function {}()", lossy(&name.display));
                        return Err(self.error(frames, msg));
                    }
                };
                self.closure_over(target)
            }
            CalleeRef::Value(r) => {
                let v = self.read_deref(frames, r);
                let made = self.closure_from(frames, &v, host);
                self.heap.release_value(&v);
                match made? {
                    Ok(c) => c,
                    Err(reason) => return Err(self.error(frames, reason)),
                }
            }
            CalleeRef::Method { obj, method } => {
                let mname = self.method_name(frames, at, method)?;
                let obj = self.read_deref(frames, obj);
                if !obj.is_heap_handle() || matches!(obj, Value::Array(_)) {
                    let given = given_type_name(&obj, &self.heap);
                    self.heap.release_value(&obj);
                    let msg = format!("Call to a member function {}() on {given}", lossy(&mname));
                    return Err(self.error(frames, msg));
                }
                self.closure_from_pair(frames, obj, mname, host)?
            }
            CalleeRef::Static { class, method } => {
                let mname = self.method_name(frames, at, method)?;
                let (_, class) = self.class_target(frames, at, class)?;
                // Inside an instance, `parent::m(...)` is bound to `$this`.
                let this = self.current_this_object(frames).filter(|oid| {
                    self.class_is_instance_of(&self.heap.object(*oid).class_name, &class)
                });
                let m = this
                    .and_then(|_| {
                        self.find_method(&normalize_class_name(&class), &mname.to_ascii_lowercase())
                    })
                    .filter(|m| !m.is_static);
                match (m, this) {
                    (Some(m), Some(oid)) => {
                        let scope = self.heap.object(oid).class_name.clone();
                        let callee = Callee::method(&m, Some(oid), scope);
                        self.closure_over(ResolvedCallable::User(callee))
                    }
                    _ => self.closure_from_pair(frames, Value::bytes(class), mname, host)?,
                }
            }
            CalleeRef::New(_) => {
                return Err(self.error(frames, "Cannot create Closure for new expression"));
            }
        };
        self.write_temp(frames, dst, val);
        Ok(())
    }

    /// Closure over `[target, method]`. Consumes `target`.
    fn closure_from_pair(
        &mut self,
        frames: &mut Vec<CallFrame>,
        target: Value,
        method: Vec<u8>,
        host: &mut dyn Host,
    ) -> Res<Value> {
        let mut pair = PhpArray::new();
        pair.push(target);
        pair.push(Value::bytes(method));
        let pair = Value::Array(self.heap.alloc_array(pair));
        let made = self.closure_from(frames, &pair, host);
        self.heap.release_value(&pair);
        match made? {
            Ok(c) => Ok(c),
            Err(reason) => Err(self.error(frames, reason)),
        }
    }

    pub(crate) fn closure_from(
        &mut self,
        frames: &mut Vec<CallFrame>,
        callable: &Value,
        host: &mut dyn Host,
    ) -> Res<Result<Value, String>> {
        Ok(match self.resolve_callable(frames, callable, host)? {
            Ok(ResolvedCallable::Builtin(n)) if !crate::stdlib::is_builtin_function(&n) => {
                Err(format!("Call to undefined function {}()", lossy(&n)))
            }
            Ok(target) => Ok(self.closure_over(target)),
            Err(reason) => Err(reason),
        })
    }

    /// Independent copy of a closure, with its own static variables.
    fn copy_closure(&mut self, cid: ClosureId) -> ClosureObject {
        let mut c = self.heap.closure(cid).clone();
        for v in &c.captures {
            self.heap.retain_value(v);
        }
        if let Some(oid) = c.bound_this {
            self.heap.retain_object(oid);
        }
        let cells: Vec<RefId> = c
            .statics
            .iter()
            .map(|cell| {
                let v = self.heap.clone_deref(&Value::Ref(*cell));
                self.heap.alloc_ref(v)
            })
            .collect();
        c.statics = cells;
        c
    }

    /// `Closure::bind()`: copy with another `$this` and class scope, or `None` with a warning.
    fn bind_closure(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        cid: ClosureId,
        this: &Value,
        scope: Option<&Value>,
    ) -> Res<Option<ClosureId>> {
        let new_this = match this {
            Value::Object(oid) => Some(*oid),
            _ => None,
        };
        let c = self.heap.closure(cid);
        let has_this = c.native.is_none() && self.chunk(c.func_ref).this_slot.is_some();
        if new_this.is_some() && !has_this {
            let msg = "Cannot bind an instance to a static closure, this will be an error in PHP 9";
            self.notice(frames, host, E_WARNING, msg.to_string());
            return Ok(None);
        }
        let mut declaring = c.declaring_class.clone();
        match scope {
            Some(Value::Object(oid)) => {
                declaring = Some(self.heap.object(*oid).class_name.clone());
            }
            Some(v) => {
                let name = v.to_echo_bytes(&self.heap);
                if !name.eq_ignore_ascii_case(b"static") {
                    let name = name.strip_prefix(b"\\").unwrap_or(&name).to_vec();
                    if !self.ensure_class_loaded(frames, &name, host)? {
                        let msg = format!("Class \"{}\" not found", lossy(&name));
                        self.notice(frames, host, E_WARNING, msg);
                        return Ok(None);
                    }
                    let cdef = &self.classes[&normalize_class_name(&name)];
                    declaring = Some(cdef.name.clone());
                }
            }
            None => {}
        }
        let mut copy = self.copy_closure(cid);
        if let Some(old) = copy.bound_this.take() {
            self.heap.release_object(old);
        }
        if let Some(oid) = new_this {
            self.heap.retain_object(oid);
            // Bound closures always have a scope.
            declaring.get_or_insert_with(|| b"Closure".to_vec());
        }
        copy.bound_this = new_this;
        copy.called_class = match new_this {
            Some(oid) => Some(self.heap.object(oid).class_name.clone()),
            None => declaring.clone(),
        };
        copy.declaring_class = declaring;
        Ok(Some(self.heap.alloc_closure(copy)))
    }

    #[allow(clippy::too_many_arguments)]
    fn call_closure_method(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        cid: ClosureId,
        mname: &[u8],
        mlower: &[u8],
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        match mlower {
            b"__invoke" => self.call_value(frames, at, dst, &Value::Closure(cid), spec, host),
            b"bindto" => {
                let args = self.collect_args(frames, spec, at, host)?;
                let args: Vec<Value> = args.into_iter().map(|(_, v)| v).collect();
                let this = args.first().cloned().unwrap_or(Value::Null);
                let bound = self.bind_closure(frames, host, cid, &this, args.get(1));
                self.release_all(args);
                let v = bound?.map_or(Value::Null, Value::Closure);
                self.write_temp(frames, dst, v);
                Ok(())
            }
            b"call" => {
                let args = self.collect_args(frames, spec, at, host)?;
                let mut args = args.into_iter().map(|(_, v)| v);
                let this = args.next().unwrap_or(Value::Null);
                let rest: Vec<Value> = args.collect();
                let bound = self.bind_closure(frames, host, cid, &this, Some(&this));
                self.heap.release_value(&this);
                match bound {
                    Ok(Some(b)) => {
                        let v = self.invoke_callable_returning_value(
                            frames,
                            Value::Closure(b),
                            rest,
                            host,
                        )?;
                        self.write_temp(frames, dst, v);
                        Ok(())
                    }
                    Ok(None) => {
                        self.release_all(rest);
                        self.write_temp(frames, dst, Value::Null);
                        Ok(())
                    }
                    Err(diag) => {
                        self.release_all(rest);
                        Err(diag)
                    }
                }
            }
            _ => Err(self.undefined_method(frames, b"Closure", mname)),
        }
    }

    fn call_closure_static(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        dst: Reg,
        mlower: &[u8],
        spec: &CallSpec,
        host: &mut dyn Host,
    ) -> Res<()> {
        let args = self.collect_args(frames, spec, at, host)?;
        let args: Vec<Value> = args.into_iter().map(|(_, v)| v).collect();
        let first = args.first().cloned().unwrap_or(Value::Null);
        let res = if mlower == b"bind" {
            if let Value::Closure(cid) = first {
                let this = args.get(1).cloned().unwrap_or(Value::Null);
                self.bind_closure(frames, host, cid, &this, args.get(2))
                    .map(|c| c.map_or(Value::Null, Value::Closure))
            } else {
                let msg = format!(
                    "Closure::bind(): Argument #1 ($closure) must be of type Closure, {} given",
                    given_type_name(&first, &self.heap)
                );
                Err(self.raise_error(frames, b"TypeError", msg))
            }
        } else {
            match self.closure_from(frames, &first, host) {
                Ok(Ok(c)) => Ok(c),
                Ok(Err(_)) => {
                    let msg = format!(
                        "Failed to create closure from callable: {}",
                        self.describe_bad_callback(frames, &first)
                    );
                    Err(self.raise_error(frames, b"TypeError", msg))
                }
                Err(diag) => Err(diag),
            }
        };
        self.release_all(args);
        let v = res?;
        self.write_temp(frames, dst, v);
        Ok(())
    }

    // --- By-reference arguments ---

    fn param_by_ref(&self, f: FuncRef, index: usize) -> bool {
        let params = &self.chunk(f).params;
        match params.get(index).or_else(|| params.last()) {
            Some(p) => p.by_ref && (index < params.len() || p.variadic),
            None => false,
        }
    }

    /// Whether the callee about to be called takes argument `index` by reference. Callees that
    /// cannot be determined count as taking values; the call itself reports the problem.
    pub(super) fn takes_reference(
        &mut self,
        frames: &mut Vec<CallFrame>,
        at: &At<'_>,
        callee: CalleeRef,
        index: usize,
        host: &mut dyn Host,
    ) -> Res<bool> {
        let builtin = |name: &[u8]| crate::native::takes_ref(name, index).unwrap_or(false);
        Ok(match callee {
            CalleeRef::Named(n) => match self.named_target(&at.chunk.fn_names[n as usize]) {
                Ok(f) => self.param_by_ref(f, index),
                Err(name) => builtin(&name),
            },
            CalleeRef::Value(r) => {
                let v = self.read_deref(frames, r);
                let target = self.resolve_callable(frames, &v, host);
                self.heap.release_value(&v);
                match target? {
                    Ok(ResolvedCallable::User(c)) => self.param_by_ref(c.func_ref, index),
                    Ok(ResolvedCallable::Builtin(name)) => builtin(&name.to_ascii_lowercase()),
                    _ => false,
                }
            }
            CalleeRef::Method { obj, method } => {
                let mname = self.method_name(frames, at, method)?.to_ascii_lowercase();
                let Value::Object(oid) = *self
                    .heap
                    .deref_value(&frames.last().expect("active frame").regs[obj.0 as usize])
                else {
                    return Ok(false);
                };
                let class = normalize_class_name(&self.heap.object(oid).class_name);
                match self.find_method(&class, &mname) {
                    Some(m) => self.param_by_ref(m.func_ref, index),
                    None => {
                        class == "pdostatement"
                            && index == 1
                            && matches!(mname.as_slice(), b"bindparam" | b"bindcolumn")
                    }
                }
            }
            CalleeRef::Static { class, method } => {
                let mname = self.method_name(frames, at, method)?.to_ascii_lowercase();
                let (_, class) = self.class_target(frames, at, class)?;
                self.ensure_class_loaded(frames, &class, host)?;
                self.find_method(&normalize_class_name(&class), &mname)
                    .is_some_and(|m| self.param_by_ref(m.func_ref, index))
            }
            CalleeRef::New(class) => {
                let (_, class) = self.class_target(frames, at, class)?;
                self.ensure_class_loaded(frames, &class, host)?;
                self.find_method(&normalize_class_name(&class), b"__construct")
                    .is_some_and(|m| self.param_by_ref(m.func_ref, index))
            }
        })
    }

    // --- Expressions evaluated on first use ---

    /// Run the function computing a constant expression, in the scope of `class`.
    pub(super) fn eval_thunk(
        &mut self,
        frames: &mut Vec<CallFrame>,
        thunk: FuncRef,
        class: Option<&[u8]>,
        host: &mut dyn Host,
    ) -> Res<Value> {
        let callee = Callee {
            called_class: class.map(<[u8]>::to_vec),
            declaring_class: class.map(<[u8]>::to_vec),
            ..Callee::function(thunk)
        };
        self.invoke_callee(frames, callee, Vec::new(), host)
    }

    /// Evaluate the property defaults of a class that are not known at compile time.
    pub(crate) fn resolve_class_thunks(
        &mut self,
        frames: &mut Vec<CallFrame>,
        cdef: &Rc<ClassDef>,
        host: &mut dyn Host,
    ) -> Res<()> {
        if !cdef.has_thunks {
            return Ok(());
        }
        for p in &cdef.properties {
            let (Some(thunk), Value::Ref(cell)) = (p.thunk, &p.default_value) else {
                continue;
            };
            if !matches!(self.heap.ref_val(*cell), Value::Undefined) {
                continue;
            }
            let v = self.eval_thunk(frames, thunk, Some(&p.owner_class), host)?;
            let v = self.coerce_property(frames, p, v)?;
            self.heap.set_ref_val(*cell, v);
        }
        Ok(())
    }

    /// Value of a class constant, evaluating it if this is its first use. Returns a new count.
    pub(crate) fn class_constant(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        class: &[u8],
        name: &[u8],
    ) -> Res<Value> {
        if let Some(v) = self.builtin_class_const(class, name) {
            return Ok(v);
        }
        let loaded = self.ensure_class_loaded(frames, class, host)?;
        let c = match self.lookup_class_const(frames, class, name, loaded) {
            Ok(c) => c,
            Err(msg) => return Err(self.error(frames, msg)),
        };
        if let (Some(thunk), Value::Ref(cell)) = (c.thunk, &c.value) {
            let cell = *cell;
            if matches!(self.heap.ref_val(cell), Value::Undefined) {
                if !self.evaluating.insert(cell) {
                    let msg = format!(
                        "Cannot declare self-referencing constant {}::{}",
                        lossy(class),
                        lossy(name)
                    );
                    return Err(self.error(frames, msg));
                }
                let v = self.eval_thunk(frames, thunk, Some(&c.owner_class), host);
                self.evaluating.remove(&cell);
                let v = v?;
                self.heap.set_ref_val(cell, v);
            }
        }
        Ok(self.heap.clone_deref(&c.value))
    }

    // --- Iteration ---

    /// All `(key, value)` pairs an owned iterable yields, owned.
    pub(crate) fn iterate_all(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        val: Value,
    ) -> Res<Vec<(Value, Value)>> {
        let mut out = Vec::new();
        let res = self.iterate(frames, host, &val, &mut |_, _, _, k, v| {
            out.push((k, v));
            Ok(true)
        });
        self.heap.release_value(&val);
        match res {
            Ok(()) => Ok(out),
            Err(diag) => {
                self.release_all(out.into_iter().flat_map(|(k, v)| [k, v]));
                Err(diag)
            }
        }
    }

    /// Hand every `(key, value)` pair of an iterable to `each`, owned, until it returns `false`.
    pub(crate) fn iterate(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        val: &Value,
        each: &mut Each<'_>,
    ) -> Res<()> {
        self.heap.retain_value(val);
        let target = self.foreach_target(frames, val.clone(), host)?;
        let res = self.iterate_target(frames, host, &target, each);
        self.heap.release_value(&target.handle());
        res
    }

    fn iterate_target(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        target: &ForeachTarget,
        each: &mut Each<'_>,
    ) -> Res<()> {
        match *target {
            ForeachTarget::Array { array_id, .. } => {
                for pos in 0..self.heap.array(array_id).slot_len() {
                    let Some((k, v)) = self
                        .heap
                        .array(array_id)
                        .entry_at(pos)
                        .map(|(k, v)| (k, v.clone()))
                    else {
                        continue;
                    };
                    let v = self.heap.clone_deref(&v);
                    if !each(self, frames, host, k.to_value(), v)? {
                        break;
                    }
                }
            }
            ForeachTarget::RefArray { .. } => {}
            ForeachTarget::Generator { gen_id, .. } => {
                self.start_generator(frames, gen_id, host)?;
                while self.heap.generator(gen_id).status == GeneratorStatus::Suspended {
                    let g = self.heap.generator(gen_id);
                    let (k, v) = (g.current_key.clone(), g.current_val.clone());
                    let (k, v) = (self.heap.clone_deref(&k), self.heap.clone_deref(&v));
                    if !each(self, frames, host, k, v)? {
                        break;
                    }
                    self.resume_generator(frames, gen_id, Resume::Send(Value::Null), host)?;
                }
            }
            ForeachTarget::UserIterator { oid, .. } => loop {
                let more = self.call_object_method(frames, oid, b"valid", Vec::new(), host)?;
                let going = more.to_bool(&self.heap);
                self.heap.release_value(&more);
                if !going {
                    break;
                }
                let v = self.call_object_method(frames, oid, b"current", Vec::new(), host)?;
                let k = match self.call_object_method(frames, oid, b"key", Vec::new(), host) {
                    Ok(k) => k,
                    Err(e) => {
                        self.heap.release_value(&v);
                        return Err(e);
                    }
                };
                if !each(self, frames, host, k, v)? {
                    break;
                }
                let r = self.call_object_method(frames, oid, b"next", Vec::new(), host)?;
                self.heap.release_value(&r);
            },
        }
        Ok(())
    }
}
