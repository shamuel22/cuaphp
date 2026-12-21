use crate::bytecode::{Instruction, Program, verify_program};
use crate::host::{Diagnostic, Host};
use crate::value::Value;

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

        while pc < program.instructions.len() {
            if steps >= self.budget.max_steps {
                return Err(Diagnostic::limit_exceeded(format!(
                    "execution step limit ({}) exceeded",
                    self.budget.max_steps
                )));
            }
            steps += 1;

            let instr = program.instructions[pc];
            pc += 1;

            match instr {
                Instruction::LoadConst { dst, constant } => {
                    regs[dst.0 as usize] = program.constants[constant.0 as usize].to_value();
                }
                Instruction::Move { dst, src } => {
                    regs[dst.0 as usize] = regs[src.0 as usize].clone();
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
                Instruction::Concat { dst, lhs, rhs } => {
                    regs[dst.0 as usize] = regs[lhs.0 as usize].php_concat(&regs[rhs.0 as usize]);
                }
                Instruction::Neg { dst, src } => {
                    regs[dst.0 as usize] = regs[src.0 as usize].php_neg();
                }
                Instruction::Echo { src } => {
                    let bytes = regs[src.0 as usize].to_echo_bytes();
                    if !bytes.is_empty() {
                        host.write_stdout(&bytes).map_err(|err| {
                            Diagnostic::runtime_error(
                                format!("stdout write error: {err}"),
                                program.source_path.clone(),
                                program.line_map.get(pc.saturating_sub(1)).copied(),
                            )
                        })?;
                    }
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
