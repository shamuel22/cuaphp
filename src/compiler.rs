use std::collections::HashMap;

use crate::bytecode::{
    CallArg, CallSpec, CaptureBinding, CaptureSpec, CatchClause, ConstId, Constant,
    ExceptionRegion, FuncId, FunctionChunk, Instruction, ParamSpec, Program, Reg, TypeHint,
    verify_program,
};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    self, BinaryOp, CallArgExpr, CallTarget, ClosureUse, Expr, ExprKind, LValue, LogicalOp, Param,
    Stmt, StmtKind, UnaryOp,
};

/// Lower an AST into an immutable, verified multi-function register-bytecode `Program`.
pub fn compile(source: &SourceFile, ast: &ast::Program) -> Result<Program, Diagnostic> {
    let mut state = ProgramCompiler {
        source,
        constants: Vec::new(),
        functions: Vec::new(),
        strict_types: ast.strict_types,
    };

    // Reserve slot 0 for script main.
    state.functions.push(FunctionChunk {
        name: b"__main".to_vec(),
        params: Vec::new(),
        captures: Vec::new(),
        return_type: None,
        strict_types: ast.strict_types,
        instructions: Vec::new(),
        line_map: Vec::new(),
        register_count: 0,
        call_specs: Vec::new(),
        capture_bindings: Vec::new(),
        exception_regions: Vec::new(),
    });

    // Compile top-level script body (hoisting named function declarations into `state.functions`).
    let mut main_fn = FnCompiler::new(&mut state, b"__main".to_vec(), None);
    for stmt in &ast.statements {
        main_fn.compile_stmt(stmt)?;
    }
    let end_line = source.line_col(source.bytes().len()).line;
    main_fn.emit(Instruction::Halt, end_line);
    let main_chunk = main_fn.finish_chunk();
    state.functions[0] = main_chunk;

    let program = Program {
        source_path: Some(source.path().to_path_buf()),
        constants: state.constants,
        functions: state.functions,
    };
    verify_program(&program).map_err(|err| {
        Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
    })?;
    Ok(program)
}

struct ProgramCompiler<'a> {
    source: &'a SourceFile,
    constants: Vec<Constant>,
    functions: Vec<FunctionChunk>,
    strict_types: bool,
}

impl<'a> ProgramCompiler<'a> {
    fn add_const(&mut self, constant: Constant) -> ConstId {
        let id = ConstId(self.constants.len() as u32);
        self.constants.push(constant);
        id
    }

    fn eval_default_const(&mut self, expr: &Expr) -> Result<ConstId, Diagnostic> {
        let c = match &expr.kind {
            ExprKind::Null => Constant::Null,
            ExprKind::Bool(b) => Constant::Bool(*b),
            ExprKind::Int(n) => Constant::Int(*n),
            ExprKind::Float(f) => Constant::Float(*f),
            ExprKind::Bytes(b) => Constant::Bytes(b.clone()),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => match inner.kind {
                ExprKind::Int(n) => Constant::Int(n.wrapping_neg()),
                ExprKind::Float(f) => Constant::Float(-f),
                _ => {
                    return Err(Diagnostic::compile_error(
                        "Unsupported default parameter expression",
                        self.source.path().to_path_buf(),
                        self.source.line_col(expr.span.start),
                    ));
                }
            },
            _ => {
                return Err(Diagnostic::compile_error(
                    "Unsupported default parameter expression",
                    self.source.path().to_path_buf(),
                    self.source.line_col(expr.span.start),
                ));
            }
        };
        Ok(self.add_const(c))
    }

