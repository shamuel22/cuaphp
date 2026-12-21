use std::fmt;
use std::path::PathBuf;

use crate::value::Value;

/// Maximum register slots permitted in a single compiled program frame.
pub const MAX_REGISTERS: u32 = 65_536;

/// Register index inside a VM call frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u32);

/// Constant pool index inside a `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConstId(pub u32);

/// Immutable constant stored in the program's constant pool.
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

impl Constant {
    pub fn to_value(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(i) => Value::Int(*i),
            Self::Float(f) => Value::Float(*f),
            Self::Bytes(b) => Value::Bytes(b.clone()),
        }
    }
}

/// Register-based bytecode instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    /// Load a constant pool entry into `dst`.
    LoadConst {
        dst: Reg,
        constant: ConstId,
    },
    /// Copy register `src` into `dst` (without undefined-variable check).
    Move {
        dst: Reg,
        src: Reg,
    },
    /// Read a local variable slot into `dst`, emitting an undefined-variable warning if `Undefined`.
    ReadVar {
        dst: Reg,
        slot: Reg,
        name: ConstId,
    },
    /// `dst = lhs + rhs` (PHP addition).
    Add {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs - rhs` (PHP subtraction).
    Sub {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs * rhs` (PHP multiplication).
    Mul {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs / rhs` (PHP division).
    Div {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs % rhs` (PHP modulo).
    Mod {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs . rhs` (PHP string concatenation).
    Concat {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = +src` (PHP unary plus).
    Plus {
        dst: Reg,
        src: Reg,
    },
    /// `dst = -src` (PHP unary negation).
    Neg {
        dst: Reg,
        src: Reg,
    },
    /// `dst = !src` (PHP logical NOT).
    Not {
        dst: Reg,
        src: Reg,
    },
    /// `dst = (bool) src`.
    ToBool {
        dst: Reg,
        src: Reg,
    },
    /// `dst = lhs == rhs` (PHP 8.5 loose equality).
    Eq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs != rhs`.
    Neq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs === rhs` (strict equality).
    Identical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs !== rhs`.
    NotIdentical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs < rhs`.
    Lt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs <= rhs`.
    Lte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs > rhs`.
    Gt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `dst = lhs >= rhs`.
    Gte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    /// `slot = slot + 1` (PHP `++`), writing pre- or post-value to `dst`.
    IncVar {
        dst: Reg,
        slot: Reg,
        pre: bool,
    },
    /// `slot = slot - 1` (PHP `--`), writing pre- or post-value to `dst`.
    DecVar {
        dst: Reg,
        slot: Reg,
        pre: bool,
    },
    /// Unconditional jump to absolute instruction index `target`.
    Jump {
        target: u32,
    },
    /// Jump to `target` if `!cond.to_bool()`.
    JumpIfFalse {
        cond: Reg,
        target: u32,
    },
    /// Jump to `target` if `cond.to_bool()`.
    JumpIfTrue {
        cond: Reg,
        target: u32,
    },
    /// Invoke a builtin function with contiguous argument registers `arg_start..arg_start+arg_count`.
    CallBuiltin {
        dst: Reg,
        name: ConstId,
        arg_start: Reg,
        arg_count: u32,
    },
    /// Emit `src` to host stdout as raw PHP echo bytes.
    Echo {
        src: Reg,
    },
    /// Terminate execution via `exit` / `die` with optional status register.
    Exit {
        status: Option<Reg>,
    },
    /// Push / pop `@` error-suppression nesting level.
    PushSuppress,
    PopSuppress,
    /// Terminate execution normally with exit code 0.
    Halt,
}

/// Immutable, verified bytecode program.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub source_path: Option<PathBuf>,
    pub constants: Vec<Constant>,
    pub instructions: Vec<Instruction>,
    pub line_map: Vec<u32>,
    pub register_count: u32,
}

/// Bytecode verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    TooManyRegisters {
        count: u32,
        max: u32,
    },
    LineMapLengthMismatch {
        instructions: usize,
        lines: usize,
    },
    RegisterOutOfBounds {
        pc: usize,
        reg: u32,
        register_count: u32,
    },
    ConstantOutOfBounds {
        pc: usize,
        constant: u32,
        pool_len: usize,
    },
    JumpTargetOutOfBounds {
        pc: usize,
        target: u32,
        len: usize,
    },
    EmptyProgram,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyRegisters { count, max } => {
                write!(f, "register count {count} exceeds limit {max}")
            }
            Self::LineMapLengthMismatch {
                instructions,
                lines,
            } => {
                write!(
                    f,
                    "line map length {lines} does not match instruction count {instructions}"
                )
            }
            Self::RegisterOutOfBounds {
                pc,
                reg,
                register_count,
            } => {
                write!(
                    f,
                    "pc {pc}: register r{reg} out of bounds (register_count={register_count})"
                )
            }
            Self::ConstantOutOfBounds {
                pc,
                constant,
                pool_len,
            } => {
                write!(
                    f,
                    "pc {pc}: constant c{constant} out of bounds (pool_len={pool_len})"
                )
            }
            Self::JumpTargetOutOfBounds { pc, target, len } => {
                write!(
                    f,
                    "pc {pc}: jump target {target} out of bounds (instructions={len})"
                )
            }
            Self::EmptyProgram => write!(f, "program contains no instructions"),
        }
    }
}

