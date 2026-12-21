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
    LoadConst { dst: Reg, constant: ConstId },
    /// Copy register `src` into `dst`.
    Move { dst: Reg, src: Reg },
    /// `dst = lhs + rhs` (PHP addition).
    Add { dst: Reg, lhs: Reg, rhs: Reg },
    /// `dst = lhs - rhs` (PHP subtraction).
    Sub { dst: Reg, lhs: Reg, rhs: Reg },
    /// `dst = lhs * rhs` (PHP multiplication).
    Mul { dst: Reg, lhs: Reg, rhs: Reg },
    /// `dst = lhs . rhs` (PHP string concatenation).
    Concat { dst: Reg, lhs: Reg, rhs: Reg },
    /// `dst = -src` (PHP unary negation).
    Neg { dst: Reg, src: Reg },
    /// Emit `src` to host stdout as raw PHP echo bytes.
    Echo { src: Reg },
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

    for (pc, &instr) in program.instructions.iter().enumerate() {
        match instr {
            Instruction::LoadConst { dst, constant } => {
                check_reg(pc, dst)?;
                if (constant.0 as usize) >= program.constants.len() {
                    return Err(VerifyError::ConstantOutOfBounds {
                        pc,
                        constant: constant.0,
                        pool_len: program.constants.len(),
                    });
                }
            }
            Instruction::Move { dst, src } | Instruction::Neg { dst, src } => {
                check_reg(pc, dst)?;
                check_reg(pc, src)?;
            }
            Instruction::Add { dst, lhs, rhs }
            | Instruction::Sub { dst, lhs, rhs }
            | Instruction::Mul { dst, lhs, rhs }
            | Instruction::Concat { dst, lhs, rhs } => {
                check_reg(pc, dst)?;
                check_reg(pc, lhs)?;
                check_reg(pc, rhs)?;
            }
            Instruction::Echo { src } => {
                check_reg(pc, src)?;
            }
            Instruction::Halt => {}
        }
    }

    Ok(())
}
