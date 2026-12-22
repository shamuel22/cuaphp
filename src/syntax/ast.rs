use crate::bytecode::{ClassKind, IncludeKind, TypeHint, Visibility};
use crate::source::Span;

/// Name of a class, member or variable: written out, or computed at run time.
#[derive(Debug, Clone, PartialEq)]
pub enum Name {
    Static(Vec<u8>),
    Dynamic(Box<Expr>),
}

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
    Namespace {
        name: Option<Vec<u8>>,
        body: Option<Vec<Stmt>>,
    },
    UseImport(Vec<UseItem>),
    ClassDecl(ClassDecl),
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
    Goto(Vec<u8>),
    Label(Vec<u8>),
    Unset(Vec<LValue>),
    Global(Vec<Name>),
    /// `static $x = init, $y;` inside a function body.
    StaticVars(Vec<(Vec<u8>, Option<Expr>)>),
    ConstDecl(Vec<(Vec<u8>, Expr)>),
    FunctionDecl {
        name: Vec<u8>,
        params: Vec<Param>,
        return_type: Option<TypeHint>,
        attributes: Vec<AttributeDecl>,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    /// `__halt_compiler();` with the offset of the data after it.
    HaltCompiler(usize),
    Try {
        body: Vec<Stmt>,
        catches: Vec<CatchBlock>,
        finally_body: Option<Vec<Stmt>>,
    },
    Nop,
}

