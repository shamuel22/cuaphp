use std::collections::{HashMap, HashSet};

use crate::bytecode::{
    AttributeSpec, CallArg, CallSpec, CaptureBinding, CaptureSpec, CatchClause, ClassBlueprint,
    ClassConstSpec, ConstId, Constant, EnumCaseSpec, ExceptionRegion, FuncId, FunctionChunk,
    IncludeKind, Instruction, MethodSpec, ParamSpec, Program, PropertySpec, Reg, TypeHint,
    Visibility, verify_program,
};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    self, AttributeDecl, BinaryOp, CallArgExpr, CallTarget, CastKind, ClassDecl, ClosureUse,
    DestructItem, DestructTarget, Expr, ExprKind, LValue, LogicalOp, NewTarget, Param, Stmt,
    StmtKind, UnaryOp,
};

/// Lower an AST into an immutable, verified multi-function/class register-bytecode `Program`.
pub fn compile(source: &SourceFile, ast: &ast::Program) -> Result<Program, Diagnostic> {
    let mut state = ProgramCompiler {
        source,
        constants: Vec::new(),
        functions: Vec::new(),
        classes: Vec::new(),
        strict_types: ast.strict_types,
        current_namespace: None,
        use_aliases: HashMap::new(),
        fn_scope: Vec::new(),
    };

    state
        .functions
        .push(empty_chunk(b"__main".to_vec(), None, ast.strict_types));

    let mut main_fn = FnCompiler::new(&mut state, b"__main".to_vec(), None, false);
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
        classes: state.classes,
    };
    verify_program(&program).map_err(|err| {
        Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
    })?;
    Ok(program)
}

fn empty_chunk(name: Vec<u8>, return_type: Option<TypeHint>, strict_types: bool) -> FunctionChunk {
    FunctionChunk {
        name,
        params: Vec::new(),
        captures: Vec::new(),
        return_type,
        strict_types,
        is_generator: false,
        this_slot: None,
        var_slots: Vec::new(),
        instructions: Vec::new(),
        line_map: Vec::new(),
        register_count: 0,
        call_specs: Vec::new(),
        capture_bindings: Vec::new(),
        exception_regions: Vec::new(),
        static_count: 0,
        line: 0,
    }
}

/// Name given to anonymous functions until [`ProgramCompiler::closure_name`] locates them.
const CLOSURE: &[u8] = b"{closure}";

struct ProgramCompiler<'a> {
    source: &'a SourceFile,
    constants: Vec<Constant>,
    functions: Vec<FunctionChunk>,
    classes: Vec<ClassBlueprint>,
    strict_types: bool,
    current_namespace: Option<Vec<u8>>,
    use_aliases: HashMap<Vec<u8>, Vec<u8>>,
    /// Names of the functions being compiled, outermost first.
    fn_scope: Vec<Vec<u8>>,
}

impl<'a> ProgramCompiler<'a> {
    fn add_const(&mut self, constant: Constant) -> ConstId {
        let id = ConstId(self.constants.len() as u32);
        self.constants.push(constant);
        id
    }

    /// `{closure:<enclosing function or file>:<line>}`.
    fn closure_name(&self, line: u32) -> Vec<u8> {
        let mut out = b"{closure:".to_vec();
        match self.fn_scope.last() {
            Some(f) => {
                out.extend_from_slice(f);
                if !f.starts_with(b"{closure:") {
                    out.extend_from_slice(b"()");
                }
            }
            None => out.extend_from_slice(self.source.path().as_os_str().as_encoded_bytes()),
        }
        out.extend_from_slice(format!(":{line}}}").as_bytes());
        out
    }

    fn qualify_decl_name(&self, name: &[u8]) -> Vec<u8> {
        let clean = name.strip_prefix(b"\\").unwrap_or(name);
        match &self.current_namespace {
            Some(ns) if !ns.is_empty() => {
                let mut out = ns.clone();
                out.push(b'\\');
                out.extend_from_slice(clean);
                out
            }
            _ => clean.to_vec(),
        }
    }

    fn resolve_class_name(&self, raw: &[u8]) -> Vec<u8> {
        if raw.eq_ignore_ascii_case(b"self")
            || raw.eq_ignore_ascii_case(b"parent")
            || raw.eq_ignore_ascii_case(b"static")
            || raw.eq_ignore_ascii_case(b"never")
        {
            return raw.to_vec();
        }
        if let Some(abs) = raw.strip_prefix(b"\\") {
            return abs.to_vec();
        }
        let first_sep = raw.iter().position(|&b| b == b'\\');
        let head = match first_sep {
            Some(pos) => &raw[..pos],
            None => raw,
        };
        let head_lower: Vec<u8> = head.iter().map(u8::to_ascii_lowercase).collect();
        if let Some(target) = self.use_aliases.get(&head_lower) {
            return match first_sep {
                Some(pos) => {
                    let mut out = target.clone();
                    out.extend_from_slice(&raw[pos..]);
                    out
                }
                None => target.clone(),
            };
        }
        match &self.current_namespace {
            Some(ns) if !ns.is_empty() => {
                let mut out = ns.clone();
                out.push(b'\\');
                out.extend_from_slice(raw);
                out
            }
            _ => raw.to_vec(),
        }
    }

    fn resolve_type_hint(&self, hint: &TypeHint) -> TypeHint {
        match hint {
            TypeHint::Named(n) => TypeHint::Named(self.resolve_class_name(n)),
            TypeHint::Nullable(sub) => TypeHint::Nullable(Box::new(self.resolve_type_hint(sub))),
            TypeHint::Union(parts) => {
                TypeHint::Union(parts.iter().map(|p| self.resolve_type_hint(p)).collect())
            }
            other => other.clone(),
        }
    }

    fn compile_attributes(
        &mut self,
        attrs: &[AttributeDecl],
    ) -> Result<Vec<AttributeSpec>, Diagnostic> {
        let mut out = Vec::with_capacity(attrs.len());
        for a in attrs {
            let name = self.resolve_class_name(&a.name);
            let mut args = Vec::with_capacity(a.args.len());
            for arg in &a.args {
                args.push(self.eval_const_expr(arg)?);
            }
            out.push(AttributeSpec { name, args });
        }
        Ok(out)
    }

    fn eval_const_expr(&mut self, expr: &Expr) -> Result<ConstId, Diagnostic> {
        let c = self.fold_const_expr(expr)?;
        Ok(self.add_const(c))
    }

