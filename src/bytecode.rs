use std::fmt;
use std::path::PathBuf;

use crate::value::Value;

/// Maximum register slots permitted in a single compiled function frame.
pub const MAX_REGISTERS: u32 = 65_536;

/// Register index inside a VM call frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u32);

/// Constant pool index inside a `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConstId(pub u32);

/// Function table index inside a `Program` (`FuncId(0)` is script top-level).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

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

/// Static PHP type hint for parameter or return type enforcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeHint {
    Int,
    Float,
    String,
    Bool,
    Array,
    Null,
    Void,
    Mixed,
    Callable,
    Named(Vec<u8>),
    Nullable(Box<TypeHint>),
}

/// Function/closure parameter specification.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamSpec {
    pub name: Vec<u8>,
    pub slot: Reg,
    pub type_hint: Option<TypeHint>,
    pub by_ref: bool,
    pub variadic: bool,
    pub default_const: Option<ConstId>,
}

/// Closure `use (...)` capture specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSpec {
    pub slot: Reg,
    pub by_ref: bool,
}

/// Catch handler clause inside an `ExceptionRegion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchClause {
    pub class_name: Vec<u8>,
    pub var_slot: Option<Reg>,
    pub target: u32,
}

/// Protected `try { ... } catch { ... } finally { ... }` bytecode region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRegion {
    pub try_start: u32,
    pub try_end: u32,
    pub catches: Vec<CatchClause>,
    pub finally_target: Option<u32>,
}

/// Call-site argument descriptor (positional or named, value or by-ref variable slot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArg {
    pub name: Option<ConstId>,
    pub reg: Reg,
    pub ref_slot: Option<Reg>,
}

/// Call-site metadata table entry inside a `FunctionChunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSpec {
    pub args: Vec<CallArg>,
}

/// Closure capture-binding entry at `MakeClosure` site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureBinding {
    pub src_slot: Reg,
    pub by_ref: bool,
}

