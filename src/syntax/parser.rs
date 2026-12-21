use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{
    BinaryOp, Expr, ExprKind, LogicalOp, Program, Stmt, StmtKind, SwitchCase, UnaryOp,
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
    };
    parser.parse_program()
}

struct Parser<'a> {
    source: &'a SourceFile,
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn parse_program(&mut self) -> Result<Program, Diagnostic> {
        let mut statements = Vec::new();
        while !self.at_eof() {
            if matches!(self.peek().kind, TokenKind::CloseTag) {
                self.pos += 1;
                continue;
            }
            statements.push(self.parse_stmt()?);
        }
        Ok(Program { statements })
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
            TokenKind::Switch => self.parse_switch_stmt(),
            TokenKind::Break => self.parse_jump_stmt(true),
            TokenKind::Continue => self.parse_jump_stmt(false),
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

    fn parse_block(&mut self) -> Result<Stmt, Diagnostic> {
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
        Ok(Stmt {
            kind: StmtKind::Block(stmts),
            span: start.merge(end),
        })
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
        self.pos += 1; // `if` or `elseif`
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

    /// Pratt expression parser honoring PHP 8.5 operator precedence and associativity.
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
            // Postfix `++` / `--`
            if matches!(tok.kind, TokenKind::PlusPlus | TokenKind::MinusMinus) {
                if 60 < min_bp {
                    break;
                }
                let target = match lhs.kind {
                    ExprKind::Variable(name) => name,
                    _ => return Err(self.unexpected_token(&tok)),
                };
                self.pos += 1;
                let span = lhs.span.merge(tok.span);
                lhs = Expr {
                    kind: ExprKind::Update {
                        target,
                        inc: matches!(tok.kind, TokenKind::PlusPlus),
                        pre: false,
                    },
                    span,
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

            // Assignment & compound assignment (right-associative)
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
                let target = match lhs.kind {
                    ExprKind::Variable(name) => name,
                    _ => return Err(self.unexpected_token(&tok)),
                };
                self.pos += 1;
                let rhs = self.parse_expr(r_bp)?;
                let span = lhs.span.merge(rhs.span);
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
            TokenKind::Variable(name) => {
                self.pos += 1;
                Ok(Expr {
                    kind: ExprKind::Variable(name),
                    span: tok.span,
                })
            }
            TokenKind::Ident(ref name) => {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    let (args, end) = self.parse_arg_list()?;
                    Ok(Expr {
                        kind: ExprKind::Call {
                            name: name.clone(),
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
                    let (mut args, end) = self.parse_arg_list()?;
                    if args.len() > 1 {
                        return Err(self.parse_error("exit() expects at most 1 argument", end));
                    }
                    let arg = args.pop().map(Box::new);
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
                let var_tok = self.peek().clone();
                let target = match var_tok.kind {
                    TokenKind::Variable(name) => {
                        self.pos += 1;
                        name
                    }
                    _ => return Err(self.unexpected_token(&var_tok)),
                };
                Ok(Expr {
                    kind: ExprKind::Update {
                        target,
                        inc,
                        pre: true,
                    },
                    span: tok.span.merge(var_tok.span),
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

    fn parse_arg_list(&mut self) -> Result<(Vec<Expr>, Span), Diagnostic> {
        self.expect_kind(&TokenKind::LParen)?;
        let mut args = Vec::new();
        if !matches!(self.peek().kind, TokenKind::RParen) {
            args.push(self.parse_expr(0)?);
            while matches!(self.peek().kind, TokenKind::Comma) {
                self.pos += 1;
                if matches!(self.peek().kind, TokenKind::RParen) {
                    break;
                }
                args.push(self.parse_expr(0)?);
            }
        }
        let end = self.expect_kind(&TokenKind::RParen)?;
        Ok((args, end))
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