    fn fold_const_expr(&self, expr: &Expr) -> Result<Constant, Diagnostic> {
        Ok(match &expr.kind {
            ExprKind::Null => Constant::Null,
            ExprKind::Bool(b) => Constant::Bool(*b),
            ExprKind::Int(n) => Constant::Int(*n),
            ExprKind::Float(f) => Constant::Float(*f),
            ExprKind::Bytes(b) => Constant::Bytes(b.clone()),
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let key = match &item.key {
                        Some(k) => Some(self.fold_const_expr(k)?),
                        None => None,
                    };
                    out.push((key, self.fold_const_expr(&item.value)?));
                }
                Constant::Array(out)
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => match inner.kind {
                ExprKind::Int(n) => Constant::Int(n.wrapping_neg()),
                ExprKind::Float(f) => Constant::Float(-f),
                _ => {
                    return Err(Diagnostic::compile_error(
                        "Unsupported constant expression",
                        self.source.path().to_path_buf(),
                        self.source.line_col(expr.span.start),
                    ));
                }
            },
            _ => {
                return Err(Diagnostic::compile_error(
                    "Unsupported constant expression",
                    self.source.path().to_path_buf(),
                    self.source.line_col(expr.span.start),
                ));
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_function(
        &mut self,
        name: Vec<u8>,
        params: &[Param],
        uses: &[ClosureUse],
        return_type: Option<TypeHint>,
        body: &[Stmt],
        has_this: bool,
        end_span: Span,
    ) -> Result<FuncId, Diagnostic> {
        let func_id = FuncId(self.functions.len() as u32);
        let decl_line = self.source.line_col(end_span.start).line;
        let name = if name == CLOSURE {
            self.closure_name(decl_line)
        } else {
            name
        };
        self.fn_scope.push(name.clone());
        let resolved_ret = return_type.as_ref().map(|h| self.resolve_type_hint(h));
        self.functions.push(empty_chunk(
            name.clone(),
            resolved_ret.clone(),
            self.strict_types,
        ));

        let mut param_specs = Vec::with_capacity(params.len());
        let mut capture_specs = Vec::with_capacity(uses.len());
        let mut fn_c = FnCompiler::new(self, name, resolved_ret, has_this);

        for p in params {
            let slot = fn_c.var_reg(&p.name, p.span)?;
            let default_const = match &p.default_expr {
                Some(e) => Some(fn_c.prog.eval_const_expr(e)?),
                None => None,
            };
            let null_default =
                matches!(&p.default_expr, Some(e) if matches!(e.kind, ExprKind::Null));
            let resolved_hint = p.type_hint.as_ref().map(|h| {
                let resolved = fn_c.prog.resolve_type_hint(h);
                // `T $x = null` implicitly makes the parameter nullable.
                if null_default
                    && !matches!(
                        resolved,
                        TypeHint::Nullable(_) | TypeHint::Mixed | TypeHint::Null
                    )
                {
                    TypeHint::Nullable(Box::new(resolved))
                } else {
                    resolved
                }
            });
            let attributes = fn_c.prog.compile_attributes(&p.attributes)?;
            param_specs.push(ParamSpec {
                name: p.name.clone(),
                slot,
                type_hint: resolved_hint,
                by_ref: p.by_ref,
                variadic: p.variadic,
                default_const,
                attributes,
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
        chunk.line = decl_line;
        self.fn_scope.pop();
        self.functions[func_id.0 as usize] = chunk;
        Ok(func_id)
    }

    fn compile_class_decl(&mut self, decl: &ClassDecl) -> Result<u32, Diagnostic> {
        let fqn = self.qualify_decl_name(&decl.name);
        let parent = decl.parent.as_ref().map(|p| self.resolve_class_name(p));
        let interfaces = decl
            .interfaces
            .iter()
            .map(|i| self.resolve_class_name(i))
            .collect();
        let traits = decl
            .traits
            .iter()
            .map(|t| self.resolve_class_name(t))
            .collect();
        let class_attrs = self.compile_attributes(&decl.attributes)?;
        let enum_backing = decl
            .enum_backing
            .as_ref()
            .map(|h| self.resolve_type_hint(h));

        let mut enum_cases = Vec::with_capacity(decl.enum_cases.len());
        for ec in &decl.enum_cases {
            let value = match &ec.value {
                Some(e) => Some(self.eval_const_expr(e)?),
                None => None,
            };
            enum_cases.push(EnumCaseSpec {
                name: ec.name.clone(),
                value,
            });
        }

        let mut properties = Vec::with_capacity(decl.properties.len());
        for p in &decl.properties {
            let default_const = match &p.default_expr {
                Some(e) => Some(self.eval_const_expr(e)?),
                None => None,
            };
            let p_attrs = self.compile_attributes(&p.attributes)?;
            properties.push(PropertySpec {
                name: p.name.clone(),
                visibility: p.visibility,
                is_static: p.is_static,
                is_readonly: p.is_readonly || decl.is_readonly,
                type_hint: p.type_hint.as_ref().map(|h| self.resolve_type_hint(h)),
                default_const,
                attributes: p_attrs,
            });
        }

        let mut constants = Vec::with_capacity(decl.constants.len());
        for c in &decl.constants {
            let value = self.eval_const_expr(&c.value)?;
            constants.push(ClassConstSpec {
                name: c.name.clone(),
                visibility: c.visibility,
                value,
            });
        }

        let mut methods = Vec::with_capacity(decl.methods.len());
        for m in &decl.methods {
            let mut full_name = fqn.clone();
            full_name.extend_from_slice(b"::");
            full_name.extend_from_slice(&m.name);

            let mut body_owned: Vec<Stmt> = Vec::new();
            if m.name.eq_ignore_ascii_case(b"__construct") {
                for p in &m.params {
                    if p.visibility.is_some() || p.is_readonly {
                        let p_attrs = self.compile_attributes(&p.attributes)?;
                        properties.push(PropertySpec {
                            name: p.name.clone(),
                            visibility: p.visibility.unwrap_or(Visibility::Public),
                            is_static: false,
                            is_readonly: p.is_readonly || decl.is_readonly,
                            type_hint: p.type_hint.as_ref().map(|h| self.resolve_type_hint(h)),
                            default_const: None,
                            attributes: p_attrs,
                        });
                        // Prepend `$this-><name> = $<name>;`
                        body_owned.push(Stmt {
                            kind: StmtKind::Expr(Expr {
                                kind: ExprKind::Assign {
                                    target: LValue::Property {
                                        object: Box::new(Expr {
                                            kind: ExprKind::Variable(b"this".to_vec()),
                                            span: p.span,
                                        }),
                                        name: p.name.clone(),
                                    },
                                    value: Box::new(Expr {
                                        kind: ExprKind::Variable(p.name.clone()),
                                        span: p.span,
                                    }),
                                },
                                span: p.span,
                            }),
                            span: p.span,
                        });
                    }
                }
            }
            if let Some(orig_body) = &m.body {
                body_owned.extend(orig_body.iter().cloned());
            }

            let m_attrs = self.compile_attributes(&m.attributes)?;
            let func_id = self.compile_function(
                full_name,
                &m.params,
                &[],
                m.return_type.clone(),
                &body_owned,
                !m.is_static,
                m.span,
            )?;
            methods.push(MethodSpec {
                name: m.name.clone(),
                visibility: m.visibility,
                is_static: m.is_static,
                is_abstract: m.is_abstract,
                is_final: m.is_final,
                func_id,
                attributes: m_attrs,
            });
        }

        let class_idx = self.classes.len() as u32;
        self.classes.push(ClassBlueprint {
            name: fqn,
            kind: decl.kind,
            is_readonly: decl.is_readonly,
            parent,
            interfaces,
            traits,
            properties,
            constants,
            methods,
            attributes: class_attrs,
            enum_backing,
            enum_cases,
        });
        Ok(class_idx)
    }
}

struct LoopContext {
    break_patches: Vec<usize>,
    continue_patches: Vec<usize>,
    is_foreach: bool,
}

/// Lexically enclosing `try ... finally` part, used to route `break` / `continue`.
struct FinallyContext {
    /// Number of loops open when the `try` statement was entered.
    loops_len: usize,
    /// True inside the `finally` body itself, false inside `try` / `catch` bodies.
    in_finally_body: bool,
}

struct FnCompiler<'p, 's> {
    prog: &'p mut ProgramCompiler<'s>,
    name: Vec<u8>,
    return_type: Option<TypeHint>,
    is_generator: bool,
    this_slot: Option<Reg>,
    instructions: Vec<Instruction>,
    line_map: Vec<u32>,
    vars: HashMap<Vec<u8>, Reg>,
    stmt_temps: Vec<Reg>,
    /// Released temporaries available for reuse, keeping frames small in long functions.
    free_temps: Vec<Reg>,
    loops: Vec<LoopContext>,
    finally_ctx: Vec<FinallyContext>,
    static_count: u32,
    /// Set immediately before compiling the operand of `isset` / `??` / `empty`.
    quiet_fetch: bool,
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
        has_this: bool,
    ) -> Self {
        let mut vars = HashMap::new();
        let mut next_reg = 0;
        let this_slot = if has_this {
            let r = Reg(next_reg);
            next_reg += 1;
            vars.insert(b"this".to_vec(), r);
            Some(r)
        } else {
            None
        };
        Self {
            prog,
            name,
            return_type,
            is_generator: false,
            this_slot,
            instructions: Vec::new(),
            line_map: Vec::new(),
            vars,
            stmt_temps: Vec::new(),
            free_temps: Vec::new(),
            loops: Vec::new(),
            finally_ctx: Vec::new(),
            static_count: 0,
            quiet_fetch: false,
            call_specs: Vec::new(),
            capture_bindings: Vec::new(),
            exception_regions: Vec::new(),
            next_reg,
        }
    }

    fn finish_chunk(self) -> FunctionChunk {
        FunctionChunk {
            name: self.name,
            params: Vec::new(),
            captures: Vec::new(),
            return_type: self.return_type,
            strict_types: self.prog.strict_types,
            is_generator: self.is_generator,
            this_slot: self.this_slot,
            var_slots: self.vars.into_iter().collect(),
            instructions: self.instructions,
            line_map: self.line_map,
            register_count: self.next_reg,
            call_specs: self.call_specs,
            capture_bindings: self.capture_bindings,
            exception_regions: self.exception_regions,
            static_count: self.static_count,
            line: 0,
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        let line = self.line(stmt.span);
        match &stmt.kind {
            StmtKind::Nop => Ok(()),
            StmtKind::InlineHtml(bytes) => {
                let mark = self.stmt_temps.len();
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
                self.release_temps_since(mark, line);
                Ok(())
            }
            StmtKind::Namespace { name, body } => {
                let prev_ns = self.prog.current_namespace.clone();
                let prev_aliases = self.prog.use_aliases.clone();
                self.prog.current_namespace = name
                    .as_ref()
                    .map(|n| n.strip_prefix(b"\\").unwrap_or(n).to_vec());
                self.prog.use_aliases.clear();
                if let Some(stmts) = body {
                    for s in stmts {
                        self.compile_stmt(s)?;
                    }
                    self.prog.current_namespace = prev_ns;
                    self.prog.use_aliases = prev_aliases;
                }
                Ok(())
            }
            StmtKind::UseImport(items) => {
                for item in items {
                    let key: Vec<u8> = item.alias.iter().map(u8::to_ascii_lowercase).collect();
                    self.prog.use_aliases.insert(key, item.fqn.clone());
                }
                Ok(())
            }
            StmtKind::ClassDecl(decl) => {
                let class_idx = self.prog.compile_class_decl(decl)?;
                self.emit(Instruction::DeclareClass { class_idx }, line);
                Ok(())
            }
            StmtKind::Echo(exprs) => {
                let mark = self.stmt_temps.len();
                for expr in exprs {
                    let src = self.compile_expr(expr)?;
                    self.emit(Instruction::Echo { src }, self.line(expr.span));
                }
                self.release_temps_since(mark, line);
                Ok(())
            }
            StmtKind::Expr(expr) => {
                let mark = self.stmt_temps.len();
                let _ = self.compile_expr(expr)?;
                self.release_temps_since(mark, line);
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
                let mark = self.stmt_temps.len();
                let cond_reg = self.compile_expr(cond)?;
                let cond_bool = self.alloc_raw_reg(cond.span)?;
                self.emit(
                    Instruction::ToBool {
                        dst: cond_bool,
                        src: cond_reg,
                    },
                    self.line(cond.span),
                );
                self.release_temps_since(mark, line);
                let jmp_false = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: cond_bool,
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
                let mark = self.stmt_temps.len();
                let cond_reg = self.compile_expr(cond)?;
                let cond_bool = self.alloc_raw_reg(cond.span)?;
                self.emit(
                    Instruction::ToBool {
                        dst: cond_bool,
                        src: cond_reg,
                    },
                    self.line(cond.span),
                );
                self.release_temps_since(mark, line);
                let jmp_exit = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: cond_bool,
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
                let mark = self.stmt_temps.len();
                let cond_reg = self.compile_expr(cond)?;
                let cond_bool = self.alloc_raw_reg(cond.span)?;
                self.emit(
                    Instruction::ToBool {
                        dst: cond_bool,
                        src: cond_reg,
                    },
                    self.line(cond.span),
                );
                self.release_temps_since(mark, line);
                self.emit(
                    Instruction::JumpIfTrue {
                        cond: cond_bool,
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
                let mark_init = self.stmt_temps.len();
                for expr in init {
                    let _ = self.compile_expr(expr)?;
                }
                self.release_temps_since(mark_init, line);
                let cond_start = self.current_pc();
                let mut jmp_exit = None;
                if !cond.is_empty() {
                    let mark_c = self.stmt_temps.len();
                    let mut last_reg = Reg(0);
                    for expr in cond {
                        last_reg = self.compile_expr(expr)?;
                    }
                    let cond_bool = self.alloc_raw_reg(stmt.span)?;
                    self.emit(
                        Instruction::ToBool {
                            dst: cond_bool,
                            src: last_reg,
                        },
                        line,
                    );
                    self.release_temps_since(mark_c, line);
                    jmp_exit = Some(self.emit_placeholder(
                        Instruction::JumpIfFalse {
                            cond: cond_bool,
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
                let mark_s = self.stmt_temps.len();
                for expr in step {
                    let _ = self.compile_expr(expr)?;
                }
                self.release_temps_since(mark_s, line);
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
                let mark = self.stmt_temps.len();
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
                self.release_temps_since(mark, line);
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
                // `try` statements opened inside the loop we are leaving.
                let mut crosses_finally = false;
                for ctx in &self.finally_ctx {
                    if ctx.loops_len > target_idx {
                        if ctx.in_finally_body {
                            return Err(Diagnostic::compile_error(
                                "jump out of a finally block is disallowed",
                                self.prog.source.path().to_path_buf(),
                                self.prog.source.line_col(stmt.span.start),
                            ));
                        }
                        crosses_finally = true;
                    }
                }
                let pc = if crosses_finally {
                    let foreach_depth = self.foreach_depth(target_idx + 1);
                    self.emit_placeholder(
                        Instruction::JumpFinally {
                            target: 0,
                            foreach_depth,
                        },
                        line,
                    )
                } else {
                    let foreach_pops =
                        self.foreach_depth(self.loops.len()) - self.foreach_depth(target_idx + 1);
                    for _ in 0..foreach_pops {
                        self.emit(Instruction::ForeachEnd, line);
                    }
                    self.emit_placeholder(Instruction::Jump { target: 0 }, line)
                };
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
                        LValue::Property { object, name } => {
                            let obj = self.compile_expr(object)?;
                            let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                            self.emit(Instruction::PropUnset { obj, prop }, line);
                        }
                        LValue::PropertyIndex {
                            object, name, keys, ..
                        } => {
                            let obj = self.compile_expr(object)?;
                            let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                            let (key_start, key_count) = self.compile_key_chain(keys, stmt.span)?;
                            self.emit(
                                Instruction::PropPathUnset {
                                    obj,
                                    prop,
                                    key_start,
                                    key_count,
                                },
                                line,
                            );
                        }
                        LValue::StaticProperty { .. } => {
                            return Err(Diagnostic::compile_error(
                                "Attempt to unset static property",
                                self.prog.source.path().to_path_buf(),
                                self.prog.source.line_col(stmt.span.start),
                            ));
                        }
                    }
                }
                Ok(())
            }
            StmtKind::Global(vars) => {
                for name in vars {
                    let slot = self.var_reg(name, stmt.span)?;
                    let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
                    self.emit(
                        Instruction::BindGlobal {
                            slot,
                            name: name_const,
                        },
                        line,
                    );
                }
                Ok(())
            }
            StmtKind::StaticVars(vars) => {
                for (name, init) in vars {
                    let slot = self.var_reg(name, stmt.span)?;
                    let index = self.static_count;
                    self.static_count += 1;
                    let bind = self.emit_placeholder(
                        Instruction::BindStatic {
                            slot,
                            index,
                            target: 0,
                        },
                        line,
                    );
                    let mark = self.stmt_temps.len();
                    let src = match init {
                        Some(e) => self.compile_expr(e)?,
                        None => {
                            let c = self.prog.add_const(Constant::Null);
                            let r = self.alloc_reg(stmt.span)?;
                            self.emit(
                                Instruction::LoadConst {
                                    dst: r,
                                    constant: c,
                                },
                                line,
                            );
                            r
                        }
                    };
                    let dst = self.alloc_reg(stmt.span)?;
                    self.emit(Instruction::AssignVar { dst, slot, src }, line);
                    self.release_temps_since(mark, line);
                    let after = self.current_pc();
                    self.patch_jump(bind, after);
                }
                Ok(())
            }
            StmtKind::ConstDecl(items) => {
                let mark = self.stmt_temps.len();
                for (name, val_expr) in items {
                    let fqn = self.prog.qualify_decl_name(name);
                    let cname = self.prog.add_const(Constant::Bytes(fqn));
                    let val_r = self.compile_expr(val_expr)?;
                    self.emit(
                        Instruction::DefineConst {
                            name: cname,
                            val: val_r,
                        },
                        self.line(val_expr.span),
                    );
                }
                self.release_temps_since(mark, line);
                Ok(())
            }
            StmtKind::FunctionDecl {
                name,
                params,
                return_type,
                attributes: _,
                body,
            } => {
                let fqn = self.prog.qualify_decl_name(name);
                self.prog.compile_function(
                    fqn,
                    params,
                    &[],
                    return_type.clone(),
                    body,
                    false,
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
                let foreach_depth = self.foreach_depth(self.loops.len());
                let finally_depth = self
                    .finally_ctx
                    .iter()
                    .filter(|c| c.in_finally_body)
                    .count() as u32;
                if finally_body.is_some() {
                    self.finally_ctx.push(FinallyContext {
                        loops_len: self.loops.len(),
                        in_finally_body: false,
                    });
                }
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
                        let resolved = self.prog.resolve_class_name(ty);
                        catch_clauses.push(CatchClause {
                            class_name: resolved,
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
                    self.emit(Instruction::EnterFinally, line);
                    let ft = self.current_pc();
                    self.finally_ctx
                        .last_mut()
                        .expect("balanced finally contexts")
                        .in_finally_body = true;
                    for s in f_stmts {
                        self.compile_stmt(s)?;
                    }
                    self.finally_ctx.pop();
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
                    foreach_depth,
                    finally_depth,
                });
                Ok(())
            }
        }
    }

    /// Number of `foreach` loops among the outermost `len` open loops.
    fn foreach_depth(&self, len: usize) -> u32 {
        self.loops[..len].iter().filter(|l| l.is_foreach).count() as u32
    }

    /// Compile the operand of `isset` / `??` / `empty`: the fetch chain itself never throws for
    /// missing or inaccessible properties (nested call arguments are unaffected).
    fn compile_quiet(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        self.quiet_fetch = true;
        self.compile_expr(expr)
    }

    /// `a . b . c …` without recursion on the left operand: such chains can be very long.
    fn compile_binary_chain(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let mut pending = Vec::new();
        let mut cur = expr;
        while let ExprKind::Binary { op, lhs, rhs } = &cur.kind {
            pending.push((*op, rhs, cur.span));
            cur = lhs;
        }
        let mut acc = self.compile_expr(cur)?;
        for (op, rhs, span) in pending.into_iter().rev() {
            let rreg = self.compile_expr(rhs)?;
            let dst = self.alloc_reg(span)?;
            self.emit(binary_instr(op, dst, acc, rreg), self.line(span));
            acc = dst;
        }
        Ok(acc)
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let quiet = std::mem::take(&mut self.quiet_fetch);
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
            ExprKind::ConstFetch(name) => {
                let clean = name.strip_prefix(b"\\").unwrap_or(name).to_vec();
                let c = self.prog.add_const(Constant::Bytes(clean));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::ReadConst { dst, name: c }, line);
                Ok(dst)
            }
            ExprKind::MagicDir => {
                let dir = self
                    .prog
                    .source
                    .path()
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned().into_bytes())
                    .unwrap_or_default();
                let c = self.prog.add_const(Constant::Bytes(dir));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::MagicFile => {
                let file = self
                    .prog
                    .source
                    .path()
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes();
                let c = self.prog.add_const(Constant::Bytes(file));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::MagicLine(l) => {
                let c = self.prog.add_const(Constant::Int(i64::from(*l)));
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
                self.quiet_fetch = quiet;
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
            ExprKind::PropertyFetch { object, name } => {
                self.quiet_fetch = quiet;
                let obj = self.compile_expr(object)?;
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::PropGet {
                        dst,
                        obj,
                        prop,
                        quiet,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::NullsafePropertyFetch { object, name } => {
                self.quiet_fetch = quiet;
                let obj = self.compile_expr(object)?;
                let dst = self.alloc_reg(expr.span)?;
                let null_c = self.prog.add_const(Constant::Null);
                let null_r = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: null_r,
                        constant: null_c,
                    },
                    line,
                );
                let is_null = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::Identical {
                        dst: is_null,
                        lhs: obj,
                        rhs: null_r,
                    },
                    line,
                );
                let jmp_null = self.emit_placeholder(
                    Instruction::JumpIfTrue {
                        cond: is_null,
                        target: 0,
                    },
                    line,
                );
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                self.emit(
                    Instruction::PropGet {
                        dst,
                        obj,
                        prop,
                        quiet,
                    },
                    line,
                );
                let jmp_end = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                let null_pc = self.current_pc();
                self.patch_jump(jmp_null, null_pc);
                self.emit(
                    Instruction::LoadConst {
                        dst,
                        constant: null_c,
                    },
                    line,
                );
                let end_pc = self.current_pc();
                self.patch_jump(jmp_end, end_pc);
                Ok(dst)
            }
            ExprKind::MethodCall { object, name, args } => {
                let obj = self.compile_expr(object)?;
                let spec_idx = self.compile_call_spec(args)?;
                let method = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::CallMethod {
                        dst,
                        obj,
                        method,
                        call_spec: spec_idx,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::NullsafeMethodCall { object, name, args } => {
                let obj = self.compile_expr(object)?;
                let dst = self.alloc_reg(expr.span)?;
                let null_c = self.prog.add_const(Constant::Null);
                let null_r = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: null_r,
                        constant: null_c,
                    },
                    line,
                );
                let is_null = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::Identical {
                        dst: is_null,
                        lhs: obj,
                        rhs: null_r,
                    },
                    line,
                );
                let jmp_null = self.emit_placeholder(
                    Instruction::JumpIfTrue {
                        cond: is_null,
                        target: 0,
                    },
                    line,
                );
                let spec_idx = self.compile_call_spec(args)?;
                let method = self.prog.add_const(Constant::Bytes(name.clone()));
                self.emit(
                    Instruction::CallMethod {
                        dst,
                        obj,
                        method,
                        call_spec: spec_idx,
                    },
                    line,
                );
                let jmp_end = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                let null_pc = self.current_pc();
                self.patch_jump(jmp_null, null_pc);
                self.emit(
                    Instruction::LoadConst {
                        dst,
                        constant: null_c,
                    },
                    line,
                );
                let end_pc = self.current_pc();
                self.patch_jump(jmp_end, end_pc);
                Ok(dst)
            }
            ExprKind::StaticPropertyFetch { class_name, name } => {
                let resolved = self.prog.resolve_class_name(class_name);
                let cname = self.prog.add_const(Constant::Bytes(resolved));
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::StaticPropGet {
                        dst,
                        class_name: cname,
                        prop,
                        quiet,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::StaticMethodCall {
                class_name,
                name,
                args,
            } => {
                let resolved = self.prog.resolve_class_name(class_name);
                let spec_idx = self.compile_call_spec(args)?;
                let cname = self.prog.add_const(Constant::Bytes(resolved));
                let method = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::CallStaticMethod {
                        dst,
                        class_name: cname,
                        method,
                        call_spec: spec_idx,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::ClassConstFetch { class_name, name } => {
                let resolved = self.prog.resolve_class_name(class_name);
                if name.eq_ignore_ascii_case(b"class")
                    && !resolved.eq_ignore_ascii_case(b"self")
                    && !resolved.eq_ignore_ascii_case(b"parent")
                    && !resolved.eq_ignore_ascii_case(b"static")
                {
                    let c = self.prog.add_const(Constant::Bytes(resolved));
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(Instruction::LoadConst { dst, constant: c }, line);
                    return Ok(dst);
                }
                let cname = self.prog.add_const(Constant::Bytes(resolved));
                let kname = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ClassConstGet {
                        dst,
                        class_name: cname,
                        name: kname,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Clone(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::CloneObj { dst, src }, line);
                Ok(dst)
            }
            ExprKind::InstanceOf {
                expr: inner,
                class_name,
            } => {
                let obj = self.compile_expr(inner)?;
                let resolved = self.prog.resolve_class_name(class_name);
                let cname = self.prog.add_const(Constant::Bytes(resolved));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::InstanceOf {
                        dst,
                        obj,
                        class_name: cname,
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
                    UnaryOp::BitNot => Instruction::BitNot { dst, src },
                };
                self.emit(instr, line);
                Ok(dst)
            }
            ExprKind::Cast { kind, expr: inner } => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg(expr.span)?;
                let instr = match kind {
                    CastKind::Int => Instruction::CastInt { dst, src },
                    CastKind::Float => Instruction::CastFloat { dst, src },
                    CastKind::String => Instruction::CastString { dst, src },
                    CastKind::Bool => Instruction::CastBool { dst, src },
                    CastKind::Array => Instruction::CastArray { dst, src },
                    CastKind::Object => Instruction::CastObject { dst, src },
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
                LValue::Property { object, name } => {
                    let obj = self.compile_expr(object)?;
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropUpdate {
                            dst,
                            obj,
                            prop,
                            inc: *inc,
                            pre: *pre,
                        },
                        line,
                    );
                    Ok(dst)
                }
                LValue::PropertyIndex {
                    object, name, keys, ..
                } => {
                    let obj = self.compile_expr(object)?;
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                    let mut cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropGet {
                            dst: cur,
                            obj,
                            prop,
                            quiet: false,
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
                    let one_c = self.prog.add_const(Constant::Int(1));
                    let one = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::LoadConst {
                            dst: one,
                            constant: one_c,
                        },
                        line,
                    );
                    let next = self.alloc_reg(expr.span)?;
                    let op = if *inc { BinaryOp::Add } else { BinaryOp::Sub };
                    self.emit(binary_instr(op, next, cur, one), line);
                    let stored = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropPathAssign {
                            dst: stored,
                            obj,
                            prop,
                            key_start,
                            key_count,
                            append: false,
                            val: next,
                        },
                        line,
                    );
                    Ok(if *pre { stored } else { cur })
                }
                LValue::StaticProperty { class_name, name } => {
                    let resolved = self.prog.resolve_class_name(class_name);
                    let cname = self.prog.add_const(Constant::Bytes(resolved));
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::StaticPropGet {
                            dst: cur,
                            class_name: cname,
                            prop,
                            quiet: false,
                        },
                        line,
                    );
                    let one = self.prog.add_const(Constant::Int(1));
                    let one_r = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::LoadConst {
                            dst: one_r,
                            constant: one,
                        },
                        line,
                    );
                    let next = self.alloc_reg(expr.span)?;
                    self.emit(
                        if *inc {
                            Instruction::Add {
                                dst: next,
                                lhs: cur,
                                rhs: one_r,
                            }
                        } else {
                            Instruction::Sub {
                                dst: next,
                                lhs: cur,
                                rhs: one_r,
                            }
                        },
                        line,
                    );
                    let out = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::StaticPropSet {
                            dst: out,
                            class_name: cname,
                            prop,
                            val: next,
                        },
                        line,
                    );
                    Ok(if *pre { out } else { cur })
                }
            },
            ExprKind::Binary { .. } => self.compile_binary_chain(expr),
            ExprKind::Logical { op, lhs, rhs } => {
                let dst = self.alloc_reg(expr.span)?;
                let lreg = self.compile_expr(lhs)?;
                if *op == LogicalOp::Xor {
                    let lb = self.alloc_reg(lhs.span)?;
                    self.emit(Instruction::ToBool { dst: lb, src: lreg }, line);
                    let rreg = self.compile_expr(rhs)?;
                    let rb = self.alloc_reg(rhs.span)?;
                    self.emit(
                        Instruction::ToBool { dst: rb, src: rreg },
                        self.line(rhs.span),
                    );
                    self.emit(
                        Instruction::NotIdentical {
                            dst,
                            lhs: lb,
                            rhs: rb,
                        },
                        line,
                    );
                    return Ok(dst);
                }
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
                    LogicalOp::Xor => unreachable!(),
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
            ExprKind::Coalesce { lhs, rhs } => {
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::PushSuppress, line);
                let l_reg = self.compile_quiet(lhs)?;
                self.emit(Instruction::PopSuppress, line);
                let null_c = self.prog.add_const(Constant::Null);
                let null_r = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: null_r,
                        constant: null_c,
                    },
                    line,
                );
                let not_null = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::NotIdentical {
                        dst: not_null,
                        lhs: l_reg,
                        rhs: null_r,
                    },
                    line,
                );
                self.emit(Instruction::Move { dst, src: l_reg }, line);
                let jmp_done = self.emit_placeholder(
                    Instruction::JumpIfTrue {
                        cond: not_null,
                        target: 0,
                    },
                    line,
                );
                let r_reg = self.compile_expr(rhs)?;
                self.emit(Instruction::Move { dst, src: r_reg }, self.line(rhs.span));
                let end = self.current_pc();
                self.patch_jump(jmp_done, end);
                Ok(dst)
            }
            ExprKind::CoalesceAssign { target, value } => {
                // Desugar `$t ??= $v` cleanly via suppressed read + conditional assign.
                let read_expr = match target {
                    LValue::Var(n) => Expr {
                        kind: ExprKind::Variable(n.clone()),
                        span: expr.span,
                    },
                    LValue::Property { object, name } => Expr {
                        kind: ExprKind::PropertyFetch {
                            object: object.clone(),
                            name: name.clone(),
                        },
                        span: expr.span,
                    },
                    LValue::PropertyIndex {
                        object, name, keys, ..
                    } => {
                        let mut cur = Expr {
                            kind: ExprKind::PropertyFetch {
                                object: object.clone(),
                                name: name.clone(),
                            },
                            span: expr.span,
                        };
                        for k in keys {
                            cur = Expr {
                                kind: ExprKind::Index {
                                    target: Box::new(cur),
                                    key: Some(Box::new(k.clone())),
                                },
                                span: expr.span,
                            };
                        }
                        cur
                    }
                    LValue::StaticProperty { class_name, name } => Expr {
                        kind: ExprKind::StaticPropertyFetch {
                            class_name: class_name.clone(),
                            name: name.clone(),
                        },
                        span: expr.span,
                    },
                    LValue::Index { base, keys, .. } => {
                        let mut cur = Expr {
                            kind: ExprKind::Variable(base.clone()),
                            span: expr.span,
                        };
                        for k in keys {
                            cur = Expr {
                                kind: ExprKind::Index {
                                    target: Box::new(cur),
                                    key: Some(Box::new(k.clone())),
                                },
                                span: expr.span,
                            };
                        }
                        cur
                    }
                };
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::PushSuppress, line);
                let cur_reg = self.compile_quiet(&read_expr)?;
                self.emit(Instruction::PopSuppress, line);
                let null_c = self.prog.add_const(Constant::Null);
                let null_r = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: null_r,
                        constant: null_c,
                    },
                    line,
                );
                let not_null = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::NotIdentical {
                        dst: not_null,
                        lhs: cur_reg,
                        rhs: null_r,
                    },
                    line,
                );
                self.emit(Instruction::Move { dst, src: cur_reg }, line);
                let jmp_done = self.emit_placeholder(
                    Instruction::JumpIfTrue {
                        cond: not_null,
                        target: 0,
                    },
                    line,
                );
                let assign_expr = Expr {
                    kind: ExprKind::Assign {
                        target: target.clone(),
                        value: value.clone(),
                    },
                    span: expr.span,
                };
                let assigned = self.compile_expr(&assign_expr)?;
                self.emit(Instruction::Move { dst, src: assigned }, line);
                let end = self.current_pc();
                self.patch_jump(jmp_done, end);
                Ok(dst)
            }
            ExprKind::Match { subject, arms } => {
                let dst = self.alloc_reg(expr.span)?;
                let subj_reg = self.compile_expr(subject)?;
                let mut arm_jumps: Vec<(usize, Vec<usize>)> = Vec::new();
                let mut default_idx: Option<usize> = None;

                for (idx, arm) in arms.iter().enumerate() {
                    if let Some(conds) = &arm.conds {
                        let mut jmps = Vec::new();
                        for cond in conds {
                            let c_reg = self.compile_expr(cond)?;
                            let cmp = self.alloc_reg(cond.span)?;
                            self.emit(
                                Instruction::Identical {
                                    dst: cmp,
                                    lhs: subj_reg,
                                    rhs: c_reg,
                                },
                                self.line(cond.span),
                            );
                            jmps.push(self.emit_placeholder(
                                Instruction::JumpIfTrue {
                                    cond: cmp,
                                    target: 0,
                                },
                                self.line(cond.span),
                            ));
                        }
                        arm_jumps.push((idx, jmps));
                    } else {
                        default_idx = Some(idx);
                    }
                }

                let default_jmp = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
                let mut end_jumps = Vec::new();
                let mut arm_starts = Vec::with_capacity(arms.len());
                for arm in arms {
                    arm_starts.push(self.current_pc());
                    let body_reg = self.compile_expr(&arm.body)?;
                    self.emit(
                        Instruction::Move { dst, src: body_reg },
                        self.line(arm.body.span),
                    );
                    end_jumps.push(self.emit_placeholder(Instruction::Jump { target: 0 }, line));
                }

                if let Some(d_idx) = default_idx {
                    self.patch_jump(default_jmp, arm_starts[d_idx]);
                } else {
                    let unhandled_pc = self.current_pc();
                    self.patch_jump(default_jmp, unhandled_pc);
                    let msg_c = self
                        .prog
                        .add_const(Constant::Bytes(b"Unhandled match case".to_vec()));
                    let msg_r = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::LoadConst {
                            dst: msg_r,
                            constant: msg_c,
                        },
                        line,
                    );
                    let spec_idx = self.call_specs.len() as u32;
                    self.call_specs.push(CallSpec {
                        args: vec![CallArg {
                            name: None,
                            reg: msg_r,
                            ref_slot: None,
                            unpack: false,
                        }],
                    });
                    let exc_name = self
                        .prog
                        .add_const(Constant::Bytes(b"UnhandledMatchError".to_vec()));
                    let exc_r = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::NewObject {
                            dst: exc_r,
                            class_name: Some(exc_name),
                            class_reg: None,
                            call_spec: spec_idx,
                        },
                        line,
                    );
                    self.emit(Instruction::Throw { src: exc_r }, line);
                }

                let end_pc = self.current_pc();
                for (idx, jmps) in arm_jumps {
                    for j in jmps {
                        self.patch_jump(j, arm_starts[idx]);
                    }
                }
                for j in end_jumps {
                    self.patch_jump(j, end_pc);
                }
                Ok(dst)
            }
            ExprKind::ArrowFunction {
                is_static,
                params,
                return_type,
                expr: body_expr,
            } => {
                let has_this = !is_static && self.this_slot.is_some();
                let param_set: HashSet<Vec<u8>> = params.iter().map(|p| p.name.clone()).collect();
                let mut free_vars = Vec::new();
                collect_free_vars(body_expr, &param_set, &mut free_vars);
                let mut uses = Vec::new();
                let mut bindings = Vec::new();
                for vname in free_vars {
                    if let Some(&src_slot) = self.vars.get(&vname) {
                        uses.push(ClosureUse {
                            name: vname,
                            by_ref: false,
                        });
                        bindings.push(CaptureBinding {
                            src_slot,
                            by_ref: false,
                        });
                    }
                }
                let capture_spec = self.capture_bindings.len() as u32;
                self.capture_bindings.push(bindings);

                let ret_stmt = Stmt {
                    kind: StmtKind::Return(Some((**body_expr).clone())),
                    span: body_expr.span,
                };
                let func_id = self.prog.compile_function(
                    CLOSURE.to_vec(),
                    params,
                    &uses,
                    return_type.clone(),
                    &[ret_stmt],
                    has_this,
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
            ExprKind::Assign { target, value } => {
                let val_reg = self.compile_expr(value)?;
                self.compile_lvalue_assign(target, val_reg, expr.span)
            }
            ExprKind::DestructAssign { items, value } => {
                let src_reg = self.compile_expr(value)?;
                self.compile_destruct_assign(items, src_reg, expr.span)?;
                Ok(src_reg)
            }
            ExprKind::EmptySlot => Err(Diagnostic::parse_error(
                "Cannot use empty array elements in arrays",
                self.prog.source.path().to_path_buf(),
                self.prog.source.line_col(expr.span.start),
            )),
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
                    _ => {
                        return Err(Diagnostic::compile_error(
                            "Unsupported reference source",
                            self.prog.source.path().to_path_buf(),
                            self.prog.source.line_col(expr.span.start),
                        ));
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
                LValue::Property { object, name } => {
                    let obj = self.compile_expr(object)?;
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropGet {
                            dst: cur,
                            obj,
                            prop,
                            quiet: false,
                        },
                        line,
                    );
                    let rhs = self.compile_expr(value)?;
                    let res = self.alloc_reg(expr.span)?;
                    self.emit(binary_instr(*op, res, cur, rhs), line);
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropSet {
                            dst,
                            obj,
                            prop,
                            val: res,
                        },
                        line,
                    );
                    Ok(dst)
                }
                LValue::PropertyIndex {
                    object, name, keys, ..
                } => {
                    let obj = self.compile_expr(object)?;
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                    let mut cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::PropGet {
                            dst: cur,
                            obj,
                            prop,
                            quiet: false,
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
                        Instruction::PropPathAssign {
                            dst,
                            obj,
                            prop,
                            key_start,
                            key_count,
                            append: false,
                            val: res,
                        },
                        line,
                    );
                    Ok(dst)
                }
                LValue::StaticProperty { class_name, name } => {
                    let resolved = self.prog.resolve_class_name(class_name);
                    let cname = self.prog.add_const(Constant::Bytes(resolved));
                    let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                    let cur = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::StaticPropGet {
                            dst: cur,
                            class_name: cname,
                            prop,
                            quiet: false,
                        },
                        line,
                    );
                    let rhs = self.compile_expr(value)?;
                    let res = self.alloc_reg(expr.span)?;
                    self.emit(binary_instr(*op, res, cur, rhs), line);
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::StaticPropSet {
                            dst,
                            class_name: cname,
                            prop,
                            val: res,
                        },
                        line,
                    );
                    Ok(dst)
                }
            },
            ExprKind::Call {
                callee: CallTarget::Named(name),
                args,
            } if args.len() == 1
                && name
                    .rsplit(|b| *b == b'\\')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(b"eval")) =>
            {
                let path = self.compile_expr(&args[0].value)?;
                let dst = self.alloc_reg(expr.span)?;
                let kind = IncludeKind::Eval;
                self.emit(Instruction::IncludeFile { dst, path, kind }, line);
                Ok(dst)
            }
            ExprKind::Call { callee, args } => {
                let spec_idx = self.compile_call_spec(args)?;
                let dst = self.alloc_reg(expr.span)?;
                match callee {
                    CallTarget::Named(name) => {
                        let clean = name.strip_prefix(b"\\").unwrap_or(name).to_vec();
                        let name_const = self.prog.add_const(Constant::Bytes(clean));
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
                is_static,
                params,
                uses,
                return_type,
                body,
            } => {
                let has_this = !is_static && self.this_slot.is_some();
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
                    CLOSURE.to_vec(),
                    params,
                    uses,
                    return_type.clone(),
                    body,
                    has_this,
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
            ExprKind::New { class_target, args } => {
                let (class_name, class_reg) = match class_target {
                    NewTarget::Named(name) => {
                        let resolved = self.prog.resolve_class_name(name);
                        (Some(self.prog.add_const(Constant::Bytes(resolved))), None)
                    }
                    NewTarget::Expr(e) => (None, Some(self.compile_expr(e)?)),
                };
                let call_spec = self.compile_call_spec(args)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::NewObject {
                        dst,
                        class_name,
                        class_reg,
                        call_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Yield { key, val } => {
                self.is_generator = true;
                let k = match key {
                    Some(e) => Some(self.compile_expr(e)?),
                    None => None,
                };
                let v = match val {
                    Some(e) => Some(self.compile_expr(e)?),
                    None => None,
                };
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::Yield {
                        dst,
                        key: k,
                        val: v,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Include { kind, path } => {
                let path_reg = self.compile_expr(path)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::IncludeFile {
                        dst,
                        path: path_reg,
                        kind: *kind,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Isset(targets) => {
                let dst = self.alloc_reg(expr.span)?;
                let t = self.prog.add_const(Constant::Bool(true));
                self.emit(Instruction::LoadConst { dst, constant: t }, line);
                let mut false_jumps = Vec::new();
                for target in targets {
                    let cur = self.alloc_reg(expr.span)?;
                    match target {
                        LValue::Var(name) => {
                            let slot = self.var_reg(name, expr.span)?;
                            self.emit(Instruction::IssetVar { dst: cur, slot }, line);
                        }
                        LValue::Index { base, keys, .. } => {
                            let base_slot = self.var_reg(base, expr.span)?;
                            let (key_start, key_count) = self.compile_key_chain(keys, expr.span)?;
                            self.emit(
                                Instruction::IssetArrayPath {
                                    dst: cur,
                                    base_slot,
                                    key_start,
                                    key_count,
                                },
                                line,
                            );
                        }
                        LValue::Property { object, name } => {
                            self.emit(Instruction::PushSuppress, line);
                            let obj = self.compile_quiet(object)?;
                            let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                            let val = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::PropGet {
                                    dst: val,
                                    obj,
                                    prop,
                                    quiet: true,
                                },
                                line,
                            );
                            self.emit(Instruction::PopSuppress, line);
                            let null_c = self.prog.add_const(Constant::Null);
                            let null_r = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::LoadConst {
                                    dst: null_r,
                                    constant: null_c,
                                },
                                line,
                            );
                            self.emit(
                                Instruction::NotIdentical {
                                    dst: cur,
                                    lhs: val,
                                    rhs: null_r,
                                },
                                line,
                            );
                        }
                        LValue::PropertyIndex {
                            object, name, keys, ..
                        } => {
                            self.emit(Instruction::PushSuppress, line);
                            let obj = self.compile_quiet(object)?;
                            let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                            let mut val = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::PropGet {
                                    dst: val,
                                    obj,
                                    prop,
                                    quiet: true,
                                },
                                line,
                            );
                            for k in keys {
                                let kr = self.compile_quiet(k)?;
                                let next = self.alloc_reg(expr.span)?;
                                self.emit(
                                    Instruction::ArrayGet {
                                        dst: next,
                                        arr: val,
                                        key: kr,
                                    },
                                    line,
                                );
                                val = next;
                            }
                            self.emit(Instruction::PopSuppress, line);
                            let null_c = self.prog.add_const(Constant::Null);
                            let null_r = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::LoadConst {
                                    dst: null_r,
                                    constant: null_c,
                                },
                                line,
                            );
                            self.emit(
                                Instruction::NotIdentical {
                                    dst: cur,
                                    lhs: val,
                                    rhs: null_r,
                                },
                                line,
                            );
                        }
                        LValue::StaticProperty { class_name, name } => {
                            let resolved = self.prog.resolve_class_name(class_name);
                            let cname = self.prog.add_const(Constant::Bytes(resolved));
                            let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                            let val = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::StaticPropGet {
                                    dst: val,
                                    class_name: cname,
                                    prop,
                                    quiet: true,
                                },
                                line,
                            );
                            let null_c = self.prog.add_const(Constant::Null);
                            let null_r = self.alloc_reg(expr.span)?;
                            self.emit(
                                Instruction::LoadConst {
                                    dst: null_r,
                                    constant: null_c,
                                },
                                line,
                            );
                            self.emit(
                                Instruction::NotIdentical {
                                    dst: cur,
                                    lhs: val,
                                    rhs: null_r,
                                },
                                line,
                            );
                        }
                    }
                    self.emit(Instruction::Move { dst, src: cur }, line);
                    false_jumps.push(self.emit_placeholder(
                        Instruction::JumpIfFalse {
                            cond: dst,
                            target: 0,
                        },
                        line,
                    ));
                }
                let end = self.current_pc();
                for j in false_jumps {
                    self.patch_jump(j, end);
                }
                Ok(dst)
            }
            ExprKind::Empty(inner) => {
                let dst = self.alloc_reg(expr.span)?;
                if let ExprKind::Variable(name) = &inner.kind {
                    let slot = self.var_reg(name, inner.span)?;
                    self.emit(Instruction::EmptyVar { dst, slot }, line);
                } else {
                    self.emit(Instruction::PushSuppress, line);
                    let r = self.compile_quiet(inner)?;
                    self.emit(Instruction::PopSuppress, line);
                    self.emit(Instruction::Not { dst, src: r }, line);
                }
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
        // Key registers must be contiguous, so they cannot come from the free list.
        let start = Reg(self.next_reg);
        let line = self.line(span);
        for src in evaluated {
            let dst = self.alloc_raw_reg(span)?;
            self.stmt_temps.push(dst);
            self.emit(Instruction::Move { dst, src }, line);
        }
        Ok((start, keys.len() as u32))
    }

    fn compile_lvalue_assign(
        &mut self,
        target: &LValue,
        val_reg: Reg,
        span: Span,
    ) -> Result<Reg, Diagnostic> {
        let line = self.line(span);
        match target {
            LValue::Var(name) => {
                let slot = self.var_reg(name, span)?;
                let dst = self.alloc_reg(span)?;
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
                let base_slot = self.var_reg(base, span)?;
                let (key_start, key_count) = self.compile_key_chain(keys, span)?;
                let dst = self.alloc_reg(span)?;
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
            LValue::Property { object, name } => {
                let obj = self.compile_expr(object)?;
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(span)?;
                self.emit(
                    Instruction::PropSet {
                        dst,
                        obj,
                        prop,
                        val: val_reg,
                    },
                    line,
                );
                Ok(dst)
            }
            LValue::PropertyIndex {
                object,
                name,
                keys,
                append,
            } => {
                let obj = self.compile_expr(object)?;
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                let (key_start, key_count) = self.compile_key_chain(keys, span)?;
                let dst = self.alloc_reg(span)?;
                self.emit(
                    Instruction::PropPathAssign {
                        dst,
                        obj,
                        prop,
                        key_start,
                        key_count,
                        append: *append,
                        val: val_reg,
                    },
                    line,
                );
                Ok(dst)
            }
            LValue::StaticProperty { class_name, name } => {
                let resolved = self.prog.resolve_class_name(class_name);
                let cname = self.prog.add_const(Constant::Bytes(resolved));
                let prop = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(span)?;
                self.emit(
                    Instruction::StaticPropSet {
                        dst,
                        class_name: cname,
                        prop,
                        val: val_reg,
                    },
                    line,
                );
                Ok(dst)
            }
        }
    }

    fn compile_destruct_assign(
        &mut self,
        items: &[Option<DestructItem>],
        src_reg: Reg,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let line = self.line(span);
        for (idx, item) in items.iter().enumerate() {
            let Some(item) = item else {
                continue;
            };
            let key_reg = match &item.key {
                Some(kexpr) => self.compile_expr(kexpr)?,
                None => {
                    let kc = self.prog.add_const(Constant::Int(idx as i64));
                    let kr = self.alloc_reg(span)?;
                    self.emit(
                        Instruction::LoadConst {
                            dst: kr,
                            constant: kc,
                        },
                        line,
                    );
                    kr
                }
            };
            let elem_reg = self.alloc_reg(span)?;
            self.emit(
                Instruction::ArrayGet {
                    dst: elem_reg,
                    arr: src_reg,
                    key: key_reg,
                },
                line,
            );
            match &item.target {
                DestructTarget::LValue(lv) => {
                    let _ = self.compile_lvalue_assign(lv, elem_reg, span)?;
                }
                DestructTarget::Nested(sub) => {
                    self.compile_destruct_assign(sub, elem_reg, span)?;
                }
            }
        }
        Ok(())
    }

    fn compile_call_spec(&mut self, args: &[CallArgExpr]) -> Result<u32, Diagnostic> {
        let mut compiled = Vec::with_capacity(args.len());
        for a in args {
            let ref_slot = if a.unpack {
                None
            } else {
                match &a.value.kind {
                    ExprKind::Variable(v) => Some(self.var_reg(v, a.value.span)?),
                    _ => None,
                }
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
                unpack: a.unpack,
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
        let reg = self.alloc_raw_reg(span)?;
        self.vars.insert(name.to_vec(), reg);
        Ok(reg)
    }

    fn alloc_raw_reg(&mut self, span: Span) -> Result<Reg, Diagnostic> {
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

    fn alloc_reg(&mut self, span: Span) -> Result<Reg, Diagnostic> {
        let reg = match self.free_temps.pop() {
            Some(reg) => reg,
            None => self.alloc_raw_reg(span)?,
        };
        self.stmt_temps.push(reg);
        Ok(reg)
    }

    fn release_temps_since(&mut self, mark: usize, line: u32) {
        let temps: Vec<Reg> = self.stmt_temps.drain(mark..).collect();
        for reg in temps {
            self.emit(Instruction::UnsetVar { slot: reg }, line);
            self.free_temps.push(reg);
        }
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
            | Instruction::JumpFinally { target: t, .. }
            | Instruction::BindStatic { target: t, .. }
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
        BinaryOp::Pow => Instruction::Pow { dst, lhs, rhs },
        BinaryOp::BitAnd => Instruction::BitAnd { dst, lhs, rhs },
        BinaryOp::BitOr => Instruction::BitOr { dst, lhs, rhs },
        BinaryOp::BitXor => Instruction::BitXor { dst, lhs, rhs },
        BinaryOp::ShiftLeft => Instruction::ShiftLeft { dst, lhs, rhs },
        BinaryOp::ShiftRight => Instruction::ShiftRight { dst, lhs, rhs },
        BinaryOp::Spaceship => Instruction::Spaceship { dst, lhs, rhs },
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

fn collect_free_vars(expr: &Expr, bound: &HashSet<Vec<u8>>, out: &mut Vec<Vec<u8>>) {
    match &expr.kind {
        ExprKind::Variable(name) => {
            if name != b"this" && !bound.contains(name) && !out.contains(name) {
                out.push(name.clone());
            }
        }
        ExprKind::Array(items) => {
            for item in items {
                if let Some(k) = &item.key {
                    collect_free_vars(k, bound, out);
                }
                collect_free_vars(&item.value, bound, out);
            }
        }
        ExprKind::Index { target, key } => {
            collect_free_vars(target, bound, out);
            if let Some(k) = key {
                collect_free_vars(k, bound, out);
            }
        }
        ExprKind::PropertyFetch { object, .. } | ExprKind::NullsafePropertyFetch { object, .. } => {
            collect_free_vars(object, bound, out);
        }
        ExprKind::MethodCall { object, args, .. }
        | ExprKind::NullsafeMethodCall { object, args, .. } => {
            collect_free_vars(object, bound, out);
            for a in args {
                collect_free_vars(&a.value, bound, out);
            }
        }
        ExprKind::StaticMethodCall { args, .. } => {
            for a in args {
                collect_free_vars(&a.value, bound, out);
            }
        }
        ExprKind::Clone(inner)
        | ExprKind::InstanceOf { expr: inner, .. }
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Empty(inner)
        | ExprKind::ErrorSuppress(inner)
        | ExprKind::Include { path: inner, .. } => collect_free_vars(inner, bound, out),
        ExprKind::Exit(Some(e)) => collect_free_vars(e, bound, out),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Logical { lhs, rhs, .. }
        | ExprKind::Coalesce { lhs, rhs } => {
            collect_free_vars(lhs, bound, out);
            collect_free_vars(rhs, bound, out);
        }
        ExprKind::Ternary {
            cond,
            then_expr,
            else_expr,
        } => {
            collect_free_vars(cond, bound, out);
            collect_free_vars(then_expr, bound, out);
            collect_free_vars(else_expr, bound, out);
        }
        ExprKind::Match { subject, arms } => {
            collect_free_vars(subject, bound, out);
            for arm in arms {
                if let Some(cs) = &arm.conds {
                    for c in cs {
                        collect_free_vars(c, bound, out);
                    }
                }
                collect_free_vars(&arm.body, bound, out);
            }
        }
        ExprKind::Call { callee, args } => {
            if let CallTarget::Expr(e) = callee {
                collect_free_vars(e, bound, out);
            }
            for a in args {
                collect_free_vars(&a.value, bound, out);
            }
        }
        ExprKind::New { class_target, args } => {
            if let NewTarget::Expr(e) = class_target {
                collect_free_vars(e, bound, out);
            }
            for a in args {
                collect_free_vars(&a.value, bound, out);
            }
        }
        ExprKind::Assign { target, value }
        | ExprKind::CompoundAssign { target, value, .. }
        | ExprKind::CoalesceAssign { target, value } => {
            collect_lvalue_vars(target, bound, out);
            collect_free_vars(value, bound, out);
        }
        ExprKind::DestructAssign { items, value } => {
            collect_destruct_vars(items, bound, out);
            collect_free_vars(value, bound, out);
        }
        ExprKind::Update { target, .. } => collect_lvalue_vars(target, bound, out),
        ExprKind::Isset(targets) => {
            for t in targets {
                collect_lvalue_vars(t, bound, out);
            }
        }
        ExprKind::ArrowFunction { params, expr, .. } => {
            let mut inner_bound = bound.clone();
            for p in params {
                inner_bound.insert(p.name.clone());
            }
            collect_free_vars(expr, &inner_bound, out);
        }
        _ => {}
    }
}

fn collect_lvalue_vars(lv: &LValue, bound: &HashSet<Vec<u8>>, out: &mut Vec<Vec<u8>>) {
    match lv {
        LValue::Var(name) => {
            if name != b"this" && !bound.contains(name) && !out.contains(name) {
                out.push(name.clone());
            }
        }
        LValue::Index { base, keys, .. } => {
            if base != b"this" && !bound.contains(base) && !out.contains(base) {
                out.push(base.clone());
            }
            for k in keys {
                collect_free_vars(k, bound, out);
            }
        }
        LValue::Property { object, .. } => collect_free_vars(object, bound, out),
        LValue::PropertyIndex { object, keys, .. } => {
            collect_free_vars(object, bound, out);
            for k in keys {
                collect_free_vars(k, bound, out);
            }
        }
        LValue::StaticProperty { .. } => {}
    }
}

fn collect_destruct_vars(
    items: &[Option<DestructItem>],
    bound: &HashSet<Vec<u8>>,
    out: &mut Vec<Vec<u8>>,
) {
    for item in items.iter().flatten() {
        if let Some(k) = &item.key {
            collect_free_vars(k, bound, out);
        }
        match &item.target {
            DestructTarget::LValue(lv) => collect_lvalue_vars(lv, bound, out),
            DestructTarget::Nested(sub) => collect_destruct_vars(sub, bound, out),
        }
    }
}