/// Register-based bytecode instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    /// Load a constant pool entry into `dst`.
    LoadConst {
        dst: Reg,
        constant: ConstId,
    },
    /// Copy dereferenced value from `src` into `dst` (temporary register overwrite).
    Move {
        dst: Reg,
        src: Reg,
    },
    /// Assign value `src` into local variable `slot` (writes through `Value::Ref` if aliased!).
    AssignVar {
        dst: Reg,
        slot: Reg,
        src: Reg,
    },
    /// Bind local variable `dst_slot` by reference (`=&`) to local variable `src_slot`.
    BindVarRef {
        dst_slot: Reg,
        src_slot: Reg,
    },
    /// Read a local variable slot into `dst` (dereferencing `Ref`, warning if `Undefined`).
    ReadVar {
        dst: Reg,
        slot: Reg,
        name: ConstId,
    },
    /// `unset($slot)`: detach slot binding (without mutating shared `Ref` targets).
    UnsetVar {
        slot: Reg,
    },

    // --- Arrays & Paths ---
    /// Allocate an empty PHP array into `dst`.
    NewArray {
        dst: Reg,
    },
    /// Append `val` to array in `arr` (`$arr[] = $val`).
    ArrayPush {
        arr: Reg,
        val: Reg,
    },
    /// Set `arr[key] = val` (initializing literal array).
    ArrayInitSet {
        arr: Reg,
        key: Reg,
        val: Reg,
    },
    /// Read `dst = arr[key]` (dereferenced value).
    ArrayGet {
        dst: Reg,
        arr: Reg,
        key: Reg,
    },
    /// Assign `arr_slot[key_0][key_1]...[key_{n-1}] = val` (separating CoW chain; `key_count`
    /// contiguous registers starting at `key_start`; `append = true` pushes onto innermost).
    ArrayPathAssign {
        dst: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        append: bool,
        val: Reg,
    },
    /// Increment/decrement `arr_slot[key_0]...[key_{n-1}]` (`++` / `--`).
    ArrayPathUpdate {
        dst: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        inc: bool,
        pre: bool,
    },
    /// Bind `dst_slot =& base_slot[key_0]...[key_{n-1}]` (materializing a shared `RefId` in the
    /// array slot while separating CoW chain).
    BindArrayElemRef {
        dst_slot: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
    },
    /// Unset `base_slot[key_0]...[key_{n-1}]`.
    ArrayPathUnset {
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
    },

    // --- Foreach ---
    /// Begin `foreach` over `src` (if `by_ref`, separates `src` slot in place; else retains CoW copy).
    ForeachBegin {
        src: Reg,
        by_ref: bool,
    },
    /// Advance active `foreach`: if exhausted, pop iterator and jump to `end_target`;
    /// otherwise assign key (if `key_slot`) and value/ref to `val_slot`.
    ForeachNext {
        key_slot: Option<Reg>,
        val_slot: Reg,
        by_ref: bool,
        end_target: u32,
    },
    /// Pop active `foreach` iterator (used on `break` / `return` / unwind).
    ForeachEnd,

    // --- Arithmetic, Comparison, Logic ---
    Add {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Sub {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Mul {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Div {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Mod {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Concat {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Plus {
        dst: Reg,
        src: Reg,
    },
    Neg {
        dst: Reg,
        src: Reg,
    },
    Not {
        dst: Reg,
        src: Reg,
    },
    ToBool {
        dst: Reg,
        src: Reg,
    },
    Eq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Neq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Identical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    NotIdentical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Lt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Lte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Gt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Gte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    IncVar {
        dst: Reg,
        slot: Reg,
        pre: bool,
    },
    DecVar {
        dst: Reg,
        slot: Reg,
        pre: bool,
    },

    // --- Control Flow ---
    Jump {
        target: u32,
    },
    JumpIfFalse {
        cond: Reg,
        target: u32,
    },
    JumpIfTrue {
        cond: Reg,
        target: u32,
    },

    // --- Functions, Closures, Exceptions ---
    /// Construct closure instance for `func_id` using capture spec index `capture_spec`.
    MakeClosure {
        dst: Reg,
        func_id: FuncId,
        capture_spec: u32,
    },
    /// Call named function (user function or builtin) using call spec index `call_spec`.
    CallNamed {
        dst: Reg,
        name: ConstId,
        call_spec: u32,
    },
    /// Call dynamic callable value in `callee` (e.g., closure `$f(...)`) using `call_spec`.
    CallValue {
        dst: Reg,
        callee: Reg,
        call_spec: u32,
    },
    /// Construct a built-in exception/error object `new ClassName($msg)`.
    NewException {
        dst: Reg,
        class_name: ConstId,
        msg: Option<Reg>,
    },
    /// Throw exception object in `src`.
    Throw {
        src: Reg,
    },
    /// Finish a `finally` block, resuming any deferred return/throw/jump.
    EndFinally,
    /// Return value in `src` (or `Null` if `None`) from current function frame.
    Return {
        src: Option<Reg>,
    },

    // --- Output, Diagnostics & Termination ---
    Echo {
        src: Reg,
    },
    Exit {
        status: Option<Reg>,
    },
    PushSuppress,
    PopSuppress,
    Halt,
}

/// Compiled unit for a single function, closure, or top-level script.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionChunk {
    pub name: Vec<u8>,
    pub params: Vec<ParamSpec>,
    pub captures: Vec<CaptureSpec>,
    pub return_type: Option<TypeHint>,
    pub strict_types: bool,
    pub instructions: Vec<Instruction>,
    pub line_map: Vec<u32>,
    pub register_count: u32,
    pub call_specs: Vec<CallSpec>,
    pub capture_bindings: Vec<Vec<CaptureBinding>>,
    pub exception_regions: Vec<ExceptionRegion>,
}

/// Immutable, verified bytecode program.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub source_path: Option<PathBuf>,
    pub constants: Vec<Constant>,
    /// `functions[0]` is always the top-level script body.
    pub functions: Vec<FunctionChunk>,
}

/// Bytecode verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    EmptyProgram,
    TooManyRegisters {
        func: u32,
        count: u32,
        max: u32,
    },
    LineMapLengthMismatch {
        func: u32,
        instructions: usize,
        lines: usize,
    },
    RegisterOutOfBounds {
        func: u32,
        pc: usize,
        reg: u32,
        register_count: u32,
    },
    ConstantOutOfBounds {
        func: u32,
        pc: usize,
        constant: u32,
        pool_len: usize,
    },
    JumpTargetOutOfBounds {
        func: u32,
        pc: usize,
        target: u32,
        len: usize,
    },
    FuncIdOutOfBounds {
        func: u32,
        pc: usize,
        target_func: u32,
        func_count: usize,
    },
    CallSpecOutOfBounds {
        func: u32,
        pc: usize,
        spec: u32,
        len: usize,
    },
    CaptureSpecOutOfBounds {
        func: u32,
        pc: usize,
        spec: u32,
        len: usize,
    },
    InvalidExceptionRegion {
        func: u32,
        region: usize,
    },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProgram => write!(f, "program contains no functions/instructions"),
            Self::TooManyRegisters { func, count, max } => {
                write!(f, "fn#{func}: register count {count} exceeds limit {max}")
            }
            Self::LineMapLengthMismatch {
                func,
                instructions,
                lines,
            } => {
                write!(
                    f,
                    "fn#{func}: line map length {lines} does not match instruction count {instructions}"
                )
            }
            Self::RegisterOutOfBounds {
                func,
                pc,
                reg,
                register_count,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: register r{reg} out of bounds (register_count={register_count})"
                )
            }
            Self::ConstantOutOfBounds {
                func,
                pc,
                constant,
                pool_len,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: constant c{constant} out of bounds (pool_len={pool_len})"
                )
            }
            Self::JumpTargetOutOfBounds {
                func,
                pc,
                target,
                len,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: jump target {target} out of bounds (instructions={len})"
                )
            }
            Self::FuncIdOutOfBounds {
                func,
                pc,
                target_func,
                func_count,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: func_id {target_func} out of bounds (functions={func_count})"
                )
            }
            Self::CallSpecOutOfBounds {
                func,
                pc,
                spec,
                len,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: call_spec {spec} out of bounds (len={len})"
                )
            }
            Self::CaptureSpecOutOfBounds {
                func,
                pc,
                spec,
                len,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: capture_spec {spec} out of bounds (len={len})"
                )
            }
            Self::InvalidExceptionRegion { func, region } => {
                write!(f, "fn#{func}: invalid exception region #{region}")
            }
        }
    }
}

