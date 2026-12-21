use std::cmp::Ordering;

use crate::bytecode::{Constant, Instruction, Program, verify_program};
use crate::host::{Diagnostic, Host};
use crate::value::{Value, ValueError};

/// Independent execution resource budget for a single VM run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudget {
    pub max_steps: u64,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            max_steps: 10_000_000,
        }
    }
}

/// Observable outcome of executing a verified bytecode `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub steps_executed: u64,
}

/// Register-based virtual machine. Operates purely on verified in-memory programs and an injected `Host`.
pub struct Vm {
    budget: ExecutionBudget,
}

impl Vm {
    pub fn new(budget: ExecutionBudget) -> Self {
        Self { budget }
    }

    pub fn execute(
        &mut self,
        program: &Program,
        host: &mut dyn Host,
    ) -> Result<ExecOutcome, Diagnostic> {
        verify_program(program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;

        let mut regs = vec![Value::Undefined; program.register_count as usize];
        let mut pc: usize = 0;
        let mut steps: u64 = 0;
        let mut suppress_depth: u32 = 0;

        while pc < program.instructions.len() {
            if steps >= self.budget.max_steps {
                return Err(Diagnostic::limit_exceeded(format!(
                    "execution step limit ({}) exceeded",
                    self.budget.max_steps
                )));
            }
            steps += 1;

            let instr_pc = pc;
            let instr = program.instructions[pc];
            pc += 1;
            let line = program.line_map.get(instr_pc).copied();

            match instr {
                Instruction::LoadConst { dst, constant } => {
                    regs[dst.0 as usize] = program.constants[constant.0 as usize].to_value();
                }
                Instruction::Move { dst, src } => {
                    regs[dst.0 as usize] = regs[src.0 as usize].clone();
                }
                Instruction::ReadVar { dst, slot, name } => {
                    if matches!(regs[slot.0 as usize], Value::Undefined) {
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
                        regs[dst.0 as usize] = Value::Null;
                    } else {
                        regs[dst.0 as usize] = regs[slot.0 as usize].clone();
                    }
                }
                Instruction::Add { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize].php_add(&regs[rhs.0 as usize]);
                }
                Instruction::Sub { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize].php_sub(&regs[rhs.0 as usize]);
                }
                Instruction::Mul { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize].php_mul(&regs[rhs.0 as usize]);
                }
                Instruction::Div { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize]
                        .php_div(&regs[rhs.0 as usize])
                        .map_err(|err| map_value_error(err, program, line))?;
                }
                Instruction::Mod { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize]
                        .php_mod(&regs[rhs.0 as usize])
                        .map_err(|err| map_value_error(err, program, line))?;
                }
                Instruction::Concat { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize].php_concat(&regs[rhs.0 as usize]);
                }
                Instruction::Plus { dst, src } => {
                    regs[dst.0 as usize] = regs[src.0 as usize].php_plus();
                }
                Instruction::Neg { dst, src } => {
                    regs[dst.0 as usize] = regs[src.0 as usize].php_neg();
                }
                Instruction::Not { dst, src } => {
                    regs[dst.0 as usize] = Value::Bool(!regs[src.0 as usize].to_bool());
                }
                Instruction::ToBool { dst, src } => {
                    regs[dst.0 as usize] = Value::Bool(regs[src.0 as usize].to_bool());
                }
                Instruction::Eq { dst, lhs, rhs } => {
                    regs[dst.0 as usize] =
                        Value::Bool(regs[lhs.0 as usize].php_eq(&regs[rhs.0 as usize]));
                }
                Instruction::Neq { dst, lhs, rhs } => {
                    regs[dst.0 as usize] =
                        Value::Bool(!regs[lhs.0 as usize].php_eq(&regs[rhs.0 as usize]));
                }
                Instruction::Identical { dst, lhs, rhs } => {
                    regs[dst.0 as usize] =
                        Value::Bool(regs[lhs.0 as usize].php_identical(&regs[rhs.0 as usize]));
                }
                Instruction::NotIdentical { dst, lhs, rhs } => {
                    regs[dst.0 as usize] =
                        Value::Bool(!regs[lhs.0 as usize].php_identical(&regs[rhs.0 as usize]));
                }
                Instruction::Lt { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = Value::Bool(
                        regs[lhs.0 as usize].php_cmp(&regs[rhs.0 as usize]) == Some(Ordering::Less),
                    );
                }
                Instruction::Lte { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = Value::Bool(matches!(
                        regs[lhs.0 as usize].php_cmp(&regs[rhs.0 as usize]),
                        Some(Ordering::Less | Ordering::Equal)
                    ));
                }
                Instruction::Gt { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = Value::Bool(
                        regs[lhs.0 as usize].php_cmp(&regs[rhs.0 as usize])
                            == Some(Ordering::Greater),
                    );
                }
                Instruction::Gte { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = Value::Bool(matches!(
                        regs[lhs.0 as usize].php_cmp(&regs[rhs.0 as usize]),
                        Some(Ordering::Greater | Ordering::Equal)
                    ));
                }
                Instruction::IncVar { dst, slot, pre } => {
                    let old = match &regs[slot.0 as usize] {
                        Value::Undefined => Value::Null,
                        v => v.clone(),
                    };
                    let next = old.php_inc();
                    regs[slot.0 as usize] = next.clone();
                    regs[dst.0 as usize] = if pre { next } else { old };
                }
                Instruction::DecVar { dst, slot, pre } => {
                    let old = match &regs[slot.0 as usize] {
                        Value::Undefined => Value::Null,
                        v => v.clone(),
                    };
                    let next = old.php_dec();
                    regs[slot.0 as usize] = next.clone();
                    regs[dst.0 as usize] = if pre { next } else { old };
                }
                Instruction::Jump { target } => {
                    pc = target as usize;
                }
                Instruction::JumpIfFalse { cond, target } => {
                    if !regs[cond.0 as usize].to_bool() {
                        pc = target as usize;
                    }
                }
                Instruction::JumpIfTrue { cond, target } => {
                    if regs[cond.0 as usize].to_bool() {
                        pc = target as usize;
                    }
                }
                Instruction::CallBuiltin {
                    dst,
                    name,
                    arg_start,
                    arg_count,
                } => {
                    let fn_name = match &program.constants[name.0 as usize] {
                        Constant::Bytes(b) => b.as_slice(),
                        _ => b"",
                    };
                    let start = arg_start.0 as usize;
                    let end = start + (arg_count as usize);
                    let args = &regs[start..end];
                    regs[dst.0 as usize] = invoke_builtin(fn_name, args, host, program, line)?;
                }
                Instruction::Echo { src } => {
                    let bytes = regs[src.0 as usize].to_echo_bytes();
                    if !bytes.is_empty() {
                        host.write_stdout(&bytes).map_err(|err| {
                            Diagnostic::runtime_error(
                                format!("stdout write error: {err}"),
                                program.source_path.clone(),
                                line,
                            )
                        })?;
                    }
                }
                Instruction::Exit { status } => {
                    let code = match status {
                        None => 0,
                        Some(reg) => match &regs[reg.0 as usize] {
                            Value::Int(n) => (*n & 0xff) as i32,
                            Value::Undefined | Value::Null => 0,
                            other => {
                                let bytes = other.to_echo_bytes();
                                if !bytes.is_empty() {
                                    let _ = host.write_stdout(&bytes);
                                }
                                0
                            }
                        },
                    };
                    return Ok(ExecOutcome {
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
                    return Ok(ExecOutcome {
                        exit_code: 0,
                        steps_executed: steps,
                    });
                }
            }
        }

        Ok(ExecOutcome {
            exit_code: 0,
            steps_executed: steps,
        })
    }
}

fn invoke_builtin(
    name: &[u8],
    args: &[Value],
    host: &mut dyn Host,
    program: &Program,
    line: Option<u32>,
) -> Result<Value, Diagnostic> {
    if name.eq_ignore_ascii_case(b"var_dump") {
        for val in args {
            let bytes = val.var_dump_bytes();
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
    Err(Diagnostic::runtime_error(
        format!(
            "Uncaught Error: Call to undefined function {}()",
            String::from_utf8_lossy(name)
        ),
        program.source_path.clone(),
        line,
    ))
}

fn map_value_error(err: ValueError, program: &Program, line: Option<u32>) -> Diagnostic {
    let msg = match err {
        ValueError::DivisionByZero => "Uncaught DivisionByZeroError: Division by zero",
        ValueError::ModuloByZero => "Uncaught DivisionByZeroError: Modulo by zero",
    };
    Diagnostic::runtime_error(msg, program.source_path.clone(), line)
}