    fn compile_function(
        &mut self,
        name: Vec<u8>,
        params: &[Param],
        uses: &[ClosureUse],
        return_type: Option<TypeHint>,
        body: &[Stmt],
        end_span: Span,
    ) -> Result<FuncId, Diagnostic> {
        let func_id = FuncId(self.functions.len() as u32);
        // Push placeholder so nested closures inside `body` receive distinct FuncIds.
        self.functions.push(FunctionChunk {
            name: name.clone(),
            params: Vec::new(),
            captures: Vec::new(),
            return_type: return_type.clone(),
            strict_types: self.strict_types,
            instructions: Vec::new(),
            line_map: Vec::new(),
            register_count: 0,
            call_specs: Vec::new(),
            capture_bindings: Vec::new(),
            exception_regions: Vec::new(),
        });

        let mut param_specs = Vec::with_capacity(params.len());
        let mut capture_specs = Vec::with_capacity(uses.len());
        let mut fn_c = FnCompiler::new(self, name, return_type);

        for p in params {
            let slot = fn_c.var_reg(&p.name, p.span)?;
            let default_const = match &p.default_expr {
                Some(e) => Some(fn_c.prog.eval_default_const(e)?),
                None => None,
            };
            param_specs.push(ParamSpec {
                name: p.name.clone(),
                slot,
                type_hint: p.type_hint.clone(),
                by_ref: p.by_ref,
                variadic: p.variadic,
                default_const,
            });
        }
        for u in uses {
            let slot = fn_c.var_reg(&u.name, end_span)?;
            capture_specs.push(CaptureSpec {
                slot,
                by_ref: u.by_ref,
            });
        }

        for stmt in body {
            fn_c.compile_stmt(stmt)?;
        }
        let end_line = fn_c.line(end_span);
        fn_c.emit(Instruction::Return { src: None }, end_line);
        let mut chunk = fn_c.finish_chunk();
        chunk.params = param_specs;
        chunk.captures = capture_specs;
        self.functions[func_id.0 as usize] = chunk;
        Ok(func_id)
    }
}

struct LoopContext {
    break_patches: Vec<usize>,
    continue_patches: Vec<usize>,
    is_foreach: bool,
}

struct FnCompiler<'p, 's> {
    prog: &'p mut ProgramCompiler<'s>,
    name: Vec<u8>,
    return_type: Option<TypeHint>,
    instructions: Vec<Instruction>,
    line_map: Vec<u32>,
    vars: HashMap<Vec<u8>, Reg>,
    loops: Vec<LoopContext>,
    call_specs: Vec<CallSpec>,
    capture_bindings: Vec<Vec<CaptureBinding>>,
    exception_regions: Vec<ExceptionRegion>,
    next_reg: u32,
}

impl<'p, 's> FnCompiler<'p, 's> {
    fn new(
        prog: &'p mut ProgramCompiler<'s>,
        name: Vec<u8>,
        return_type: Option<TypeHint>,
    ) -> Self {
        Self {
            prog,
            name,
            return_type,
            instructions: Vec::new(),
            line_map: Vec::new(),
            vars: HashMap::new(),
            loops: Vec::new(),
            call_specs: Vec::new(),
            capture_bindings: Vec::new(),
            exception_regions: Vec::new(),
            next_reg: 0,
        }
    }

