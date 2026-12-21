use crate::bytecode::TypeHint;
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    ArrayItem, BinaryOp, CallArgExpr, CallTarget, CatchBlock, ClosureUse, Expr, ExprKind, LValue,
    LogicalOp, Param, Program, Stmt, StmtKind, SwitchCase, UnaryOp,
};
use crate::syntax::lexer::{Token, TokenKind};

const MAX_PARSE_DEPTH: usize = 256;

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
        self.pos += 1; // `declare`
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
            TokenKind::Function if self.is_named_function_decl() => self.parse_function_decl(),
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

    fn parse_function_decl(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1; // `function`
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
                by_ref,
                variadic,
                default_expr,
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

    fn try_parse_type_hint(&mut self) -> Result<Option<TypeHint>, Diagnostic> {
        let nullable = if matches!(self.peek().kind, TokenKind::Question) {
            self.pos += 1;
            true
        } else {
            false
        };
        let base = match self.peek().kind.clone() {
            TokenKind::Array => {
                self.pos += 1;
                Some(TypeHint::Array)
            }
            TokenKind::Null => {
                self.pos += 1;
                Some(TypeHint::Null)
            }
            TokenKind::Ident(ref name) => {
                self.pos += 1;
                Some(ident_to_type_hint(name))
            }
            TokenKind::Backslash => {
                let qname = self.parse_qualified_name()?;
                Some(TypeHint::Named(qname))
            }
            _ => {
                if nullable {
                    return Err(self.unexpected_token(self.peek()));
                }
                None
            }
        };
        Ok(base.map(|h| {
            if nullable {
                TypeHint::Nullable(Box::new(h))
            } else {
                h
            }
        }))
    }

    fn parse_qualified_name(&mut self) -> Result<Vec<u8>, Diagnostic> {
        let mut out = Vec::new();
        if matches!(self.peek().kind, TokenKind::Backslash) {
            out.push(b'\\');
            self.pos += 1;
        }
        out.extend_from_slice(&self.expect_ident()?);
        while matches!(self.peek().kind, TokenKind::Backslash) {
            out.push(b'\\');
            self.pos += 1;
            out.extend_from_slice(&self.expect_ident()?);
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

        loop {
            let tok = self.peek().clone();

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

            // Ternary `? :`
            if matches!(tok.kind, TokenKind::Question) {
                let (l_bp, r_bp) = (18, 17);
                if l_bp < min_bp {
                    break;
                }
                self.pos += 1;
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
                continue;
            }

            // Assignment, by-ref assignment (`=&`), and compound assignment
            if matches!(
                tok.kind,
                TokenKind::Assign
                    | TokenKind::PlusAssign
                    | TokenKind::MinusAssign
                    | TokenKind::StarAssign
                    | TokenKind::SlashAssign
                    | TokenKind::PercentAssign
                    | TokenKind::DotAssign
            ) {
                let (l_bp, r_bp) = (12, 11);
                if l_bp < min_bp {
                    break;
                }
                let lhs_span = lhs.span;
                self.pos += 1;

                // By-reference binding: `$r =& $place`
                if matches!(tok.kind, TokenKind::Assign)
                    && matches!(self.peek().kind, TokenKind::Amp)
                {
                    let target_var = match lhs.kind {
                        ExprKind::Variable(name) => name,
                        _ => return Err(self.unexpected_token(&tok)),
                    };
                    self.pos += 1; // consume `&`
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
                    other => {
                        let op = match other {
                            TokenKind::PlusAssign => BinaryOp::Add,
                            TokenKind::MinusAssign => BinaryOp::Sub,
                            TokenKind::StarAssign => BinaryOp::Mul,
                            TokenKind::SlashAssign => BinaryOp::Div,
                            TokenKind::PercentAssign => BinaryOp::Mod,
                            TokenKind::DotAssign => BinaryOp::Concat,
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
                TokenKind::EqEq => Some((BinaryOp::Eq, 32, 33)),
                TokenKind::NotEq => Some((BinaryOp::Neq, 32, 33)),
                TokenKind::EqEqEq => Some((BinaryOp::Identical, 32, 33)),
                TokenKind::NotEqEq => Some((BinaryOp::NotIdentical, 32, 33)),
                TokenKind::Lt => Some((BinaryOp::Lt, 35, 36)),
                TokenKind::Lte => Some((BinaryOp::Lte, 35, 36)),
                TokenKind::Gt => Some((BinaryOp::Gt, 35, 36)),
                TokenKind::Gte => Some((BinaryOp::Gte, 35, 36)),
                TokenKind::Dot => Some((BinaryOp::Concat, 42, 43)),
                TokenKind::Plus => Some((BinaryOp::Add, 45, 46)),
                TokenKind::Minus => Some((BinaryOp::Sub, 45, 46)),
                TokenKind::Star => Some((BinaryOp::Mul, 50, 51)),
                TokenKind::Slash => Some((BinaryOp::Div, 50, 51)),
                TokenKind::Percent => Some((BinaryOp::Mod, 50, 51)),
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
            TokenKind::LBracket => self.parse_array_literal(TokenKind::RBracket),
            TokenKind::Array => {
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
            TokenKind::Function => self.parse_closure_expr(),
            TokenKind::New => {
                self.pos += 1;
                let class_name = self.parse_qualified_name()?;
                let (args, end) = if matches!(self.peek().kind, TokenKind::LParen) {
                    self.parse_call_args()?
                } else {
                    (Vec::new(), self.tokens[self.pos - 1].span)
                };
                Ok(Expr {
                    kind: ExprKind::New { class_name, args },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(ref name) => {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let (args, end) = self.parse_call_args()?;
                    Ok(Expr {
                        kind: ExprKind::Call {
                            callee: CallTarget::Named(name.clone()),
                            args,
                        },
                        span: tok.span.merge(end),
                    })
                } else {
                    Err(self.unexpected_token(&tok))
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

    fn parse_closure_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1; // `function`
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
                params,
                uses,
                return_type,
                body,
            },
            span: start.merge(body_span),
        })
    }

    fn parse_call_args(&mut self) -> Result<(Vec<CallArgExpr>, Span), Diagnostic> {
        self.expect_kind(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            // Check for named argument: `ident : expr`
            let name = if let TokenKind::Ident(ref id) = self.peek().kind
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
            args.push(CallArgExpr { name, value });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let end = self.expect_kind(&TokenKind::RParen)?;
        Ok((args, end))
    }

    fn expr_to_lvalue(
        &self,
        expr: Expr,
        allow_append: bool,
        err_span: Span,
    ) -> Result<LValue, Diagnostic> {
        match expr.kind {
            ExprKind::Variable(name) => Ok(LValue::Var(name)),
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
    } else {
        TypeHint::Named(name.to_vec())
    }
}
