//! Output buffering.

use crate::heap::{ArrayKey, PhpArray};
use crate::host::{Diagnostic, Host};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::{CallFrame, E_NOTICE, Vm};

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("ob_start(mixed $callback = null, int $chunk_size = 0, int $flags = PHP_OUTPUT_HANDLER_STDFLAGS)", ob_start),
    ("ob_get_level()", |vm, _| Ok(Value::Int(vm.ob_stack.len() as i64))),
    ("ob_get_length()", |vm, _| {
        Ok(vm.ob_stack.last().map_or(Value::Bool(false), |b| Value::Int(b.data.len() as i64)))
    }),
    ("ob_get_contents()", |vm, _| Ok(contents(vm))),
    ("ob_flush()", |vm, c| act(vm, c, "flush", "flush", FLUSHABLE, false, true)),
    ("ob_clean()", |vm, c| act(vm, c, "delete", "delete", CLEANABLE, false, false)),
    ("ob_end_flush()", |vm, c| act(vm, c, "delete and flush", "delete or flush", REMOVABLE, true, true)),
    ("ob_end_clean()", |vm, c| act(vm, c, "discard", "delete", REMOVABLE, true, false)),
    ("ob_get_flush()", |vm, c| {
        let v = contents(vm);
        act(vm, c, "delete and flush", "delete or flush", REMOVABLE, true, true)?;
        Ok(v)
    }),
    ("ob_get_clean()", |vm, c| {
        let v = contents(vm);
        if !matches!(v, Value::Bool(_)) {
            act(vm, c, "delete", "delete", REMOVABLE, true, false)?;
        }
        Ok(v)
    }),
    ("ob_implicit_flush(bool $enable = true)", |_, _| Ok(Value::Bool(true))),
    ("ob_list_handlers()", |vm, _| {
        let mut out = PhpArray::new();
        for i in 0..vm.ob_stack.len() {
            out.push(string(vm.ob_stack[i].name.clone()));
        }
        Ok(array_value(vm, out))
    }),
    ("ob_get_status(bool $full_status = false)", ob_get_status),
];

const CLEANABLE: i64 = 16;
const FLUSHABLE: i64 = 32;
const REMOVABLE: i64 = 64;
/// What a callback is told: this is the first call, the content is dropped, passed on, the last.
const PHASE_START: i64 = 1;
const PHASE_CLEAN: i64 = 2;
const PHASE_FLUSH: i64 = 4;
const PHASE_FINAL: i64 = 8;
const STARTED: i64 = 0x1000;
const DISABLED: i64 = 0x2000;

/// One level of `ob_start()`.
#[derive(Debug, Default)]
pub(crate) struct OutputBuffer {
    pub(crate) data: Vec<u8>,
    pub(crate) callback: Option<Value>,
    name: Vec<u8>,
    flags: i64,
    chunk: usize,
    /// The callback is running or has failed.
    busy: bool,
}

impl OutputBuffer {
    /// Whether enough has been written for the buffer to be passed on by itself.
    pub(crate) fn is_full(&self) -> bool {
        self.chunk > 0 && self.data.len() >= self.chunk && !self.busy
    }
}

fn contents(vm: &Vm) -> Value {
    let top = vm.ob_stack.last();
    top.map_or(Value::Bool(false), |b| Value::bytes(b.data.clone()))
}

fn ob_start(vm: &mut Vm, c: &mut Call) -> NativeResult {
    // Nothing is ever pushed on top of a busy buffer.
    if vm.ob_stack.last().is_some_and(|b| b.busy) {
        let msg = "ob_start(): Cannot use output buffering in output buffering display handlers";
        return Err(Fail::Abort(vm.fatal_here(c.frames, msg.to_string())));
    }
    let mut buffer = OutputBuffer {
        name: b"default output handler".to_vec(),
        flags: c.int(2, CLEANABLE | FLUSHABLE | REMOVABLE) & 0x70,
        chunk: usize::try_from(c.int(1, 0)).unwrap_or(0),
        ..OutputBuffer::default()
    };
    if c.given(0) {
        let f = c.args[0].clone();
        if !vm.is_callable_from(c.frames, &f, c.host)? {
            let why = vm.describe_bad_callback(c.frames, &f);
            c.warn(vm, why);
            c.raise(
                vm,
                E_NOTICE,
                "ob_start(): Failed to create buffer".to_string(),
            );
            return Ok(Value::Bool(false));
        }
        buffer.name = match &f {
            Value::Bytes(b) => b.to_vec(),
            Value::Array(id) => {
                let part = |i| vm.heap.array(*id).get(&ArrayKey::Int(i));
                let class = match part(0).map(|v| vm.heap.deref_value(v)) {
                    Some(Value::Object(oid)) => vm.heap.object(*oid).class_name.to_vec(),
                    Some(v) => v.to_echo_bytes(&vm.heap),
                    None => Vec::new(),
                };
                let method = part(1).map_or_else(Vec::new, |v| v.to_echo_bytes(&vm.heap));
                [&class[..], b"::", &method].concat()
            }
            Value::Closure(_) => b"Closure::__invoke".to_vec(),
            Value::Object(oid) => [&vm.heap.object(*oid).class_name[..], b"::__invoke"].concat(),
            _ => Vec::new(),
        };
        buffer.flags |= 1;
        buffer.callback = Some(std::mem::replace(&mut c.args[0], Value::Null));
    }
    vm.ob_stack.push(buffer);
    Ok(Value::Bool(true))
}