/// Verify structural invariants of a compiled bytecode `Program` before VM execution.
pub fn verify_program(program: &Program) -> Result<(), VerifyError> {
    if program.register_count > MAX_REGISTERS {
        return Err(VerifyError::TooManyRegisters {
            count: program.register_count,
            max: MAX_REGISTERS,
        });
    }
    if program.instructions.is_empty() {
        return Err(VerifyError::EmptyProgram);
    }
    if program.line_map.len() != program.instructions.len() {
        return Err(VerifyError::LineMapLengthMismatch {
            instructions: program.instructions.len(),
            lines: program.line_map.len(),
        });
    }

    let check_reg = |pc: usize, reg: Reg| -> Result<(), VerifyError> {
        if reg.0 >= program.register_count {
            Err(VerifyError::RegisterOutOfBounds {
                pc,
                reg: reg.0,
                register_count: program.register_count,
            })
        } else {
            Ok(())
        }
    };

    let check_const = |pc: usize, constant: ConstId| -> Result<(), VerifyError> {
        if (constant.0 as usize) >= program.constants.len() {
            Err(VerifyError::ConstantOutOfBounds {
                pc,
                constant: constant.0,
                pool_len: program.constants.len(),
            })
        } else {
            Ok(())
        }
    };

    let check_jump = |pc: usize, target: u32| -> Result<(), VerifyError> {
        if (target as usize) >= program.instructions.len() {
            Err(VerifyError::JumpTargetOutOfBounds {
                pc,
                target,
                len: program.instructions.len(),
            })
        } else {
            Ok(())
        }
    };

    for (pc, &instr) in program.instructions.iter().enumerate() {
        match instr {
            Instruction::LoadConst { dst, constant } => {
                check_reg(pc, dst)?;
                check_const(pc, constant)?;
            }
            Instruction::ReadVar { dst, slot, name } => {
                check_reg(pc, dst)?;
                check_reg(pc, slot)?;
                check_const(pc, name)?;
            }
            Instruction::Move { dst, src }
            | Instruction::Plus { dst, src }
            | Instruction::Neg { dst, src }
            | Instruction::Not { dst, src }
            | Instruction::ToBool { dst, src } => {
                check_reg(pc, dst)?;
                check_reg(pc, src)?;
            }
            Instruction::IncVar { dst, slot, .. } | Instruction::DecVar { dst, slot, .. } => {
                check_reg(pc, dst)?;
                check_reg(pc, slot)?;
            }
            Instruction::Add { dst, lhs, rhs }
            | Instruction::Sub { dst, lhs, rhs }
            | Instruction::Mul { dst, lhs, rhs }
            | Instruction::Div { dst, lhs, rhs }
            | Instruction::Mod { dst, lhs, rhs }
            | Instruction::Concat { dst, lhs, rhs }
            | Instruction::Eq { dst, lhs, rhs }
            | Instruction::Neq { dst, lhs, rhs }
            | Instruction::Identical { dst, lhs, rhs }
            | Instruction::NotIdentical { dst, lhs, rhs }
            | Instruction::Lt { dst, lhs, rhs }
            | Instruction::Lte { dst, lhs, rhs }
            | Instruction::Gt { dst, lhs, rhs }
            | Instruction::Gte { dst, lhs, rhs } => {
                check_reg(pc, dst)?;
                check_reg(pc, lhs)?;
                check_reg(pc, rhs)?;
            }
            Instruction::Jump { target } => {
                check_jump(pc, target)?;
            }
            Instruction::JumpIfFalse { cond, target }
            | Instruction::JumpIfTrue { cond, target } => {
                check_reg(pc, cond)?;
                check_jump(pc, target)?;
            }
            Instruction::CallBuiltin {
                dst,
                name,
                arg_start,
                arg_count,
            } => {
                check_reg(pc, dst)?;
                check_const(pc, name)?;
                if arg_count > 0 {
                    let end = arg_start.0.checked_add(arg_count - 1).ok_or(
                        VerifyError::RegisterOutOfBounds {
                            pc,
                            reg: u32::MAX,
                            register_count: program.register_count,
                        },
                    )?;
                    check_reg(pc, arg_start)?;
                    check_reg(pc, Reg(end))?;
                }
            }
            Instruction::Echo { src } => {
                check_reg(pc, src)?;
            }
            Instruction::Exit { status } => {
                if let Some(reg) = status {
                    check_reg(pc, reg)?;
                }
            }
            Instruction::PushSuppress | Instruction::PopSuppress | Instruction::Halt => {}
        }
    }

    Ok(())
}