/// Verify structural invariants of every compiled function chunk before VM execution.
pub fn verify_program(program: &Program) -> Result<(), VerifyError> {
    if program.functions.is_empty() {
        return Err(VerifyError::EmptyProgram);
    }

    for (func_idx, chunk) in program.functions.iter().enumerate() {
        let f = func_idx as u32;
        if chunk.register_count > MAX_REGISTERS {
            return Err(VerifyError::TooManyRegisters {
                func: f,
                count: chunk.register_count,
                max: MAX_REGISTERS,
            });
        }
        if chunk.instructions.is_empty() {
            return Err(VerifyError::EmptyProgram);
        }
        if chunk.line_map.len() != chunk.instructions.len() {
            return Err(VerifyError::LineMapLengthMismatch {
                func: f,
                instructions: chunk.instructions.len(),
                lines: chunk.line_map.len(),
            });
        }

        let check_reg = |pc: usize, reg: Reg| -> Result<(), VerifyError> {
            if reg.0 >= chunk.register_count {
                Err(VerifyError::RegisterOutOfBounds {
                    func: f,
                    pc,
                    reg: reg.0,
                    register_count: chunk.register_count,
                })
            } else {
                Ok(())
            }
        };

        let check_const = |pc: usize, constant: ConstId| -> Result<(), VerifyError> {
            if (constant.0 as usize) >= program.constants.len() {
                Err(VerifyError::ConstantOutOfBounds {
                    func: f,
                    pc,
                    constant: constant.0,
                    pool_len: program.constants.len(),
                })
            } else {
                Ok(())
            }
        };

        let check_jump = |pc: usize, target: u32| -> Result<(), VerifyError> {
            if (target as usize) >= chunk.instructions.len() {
                Err(VerifyError::JumpTargetOutOfBounds {
                    func: f,
                    pc,
                    target,
                    len: chunk.instructions.len(),
                })
            } else {
                Ok(())
            }
        };

        for p in &chunk.params {
            check_reg(0, p.slot)?;
            if let Some(c) = p.default_const {
                check_const(0, c)?;
            }
        }
        for cap in &chunk.captures {
            check_reg(0, cap.slot)?;
        }
        for (ri, region) in chunk.exception_regions.iter().enumerate() {
            if region.try_start > region.try_end
                || (region.try_end as usize) > chunk.instructions.len()
            {
                return Err(VerifyError::InvalidExceptionRegion {
                    func: f,
                    region: ri,
                });
            }
            for c in &region.catches {
                if (c.target as usize) >= chunk.instructions.len() {
                    return Err(VerifyError::InvalidExceptionRegion {
                        func: f,
                        region: ri,
                    });
                }
                if let Some(slot) = c.var_slot {
                    check_reg(0, slot)?;
                }
            }
            if let Some(ft) = region.finally_target
                && (ft as usize) >= chunk.instructions.len()
            {
                return Err(VerifyError::InvalidExceptionRegion {
                    func: f,
                    region: ri,
                });
            }
        }

        for (pc, &instr) in chunk.instructions.iter().enumerate() {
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
                Instruction::AssignVar { dst, slot, src } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, slot)?;
                    check_reg(pc, src)?;
                }
                Instruction::BindVarRef { dst_slot, src_slot } => {
                    check_reg(pc, dst_slot)?;
                    check_reg(pc, src_slot)?;
                }
                Instruction::UnsetVar { slot } | Instruction::NewArray { dst: slot } => {
                    check_reg(pc, slot)?;
                }
                Instruction::ArrayPush { arr, val } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, val)?;
                }
                Instruction::ArrayInitSet { arr, key, val }
                | Instruction::ArrayGet {
                    dst: arr,
                    arr: key,
                    key: val,
                } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, key)?;
                    check_reg(pc, val)?;
                }
                Instruction::ArrayPathAssign {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    val,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, base_slot)?;
                    check_reg(pc, val)?;
                    for k in 0..key_count {
                        check_reg(pc, Reg(key_start.0.saturating_add(k)))?;
                    }
                }
                Instruction::ArrayPathUpdate {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, base_slot)?;
                    for k in 0..key_count {
                        check_reg(pc, Reg(key_start.0.saturating_add(k)))?;
                    }
                }
                Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    check_reg(pc, dst_slot)?;
                    check_reg(pc, base_slot)?;
                    for k in 0..key_count {
                        check_reg(pc, Reg(key_start.0.saturating_add(k)))?;
                    }
                }
                Instruction::ArrayPathUnset {
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    check_reg(pc, base_slot)?;
                    for k in 0..key_count {
                        check_reg(pc, Reg(key_start.0.saturating_add(k)))?;
                    }
                }
                Instruction::ForeachBegin { src, .. } => {
                    check_reg(pc, src)?;
                }
                Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    end_target,
                    ..
                } => {
                    if let Some(k) = key_slot {
                        check_reg(pc, k)?;
                    }
                    check_reg(pc, val_slot)?;
                    check_jump(pc, end_target)?;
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
                Instruction::Jump { target } => check_jump(pc, target)?,
                Instruction::JumpIfFalse { cond, target }
                | Instruction::JumpIfTrue { cond, target } => {
                    check_reg(pc, cond)?;
                    check_jump(pc, target)?;
                }
                Instruction::MakeClosure {
                    dst,
                    func_id,
                    capture_spec,
                } => {
                    check_reg(pc, dst)?;
                    if (func_id.0 as usize) >= program.functions.len() {
                        return Err(VerifyError::FuncIdOutOfBounds {
                            func: f,
                            pc,
                            target_func: func_id.0,
                            func_count: program.functions.len(),
                        });
                    }
                    let Some(bindings) = chunk.capture_bindings.get(capture_spec as usize) else {
                        return Err(VerifyError::CaptureSpecOutOfBounds {
                            func: f,
                            pc,
                            spec: capture_spec,
                            len: chunk.capture_bindings.len(),
                        });
                    };
                    for b in bindings {
                        check_reg(pc, b.src_slot)?;
                    }
                }
                Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_const(pc, name)?;
                    let Some(spec) = chunk.call_specs.get(call_spec as usize) else {
                        return Err(VerifyError::CallSpecOutOfBounds {
                            func: f,
                            pc,
                            spec: call_spec,
                            len: chunk.call_specs.len(),
                        });
                    };
                    for arg in &spec.args {
                        check_reg(pc, arg.reg)?;
                        if let Some(rs) = arg.ref_slot {
                            check_reg(pc, rs)?;
                        }
                        if let Some(n) = arg.name {
                            check_const(pc, n)?;
                        }
                    }
                }
                Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, callee)?;
                    let Some(spec) = chunk.call_specs.get(call_spec as usize) else {
                        return Err(VerifyError::CallSpecOutOfBounds {
                            func: f,
                            pc,
                            spec: call_spec,
                            len: chunk.call_specs.len(),
                        });
                    };
                    for arg in &spec.args {
                        check_reg(pc, arg.reg)?;
                        if let Some(rs) = arg.ref_slot {
                            check_reg(pc, rs)?;
                        }
                        if let Some(n) = arg.name {
                            check_const(pc, n)?;
                        }
                    }
                }
                Instruction::NewException {
                    dst,
                    class_name,
                    msg,
                } => {
                    check_reg(pc, dst)?;
                    check_const(pc, class_name)?;
                    if let Some(m) = msg {
                        check_reg(pc, m)?;
                    }
                }
                Instruction::Throw { src } | Instruction::Echo { src } => {
                    check_reg(pc, src)?;
                }
                Instruction::Return { src } => {
                    if let Some(r) = src {
                        check_reg(pc, r)?;
                    }
                }
                Instruction::Exit { status } => {
                    if let Some(r) = status {
                        check_reg(pc, r)?;
                    }
                }
                Instruction::ForeachEnd
                | Instruction::EndFinally
                | Instruction::PushSuppress
                | Instruction::PopSuppress
                | Instruction::Halt => {}
            }
        }
    }

    Ok(())
}
