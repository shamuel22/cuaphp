use std::cmp::Ordering;
use std::collections::HashMap;

use crate::bytecode::{
    CallSpec, Constant, FuncId, FunctionChunk, Instruction, Program, Reg, verify_program,
};
use crate::heap::{
    ArrayId, ArrayKey, ClosureObject, ExceptionId, ExceptionObject, Heap, PhpArray, RefId,
    exception_matches_catch,
};
use crate::host::{Diagnostic, Host};
use crate::value::{Value, ValueError, check_or_coerce_type};

/// Independent execution resource budget for a single VM run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudget {
    pub max_steps: u64,
    pub max_call_depth: usize,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            max_steps: 10_000_000,
            max_call_depth: 512,
        }
    }
}

/// Observable outcome of executing a verified bytecode `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub steps_executed: u64,
}

#[derive(Debug)]
struct ForeachState {
    array_id: ArrayId,
    pos: usize,
}

#[derive(Debug)]
enum PendingAction {
    Return(Value),
    Throw(ExceptionId),
}

#[derive(Debug)]
struct CallFrame {
    func_id: FuncId,
    regs: Vec<Value>,
    pc: usize,
    return_dst: Option<Reg>,
    foreach_stack: Vec<ForeachState>,
    finally_stack: Vec<PendingAction>,
}

/// Register-based virtual machine with generational heap, CoW arrays, reference cells,
/// multi-frame function/closure calls, and `try`/`catch`/`finally` exception unwinding.
pub struct Vm {
    budget: ExecutionBudget,
    heap: Heap,
}

