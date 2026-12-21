use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{BinaryOp, Expr, ExprKind, Program, Stmt, StmtKind, UnaryOp};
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
            TokenKind::Echo => self.parse_echo_stmt(),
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

    fn parse_echo_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let start = self.peek().span;
        self.pos += 1; // consume `echo`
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

    fn expect_stmt_end(&mut self) -> Result<Span, Diagnostic> {
        match self.peek().kind {
            TokenKind::Semicolon | TokenKind::CloseTag => {
                let span = self.peek().span;
                self.pos += 1;
                Ok(span)
            }
            _ => {
                let tok = self.peek();
                Err(self.unexpected_token(tok))
            }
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
            match tok.kind {
                TokenKind::Assign => {
                    let (l_bp, r_bp) = (2, 1); // right-associative
                    if l_bp < min_bp {
                        break;
                    }
                    let target = match lhs.kind {
                        ExprKind::Variable(name) => name,
                        _ => {
                            return Err(
                                self.parse_error("syntax error, unexpected token \"=\"", tok.span)
                            );
                        }
                    };
                    self.pos += 1;
                    let rhs = self.parse_expr(r_bp)?;
                    let span = lhs.span.merge(rhs.span);
                    lhs = Expr {
                        kind: ExprKind::Assign {
                            target,
                            value: Box::new(rhs),
                        },
                        span,
                    };
                }
                TokenKind::Dot => {
                    // PHP 8+: `.` binds looser than `+` / `-`.
                    let (l_bp, r_bp) = (10, 11);
                    if l_bp < min_bp {
                        break;
                    }
                    self.pos += 1;
                    let rhs = self.parse_expr(r_bp)?;
                    let span = lhs.span.merge(rhs.span);
                    lhs = Expr {
                        kind: ExprKind::Binary {
                            op: BinaryOp::Concat,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        span,
                    };
                }
                TokenKind::Plus | TokenKind::Minus => {
                    let (l_bp, r_bp) = (20, 21);
                    if l_bp < min_bp {
                        break;
                    }
                    let op = if matches!(tok.kind, TokenKind::Plus) {
                        BinaryOp::Add
                    } else {
                        BinaryOp::Sub
                    };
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
                }
                TokenKind::Star => {
                    let (l_bp, r_bp) = (30, 31);
                    if l_bp < min_bp {
                        break;
                    }
                    self.pos += 1;
                    let rhs = self.parse_expr(r_bp)?;
                    let span = lhs.span.merge(rhs.span);
                    lhs = Expr {
                        kind: ExprKind::Binary {
                            op: BinaryOp::Mul,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        span,
                    };
                }
                _ => break,
            }
        }

        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> Result<Expr, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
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
            TokenKind::Plus => {
                self.pos += 1;
                let expr = self.parse_expr(40)?;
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
                let expr = self.parse_expr(40)?;
                let span = tok.span.merge(expr.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::LParen => {
                self.pos += 1;
                let inner = self.parse_expr(0)?;
                match self.peek().kind {
                    TokenKind::RParen => {
                        let close = self.peek().span;
                        self.pos += 1;
                        Ok(Expr {
                            kind: inner.kind,
                            span: tok.span.merge(close),
                        })
                    }
                    _ => Err(self.unexpected_token(self.peek())),
                }
            }
            _ => Err(self.unexpected_token(&tok)),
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
