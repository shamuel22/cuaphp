use crate::source::Span;

/// Top-level parsed PHP script.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub statements: Vec<Stmt>,
}

/// Statement AST node with source span.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// Raw bytes outside `<?php ... ?>` tags.
    InlineHtml(Vec<u8>),
    /// `echo expr1, expr2, ...;`
    Echo(Vec<Expr>),
    /// Expression statement (`$a = 2 + 3 * 4;`).
    Expr(Expr),
    /// `{ stmts... }`
    Block(Vec<Stmt>),
    /// `if (cond) then_branch [elseif ...] [else else_branch]`
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    /// `while (cond) body`
    While { cond: Expr, body: Box<Stmt> },
    /// `do body while (cond);`
    DoWhile { body: Box<Stmt>, cond: Expr },
    /// `for (init; cond; step) body`
    For {
        init: Vec<Expr>,
        cond: Vec<Expr>,
        step: Vec<Expr>,
        body: Box<Stmt>,
    },
    /// `switch (expr) { case ...: ... default: ... }`
    Switch {
        subject: Expr,
        cases: Vec<SwitchCase>,
    },
    /// `break [levels];`
    Break(Option<u32>),
    /// `continue [levels];`
    Continue(Option<u32>),
    /// Empty statement (`;`).
    Nop,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    /// `None` represents `default:`.
    pub cond: Option<Expr>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

/// Expression AST node with source span.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    Variable(Vec<u8>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    /// Prefix/postfix `++` or `--` on a variable.
    Update {
        target: Vec<u8>,
        inc: bool,
        pre: bool,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Short-circuit logical `&&` or `||`.
    Logical {
        op: LogicalOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Ternary `cond ? then_expr : else_expr`.
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Assign {
        target: Vec<u8>,
        value: Box<Expr>,
    },
    CompoundAssign {
        op: BinaryOp,
        target: Vec<u8>,
        value: Box<Expr>,
    },
    Call {
        name: Vec<u8>,
        args: Vec<Expr>,
    },
    Exit(Option<Box<Expr>>),
    ErrorSuppress(Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
    Eq,
    Neq,
    Identical,
    NotIdentical,
    Lt,
    Lte,
    Gt,
    Gte,
}
