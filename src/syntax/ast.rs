use crate::bytecode::TypeHint;
use crate::source::Span;

/// Top-level parsed PHP script.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub strict_types: bool,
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
    InlineHtml(Vec<u8>),
    Echo(Vec<Expr>),
    Expr(Expr),
    Block(Vec<Stmt>),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        cond: Expr,
    },
    For {
        init: Vec<Expr>,
        cond: Vec<Expr>,
        step: Vec<Expr>,
        body: Box<Stmt>,
    },
    Foreach {
        iterable: Expr,
        iterable_var: Option<Vec<u8>>,
        key_var: Option<Vec<u8>>,
        val_var: Vec<u8>,
        by_ref: bool,
        body: Box<Stmt>,
    },
    Switch {
        subject: Expr,
        cases: Vec<SwitchCase>,
    },
    Break(Option<u32>),
    Continue(Option<u32>),
    Unset(Vec<LValue>),
    FunctionDecl {
        name: Vec<u8>,
        params: Vec<Param>,
        return_type: Option<TypeHint>,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Throw(Expr),
    Try {
        body: Vec<Stmt>,
        catches: Vec<CatchBlock>,
        finally_body: Option<Vec<Stmt>>,
    },
    Nop,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    pub cond: Option<Expr>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatchBlock {
    pub types: Vec<Vec<u8>>,
    pub var_name: Option<Vec<u8>>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: Vec<u8>,
    pub type_hint: Option<TypeHint>,
    pub by_ref: bool,
    pub variadic: bool,
    pub default_expr: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureUse {
    pub name: Vec<u8>,
    pub by_ref: bool,
}

/// Writable target for assignments, updates (`++`/`--`), by-ref bindings (`=&`), and `unset()`.
#[derive(Debug, Clone, PartialEq)]
pub enum LValue {
    Var(Vec<u8>),
    Index {
        base: Vec<u8>,
        keys: Vec<Expr>,
        append: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayItem {
    pub key: Option<Expr>,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallArgExpr {
    pub name: Option<Vec<u8>>,
    pub value: Expr,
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
    Array(Vec<ArrayItem>),
    Variable(Vec<u8>),
    Index {
        target: Box<Expr>,
        key: Option<Box<Expr>>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Update {
        target: LValue,
        inc: bool,
        pre: bool,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Logical {
        op: LogicalOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Assign {
        target: LValue,
        value: Box<Expr>,
    },
    AssignRef {
        target: Vec<u8>,
        source: LValue,
    },
    CompoundAssign {
        op: BinaryOp,
        target: LValue,
        value: Box<Expr>,
    },
    Call {
        callee: CallTarget,
        args: Vec<CallArgExpr>,
    },
    Closure {
        params: Vec<Param>,
        uses: Vec<ClosureUse>,
        return_type: Option<TypeHint>,
        body: Vec<Stmt>,
    },
    New {
        class_name: Vec<u8>,
        args: Vec<CallArgExpr>,
    },
    Exit(Option<Box<Expr>>),
    ErrorSuppress(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallTarget {
    Named(Vec<u8>),
    Expr(Box<Expr>),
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