impl Vm {
    pub fn new(budget: ExecutionBudget) -> Self {
        Self {
            budget,
            heap: Heap::new(),
        }
    }

    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    pub fn execute(
        &mut self,
        program: &Program,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        verify_program(program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;

        let mut fn_table: HashMap<Vec<u8>, FuncId> = HashMap::new();
        for (idx, chunk) in program.functions.iter().enumerate().skip(1) {
            if chunk.name != b"{closure}" {
                let lower: Vec<u8> = chunk.name.iter().map(u8::to_ascii_lowercase).collect();
                fn_table.insert(lower, FuncId(idx as u32));
            }
        }

        let main_regs = vec![Value::Undefined; program.functions[0].register_count as usize];
        let mut frames = vec![CallFrame {
            func_id: FuncId(0),
            regs: main_regs,
            pc: 0,
            return_dst: None,
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        }];

        let mut steps: u64 = 0;
        let mut suppress_depth: u32 = 0;

        let result = loop {
            let Some(top) = frames.last() else {
                break Ok(ExecOutcome {
                    exit_code: 0,
                    steps_executed: steps,
                });
            };
            let func_id = top.func_id;
            let chunk = &program.functions[func_id.0 as usize];
            if top.pc >= chunk.instructions.len() {
                let finished = frames.pop().expect("non-empty frames");
                self.release_frame(finished);
                continue;
            }

            if steps >= self.budget.max_steps {
                break Err(Diagnostic::limit_exceeded(format!(
                    "execution step limit ({}) exceeded",
                    self.budget.max_steps
                )));
            }
            steps += 1;

            let instr_pc = frames.last().unwrap().pc;
            frames.last_mut().unwrap().pc += 1;
            let instr = chunk.instructions[instr_pc];
            let line = chunk.line_map.get(instr_pc).copied();

            match instr {
                Instruction::LoadConst { dst, constant } => {
                    let val = program.constants[constant.0 as usize].to_value();
                    self.write_temp(&mut frames, dst, val);
                }
                Instruction::Move { dst, src } => {
                    let val = self.read_deref(&frames, src);
                    self.write_temp(&mut frames, dst, val);
                }
                Instruction::AssignVar { dst, slot, src } => {
                    let val = self.read_deref(&frames, src);
                    self.assign_var_slot(&mut frames, slot, val.clone());
                    self.heap.retain_value(&val);
                    self.write_temp(&mut frames, dst, val);
                }
                Instruction::BindVarRef { dst_slot, src_slot } => {
                    let ref_id = self.ensure_var_ref(&mut frames, src_slot);
                    self.heap.retain_ref(ref_id);
                    self.rebind_slot(&mut frames, dst_slot, Value::Ref(ref_id));
                }
                Instruction::ReadVar { dst, slot, name } => {
                    let frame = frames.last().unwrap();
                    let raw = &frame.regs[slot.0 as usize];
                    let is_undef = matches!(self.heap.deref_value(raw), Value::Undefined);
                    if is_undef {
                        if suppress_depth == 0 {
                            let var_name = match &program.constants[name.0 as usize] {
                                Constant::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                                _ => String::new(),
                            };
                            let warn = Diagnostic::warning(
                                format!("Undefined variable ${var_name}"),
                                program.source_path.clone(),
                                line,
                            );
                            let _ = host.write_stderr(&warn.format_cli());
                        }
                        self.write_temp(&mut frames, dst, Value::Null);
                    } else {
                        let val = self.heap.clone_deref(raw);
                        self.write_temp(&mut frames, dst, val);
                    }
                }
                Instruction::UnsetVar { slot } => {
                    self.rebind_slot(&mut frames, slot, Value::Undefined);
                }
                Instruction::NewArray { dst } => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.write_temp(&mut frames, dst, Value::Array(id));
                }
                Instruction::ArrayPush { arr, val } => {
                    let v = self.read_deref(&frames, val);
                    let arr_id = match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[arr.0 as usize])
                    {
                        Value::Array(id) => *id,
                        _ => unreachable!("ArrayPush expects array"),
                    };
                    self.heap.array_mut(arr_id).push(v);
                }
                Instruction::ArrayInitSet { arr, key, val } => {
                    let key_val = self.read_deref(&frames, key);
                    let k = ArrayKey::from_value(&key_val);
                    self.heap.release_value(&key_val);
                    let v = self.read_deref(&frames, val);
                    let arr_id = match self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[arr.0 as usize])
                    {
                        Value::Array(id) => *id,
                        _ => unreachable!("ArrayInitSet expects array"),
                    };
                    if let Some(old) = self.heap.array_mut(arr_id).insert(k, v) {
                        self.heap.release_value(&old);
                    }
                }
                Instruction::ArrayGet { dst, arr, key } => {
                    let arr_val = self.read_deref(&frames, arr);
                    let key_val = self.read_deref(&frames, key);
                    let res = match &arr_val {
                        Value::Array(id) => {
                            let k = ArrayKey::from_value(&key_val);
                            match self.heap.array(*id).get(&k).cloned() {
                                Some(slot_val) => self.heap.clone_deref(&slot_val),
                                None => Value::Null,
                            }
                        }
                        _ => Value::Null,
                    };
                    self.heap.release_value(&arr_val);
                    self.heap.release_value(&key_val);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::ArrayPathAssign {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    append,
                    val,
                } => {
                    let keys = self.collect_keys(&frames, key_start, key_count);
                    let new_val = self.read_deref(&frames, val);
                    self.heap.retain_value(&new_val);
                    self.array_path_assign(&mut frames, base_slot, &keys, append, new_val.clone());
                    self.write_temp(&mut frames, dst, new_val);
                }
                Instruction::ArrayPathUpdate {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    inc,
                    pre,
                } => {
                    let keys = self.collect_keys(&frames, key_start, key_count);
                    let out = self.array_path_update(&mut frames, base_slot, &keys, inc, pre);
                    self.write_temp(&mut frames, dst, out);
                }
                Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let keys = self.collect_keys(&frames, key_start, key_count);
                    let ref_id = self.ensure_array_elem_ref(&mut frames, base_slot, &keys);
                    self.heap.retain_ref(ref_id);
                    self.rebind_slot(&mut frames, dst_slot, Value::Ref(ref_id));
                }
                Instruction::ArrayPathUnset {
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    let keys = self.collect_keys(&frames, key_start, key_count);
                    self.array_path_unset(&mut frames, base_slot, &keys);
                }
                Instruction::ForeachBegin { src, by_ref } => {
                    let array_id = if by_ref {
                        let id = self.separate_var_array_clean(&mut frames, src);
                        self.heap.retain_array(id);
                        id
                    } else {
                        let val = self.read_deref(&frames, src);
                        match val {
                            Value::Array(id) => id, // already retained by read_deref
                            other => {
                                self.heap.release_value(&other);
                                self.heap.alloc_array(PhpArray::new())
                            }
                        }
                    };
                    frames
                        .last_mut()
                        .unwrap()
                        .foreach_stack
                        .push(ForeachState { array_id, pos: 0 });
                }
                Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    by_ref,
                    end_target,
                } => {
                    let next_item = {
                        let state = frames
                            .last_mut()
                            .unwrap()
                            .foreach_stack
                            .last_mut()
                            .expect("active foreach");
                        let arr = self.heap.array(state.array_id);
                        let entries = arr.raw_entries();
                        while state.pos < entries.len() && entries[state.pos].is_none() {
                            state.pos += 1;
                        }
                        if state.pos >= entries.len() {
                            None
                        } else {
                            let idx = state.pos;
                            state.pos += 1;
                            Some((state.array_id, idx))
                        }
                    };

                    match next_item {
                        None => {
                            let popped = frames
                                .last_mut()
                                .unwrap()
                                .foreach_stack
                                .pop()
                                .expect("active foreach");
                            self.heap.release_array(popped.array_id);
                            frames.last_mut().unwrap().pc = end_target as usize;
                        }
                        Some((array_id, idx)) => {
                            let key_val = self
                                .heap
                                .array(array_id)
                                .entry_at(idx)
                                .expect("live entry")
                                .0
                                .to_value();
                            if let Some(ks) = key_slot {
                                self.assign_var_slot(&mut frames, ks, key_val);
                            }
                            if by_ref {
                                let ref_id = self.ensure_array_pos_ref(array_id, idx);
                                self.heap.retain_ref(ref_id);
                                self.rebind_slot(&mut frames, val_slot, Value::Ref(ref_id));
                            } else {
                                let slot_val = self
                                    .heap
                                    .array(array_id)
                                    .entry_at(idx)
                                    .expect("live entry")
                                    .1
                                    .clone();
                                let val = self.heap.clone_deref(&slot_val);
                                self.assign_var_slot(&mut frames, val_slot, val);
                            }
                        }
                    }
                }
                Instruction::ForeachEnd => {
                    if let Some(popped) = frames.last_mut().unwrap().foreach_stack.pop() {
                        self.heap.release_array(popped.array_id);
                    }
                }
                Instruction::Add { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_add(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Sub { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_sub(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Mul { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = f.regs[lhs.0 as usize].php_mul(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Div { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_div(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(&mut frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, program, line);
                            if let Err(diag) =
                                self.throw_exception(&mut frames, program, exc, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                    }
                }
                Instruction::Mod { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    match f.regs[lhs.0 as usize].php_mod(&f.regs[rhs.0 as usize], &self.heap) {
                        Ok(res) => self.write_temp(&mut frames, dst, res),
                        Err(err) => {
                            let exc = self.alloc_value_error(err, program, line);
                            if let Err(diag) =
                                self.throw_exception(&mut frames, program, exc, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                    }
                }
                Instruction::Concat { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res =
                        f.regs[lhs.0 as usize].php_concat(&f.regs[rhs.0 as usize], &self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Plus { dst, src } => {
                    let res = frames.last().unwrap().regs[src.0 as usize].php_plus(&self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Neg { dst, src } => {
                    let res = frames.last().unwrap().regs[src.0 as usize].php_neg(&self.heap);
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Not { dst, src } => {
                    let res = Value::Bool(
                        !frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::ToBool { dst, src } => {
                    let res = Value::Bool(
                        frames.last().unwrap().regs[src.0 as usize].to_bool(&self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Eq { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Neq { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_eq(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Identical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::NotIdentical { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        !f.regs[lhs.0 as usize].php_identical(&f.regs[rhs.0 as usize], &self.heap),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Lt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Less),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Lte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Less | Ordering::Equal)
                    ));
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Gt { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap)
                            == Some(Ordering::Greater),
                    );
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::Gte { dst, lhs, rhs } => {
                    let f = frames.last().unwrap();
                    let res = Value::Bool(matches!(
                        f.regs[lhs.0 as usize].php_cmp(&f.regs[rhs.0 as usize], &self.heap),
                        Some(Ordering::Greater | Ordering::Equal)
                    ));
                    self.write_temp(&mut frames, dst, res);
                }
                Instruction::IncVar { dst, slot, pre } => {
                    let old = self.read_deref(&frames, slot);
                    let old_norm = if matches!(old, Value::Undefined) {
                        Value::Null
                    } else {
                        old
                    };
                    let next = old_norm.php_inc(&self.heap);
                    self.assign_var_slot(&mut frames, slot, next.clone());
                    let out = if pre {
                        self.heap.retain_value(&next);
                        self.heap.release_value(&old_norm);
                        next
                    } else {
                        old_norm
                    };
                    self.write_temp(&mut frames, dst, out);
                }
                Instruction::DecVar { dst, slot, pre } => {
                    let old = self.read_deref(&frames, slot);
                    let old_norm = if matches!(old, Value::Undefined) {
                        Value::Null
                    } else {
                        old
                    };
                    let next = old_norm.php_dec(&self.heap);
                    self.assign_var_slot(&mut frames, slot, next.clone());
                    let out = if pre {
                        self.heap.retain_value(&next);
                        self.heap.release_value(&old_norm);
                        next
                    } else {
                        old_norm
                    };
                    self.write_temp(&mut frames, dst, out);
                }
                Instruction::Jump { target } => {
                    frames.last_mut().unwrap().pc = target as usize;
                }
                Instruction::JumpIfFalse { cond, target } => {
                    if !frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                Instruction::JumpIfTrue { cond, target } => {
                    if frames.last().unwrap().regs[cond.0 as usize].to_bool(&self.heap) {
                        frames.last_mut().unwrap().pc = target as usize;
                    }
                }
                Instruction::MakeClosure {
                    dst,
                    func_id: target_fn,
                    capture_spec,
                } => {
                    let bindings = chunk.capture_bindings[capture_spec as usize].clone();
                    let mut captures = Vec::with_capacity(bindings.len());
                    for b in bindings {
                        if b.by_ref {
                            let rid = self.ensure_var_ref(&mut frames, b.src_slot);
                            self.heap.retain_ref(rid);
                            captures.push(Value::Ref(rid));
                        } else {
                            let val = self.read_deref(&frames, b.src_slot);
                            captures.push(val);
                        }
                    }
                    let cid = self.heap.alloc_closure(ClosureObject {
                        func_id: target_fn,
                        captures,
                    });
                    self.write_temp(&mut frames, dst, Value::Closure(cid));
                }
                Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    let fn_name = match &program.constants[name.0 as usize] {
                        Constant::Bytes(b) => b.as_slice(),
                        _ => b"",
                    };
                    let lower: Vec<u8> = fn_name.iter().map(u8::to_ascii_lowercase).collect();
                    let spec = &chunk.call_specs[call_spec as usize];
                    if let Some(&target_fn) = fn_table.get(&lower) {
                        if let Err(exc) = self.push_user_call(
                            &mut frames,
                            program,
                            target_fn,
                            None,
                            spec,
                            dst,
                            chunk.strict_types,
                            line,
                        ) && let Err(diag) =
                            self.throw_exception(&mut frames, program, exc, instr_pc)
                        {
                            break Err(diag);
                        }
                    } else {
                        match self.invoke_builtin(fn_name, spec, &frames, host, program, line) {
                            Ok(val) => self.write_temp(&mut frames, dst, val),
                            Err(diag) => break Err(diag),
                        }
                    }
                }
                Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    let callee_val = self.read_deref(&frames, callee);
                    let spec = &chunk.call_specs[call_spec as usize];
                    match callee_val {
                        Value::Closure(cid) => {
                            let target_fn = self.heap.closure(cid).func_id;
                            let res = self.push_user_call(
                                &mut frames,
                                program,
                                target_fn,
                                Some(cid),
                                spec,
                                dst,
                                chunk.strict_types,
                                line,
                            );
                            self.heap.release_closure(cid);
                            if let Err(exc) = res
                                && let Err(diag) =
                                    self.throw_exception(&mut frames, program, exc, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.heap.alloc_exception(ExceptionObject {
                                class_name: b"TypeError".to_vec(),
                                message: b"Value is not callable".to_vec(),
                                file: program.source_path.clone(),
                                line: line.unwrap_or(0),
                            });
                            if let Err(diag) =
                                self.throw_exception(&mut frames, program, exc, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                    }
                }
                Instruction::NewException {
                    dst,
                    class_name,
                    msg,
                } => {
                    let cname = match &program.constants[class_name.0 as usize] {
                        Constant::Bytes(b) => b.clone(),
                        _ => b"Exception".to_vec(),
                    };
                    let message = match msg {
                        Some(mreg) => {
                            let mv = self.read_deref(&frames, mreg);
                            let bytes = mv.to_echo_bytes(&self.heap);
                            self.heap.release_value(&mv);
                            bytes
                        }
                        None => Vec::new(),
                    };
                    let eid = self.heap.alloc_exception(ExceptionObject {
                        class_name: cname,
                        message,
                        file: program.source_path.clone(),
                        line: line.unwrap_or(0),
                    });
                    self.write_temp(&mut frames, dst, Value::Exception(eid));
                }
                Instruction::Throw { src } => {
                    let val = self.read_deref(&frames, src);
                    match val {
                        Value::Exception(eid) => {
                            if let Err(diag) =
                                self.throw_exception(&mut frames, program, eid, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                        other => {
                            self.heap.release_value(&other);
                            let exc = self.heap.alloc_exception(ExceptionObject {
                                class_name: b"Error".to_vec(),
                                message: b"Can only throw objects implementing Throwable".to_vec(),
                                file: program.source_path.clone(),
                                line: line.unwrap_or(0),
                            });
                            if let Err(diag) =
                                self.throw_exception(&mut frames, program, exc, instr_pc)
                            {
                                break Err(diag);
                            }
                        }
                    }
                }
                Instruction::Return { src } => {
                    let raw_ret = match src {
                        Some(r) => self.read_deref(&frames, r),
                        None => Value::Null,
                    };
                    let checked = if let Some(hint) = &chunk.return_type {
                        match check_or_coerce_type(&raw_ret, hint, chunk.strict_types, &self.heap) {
                            Ok(coerced) => {
                                self.heap.retain_value(&coerced);
                                self.heap.release_value(&raw_ret);
                                coerced
                            }
                            Err(msg) => {
                                self.heap.release_value(&raw_ret);
                                let exc = self.heap.alloc_exception(ExceptionObject {
                                    class_name: b"TypeError".to_vec(),
                                    message: format!(
                                        "{}(): Return value {msg}",
                                        String::from_utf8_lossy(&chunk.name)
                                    )
                                    .into_bytes(),
                                    file: program.source_path.clone(),
                                    line: line.unwrap_or(0),
                                });
                                if let Err(diag) =
                                    self.throw_exception(&mut frames, program, exc, instr_pc)
                                {
                                    break Err(diag);
                                }
                                continue;
                            }
                        }
                    } else {
                        raw_ret
                    };

                    if let Some(ft) = find_enclosing_finally(chunk, instr_pc) {
                        let f = frames.last_mut().unwrap();
                        f.finally_stack.push(PendingAction::Return(checked));
                        f.pc = ft as usize;
                    } else {
                        let finished = frames.pop().expect("active frame");
                        let ret_dst = finished.return_dst;
                        self.release_frame(finished);
                        if let Some(dst_reg) = ret_dst {
                            self.write_temp(&mut frames, dst_reg, checked);
                        } else {
                            self.heap.release_value(&checked);
                            break Ok(ExecOutcome {
                                exit_code: 0,
                                steps_executed: steps,
                            });
                        }
                    }
                }
                Instruction::EndFinally => {
                    let pending = frames.last_mut().unwrap().finally_stack.pop();
                    if let Some(action) = pending {
                        match action {
                            PendingAction::Return(val) => {
                                if let Some(ft) = find_enclosing_finally(chunk, instr_pc) {
                                    let f = frames.last_mut().unwrap();
                                    f.finally_stack.push(PendingAction::Return(val));
                                    f.pc = ft as usize;
                                } else {
                                    let finished = frames.pop().expect("active frame");
                                    let ret_dst = finished.return_dst;
                                    self.release_frame(finished);
                                    if let Some(dst_reg) = ret_dst {
                                        self.write_temp(&mut frames, dst_reg, val);
                                    } else {
                                        self.heap.release_value(&val);
                                        break Ok(ExecOutcome {
                                            exit_code: 0,
                                            steps_executed: steps,
                                        });
                                    }
                                }
                            }
                            PendingAction::Throw(eid) => {
                                if let Err(diag) =
                                    self.throw_exception(&mut frames, program, eid, instr_pc)
                                {
                                    break Err(diag);
                                }
                            }
                        }
                    }
                }
                Instruction::Echo { src } => {
                    let bytes =
                        frames.last().unwrap().regs[src.0 as usize].to_echo_bytes(&self.heap);
                    if !bytes.is_empty()
                        && let Err(err) = host.write_stdout(&bytes)
                    {
                        break Err(Diagnostic::runtime_error(
                            format!("stdout write error: {err}"),
                            program.source_path.clone(),
                            line,
                        ));
                    }
                }
                Instruction::Exit { status } => {
                    let code = match status {
                        None => 0,
                        Some(reg) => match self
                            .heap
                            .deref_value(&frames.last().unwrap().regs[reg.0 as usize])
                        {
                            Value::Int(n) => (*n & 0xff) as i32,
                            Value::Undefined | Value::Null => 0,
                            other => {
                                let bytes = other.to_echo_bytes(&self.heap);
                                if !bytes.is_empty() {
                                    let _ = host.write_stdout(&bytes);
                                }
                                0
                            }
                        },
                    };
                    break Ok(ExecOutcome {
                        exit_code: code,
                        steps_executed: steps,
                    });
                }
                Instruction::PushSuppress => {
                    suppress_depth = suppress_depth.saturating_add(1);
                }
                Instruction::PopSuppress => {
                    suppress_depth = suppress_depth.saturating_sub(1);
                }
                Instruction::Halt => {
                    break Ok(ExecOutcome {
                        exit_code: 0,
                        steps_executed: steps,
                    });
                }
            }
        };

        while let Some(frame) = frames.pop() {
            self.release_frame(frame);
        }
        result
    }

    // --- Frame & Heap Helpers ---

    fn release_frame(&mut self, frame: CallFrame) {
        for fs in frame.foreach_stack {
            self.heap.release_array(fs.array_id);
        }
        for pa in frame.finally_stack {
            match pa {
                PendingAction::Return(v) => self.heap.release_value(&v),
                PendingAction::Throw(e) => self.heap.release_exception(e),
            }
        }
        for v in frame.regs {
            self.heap.release_value(&v);
        }
    }

    fn read_deref(&mut self, frames: &[CallFrame], reg: Reg) -> Value {
        let raw = &frames.last().unwrap().regs[reg.0 as usize];
        self.heap.clone_deref(raw)
    }

    fn write_temp(&mut self, frames: &mut [CallFrame], reg: Reg, val: Value) {
        let old = std::mem::replace(&mut frames.last_mut().unwrap().regs[reg.0 as usize], val);
        self.heap.release_value(&old);
    }

    fn rebind_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let old = std::mem::replace(&mut frames.last_mut().unwrap().regs[slot.0 as usize], val);
        self.heap.release_value(&old);
    }

    /// Assign a dereferenced value by-value to a local variable slot.
    /// If the slot holds a `Value::Ref(rid)`, mutates the shared reference cell!
    fn assign_var_slot(&mut self, frames: &mut [CallFrame], slot: Reg, val: Value) {
        let existing_ref = match frames.last().unwrap().regs[slot.0 as usize] {
            Value::Ref(rid) => Some(rid),
            _ => None,
        };
        if let Some(rid) = existing_ref {
            self.heap.set_ref_val(rid, val);
        } else {
            self.rebind_slot(frames, slot, val);
        }
    }

    /// Ensure a local variable slot contains a `Value::Ref(rid)` and return its `RefId`.
    fn ensure_var_ref(&mut self, frames: &mut [CallFrame], slot: Reg) -> RefId {
        if let Value::Ref(rid) = frames.last().unwrap().regs[slot.0 as usize] {
            return rid;
        }
        let existing = std::mem::replace(
            &mut frames.last_mut().unwrap().regs[slot.0 as usize],
            Value::Undefined,
        );
        let init = if matches!(existing, Value::Undefined) {
            Value::Null
        } else {
            existing
        };
        let rid = self.heap.alloc_ref(init);
        frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Ref(rid);
        rid
    }

    fn collect_keys(&mut self, frames: &[CallFrame], start: Reg, count: u32) -> Vec<ArrayKey> {
        let mut keys = Vec::with_capacity(count as usize);
        for i in 0..count {
            let v = self.read_deref(frames, Reg(start.0 + i));
            keys.push(ArrayKey::from_value(&v));
            self.heap.release_value(&v);
        }
        keys
    }

    fn separate_var_array_clean(&mut self, frames: &mut [CallFrame], slot: Reg) -> ArrayId {
        match frames.last().unwrap().regs[slot.0 as usize].clone() {
            Value::Array(id) => {
                let sep = self.heap.separate_array(id);
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(sep);
                sep
            }
            Value::Ref(rid) => match self.heap.ref_val(rid).clone() {
                Value::Array(id) => {
                    if self.heap.array_refcount(id) == 1 {
                        id
                    } else {
                        // Retain `id` once so `separate_array` releases our temp retain and
                        // `set_ref_val` cleanly releases the ref cell's own reference.
                        self.heap.retain_array(id);
                        let sep = self.heap.separate_array(id);
                        self.heap.set_ref_val(rid, Value::Array(sep));
                        sep
                    }
                }
                _ => {
                    let id = self.heap.alloc_array(PhpArray::new());
                    self.heap.set_ref_val(rid, Value::Array(id));
                    id
                }
            },
            old => {
                let id = self.heap.alloc_array(PhpArray::new());
                frames.last_mut().unwrap().regs[slot.0 as usize] = Value::Array(id);
                self.heap.release_value(&old);
                id
            }
        }
    }

    /// Separate intermediate arrays along `keys[..len-1]` (or all `keys` when `append=true`).
    fn walk_writable_array(&mut self, mut cur: ArrayId, keys: &[ArrayKey]) -> ArrayId {
        for key in keys {
            let next = self.heap.array(cur).get(key).cloned();
            cur = match next {
                Some(Value::Array(child)) => {
                    if self.heap.array_refcount(child) == 1 {
                        child
                    } else {
                        self.heap.retain_array(child);
                        let sep = self.heap.separate_array(child);
                        if let Some(old) = self
                            .heap
                            .array_mut(cur)
                            .insert(key.clone(), Value::Array(sep))
                        {
                            self.heap.release_value(&old);
                        }
                        sep
                    }
                }
                Some(Value::Ref(rid)) => match self.heap.ref_val(rid).clone() {
                    Value::Array(child) => {
                        if self.heap.array_refcount(child) == 1 {
                            child
                        } else {
                            self.heap.retain_array(child);
                            let sep = self.heap.separate_array(child);
                            self.heap.set_ref_val(rid, Value::Array(sep));
                            sep
                        }
                    }
                    _ => {
                        let child = self.heap.alloc_array(PhpArray::new());
                        self.heap.set_ref_val(rid, Value::Array(child));
                        child
                    }
                },
                _ => {
                    let child = self.heap.alloc_array(PhpArray::new());
                    if let Some(old) = self
                        .heap
                        .array_mut(cur)
                        .insert(key.clone(), Value::Array(child))
                    {
                        self.heap.release_value(&old);
                    }
                    child
                }
            };
        }
        cur
    }

    fn array_path_assign(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
        append: bool,
        val: Value,
    ) {
        let root = self.separate_var_array_clean(frames, base_slot);
        if append {
            let target = self.walk_writable_array(root, keys);
            self.heap.array_mut(target).push(val);
            return;
        }
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        let existing_ref = match self.heap.array(target).get(last_key) {
            Some(Value::Ref(rid)) => Some(*rid),
            _ => None,
        };
        if let Some(rid) = existing_ref {
            self.heap.set_ref_val(rid, val);
        } else if let Some(old) = self.heap.array_mut(target).insert(last_key.clone(), val) {
            self.heap.release_value(&old);
        }
    }

    fn array_path_update(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
        inc: bool,
        pre: bool,
    ) -> Value {
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        let cur_slot = self.heap.array(target).get(last_key).cloned();
        let old = match &cur_slot {
            Some(v) => self.heap.clone_deref(v),
            None => Value::Null,
        };
        let next = if inc {
            old.php_inc(&self.heap)
        } else {
            old.php_dec(&self.heap)
        };
        if let Some(Value::Ref(rid)) = cur_slot {
            self.heap.set_ref_val(rid, next.clone());
        } else if let Some(prev) = self
            .heap
            .array_mut(target)
            .insert(last_key.clone(), next.clone())
        {
            self.heap.release_value(&prev);
        }
        if pre {
            self.heap.retain_value(&next);
            self.heap.release_value(&old);
            next
        } else {
            old
        }
    }

    fn ensure_array_elem_ref(
        &mut self,
        frames: &mut [CallFrame],
        base_slot: Reg,
        keys: &[ArrayKey],
    ) -> RefId {
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty index path");
        let target = self.walk_writable_array(root, prefix);
        if let Some(Value::Ref(rid)) = self.heap.array(target).get(last_key) {
            return *rid;
        }
        let existing = match self.heap.array(target).get(last_key).cloned() {
            Some(v) => {
                self.heap.retain_value(&v);
                v
            }
            None => Value::Null,
        };
        let rid = self.heap.alloc_ref(existing);
        if let Some(old) = self
            .heap
            .array_mut(target)
            .insert(last_key.clone(), Value::Ref(rid))
        {
            self.heap.release_value(&old);
        }
        rid
    }

    fn ensure_array_pos_ref(&mut self, array_id: ArrayId, pos: usize) -> RefId {
        if let Some((_, Value::Ref(rid))) = self.heap.array(array_id).entry_at(pos) {
            return *rid;
        }
        let existing = self
            .heap
            .array(array_id)
            .entry_at(pos)
            .expect("live entry")
            .1
            .clone();
        let rid = self.heap.alloc_ref(existing);
        self.heap
            .array_mut(array_id)
            .entry_mut_at(pos)
            .expect("live entry")
            .1 = Value::Ref(rid);
        rid
    }

    fn array_path_unset(&mut self, frames: &mut [CallFrame], base_slot: Reg, keys: &[ArrayKey]) {
        if keys.is_empty() {
            return;
        }
        // Only separate if the base is actually an array.
        if !matches!(
            self.heap
                .deref_value(&frames.last().unwrap().regs[base_slot.0 as usize]),
            Value::Array(_)
        ) {
            return;
        }
        let root = self.separate_var_array_clean(frames, base_slot);
        let (last_key, prefix) = keys.split_last().expect("non-empty");
        let target = self.walk_writable_array(root, prefix);
        if let Some(old) = self.heap.array_mut(target).remove(last_key) {
            self.heap.release_value(&old);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_user_call(
        &mut self,
        frames: &mut Vec<CallFrame>,
        program: &Program,
        target_fn: FuncId,
        closure_id: Option<crate::heap::ClosureId>,
        spec: &CallSpec,
        return_dst: Reg,
        caller_strict: bool,
        line: Option<u32>,
    ) -> Result<(), ExceptionId> {
        if frames.len() >= self.budget.max_call_depth {
            return Err(self.heap.alloc_exception(ExceptionObject {
                class_name: b"Error".to_vec(),
                message: format!(
                    "Maximum call stack depth ({}) exceeded",
                    self.budget.max_call_depth
                )
                .into_bytes(),
                file: program.source_path.clone(),
                line: line.unwrap_or(0),
            }));
        }

        let callee = &program.functions[target_fn.0 as usize];
        let mut new_regs = vec![Value::Undefined; callee.register_count as usize];

        // Bind closure `use (...)` captures.
        if let Some(cid) = closure_id {
            let captured = self.heap.closure(cid).captures.clone();
            for (spec_cap, val) in callee.captures.iter().zip(captured) {
                self.heap.retain_value(&val);
                new_regs[spec_cap.slot.0 as usize] = val;
            }
        }

        // Bind positional & named arguments.
        let mut bound: Vec<Option<usize>> = vec![None; callee.params.len()];
        let mut variadic_extra: Vec<(Option<Vec<u8>>, usize)> = Vec::new();
        let variadic_idx = callee.params.iter().position(|p| p.variadic);
        let mut pos_idx = 0usize;

        for (arg_i, arg) in spec.args.iter().enumerate() {
            if let Some(name_const) = arg.name {
                let arg_name = match &program.constants[name_const.0 as usize] {
                    Constant::Bytes(b) => b.as_slice(),
                    _ => b"",
                };
                if let Some(p_idx) = callee.params.iter().position(|p| p.name == arg_name) {
                    if bound[p_idx].is_some() {
                        for r in new_regs {
                            self.heap.release_value(&r);
                        }
                        return Err(self.heap.alloc_exception(ExceptionObject {
                            class_name: b"Error".to_vec(),
                            message: format!(
                                "Named parameter ${} overwrites previous argument",
                                String::from_utf8_lossy(arg_name)
                            )
                            .into_bytes(),
                            file: program.source_path.clone(),
                            line: line.unwrap_or(0),
                        }));
                    }
                    bound[p_idx] = Some(arg_i);
                } else if variadic_idx.is_some() {
                    variadic_extra.push((Some(arg_name.to_vec()), arg_i));
                } else {
                    for r in new_regs {
                        self.heap.release_value(&r);
                    }
                    return Err(self.heap.alloc_exception(ExceptionObject {
                        class_name: b"Error".to_vec(),
                        message: format!(
                            "Unknown named parameter ${}",
                            String::from_utf8_lossy(arg_name)
                        )
                        .into_bytes(),
                        file: program.source_path.clone(),
                        line: line.unwrap_or(0),
                    }));
                }
            } else if Some(pos_idx) == variadic_idx {
                variadic_extra.push((None, arg_i));
            } else if pos_idx < callee.params.len() {
                bound[pos_idx] = Some(arg_i);
                pos_idx += 1;
            }
        }

        // Materialize parameters with defaults and strict/coercive type checks.
        for (p_idx, param) in callee.params.iter().enumerate() {
            if param.variadic {
                let mut arr = PhpArray::new();
                for (opt_name, arg_i) in &variadic_extra {
                    let arg = &spec.args[*arg_i];
                    let raw = self.read_deref(frames, arg.reg);
                    let val = if let Some(hint) = &param.type_hint {
                        match check_or_coerce_type(&raw, hint, caller_strict, &self.heap) {
                            Ok(v) => {
                                self.heap.retain_value(&v);
                                self.heap.release_value(&raw);
                                v
                            }
                            Err(msg) => {
                                self.heap.release_value(&raw);
                                for (_, ev) in arr.raw_entries().iter().flatten() {
                                    self.heap.release_value(ev);
                                }
                                for r in new_regs {
                                    self.heap.release_value(&r);
                                }
                                return Err(self.heap.alloc_exception(ExceptionObject {
                                    class_name: b"TypeError".to_vec(),
                                    message: format!(
                                        "{}(): Argument #{} (${}) {msg}",
                                        String::from_utf8_lossy(&callee.name),
                                        p_idx + 1,
                                        String::from_utf8_lossy(&param.name)
                                    )
                                    .into_bytes(),
                                    file: program.source_path.clone(),
                                    line: line.unwrap_or(0),
                                }));
                            }
                        }
                    } else {
                        raw
                    };
                    if let Some(name) = opt_name {
                        arr.insert(ArrayKey::Bytes(name.clone()), val);
                    } else {
                        arr.push(val);
                    }
                }
                let arr_id = self.heap.alloc_array(arr);
                new_regs[param.slot.0 as usize] = Value::Array(arr_id);
                continue;
            }

            if let Some(arg_i) = bound[p_idx] {
                let arg = &spec.args[arg_i];
                if param.by_ref {
                    if let Some(src_slot) = arg.ref_slot {
                        let rid = self.ensure_var_ref(frames, src_slot);
                        self.heap.retain_ref(rid);
                        new_regs[param.slot.0 as usize] = Value::Ref(rid);
                        continue;
                    }
                    for r in new_regs {
                        self.heap.release_value(&r);
                    }
                    return Err(self.heap.alloc_exception(ExceptionObject {
                        class_name: b"Error".to_vec(),
                        message: b"Cannot pass non-variable by reference".to_vec(),
                        file: program.source_path.clone(),
                        line: line.unwrap_or(0),
                    }));
                }

                let raw = self.read_deref(frames, arg.reg);
                let val = if let Some(hint) = &param.type_hint {
                    match check_or_coerce_type(&raw, hint, caller_strict, &self.heap) {
                        Ok(v) => {
                            self.heap.retain_value(&v);
                            self.heap.release_value(&raw);
                            v
                        }
                        Err(msg) => {
                            self.heap.release_value(&raw);
                            for r in new_regs {
                                self.heap.release_value(&r);
                            }
                            return Err(self.heap.alloc_exception(ExceptionObject {
                                class_name: b"TypeError".to_vec(),
                                message: format!(
                                    "{}(): Argument #{} (${}) {msg}",
                                    String::from_utf8_lossy(&callee.name),
                                    p_idx + 1,
                                    String::from_utf8_lossy(&param.name)
                                )
                                .into_bytes(),
                                file: program.source_path.clone(),
                                line: line.unwrap_or(0),
                            }));
                        }
                    }
                } else {
                    raw
                };
                new_regs[param.slot.0 as usize] = val;
            } else if let Some(def_c) = param.default_const {
                new_regs[param.slot.0 as usize] = program.constants[def_c.0 as usize].to_value();
            } else {
                for r in new_regs {
                    self.heap.release_value(&r);
                }
                return Err(self.heap.alloc_exception(ExceptionObject {
                    class_name: b"ArgumentCountError".to_vec(),
                    message: format!(
                        "Too few arguments to function {}()",
                        String::from_utf8_lossy(&callee.name)
                    )
                    .into_bytes(),
                    file: program.source_path.clone(),
                    line: line.unwrap_or(0),
                }));
            }
        }

        frames.push(CallFrame {
            func_id: target_fn,
            regs: new_regs,
            pc: 0,
            return_dst: Some(return_dst),
            foreach_stack: Vec::new(),
            finally_stack: Vec::new(),
        });
        Ok(())
    }

    fn throw_exception(
        &mut self,
        frames: &mut Vec<CallFrame>,
        program: &Program,
        exc_id: ExceptionId,
        mut throw_pc: usize,
    ) -> Result<(), Diagnostic> {
        let thrown_class = self.heap.exception(exc_id).class_name.clone();

        while let Some(frame) = frames.last_mut() {
            let chunk = &program.functions[frame.func_id.0 as usize];

            // Search regions from innermost to outermost (compiler emits inner regions first).
            for region in &chunk.exception_regions {
                let pc32 = throw_pc as u32;
                // 1. Inside `try` body: check `catch` handlers first, then `finally`.
                if pc32 >= region.try_start && pc32 < region.try_end {
                    for catch in &region.catches {
                        if exception_matches_catch(&thrown_class, &catch.class_name) {
                            if let Some(slot) = catch.var_slot {
                                let old = std::mem::replace(
                                    &mut frame.regs[slot.0 as usize],
                                    Value::Exception(exc_id),
                                );
                                self.heap.release_value(&old);
                            } else {
                                self.heap.release_exception(exc_id);
                            }
                            frame.pc = catch.target as usize;
                            return Ok(());
                        }
                    }
                    if let Some(ft) = region.finally_target {
                        frame.finally_stack.push(PendingAction::Throw(exc_id));
                        frame.pc = ft as usize;
                        return Ok(());
                    }
                }
                // 2. Inside a `catch` block of a region that also has a `finally`: run `finally`!
                if let Some(ft) = region.finally_target
                    && pc32 >= region.try_end
                    && pc32 < ft
                {
                    frame.finally_stack.push(PendingAction::Throw(exc_id));
                    frame.pc = ft as usize;
                    return Ok(());
                }
            }

            // No handler in this frame: unwind to caller.
            let popped = frames.pop().expect("active frame");
            self.release_frame(popped);
            if let Some(caller) = frames.last() {
                throw_pc = caller.pc.saturating_sub(1);
            }
        }

        // Uncaught exception at top level.
        let exc = self.heap.exception(exc_id).clone();
        self.heap.release_exception(exc_id);
        Err(Diagnostic::runtime_error(
            format!(
                "Uncaught {}: {}",
                String::from_utf8_lossy(&exc.class_name),
                String::from_utf8_lossy(&exc.message)
            ),
            exc.file.or_else(|| program.source_path.clone()),
            Some(exc.line),
        ))
    }

    fn alloc_value_error(
        &mut self,
        err: ValueError,
        program: &Program,
        line: Option<u32>,
    ) -> ExceptionId {
        let msg = match err {
            ValueError::DivisionByZero => b"Division by zero".to_vec(),
            ValueError::ModuloByZero => b"Modulo by zero".to_vec(),
        };
        self.heap.alloc_exception(ExceptionObject {
            class_name: b"DivisionByZeroError".to_vec(),
            message: msg,
            file: program.source_path.clone(),
            line: line.unwrap_or(0),
        })
    }

    fn invoke_builtin(
        &mut self,
        name: &[u8],
        spec: &CallSpec,
        frames: &[CallFrame],
        host: &mut dyn Host,
        program: &Program,
        line: Option<u32>,
    ) -> Result<Value, Diagnostic> {
        if name.eq_ignore_ascii_case(b"var_dump") {
            for arg in &spec.args {
                let val = &frames.last().unwrap().regs[arg.reg.0 as usize];
                let bytes = val.var_dump_bytes(&self.heap);
                host.write_stdout(&bytes).map_err(|err| {
                    Diagnostic::runtime_error(
                        format!("stdout write error: {err}"),
                        program.source_path.clone(),
                        line,
                    )
                })?;
            }
            return Ok(Value::Null);
        }
        if name.eq_ignore_ascii_case(b"print_r") {
            if let Some(first) = spec.args.first() {
                let val = &frames.last().unwrap().regs[first.reg.0 as usize];
                let bytes = val.print_r_bytes(&self.heap);
                let return_str = spec.args.get(1).is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                if return_str {
                    return Ok(Value::Bytes(bytes));
                }
                host.write_stdout(&bytes).map_err(|err| {
                    Diagnostic::runtime_error(
                        format!("stdout write error: {err}"),
                        program.source_path.clone(),
                        line,
                    )
                })?;
            }
            return Ok(Value::Bool(true));
        }
        if name.eq_ignore_ascii_case(b"count") {
            let count = if let Some(first) = spec.args.first() {
                match self
                    .heap
                    .deref_value(&frames.last().unwrap().regs[first.reg.0 as usize])
                {
                    Value::Array(id) => self.heap.array(*id).len() as i64,
                    _ => 1,
                }
            } else {
                0
            };
            return Ok(Value::Int(count));
        }
        if name.eq_ignore_ascii_case(b"strlen") {
            let len = if let Some(first) = spec.args.first() {
                let v = &frames.last().unwrap().regs[first.reg.0 as usize];
                v.to_echo_bytes(&self.heap).len() as i64
            } else {
                0
            };
            return Ok(Value::Int(len));
        }
        Err(Diagnostic::runtime_error(
            format!(
                "Uncaught Error: Call to undefined function {}()",
                String::from_utf8_lossy(name)
            ),
            program.source_path.clone(),
            line,
        ))
    }
}

fn find_enclosing_finally(chunk: &FunctionChunk, instr_pc: usize) -> Option<u32> {
    let pc32 = instr_pc as u32;
    for region in &chunk.exception_regions {
        if let Some(ft) = region.finally_target
            && pc32 >= region.try_start
            && pc32 < ft
        {
            return Some(ft);
        }
    }
    None
}