/// What a `use` declaration imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseKind {
    Class,
    Function,
    Const,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseItem {
    pub kind: UseKind,
    pub fqn: Vec<u8>,
    pub alias: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeDecl {
    pub name: Vec<u8>,
    pub args: Vec<CallArgExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumCaseDecl {
    pub name: Vec<u8>,
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassDecl {
    pub name: Vec<u8>,
    pub kind: ClassKind,
    pub is_readonly: bool,
    pub parent: Option<Vec<u8>>,
    pub interfaces: Vec<Vec<u8>>,
    pub traits: Vec<Vec<u8>>,
    pub trait_rules: Vec<TraitRule>,
    pub properties: Vec<PropertyDecl>,
    pub constants: Vec<ClassConstDecl>,
    pub methods: Vec<MethodDecl>,
    pub attributes: Vec<AttributeDecl>,
    pub enum_backing: Option<TypeHint>,
    pub enum_cases: Vec<EnumCaseDecl>,
    pub span: Span,
}

/// `{ A::m insteadof B; m as protected alias; }` after `use A, B`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraitRule {
    InsteadOf {
        winner: Vec<u8>,
        method: Vec<u8>,
        losers: Vec<Vec<u8>>,
    },
    Alias {
        origin: Option<Vec<u8>>,
        method: Vec<u8>,
        alias: Option<Vec<u8>>,
        visibility: Option<Visibility>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDecl {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    /// `private(set)` and the like.
    pub set_visibility: Option<Visibility>,
    pub is_static: bool,
    pub is_readonly: bool,
    pub type_hint: Option<TypeHint>,
    pub default_expr: Option<Expr>,
    pub attributes: Vec<AttributeDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassConstDecl {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MethodDecl {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    pub params: Vec<Param>,
    pub return_type: Option<TypeHint>,
    pub attributes: Vec<AttributeDecl>,
    pub body: Option<Vec<Stmt>>,
    pub span: Span,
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
    pub visibility: Option<Visibility>,
    pub set_visibility: Option<Visibility>,
    pub is_readonly: bool,
    pub by_ref: bool,
    pub variadic: bool,
    pub default_expr: Option<Expr>,
    pub attributes: Vec<AttributeDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub conds: Option<Vec<Expr>>,
    pub body: Expr,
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
    /// `$$name`, `${expr}`.
    DynVar(Box<Expr>),
    Property {
        object: Box<Expr>,
        name: Name,
    },
    StaticProperty {
        class: Name,
        name: Name,
    },
    Index {
        base: Box<LValue>,
        keys: Vec<Expr>,
        append: bool,
    },
    /// Value being indexed that is not itself writable (`f()['x'] = 1`).
    Temp(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DestructItem {
    pub key: Option<Expr>,
    pub target: DestructTarget,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DestructTarget {
    LValue(LValue),
    /// `[&$x] = $array`.
    Ref(LValue),
    Nested(Vec<Option<DestructItem>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayItem {
    pub key: Option<Expr>,
    pub value: Expr,
    pub by_ref: bool,
    /// `...$array`.
    pub unpack: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallArgExpr {
    pub name: Option<Vec<u8>>,
    pub unpack: bool,
    pub value: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastKind {
    Int,
    Float,
    String,
    Bool,
    Array,
    Object,
    /// `(void)`, which discards the value.
    Void,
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
    ConstFetch(Vec<u8>),
    MagicDir,
    MagicFile,
    MagicLine(u32),
    Array(Vec<ArrayItem>),
    Variable(Vec<u8>),
    Index {
        target: Box<Expr>,
        key: Option<Box<Expr>>,
    },
    /// Parenthesized constant name.
    Paren(Box<Expr>),
    /// `$$name`, `${expr}`.
    DynVariable(Box<Expr>),
    /// Name of a variable of the global scope: `$GLOBALS[expr]` is a `DynVariable` of this.
    GlobalName(Box<Expr>),
    PropertyFetch {
        object: Box<Expr>,
        name: Name,
    },
    NullsafePropertyFetch {
        object: Box<Expr>,
        name: Name,
    },
    MethodCall {
        object: Box<Expr>,
        name: Name,
        args: Vec<CallArgExpr>,
    },
    NullsafeMethodCall {
        object: Box<Expr>,
        name: Name,
        args: Vec<CallArgExpr>,
    },
    StaticPropertyFetch {
        class: Name,
        name: Name,
    },
    StaticMethodCall {
        class: Name,
        name: Name,
        args: Vec<CallArgExpr>,
    },
    ClassConstFetch {
        class: Name,
        name: Name,
    },
    /// `f(...)`: the call with its arguments left out.
    FirstClassCallable(Box<Expr>),
    /// `value |> callable`.
    Pipe {
        value: Box<Expr>,
        callee: Box<Expr>,
    },
    Throw(Box<Expr>),
    Print(Box<Expr>),
    YieldFrom(Box<Expr>),
    /// `clone($object, [...])`.
    CloneWith(Vec<CallArgExpr>),
    Clone(Box<Expr>),
    InstanceOf {
        expr: Box<Expr>,
        class: Name,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Cast {
        kind: CastKind,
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
        /// Absent in `cond ?: else`.
        then_expr: Option<Box<Expr>>,
        else_expr: Box<Expr>,
    },
    Coalesce {
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    CoalesceAssign {
        target: LValue,
        value: Box<Expr>,
    },
    Match {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    ArrowFunction {
        is_static: bool,
        params: Vec<Param>,
        return_type: Option<TypeHint>,
        expr: Box<Expr>,
    },
    Assign {
        target: LValue,
        value: Box<Expr>,
    },
    DestructAssign {
        items: Vec<Option<DestructItem>>,
        value: Box<Expr>,
    },
    /// Empty slot inside `[, $b]` or `list(, $b)` destructuring targets.
    EmptySlot,
    AssignRef {
        target: LValue,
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
        is_static: bool,
        params: Vec<Param>,
        uses: Vec<ClosureUse>,
        return_type: Option<TypeHint>,
        body: Vec<Stmt>,
    },
    New {
        class_target: NewTarget,
        args: Vec<CallArgExpr>,
    },
    Yield {
        key: Option<Box<Expr>>,
        val: Option<Box<Expr>>,
    },
    Include {
        kind: IncludeKind,
        path: Box<Expr>,
    },
    Isset(Vec<Expr>),
    Empty(Box<Expr>),
    Exit(Option<Box<Expr>>),
    ErrorSuppress(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum NewTarget {
    Named(Vec<u8>),
    Expr(Box<Expr>),
    Class(Box<ClassDecl>),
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
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Xor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRight,
    Spaceship,
    Eq,
    Neq,
    Identical,
    NotIdentical,
    Lt,
    Lte,
    Gt,
    Gte,
}
