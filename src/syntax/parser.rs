use crate::bytecode::{ClassKind, IncludeKind, TypeHint, Visibility};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    ArrayItem, AttributeDecl, BinaryOp, CallArgExpr, CallTarget, CastKind, CatchBlock,
    ClassConstDecl, ClassDecl, ClosureUse, DestructItem, DestructTarget, EnumCaseDecl, Expr,
    ExprKind, LValue, LogicalOp, MatchArm, MethodDecl, NewTarget, Param, Program, PropertyDecl,
    Stmt, StmtKind, SwitchCase, UnaryOp, UseItem,
};
use crate::syntax::lexer::{StringPart, Token, TokenKind};

const MAX_PARSE_DEPTH: usize = 256;
/// Operators and postfixes chained in one expression. Each deepens the tree by one level, and
/// the compiler recurses over it.
const MAX_CHAIN: usize = 10_000;

/// Parse a token stream into an AST. Whole-unit validation ensures no statement runs on parse error.
pub fn parse(source: &SourceFile, tokens: &[Token]) -> Result<Program, Diagnostic> {
    let mut parser = Parser {
        source,
        tokens,
        pos: 0,
        depth: 0,
        strict_types: false,
    };
    parser.parse_program()
}

struct Parser<'a> {
    source: &'a SourceFile,
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
    strict_types: bool,
}

impl<'a> Parser<'a> {
    fn parse_program(&mut self) -> Result<Program, Diagnostic> {
        let mut statements = Vec::new();
        while !self.at_eof() {
            if matches!(self.peek().kind, TokenKind::CloseTag) {
                self.pos += 1;
                continue;
            }
            if matches!(self.peek().kind, TokenKind::Declare) {
                self.parse_declare_stmt()?;
                continue;
            }
            statements.push(self.parse_stmt()?);
        }
        Ok(Program {
            strict_types: self.strict_types,
            statements,
        })
    }