/// Empty the innermost buffer, and possibly remove it or pass on what was in it.
fn act(
    vm: &mut Vm,
    c: &mut Call,
    verb: &str,
    missing: &str,
    needs: i64,
    remove: bool,
    send: bool,
) -> NativeResult {
    let level = vm.ob_stack.len();
    let Some(top) = vm.ob_stack.last() else {
        let msg = format!(
            "{}(): Failed to {verb} buffer. No buffer to {missing}",
            c.name
        );
        c.raise(vm, E_NOTICE, msg);
        return Ok(Value::Bool(false));
    };
    if top.busy {
        return Ok(Value::Bool(false));
    }
    if top.flags & needs == 0 {
        let verb = match (c.name, remove && send) {
            (_, false) => verb,
            _ => "send",
        };
        let msg = format!(
            "{}(): Failed to {verb} buffer of {} ({})",
            c.name,
            String::from_utf8_lossy(&top.name),
            level - 1
        );
        c.raise(vm, E_NOTICE, msg);
        return Ok(Value::Bool(false));
    }
    vm.empty_buffer(c.frames, c.host, remove, send)?;
    Ok(Value::Bool(true))
}

impl Vm {
    /// Run the innermost buffer's content through its callback and pass it on, or drop it.
    pub(crate) fn empty_buffer(
        &mut self,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
        remove: bool,
        send: bool,
    ) -> Result<(), Diagnostic> {
        let Some(top) = self.ob_stack.last_mut() else {
            return Ok(());
        };
        let mut data = std::mem::take(&mut top.data);
        let mut result = Ok(());
        if let Some(callback) = top.callback.clone()
            && !top.busy
            && top.flags & DISABLED == 0
        {
            let mut phase = match (remove, send) {
                (true, _) => PHASE_FINAL,
                (false, true) => PHASE_FLUSH,
                (false, false) => PHASE_CLEAN,
            };
            if !send {
                phase |= PHASE_CLEAN;
            }
            if top.flags & STARTED == 0 {
                phase |= PHASE_START;
                top.flags |= STARTED;
            }
            top.busy = true;
            let depth = self.ob_stack.len();
            self.heap.retain_value(&callback);
            let args = vec![Value::bytes(data.clone()), Value::Int(phase)];
            let returned = self.invoke_callable_returning_value(frames, callback, args, host);
            self.ob_stack.truncate(depth);
            let top = self.ob_stack.last_mut().expect("still there");
            top.busy = false;
            // The callback's own output is dropped.
            top.data.clear();
            match returned {
                Ok(Value::Bool(false)) => top.flags |= DISABLED,
                Ok(v) => {
                    let text = self.stringify(frames, v, host);
                    match text {
                        Ok(text) => data = text,
                        Err(e) => result = Err(e),
                    }
                }
                Err(e) => {
                    top.flags |= DISABLED;
                    result = Err(e);
                }
            }
        }
        if remove
            && let Some(top) = self.ob_stack.pop()
            && let Some(callback) = top.callback
        {
            self.heap.release_value(&callback);
        }
        if send && !data.is_empty() {
            let own = if remove { None } else { self.ob_stack.pop() };
            let written = self.write_output(&data, host);
            self.ob_stack.extend(own);
            if written.is_err() {
                return Err(self.fatal_here(frames, "stdout write error".to_string()));
            }
        }
        result
    }
}

fn ob_get_status(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let full = c.boolean(0, false);
    let mut out = PhpArray::new();
    let n = vm.ob_stack.len();
    for i in if full { 0 } else { n.saturating_sub(1) }..n {
        let b = &vm.ob_stack[i];
        let user = b.callback.is_some();
        let fields = [
            ("name", string(b.name.clone())),
            ("type", Value::Int(i64::from(user))),
            ("flags", Value::Int(b.flags)),
            ("level", Value::Int(i as i64)),
            ("chunk_size", Value::Int(b.chunk as i64)),
            (
                "buffer_size",
                Value::Int(b.data.len().max(1).next_multiple_of(4096).max(16384) as i64),
            ),
            ("buffer_used", Value::Int(b.data.len() as i64)),
        ];
        let mut one = PhpArray::new();
        for (k, v) in fields {
            one.insert(ArrayKey::Bytes(k.into()), v);
        }
        if !full {
            return Ok(array_value(vm, one));
        }
        let one = array_value(vm, one);
        out.push(one);
    }
    Ok(array_value(vm, out))
}
