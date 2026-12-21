use std::collections::HashMap;

use crate::bytecode::{ConstId, Constant, Instruction, Program, Reg, verify_program};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{self, BinaryOp, Expr, ExprKind, LogicalOp, Stmt, StmtKind, UnaryOp};

/// Lower an AST into an immutable, verified register-bytecode `Program`.
pub fn compile(source: &SourceFile, ast: &ast::Program) -> Result<Program, Diagnostic> {
    let mut compiler = Compiler {
        source,
        constants: Vec::new(),
        instructions: Vec::new(),
        line_map: Vec::new(),
        vars: HashMap::new(),
        loops: Vec::new(),
        next_reg: 0,
    };
    compiler.compile_program(ast)?;
    compiler.finish()
}

struct LoopContext {
    break_patches: Vec<usize>,
    continue_patches: Vec<usize>,
}

struct Compiler<'a> {
    source: &'a SourceFile,
    constants: Vec<Constant>,
    instructions: Vec<Instruction>,
    line_map: Vec<u32>,
    vars: HashMap<Vec<u8>, Reg>,
    loops: Vec<LoopContext>,
    next_reg: u32,
}

impl<'a> Compiler<'a> {
    fn compile_program(&mut self, program: &ast::Program) -> Result<(), Diagnostic> {
        for stmt in &program.statements {
            self.compile_stmt(stmt)?;
        }
        let end_line = self.source.line_col(self.source.bytes().len()).line;
        self.emit(Instruction::Halt, end_line);
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        let line = self.line(stmt.span);
        match &stmt.kind {
            StmtKind::Nop => Ok(()),
            StmtKind::InlineHtml(bytes) => {
                let c = self.add_const(Constant::Bytes(bytes.clone()));
                let r = self.alloc_reg(stmt.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: r,
                        constant: c,
                    },
                    line,
                );
                self.emit(Instruction::Echo { src: r }, line);
                Ok(())
            }
            StmtKind::Echo(exprs) => {
                for expr in exprs {
                    let src = self.compile_expr(expr)?;
                    self.emit(Instruction::Echo { src }, self.line(expr.span));
                }
                Ok(())
            }
            StmtKind::Expr(expr) => {
                let _ = self.compile_expr(expr)?;
                Ok(())
            }
            StmtKind::Block(stmts) => {
                for s in stmts {
                    self.compile_stmt(s)?;
                }
                Ok(())
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_reg = self.compile_expr(cond)?;
                let jmp_false = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: cond_reg,
                        target: 0,
                    },
                    self.line(cond.span),
                );
                self.compile_stmt(then_branch)?;
                if let Some(else_stmt) = else_branch {
                    let jmp_end = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                    let else_start = self.current_pc();
                    self.patch_jump(jmp_false, else_start);
                    self.compile_stmt(else_stmt)?;
                    let end = self.current_pc();
                    self.patch_jump(jmp_end, end);
                } else {
                    let end = self.current_pc();
                    self.patch_jump(jmp_false, end);
                }
                Ok(())
            }
            StmtKind::While { cond, body } => {
                let loop_start = self.current_pc();
                let cond_reg = self.compile_expr(cond)?;
                let jmp_exit = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: cond_reg,
                        target: 0,
                    },
                    self.line(cond.span),
                );
                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                self.emit(Instruction::Jump { target: loop_start }, line);
                let after = self.current_pc();
                self.patch_jump(jmp_exit, after);
                for pc in ctx.continue_patches {
                    self.patch_jump(pc, loop_start);
                }
                for pc in ctx.break_patches {
                    self.patch_jump(pc, after);
                }
                Ok(())
            }
            StmtKind::DoWhile { body, cond } => {
                let body_start = self.current_pc();
                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                let cond_start = self.current_pc();
                let cond_reg = self.compile_expr(cond)?;
                self.emit(
                    Instruction::JumpIfTrue {
                        cond: cond_reg,
                        target: body_start,
                    },
                    self.line(cond.span),
                );
                let after = self.current_pc();
                for pc in ctx.continue_patches {
                    self.patch_jump(pc, cond_start);
                }
                for pc in ctx.break_patches {
                    self.patch_jump(pc, after);
                }
                Ok(())
            }
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => {
                for expr in init {
                    let _ = self.compile_expr(expr)?;
                }
                let cond_start = self.current_pc();
                let mut jmp_exit = None;
                if !cond.is_empty() {
                    let mut last_reg = Reg(0);
                    for expr in cond {
                        last_reg = self.compile_expr(expr)?;
                    }
                    jmp_exit = Some(self.emit_placeholder(
                        Instruction::JumpIfFalse {
                            cond: last_reg,
                            target: 0,
                        },
                        line,
                    ));
                }
                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                let step_start = self.current_pc();
                for expr in step {
                    let _ = self.compile_expr(expr)?;
                }
                self.emit(Instruction::Jump { target: cond_start }, line);
                let after = self.current_pc();
                if let Some(pc) = jmp_exit {
                    self.patch_jump(pc, after);
                }
                for pc in ctx.continue_patches {
                    self.patch_jump(pc, step_start);
                }
                for pc in ctx.break_patches {
                    self.patch_jump(pc, after);
                }
                Ok(())
            }
            StmtKind::Switch { subject, cases } => {
                let subj_reg = self.compile_expr(subject)?;
                let mut case_jumps: Vec<(usize, usize)> = Vec::new();
                let mut default_idx: Option<usize> = None;

                for (idx, case) in cases.iter().enumerate() {
                    if let Some(cond_expr) = &case.cond {
                        let c_reg = self.compile_expr(cond_expr)?;
                        let cmp_reg = self.alloc_reg(cond_expr.span)?;
                        self.emit(
                            Instruction::Eq {
                                dst: cmp_reg,
                                lhs: subj_reg,
                                rhs: c_reg,
                            },
                            self.line(cond_expr.span),
                        );
                        let jmp = self.emit_placeholder(
                            Instruction::JumpIfTrue {
                                cond: cmp_reg,
                                target: 0,
                            },
                            self.line(cond_expr.span),
                        );
                        case_jumps.push((idx, jmp));
                    } else {
                        default_idx = Some(idx);
                    }
                }

                let default_jmp = self.emit_placeholder(Instruction::Jump { target: 0 }, line);

                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });

                let mut case_starts = Vec::with_capacity(cases.len());
                for case in cases {
                    case_starts.push(self.current_pc());
                    for s in &case.body {
                        self.compile_stmt(s)?;
                    }
                }
                let ctx = self.loops.pop().expect("balanced loop stack");
                let after = self.current_pc();

                for (idx, jmp_pc) in case_jumps {
                    self.patch_jump(jmp_pc, case_starts[idx]);
                }
                if let Some(d_idx) = default_idx {
                    self.patch_jump(default_jmp, case_starts[d_idx]);
                } else {
                    self.patch_jump(default_jmp, after);
                }
                for pc in ctx.break_patches {
                    self.patch_jump(pc, after);
                }
                for pc in ctx.continue_patches {
                    self.patch_jump(pc, after);
                }
                Ok(())
            }
            StmtKind::Break(level) | StmtKind::Continue(level) => {
                let is_break = matches!(stmt.kind, StmtKind::Break(_));
                let lvl = level.unwrap_or(1) as usize;
                if lvl == 0 || lvl > self.loops.len() {
                    return Err(Diagnostic::compile_error(
                        format!(
                            "Cannot '{}' {lvl} level(s)",
                            if is_break { "break" } else { "continue" }
                        ),
                        self.source.path().to_path_buf(),
                        self.source.line_col(stmt.span.start),
                    ));
                }
                let target_idx = self.loops.len() - lvl;
                let pc = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                if is_break {
                    self.loops[target_idx].break_patches.push(pc);
                } else {
                    self.loops[target_idx].continue_patches.push(pc);
                }
                Ok(())
            }
        }
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let line = self.line(expr.span);
        match &expr.kind {
            ExprKind::Null => {
                let c = self.add_const(Constant::Null);
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Bool(b) => {
                let c = self.add_const(Constant::Bool(*b));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Int(n) => {
                let c = self.add_const(Constant::Int(*n));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Float(f) => {
                let c = self.add_const(Constant::Float(*f));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Bytes(b) => {
                let c = self.add_const(Constant::Bytes(b.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Variable(name) => {
                let slot = self.var_reg(name, expr.span)?;
                let name_const = self.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ReadVar {
                        dst,
                        slot,
                        name: name_const,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Unary { op, expr: inner } => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg(expr.span)?;
                let instr = match op {
                    UnaryOp::Plus => Instruction::Plus { dst, src },
                    UnaryOp::Neg => Instruction::Neg { dst, src },
                    UnaryOp::Not => Instruction::Not { dst, src },
                };
                self.emit(instr, line);
                Ok(dst)
            }
            ExprKind::Update { target, inc, pre } => {
                let slot = self.var_reg(target, expr.span)?;
                let dst = self.alloc_reg(expr.span)?;
                let instr = if *inc {
                    Instruction::IncVar {
                        dst,
                        slot,
                        pre: *pre,
                    }
                } else {
                    Instruction::DecVar {
                        dst,
                        slot,
                        pre: *pre,
                    }
                };
                self.emit(instr, line);
                Ok(dst)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let lreg = self.compile_expr(lhs)?;
                let rreg = self.compile_expr(rhs)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(binary_instr(*op, dst, lreg, rreg), line);
                Ok(dst)
            }
            ExprKind::Logical { op, lhs, rhs } => {
                let dst = self.alloc_reg(expr.span)?;
                let lreg = self.compile_expr(lhs)?;
                self.emit(Instruction::ToBool { dst, src: lreg }, line);
                let short_jmp = match op {
                    LogicalOp::And => self.emit_placeholder(
                        Instruction::JumpIfFalse {
                            cond: dst,
                            target: 0,
                        },
                        line,
                    ),
                    LogicalOp::Or => self.emit_placeholder(
                        Instruction::JumpIfTrue {
                            cond: dst,
                            target: 0,
                        },
                        line,
                    ),
                };
                let rreg = self.compile_expr(rhs)?;
                self.emit(Instruction::ToBool { dst, src: rreg }, self.line(rhs.span));
                let end = self.current_pc();
                self.patch_jump(short_jmp, end);
                Ok(dst)
            }
            ExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let dst = self.alloc_reg(expr.span)?;
                let c_reg = self.compile_expr(cond)?;
                let jmp_false = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: c_reg,
                        target: 0,
                    },
                    self.line(cond.span),
                );
                let t_reg = self.compile_expr(then_expr)?;
                self.emit(
                    Instruction::Move { dst, src: t_reg },
                    self.line(then_expr.span),
                );
                let jmp_end = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                let else_pc = self.current_pc();
                self.patch_jump(jmp_false, else_pc);
                let e_reg = self.compile_expr(else_expr)?;
                self.emit(
                    Instruction::Move { dst, src: e_reg },
                    self.line(else_expr.span),
                );
                let end = self.current_pc();
                self.patch_jump(jmp_end, end);
                Ok(dst)
            }
            ExprKind::Assign { target, value } => {
                let val_reg = self.compile_expr(value)?;
                let var_reg = self.var_reg(target, expr.span)?;
                self.emit(
                    Instruction::Move {
                        dst: var_reg,
                        src: val_reg,
                    },
                    line,
                );
                Ok(var_reg)
            }
            ExprKind::CompoundAssign { op, target, value } => {
                let slot = self.var_reg(target, expr.span)?;
                let name_const = self.add_const(Constant::Bytes(target.clone()));
                let cur = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ReadVar {
                        dst: cur,
                        slot,
                        name: name_const,
                    },
                    line,
                );
                let rhs = self.compile_expr(value)?;
                self.emit(binary_instr(*op, slot, cur, rhs), line);
                Ok(slot)
            }
            ExprKind::Call { name, args } => {
                let mut evaluated = Vec::with_capacity(args.len());
                for arg in args {
                    evaluated.push(self.compile_expr(arg)?);
                }
                let arg_start = Reg(self.next_reg);
                for src in evaluated {
                    let arg_reg = self.alloc_reg(expr.span)?;
                    self.emit(Instruction::Move { dst: arg_reg, src }, line);
                }
                let dst = self.alloc_reg(expr.span)?;
                let name_const = self.add_const(Constant::Bytes(name.clone()));
                self.emit(
                    Instruction::CallBuiltin {
                        dst,
                        name: name_const,
                        arg_start,
                        arg_count: args.len() as u32,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Exit(status_expr) => {
                let status = match status_expr {
                    Some(e) => Some(self.compile_expr(e)?),
                    None => None,
                };
                self.emit(Instruction::Exit { status }, line);
                let dst = self.alloc_reg(expr.span)?;
                Ok(dst)
            }
            ExprKind::ErrorSuppress(inner) => {
                self.emit(Instruction::PushSuppress, line);
                let reg = self.compile_expr(inner)?;
                self.emit(Instruction::PopSuppress, line);
                Ok(reg)
            }
        }
    }

    fn var_reg(&mut self, name: &[u8], span: Span) -> Result<Reg, Diagnostic> {
        if let Some(&reg) = self.vars.get(name) {
            return Ok(reg);
        }
        let reg = self.alloc_reg(span)?;
        self.vars.insert(name.to_vec(), reg);
        Ok(reg)
    }

    fn alloc_reg(&mut self, span: Span) -> Result<Reg, Diagnostic> {
        let idx = self.next_reg;
        self.next_reg = self.next_reg.checked_add(1).ok_or_else(|| {
            Diagnostic::compile_error(
                "register limit exceeded",
                self.source.path().to_path_buf(),
                self.source.line_col(span.start),
            )
        })?;
        Ok(Reg(idx))
    }

    fn add_const(&mut self, constant: Constant) -> ConstId {
        let id = ConstId(self.constants.len() as u32);
        self.constants.push(constant);
        id
    }

    fn current_pc(&self) -> u32 {
        self.instructions.len() as u32
    }

    fn emit(&mut self, instr: Instruction, line: u32) {
        self.instructions.push(instr);
        self.line_map.push(line);
    }

    fn emit_placeholder(&mut self, instr: Instruction, line: u32) -> usize {
        let idx = self.instructions.len();
        self.emit(instr, line);
        idx
    }

    fn patch_jump(&mut self, idx: usize, target: u32) {
        match &mut self.instructions[idx] {
            Instruction::Jump { target: t }
            | Instruction::JumpIfFalse { target: t, .. }
            | Instruction::JumpIfTrue { target: t, .. } => *t = target,
            _ => unreachable!("attempted to patch non-jump instruction"),
        }
    }

    fn line(&self, span: Span) -> u32 {
        self.source.line_col(span.start).line
    }

    fn finish(self) -> Result<Program, Diagnostic> {
        let program = Program {
            source_path: Some(self.source.path().to_path_buf()),
            constants: self.constants,
            instructions: self.instructions,
            line_map: self.line_map,
            register_count: self.next_reg,
        };
        verify_program(&program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;
        Ok(program)
    }
}

fn binary_instr(op: BinaryOp, dst: Reg, lhs: Reg, rhs: Reg) -> Instruction {
    match op {
        BinaryOp::Add => Instruction::Add { dst, lhs, rhs },
        BinaryOp::Sub => Instruction::Sub { dst, lhs, rhs },
        BinaryOp::Mul => Instruction::Mul { dst, lhs, rhs },
        BinaryOp::Div => Instruction::Div { dst, lhs, rhs },
        BinaryOp::Mod => Instruction::Mod { dst, lhs, rhs },
        BinaryOp::Concat => Instruction::Concat { dst, lhs, rhs },
        BinaryOp::Eq => Instruction::Eq { dst, lhs, rhs },
        BinaryOp::Neq => Instruction::Neq { dst, lhs, rhs },
        BinaryOp::Identical => Instruction::Identical { dst, lhs, rhs },
        BinaryOp::NotIdentical => Instruction::NotIdentical { dst, lhs, rhs },
        BinaryOp::Lt => Instruction::Lt { dst, lhs, rhs },
        BinaryOp::Lte => Instruction::Lte { dst, lhs, rhs },
        BinaryOp::Gt => Instruction::Gt { dst, lhs, rhs },
        BinaryOp::Gte => Instruction::Gte { dst, lhs, rhs },
    }
}