    fn finish_chunk(self) -> FunctionChunk {
        FunctionChunk {
            name: self.name,
            params: Vec::new(),
            captures: Vec::new(),
            return_type: self.return_type,
            strict_types: self.prog.strict_types,
            instructions: self.instructions,
            line_map: self.line_map,
            register_count: self.next_reg,
            call_specs: self.call_specs,
            capture_bindings: self.capture_bindings,
            exception_regions: self.exception_regions,
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        let line = self.line(stmt.span);
        match &stmt.kind {
            StmtKind::Nop => Ok(()),
            StmtKind::InlineHtml(bytes) => {
                let c = self.prog.add_const(Constant::Bytes(bytes.clone()));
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
                    is_foreach: false,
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
                    is_foreach: false,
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
                    is_foreach: false,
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
            StmtKind::Foreach {
                iterable,
                iterable_var,
                key_var,
                val_var,
                by_ref,
                body,
            } => {
                let src = if *by_ref {
                    let Some(vname) = iterable_var else {
                        return Err(Diagnostic::compile_error(
                            "foreach by-reference requires a variable",
                            self.prog.source.path().to_path_buf(),
                            self.prog.source.line_col(iterable.span.start),
                        ));
                    };
                    self.var_reg(vname, iterable.span)?
                } else {
                    self.compile_expr(iterable)?
                };
                self.emit(
                    Instruction::ForeachBegin {
                        src,
                        by_ref: *by_ref,
                    },
                    line,
                );
                let key_slot = match key_var {
                    Some(k) => Some(self.var_reg(k, stmt.span)?),
                    None => None,
                };
                let val_slot = self.var_reg(val_var, stmt.span)?;
                let next_pc = self.current_pc();
                let next_instr = self.emit_placeholder(
                    Instruction::ForeachNext {
                        key_slot,
                        val_slot,
                        by_ref: *by_ref,
                        end_target: 0,
                    },
                    line,
                );
                self.loops.push(LoopContext {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                    is_foreach: true,
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                self.emit(Instruction::Jump { target: next_pc }, line);
                let break_cleanup = self.current_pc();
                let has_breaks = !ctx.break_patches.is_empty();
                if has_breaks {
                    self.emit(Instruction::ForeachEnd, line);
                }
                let after = self.current_pc();
                if let Instruction::ForeachNext { end_target, .. } =
                    &mut self.instructions[next_instr]
                {
                    *end_target = after;
                }
                for pc in ctx.continue_patches {
                    self.patch_jump(pc, next_pc);
                }
                for pc in ctx.break_patches {
                    self.patch_jump(pc, break_cleanup);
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
                    is_foreach: false,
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
                        self.prog.source.path().to_path_buf(),
                        self.prog.source.line_col(stmt.span.start),
                    ));
                }
                let target_idx = self.loops.len() - lvl;
                let foreach_pops = self.loops[(target_idx + 1)..]
                    .iter()
                    .filter(|inner| inner.is_foreach)
                    .count();
                for _ in 0..foreach_pops {
                    self.emit(Instruction::ForeachEnd, line);
                }
                let pc = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                if is_break {
                    self.loops[target_idx].break_patches.push(pc);
                } else {
                    self.loops[target_idx].continue_patches.push(pc);
                }
                Ok(())
            }
            StmtKind::Unset(targets) => {
                for target in targets {
                    match target {
                        LValue::Var(name) => {
                            let slot = self.var_reg(name, stmt.span)?;
                            self.emit(Instruction::UnsetVar { slot }, line);
                        }
                        LValue::Index { base, keys, .. } => {
                            let base_slot = self.var_reg(base, stmt.span)?;
                            let (key_start, key_count) = self.compile_key_chain(keys, stmt.span)?;
                            self.emit(
                                Instruction::ArrayPathUnset {
                                    base_slot,
                                    key_start,
                                    key_count,
                                },
                                line,
                            );
                        }
                    }
                }
                Ok(())
            }
            StmtKind::FunctionDecl {
                name,
                params,
                return_type,
                body,
            } => {
                self.prog.compile_function(
                    name.clone(),
                    params,
                    &[],
                    return_type.clone(),
                    body,
                    stmt.span,
                )?;
                Ok(())
            }
            StmtKind::Return(expr) => {
                let src = match expr {
                    Some(e) => Some(self.compile_expr(e)?),
                    None => None,
                };
                self.emit(Instruction::Return { src }, line);
                Ok(())
            }
            StmtKind::Throw(expr) => {
                let src = self.compile_expr(expr)?;
                self.emit(Instruction::Throw { src }, line);
                Ok(())
            }
            StmtKind::Try {
                body,
                catches,
                finally_body,
            } => {
                let try_start = self.current_pc();
                for s in body {
                    self.compile_stmt(s)?;
                }
                let try_end = self.current_pc();
                let mut exit_jumps =
                    vec![self.emit_placeholder(Instruction::Jump { target: 0 }, line)];

                let mut catch_clauses = Vec::new();
                for cb in catches {
                    let target = self.current_pc();
                    let var_slot = match &cb.var_name {
                        Some(name) => Some(self.var_reg(name, cb.span)?),
                        None => None,
                    };
                    for ty in &cb.types {
                        catch_clauses.push(CatchClause {
                            class_name: ty.clone(),
                            var_slot,
                            target,
                        });
                    }
                    for s in &cb.body {
                        self.compile_stmt(s)?;
                    }
                    exit_jumps.push(self.emit_placeholder(Instruction::Jump { target: 0 }, line));
                }

                let after_catches = self.current_pc();
                for j in exit_jumps {
                    self.patch_jump(j, after_catches);
                }

                let finally_target = if let Some(f_stmts) = finally_body {
                    let ft = self.current_pc();
                    for s in f_stmts {
                        self.compile_stmt(s)?;
                    }
                    self.emit(Instruction::EndFinally, line);
                    Some(ft)
                } else {
                    None
                };

                self.exception_regions.push(ExceptionRegion {
                    try_start,
                    try_end,
                    catches: catch_clauses,
                    finally_target,
                });
                Ok(())
            }
        }
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let line = self.line(expr.span);
        match &expr.kind {
            ExprKind::Null => {
                let c = self.prog.add_const(Constant::Null);
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Bool(b) => {
                let c = self.prog.add_const(Constant::Bool(*b));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Int(n) => {
                let c = self.prog.add_const(Constant::Int(*n));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Float(f) => {
                let c = self.prog.add_const(Constant::Float(*f));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Bytes(b) => {
                let c = self.prog.add_const(Constant::Bytes(b.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Array(items) => {
                let arr_reg = self.alloc_reg(expr.span)?;
                self.emit(Instruction::NewArray { dst: arr_reg }, line);
                for item in items {
                    if let Some(k) = &item.key {
                        let kreg = self.compile_expr(k)?;
                        let vreg = self.compile_expr(&item.value)?;
                        self.emit(
                            Instruction::ArrayInitSet {
                                arr: arr_reg,
                                key: kreg,
                                val: vreg,
                            },
                            self.line(item.value.span),
                        );
                    } else {
                        let vreg = self.compile_expr(&item.value)?;
                        self.emit(
                            Instruction::ArrayPush {
                                arr: arr_reg,
                                val: vreg,
                            },
                            self.line(item.value.span),
                        );
                    }
                }
                Ok(arr_reg)
            }
            ExprKind::Variable(name) => {
                let slot = self.var_reg(name, expr.span)?;
                let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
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
            ExprKind::Index { target, key } => {
                let Some(k_expr) = key else {
                    return Err(Diagnostic::parse_error(
                        "Cannot use [] for reading",
                        self.prog.source.path().to_path_buf(),
                        self.prog.source.line_col(expr.span.start),
                    ));
                };
                let arr_reg = self.compile_expr(target)?;
                let key_reg = self.compile_expr(k_expr)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ArrayGet {
                        dst,
                        arr: arr_reg,
                        key: key_reg,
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
            ExprKind::Update { target, inc, pre } => match target {
                LValue::Var(name) => {
                    let slot = self.var_reg(name, expr.span)?;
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
                LValue::Index { base, keys, .. } => {
                    let base_slot = self.var_reg(base, expr.span)?;
                    let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::ArrayPathUpdate {
                            dst,
                            base_slot,
                            key_start,
                            key_count,
                            inc: *inc,
                            pre: *pre,
                        },
                        line,
                    );
                    Ok(dst)
                }
            },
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
                match target {
                    LValue::Var(name) => {
                        let slot = self.var_reg(name, expr.span)?;
                        let dst = self.alloc_reg(expr.span)?;
                        self.emit(
                            Instruction::AssignVar {
                                dst,
                                slot,
                                src: val_reg,
                            },
                            line,
                        );
                        Ok(dst)
                    }
                    LValue::Index { base, keys, append } => {
                        let base_slot = self.var_reg(base, expr.span)?;
                        let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                        let dst = self.alloc_reg(expr.span)?;
                        self.emit(
                            Instruction::ArrayPathAssign {
                                dst,
                                base_slot,
                                key_start,
                                key_count,
                                append: *append,
                                val: val_reg,
                            },
                            line,
                        );
                        Ok(dst)
                    }
                }
            }
            ExprKind::AssignRef { target, source } => {
                let dst_slot = self.var_reg(target, expr.span)?;
                match source {
                    LValue::Var(src_name) => {
                        let src_slot = self.var_reg(src_name, expr.span)?;
                        self.emit(Instruction::BindVarRef { dst_slot, src_slot }, line);
                    }
                    LValue::Index { base, keys, .. } => {
                        let base_slot = self.var_reg(base, expr.span)?;
                        let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                        self.emit(
                            Instruction::BindArrayElemRef {
                                dst_slot,
                                base_slot,
                                key_start,
                                key_count,
                            },
                            line,
                        );
                    }
                }
                let out = self.alloc_reg(expr.span)?;
                let name_const = self.prog.add_const(Constant::Bytes(target.clone()));
                self.emit(
                    Instruction::ReadVar {
                        dst: out,
                        slot: dst_slot,
                        name: name_const,
                    },
                    line,
                );
                Ok(out)
            }
            ExprKind::CompoundAssign { op, target, value } => match target {
                LValue::Var(name) => {
                    let slot = self.var_reg(name, expr.span)?;
                    let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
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
                    let res = self.alloc_reg(expr.span)?;
                    self.emit(binary_instr(*op, res, cur, rhs), line);
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::AssignVar {
                            dst,
                            slot,
                            src: res,
                        },
                        line,
                    );
                    Ok(dst)
                }
                LValue::Index { base, keys, .. } => {
                    let base_slot = self.var_reg(base, expr.span)?;
                    let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                    // Read current element value via chain of ArrayGet.
                    let name_const = self.prog.add_const(Constant::Bytes(base.clone()));
                    let mut cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::ReadVar {
                            dst: cur,
                            slot: base_slot,
                            name: name_const,
                        },
                        line,
                    );
                    for i in 0..key_count {
                        let next = self.alloc_reg(expr.span)?;
                        self.emit(
                            Instruction::ArrayGet {
                                dst: next,
                                arr: cur,
                                key: Reg(key_start.0 + i),
                            },
                            line,
                        );
                        cur = next;
                    }
                    let rhs = self.compile_expr(value)?;
                    let res = self.alloc_reg(expr.span)?;
                    self.emit(binary_instr(*op, res, cur, rhs), line);
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::ArrayPathAssign {
                            dst,
                            base_slot,
                            key_start,
                            key_count,
                            append: false,
                            val: res,
                        },
                        line,
                    );
                    Ok(dst)
                }
            },
            ExprKind::Call { callee, args } => {
                let spec_idx = self.compile_call_spec(args)?;
                let dst = self.alloc_reg(expr.span)?;
                match callee {
                    CallTarget::Named(name) => {
                        let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
                        self.emit(
                            Instruction::CallNamed {
                                dst,
                                name: name_const,
                                call_spec: spec_idx,
                            },
                            line,
                        );
                    }
                    CallTarget::Expr(callee_expr) => {
                        let callee_reg = self.compile_expr(callee_expr)?;
                        self.emit(
                            Instruction::CallValue {
                                dst,
                                callee: callee_reg,
                                call_spec: spec_idx,
                            },
                            line,
                        );
                    }
                }
                Ok(dst)
            }
            ExprKind::Closure {
                params,
                uses,
                return_type,
                body,
            } => {
                let mut bindings = Vec::with_capacity(uses.len());
                for u in uses {
                    let src_slot = self.var_reg(&u.name, expr.span)?;
                    bindings.push(CaptureBinding {
                        src_slot,
                        by_ref: u.by_ref,
                    });
                }
                let capture_spec = self.capture_bindings.len() as u32;
                self.capture_bindings.push(bindings);

                let func_id = self.prog.compile_function(
                    b"{closure}".to_vec(),
                    params,
                    uses,
                    return_type.clone(),
                    body,
                    expr.span,
                )?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::MakeClosure {
                        dst,
                        func_id,
                        capture_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::New { class_name, args } => {
                let msg = if let Some(first) = args.first() {
                    Some(self.compile_expr(&first.value)?)
                } else {
                    None
                };
                let class_const = self.prog.add_const(Constant::Bytes(class_name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::NewException {
                        dst,
                        class_name: class_const,
                        msg,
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

    fn compile_key_chain(&mut self, keys: &[Expr], span: Span) -> Result<(Reg, u32), Diagnostic> {
        let mut evaluated = Vec::with_capacity(keys.len());
        for k in keys {
            evaluated.push(self.compile_expr(k)?);
        }
        let start = Reg(self.next_reg);
        let line = self.line(span);
        for src in evaluated {
            let dst = self.alloc_reg(span)?;
            self.emit(Instruction::Move { dst, src }, line);
        }
        Ok((start, keys.len() as u32))
    }

    fn compile_call_spec(&mut self, args: &[CallArgExpr]) -> Result<u32, Diagnostic> {
        let mut compiled = Vec::with_capacity(args.len());
        for a in args {
            let ref_slot = match &a.value.kind {
                ExprKind::Variable(v) => Some(self.var_reg(v, a.value.span)?),
                _ => None,
            };
            let reg = self.compile_expr(&a.value)?;
            let name = a
                .name
                .as_ref()
                .map(|n| self.prog.add_const(Constant::Bytes(n.clone())));
            compiled.push(CallArg {
                name,
                reg,
                ref_slot,
            });
        }
        let idx = self.call_specs.len() as u32;
        self.call_specs.push(CallSpec { args: compiled });
        Ok(idx)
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
                self.prog.source.path().to_path_buf(),
                self.prog.source.line_col(span.start),
            )
        })?;
        Ok(Reg(idx))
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
        self.prog.source.line_col(span.start).line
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