    fn parse_declare_stmt(&mut self) -> Result<(), Diagnostic> {
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        loop {
            let directive = self.expect_ident()?;
            self.expect_kind(&TokenKind::Assign)?;
            let val_tok = self.peek().clone();
            if directive.eq_ignore_ascii_case(b"strict_types") {
                match val_tok.kind {
                    TokenKind::Int(0) => {
                        self.strict_types = false;
                        self.pos += 1;
                    }
                    TokenKind::Int(1) => {
                        self.strict_types = true;
                        self.pos += 1;
                    }
                    _ => {
                        return Err(self.parse_error(
                            "strict_types declaration must have 0 or 1 as its value",
                            val_tok.span,
                        ));
                    }
                }
            } else {
                let _ = self.parse_expr(0)?;
            }
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen)?;
        self.expect_stmt_end()?;
        Ok(())
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(self.parse_error("Maximum nesting depth exceeded", self.peek().span));
        }
        self.depth += 1;
        let res = self.parse_stmt_inner();
        self.depth -= 1;
        res
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::InlineHtml(bytes) => {
                self.pos += 1;
                Ok(Stmt {
                    kind: StmtKind::InlineHtml(bytes),
                    span: tok.span,
                })
            }
            TokenKind::Semicolon => {
                self.pos += 1;
                Ok(Stmt {
                    kind: StmtKind::Nop,
                    span: tok.span,
                })
            }
            TokenKind::LBrace => self.parse_block(),
            TokenKind::Namespace => self.parse_namespace_stmt(),
            TokenKind::Use => self.parse_use_import_stmt(),
            TokenKind::HashLBracket => {
                let attrs = self.parse_attributes()?;
                match self.peek().kind {
                    TokenKind::Class
                    | TokenKind::Interface
                    | TokenKind::Trait
                    | TokenKind::Enum
                    | TokenKind::Abstract
                    | TokenKind::Final
                    | TokenKind::Readonly => self.parse_class_like_decl(attrs),
                    TokenKind::Function if self.is_named_function_decl() => {
                        self.parse_function_decl(attrs)
                    }
                    _ => Err(self.unexpected_token(self.peek())),
                }
            }
            TokenKind::Class
            | TokenKind::Interface
            | TokenKind::Trait
            | TokenKind::Enum
            | TokenKind::Abstract
            | TokenKind::Final
            | TokenKind::Readonly => self.parse_class_like_decl(Vec::new()),
            TokenKind::Echo => self.parse_echo_stmt(),
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::While => self.parse_while_stmt(),
            TokenKind::Do => self.parse_do_while_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Foreach => self.parse_foreach_stmt(),
            TokenKind::Switch => self.parse_switch_stmt(),
            TokenKind::Break => self.parse_jump_stmt(true),
            TokenKind::Continue => self.parse_jump_stmt(false),
            TokenKind::Unset => self.parse_unset_stmt(),
            TokenKind::Global => self.parse_global_stmt(),
            TokenKind::Static
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Variable(_))
                ) =>
            {
                self.parse_static_vars_stmt()
            }
            TokenKind::Const => self.parse_const_decl_stmt(),
            TokenKind::Function if self.is_named_function_decl() => {
                self.parse_function_decl(Vec::new())
            }
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::Throw => self.parse_throw_stmt(),
            TokenKind::Try => self.parse_try_stmt(),
            _ => {
                let expr = self.parse_expr(0)?;
                let end_span = self.expect_stmt_end()?;
                let span = expr.span.merge(end_span);
                Ok(Stmt {
                    kind: StmtKind::Expr(expr),
                    span,
                })
            }
        }
    }

    fn is_named_function_decl(&self) -> bool {
        let mut idx = self.pos + 1;
        if matches!(self.tokens.get(idx).map(|t| &t.kind), Some(TokenKind::Amp)) {
            idx += 1;
        }
        matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Ident(_))
        )
    }

    fn parse_namespace_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let name = if matches!(self.peek().kind, TokenKind::LBrace) {
            None
        } else {
            Some(self.parse_qualified_name()?)
        };
        if matches!(self.peek().kind, TokenKind::LBrace) {
            let (body, end) = self.parse_block_stmts()?;
            Ok(Stmt {
                kind: StmtKind::Namespace {
                    name,
                    body: Some(body),
                },
                span: start.merge(end),
            })
        } else {
            let end = self.expect_stmt_end()?;
            Ok(Stmt {
                kind: StmtKind::Namespace { name, body: None },
                span: start.merge(end),
            })
        }
    }

    fn parse_use_import_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        // Support `use function ...;` and `use const ...;`
        if matches!(self.peek().kind, TokenKind::Function | TokenKind::Const) {
            self.pos += 1;
        }
        let mut items = Vec::new();
        loop {
            let fqn = self.parse_qualified_name()?;
            let clean_fqn = fqn.strip_prefix(b"\\").unwrap_or(&fqn).to_vec();
            if matches!(self.peek().kind, TokenKind::Backslash)
                && matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::LBrace)
                )
            {
                // Group use: `use Foo\Bar\{Baz, Qux as Q};`
                self.pos += 2;
                while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                    if matches!(self.peek().kind, TokenKind::Function | TokenKind::Const) {
                        self.pos += 1;
                    }
                    let sub = self.parse_qualified_name()?;
                    let mut full = clean_fqn.clone();
                    full.push(b'\\');
                    full.extend_from_slice(sub.strip_prefix(b"\\").unwrap_or(&sub));
                    let alias = if matches!(self.peek().kind, TokenKind::As) {
                        self.pos += 1;
                        self.expect_ident()?
                    } else {
                        full.rsplit(|&b| b == b'\\')
                            .next()
                            .unwrap_or(&full)
                            .to_vec()
                    };
                    items.push(UseItem { fqn: full, alias });
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect_kind(&TokenKind::RBrace)?;
                break;
            }
            let alias = if matches!(self.peek().kind, TokenKind::As) {
                self.pos += 1;
                self.expect_ident()?
            } else {
                clean_fqn
                    .rsplit(|&b| b == b'\\')
                    .next()
                    .unwrap_or(&clean_fqn)
                    .to_vec()
            };
            items.push(UseItem {
                fqn: clean_fqn,
                alias,
            });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::UseImport(items),
            span: start.merge(end),
        })
    }

    fn parse_global_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let mut vars = vec![self.expect_variable()?];
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.pos += 1;
            vars.push(self.expect_variable()?);
        }
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Global(vars),
            span: start.merge(end),
        })
    }

    fn parse_static_vars_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let mut vars = Vec::new();
        loop {
            let name = self.expect_variable()?;
            let init = if matches!(self.peek().kind, TokenKind::Assign) {
                self.pos += 1;
                Some(self.parse_expr(0)?)
            } else {
                None
            };
            vars.push((name, init));
            if !matches!(self.peek().kind, TokenKind::Comma) {
                break;
            }
            self.pos += 1;
        }
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::StaticVars(vars),
            span: start.merge(end),
        })
    }

    fn parse_const_decl_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            let name = self.expect_ident()?;
            self.expect_kind(&TokenKind::Assign)?;
            let val = self.parse_expr(0)?;
            items.push((name, val));
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::ConstDecl(items),
            span: start.merge(end),
        })
    }

    fn parse_attributes(&mut self) -> Result<Vec<AttributeDecl>, Diagnostic> {
        let mut attrs = Vec::new();
        while matches!(self.peek().kind, TokenKind::HashLBracket) {
            let group_start = self.peek().span;
            self.pos += 1;
            loop {
                let a_start = self.peek().span;
                let name = self.parse_qualified_name()?;
                let (args, a_end) = if matches!(self.peek().kind, TokenKind::LParen) {
                    let (call_args, end) = self.parse_call_args()?;
                    (call_args.into_iter().map(|a| a.value).collect(), end)
                } else {
                    (Vec::new(), self.tokens[self.pos - 1].span)
                };
                attrs.push(AttributeDecl {
                    name,
                    args,
                    span: a_start.merge(a_end),
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                    if matches!(self.peek().kind, TokenKind::RBracket) {
                        break;
                    }
                } else {
                    break;
                }
            }
            let _ = group_start;
            self.expect_kind(&TokenKind::RBracket)?;
        }
        Ok(attrs)
    }

    fn parse_class_like_decl(
        &mut self,
        attributes: Vec<AttributeDecl>,
    ) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        let mut is_abstract = false;
        let mut is_final = false;
        let mut is_readonly = false;
        loop {
            match self.peek().kind {
                TokenKind::Abstract => {
                    is_abstract = true;
                    self.pos += 1;
                }
                TokenKind::Final => {
                    is_final = true;
                    self.pos += 1;
                }
                TokenKind::Readonly => {
                    is_readonly = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        let kind = match self.peek().kind {
            TokenKind::Class => {
                self.pos += 1;
                if is_abstract {
                    ClassKind::AbstractClass
                } else if is_final {
                    ClassKind::FinalClass
                } else {
                    ClassKind::Class
                }
            }
            TokenKind::Interface => {
                self.pos += 1;
                ClassKind::Interface
            }
            TokenKind::Trait => {
                self.pos += 1;
                ClassKind::Trait
            }
            TokenKind::Enum => {
                self.pos += 1;
                ClassKind::Enum
            }
            _ => return Err(self.unexpected_token(self.peek())),
        };
        let name = self.expect_ident()?;

        let mut enum_backing = None;
        if kind == ClassKind::Enum && matches!(self.peek().kind, TokenKind::Colon) {
            self.pos += 1;
            enum_backing = self.try_parse_type_hint()?;
        }

        let mut parent = None;
        let mut interfaces = Vec::new();
        if matches!(self.peek().kind, TokenKind::Extends) {
            self.pos += 1;
            if kind == ClassKind::Interface {
                interfaces.push(self.parse_qualified_name()?);
                while matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                    interfaces.push(self.parse_qualified_name()?);
                }
            } else {
                parent = Some(self.parse_qualified_name()?);
            }
        }
        if matches!(self.peek().kind, TokenKind::Implements) {
            self.pos += 1;
            interfaces.push(self.parse_qualified_name()?);
            while matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
                interfaces.push(self.parse_qualified_name()?);
            }
        }

        self.expect_kind(&TokenKind::LBrace)?;
        let mut traits = Vec::new();
        let mut properties = Vec::new();
        let mut constants = Vec::new();
        let mut methods = Vec::new();
        let mut enum_cases = Vec::new();

        while !self.at_eof() && !matches!(self.peek().kind, TokenKind::RBrace) {
            if matches!(self.peek().kind, TokenKind::Use) {
                self.pos += 1;
                traits.push(self.parse_qualified_name()?);
                while matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                    traits.push(self.parse_qualified_name()?);
                }
                self.expect_kind(&TokenKind::Semicolon)?;
                continue;
            }

            let member_attrs = if matches!(self.peek().kind, TokenKind::HashLBracket) {
                self.parse_attributes()?
            } else {
                Vec::new()
            };

            if kind == ClassKind::Enum && matches!(self.peek().kind, TokenKind::Case) {
                let c_start = self.peek().span;
                self.pos += 1;
                let cname = self.expect_member_name()?;
                let val = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.pos += 1;
                    Some(self.parse_expr(0)?)
                } else {
                    None
                };
                let c_end = self.expect_kind(&TokenKind::Semicolon)?;
                enum_cases.push(EnumCaseDecl {
                    name: cname,
                    value: val,
                    span: c_start.merge(c_end),
                });
                continue;
            }

            let m_start = self.peek().span;
            let mut visibility = Visibility::Public;
            let mut is_static = false;
            let mut m_abstract = false;
            let mut m_final = false;
            let mut m_readonly = false;
            loop {
                match self.peek().kind {
                    TokenKind::Public => {
                        visibility = Visibility::Public;
                        self.pos += 1;
                    }
                    TokenKind::Protected => {
                        visibility = Visibility::Protected;
                        self.pos += 1;
                    }
                    TokenKind::Private => {
                        visibility = Visibility::Private;
                        self.pos += 1;
                    }
                    TokenKind::Static => {
                        is_static = true;
                        self.pos += 1;
                    }
                    TokenKind::Abstract => {
                        m_abstract = true;
                        self.pos += 1;
                    }
                    TokenKind::Final => {
                        m_final = true;
                        self.pos += 1;
                    }
                    TokenKind::Readonly => {
                        m_readonly = true;
                        self.pos += 1;
                    }
                    _ => break,
                }
            }

            if matches!(self.peek().kind, TokenKind::Const) {
                self.pos += 1;
                // Optional PHP 8.3+ typed class constant (e.g., `public const string FOO = 'x';`)
                let saved_pos = self.pos;
                if self.try_parse_type_hint()?.is_some()
                    && !matches!(self.peek().kind, TokenKind::Assign)
                {
                    // Type hint consumed cleanly before constant name.
                } else {
                    self.pos = saved_pos;
                }
                let cname = self.expect_member_name()?;
                self.expect_kind(&TokenKind::Assign)?;
                let value = self.parse_expr(0)?;
                let end = self.expect_kind(&TokenKind::Semicolon)?;
                constants.push(ClassConstDecl {
                    name: cname,
                    visibility,
                    value,
                    span: m_start.merge(end),
                });
            } else if matches!(self.peek().kind, TokenKind::Function) {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::Amp) {
                    self.pos += 1;
                }
                let mname = self.expect_member_name()?;
                let params = self.parse_param_list()?;
                let return_type = self.parse_optional_return_type()?;
                let (body, end) = if matches!(self.peek().kind, TokenKind::Semicolon) {
                    let s = self.peek().span;
                    self.pos += 1;
                    (None, s)
                } else {
                    let (b, s) = self.parse_block_stmts()?;
                    (Some(b), s)
                };
                methods.push(MethodDecl {
                    name: mname,
                    visibility,
                    is_static,
                    is_abstract: m_abstract || kind == ClassKind::Interface,
                    is_final: m_final,
                    params,
                    return_type,
                    attributes: member_attrs,
                    body,
                    span: m_start.merge(end),
                });
            } else {
                // Property declaration: `[type] $name [= default];`
                let type_hint = self.try_parse_type_hint()?;
                loop {
                    let pname = self.expect_variable()?;
                    let default_expr = if matches!(self.peek().kind, TokenKind::Assign) {
                        self.pos += 1;
                        Some(self.parse_expr(0)?)
                    } else {
                        None
                    };
                    let p_end = self.tokens[self.pos - 1].span;
                    properties.push(PropertyDecl {
                        name: pname,
                        visibility,
                        is_static,
                        is_readonly: m_readonly || is_readonly,
                        type_hint: type_hint.clone(),
                        default_expr,
                        attributes: member_attrs.clone(),
                        span: m_start.merge(p_end),
                    });
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect_kind(&TokenKind::Semicolon)?;
            }
        }

        let end = self.expect_kind(&TokenKind::RBrace)?;
        let span = start.merge(end);
        Ok(Stmt {
            kind: StmtKind::ClassDecl(ClassDecl {
                name,
                kind,
                is_readonly,
                parent,
                interfaces,
                traits,
                properties,
                constants,
                methods,
                attributes,
                enum_backing,
                enum_cases,
                span,
            }),
            span,
        })
    }

    fn parse_block(&mut self) -> Result<Stmt, Diagnostic> {
        let (stmts, span) = self.parse_block_stmts()?;
        Ok(Stmt {
            kind: StmtKind::Block(stmts),
            span,
        })
    }

    fn parse_block_stmts(&mut self) -> Result<(Vec<Stmt>, Span), Diagnostic> {
        let start = self.expect_kind(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while !self.at_eof() && !matches!(self.peek().kind, TokenKind::RBrace) {
            if matches!(self.peek().kind, TokenKind::CloseTag) {
                self.pos += 1;
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        let end = self.expect_kind(&TokenKind::RBrace)?;
        Ok((stmts, start.merge(end)))
    }

    fn parse_echo_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let mut exprs = vec![self.parse_expr(0)?];
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.pos += 1;
            exprs.push(self.parse_expr(0)?);
        }
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Echo(exprs),
            span: start.merge(end),
        })
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let cond = self.parse_expr(0)?;
        self.expect_kind(&TokenKind::RParen)?;
        let then_branch = Box::new(self.parse_stmt()?);
        let mut end = then_branch.span;

        let else_branch = if matches!(self.peek().kind, TokenKind::ElseIf) {
            let elif = self.parse_if_stmt()?;
            end = elif.span;
            Some(Box::new(elif))
        } else if matches!(self.peek().kind, TokenKind::Else) {
            self.pos += 1;
            let eb = self.parse_stmt()?;
            end = eb.span;
            Some(Box::new(eb))
        } else {
            None
        };

        Ok(Stmt {
            kind: StmtKind::If {
                cond,
                then_branch,
                else_branch,
            },
            span: start.merge(end),
        })
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let cond = self.parse_expr(0)?;
        self.expect_kind(&TokenKind::RParen)?;
        let body = Box::new(self.parse_stmt()?);
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::While { cond, body },
            span,
        })
    }

    fn parse_do_while_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let body = Box::new(self.parse_stmt()?);
        self.expect_kind(&TokenKind::While)?;
        self.expect_kind(&TokenKind::LParen)?;
        let cond = self.parse_expr(0)?;
        self.expect_kind(&TokenKind::RParen)?;
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::DoWhile { body, cond },
            span: start.merge(end),
        })
    }

    fn parse_for_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let init = self.parse_expr_list_until(&TokenKind::Semicolon)?;
        self.expect_kind(&TokenKind::Semicolon)?;
        let cond = self.parse_expr_list_until(&TokenKind::Semicolon)?;
        self.expect_kind(&TokenKind::Semicolon)?;
        let step = self.parse_expr_list_until(&TokenKind::RParen)?;
        self.expect_kind(&TokenKind::RParen)?;
        let body = Box::new(self.parse_stmt()?);
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::For {
                init,
                cond,
                step,
                body,
            },
            span,
        })
    }

    fn parse_foreach_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let iterable = self.parse_expr(0)?;
        let iterable_var = match &iterable.kind {
            ExprKind::Variable(v) => Some(v.clone()),
            _ => None,
        };
        self.expect_kind(&TokenKind::As)?;

        let mut by_ref = false;
        if matches!(self.peek().kind, TokenKind::Amp) {
            by_ref = true;
            self.pos += 1;
        }
        let first_var = self.expect_variable()?;

        let (key_var, val_var) = if matches!(self.peek().kind, TokenKind::FatArrow) {
            if by_ref {
                return Err(self.parse_error("Key element cannot be a reference", self.peek().span));
            }
            self.pos += 1;
            if matches!(self.peek().kind, TokenKind::Amp) {
                by_ref = true;
                self.pos += 1;
            }
            let v = self.expect_variable()?;
            (Some(first_var), v)
        } else {
            (None, first_var)
        };

        self.expect_kind(&TokenKind::RParen)?;
        let body = Box::new(self.parse_stmt()?);
        let span = start.merge(body.span);
        Ok(Stmt {
            kind: StmtKind::Foreach {
                iterable,
                iterable_var,
                key_var,
                val_var,
                by_ref,
                body,
            },
            span,
        })
    }

    fn parse_expr_list_until(&mut self, stop: &TokenKind) -> Result<Vec<Expr>, Diagnostic> {
        let mut exprs = Vec::new();
        if &self.peek().kind == stop {
            return Ok(exprs);
        }
        exprs.push(self.parse_expr(0)?);
        while matches!(self.peek().kind, TokenKind::Comma) {
            self.pos += 1;
            exprs.push(self.parse_expr(0)?);
        }
        Ok(exprs)
    }

    fn parse_switch_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let subject = self.parse_expr(0)?;
        self.expect_kind(&TokenKind::RParen)?;
        self.expect_kind(&TokenKind::LBrace)?;
        let mut cases = Vec::new();
        while !self.at_eof() && !matches!(self.peek().kind, TokenKind::RBrace) {
            let case_start = self.peek().span;
            let cond = match self.peek().kind {
                TokenKind::Case => {
                    self.pos += 1;
                    let expr = self.parse_expr(0)?;
                    self.expect_case_delim()?;
                    Some(expr)
                }
                TokenKind::Default => {
                    self.pos += 1;
                    self.expect_case_delim()?;
                    None
                }
                _ => return Err(self.unexpected_token(self.peek())),
            };
            let mut body = Vec::new();
            while !self.at_eof()
                && !matches!(
                    self.peek().kind,
                    TokenKind::Case | TokenKind::Default | TokenKind::RBrace
                )
            {
                if matches!(self.peek().kind, TokenKind::CloseTag) {
                    self.pos += 1;
                    continue;
                }
                body.push(self.parse_stmt()?);
            }
            let case_end = body.last().map_or(case_start, |s| s.span);
            cases.push(SwitchCase {
                cond,
                body,
                span: case_start.merge(case_end),
            });
        }
        let end = self.expect_kind(&TokenKind::RBrace)?;
        Ok(Stmt {
            kind: StmtKind::Switch { subject, cases },
            span: start.merge(end),
        })
    }

    fn expect_case_delim(&mut self) -> Result<(), Diagnostic> {
        match self.peek().kind {
            TokenKind::Colon | TokenKind::Semicolon => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(self.unexpected_token(self.peek())),
        }
    }

    fn parse_jump_stmt(&mut self, is_break: bool) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let level = if let TokenKind::Int(n) = self.peek().kind {
            let span = self.peek().span;
            self.pos += 1;
            if n < 1 || n > i64::from(u32::MAX) {
                return Err(self.parse_error("break/continue level must be >= 1", span));
            }
            Some(n as u32)
        } else {
            None
        };
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: if is_break {
                StmtKind::Break(level)
            } else {
                StmtKind::Continue(level)
            },
            span: start.merge(end),
        })
    }

    fn parse_unset_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let mut targets = Vec::new();
        loop {
            let expr = self.parse_expr(0)?;
            let span = expr.span;
            targets.push(self.expr_to_lvalue(expr, false, span)?);
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::RParen) {
                    break;
                }
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen)?;
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Unset(targets),
            span: start.merge(end),
        })
    }

    fn parse_function_decl(&mut self, attributes: Vec<AttributeDecl>) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        if matches!(self.peek().kind, TokenKind::Amp) {
            self.pos += 1;
        }
        let name = self.expect_ident()?;
        let params = self.parse_param_list()?;
        let return_type = self.parse_optional_return_type()?;
        let (body, body_span) = self.parse_block_stmts()?;
        Ok(Stmt {
            kind: StmtKind::FunctionDecl {
                name,
                params,
                return_type,
                attributes,
                body,
            },
            span: start.merge(body_span),
        })
    }

    fn parse_param_list(&mut self) -> Result<Vec<Param>, Diagnostic> {
        self.expect_kind(&TokenKind::LParen)?;
        let mut params = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            let p_start = self.peek().span;
            let attributes = if matches!(self.peek().kind, TokenKind::HashLBracket) {
                self.parse_attributes()?
            } else {
                Vec::new()
            };
            let mut visibility = None;
            let mut is_readonly = false;
            loop {
                match self.peek().kind {
                    TokenKind::Public => {
                        visibility = Some(Visibility::Public);
                        self.pos += 1;
                    }
                    TokenKind::Protected => {
                        visibility = Some(Visibility::Protected);
                        self.pos += 1;
                    }
                    TokenKind::Private => {
                        visibility = Some(Visibility::Private);
                        self.pos += 1;
                    }
                    TokenKind::Readonly => {
                        is_readonly = true;
                        self.pos += 1;
                    }
                    _ => break,
                }
            }
            let type_hint = self.try_parse_type_hint()?;
            let mut by_ref = false;
            if matches!(self.peek().kind, TokenKind::Amp) {
                by_ref = true;
                self.pos += 1;
            }
            let mut variadic = false;
            if matches!(self.peek().kind, TokenKind::Ellipsis) {
                variadic = true;
                self.pos += 1;
            }
            let name = self.expect_variable()?;
            let mut p_end = self.tokens[self.pos - 1].span;
            let default_expr = if matches!(self.peek().kind, TokenKind::Assign) {
                self.pos += 1;
                let expr = self.parse_expr(0)?;
                p_end = expr.span;
                Some(expr)
            } else {
                None
            };
            params.push(Param {
                name,
                type_hint,
                visibility,
                is_readonly,
                by_ref,
                variadic,
                default_expr,
                attributes,
                span: p_start.merge(p_end),
            });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen)?;
        Ok(params)
    }

    fn parse_optional_return_type(&mut self) -> Result<Option<TypeHint>, Diagnostic> {
        if matches!(self.peek().kind, TokenKind::Colon) {
            self.pos += 1;
            let hint = self
                .try_parse_type_hint()?
                .ok_or_else(|| self.unexpected_token(self.peek()))?;
            Ok(Some(hint))
        } else {
            Ok(None)
        }
    }

    fn try_parse_single_type(&mut self) -> Result<Option<TypeHint>, Diagnostic> {
        match self.peek().kind.clone() {
            TokenKind::Array => {
                self.pos += 1;
                Ok(Some(TypeHint::Array))
            }
            TokenKind::Null => {
                self.pos += 1;
                Ok(Some(TypeHint::Null))
            }
            TokenKind::False => {
                self.pos += 1;
                Ok(Some(TypeHint::Bool))
            }
            TokenKind::True => {
                self.pos += 1;
                Ok(Some(TypeHint::Bool))
            }
            TokenKind::Static => {
                self.pos += 1;
                Ok(Some(TypeHint::Named(b"static".to_vec())))
            }
            TokenKind::Ident(_) | TokenKind::Backslash => {
                let qname = self.parse_qualified_name()?;
                if !qname.contains(&b'\\') {
                    Ok(Some(ident_to_type_hint(&qname)))
                } else {
                    Ok(Some(TypeHint::Named(qname)))
                }
            }
            _ => Ok(None),
        }
    }

    fn try_parse_type_hint(&mut self) -> Result<Option<TypeHint>, Diagnostic> {
        let nullable = if matches!(self.peek().kind, TokenKind::Question) {
            self.pos += 1;
            true
        } else {
            false
        };
        let Some(first) = self.try_parse_single_type()? else {
            if nullable {
                return Err(self.unexpected_token(self.peek()));
            }
            return Ok(None);
        };
        if nullable {
            return Ok(Some(TypeHint::Nullable(Box::new(first))));
        }
        if matches!(self.peek().kind, TokenKind::Pipe) {
            let mut parts = vec![first];
            while matches!(self.peek().kind, TokenKind::Pipe) {
                self.pos += 1;
                let next = self
                    .try_parse_single_type()?
                    .ok_or_else(|| self.unexpected_token(self.peek()))?;
                parts.push(next);
            }
            return Ok(Some(TypeHint::Union(parts)));
        }
        Ok(Some(first))
    }

    fn parse_qualified_name(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let mut out = Vec::new();
        if matches!(self.peek().kind, TokenKind::Backslash) {
            out.push(b'\\');
            self.pos += 1;
        }
        out.extend_from_slice(&self.expect_ident_or_static()?);
        while matches!(self.peek().kind, TokenKind::Backslash) {
            out.push(b'\\');
            self.pos += 1;
            out.extend_from_slice(&self.expect_member_name()?);
        }
        Ok(out)
    }

    fn parse_return_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let expr = if matches!(self.peek().kind, TokenKind::Semicolon | TokenKind::CloseTag) {
            None
        } else {
            Some(self.parse_expr(0)?)
        };
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Return(expr),
            span: start.merge(end),
        })
    }

    fn parse_throw_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let expr = self.parse_expr(0)?;
        let end = self.expect_stmt_end()?;
        Ok(Stmt {
            kind: StmtKind::Throw(expr),
            span: start.merge(end),
        })
    }

    fn parse_try_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let (body, mut end) = self.parse_block_stmts()?;
        let mut catches = Vec::new();
        while matches!(self.peek().kind, TokenKind::Catch) {
            let c_start = self.peek().span;
            self.pos += 1;
            self.expect_kind(&TokenKind::LParen)?;
            let mut types = vec![self.parse_qualified_name()?];
            while matches!(self.peek().kind, TokenKind::Pipe) {
                self.pos += 1;
                types.push(self.parse_qualified_name()?);
            }
            let var_name = if matches!(self.peek().kind, TokenKind::Variable(_)) {
                Some(self.expect_variable()?)
            } else {
                None
            };
            self.expect_kind(&TokenKind::RParen)?;
            let (c_body, c_span) = self.parse_block_stmts()?;
            end = c_span;
            catches.push(CatchBlock {
                types,
                var_name,
                body: c_body,
                span: c_start.merge(c_span),
            });
        }
        let finally_body = if matches!(self.peek().kind, TokenKind::Finally) {
            self.pos += 1;
            let (f_body, f_span) = self.parse_block_stmts()?;
            end = f_span;
            Some(f_body)
        } else {
            None
        };
        if catches.is_empty() && finally_body.is_none() {
            return Err(self.parse_error("Cannot use try without catch or finally", start));
        }
        Ok(Stmt {
            kind: StmtKind::Try {
                body,
                catches,
                finally_body,
            },
            span: start.merge(end),
        })
    }

    fn expect_stmt_end(&mut self) -> Result<Span, Diagnostic> {
        match self.peek().kind {
            TokenKind::Semicolon | TokenKind::CloseTag => {
                let span = self.peek().span;
                self.pos += 1;
                Ok(span)
            }
            _ => Err(self.unexpected_token(self.peek())),
        }
    }

    fn expect_kind(&mut self, expected: &TokenKind) -> Result<Span, Diagnostic> {
        if &self.peek().kind == expected {
            let span = self.peek().span;
            self.pos += 1;
            Ok(span)
        } else {
            Err(self.unexpected_token(self.peek()))
        }
    }

    fn expect_variable(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Variable(name) => {
                self.pos += 1;
                Ok(name)
            }
            _ => Err(self.unexpected_token(&tok)),
        }
    }

    fn expect_ident(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.pos += 1;
                Ok(name)
            }
            _ => Err(self.unexpected_token(&tok)),
        }
    }

    fn expect_ident_or_static(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.pos += 1;
                Ok(name)
            }
            TokenKind::Static => {
                self.pos += 1;
                Ok(b"static".to_vec())
            }
            _ => Err(self.unexpected_token(&tok)),
        }
    }

    /// PHP allows keywords as method/constant/property names (e.g., `Class::class`, `$x->default()`).
    fn expect_member_name(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let tok = self.peek().clone();
        let name = match tok.kind {
            TokenKind::Ident(n) => n,
            TokenKind::Class => b"class".to_vec(),
            TokenKind::Default => b"default".to_vec(),
            TokenKind::Array => b"array".to_vec(),
            TokenKind::Clone => b"clone".to_vec(),
            TokenKind::Empty => b"empty".to_vec(),
            TokenKind::Isset => b"isset".to_vec(),
            TokenKind::Unset => b"unset".to_vec(),
            TokenKind::Use => b"use".to_vec(),
            TokenKind::Static => b"static".to_vec(),
            TokenKind::Namespace => b"namespace".to_vec(),
            TokenKind::Function => b"function".to_vec(),
            TokenKind::New => b"new".to_vec(),
            TokenKind::Yield => b"yield".to_vec(),
            TokenKind::Include => b"include".to_vec(),
            TokenKind::Require => b"require".to_vec(),
            TokenKind::Return => b"return".to_vec(),
            TokenKind::Try => b"try".to_vec(),
            TokenKind::Catch => b"catch".to_vec(),
            TokenKind::Finally => b"finally".to_vec(),
            TokenKind::Throw => b"throw".to_vec(),
            TokenKind::True => b"true".to_vec(),
            TokenKind::False => b"false".to_vec(),
            TokenKind::Null => b"null".to_vec(),
            TokenKind::Readonly => b"readonly".to_vec(),
            TokenKind::Enum => b"enum".to_vec(),
            TokenKind::Match => b"match".to_vec(),
            TokenKind::Fn => b"fn".to_vec(),
            TokenKind::Case => b"case".to_vec(),
            _ => return Err(self.unexpected_token(&tok)),
        };
        self.pos += 1;
        Ok(name)
    }

    fn parse_expr(&mut self, min_bp: u8) -> Result<Expr, Diagnostic> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(self.parse_error("Maximum nesting depth exceeded", self.peek().span));
        }
        self.depth += 1;
        let result = self.parse_expr_inner(min_bp);
        self.depth -= 1;
        result
    }

    fn parse_expr_inner(&mut self, min_bp: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.parse_prefix()?;
        let mut chain = 0;

        loop {
            chain += 1;
            if chain > MAX_CHAIN {
                return Err(self.parse_error("Expression is too long", self.peek().span));
            }
            let tok = self.peek().clone();

            // Postfix `->prop`, `->method(...)`, `?->prop`, `?->method(...)`
            if matches!(tok.kind, TokenKind::Arrow | TokenKind::NullsafeArrow) {
                let nullsafe = matches!(tok.kind, TokenKind::NullsafeArrow);
                if 70 < min_bp {
                    break;
                }
                self.pos += 1;
                let member = self.expect_member_name()?;
                let mut end = self.tokens[self.pos - 1].span;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let (args, arg_end) = self.parse_call_args()?;
                    end = arg_end;
                    let span = lhs.span.merge(end);
                    lhs = Expr {
                        kind: if nullsafe {
                            ExprKind::NullsafeMethodCall {
                                object: Box::new(lhs),
                                name: member,
                                args,
                            }
                        } else {
                            ExprKind::MethodCall {
                                object: Box::new(lhs),
                                name: member,
                                args,
                            }
                        },
                        span,
                    };
                } else {
                    let span = lhs.span.merge(end);
                    lhs = Expr {
                        kind: if nullsafe {
                            ExprKind::NullsafePropertyFetch {
                                object: Box::new(lhs),
                                name: member,
                            }
                        } else {
                            ExprKind::PropertyFetch {
                                object: Box::new(lhs),
                                name: member,
                            }
                        },
                        span,
                    };
                }
                continue;
            }

            // Postfix indexing `$a[k]` or `$a[]`
            if matches!(tok.kind, TokenKind::LBracket) {
                if 70 < min_bp {
                    break;
                }
                self.pos += 1;
                let key = if matches!(self.peek().kind, TokenKind::RBracket) {
                    None
                } else {
                    Some(Box::new(self.parse_expr(0)?))
                };
                let end = self.expect_kind(&TokenKind::RBracket)?;
                let span = lhs.span.merge(end);
                lhs = Expr {
                    kind: ExprKind::Index {
                        target: Box::new(lhs),
                        key,
                    },
                    span,
                };
                continue;
            }

            // Postfix call `$f(...)`
            if matches!(tok.kind, TokenKind::LParen) {
                if 70 < min_bp {
                    break;
                }
                let (args, end) = self.parse_call_args()?;
                let span = lhs.span.merge(end);
                lhs = Expr {
                    kind: ExprKind::Call {
                        callee: CallTarget::Expr(Box::new(lhs)),
                        args,
                    },
                    span,
                };
                continue;
            }

            // `instanceof ClassName`
            if matches!(tok.kind, TokenKind::InstanceOf) {
                if 58 < min_bp {
                    break;
                }
                self.pos += 1;
                let class_name = self.parse_qualified_name()?;
                let end = self.tokens[self.pos - 1].span;
                let span = lhs.span.merge(end);
                lhs = Expr {
                    kind: ExprKind::InstanceOf {
                        expr: Box::new(lhs),
                        class_name,
                    },
                    span,
                };
                continue;
            }

            // Postfix `++` / `--`
            if matches!(tok.kind, TokenKind::PlusPlus | TokenKind::MinusMinus) {
                if 60 < min_bp {
                    break;
                }
                let target = self.expr_to_lvalue(lhs, false, tok.span)?;
                self.pos += 1;
                lhs = Expr {
                    kind: ExprKind::Update {
                        target,
                        inc: matches!(tok.kind, TokenKind::PlusPlus),
                        pre: false,
                    },
                    span: tok.span,
                };
                continue;
            }

            // Null coalescing `??` (right-associative, binds tighter than ternary)
            if matches!(tok.kind, TokenKind::QuestionQuestion) {
                let (l_bp, r_bp) = (20, 19);
                if l_bp < min_bp {
                    break;
                }
                self.pos += 1;
                let rhs = self.parse_expr(r_bp)?;
                let span = lhs.span.merge(rhs.span);
                lhs = Expr {
                    kind: ExprKind::Coalesce {
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                };
                continue;
            }

            // Ternary `? :` and Elvis `?:`
            if matches!(tok.kind, TokenKind::Question) {
                let (l_bp, r_bp) = (18, 17);
                if l_bp < min_bp {
                    break;
                }
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::Colon) {
                    self.pos += 1;
                    let else_expr = self.parse_expr(r_bp)?;
                    let span = lhs.span.merge(else_expr.span);
                    lhs = Expr {
                        kind: ExprKind::Ternary {
                            cond: Box::new(lhs.clone()),
                            then_expr: Box::new(lhs),
                            else_expr: Box::new(else_expr),
                        },
                        span,
                    };
                } else {
                    let then_expr = self.parse_expr(0)?;
                    self.expect_kind(&TokenKind::Colon)?;
                    let else_expr = self.parse_expr(r_bp)?;
                    let span = lhs.span.merge(else_expr.span);
                    lhs = Expr {
                        kind: ExprKind::Ternary {
                            cond: Box::new(lhs),
                            then_expr: Box::new(then_expr),
                            else_expr: Box::new(else_expr),
                        },
                        span,
                    };
                }
                continue;
            }

            // Assignment, by-ref assignment (`=&`), `??=`, and compound assignments
            if matches!(
                tok.kind,
                TokenKind::Assign
                    | TokenKind::CoalesceAssign
                    | TokenKind::PlusAssign
                    | TokenKind::MinusAssign
                    | TokenKind::StarAssign
                    | TokenKind::SlashAssign
                    | TokenKind::PercentAssign
                    | TokenKind::DotAssign
                    | TokenKind::PowAssign
                    | TokenKind::AmpAssign
                    | TokenKind::PipeAssign
                    | TokenKind::CaretAssign
            ) {
                let (l_bp, r_bp) = (12, 11);
                if l_bp < min_bp {
                    break;
                }
                let lhs_span = lhs.span;
                self.pos += 1;

                if matches!(tok.kind, TokenKind::Assign)
                    && matches!(self.peek().kind, TokenKind::Amp)
                {
                    let target_var = match lhs.kind {
                        ExprKind::Variable(name) => name,
                        _ => return Err(self.unexpected_token(&tok)),
                    };
                    self.pos += 1;
                    let rhs_expr = self.parse_expr(r_bp)?;
                    let rhs_span = rhs_expr.span;
                    let source_lv = self.expr_to_lvalue(rhs_expr, false, rhs_span)?;
                    lhs = Expr {
                        kind: ExprKind::AssignRef {
                            target: target_var,
                            source: source_lv,
                        },
                        span: lhs_span.merge(rhs_span),
                    };
                    continue;
                }

                if matches!(tok.kind, TokenKind::Assign) && matches!(lhs.kind, ExprKind::Array(_)) {
                    let items = self.expr_to_destruct(lhs, tok.span)?;
                    let rhs = self.parse_expr(r_bp)?;
                    let span = lhs_span.merge(rhs.span);
                    lhs = Expr {
                        kind: ExprKind::DestructAssign {
                            items,
                            value: Box::new(rhs),
                        },
                        span,
                    };
                    continue;
                }

                let allow_append = matches!(tok.kind, TokenKind::Assign);
                let target = self.expr_to_lvalue(lhs, allow_append, tok.span)?;
                let rhs = self.parse_expr(r_bp)?;
                let span = lhs_span.merge(rhs.span);
                lhs = match tok.kind {
                    TokenKind::Assign => Expr {
                        kind: ExprKind::Assign {
                            target,
                            value: Box::new(rhs),
                        },
                        span,
                    },
                    TokenKind::CoalesceAssign => Expr {
                        kind: ExprKind::CoalesceAssign {
                            target,
                            value: Box::new(rhs),
                        },
                        span,
                    },
                    other => {
                        let op = match other {
                            TokenKind::PlusAssign => BinaryOp::Add,
                            TokenKind::MinusAssign => BinaryOp::Sub,
                            TokenKind::StarAssign => BinaryOp::Mul,
                            TokenKind::SlashAssign => BinaryOp::Div,
                            TokenKind::PercentAssign => BinaryOp::Mod,
                            TokenKind::DotAssign => BinaryOp::Concat,
                            TokenKind::PowAssign => BinaryOp::Pow,
                            TokenKind::AmpAssign => BinaryOp::BitAnd,
                            TokenKind::PipeAssign => BinaryOp::BitOr,
                            TokenKind::CaretAssign => BinaryOp::BitXor,
                            _ => unreachable!(),
                        };
                        Expr {
                            kind: ExprKind::CompoundAssign {
                                op,
                                target,
                                value: Box::new(rhs),
                            },
                            span,
                        }
                    }
                };
                continue;
            }

            // Short-circuit logical operators
            if let Some((op, l_bp, r_bp)) = match tok.kind {
                TokenKind::AndAnd => Some((LogicalOp::And, 25, 26)),
                TokenKind::OrOr => Some((LogicalOp::Or, 22, 23)),
                TokenKind::LogicalAndWord => Some((LogicalOp::And, 8, 9)),
                TokenKind::LogicalXorWord => Some((LogicalOp::Xor, 6, 7)),
                TokenKind::LogicalOrWord => Some((LogicalOp::Or, 4, 5)),
                _ => None,
            } {
                if l_bp < min_bp {
                    break;
                }
                self.pos += 1;
                let rhs = self.parse_expr(r_bp)?;
                let span = lhs.span.merge(rhs.span);
                lhs = Expr {
                    kind: ExprKind::Logical {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                };
                continue;
            }

            // Binary operators
            if let Some((op, l_bp, r_bp)) = match tok.kind {
                TokenKind::Pipe => Some((BinaryOp::BitOr, 27, 28)),
                TokenKind::Caret => Some((BinaryOp::BitXor, 29, 30)),
                TokenKind::Amp => Some((BinaryOp::BitAnd, 31, 32)),
                TokenKind::EqEq => Some((BinaryOp::Eq, 32, 33)),
                TokenKind::NotEq => Some((BinaryOp::Neq, 32, 33)),
                TokenKind::EqEqEq => Some((BinaryOp::Identical, 32, 33)),
                TokenKind::NotEqEq => Some((BinaryOp::NotIdentical, 32, 33)),
                TokenKind::Spaceship => Some((BinaryOp::Spaceship, 32, 33)),
                TokenKind::Lt => Some((BinaryOp::Lt, 35, 36)),
                TokenKind::Lte => Some((BinaryOp::Lte, 35, 36)),
                TokenKind::Gt => Some((BinaryOp::Gt, 35, 36)),
                TokenKind::Gte => Some((BinaryOp::Gte, 35, 36)),
                TokenKind::ShiftLeft => Some((BinaryOp::ShiftLeft, 38, 39)),
                TokenKind::ShiftRight => Some((BinaryOp::ShiftRight, 38, 39)),
                TokenKind::Dot => Some((BinaryOp::Concat, 42, 43)),
                TokenKind::Plus => Some((BinaryOp::Add, 45, 46)),
                TokenKind::Minus => Some((BinaryOp::Sub, 45, 46)),
                TokenKind::Star => Some((BinaryOp::Mul, 50, 51)),
                TokenKind::Slash => Some((BinaryOp::Div, 50, 51)),
                TokenKind::Percent => Some((BinaryOp::Mod, 50, 51)),
                TokenKind::Pow => Some((BinaryOp::Pow, 57, 56)),
                _ => None,
            } {
                if l_bp < min_bp {
                    break;
                }
                self.pos += 1;
                let rhs = self.parse_expr(r_bp)?;
                let span = lhs.span.merge(rhs.span);
                lhs = Expr {
                    kind: ExprKind::Binary {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                };
                continue;
            }

            break;
        }

        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> Result<Expr, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Null => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Null,
                    span: tok.span,
                })
            }
            TokenKind::True => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Bool(true),
                    span: tok.span,
                })
            }
            TokenKind::False => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Bool(false),
                    span: tok.span,
                })
            }
            TokenKind::Int(n) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Int(n),
                    span: tok.span,
                })
            }
            TokenKind::Float(f) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Float(f),
                    span: tok.span,
                })
            }
            TokenKind::Bytes(bytes) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Bytes(bytes),
                    span: tok.span,
                })
            }
            TokenKind::InterpolatedString(parts) => {
                self.pos += 1;
                self.parse_interpolated(parts, tok.span)
            }
            TokenKind::MagicDir => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::MagicDir,
                    span: tok.span,
                })
            }
            TokenKind::MagicFile => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::MagicFile,
                    span: tok.span,
                })
            }
            TokenKind::MagicLine => {
                self.pos += 1;
                let line = self.source.line_col(tok.span.start).line;
                Ok(Expr {
                    kind: ExprKind::MagicLine(line),
                    span: tok.span,
                })
            }
            TokenKind::LBracket => self.parse_array_literal(TokenKind::RBracket),
            TokenKind::Array | TokenKind::List => {
                let start = tok.span;
                self.pos += 1;
                self.expect_kind(&TokenKind::LParen)?;
                let (items, end) = self.parse_array_items(&TokenKind::RParen)?;
                Ok(Expr {
                    kind: ExprKind::Array(items),
                    span: start.merge(end),
                })
            }
            TokenKind::Variable(name) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Variable(name),
                    span: tok.span,
                })
            }
            TokenKind::Function => self.parse_closure_expr(false),
            TokenKind::Fn => self.parse_arrow_function_expr(false),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Clone => {
                self.pos += 1;
                let inner = self.parse_expr(65)?;
                let span = tok.span.merge(inner.span);
                Ok(Expr {
                    kind: ExprKind::Clone(Box::new(inner)),
                    span,
                })
            }
            TokenKind::New => {
                self.pos += 1;
                let class_target = if matches!(self.peek().kind, TokenKind::Variable(_)) {
                    let v = self.expect_variable()?;
                    let sp = self.tokens[self.pos - 1].span;
                    NewTarget::Expr(Box::new(Expr {
                        kind: ExprKind::Variable(v),
                        span: sp,
                    }))
                } else {
                    NewTarget::Named(self.parse_qualified_name()?)
                };
                let (args, end) = if matches!(self.peek().kind, TokenKind::LParen) {
                    self.parse_call_args()?
                } else {
                    (Vec::new(), self.tokens[self.pos - 1].span)
                };
                Ok(Expr {
                    kind: ExprKind::New { class_target, args },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Yield => {
                self.pos += 1;
                if matches!(
                    self.peek().kind,
                    TokenKind::Semicolon | TokenKind::RParen | TokenKind::CloseTag
                ) {
                    Ok(Expr {
                        kind: ExprKind::Yield {
                            key: None,
                            val: None,
                        },
                        span: tok.span,
                    })
                } else {
                    let first = self.parse_expr(2)?;
                    if matches!(self.peek().kind, TokenKind::FatArrow) {
                        self.pos += 1;
                        let val = self.parse_expr(2)?;
                        let span = tok.span.merge(val.span);
                        Ok(Expr {
                            kind: ExprKind::Yield {
                                key: Some(Box::new(first)),
                                val: Some(Box::new(val)),
                            },
                            span,
                        })
                    } else {
                        let span = tok.span.merge(first.span);
                        Ok(Expr {
                            kind: ExprKind::Yield {
                                key: None,
                                val: Some(Box::new(first)),
                            },
                            span,
                        })
                    }
                }
            }
            TokenKind::Include
            | TokenKind::IncludeOnce
            | TokenKind::Require
            | TokenKind::RequireOnce => {
                let kind = match tok.kind {
                    TokenKind::Include => IncludeKind::Include,
                    TokenKind::IncludeOnce => IncludeKind::IncludeOnce,
                    TokenKind::Require => IncludeKind::Require,
                    TokenKind::RequireOnce => IncludeKind::RequireOnce,
                    _ => unreachable!(),
                };
                self.pos += 1;
                let path = self.parse_expr(0)?;
                let span = tok.span.merge(path.span);
                Ok(Expr {
                    kind: ExprKind::Include {
                        kind,
                        path: Box::new(path),
                    },
                    span,
                })
            }
            TokenKind::Isset => {
                self.pos += 1;
                self.expect_kind(&TokenKind::LParen)?;
                let mut targets = Vec::new();
                loop {
                    let e = self.parse_expr(0)?;
                    let sp = e.span;
                    targets.push(self.expr_to_lvalue(e, false, sp)?);
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let end = self.expect_kind(&TokenKind::RParen)?;
                Ok(Expr {
                    kind: ExprKind::Isset(targets),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Empty => {
                self.pos += 1;
                self.expect_kind(&TokenKind::LParen)?;
                let e = self.parse_expr(0)?;
                let end = self.expect_kind(&TokenKind::RParen)?;
                Ok(Expr {
                    kind: ExprKind::Empty(Box::new(e)),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Static
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Function)
                ) =>
            {
                self.pos += 1;
                self.parse_closure_expr(true)
            }
            TokenKind::Static
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Fn)
                ) =>
            {
                self.pos += 1;
                self.parse_arrow_function_expr(true)
            }
            TokenKind::Ident(_) | TokenKind::Backslash | TokenKind::Static => {
                let qname = self.parse_qualified_name()?;
                let name_end = self.tokens[self.pos - 1].span;
                if matches!(self.peek().kind, TokenKind::DoubleColon) {
                    self.pos += 1;
                    if let TokenKind::Variable(prop) = self.peek().kind.clone() {
                        let pend = self.peek().span;
                        self.pos += 1;
                        return Ok(Expr {
                            kind: ExprKind::StaticPropertyFetch {
                                class_name: qname,
                                name: prop,
                            },
                            span: tok.span.merge(pend),
                        });
                    }
                    let member = self.expect_member_name()?;
                    let mend = self.tokens[self.pos - 1].span;
                    if matches!(self.peek().kind, TokenKind::LParen) {
                        let (args, aend) = self.parse_call_args()?;
                        return Ok(Expr {
                            kind: ExprKind::StaticMethodCall {
                                class_name: qname,
                                name: member,
                                args,
                            },
                            span: tok.span.merge(aend),
                        });
                    }
                    return Ok(Expr {
                        kind: ExprKind::ClassConstFetch {
                            class_name: qname,
                            name: member,
                        },
                        span: tok.span.merge(mend),
                    });
                }
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let (args, end) = self.parse_call_args()?;
                    Ok(Expr {
                        kind: ExprKind::Call {
                            callee: CallTarget::Named(qname),
                            args,
                        },
                        span: tok.span.merge(end),
                    })
                } else {
                    Ok(Expr {
                        kind: ExprKind::ConstFetch(qname),
                        span: tok.span.merge(name_end),
                    })
                }
            }
            TokenKind::Exit => {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let (mut args, end) = self.parse_call_args()?;
                    if args.len() > 1 {
                        return Err(self.parse_error("exit() expects at most 1 argument", end));
                    }
                    let arg = args.pop().map(|a| Box::new(a.value));
                    Ok(Expr {
                        kind: ExprKind::Exit(arg),
                        span: tok.span.merge(end),
                    })
                } else {
                    Ok(Expr {
                        kind: ExprKind::Exit(None),
                        span: tok.span,
                    })
                }
            }
            TokenKind::PlusPlus | TokenKind::MinusMinus => {
                let inc = matches!(tok.kind, TokenKind::PlusPlus);
                self.pos += 1;
                let target_expr = self.parse_expr(65)?;
                let end = target_expr.span;
                let target = self.expr_to_lvalue(target_expr, false, end)?;
                Ok(Expr {
                    kind: ExprKind::Update {
                        target,
                        inc,
                        pre: true,
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Plus => {
                self.pos += 1;
                let expr = self.parse_expr(55)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Plus,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::Minus => {
                self.pos += 1;
                let expr = self.parse_expr(55)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::Bang => {
                self.pos += 1;
                let expr = self.parse_expr(55)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::Tilde => {
                self.pos += 1;
                let expr = self.parse_expr(55)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::BitNot,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::At => {
                self.pos += 1;
                let expr = self.parse_expr(55)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::ErrorSuppress(Box::new(expr)),
                    span,
                })
            }
            TokenKind::LParen => {
                if let Some(cast_kind) = self.try_parse_cast_prefix() {
                    let expr = self.parse_expr(55)?;
                    let span = tok.span.merge(expr.span);
                    return Ok(Expr {
                        kind: ExprKind::Cast {
                            kind: cast_kind,
                            expr: Box::new(expr),
                        },
                        span,
                    });
                }
                self.pos += 1;
                let inner = self.parse_expr(0)?;
                let close = self.expect_kind(&TokenKind::RParen)?;
                Ok(Expr {
                    kind: inner.kind,
                    span: tok.span.merge(close),
                })
            }
            _ => Err(self.unexpected_token(&tok)),
        }
    }

    fn parse_array_literal(&mut self, close: TokenKind) -> Result<Expr, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        let (items, end) = self.parse_array_items(&close)?;
        Ok(Expr {
            kind: ExprKind::Array(items),
            span: start.merge(end),
        })
    }

    fn parse_array_items(
        &mut self,
        close: &TokenKind,
    ) -> Result<(Vec<ArrayItem>, Span), Diagnostic> {
        let mut items = Vec::new();
        while &self.peek().kind != close && !self.at_eof() {
            if matches!(self.peek().kind, TokenKind::Comma) {
                let sp = self.peek().span;
                self.pos += 1;
                items.push(ArrayItem {
                    key: None,
                    value: Expr {
                        kind: ExprKind::EmptySlot,
                        span: sp,
                    },
                });
                continue;
            }
            let first = self.parse_expr(0)?;
            if matches!(self.peek().kind, TokenKind::FatArrow) {
                self.pos += 1;
                let value = self.parse_expr(0)?;
                items.push(ArrayItem {
                    key: Some(first),
                    value,
                });
            } else {
                items.push(ArrayItem {
                    key: None,
                    value: first,
                });
            }
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_kind(close)?;
        Ok((items, end))
    }

    fn expr_to_destruct(
        &self,
        expr: Expr,
        err_span: Span,
    ) -> Result<Vec<Option<DestructItem>>, Diagnostic> {
        let ExprKind::Array(raw_items) = expr.kind else {
            return Err(self.parse_error("syntax error, invalid destructuring target", err_span));
        };
        let mut out = Vec::with_capacity(raw_items.len());
        for item in raw_items {
            if matches!(item.value.kind, ExprKind::EmptySlot) {
                if item.key.is_some() {
                    return Err(
                        self.parse_error("Cannot use empty destructuring entry with key", err_span)
                    );
                }
                out.push(None);
                continue;
            }
            let target = match item.value.kind {
                ExprKind::Array(_) => {
                    DestructTarget::Nested(self.expr_to_destruct(item.value, err_span)?)
                }
                _ => DestructTarget::LValue(self.expr_to_lvalue(item.value, true, err_span)?),
            };
            out.push(Some(DestructItem {
                key: item.key,
                target,
            }));
        }
        Ok(out)
    }

    fn parse_arrow_function_expr(&mut self, is_static: bool) -> Result<Expr, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        if matches!(self.peek().kind, TokenKind::Amp) {
            self.pos += 1;
        }
        let params = self.parse_param_list()?;
        let return_type = self.parse_optional_return_type()?;
        self.expect_kind(&TokenKind::FatArrow)?;
        let expr = self.parse_expr(0)?;
        let span = start.merge(expr.span);
        Ok(Expr {
            kind: ExprKind::ArrowFunction {
                is_static,
                params,
                return_type,
                expr: Box::new(expr),
            },
            span,
        })
    }

    fn parse_match_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        self.expect_kind(&TokenKind::LParen)?;
        let subject = self.parse_expr(0)?;
        self.expect_kind(&TokenKind::RParen)?;
        self.expect_kind(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        while !self.at_eof() && !matches!(self.peek().kind, TokenKind::RBrace) {
            let arm_start = self.peek().span;
            let conds = if matches!(self.peek().kind, TokenKind::Default) {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                }
                None
            } else {
                let mut list = vec![self.parse_expr(0)?];
                while matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                    if matches!(self.peek().kind, TokenKind::FatArrow) {
                        break;
                    }
                    list.push(self.parse_expr(0)?);
                }
                Some(list)
            };
            self.expect_kind(&TokenKind::FatArrow)?;
            let body = self.parse_expr(0)?;
            let arm_end = body.span;
            arms.push(MatchArm {
                conds,
                body,
                span: arm_start.merge(arm_end),
            });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_kind(&TokenKind::RBrace)?;
        Ok(Expr {
            kind: ExprKind::Match {
                subject: Box::new(subject),
                arms,
            },
            span: start.merge(end),
        })
    }

    fn parse_closure_expr(&mut self, is_static: bool) -> Result<Expr, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1;
        if matches!(self.peek().kind, TokenKind::Amp) {
            self.pos += 1;
        }
        let params = self.parse_param_list()?;
        let mut uses = Vec::new();
        if matches!(self.peek().kind, TokenKind::Use) {
            self.pos += 1;
            self.expect_kind(&TokenKind::LParen)?;
            while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                let by_ref = if matches!(self.peek().kind, TokenKind::Amp) {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                let name = self.expect_variable()?;
                uses.push(ClosureUse { name, by_ref });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            self.expect_kind(&TokenKind::RParen)?;
        }
        let return_type = self.parse_optional_return_type()?;
        let (body, body_span) = self.parse_block_stmts()?;
        Ok(Expr {
            kind: ExprKind::Closure {
                is_static,
                params,
                uses,
                return_type,
                body,
            },
            span: start.merge(body_span),
        })
    }

    fn try_parse_cast_prefix(&mut self) -> Option<CastKind> {
        let mid = self.tokens.get(self.pos + 1)?;
        let close = self.tokens.get(self.pos + 2)?;
        if !matches!(close.kind, TokenKind::RParen) {
            return None;
        }
        let kind = match &mid.kind {
            TokenKind::Array => CastKind::Array,
            TokenKind::Ident(name) => {
                if name.eq_ignore_ascii_case(b"int") || name.eq_ignore_ascii_case(b"integer") {
                    CastKind::Int
                } else if name.eq_ignore_ascii_case(b"float")
                    || name.eq_ignore_ascii_case(b"double")
                    || name.eq_ignore_ascii_case(b"real")
                {
                    CastKind::Float
                } else if name.eq_ignore_ascii_case(b"string")
                    || name.eq_ignore_ascii_case(b"binary")
                {
                    CastKind::String
                } else if name.eq_ignore_ascii_case(b"bool")
                    || name.eq_ignore_ascii_case(b"boolean")
                {
                    CastKind::Bool
                } else if name.eq_ignore_ascii_case(b"object") {
                    CastKind::Object
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        self.pos += 3;
        Some(kind)
    }

    fn parse_call_args(&mut self) -> Result<(Vec<CallArgExpr>, Span), Diagnostic> {
        self.expect_kind(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            let mut unpack = false;
            if matches!(self.peek().kind, TokenKind::Ellipsis) {
                unpack = true;
                self.pos += 1;
            }
            let name = if !unpack
                && let TokenKind::Ident(ref id) = self.peek().kind
                && matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Colon)
                ) {
                let n = id.clone();
                self.pos += 2;
                Some(n)
            } else {
                None
            };
            let value = self.parse_expr(0)?;
            args.push(CallArgExpr {
                name,
                unpack,
                value,
            });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_kind(&TokenKind::RParen)?;
        Ok((args, end))
    }

    /// Turn an interpolated string into concatenations.
    fn parse_interpolated(
        &mut self,
        parts: Vec<StringPart>,
        span: Span,
    ) -> Result<Expr, Diagnostic> {
        let mut acc: Option<Expr> = None;
        for part in parts {
            let next = match part {
                StringPart::Literal(b) => Expr {
                    kind: ExprKind::Bytes(b),
                    span,
                },
                StringPart::Expr(tokens) => {
                    let mut inner = Parser {
                        tokens: &tokens,
                        pos: 0,
                        ..*self
                    };
                    let expr = inner.parse_expr(0)?;
                    inner.expect_kind(&TokenKind::Eof)?;
                    expr
                }
            };
            acc = Some(match acc {
                Some(lhs) => Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Concat,
                        lhs: Box::new(lhs),
                        rhs: Box::new(next),
                    },
                    span,
                },
                None if matches!(next.kind, ExprKind::Bytes(_)) => next,
                None => Expr {
                    kind: ExprKind::Cast {
                        kind: CastKind::String,
                        expr: Box::new(next),
                    },
                    span,
                },
            });
        }
        Ok(acc.unwrap_or(Expr {
            kind: ExprKind::Bytes(Vec::new()),
            span,
        }))
    }

    fn expr_to_lvalue(
        &self,
        expr: Expr,
        allow_append: bool,
        err_span: Span,
    ) -> Result<LValue, Diagnostic> {
        match expr.kind {
            ExprKind::Variable(name) => Ok(LValue::Var(name)),
            ExprKind::PropertyFetch { object, name } => Ok(LValue::Property { object, name }),
            ExprKind::StaticPropertyFetch { class_name, name } => {
                Ok(LValue::StaticProperty { class_name, name })
            }
            ExprKind::Index { .. } => {
                let mut keys_rev = Vec::new();
                let mut append = false;
                let mut cur = expr;
                let mut is_outermost = true;
                while let ExprKind::Index { target, key } = cur.kind {
                    match key {
                        Some(k) => keys_rev.push(*k),
                        None => {
                            if !is_outermost || !allow_append {
                                return Err(self.parse_error("Cannot use [] for reading", err_span));
                            }
                            append = true;
                        }
                    }
                    is_outermost = false;
                    cur = *target;
                }
                match cur.kind {
                    ExprKind::Variable(base) => {
                        keys_rev.reverse();
                        Ok(LValue::Index {
                            base,
                            keys: keys_rev,
                            append,
                        })
                    }
                    ExprKind::PropertyFetch { object, name } => {
                        keys_rev.reverse();
                        Ok(LValue::PropertyIndex {
                            object,
                            name,
                            keys: keys_rev,
                            append,
                        })
                    }
                    _ => Err(self.parse_error("syntax error, invalid write target", err_span)),
                }
            }
            _ => Err(self.parse_error("syntax error, invalid write target", err_span)),
        }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn unexpected_token(&self, tok: &Token) -> Diagnostic {
        self.parse_error(
            format!("syntax error, unexpected {}", tok.kind.display_for_error()),
            tok.span,
        )
    }

    fn parse_error(&self, message: impl Into<String>, span: Span) -> Diagnostic {
        Diagnostic::parse_error(
            message,
            self.source.path().to_path_buf(),
            self.source.line_col(span.start),
        )
    }
}

fn ident_to_type_hint(name: &[u8]) -> TypeHint {
    // `iterable` is an alias of `Traversable|array`.
    if name.eq_ignore_ascii_case(b"iterable") {
        return TypeHint::Union(vec![
            TypeHint::Named(b"\\Traversable".to_vec()),
            TypeHint::Array,
        ]);
    }
    if name.eq_ignore_ascii_case(b"int") {
        TypeHint::Int
    } else if name.eq_ignore_ascii_case(b"float") {
        TypeHint::Float
    } else if name.eq_ignore_ascii_case(b"string") {
        TypeHint::String
    } else if name.eq_ignore_ascii_case(b"bool") {
        TypeHint::Bool
    } else if name.eq_ignore_ascii_case(b"array") {
        TypeHint::Array
    } else if name.eq_ignore_ascii_case(b"null") {
        TypeHint::Null
    } else if name.eq_ignore_ascii_case(b"void") {
        TypeHint::Void
    } else if name.eq_ignore_ascii_case(b"mixed") {
        TypeHint::Mixed
    } else if name.eq_ignore_ascii_case(b"callable") {
        TypeHint::Callable
    } else if name.eq_ignore_ascii_case(b"object") {
        TypeHint::Object
    } else {
        TypeHint::Named(name.to_vec())
    }
}
