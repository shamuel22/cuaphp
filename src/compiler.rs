use std::collections::{HashMap, HashSet};

use crate::bytecode::{
    AttributeSpec, CallArg, CallSpec, CalleeRef, CaptureBinding, CaptureSpec, CatchClause,
    ClassBlueprint, ClassConstSpec, ClassKind, ConstId, Constant, EnumCaseSpec, ExceptionRegion,
    FetchMode, FnName, FuncId, FunctionChunk, IncludeKind, Instruction, MAX_REGISTERS, MethodSpec,
    NameRef, ParamSpec, Program, PropertySpec, Reg, TypeHint, Visibility, verify_program,
};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    self, AttributeDecl, BinaryOp, CallArgExpr, CallTarget, CastKind, ClassDecl, ClosureUse,
    DestructItem, DestructTarget, Expr, ExprKind, LValue, LogicalOp, Name, NewTarget, Param, Stmt,
    StmtKind, TraitRule, UnaryOp, UseKind,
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
        fn_aliases: HashMap::new(),
        const_aliases: HashMap::new(),
        fn_scope: Vec::new(),
        class_scope: Vec::new(),
        hoisted_functions: Vec::new(),
        hoisted_classes: Vec::new(),
        halt_offset: None,
        deprecations: Vec::new(),
    };

    state
        .functions
        .push(empty_chunk(b"__main".to_vec(), None, ast.strict_types));

    let mut main_fn = FnCompiler::new(&mut state, b"__main".to_vec(), None, false);
    main_fn.is_main = true;
    for stmt in &ast.statements {
        main_fn.compile_stmt(stmt)?;
    }
    let end_line = source.line_col(source.bytes().len()).line;
    main_fn.emit(Instruction::Halt, end_line);
    main_fn.resolve_gotos()?;
    let main_chunk = main_fn.finish_chunk();
    state.functions[0] = main_chunk;

    let program = Program {
        source_path: Some(source.path().to_path_buf()),
        constants: state.constants,
        functions: state.functions,
        classes: state.classes,
        hoisted_functions: state.hoisted_functions,
        hoisted_classes: state.hoisted_classes,
        halt_offset: state.halt_offset,
        deprecations: state.deprecations,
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
        superglobal_slots: Vec::new(),
        argv_slot: None,
        argc_slot: None,
        instructions: Vec::new(),
        line_map: Vec::new(),
        register_count: 0,
        call_specs: Vec::new(),
        fn_names: Vec::new(),
        capture_bindings: Vec::new(),
        exception_regions: Vec::new(),
        static_count: 0,
        line: 0,
        keeps_extra_args: false,
    }
}

/// Name given to anonymous functions until [`ProgramCompiler::closure_name`] locates them.
const CLOSURE: &[u8] = b"{closure}";

/// Name of the function holding a constant expression.
const CONST_EXPR: &[u8] = b"[constant expression]";

/// Class whose members are being compiled.
struct ClassScope {
    name: Vec<u8>,
    is_trait: bool,
}

struct ProgramCompiler<'a> {
    source: &'a SourceFile,
    constants: Vec<Constant>,
    functions: Vec<FunctionChunk>,
    classes: Vec<ClassBlueprint>,
    strict_types: bool,
    current_namespace: Option<Vec<u8>>,
    use_aliases: HashMap<Vec<u8>, Vec<u8>>,
    fn_aliases: HashMap<Vec<u8>, Vec<u8>>,
    const_aliases: HashMap<Vec<u8>, Vec<u8>>,
    class_scope: Vec<ClassScope>,
    hoisted_functions: Vec<FuncId>,
    hoisted_classes: Vec<u32>,
    halt_offset: Option<usize>,
    deprecations: Vec<(u32, Vec<u8>)>,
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

    fn in_namespace(&self, raw: &[u8]) -> Vec<u8> {
        match &self.current_namespace {
            Some(ns) if !ns.is_empty() => [ns.as_slice(), b"\\", raw].concat(),
            _ => raw.to_vec(),
        }
    }

    /// Resolve an absolute, namespace-relative or qualified name; `None` if unqualified.
    fn resolve_qualified(&self, raw: &[u8]) -> Option<Vec<u8>> {
        if let Some(abs) = raw.strip_prefix(b"\\") {
            return Some(abs.to_vec());
        }
        let pos = raw.iter().position(|&b| b == b'\\')?;
        if raw[..pos].eq_ignore_ascii_case(b"namespace") {
            return Some(self.in_namespace(&raw[pos + 1..]));
        }
        Some(
            match self.use_aliases.get(&raw[..pos].to_ascii_lowercase()) {
                Some(target) => [target.as_slice(), &raw[pos..]].concat(),
                None => self.in_namespace(raw),
            },
        )
    }

    fn resolve_class_name(&self, raw: &[u8]) -> Vec<u8> {
        if raw.eq_ignore_ascii_case(b"self")
            || raw.eq_ignore_ascii_case(b"parent")
            || raw.eq_ignore_ascii_case(b"static")
        {
            return raw.to_vec();
        }
        if let Some(name) = self.resolve_qualified(raw) {
            return name;
        }
        match self.use_aliases.get(&raw.to_ascii_lowercase()) {
            Some(target) => target.clone(),
            None => self.in_namespace(raw),
        }
    }

    /// Fully qualified function name, plus the global one an unqualified name may also mean.
    fn resolve_fn_name(&self, raw: &[u8]) -> FnName {
        let lower = raw.to_ascii_lowercase();
        let (full, fallback) = match self.resolve_qualified(raw) {
            Some(name) => (name, None),
            None => match self.fn_aliases.get(&lower) {
                Some(target) => (target.clone(), None),
                None => {
                    let full = self.in_namespace(raw);
                    let fallback = (full.len() != raw.len()).then_some(lower);
                    (full, fallback)
                }
            },
        };
        FnName {
            lower: full.to_ascii_lowercase(),
            display: full,
            fallback,
        }
    }

    fn resolve_const_name(&self, raw: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
        if let Some(name) = self.resolve_qualified(raw) {
            return (name, None);
        }
        if let Some(target) = self.const_aliases.get(raw) {
            return (target.clone(), None);
        }
        let full = self.in_namespace(raw);
        let fallback = (full.len() != raw.len()).then(|| raw.to_vec());
        (full, fallback)
    }

    /// `__CLASS__` and friends. `None` if `name` is an ordinary constant, or `__CLASS__` inside
    /// a trait, which is only known at run time.
    fn magic_constant(&self, name: &[u8]) -> Option<Constant> {
        let class = self.class_scope.last();
        let text = match name.to_ascii_uppercase().as_slice() {
            b"__CLASS__" => match class {
                Some(c) if c.is_trait => return None,
                Some(c) => c.name.clone(),
                None => Vec::new(),
            },
            b"__TRAIT__" => class
                .filter(|c| c.is_trait)
                .map(|c| c.name.clone())
                .unwrap_or_default(),
            b"__NAMESPACE__" => self.current_namespace.clone().unwrap_or_default(),
            b"__METHOD__" => self.fn_scope.last().cloned().unwrap_or_default(),
            b"__FUNCTION__" => {
                let full = self.fn_scope.last().map_or(b"".as_slice(), Vec::as_slice);
                let is_method = !full.starts_with(b"{closure");
                match full
                    .windows(2)
                    .position(|w| w == b"::")
                    .filter(|_| is_method)
                {
                    Some(pos) => full[pos + 2..].to_vec(),
                    None => full.to_vec(),
                }
            }
            b"__COMPILER_HALT_OFFSET__" => {
                return self.halt_offset.map(|n| Constant::Int(n as i64));
            }
            _ => return None,
        };
        Some(Constant::Bytes(text))
    }

    fn file_name(&self) -> Vec<u8> {
        self.source.path().as_os_str().as_encoded_bytes().to_vec()
    }

    fn dir_name(&self) -> Vec<u8> {
        let dir = self.source.path().parent();
        dir.map(|p| p.as_os_str().as_encoded_bytes().to_vec())
            .unwrap_or_default()
    }

    fn compile_error(&self, message: impl Into<String>, span: Span) -> Diagnostic {
        Diagnostic::compile_error(
            message,
            self.source.path().to_path_buf(),
            self.source.line_col(span.start),
        )
    }

    fn resolve_type_hint(&self, hint: &TypeHint) -> TypeHint {
        match hint {
            TypeHint::Named(n) => TypeHint::Named(self.resolve_class_name(n)),
            TypeHint::Nullable(sub) => TypeHint::Nullable(Box::new(self.resolve_type_hint(sub))),
            TypeHint::Union(parts) => {
                TypeHint::Union(parts.iter().map(|p| self.resolve_type_hint(p)).collect())
            }
            TypeHint::Intersection(parts) => {
                TypeHint::Intersection(parts.iter().map(|p| self.resolve_type_hint(p)).collect())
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
                args.push((arg.name.clone(), self.eval_const_expr(&arg.value)?));
            }
            out.push(AttributeSpec { name, args });
        }
        Ok(out)
    }

    /// Constant-pool entry for an expression: its value if it is known now, else a function
    /// computing it.
    fn eval_const_expr(&mut self, expr: &Expr) -> Result<ConstId, Diagnostic> {
        let c = match self.fold_const_expr(expr) {
            Some(c) => c,
            None => {
                let body = [Stmt {
                    kind: StmtKind::Return(Some(expr.clone())),
                    span: expr.span,
                }];
                // `__FUNCTION__` and closure names refer to the enclosing scope.
                let func = self.compile_function(
                    CONST_EXPR.to_vec(),
                    &[],
                    &[],
                    None,
                    &body,
                    false,
                    expr.span,
                )?;
                Constant::Thunk(func)
            }
        };
        Ok(self.add_const(c))
    }

    fn fold_const_expr(&self, expr: &Expr) -> Option<Constant> {
        Some(match &expr.kind {
            ExprKind::Null => Constant::Null,
            ExprKind::Bool(b) => Constant::Bool(*b),
            ExprKind::Int(n) => Constant::Int(*n),
            ExprKind::Float(f) => Constant::Float(*f),
            ExprKind::Bytes(b) => Constant::Bytes(b.clone()),
            ExprKind::MagicDir => Constant::Bytes(self.dir_name()),
            ExprKind::MagicFile => Constant::Bytes(self.file_name()),
            ExprKind::MagicLine(n) => Constant::Int(i64::from(*n)),
            ExprKind::ConstFetch(name) => self.magic_constant(name)?,
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    if item.by_ref || item.unpack {
                        return None;
                    }
                    let key = match &item.key {
                        Some(k) => match self.fold_const_expr(k)? {
                            // Anything else needs a check or a deprecation at run time.
                            k @ (Constant::Int(_) | Constant::Bytes(_)) => Some(k),
                            _ => return None,
                        },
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
                ExprKind::Int(n) => Constant::Int(n.checked_neg()?),
                ExprKind::Float(9_223_372_036_854_775_808.0) => return None,
                ExprKind::Float(f) => Constant::Float(-f),
                _ => return None,
            },
            _ => return None,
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
        let is_const_expr = name == CONST_EXPR;
        if !is_const_expr {
            self.fn_scope.push(name.clone());
        }
        let resolved_ret = return_type.as_ref().map(|h| self.resolve_type_hint(h));
        self.functions.push(empty_chunk(
            name.clone(),
            resolved_ret.clone(),
            self.strict_types,
        ));

        let mut param_specs = Vec::with_capacity(params.len());
        let mut capture_specs = Vec::with_capacity(uses.len());
        let mut fn_c = FnCompiler::new(self, name, resolved_ret, has_this);

        // Slots first: defaults may refer to earlier parameters' names only by accident.
        for p in params {
            fn_c.var_reg(&p.name, p.span)?;
        }
        let has_default = |p: &Param| p.default_expr.is_some() || p.variadic;
        for (index, p) in params.iter().enumerate() {
            let slot = fn_c.var_reg(&p.name, p.span)?;
            let default_const = match &p.default_expr {
                Some(e) => Some(fn_c.prog.eval_const_expr(e)?),
                None => None,
            };
            if let (Some(id), Some(e)) = (default_const, &p.default_expr)
                && let Constant::Thunk(_) = fn_c.prog.constants[id.0 as usize]
            {
                let line = fn_c.line(e.span);
                let skip = fn_c.emit_placeholder(Instruction::InitParam { slot, target: 0 }, line);
                let mark = fn_c.stmt_temps.len();
                let src = fn_c.compile_expr(e)?;
                fn_c.emit(Instruction::StoreVar { slot, src }, line);
                fn_c.release_temps_since(mark, line);
                let after = fn_c.current_pc();
                fn_c.patch_jump(skip, after);
            }
            // A default before a required parameter can never be used.
            let default_const = default_const.filter(|_| params[index..].iter().all(has_default));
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
                    let accepts_null = matches!(&resolved, TypeHint::Union(parts)
                        if parts.iter().any(|t| matches!(t, TypeHint::Null | TypeHint::Mixed)));
                    if !accepts_null {
                        let (function, param) = (fn_c.name.clone(), &p.name);
                        let message = [
                            &function[..],
                            b"(): Implicitly marking parameter $",
                            param,
                            b" as nullable is deprecated, the explicit nullable type must be \
                              used instead",
                        ]
                        .concat();
                        let line = fn_c.line(p.span);
                        fn_c.prog.deprecations.push((line, message));
                    }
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
        fn_c.resolve_gotos()?;
        let mut chunk = fn_c.finish_chunk();
        chunk.params = param_specs;
        chunk.captures = capture_specs;
        chunk.line = decl_line;
        if !is_const_expr {
            self.fn_scope.pop();
        }
        self.functions[func_id.0 as usize] = chunk;
        Ok(func_id)
    }

    fn compile_class_decl(&mut self, decl: &ClassDecl) -> Result<u32, Diagnostic> {
        let fqn = self.qualify_decl_name(&decl.name);
        self.compile_class(decl, fqn)
    }

    fn compile_class(&mut self, decl: &ClassDecl, fqn: Vec<u8>) -> Result<u32, Diagnostic> {
        self.class_scope.push(ClassScope {
            name: fqn.clone(),
            is_trait: decl.kind == ClassKind::Trait,
        });
        // Members do not see the names of functions around an anonymous class.
        let outer_fns = std::mem::take(&mut self.fn_scope);
        let result = self.compile_class_members(decl, fqn);
        self.fn_scope = outer_fns;
        self.class_scope.pop();
        result
    }

    fn compile_class_members(&mut self, decl: &ClassDecl, fqn: Vec<u8>) -> Result<u32, Diagnostic> {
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
        let trait_rules = decl
            .trait_rules
            .iter()
            .map(|r| match r {
                TraitRule::InsteadOf {
                    winner,
                    method,
                    losers,
                } => TraitRule::InsteadOf {
                    winner: self.resolve_class_name(winner),
                    method: method.to_ascii_lowercase(),
                    losers: losers.iter().map(|l| self.resolve_class_name(l)).collect(),
                },
                TraitRule::Alias {
                    origin,
                    method,
                    alias,
                    visibility,
                } => TraitRule::Alias {
                    origin: origin.as_ref().map(|o| self.resolve_class_name(o)),
                    method: method.to_ascii_lowercase(),
                    alias: alias.clone(),
                    visibility: *visibility,
                },
            })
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
                set_visibility: p.set_visibility,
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
                    if p.visibility.is_some() || p.set_visibility.is_some() || p.is_readonly {
                        let p_attrs = self.compile_attributes(&p.attributes)?;
                        properties.push(PropertySpec {
                            name: p.name.clone(),
                            visibility: p.visibility.unwrap_or(Visibility::Public),
                            set_visibility: p.set_visibility,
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
                                        name: Name::Static(p.name.clone()),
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
            line: self.source.line_col(decl.span.start).line,
            name: fqn,
            kind: decl.kind,
            is_readonly: decl.is_readonly,
            parent,
            interfaces,
            traits,
            trait_rules,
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
    /// Tells loops apart, for `goto`.
    id: u32,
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
    id: u32,
}

/// Where a label or `goto` stands: what is open around it.
struct JumpPoint {
    name: Vec<u8>,
    pc: usize,
    span: Span,
    loops: Vec<u32>,
    /// `finally` bodies.
    finally: Vec<u32>,
    foreach_depth: u32,
}

/// Runtime value class tracked per register during compilation to omit redundant `UnsetVar`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TempState {
    /// Holds `Value::Undefined` (freshly allocated, consumed by `take_temp`, or already unset).
    Empty,
    /// Only ever holds trivial scalars (`Null`, `Bool`, `Int`, `Float`) with no heap handle or
    /// string buffer.
    Scalar,
    /// May hold a heap handle (`Array`, `Object`, `Ref`, etc.) or `Bytes` string that must be
    /// released on statement end.
    Owned,
}

fn is_superglobal_name(name: &[u8]) -> bool {
    matches!(
        name,
        b"_GET"
            | b"_POST"
            | b"_SERVER"
            | b"_COOKIE"
            | b"_SESSION"
            | b"_ENV"
            | b"_REQUEST"
            | b"_FILES"
    )
}

fn unwrap_paren(mut expr: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    expr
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
    /// Per-register `(state, cfg_epoch)` used to omit `UnsetVar` on empty or scalar temporaries.
    reg_states: Vec<(TempState, u32)>,
    cfg_epoch: u32,
    loops: Vec<LoopContext>,
    finally_ctx: Vec<FinallyContext>,
    scopes: u32,
    labels: Vec<JumpPoint>,
    gotos: Vec<JumpPoint>,
    static_count: u32,
    /// Set immediately before compiling the operand of `isset` / `??` / `empty`.
    quiet_fetch: bool,
    /// Set immediately before compiling the target of a larger `->` / `[]` chain.
    chained: bool,
    /// Set immediately before compiling an expression whose value is not used.
    discard: bool,
    /// Per open chain, the jumps taken when a `?->` finds null.
    short_circuits: Vec<Vec<usize>>,
    is_main: bool,
    /// Statements around the current one, not counting blocks and namespaces.
    nesting: u32,
    keeps_extra_args: bool,
    fn_names: Vec<FnName>,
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
            reg_states: vec![(TempState::Empty, 0); next_reg as usize],
            cfg_epoch: 0,
            loops: Vec::new(),
            finally_ctx: Vec::new(),
            scopes: 0,
            labels: Vec::new(),
            gotos: Vec::new(),
            static_count: 0,
            quiet_fetch: false,
            chained: false,
            discard: false,
            short_circuits: Vec::new(),
            is_main: false,
            nesting: 0,
            keeps_extra_args: false,
            fn_names: Vec::new(),
            call_specs: Vec::new(),
            capture_bindings: Vec::new(),
            exception_regions: Vec::new(),
            next_reg,
        }
    }

    fn finish_chunk(self) -> FunctionChunk {
        // In order of appearance, as registers are handed out.
        let mut var_slots: Vec<(Vec<u8>, Reg)> = self.vars.into_iter().collect();
        var_slots.sort_unstable_by_key(|(_, reg)| reg.0);
        let mut superglobal_slots = Vec::new();
        let mut argv_slot = None;
        let mut argc_slot = None;
        for (name, slot) in &var_slots {
            if is_superglobal_name(name) {
                superglobal_slots.push((name.clone(), *slot));
            } else if name == b"argv" {
                argv_slot = Some(*slot);
            } else if name == b"argc" {
                argc_slot = Some(*slot);
            }
        }
        FunctionChunk {
            name: self.name,
            params: Vec::new(),
            captures: Vec::new(),
            return_type: self.return_type,
            strict_types: self.prog.strict_types,
            is_generator: self.is_generator,
            this_slot: self.this_slot,
            var_slots,
            superglobal_slots,
            argv_slot,
            argc_slot,
            instructions: self.instructions,
            line_map: self.line_map,
            register_count: self.next_reg,
            call_specs: self.call_specs,
            fn_names: self.fn_names,
            keeps_extra_args: self.keeps_extra_args,
            capture_bindings: self.capture_bindings,
            exception_regions: self.exception_regions,
            static_count: self.static_count,
            line: 0,
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        if matches!(stmt.kind, StmtKind::Block(_) | StmtKind::Namespace { .. }) {
            return self.compile_stmt_inner(stmt);
        }
        self.nesting += 1;
        let res = self.compile_stmt_inner(stmt);
        self.nesting -= 1;
        res
    }

    /// Whether the statement being compiled is at the top level of the file.
    fn at_top_level(&self) -> bool {
        self.is_main && self.nesting == 1
    }

    fn compile_stmt_inner(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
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
                let prev_aliases = std::mem::take(&mut self.prog.use_aliases);
                let prev_fns = std::mem::take(&mut self.prog.fn_aliases);
                let prev_consts = std::mem::take(&mut self.prog.const_aliases);
                self.prog.current_namespace = name
                    .as_ref()
                    .map(|n| n.strip_prefix(b"\\").unwrap_or(n).to_vec());
                if let Some(stmts) = body {
                    for s in stmts {
                        self.compile_stmt(s)?;
                    }
                    self.prog.current_namespace = prev_ns;
                    self.prog.use_aliases = prev_aliases;
                    self.prog.fn_aliases = prev_fns;
                    self.prog.const_aliases = prev_consts;
                }
                Ok(())
            }
            StmtKind::UseImport(items) => {
                for item in items {
                    let (key, fqn) = (item.alias.to_ascii_lowercase(), item.fqn.clone());
                    match item.kind {
                        UseKind::Class => self.prog.use_aliases.insert(key, fqn),
                        UseKind::Function => self.prog.fn_aliases.insert(key, fqn),
                        UseKind::Const => self.prog.const_aliases.insert(item.alias.clone(), fqn),
                    };
                }
                Ok(())
            }
            StmtKind::ClassDecl(decl) => {
                let class_idx = self.prog.compile_class_decl(decl)?;
                if self.at_top_level() {
                    self.prog.hoisted_classes.push(class_idx);
                }
                self.emit(Instruction::DeclareClass { class_idx }, line);
                Ok(())
            }
            StmtKind::Echo(exprs) => {
                let mark = self.stmt_temps.len();
                for expr in exprs {
                    let src = self.compile_operand(expr)?;
                    self.emit(Instruction::Echo { src }, self.line(expr.span));
                }
                self.release_temps_since(mark, line);
                Ok(())
            }
            StmtKind::Expr(expr) => {
                let mark = self.stmt_temps.len();
                self.discard = true;
                let _ = self.compile_expr(expr)?;
                self.release_temps_since(mark, line);
                Ok(())
            }
            StmtKind::HaltCompiler(offset) => {
                self.prog.halt_offset = Some(*offset);
                self.emit(Instruction::Halt, line);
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
                let cond_reg = self.compile_cond(cond, cond.span, line)?;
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
                self.cfg_epoch += 1;
                let cond_reg = self.compile_cond(cond, cond.span, line)?;
                let jmp_exit = self.emit_placeholder(
                    Instruction::JumpIfFalse {
                        cond: cond_reg,
                        target: 0,
                    },
                    self.line(cond.span),
                );
                let id = self.new_scope();
                self.loops.push(LoopContext {
                    id,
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
                self.cfg_epoch += 1;
                let id = self.new_scope();
                self.loops.push(LoopContext {
                    id,
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                    is_foreach: false,
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                let cond_start = self.current_pc();
                self.cfg_epoch += 1;
                let cond_reg = self.compile_cond(cond, cond.span, line)?;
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
                let mark_init = self.stmt_temps.len();
                for expr in init {
                    self.discard = true;
                    let _ = self.compile_expr(expr)?;
                }
                self.release_temps_since(mark_init, line);
                let cond_start = self.current_pc();
                self.cfg_epoch += 1;
                let mut jmp_exit = None;
                if !cond.is_empty() {
                    let last = cond.len() - 1;
                    if last > 0 {
                        let mark_c = self.stmt_temps.len();
                        for expr in &cond[..last] {
                            self.discard = true;
                            let _ = self.compile_expr(expr)?;
                        }
                        self.release_temps_since(mark_c, line);
                    }
                    let cond_reg = self.compile_cond(&cond[last], stmt.span, line)?;
                    jmp_exit = Some(self.emit_placeholder(
                        Instruction::JumpIfFalse {
                            cond: cond_reg,
                            target: 0,
                        },
                        line,
                    ));
                }
                let id = self.new_scope();
                self.loops.push(LoopContext {
                    id,
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                    is_foreach: false,
                });
                self.compile_stmt(body)?;
                let ctx = self.loops.pop().expect("balanced loop stack");
                let step_start = self.current_pc();
                self.cfg_epoch += 1;
                let mark_s = self.stmt_temps.len();
                for expr in step {
                    self.discard = true;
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
                key_var,
                val_var,
                by_ref,
                body,
            } => {
                let mark = self.stmt_temps.len();
                let src = match &iterable.kind {
                    ExprKind::Variable(vname) if *by_ref => self.var_reg(vname, iterable.span)?,
                    _ => match lvalue_of(iterable).filter(|_| *by_ref) {
                        Some(lv) => {
                            let place = self.compile_place(&lv, iterable.span)?;
                            let slot = self.alloc_reg(iterable.span)?;
                            self.bind_place(&place, slot, line);
                            slot
                        }
                        None => self.compile_expr(iterable)?,
                    },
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
                let id = self.new_scope();
                self.loops.push(LoopContext {
                    id,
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
                let mark = self.stmt_temps.len();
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

                let id = self.new_scope();
                self.loops.push(LoopContext {
                    id,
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
                self.release_temps_since(mark, line);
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
            StmtKind::Label(name) => {
                if self.labels.iter().any(|l| l.name == *name) {
                    let msg = format!("Label '{}' already defined", String::from_utf8_lossy(name));
                    return Err(self.error_at(msg, stmt.span));
                }
                let point = self.jump_point(name, stmt.span);
                self.labels.push(point);
                // An instruction of its own, so that a label before `try` is outside of it.
                let target = self.current_pc() + 1;
                self.emit(Instruction::Jump { target }, line);
                Ok(())
            }
            StmtKind::Goto(name) => {
                let point = self.jump_point(name, stmt.span);
                self.gotos.push(point);
                self.emit_placeholder(
                    Instruction::JumpFinally {
                        target: 0,
                        foreach_depth: 0,
                    },
                    line,
                );
                Ok(())
            }
            StmtKind::Unset(targets) => {
                for target in targets {
                    let mark = self.stmt_temps.len();
                    let place = self.compile_unset_place(target, stmt.span)?;
                    match place {
                        Place::Var { slot, .. } => self.emit(Instruction::UnsetVar { slot }, line),
                        Place::DynVar { name, global } => {
                            self.emit(Instruction::UnsetDynVar { name, global }, line)
                        }
                        Place::Elem {
                            slot,
                            key_start,
                            key_count,
                            ..
                        } => self.emit(
                            Instruction::ArrayPathUnset {
                                base_slot: slot,
                                key_start,
                                key_count,
                            },
                            line,
                        ),
                        Place::Prop { obj, prop } => {
                            self.emit(Instruction::PropUnset { obj, prop }, line);
                        }
                        Place::PropElem {
                            obj,
                            prop,
                            key_start,
                            key_count,
                            ..
                        } => self.emit(
                            Instruction::PropPathUnset {
                                obj,
                                prop,
                                key_start,
                                key_count,
                            },
                            line,
                        ),
                        Place::Static { .. } => {
                            return Err(self
                                .prog
                                .compile_error("Attempt to unset static property", stmt.span));
                        }
                    }
                    self.release_temps_since(mark, line);
                }
                Ok(())
            }
            StmtKind::Global(vars) => {
                for name in vars {
                    let slot = match name {
                        Name::Static(n) => self.var_reg(n, stmt.span)?,
                        Name::Dynamic(_) => self.alloc_reg(stmt.span)?,
                    };
                    let name_ref = self.compile_name(name)?;
                    self.emit(
                        Instruction::BindGlobal {
                            slot,
                            name: name_ref,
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
                    self.emit(Instruction::StoreVar { slot, src }, line);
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
                let outer_class = std::mem::take(&mut self.prog.class_scope);
                let outer_fns = std::mem::take(&mut self.prog.fn_scope);
                let func_id = self.prog.compile_function(
                    fqn,
                    params,
                    &[],
                    return_type.clone(),
                    body,
                    false,
                    stmt.span,
                )?;
                self.prog.class_scope = outer_class;
                self.prog.fn_scope = outer_fns;
                if self.at_top_level() {
                    self.prog.hoisted_functions.push(func_id);
                } else {
                    self.emit(Instruction::DeclareFunction { func_id }, line);
                }
                Ok(())
            }
            StmtKind::Return(expr) => {
                let src = match expr {
                    Some(e) => Some(self.compile_operand(e)?),
                    None => None,
                };
                self.emit(Instruction::Return { src }, line);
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
                    let id = self.new_scope();
                    self.finally_ctx.push(FinallyContext {
                        loops_len: self.loops.len(),
                        in_finally_body: false,
                        id,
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

    fn new_scope(&mut self) -> u32 {
        self.scopes += 1;
        self.scopes
    }

    fn error_at(&self, msg: impl Into<String>, span: Span) -> Diagnostic {
        let source = &self.prog.source;
        Diagnostic::compile_error(
            msg,
            source.path().to_path_buf(),
            source.line_col(span.start),
        )
    }

    fn jump_point(&self, name: &[u8], span: Span) -> JumpPoint {
        let finally = self.finally_ctx.iter().filter(|c| c.in_finally_body);
        JumpPoint {
            name: name.to_vec(),
            pc: self.current_pc() as usize,
            span,
            loops: self.loops.iter().map(|l| l.id).collect(),
            finally: finally.map(|c| c.id).collect(),
            foreach_depth: self.foreach_depth(self.loops.len()),
        }
    }

    /// Connect each `goto` of the function with its label.
    fn resolve_gotos(&mut self) -> Result<(), Diagnostic> {
        for goto in std::mem::take(&mut self.gotos) {
            let Some(label) = self.labels.iter().find(|l| l.name == goto.name) else {
                let msg = format!(
                    "'goto' to undefined label '{}'",
                    String::from_utf8_lossy(&goto.name)
                );
                return Err(self.error_at(msg, goto.span));
            };
            let problem = if !goto.loops.starts_with(&label.loops) {
                "'goto' into loop or switch statement is disallowed"
            } else if !goto.finally.starts_with(&label.finally) {
                "jump into a finally block is disallowed"
            } else if goto.finally.len() > label.finally.len() {
                "jump out of a finally block is disallowed"
            } else {
                self.instructions[goto.pc] = Instruction::JumpFinally {
                    target: label.pc as u32,
                    foreach_depth: label.foreach_depth,
                };
                continue;
            };
            return Err(self.error_at(problem, goto.span));
        }
        Ok(())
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

    /// Compile an operand that the consumer only reads (never `take_temp`s) and that warns on
    /// `Undefined` at execution time. Plain variables resolve directly to their slot, avoiding
    /// `ReadVar` copies and matching PHP's compiled-variable evaluation order (`$i + $i++ == 3`).
    fn compile_operand(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let inner = unwrap_paren(expr);
        if let ExprKind::Variable(name) = &inner.kind
            && name != b"GLOBALS"
        {
            return self.var_reg(name, inner.span);
        }
        self.compile_expr(expr)
    }

    /// Compile a branch condition and release its temporaries before the branch instruction.
    fn compile_cond(
        &mut self,
        expr: &Expr,
        span: Span,
        release_line: u32,
    ) -> Result<Reg, Diagnostic> {
        let inner = unwrap_paren(expr);
        if let ExprKind::Variable(name) = &inner.kind
            && name != b"GLOBALS"
        {
            return self.var_reg(name, inner.span);
        }
        let mark = self.stmt_temps.len();
        let cond_reg = self.compile_expr(expr)?;
        if self.reg_state(cond_reg) == TempState::Scalar {
            self.release_temps_since(mark, release_line);
            return Ok(cond_reg);
        }
        let cond_bool = self.alloc_raw_reg(span)?;
        self.emit(
            Instruction::ToBool {
                dst: cond_bool,
                src: cond_reg,
            },
            self.line(expr.span),
        );
        self.release_temps_since(mark, release_line);
        Ok(cond_bool)
    }

    /// `a . b . c …` without recursion on the left operand: such chains can be very long.
    fn compile_binary_chain(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let mut pending = Vec::new();
        let mut cur = expr;
        while let ExprKind::Binary { op, lhs, rhs } = &cur.kind {
            pending.push((*op, rhs, cur.span));
            cur = lhs;
        }
        let mut acc = self.compile_operand(cur)?;
        for (op, rhs, span) in pending.into_iter().rev() {
            let rreg = self.compile_operand(rhs)?;
            let dst = self.alloc_reg(span)?;
            self.emit(binary_instr(op, dst, acc, rreg), self.line(span));
            acc = dst;
        }
        Ok(acc)
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let chained = std::mem::take(&mut self.chained);
        let is_link = matches!(
            expr.kind,
            ExprKind::Index { .. }
                | ExprKind::PropertyFetch { .. }
                | ExprKind::NullsafePropertyFetch { .. }
                | ExprKind::MethodCall { .. }
                | ExprKind::NullsafeMethodCall { .. }
                | ExprKind::Call {
                    callee: CallTarget::Expr(_),
                    ..
                }
        );
        if chained || !is_link {
            return self.compile_expr_inner(expr);
        }
        // Outermost link: a `?->` anywhere below that finds null makes the whole chain null.
        self.short_circuits.push(Vec::new());
        let result = self.compile_expr_inner(expr);
        let jumps = self.short_circuits.pop().expect("balanced chains");
        let dst = result?;
        if !jumps.is_empty() {
            let line = self.line(expr.span);
            let done = self.emit_placeholder(Instruction::Jump { target: 0 }, line);
            let null_pc = self.current_pc();
            for j in jumps {
                self.patch_jump(j, null_pc);
            }
            self.load_const(dst, Constant::Null, line);
            let end = self.current_pc();
            self.patch_jump(done, end);
        }
        Ok(dst)
    }

    /// Compile the target of a `->` or `[]`.
    fn compile_link(&mut self, target: &Expr, quiet: bool) -> Result<Reg, Diagnostic> {
        self.quiet_fetch = quiet;
        self.chained = true;
        self.compile_expr(target)
    }

    /// Leave the chain with null if `obj` is null.
    fn short_circuit(&mut self, obj: Reg, span: Span) -> Result<(), Diagnostic> {
        let line = self.line(span);
        let cond = self.alloc_reg(span)?;
        self.emit(
            Instruction::NotNull {
                dst: cond,
                src: obj,
            },
            line,
        );
        let jump = self.emit_placeholder(Instruction::JumpIfFalse { cond, target: 0 }, line);
        self.short_circuits
            .last_mut()
            .expect("inside a chain")
            .push(jump);
        Ok(())
    }

    fn load_const(&mut self, dst: Reg, constant: Constant, line: u32) {
        let constant = self.prog.add_const(constant);
        self.emit(Instruction::LoadConst { dst, constant }, line);
    }

    fn const_reg(&mut self, constant: Constant, span: Span) -> Result<Reg, Diagnostic> {
        let dst = self.alloc_reg(span)?;
        self.load_const(dst, constant, self.line(span));
        Ok(dst)
    }

    fn const_name(&mut self, bytes: Vec<u8>) -> NameRef {
        NameRef::Const(self.prog.add_const(Constant::Bytes(bytes)))
    }

    /// Member or variable name operand.
    fn compile_name(&mut self, name: &Name) -> Result<NameRef, Diagnostic> {
        Ok(match name {
            Name::Static(n) => self.const_name(n.clone()),
            Name::Dynamic(e) => NameRef::Reg(self.compile_expr(e)?),
        })
    }

    /// Class operand, with static names resolved against `use` declarations.
    fn compile_class_name(&mut self, class: &Name) -> Result<NameRef, Diagnostic> {
        Ok(match class {
            Name::Static(n) => {
                let resolved = self.prog.resolve_class_name(n);
                self.const_name(resolved)
            }
            Name::Dynamic(e) => NameRef::Reg(self.compile_expr(e)?),
        })
    }

    fn add_fn_name(&mut self, raw: &[u8]) -> u32 {
        let name = self.prog.resolve_fn_name(raw);
        let global = name.fallback.as_ref().unwrap_or(&name.lower);
        if matches!(
            global.as_slice(),
            b"func_get_args" | b"func_num_args" | b"func_get_arg"
        ) {
            self.keeps_extra_args = true;
        }
        self.fn_names.push(name);
        self.fn_names.len() as u32 - 1
    }

    // --- Writable places ---

    fn compile_place(&mut self, lv: &LValue, span: Span) -> Result<Place, Diagnostic> {
        Ok(match lv {
            LValue::Var(name) if name == b"this" => {
                return Err(self.prog.compile_error("Cannot re-assign $this", span));
            }
            LValue::Var(name) => Place::Var {
                slot: self.var_reg(name, span)?,
                name: self.prog.add_const(Constant::Bytes(name.clone())),
            },
            LValue::DynVar(name) => {
                let (name, global) = self.compile_var_name(name)?;
                Place::DynVar { name, global }
            }
            LValue::Property { object, name } => {
                let obj = self.compile_expr(object)?;
                let prop = self.compile_name(name)?;
                Place::Prop { obj, prop }
            }
            LValue::StaticProperty { class, name } => {
                let class = self.compile_class_name(class)?;
                let prop = self.compile_name(name)?;
                Place::Static { class, prop }
            }
            LValue::Temp(e) => Place::Var {
                slot: self.compile_expr(e)?,
                name: self.prog.add_const(Constant::Bytes(Vec::new())),
            },
            LValue::Index { base, keys, append } => {
                let append = *append;
                let slot = match &**base {
                    LValue::Var(name) => self.var_reg(name, span)?,
                    LValue::Property { object, name } => {
                        let obj = self.compile_expr(object)?;
                        let prop = self.compile_name(name)?;
                        let (key_start, key_count) = self.compile_key_chain(keys, span)?;
                        return Ok(Place::PropElem {
                            obj,
                            prop,
                            key_start,
                            key_count,
                            append,
                        });
                    }
                    other => match self.compile_place(other, span)? {
                        Place::Var { slot, .. } => slot,
                        place => {
                            let slot = self.alloc_reg(span)?;
                            self.bind_place(&place, slot, self.line(span));
                            slot
                        }
                    },
                };
                let (key_start, key_count) = self.compile_key_chain(keys, span)?;
                Place::Elem {
                    slot,
                    key_start,
                    key_count,
                    append,
                }
            }
        })
    }

    /// Like `compile_place`, but without creating or complaining about missing containers.
    fn compile_unset_place(&mut self, lv: &LValue, span: Span) -> Result<Place, Diagnostic> {
        if let LValue::Var(name) = lv
            && name == b"this"
        {
            return Err(self.prog.compile_error("Cannot unset $this", span));
        }
        // `unset($a->b->c)` is silent about `$a->b` not being an object.
        if let LValue::Property { object, name } = lv
            && matches!(object.kind, ExprKind::PropertyFetch { .. })
        {
            let obj = self.compile_link(object, true)?;
            let prop = self.compile_name(name)?;
            return Ok(Place::Prop { obj, prop });
        }
        self.compile_place(lv, span)
    }

    fn read_place(&mut self, place: &Place, quiet: bool, span: Span) -> Result<Reg, Diagnostic> {
        let line = self.line(span);
        let dst = self.alloc_reg(span)?;
        let keys = match *place {
            Place::Var { slot, name } => {
                self.read_slot(dst, slot, name, quiet, line);
                None
            }
            Place::DynVar { name, global } => {
                let read = Instruction::ReadDynVar {
                    dst,
                    name,
                    global,
                    quiet,
                };
                self.emit(read, line);
                None
            }
            Place::Prop { obj, prop } => {
                self.emit(
                    Instruction::PropGet {
                        dst,
                        obj,
                        prop,
                        quiet,
                    },
                    line,
                );
                None
            }
            Place::Static { class, prop } => {
                self.emit(
                    Instruction::StaticPropGet {
                        dst,
                        class_name: class,
                        prop,
                        quiet,
                    },
                    line,
                );
                None
            }
            // `$a[] .= x` starts from null.
            Place::Elem { append: true, .. } | Place::PropElem { append: true, .. } => {
                self.load_const(dst, Constant::Null, line);
                None
            }
            Place::Elem {
                slot,
                key_start,
                key_count,
                ..
            } => Some((slot, false, key_start, key_count)),
            Place::PropElem {
                obj,
                prop,
                key_start,
                key_count,
                ..
            } => {
                self.emit(
                    Instruction::PropGet {
                        dst,
                        obj,
                        prop,
                        quiet,
                    },
                    line,
                );
                Some((dst, true, key_start, key_count))
            }
        };
        if let Some((mut arr, mut take, key_start, key_count)) = keys {
            for i in 0..key_count {
                self.emit(
                    Instruction::ArrayGet {
                        dst,
                        arr,
                        key: Reg(key_start.0 + i),
                        mode: if quiet {
                            FetchMode::Quiet
                        } else {
                            FetchMode::Modify
                        },
                        take,
                    },
                    line,
                );
                (arr, take) = (dst, true);
            }
        }
        Ok(dst)
    }

    fn read_slot(&mut self, dst: Reg, slot: Reg, name: ConstId, quiet: bool, line: u32) {
        self.emit(
            if quiet {
                Instruction::Move { dst, src: slot }
            } else {
                Instruction::ReadVar { dst, slot, name }
            },
            line,
        );
    }

    fn write_place(&mut self, place: &Place, val: Reg, span: Span) -> Result<Reg, Diagnostic> {
        let line = self.line(span);
        let dst = self.alloc_reg(span)?;
        let write = match *place {
            Place::Var { slot, .. } => Instruction::AssignVar {
                dst,
                slot,
                src: val,
            },
            Place::DynVar { name, global } => {
                let slot = self.alloc_reg(span)?;
                self.emit(
                    Instruction::BindDynVar {
                        dst_slot: slot,
                        name,
                        global,
                    },
                    line,
                );
                Instruction::AssignVar {
                    dst,
                    slot,
                    src: val,
                }
            }
            Place::Elem {
                slot,
                key_start,
                key_count,
                append,
            } => Instruction::ArrayPathAssign {
                dst,
                base_slot: slot,
                key_start,
                key_count,
                append,
                val,
            },
            Place::Prop { obj, prop } => Instruction::PropSet {
                dst,
                obj,
                prop,
                val,
            },
            Place::PropElem {
                obj,
                prop,
                key_start,
                key_count,
                append,
            } => Instruction::PropPathAssign {
                dst,
                obj,
                prop,
                key_start,
                key_count,
                append,
                val,
            },
            Place::Static { class, prop } => Instruction::StaticPropSet {
                dst,
                class_name: class,
                prop,
                val,
            },
        };
        self.emit(write, line);
        Ok(dst)
    }

    /// Name of a dynamic variable, and whether it was written as `$GLOBALS['name']`.
    fn compile_var_name(&mut self, name: &Expr) -> Result<(Reg, bool), Diagnostic> {
        let global = matches!(name.kind, ExprKind::GlobalName(_));
        Ok((self.compile_expr(name)?, global))
    }

    /// Make `dst_slot` an alias of the place, creating it if needed.
    fn bind_place(&mut self, place: &Place, dst_slot: Reg, line: u32) {
        self.emit(
            match *place {
                Place::Var { slot, .. } => Instruction::BindVarRef {
                    dst_slot,
                    src_slot: slot,
                },
                Place::DynVar { name, global } => Instruction::BindDynVar {
                    dst_slot,
                    name,
                    global,
                },
                Place::Elem {
                    slot,
                    key_start,
                    key_count,
                    append,
                } => Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot: slot,
                    key_start,
                    key_count,
                    append,
                },
                Place::Prop { obj, prop } => Instruction::BindPropRef {
                    dst_slot,
                    obj,
                    prop,
                },
                Place::PropElem {
                    obj,
                    prop,
                    key_start,
                    key_count,
                    append,
                } => Instruction::BindPropElemRef {
                    dst_slot,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    append,
                },
                Place::Static { class, prop } => Instruction::BindStaticRef {
                    dst_slot,
                    class_name: class,
                    prop,
                },
            },
            line,
        );
    }

    /// Make the place an alias of `src_slot`.
    fn set_place_ref(
        &mut self,
        place: &Place,
        src_slot: Reg,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let line = self.line(span);
        let instr = match *place {
            Place::Var { slot, .. } => Instruction::BindVarRef {
                dst_slot: slot,
                src_slot,
            },
            Place::DynVar { name, global } => Instruction::SetDynVarRef {
                name,
                src_slot,
                global,
            },
            Place::Elem {
                slot,
                key_start,
                key_count,
                append,
            } => Instruction::SetElemRef {
                base_slot: slot,
                key_start,
                key_count,
                append,
                src_slot,
            },
            Place::Prop { obj, prop } => Instruction::SetPropRef {
                obj,
                prop,
                src_slot,
            },
            Place::PropElem {
                obj,
                prop,
                key_start,
                key_count,
                append,
            } => {
                let slot = self.alloc_reg(span)?;
                self.emit(
                    Instruction::BindPropRef {
                        dst_slot: slot,
                        obj,
                        prop,
                    },
                    line,
                );
                Instruction::SetElemRef {
                    base_slot: slot,
                    key_start,
                    key_count,
                    append,
                    src_slot,
                }
            }
            Place::Static { class, prop } => Instruction::SetStaticRef {
                class_name: class,
                prop,
                src_slot,
            },
        };
        self.emit(instr, line);
        Ok(())
    }

    /// `isset(expr)`, or `!empty(expr)` with `non_empty`.
    fn compile_isset(&mut self, expr: &Expr, non_empty: bool) -> Result<Reg, Diagnostic> {
        let line = self.line(expr.span);
        let dst = self.alloc_reg(expr.span)?;
        match &expr.kind {
            ExprKind::Variable(name) if !non_empty => {
                let slot = self.var_reg(name, expr.span)?;
                self.emit(Instruction::IssetVar { dst, slot }, line);
            }
            ExprKind::Index {
                target,
                key: Some(key),
            } => {
                let (arr, take) = match &target.kind {
                    ExprKind::Variable(name) => (self.var_reg(name, target.span)?, false),
                    _ => (self.compile_quiet(target)?, true),
                };
                let key = self.compile_expr(key)?;
                self.emit(
                    Instruction::IssetElem {
                        dst,
                        arr,
                        key,
                        non_empty,
                        take,
                    },
                    line,
                );
            }
            ExprKind::PropertyFetch { object, name }
            | ExprKind::NullsafePropertyFetch { object, name } => {
                let obj = self.compile_quiet(object)?;
                let prop = self.compile_name(name)?;
                self.emit(
                    Instruction::IssetProp {
                        dst,
                        obj,
                        prop,
                        non_empty,
                    },
                    line,
                );
            }
            ExprKind::StaticPropertyFetch { .. } | ExprKind::DynVariable(_) if !non_empty => {
                let src = self.compile_quiet(expr)?;
                self.emit(Instruction::NotNull { dst, src }, line);
            }
            _ if non_empty => {
                let src = self.compile_quiet(expr)?;
                self.emit(Instruction::ToBool { dst, src }, line);
            }
            _ => {
                return Err(self.prog.compile_error(
                    "Cannot use isset() on the result of an expression (you can use \"null !== expression\" instead)",
                    expr.span,
                ));
            }
        }
        Ok(dst)
    }

    fn mark_generator(&mut self, span: Span) -> Result<(), Diagnostic> {
        if self.is_main {
            let msg = "The \"yield\" expression can only be used inside a function";
            return Err(self.prog.compile_error(msg, span));
        }
        self.is_generator = true;
        Ok(())
    }

    /// `yield from`: hand over to another generator, or yield the elements of a traversable.
    fn compile_yield_from(&mut self, inner: &Expr, span: Span) -> Result<Reg, Diagnostic> {
        self.mark_generator(span)?;
        let line = self.line(span);
        let src = self.compile_expr(inner)?;
        let dst = self.alloc_reg(span)?;
        let (key, val) = (self.alloc_reg(span)?, self.alloc_reg(span)?);
        let cond = self.alloc_reg(span)?;
        let class_name = self.const_name(b"Generator".to_vec());
        self.emit(
            Instruction::InstanceOf {
                dst: cond,
                obj: src,
                class_name,
            },
            line,
        );
        let to_items = self.emit_placeholder(Instruction::JumpIfFalse { cond, target: 0 }, line);

        let no_args = self.add_call_spec(Vec::new());
        let with_sent = self.add_call_spec(vec![CallArg {
            name: None,
            reg: dst,
            ref_slot: None,
            temporary: false,
            unpack: false,
        }]);
        let call = |s: &mut Self, dst: Reg, name: &[u8], call_spec: u32| {
            let method = s.const_name(name.to_vec());
            s.emit(
                Instruction::CallMethod {
                    dst,
                    obj: src,
                    method,
                    call_spec,
                },
                line,
            );
        };
        let next = self.current_pc();
        call(self, cond, b"valid", no_args);
        let finished = self.emit_placeholder(Instruction::JumpIfFalse { cond, target: 0 }, line);
        call(self, key, b"key", no_args);
        call(self, val, b"current", no_args);
        let give = Instruction::Yield {
            dst,
            key: Some(key),
            val: Some(val),
            delegated: true,
        };
        self.emit(give, line);
        call(self, val, b"send", with_sent);
        self.emit(Instruction::Jump { target: next }, line);
        let done = self.current_pc();
        self.patch_jump(finished, done);
        call(self, dst, b"getReturn", no_args);
        let to_end = self.emit_placeholder(Instruction::Jump { target: 0 }, line);

        let items = self.current_pc();
        self.patch_jump(to_items, items);
        self.emit(Instruction::ForeachBegin { src, by_ref: false }, line);
        let advance = self.current_pc();
        let step = self.emit_placeholder(
            Instruction::ForeachNext {
                key_slot: Some(key),
                val_slot: val,
                by_ref: false,
                end_target: 0,
            },
            line,
        );
        self.emit(give, line);
        self.emit(Instruction::Jump { target: advance }, line);
        let after = self.current_pc();
        if let Instruction::ForeachNext { end_target, .. } = &mut self.instructions[step] {
            *end_target = after;
        }
        self.load_const(dst, Constant::Null, line);
        let end = self.current_pc();
        self.patch_jump(to_end, end);
        Ok(dst)
    }

    /// `f(...)`: a closure over the function a call would reach.
    fn compile_callable(&mut self, call: &Expr) -> Result<Reg, Diagnostic> {
        let callee = match &call.kind {
            ExprKind::Call { callee, .. } => match callee {
                CallTarget::Named(name) => CalleeRef::Named(self.add_fn_name(name)),
                CallTarget::Expr(e) => CalleeRef::Value(self.compile_expr(e)?),
            },
            ExprKind::MethodCall { object, name, .. } => CalleeRef::Method {
                obj: self.compile_expr(object)?,
                method: self.compile_name(name)?,
            },
            ExprKind::StaticMethodCall { class, name, .. } => CalleeRef::Static {
                class: self.compile_class_name(class)?,
                method: self.compile_name(name)?,
            },
            _ => {
                return Err(self.prog.compile_error(
                    "Cannot combine nullsafe operator with Closure creation",
                    call.span,
                ));
            }
        };
        let dst = self.alloc_reg(call.span)?;
        self.emit(
            Instruction::MakeCallable { dst, callee },
            self.line(call.span),
        );
        Ok(dst)
    }

    fn compile_expr_inner(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let quiet = std::mem::take(&mut self.quiet_fetch);
        let discard = std::mem::take(&mut self.discard);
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
            ExprKind::Paren(inner) => self.compile_expr(inner),
            ExprKind::ConstFetch(name) => {
                if let Some(c) = self.prog.magic_constant(name) {
                    return self.const_reg(c, expr.span);
                }
                let dst = self.alloc_reg(expr.span)?;
                if name.eq_ignore_ascii_case(b"__CLASS__") {
                    let class_name = self.const_name(b"self".to_vec());
                    let name = self.const_name(b"class".to_vec());
                    self.emit(
                        Instruction::ClassConstGet {
                            dst,
                            class_name,
                            name,
                        },
                        line,
                    );
                    return Ok(dst);
                }
                let (full, fallback) = self.prog.resolve_const_name(name);
                let name = self.prog.add_const(Constant::Bytes(full));
                let fallback = fallback.map(|n| self.prog.add_const(Constant::Bytes(n)));
                self.emit(
                    Instruction::ReadConst {
                        dst,
                        name,
                        fallback,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::MagicDir => {
                let dir = self.prog.dir_name();
                self.const_reg(Constant::Bytes(dir), expr.span)
            }
            ExprKind::MagicFile => {
                let file = self.prog.file_name();
                self.const_reg(Constant::Bytes(file), expr.span)
            }
            ExprKind::MagicLine(l) => {
                let c = self.prog.add_const(Constant::Int(i64::from(*l)));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Array(items) => {
                // Literal tables become shared constants.
                if items.len() > 4
                    && let Some(c) = self.prog.fold_const_expr(expr)
                {
                    return self.const_reg(c, expr.span);
                }
                let arr = self.alloc_reg(expr.span)?;
                self.emit(Instruction::NewArray { dst: arr }, line);
                for item in items {
                    let mark = self.stmt_temps.len();
                    let item_line = self.line(item.value.span);
                    if matches!(item.value.kind, ExprKind::EmptySlot) {
                        return Err(self.prog.compile_error(
                            "Cannot use empty array elements in arrays",
                            expr.span,
                        ));
                    }
                    let key = match &item.key {
                        Some(k) => Some(self.compile_expr(k)?),
                        None => None,
                    };
                    if item.by_ref {
                        let Some(lv) = lvalue_of(&item.value) else {
                            return Err(self
                                .prog
                                .compile_error("Cannot take a reference to a value", expr.span));
                        };
                        let place = self.compile_place(&lv, item.value.span)?;
                        let src_slot = self.alloc_reg(item.value.span)?;
                        self.bind_place(&place, src_slot, item_line);
                        self.emit(Instruction::ArrayPushRef { arr, key, src_slot }, item_line);
                    } else {
                        let val = self.compile_expr(&item.value)?;
                        self.emit(
                            match key {
                                Some(key) => Instruction::ArrayInitSet { arr, key, val },
                                None if item.unpack => Instruction::ArraySpread { arr, src: val },
                                None => Instruction::ArrayPush { arr, val },
                            },
                            item_line,
                        );
                    }
                    self.recycle_temps_since(mark);
                }
                Ok(arr)
            }
            // The whole array: a copy, as in PHP.
            ExprKind::Variable(name) if name == b"GLOBALS" => {
                let name = self.const_reg(Constant::Bytes(Vec::new()), expr.span)?;
                let dst = self.alloc_reg(expr.span)?;
                let read = Instruction::ReadDynVar {
                    dst,
                    name,
                    global: true,
                    quiet,
                };
                self.emit(read, line);
                Ok(dst)
            }
            ExprKind::GlobalName(name) => self.compile_expr(name),
            ExprKind::Variable(name) => {
                let slot = self.var_reg(name, expr.span)?;
                let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.read_slot(dst, slot, name_const, quiet, line);
                Ok(dst)
            }
            ExprKind::DynVariable(name) => {
                let (name, global) = self.compile_var_name(name)?;
                let dst = self.alloc_reg(expr.span)?;
                let read = Instruction::ReadDynVar {
                    dst,
                    name,
                    global,
                    quiet,
                };
                self.emit(read, line);
                Ok(dst)
            }
            ExprKind::Index { target, key } => {
                let Some(key) = key else {
                    return Err(self
                        .prog
                        .compile_error("Cannot use [] for reading", expr.span));
                };
                // Variables are read in place, everything else is a temporary to consume.
                let (arr, take) = match &target.kind {
                    ExprKind::Variable(name) => (self.var_reg(name, target.span)?, false),
                    _ => (self.compile_link(target, quiet)?, true),
                };
                let key = self.compile_operand(key)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ArrayGet {
                        dst,
                        arr,
                        key,
                        mode: if quiet {
                            FetchMode::Quiet
                        } else {
                            FetchMode::Read
                        },
                        take,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::PropertyFetch { object, name }
            | ExprKind::NullsafePropertyFetch { object, name } => {
                let obj = self.compile_link(object, quiet)?;
                if matches!(expr.kind, ExprKind::NullsafePropertyFetch { .. }) {
                    self.short_circuit(obj, expr.span)?;
                }
                let prop = self.compile_name(name)?;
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
            ExprKind::MethodCall { object, name, args }
            | ExprKind::NullsafeMethodCall { object, name, args } => {
                let obj = self.compile_link(object, false)?;
                if matches!(expr.kind, ExprKind::NullsafeMethodCall { .. }) {
                    self.short_circuit(obj, expr.span)?;
                }
                let method = self.compile_name(name)?;
                let call_spec = self.compile_call_spec(args, CalleeRef::Method { obj, method })?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::CallMethod {
                        dst,
                        obj,
                        method,
                        call_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::StaticPropertyFetch { class, name } => {
                let class_name = self.compile_class_name(class)?;
                let prop = self.compile_name(name)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::StaticPropGet {
                        dst,
                        class_name,
                        prop,
                        quiet,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::StaticMethodCall { class, name, args } => {
                let class_name = self.compile_class_name(class)?;
                let method = self.compile_name(name)?;
                let callee = CalleeRef::Static {
                    class: class_name,
                    method,
                };
                let call_spec = self.compile_call_spec(args, callee)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::CallStaticMethod {
                        dst,
                        class_name,
                        method,
                        call_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::ClassConstFetch { class, name } => {
                if let (Name::Static(class), Name::Static(name)) = (class, name)
                    && name.eq_ignore_ascii_case(b"class")
                {
                    let resolved = self.prog.resolve_class_name(class);
                    let relative = [b"self".as_slice(), b"parent", b"static"]
                        .iter()
                        .any(|k| resolved.eq_ignore_ascii_case(k));
                    if !relative {
                        return self.const_reg(Constant::Bytes(resolved), expr.span);
                    }
                }
                let class_name = self.compile_class_name(class)?;
                let name = self.compile_name(name)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::ClassConstGet {
                        dst,
                        class_name,
                        name,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::FirstClassCallable(call) => self.compile_callable(call),
            ExprKind::Pipe { value, callee } => {
                let reg = self.compile_expr(value)?;
                let callee = self.compile_expr(callee)?;
                let call_spec = self.add_call_spec(vec![CallArg {
                    name: None,
                    reg,
                    ref_slot: None,
                    temporary: false,
                    unpack: false,
                }]);
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::CallValue {
                        dst,
                        callee,
                        call_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Throw(inner) => {
                let src = self.compile_expr(inner)?;
                self.emit(Instruction::Throw { src }, line);
                self.alloc_reg(expr.span)
            }
            ExprKind::Print(inner) => {
                let src = self.compile_expr(inner)?;
                self.emit(Instruction::Echo { src }, line);
                self.const_reg(Constant::Int(1), expr.span)
            }
            ExprKind::YieldFrom(inner) => self.compile_yield_from(inner, expr.span),
            ExprKind::CloneWith(args) => {
                let param = |name: &[u8], at: usize| {
                    args.iter().enumerate().find_map(|(i, a)| {
                        let named = a.name.as_deref().map(|n| n == name);
                        named.unwrap_or(i == at).then_some(&a.value)
                    })
                };
                let Some(object) = param(b"object", 0) else {
                    return Err(self
                        .prog
                        .compile_error("clone() expects at least 1 argument, 0 given", expr.span));
                };
                let src = self.compile_expr(object)?;
                let props = match param(b"withProperties", 1) {
                    Some(e) => Some(self.compile_expr(e)?),
                    None => None,
                };
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::CloneObj { dst, src }, line);
                if let Some(props) = props {
                    self.emit(Instruction::AssignProps { obj: dst, props }, line);
                }
                Ok(dst)
            }
            ExprKind::Clone(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::CloneObj { dst, src }, line);
                Ok(dst)
            }
            ExprKind::InstanceOf { expr: inner, class } => {
                let obj = self.compile_expr(inner)?;
                let cname = self.compile_class_name(class)?;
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
                let src = self.compile_operand(inner)?;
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
                let src = self.compile_operand(inner)?;
                let dst = self.alloc_reg(expr.span)?;
                let instr = match kind {
                    CastKind::Int => Instruction::CastInt { dst, src },
                    CastKind::Float => Instruction::CastFloat { dst, src },
                    CastKind::String => Instruction::CastString { dst, src },
                    CastKind::Bool => Instruction::CastBool { dst, src },
                    CastKind::Array => Instruction::CastArray { dst, src },
                    CastKind::Object => Instruction::CastObject { dst, src },
                    CastKind::Void => {
                        self.load_const(dst, Constant::Null, line);
                        return Ok(dst);
                    }
                };
                self.emit(instr, line);
                Ok(dst)
            }
            ExprKind::Update { target, inc, pre } => {
                let (inc, pre) = (*inc, *pre);
                let place = self.compile_place(target, expr.span)?;
                let step = |dst, slot, pre| {
                    if inc {
                        Instruction::IncVar { dst, slot, pre }
                    } else {
                        Instruction::DecVar { dst, slot, pre }
                    }
                };
                if let Place::Var { slot, .. } = place {
                    if discard {
                        self.emit(step(None, slot, pre), line);
                        return Ok(slot);
                    }
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(step(Some(dst), slot, pre), line);
                    return Ok(dst);
                }
                let dst = self.alloc_reg(expr.span)?;
                match place {
                    Place::Var { .. } => unreachable!(),
                    Place::Elem {
                        slot,
                        key_start,
                        key_count,
                        append: false,
                    } => self.emit(
                        Instruction::ArrayPathUpdate {
                            dst,
                            base_slot: slot,
                            key_start,
                            key_count,
                            inc,
                            pre,
                        },
                        line,
                    ),
                    Place::Prop { obj, prop } => self.emit(
                        Instruction::PropUpdate {
                            dst,
                            obj,
                            prop,
                            inc,
                            pre,
                        },
                        line,
                    ),
                    _ => {
                        let cur = self.read_place(&place, false, expr.span)?;
                        self.emit(step(Some(dst), cur, pre), line);
                        self.write_place(&place, cur, expr.span)?;
                    }
                }
                Ok(dst)
            }
            ExprKind::Binary { .. } => self.compile_binary_chain(expr),
            ExprKind::Logical { op, lhs, rhs } => {
                let dst = self.alloc_reg(expr.span)?;
                let lreg = self.compile_operand(lhs)?;
                if *op == LogicalOp::Xor {
                    let lb = self.alloc_reg(lhs.span)?;
                    self.emit(Instruction::ToBool { dst: lb, src: lreg }, line);
                    let rreg = self.compile_operand(rhs)?;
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
                let rreg = self.compile_operand(rhs)?;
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
                let Some(then_expr) = then_expr else {
                    self.emit(Instruction::Move { dst, src: c_reg }, line);
                    let done = self.emit_placeholder(
                        Instruction::JumpIfTrue {
                            cond: c_reg,
                            target: 0,
                        },
                        line,
                    );
                    let e_reg = self.compile_expr(else_expr)?;
                    self.emit(Instruction::Move { dst, src: e_reg }, line);
                    let end = self.current_pc();
                    self.patch_jump(done, end);
                    return Ok(dst);
                };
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
                let cur = self.compile_quiet(lhs)?;
                let done = self.jump_if_set(dst, cur, expr.span)?;
                let r_reg = self.compile_expr(rhs)?;
                self.emit(Instruction::Move { dst, src: r_reg }, self.line(rhs.span));
                let end = self.current_pc();
                self.patch_jump(done, end);
                Ok(dst)
            }
            ExprKind::CoalesceAssign { target, value } => {
                let dst = self.alloc_reg(expr.span)?;
                let read = expr_of(target, expr.span);
                let cur = self.compile_quiet(&read)?;
                let done = self.jump_if_set(dst, cur, expr.span)?;
                let place = self.compile_place(target, expr.span)?;
                let val = self.compile_expr(value)?;
                let assigned = self.write_place(&place, val, expr.span)?;
                self.emit(Instruction::Move { dst, src: assigned }, line);
                let end = self.current_pc();
                self.patch_jump(done, end);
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
                    self.emit(Instruction::MatchError { src: subj_reg }, line);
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
                // Even a closure created outside a class can be bound to an object later.
                let has_this = !is_static;
                let param_set: HashSet<Vec<u8>> = params.iter().map(|p| p.name.clone()).collect();
                let mut free_vars = Vec::new();
                collect_free_vars(body_expr, &param_set, &mut free_vars);
                let mut uses = Vec::new();
                let mut bindings = Vec::new();
                for vname in free_vars {
                    let src_slot = self.var_reg(&vname, expr.span)?;
                    uses.push(ClosureUse {
                        name: vname,
                        by_ref: false,
                    });
                    bindings.push(CaptureBinding {
                        src_slot,
                        by_ref: false,
                    });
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
                if let LValue::Var(name) = target {
                    let val = self.compile_expr(value)?;
                    if name == b"this" {
                        return Err(self.prog.compile_error("Cannot re-assign $this", expr.span));
                    }
                    let slot = self.var_reg(name, expr.span)?;
                    if discard {
                        self.emit(Instruction::StoreVar { slot, src: val }, line);
                        return Ok(val);
                    }
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::AssignVar {
                            dst,
                            slot,
                            src: val,
                        },
                        line,
                    );
                    return Ok(dst);
                }
                let place = self.compile_place(target, expr.span)?;
                let val = self.compile_expr(value)?;
                self.write_place(&place, val, expr.span)
            }
            ExprKind::DestructAssign { items, value } => {
                if has_ref_item(items) {
                    let lv = lvalue_of(value).ok_or_else(|| {
                        self.prog.compile_error(
                            "Cannot assign reference to non referenceable value",
                            expr.span,
                        )
                    })?;
                    let place = self.compile_place(&lv, expr.span)?;
                    let slot = self.alloc_reg(expr.span)?;
                    self.bind_place(&place, slot, line);
                    self.compile_destruct_assign(items, slot, true, expr.span)?;
                    return Ok(slot);
                }
                let src_reg = self.compile_expr(value)?;
                self.compile_destruct_assign(items, src_reg, false, expr.span)?;
                Ok(src_reg)
            }
            ExprKind::EmptySlot => Err(self
                .prog
                .compile_error("Cannot use empty array elements in arrays", expr.span)),
            ExprKind::AssignRef { target, source } => {
                let source = self.compile_place(source, expr.span)?;
                let src_slot = match source {
                    Place::Var { slot, .. } => slot,
                    _ => {
                        let slot = self.alloc_reg(expr.span)?;
                        self.bind_place(&source, slot, line);
                        slot
                    }
                };
                let target = self.compile_place(target, expr.span)?;
                self.set_place_ref(&target, src_slot, expr.span)?;
                let dst = self.alloc_reg(expr.span)?;
                if !discard {
                    self.emit(Instruction::Move { dst, src: src_slot }, line);
                }
                Ok(dst)
            }
            ExprKind::CompoundAssign { op, target, value } => {
                if let LValue::Var(name) = target {
                    if name == b"this" {
                        return Err(self.prog.compile_error("Cannot re-assign $this", expr.span));
                    }
                    let slot = self.var_reg(name, expr.span)?;
                    if discard && *op == BinaryOp::Concat {
                        let rhs = self.compile_expr(value)?;
                        let name_const = self.prog.add_const(Constant::Bytes(name.clone()));
                        self.emit(
                            Instruction::ConcatVar {
                                slot,
                                name: name_const,
                                src: rhs,
                            },
                            line,
                        );
                        return Ok(rhs);
                    }
                    let rhs = self.compile_operand(value)?;
                    let res = self.alloc_reg(expr.span)?;
                    self.emit(binary_instr(*op, res, slot, rhs), line);
                    if discard {
                        self.emit(Instruction::StoreVar { slot, src: res }, line);
                        return Ok(res);
                    }
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::AssignVar {
                            dst,
                            slot,
                            src: res,
                        },
                        line,
                    );
                    return Ok(dst);
                }
                let place = self.compile_place(target, expr.span)?;
                let rhs = self.compile_operand(value)?;
                let cur = self.read_place(&place, false, expr.span)?;
                let res = self.alloc_reg(expr.span)?;
                self.emit(binary_instr(*op, res, cur, rhs), line);
                // The old value must not keep an array shared while the place is written.
                if self.reg_state(cur) == TempState::Owned {
                    self.emit(Instruction::UnsetVar { slot: cur }, line);
                }
                self.write_place(&place, res, expr.span)
            }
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
            ExprKind::Call { callee, args } => match callee {
                CallTarget::Named(name) => {
                    let name = self.add_fn_name(name);
                    let call_spec = self.compile_call_spec(args, CalleeRef::Named(name))?;
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::CallNamed {
                            dst,
                            name,
                            call_spec,
                        },
                        line,
                    );
                    Ok(dst)
                }
                CallTarget::Expr(callee_expr) => {
                    let callee_reg = self.compile_link(callee_expr, false)?;
                    let spec_idx = self.compile_call_spec(args, CalleeRef::Value(callee_reg))?;
                    let dst = self.alloc_reg(expr.span)?;
                    self.emit(
                        Instruction::CallValue {
                            dst,
                            callee: callee_reg,
                            call_spec: spec_idx,
                        },
                        line,
                    );
                    Ok(dst)
                }
            },
            ExprKind::Closure {
                is_static,
                params,
                uses,
                return_type,
                body,
            } => {
                // Even a closure created outside a class can be bound to an object later.
                let has_this = !is_static;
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
                let class_name = match class_target {
                    NewTarget::Named(name) => {
                        let resolved = self.prog.resolve_class_name(name);
                        self.const_name(resolved)
                    }
                    NewTarget::Expr(e) => NameRef::Reg(self.compile_expr(e)?),
                    NewTarget::Class(decl) => {
                        let base = decl.parent.as_ref().or(decl.interfaces.first());
                        let mut name = match base {
                            Some(n) => self.prog.resolve_class_name(n),
                            None => b"class".to_vec(),
                        };
                        name.extend_from_slice(b"@anonymous\0");
                        name.extend_from_slice(&self.prog.file_name());
                        let n = self.prog.classes.len();
                        name.extend_from_slice(format!(":{line}${n:x}").as_bytes());
                        let class_idx = self.prog.compile_class(decl, name.clone())?;
                        self.emit(Instruction::DeclareAnonClass { class_idx }, line);
                        self.const_name(name)
                    }
                };
                let call_spec = self.compile_call_spec(args, CalleeRef::New(class_name))?;
                let dst = self.alloc_reg(expr.span)?;
                self.emit(
                    Instruction::NewObject {
                        dst,
                        class_name,
                        call_spec,
                    },
                    line,
                );
                Ok(dst)
            }
            ExprKind::Yield { key, val } => {
                self.mark_generator(expr.span)?;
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
                        delegated: false,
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
                let mut false_jumps = Vec::new();
                for target in targets {
                    let cur = self.compile_isset(target, false)?;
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
                    let src = self.compile_isset(inner, true)?;
                    self.emit(Instruction::Not { dst, src }, line);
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

    /// Copy `cur` to `dst` and jump (to be patched) if it is not null.
    fn jump_if_set(&mut self, dst: Reg, cur: Reg, span: Span) -> Result<usize, Diagnostic> {
        let line = self.line(span);
        let cond = self.alloc_reg(span)?;
        self.emit(
            Instruction::NotNull {
                dst: cond,
                src: cur,
            },
            line,
        );
        self.emit(Instruction::Move { dst, src: cur }, line);
        Ok(self.emit_placeholder(Instruction::JumpIfTrue { cond, target: 0 }, line))
    }

    /// With `aliased`, `src_reg` is an alias of the source, so elements can be bound by reference.
    fn compile_destruct_assign(
        &mut self,
        items: &[Option<DestructItem>],
        src_reg: Reg,
        aliased: bool,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let line = self.line(span);
        if items.iter().all(Option::is_none) {
            return Err(self.prog.compile_error("Cannot use empty list", span));
        }
        let keyed = items.iter().flatten().any(|i| i.key.is_some());
        if keyed
            && items
                .iter()
                .any(|i| i.as_ref().is_none_or(|i| i.key.is_none()))
        {
            let msg = "Cannot mix keyed and unkeyed array entries in assignments";
            return Err(self.prog.compile_error(msg, span));
        }
        for (idx, item) in items.iter().enumerate() {
            let Some(item) = item else {
                continue;
            };
            let key_expr = item.key.clone().unwrap_or(Expr {
                kind: ExprKind::Int(idx as i64),
                span,
            });
            let by_ref = match &item.target {
                DestructTarget::Ref(_) => true,
                DestructTarget::Nested(sub) => has_ref_item(sub),
                DestructTarget::LValue(_) => false,
            };
            if by_ref && aliased {
                let (key_start, key_count) = self.compile_key_chain(&[key_expr], span)?;
                let slot = self.alloc_reg(span)?;
                self.emit(
                    Instruction::BindArrayElemRef {
                        dst_slot: slot,
                        base_slot: src_reg,
                        key_start,
                        key_count,
                        append: false,
                    },
                    line,
                );
                match &item.target {
                    DestructTarget::Nested(sub) => {
                        self.compile_destruct_assign(sub, slot, true, span)?;
                    }
                    DestructTarget::Ref(lv) | DestructTarget::LValue(lv) => {
                        let place = self.compile_place(lv, span)?;
                        self.set_place_ref(&place, slot, span)?;
                    }
                }
                continue;
            }
            let key = self.compile_expr(&key_expr)?;
            let place = match &item.target {
                DestructTarget::LValue(lv) | DestructTarget::Ref(lv) => {
                    Some(self.compile_place(lv, span)?)
                }
                DestructTarget::Nested(_) => None,
            };
            let elem = self.alloc_reg(span)?;
            self.emit(
                Instruction::ArrayGet {
                    dst: elem,
                    arr: src_reg,
                    key,
                    mode: FetchMode::List,
                    take: false,
                },
                line,
            );
            if let Some(place) = place {
                self.write_place(&place, elem, span)?;
            } else if let DestructTarget::Nested(sub) = &item.target {
                self.compile_destruct_assign(sub, elem, false, span)?;
            }
        }
        Ok(())
    }

    fn add_call_spec(&mut self, args: Vec<CallArg>) -> u32 {
        self.call_specs.push(CallSpec { args });
        self.call_specs.len() as u32 - 1
    }

    /// Whether parameter `index` of a call takes a reference, if that is known already.
    fn takes_ref(&self, callee: CalleeRef, index: usize) -> Option<bool> {
        let CalleeRef::Named(n) = callee else {
            return None;
        };
        let name = &self.fn_names[n as usize];
        // A namespaced function may shadow the built-in one.
        if name.fallback.is_some() {
            return None;
        }
        crate::native::takes_ref(&name.lower, index)
    }

    fn compile_call_spec(
        &mut self,
        args: &[CallArgExpr],
        callee: CalleeRef,
    ) -> Result<u32, Diagnostic> {
        let mut compiled = Vec::with_capacity(args.len());
        for (index, a) in args.iter().enumerate() {
            let span = a.value.span;
            let line = self.line(span);
            let name = a
                .name
                .as_ref()
                .map(|n| self.prog.add_const(Constant::Bytes(n.clone())));
            let mut arg = CallArg {
                name,
                reg: Reg(0),
                ref_slot: None,
                temporary: false,
                unpack: a.unpack,
            };
            let known = self.takes_ref(callee, index).filter(|_| name.is_none());
            match &a.value.kind {
                _ if a.unpack || known == Some(false) => arg.reg = self.compile_expr(&a.value)?,
                ExprKind::Variable(v) if v != b"this" && v != b"GLOBALS" => {
                    let slot = self.var_reg(v, span)?;
                    arg.ref_slot = Some(slot);
                    arg.reg = if known == Some(true) {
                        slot
                    } else {
                        // The callee reports an undefined variable, if it takes a value.
                        let dst = self.alloc_reg(span)?;
                        self.emit(Instruction::Move { dst, src: slot }, line);
                        dst
                    };
                }
                ExprKind::Index { .. }
                | ExprKind::PropertyFetch { .. }
                | ExprKind::StaticPropertyFetch { .. }
                | ExprKind::DynVariable(_) => {
                    let reg = self.alloc_reg(span)?;
                    let lv = lvalue_of(&a.value);
                    let mut by_ref = None;
                    if known.is_none() {
                        by_ref = Some(self.emit_placeholder(
                            Instruction::JumpIfRefArg {
                                callee,
                                index: index as u32,
                                target: 0,
                            },
                            line,
                        ));
                        if matches!(a.value.kind, ExprKind::Index { key: None, .. }) {
                            let msg = self.const_reg(
                                Constant::Bytes(b"Cannot use [] for reading".to_vec()),
                                span,
                            )?;
                            self.throw_error(msg, span)?;
                        } else {
                            let src = self.compile_expr(&a.value)?;
                            self.emit(Instruction::Move { dst: reg, src }, line);
                        }
                    }
                    let done = by_ref
                        .map(|_| self.emit_placeholder(Instruction::Jump { target: 0 }, line));
                    let at = self.current_pc();
                    if let Some(j) = by_ref {
                        self.patch_jump(j, at);
                    }
                    if let Some(lv) = lv {
                        let place = self.compile_place(&lv, span)?;
                        self.bind_place(&place, reg, line);
                    }
                    let end = self.current_pc();
                    if let Some(j) = done {
                        self.patch_jump(j, end);
                    }
                    arg.reg = reg;
                    arg.ref_slot = Some(reg);
                }
                kind => {
                    arg.reg = self.compile_expr(&a.value)?;
                    arg.temporary = matches!(
                        kind,
                        ExprKind::Call { .. }
                            | ExprKind::MethodCall { .. }
                            | ExprKind::StaticMethodCall { .. }
                            | ExprKind::NullsafeMethodCall { .. }
                            | ExprKind::New { .. }
                            | ExprKind::Assign { .. }
                            | ExprKind::Variable(_)
                    );
                    if arg.temporary {
                        arg.ref_slot = Some(arg.reg);
                    }
                }
            }
            compiled.push(arg);
        }
        Ok(self.add_call_spec(compiled))
    }

    /// Throw an `Error` with the message in `msg`.
    fn throw_error(&mut self, msg: Reg, span: Span) -> Result<(), Diagnostic> {
        let line = self.line(span);
        let call_spec = self.add_call_spec(vec![CallArg {
            name: None,
            reg: msg,
            ref_slot: None,
            temporary: false,
            unpack: false,
        }]);
        let class_name = self.const_name(b"Error".to_vec());
        let dst = self.alloc_reg(span)?;
        self.emit(
            Instruction::NewObject {
                dst,
                class_name,
                call_spec,
            },
            line,
        );
        self.emit(Instruction::Throw { src: dst }, line);
        Ok(())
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
        let next = idx + 1;
        self.next_reg = (next <= MAX_REGISTERS).then_some(next).ok_or_else(|| {
            Diagnostic::compile_error(
                "Function has too many variables or is nested too deeply",
                self.prog.source.path().to_path_buf(),
                self.prog.source.line_col(span.start),
            )
        })?;
        self.reg_states.push((TempState::Empty, self.cfg_epoch));
        Ok(Reg(idx))
    }

    fn reg_state(&self, reg: Reg) -> TempState {
        self.reg_states
            .get(reg.0 as usize)
            .map_or(TempState::Empty, |&(s, _)| s)
    }

    fn mark_scalar(&mut self, reg: Reg) {
        if let Some(entry) = self.reg_states.get_mut(reg.0 as usize)
            && (entry.0 != TempState::Owned || entry.1 == self.cfg_epoch)
        {
            *entry = (TempState::Scalar, self.cfg_epoch);
        }
    }

    fn mark_owned(&mut self, reg: Reg) {
        if let Some(entry) = self.reg_states.get_mut(reg.0 as usize) {
            *entry = (TempState::Owned, self.cfg_epoch);
        }
    }

    fn mark_empty(&mut self, reg: Reg) {
        if let Some(entry) = self.reg_states.get_mut(reg.0 as usize)
            && (entry.0 != TempState::Owned || entry.1 == self.cfg_epoch)
        {
            *entry = (TempState::Empty, self.cfg_epoch);
        }
    }

    fn update_reg_states(&mut self, instr: &Instruction) {
        use Instruction as I;
        match *instr {
            I::LoadConst { dst, constant } => {
                if matches!(
                    self.prog.constants[constant.0 as usize],
                    Constant::Null | Constant::Bool(_) | Constant::Int(_) | Constant::Float(_)
                ) {
                    self.mark_scalar(dst);
                } else {
                    self.mark_owned(dst);
                }
            }
            I::IssetVar { dst, .. }
            | I::IssetProp { dst, .. }
            | I::NotNull { dst, .. }
            | I::EmptyVar { dst, .. }
            | I::InstanceOf { dst, .. }
            | I::Sub { dst, .. }
            | I::Mul { dst, .. }
            | I::Div { dst, .. }
            | I::Mod { dst, .. }
            | I::Pow { dst, .. }
            | I::BitAnd { dst, .. }
            | I::BitOr { dst, .. }
            | I::BitXor { dst, .. }
            | I::ShiftLeft { dst, .. }
            | I::ShiftRight { dst, .. }
            | I::Spaceship { dst, .. }
            | I::Plus { dst, .. }
            | I::Neg { dst, .. }
            | I::Not { dst, .. }
            | I::BitNot { dst, .. }
            | I::CastInt { dst, .. }
            | I::CastFloat { dst, .. }
            | I::CastBool { dst, .. }
            | I::ToBool { dst, .. }
            | I::Eq { dst, .. }
            | I::Neq { dst, .. }
            | I::Identical { dst, .. }
            | I::NotIdentical { dst, .. }
            | I::Lt { dst, .. }
            | I::Lte { dst, .. }
            | I::Gt { dst, .. }
            | I::Gte { dst, .. } => self.mark_scalar(dst),
            I::IssetElem {
                dst,
                arr,
                key,
                take,
                ..
            } => {
                if take {
                    self.mark_empty(arr);
                }
                self.mark_empty(key);
                self.mark_scalar(dst);
            }
            I::UnsetVar { slot } => self.mark_empty(slot),
            I::StoreVar { src, .. } | I::ConcatVar { src, .. } => self.mark_empty(src),
            I::ArrayPush { val, .. } => self.mark_empty(val),
            I::ArrayInitSet { key, val, .. } => {
                self.mark_empty(key);
                self.mark_empty(val);
            }
            I::ArraySpread { src, .. } => self.mark_empty(src),
            I::ArrayGet { dst, arr, take, .. } => {
                if take {
                    self.mark_empty(arr);
                }
                self.mark_owned(dst);
            }
            I::ArrayPathAssign {
                dst,
                key_start,
                key_count,
                val,
                ..
            }
            | I::PropPathAssign {
                dst,
                key_start,
                key_count,
                val,
                ..
            } => {
                self.mark_empty(val);
                for i in 0..key_count {
                    self.mark_empty(Reg(key_start.0 + i));
                }
                self.mark_owned(dst);
            }
            I::ArrayPathUpdate {
                dst,
                key_start,
                key_count,
                ..
            } => {
                for i in 0..key_count {
                    self.mark_empty(Reg(key_start.0 + i));
                }
                self.mark_owned(dst);
            }
            I::ArrayPathUnset {
                key_start,
                key_count,
                ..
            }
            | I::SetElemRef {
                key_start,
                key_count,
                ..
            } => {
                for i in 0..key_count {
                    self.mark_empty(Reg(key_start.0 + i));
                }
            }
            I::BindArrayElemRef {
                dst_slot,
                key_start,
                key_count,
                ..
            }
            | I::BindPropElemRef {
                dst_slot,
                key_start,
                key_count,
                ..
            } => {
                for i in 0..key_count {
                    self.mark_empty(Reg(key_start.0 + i));
                }
                self.mark_owned(dst_slot);
            }
            I::Move { dst, .. }
            | I::AssignVar { dst, .. }
            | I::ReadVar { dst, .. }
            | I::ReadConst { dst, .. }
            | I::NewArray { dst }
            | I::ReadDynVar { dst, .. }
            | I::Add { dst, .. }
            | I::Concat { dst, .. }
            | I::CastString { dst, .. }
            | I::CastArray { dst, .. }
            | I::CastObject { dst, .. }
            | I::MakeClosure { dst, .. }
            | I::MakeCallable { dst, .. }
            | I::CallNamed { dst, .. }
            | I::CallValue { dst, .. }
            | I::NewObject { dst, .. }
            | I::CloneObj { dst, .. }
            | I::PropGet { dst, .. }
            | I::PropSet { dst, .. }
            | I::PropUpdate { dst, .. }
            | I::CallMethod { dst, .. }
            | I::CallStaticMethod { dst, .. }
            | I::StaticPropGet { dst, .. }
            | I::StaticPropSet { dst, .. }
            | I::ClassConstGet { dst, .. }
            | I::Yield { dst, .. }
            | I::IncludeFile { dst, .. } => self.mark_owned(dst),
            I::IncVar { dst: Some(dst), .. } | I::DecVar { dst: Some(dst), .. } => {
                self.mark_owned(dst);
            }
            I::IncVar { dst: None, .. } | I::DecVar { dst: None, .. } => {}
            I::BindVarRef { dst_slot, .. }
            | I::BindPropRef { dst_slot, .. }
            | I::BindStaticRef { dst_slot, .. }
            | I::BindDynVar { dst_slot, .. }
            | I::BindGlobal { slot: dst_slot, .. } => self.mark_owned(dst_slot),
            I::BindStatic { slot, .. } => {
                self.mark_owned(slot);
                self.cfg_epoch += 1;
            }
            I::ForeachNext {
                key_slot, val_slot, ..
            } => {
                if let Some(ks) = key_slot {
                    self.mark_owned(ks);
                }
                self.mark_owned(val_slot);
                self.cfg_epoch += 1;
            }
            I::Jump { .. }
            | I::JumpFinally { .. }
            | I::JumpIfFalse { .. }
            | I::JumpIfTrue { .. }
            | I::InitParam { .. }
            | I::JumpIfRefArg { .. }
            | I::EnterFinally
            | I::EndFinally => {
                self.cfg_epoch += 1;
            }
            I::ArrayPushRef { .. }
            | I::SetPropRef { .. }
            | I::SetStaticRef { .. }
            | I::SetDynVarRef { .. }
            | I::UnsetDynVar { .. }
            | I::ForeachBegin { .. }
            | I::ForeachEnd
            | I::DefineConst { .. }
            | I::DeclareFunction { .. }
            | I::DeclareAnonClass { .. }
            | I::DeclareClass { .. }
            | I::MatchError { .. }
            | I::AssignProps { .. }
            | I::PropUnset { .. }
            | I::PropPathUnset { .. }
            | I::Throw { .. }
            | I::Return { .. }
            | I::Echo { .. }
            | I::Exit { .. }
            | I::PushSuppress
            | I::PopSuppress
            | I::Halt => {}
        }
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
        let mut temps: Vec<Reg> = self.stmt_temps.drain(mark..).collect();
        // Recycled registers are listed once per use, and may be free already.
        let mut seen = HashSet::new();
        temps.retain(|reg| seen.insert(reg.0));
        for reg in temps {
            if self.reg_state(reg) == TempState::Owned {
                self.emit(Instruction::UnsetVar { slot: reg }, line);
            }
            if !self.free_temps.contains(&reg) {
                self.free_temps.push(reg);
            }
        }
    }

    /// Reuse the registers of temporaries that later code no longer reads. Their values are
    /// dropped when the register is overwritten or the statement ends.
    fn recycle_temps_since(&mut self, mark: usize) {
        for &reg in &self.stmt_temps[mark..] {
            if !self.free_temps.contains(&reg) {
                self.free_temps.push(reg);
            }
        }
    }

    fn current_pc(&self) -> u32 {
        self.instructions.len() as u32
    }

    fn emit(&mut self, instr: Instruction, line: u32) {
        self.update_reg_states(&instr);
        self.instructions.push(instr);
        self.line_map.push(line);
    }

    fn emit_placeholder(&mut self, instr: Instruction, line: u32) -> usize {
        let idx = self.instructions.len();
        self.emit(instr, line);
        idx
    }

    fn patch_jump(&mut self, idx: usize, target: u32) {
        self.cfg_epoch += 1;
        match &mut self.instructions[idx] {
            Instruction::Jump { target: t }
            | Instruction::JumpFinally { target: t, .. }
            | Instruction::BindStatic { target: t, .. }
            | Instruction::InitParam { target: t, .. }
            | Instruction::JumpIfRefArg { target: t, .. }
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

/// A writable location with its operands already evaluated.
#[derive(Debug, Clone, Copy)]
enum Place {
    Var {
        slot: Reg,
        name: ConstId,
    },
    DynVar {
        name: Reg,
        global: bool,
    },
    Elem {
        slot: Reg,
        key_start: Reg,
        key_count: u32,
        append: bool,
    },
    Prop {
        obj: Reg,
        prop: NameRef,
    },
    PropElem {
        obj: Reg,
        prop: NameRef,
        key_start: Reg,
        key_count: u32,
        append: bool,
    },
    Static {
        class: NameRef,
        prop: NameRef,
    },
}

/// The location an expression denotes, if it can be written or referenced.
fn lvalue_of(expr: &Expr) -> Option<LValue> {
    Some(match &expr.kind {
        ExprKind::Variable(name) => LValue::Var(name.clone()),
        ExprKind::DynVariable(name) => LValue::DynVar(name.clone()),
        ExprKind::PropertyFetch { object, name } => LValue::Property {
            object: object.clone(),
            name: name.clone(),
        },
        ExprKind::StaticPropertyFetch { class, name } => LValue::StaticProperty {
            class: class.clone(),
            name: name.clone(),
        },
        ExprKind::Index { target, key } => {
            let base = match lvalue_of(target) {
                // Merge `$a[x][y]` into one path.
                Some(LValue::Index {
                    base,
                    mut keys,
                    append: false,
                }) => {
                    keys.extend(key.iter().map(|k| (**k).clone()));
                    return Some(LValue::Index {
                        base,
                        keys,
                        append: key.is_none(),
                    });
                }
                Some(base) => base,
                None => LValue::Temp(target.clone()),
            };
            LValue::Index {
                base: Box::new(base),
                keys: key.iter().map(|k| (**k).clone()).collect(),
                append: key.is_none(),
            }
        }
        _ => return None,
    })
}

/// The expression that reads a location.
fn expr_of(lv: &LValue, span: Span) -> Expr {
    let kind = match lv {
        LValue::Var(name) => ExprKind::Variable(name.clone()),
        LValue::DynVar(name) => ExprKind::DynVariable(name.clone()),
        LValue::Temp(e) => return (**e).clone(),
        LValue::Property { object, name } => ExprKind::PropertyFetch {
            object: object.clone(),
            name: name.clone(),
        },
        LValue::StaticProperty { class, name } => ExprKind::StaticPropertyFetch {
            class: class.clone(),
            name: name.clone(),
        },
        LValue::Index { base, keys, append } => {
            let index = |target: Expr, key: Option<Expr>| Expr {
                kind: ExprKind::Index {
                    target: Box::new(target),
                    key: key.map(Box::new),
                },
                span,
            };
            let mut cur = expr_of(base, span);
            for k in keys {
                cur = index(cur, Some(k.clone()));
            }
            return if *append { index(cur, None) } else { cur };
        }
    };
    Expr { kind, span }
}

fn has_ref_item(items: &[Option<DestructItem>]) -> bool {
    items.iter().flatten().any(|i| match &i.target {
        DestructTarget::Ref(_) => true,
        DestructTarget::Nested(sub) => has_ref_item(sub),
        DestructTarget::LValue(_) => false,
    })
}

/// Variables of the enclosing function an arrow function uses, in order of appearance.
struct FreeVars<'a> {
    bound: HashSet<Vec<u8>>,
    out: &'a mut Vec<Vec<u8>>,
}

fn collect_free_vars(expr: &Expr, bound: &HashSet<Vec<u8>>, out: &mut Vec<Vec<u8>>) {
    let mut vars = FreeVars {
        bound: bound.clone(),
        out,
    };
    vars.expr(expr);
}

impl FreeVars<'_> {
    fn var(&mut self, name: &[u8]) {
        if name != b"this" && !self.bound.contains(name) && !self.out.iter().any(|n| n == name) {
            self.out.push(name.to_vec());
        }
    }

    fn name(&mut self, name: &Name) {
        if let Name::Dynamic(e) = name {
            self.expr(e);
        }
    }

    fn args(&mut self, args: &[CallArgExpr]) {
        for a in args {
            self.expr(&a.value);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Variable(name) => self.var(name),
            ExprKind::Array(items) => {
                for item in items {
                    if let Some(k) = &item.key {
                        self.expr(k);
                    }
                    self.expr(&item.value);
                }
            }
            ExprKind::Index { target, key } => {
                self.expr(target);
                if let Some(k) = key {
                    self.expr(k);
                }
            }
            ExprKind::PropertyFetch { object, name }
            | ExprKind::NullsafePropertyFetch { object, name } => {
                self.expr(object);
                self.name(name);
            }
            ExprKind::MethodCall { object, name, args }
            | ExprKind::NullsafeMethodCall { object, name, args } => {
                self.expr(object);
                self.name(name);
                self.args(args);
            }
            ExprKind::StaticPropertyFetch { class, name }
            | ExprKind::ClassConstFetch { class, name } => {
                self.name(class);
                self.name(name);
            }
            ExprKind::StaticMethodCall { class, name, args } => {
                self.name(class);
                self.name(name);
                self.args(args);
            }
            ExprKind::InstanceOf { expr, class } => {
                self.expr(expr);
                self.name(class);
            }
            ExprKind::Paren(inner)
            | ExprKind::DynVariable(inner)
            | ExprKind::FirstClassCallable(inner)
            | ExprKind::Throw(inner)
            | ExprKind::Print(inner)
            | ExprKind::YieldFrom(inner)
            | ExprKind::GlobalName(inner)
            | ExprKind::Clone(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Empty(inner)
            | ExprKind::ErrorSuppress(inner)
            | ExprKind::Exit(Some(inner))
            | ExprKind::Include { path: inner, .. } => self.expr(inner),
            ExprKind::CloneWith(args) => self.args(args),
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Logical { lhs, rhs, .. }
            | ExprKind::Pipe {
                value: lhs,
                callee: rhs,
            }
            | ExprKind::Coalesce { lhs, rhs } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                self.expr(cond);
                if let Some(e) = then_expr {
                    self.expr(e);
                }
                self.expr(else_expr);
            }
            ExprKind::Match { subject, arms } => {
                self.expr(subject);
                for arm in arms {
                    for c in arm.conds.iter().flatten() {
                        self.expr(c);
                    }
                    self.expr(&arm.body);
                }
            }
            ExprKind::Call { callee, args } => {
                match callee {
                    CallTarget::Expr(e) => self.expr(e),
                    // `compact('x')` names variables in strings.
                    CallTarget::Named(n)
                        if n.strip_prefix(b"\\")
                            .unwrap_or(n)
                            .eq_ignore_ascii_case(b"compact") =>
                    {
                        for a in args {
                            if let ExprKind::Bytes(name) = &a.value.kind {
                                self.var(name);
                            }
                        }
                    }
                    CallTarget::Named(_) => {}
                }
                self.args(args);
            }
            ExprKind::New { class_target, args } => {
                if let NewTarget::Expr(e) = class_target {
                    self.expr(e);
                }
                self.args(args);
            }
            ExprKind::Assign { target, value }
            | ExprKind::CompoundAssign { target, value, .. }
            | ExprKind::CoalesceAssign { target, value } => {
                self.lvalue(target);
                self.expr(value);
            }
            ExprKind::AssignRef { target, source } => {
                self.lvalue(target);
                self.lvalue(source);
            }
            ExprKind::DestructAssign { items, value } => {
                self.destruct(items);
                self.expr(value);
            }
            ExprKind::Update { target, .. } => self.lvalue(target),
            ExprKind::Isset(targets) => {
                for t in targets {
                    self.expr(t);
                }
            }
            ExprKind::Yield { key, val } => {
                for e in [key, val].into_iter().flatten() {
                    self.expr(e);
                }
            }
            ExprKind::Closure { uses, .. } => {
                for u in uses {
                    self.var(&u.name);
                }
            }
            ExprKind::ArrowFunction { params, expr, .. } => {
                let mut inner = FreeVars {
                    bound: self.bound.clone(),
                    out: self.out,
                };
                inner.bound.extend(params.iter().map(|p| p.name.clone()));
                inner.expr(expr);
            }
            ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bytes(_)
            | ExprKind::ConstFetch(_)
            | ExprKind::MagicDir
            | ExprKind::MagicFile
            | ExprKind::MagicLine(_)
            | ExprKind::EmptySlot
            | ExprKind::Exit(None) => {}
        }
    }

    fn lvalue(&mut self, lv: &LValue) {
        match lv {
            LValue::Var(name) => self.var(name),
            LValue::DynVar(e) | LValue::Temp(e) => self.expr(e),
            LValue::Property { object, name } => {
                self.expr(object);
                self.name(name);
            }
            LValue::StaticProperty { class, name } => {
                self.name(class);
                self.name(name);
            }
            LValue::Index { base, keys, .. } => {
                self.lvalue(base);
                for k in keys {
                    self.expr(k);
                }
            }
        }
    }

    fn destruct(&mut self, items: &[Option<DestructItem>]) {
        for item in items.iter().flatten() {
            if let Some(k) = &item.key {
                self.expr(k);
            }
            match &item.target {
                DestructTarget::LValue(lv) | DestructTarget::Ref(lv) => self.lvalue(lv),
                DestructTarget::Nested(sub) => self.destruct(sub),
            }
        }
    }
}
