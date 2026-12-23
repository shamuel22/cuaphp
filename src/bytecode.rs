use std::fmt;
use std::path::PathBuf;

use crate::syntax::ast::TraitRule;
use crate::value::Value;

/// Maximum register slots permitted in a single compiled function frame.
pub const MAX_REGISTERS: u32 = 65_536;

/// Register index inside a VM call frame.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u32);

/// Constant pool index inside a `Program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConstId(pub u32);

/// Name operand: written in the source, or computed into a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameRef {
    Const(ConstId),
    Reg(Reg),
}

/// Call target whose parameter list decides whether an argument is passed by reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CalleeRef {
    /// Index into `FunctionChunk::fn_names`.
    Named(u32),
    Value(Reg),
    Method {
        obj: Reg,
        method: NameRef,
    },
    Static {
        class: NameRef,
        method: NameRef,
    },
    New(NameRef),
}

/// Function name at a call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnName {
    /// As written, for messages.
    pub display: Vec<u8>,
    /// Fully qualified, lowercase.
    pub lower: Vec<u8>,
    /// Global function to try when a namespaced one does not exist.
    pub fallback: Option<Vec<u8>>,
}

/// Function table index inside a `Program` (`FuncId(0)` is script top-level).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

/// Loaded compilation unit index inside a `Vm` (`UnitId(0)` is entry script).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitId(pub usize);

/// Globally unique reference to a compiled function/method/closure across loaded units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncRef {
    pub unit: UnitId,
    pub func: FuncId,
}

/// Member visibility modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

/// Kind of class-like declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassKind {
    Class,
    AbstractClass,
    FinalClass,
    Interface,
    Trait,
    Enum,
}

/// Immutable constant stored in the program's constant pool.
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    /// Array literal of constant items: `(explicit key, value)` in source order.
    Array(Vec<(Option<Constant>, Constant)>),
    /// Expression evaluated on first use by calling this parameterless function.
    Thunk(FuncId),
}

impl Constant {
    /// Convert a scalar constant to a runtime value.
    ///
    /// Array constants live on the VM heap and are materialized by the VM; this returns `None`.
    pub fn scalar_value(&self) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Bool(b) => Some(Value::Bool(*b)),
            Self::Int(i) => Some(Value::Int(*i)),
            Self::Float(f) => Some(Value::Float(*f)),
            Self::Bytes(b) => Some(Value::bytes(b.as_slice())),
            Self::Array(_) | Self::Thunk(_) => None,
        }
    }
}

/// Static PHP type hint for parameter, property, or return type enforcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeHint {
    Int,
    Float,
    String,
    Bool,
    Array,
    Null,
    Void,
    Mixed,
    Callable,
    Object,
    False,
    True,
    Never,
    Named(Vec<u8>),
    Nullable(Box<TypeHint>),
    Union(Vec<TypeHint>),
    Intersection(Vec<TypeHint>),
}

/// PHP 8+ Attribute metadata (`#[AttrName(arg1, ...)]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSpec {
    pub name: Vec<u8>,
    /// `(name of a named argument, value)`.
    pub args: Vec<(Option<Vec<u8>>, ConstId)>,
}

/// Function/closure/method parameter specification.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamSpec {
    pub name: Vec<u8>,
    pub slot: Reg,
    pub type_hint: Option<TypeHint>,
    pub by_ref: bool,
    pub variadic: bool,
    pub default_const: Option<ConstId>,
    pub attributes: Vec<AttributeSpec>,
}

/// Closure `use (...)` capture specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSpec {
    pub slot: Reg,
    pub by_ref: bool,
}

/// Class property blueprint.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertySpec {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    pub set_visibility: Option<Visibility>,
    pub is_static: bool,
    pub is_readonly: bool,
    pub type_hint: Option<TypeHint>,
    pub default_const: Option<ConstId>,
    pub attributes: Vec<AttributeSpec>,
}

/// Class constant blueprint.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassConstSpec {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    pub value: ConstId,
}

/// Class method blueprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodSpec {
    pub name: Vec<u8>,
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    pub func_id: FuncId,
    pub attributes: Vec<AttributeSpec>,
}

/// Enum case blueprint (`case Open = 'open';`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumCaseSpec {
    pub name: Vec<u8>,
    pub value: Option<ConstId>,
}

/// Compiled class / interface / trait / enum blueprint stored in `Program::classes`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassBlueprint {
    pub name: Vec<u8>,
    pub kind: ClassKind,
    pub is_readonly: bool,
    pub parent: Option<Vec<u8>>,
    pub interfaces: Vec<Vec<u8>>,
    pub traits: Vec<Vec<u8>>,
    pub trait_rules: Vec<TraitRule>,
    pub properties: Vec<PropertySpec>,
    pub constants: Vec<ClassConstSpec>,
    pub methods: Vec<MethodSpec>,
    pub attributes: Vec<AttributeSpec>,
    pub enum_backing: Option<TypeHint>,
    pub enum_cases: Vec<EnumCaseSpec>,
    /// Line of the declaration.
    pub line: u32,
}

/// Catch handler clause inside an `ExceptionRegion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchClause {
    pub class_name: Vec<u8>,
    pub var_slot: Option<Reg>,
    pub target: u32,
}

/// Protected `try { ... } catch { ... } finally { ... }` bytecode region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRegion {
    pub try_start: u32,
    pub try_end: u32,
    pub catches: Vec<CatchClause>,
    pub finally_target: Option<u32>,
    /// `foreach` loops of this function that are active around the `try` statement.
    pub foreach_depth: u32,
    /// `finally` bodies of this function that lexically enclose the `try` statement.
    pub finally_depth: u32,
}

impl ExceptionRegion {
    /// Whether leaving `pc` abruptly must run this region's `finally` block, i.e. `pc` lies in
    /// the `try` body or one of its `catch` bodies. Returns the `finally` entry point.
    pub fn finally_guarding(&self, pc: u32) -> Option<u32> {
        self.finally_target
            .filter(|&ft| pc >= self.try_start && pc < ft)
    }
}

/// Call-site argument descriptor (positional or named, value or by-ref variable slot, optional `...` unpack).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArg {
    pub name: Option<ConstId>,
    pub reg: Reg,
    pub ref_slot: Option<Reg>,
    /// `ref_slot` is not a variable but a result, which may be passed by reference with a notice.
    pub temporary: bool,
    pub unpack: bool,
}

impl CallArg {
    /// Whether `reg` holds nothing but this argument, so that the call may consume it.
    pub fn is_temp(&self) -> bool {
        self.temporary || self.ref_slot != Some(self.reg)
    }
}

/// Call-site metadata table entry inside a `FunctionChunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSpec {
    pub args: Vec<CallArg>,
}

/// Closure capture-binding entry at `MakeClosure` site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureBinding {
    pub src_slot: Reg,
    pub by_ref: bool,
}

/// File inclusion mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncludeKind {
    Include,
    IncludeOnce,
    Require,
    RequireOnce,
    /// `eval()`: the operand is source code.
    Eval,
}

/// How reading an element treats what is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchMode {
    Read,
    /// `isset`, `empty`, `??`: null, without a warning.
    Quiet,
    /// Destructuring: something that is not an array has no elements, without a warning.
    List,
    /// First half of `$a[k] .= x`: a null container is about to become an array.
    Modify,
}

/// Register-based bytecode instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    /// Load a constant pool entry into `dst`.
    LoadConst {
        dst: Reg,
        constant: ConstId,
    },
    /// Copy dereferenced value from `src` into `dst` (temporary register overwrite).
    Move {
        dst: Reg,
        src: Reg,
    },
    /// Assign value `src` into local variable `slot` (writes through `Value::Ref` if aliased!).
    AssignVar {
        dst: Reg,
        slot: Reg,
        src: Reg,
    },
    /// Bind local variable `dst_slot` by reference (`=&`) to local variable `src_slot`.
    BindVarRef {
        dst_slot: Reg,
        src_slot: Reg,
    },
    /// Read a local variable slot into `dst` (dereferencing `Ref`, warning if `Undefined`).
    ReadVar {
        dst: Reg,
        slot: Reg,
        name: ConstId,
    },
    /// `isset($slot)` -> bool.
    IssetVar {
        dst: Reg,
        slot: Reg,
    },
    /// `isset(arr[key])`, or `!empty(arr[key])` with `non_empty`. `take` as in `ArrayGet`.
    IssetElem {
        dst: Reg,
        arr: Reg,
        key: Reg,
        non_empty: bool,
        take: bool,
    },
    /// `isset($obj->prop)`, or `!empty($obj->prop)` with `non_empty`.
    IssetProp {
        dst: Reg,
        obj: Reg,
        prop: NameRef,
        non_empty: bool,
    },
    /// `src !== null`.
    NotNull {
        dst: Reg,
        src: Reg,
    },
    /// `empty($slot)` -> bool (never emits undefined warning).
    EmptyVar {
        dst: Reg,
        slot: Reg,
    },
    /// `unset($slot)`: detach slot binding (without mutating shared `Ref` targets).
    UnsetVar {
        slot: Reg,
    },
    /// Read global constant by name (`DIRECTORY_SEPARATOR`, `PHP_EOL`, user `define()`).
    ReadConst {
        dst: Reg,
        name: ConstId,
        /// Global constant to try when a namespaced one does not exist.
        fallback: Option<ConstId>,
    },

    // --- Arrays & Paths ---
    NewArray {
        dst: Reg,
    },
    ArrayPush {
        arr: Reg,
        val: Reg,
    },
    ArrayInitSet {
        arr: Reg,
        key: Reg,
        val: Reg,
    },
    /// `$arr[] = &$src_slot`, or `$arr[key] = &$src_slot`, in an array literal.
    ArrayPushRef {
        arr: Reg,
        key: Option<Reg>,
        src_slot: Reg,
    },
    /// `...src` in an array literal.
    ArraySpread {
        arr: Reg,
        src: Reg,
    },
    /// Read an element. With `take`, `arr` is a temporary that this instruction consumes, so that it does not keep the
    /// array shared (and thus copied by the next write).
    ArrayGet {
        dst: Reg,
        arr: Reg,
        key: Reg,
        mode: FetchMode,
        take: bool,
    },
    ArrayPathAssign {
        dst: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        append: bool,
        val: Reg,
    },
    ArrayPathUpdate {
        dst: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        inc: bool,
        pre: bool,
    },
    BindArrayElemRef {
        dst_slot: Reg,
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        append: bool,
    },
    /// Make `base[k0]...` (or a new element) an alias of `src_slot`.
    SetElemRef {
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
        append: bool,
        src_slot: Reg,
    },
    /// Alias `dst_slot` to an object property.
    BindPropRef {
        dst_slot: Reg,
        obj: Reg,
        prop: NameRef,
    },
    /// Make an object property an alias of `src_slot`.
    SetPropRef {
        obj: Reg,
        prop: NameRef,
        src_slot: Reg,
    },
    /// Alias `dst_slot` to an element of an array held by a property.
    BindPropElemRef {
        dst_slot: Reg,
        obj: Reg,
        prop: NameRef,
        key_start: Reg,
        key_count: u32,
        append: bool,
    },
    /// Alias `dst_slot` to a static property.
    BindStaticRef {
        dst_slot: Reg,
        class_name: NameRef,
        prop: NameRef,
    },
    /// Make a static property an alias of `src_slot`.
    SetStaticRef {
        class_name: NameRef,
        prop: NameRef,
        src_slot: Reg,
    },
    /// Alias `dst_slot` to the variable named by `name`. In this and the next three instructions,
    /// `global` stands for `$GLOBALS['name']`.
    BindDynVar {
        dst_slot: Reg,
        name: Reg,
        global: bool,
    },
    /// Make the variable named by `name` an alias of `src_slot`.
    SetDynVarRef {
        name: Reg,
        src_slot: Reg,
        global: bool,
    },
    /// `unset($$name)`.
    UnsetDynVar {
        name: Reg,
        global: bool,
    },
    /// Read the variable named by `name`. The empty name stands for the whole of `$GLOBALS`.
    ReadDynVar {
        dst: Reg,
        name: Reg,
        global: bool,
        quiet: bool,
    },
    ArrayPathUnset {
        base_slot: Reg,
        key_start: Reg,
        key_count: u32,
    },

    // --- Foreach ---
    ForeachBegin {
        src: Reg,
        by_ref: bool,
    },
    ForeachNext {
        key_slot: Option<Reg>,
        val_slot: Reg,
        by_ref: bool,
        end_target: u32,
    },
    ForeachEnd,

    // --- Arithmetic, Comparison, Logic ---
    Add {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Sub {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Mul {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Div {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Mod {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Pow {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    BitAnd {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    BitOr {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    BitXor {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    ShiftLeft {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    ShiftRight {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Spaceship {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Concat {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Plus {
        dst: Reg,
        src: Reg,
    },
    Neg {
        dst: Reg,
        src: Reg,
    },
    Not {
        dst: Reg,
        src: Reg,
    },
    BitNot {
        dst: Reg,
        src: Reg,
    },
    CastInt {
        dst: Reg,
        src: Reg,
    },
    CastFloat {
        dst: Reg,
        src: Reg,
    },
    CastString {
        dst: Reg,
        src: Reg,
    },
    CastBool {
        dst: Reg,
        src: Reg,
    },
    CastArray {
        dst: Reg,
        src: Reg,
    },
    CastObject {
        dst: Reg,
        src: Reg,
    },
    DefineConst {
        name: ConstId,
        val: Reg,
    },
    ToBool {
        dst: Reg,
        src: Reg,
    },
    Eq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Neq {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Identical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    NotIdentical {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Lt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Lte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Gt {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    Gte {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
    },
    IncVar {
        dst: Option<Reg>,
        slot: Reg,
        pre: bool,
    },
    DecVar {
        dst: Option<Reg>,
        slot: Reg,
        pre: bool,
    },

    // --- Control Flow ---
    Jump {
        target: u32,
    },
    /// `break` / `continue` that leaves at least one `try` with a `finally`: run every
    /// intervening `finally`, unwind to `foreach_depth` active loops, then jump to `target`.
    JumpFinally {
        target: u32,
        foreach_depth: u32,
    },
    /// Enter a `finally` body by normal control flow.
    EnterFinally,
    JumpIfFalse {
        cond: Reg,
        target: u32,
    },
    JumpIfTrue {
        cond: Reg,
        target: u32,
    },

    /// Bind local `slot` to this function's `static` cell `index`; jumps to `target` when the
    /// cell is already initialized, otherwise falls through into the initializer code.
    BindStatic {
        slot: Reg,
        index: u32,
        target: u32,
    },
    /// Bind local `slot` by reference to the top-level global variable `name` (`global $x;`).
    BindGlobal {
        slot: Reg,
        name: NameRef,
    },

    // --- Functions, Closures, Objects, Classes ---
    MakeClosure {
        dst: Reg,
        func_id: FuncId,
        capture_spec: u32,
    },
    /// Define a function declared inside another function or a conditional block.
    DeclareFunction {
        func_id: FuncId,
    },
    /// Skip the evaluation of a parameter default when an argument was passed.
    InitParam {
        slot: Reg,
        target: u32,
    },
    /// Turn a callable value into a `Closure` (`f(...)`).
    MakeCallable {
        dst: Reg,
        callee: CalleeRef,
    },
    /// Declare an anonymous class the first time control gets here.
    DeclareAnonClass {
        class_idx: u32,
    },
    /// `$slot = src` as a statement: moves the temporary instead of copying it.
    StoreVar {
        slot: Reg,
        src: Reg,
    },
    /// `$slot .= src` as a statement.
    ConcatVar {
        slot: Reg,
        name: ConstId,
        src: Reg,
    },
    /// No `match` arm accepts `src`.
    MatchError {
        src: Reg,
    },
    /// Jump if argument `index` of the call about to be made is taken by reference.
    JumpIfRefArg {
        callee: CalleeRef,
        index: u32,
        target: u32,
    },
    /// Set the properties in the array `props` on a fresh clone.
    AssignProps {
        obj: Reg,
        props: Reg,
    },
    CallNamed {
        dst: Reg,
        /// Index into `FunctionChunk::fn_names`.
        name: u32,
        call_spec: u32,
    },
    CallValue {
        dst: Reg,
        callee: Reg,
        call_spec: u32,
    },
    /// Register class/interface/trait blueprint at runtime (`Program::classes[class_idx]`).
    DeclareClass {
        class_idx: u32,
    },
    /// Instantiate a class given by name or by an object of it.
    NewObject {
        dst: Reg,
        class_name: NameRef,
        call_spec: u32,
    },
    /// Shallow-clone object handle in `src` (invoking `__clone()` if defined).
    CloneObj {
        dst: Reg,
        src: Reg,
    },
    /// Read object property `$obj->prop`. With `quiet` (`isset` / `??` / `empty`), inaccessible
    /// and uninitialized properties read as null instead of throwing.
    PropGet {
        dst: Reg,
        obj: Reg,
        prop: NameRef,
        quiet: bool,
    },
    /// Write object property `$obj->prop = val`.
    PropSet {
        dst: Reg,
        obj: Reg,
        prop: NameRef,
        val: Reg,
    },
    /// Write or append into a nested array inside an object property (`$obj->prop[k0][] = val`).
    PropPathAssign {
        dst: Reg,
        obj: Reg,
        prop: NameRef,
        key_start: Reg,
        key_count: u32,
        append: bool,
        val: Reg,
    },
    /// `unset($obj->prop[k0]...)`.
    PropPathUnset {
        obj: Reg,
        prop: NameRef,
        key_start: Reg,
        key_count: u32,
    },
    /// Update object property `$obj->prop++` / `--`.
    PropUpdate {
        dst: Reg,
        obj: Reg,
        prop: NameRef,
        inc: bool,
        pre: bool,
    },
    /// `unset($obj->prop)`.
    PropUnset {
        obj: Reg,
        prop: NameRef,
    },
    /// Call instance method `$obj->method(args)`.
    CallMethod {
        dst: Reg,
        obj: Reg,
        method: NameRef,
        call_spec: u32,
    },
    /// Call static method `Class::method(args)` (handles `self`, `parent`, `static`).
    CallStaticMethod {
        dst: Reg,
        class_name: NameRef,
        method: NameRef,
        call_spec: u32,
    },
    /// Read static property `Class::$prop`. With `quiet` (`isset` / `??` / `empty`), undeclared
    /// and inaccessible properties read as null instead of throwing.
    StaticPropGet {
        dst: Reg,
        class_name: NameRef,
        prop: NameRef,
        quiet: bool,
    },
    /// Write static property `Class::$prop = val`.
    StaticPropSet {
        dst: Reg,
        class_name: NameRef,
        prop: NameRef,
        val: Reg,
    },
    /// Read class constant `Class::CONST` (or `Class::class`).
    ClassConstGet {
        dst: Reg,
        class_name: NameRef,
        name: NameRef,
    },
    /// `$obj instanceof ClassName`.
    InstanceOf {
        dst: Reg,
        obj: Reg,
        class_name: NameRef,
    },

    // --- Generators, Files, Exceptions ---
    /// Suspend active generator frame yielding optional `(key, val)`; resumes with sent value in `dst`.
    Yield {
        dst: Reg,
        key: Option<Reg>,
        val: Option<Reg>,
        /// Part of `yield from`: leaves the generator's own automatic keys alone.
        delegated: bool,
    },
    /// Dynamically compile & execute a PHP file via `include`/`require`/`_once`.
    IncludeFile {
        dst: Reg,
        path: Reg,
        kind: IncludeKind,
    },
    Throw {
        src: Reg,
    },
    EndFinally,
    Return {
        src: Option<Reg>,
    },

    // --- Output, Diagnostics & Termination ---
    Echo {
        src: Reg,
    },
    Exit {
        status: Option<Reg>,
    },
    PushSuppress,
    PopSuppress,
    Halt,
}

/// Compiled unit for a single function, method, closure, or top-level script.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionChunk {
    pub name: Vec<u8>,
    pub params: Vec<ParamSpec>,
    pub captures: Vec<CaptureSpec>,
    pub return_type: Option<TypeHint>,
    pub strict_types: bool,
    pub is_generator: bool,
    pub this_slot: Option<Reg>,
    pub var_slots: Vec<(Vec<u8>, Reg)>,
    /// Precomputed slots for PHP superglobals (`_GET`, `_POST`, etc.), avoiding per-call scans.
    pub superglobal_slots: Vec<(Vec<u8>, Reg)>,
    pub argv_slot: Option<Reg>,
    pub argc_slot: Option<Reg>,
    pub instructions: Vec<Instruction>,
    pub line_map: Vec<u32>,
    pub register_count: u32,
    pub call_specs: Vec<CallSpec>,
    pub fn_names: Vec<FnName>,
    pub capture_bindings: Vec<Vec<CaptureBinding>>,
    pub exception_regions: Vec<ExceptionRegion>,
    /// Number of `static $var` cells declared in the body.
    pub static_count: u32,
    /// Line of the declaration.
    pub line: u32,
    /// Calls `func_get_args()` and the like, so surplus arguments must be kept.
    pub keeps_extra_args: bool,
}

/// Immutable, verified bytecode program for one PHP source file.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub source_path: Option<PathBuf>,
    pub constants: Vec<Constant>,
    /// `functions[0]` is always the top-level script body.
    pub functions: Vec<FunctionChunk>,
    /// Class, interface, and trait blueprints declared in this file.
    pub classes: Vec<ClassBlueprint>,
    /// Functions defined as soon as the file is loaded.
    pub hoisted_functions: Vec<FuncId>,
    /// Classes declared as soon as the file is loaded, if everything they extend already is.
    pub hoisted_classes: Vec<u32>,
    /// `__COMPILER_HALT_OFFSET__`.
    pub halt_offset: Option<usize>,
    /// What compiling the file warned about, with lines. Reported each time it is loaded.
    pub deprecations: Vec<(u32, Vec<u8>)>,
}

/// Bytecode verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    EmptyProgram,
    TooManyRegisters {
        func: u32,
        count: u32,
        max: u32,
    },
    LineMapLengthMismatch {
        func: u32,
        instructions: usize,
        lines: usize,
    },
    RegisterOutOfBounds {
        func: u32,
        pc: usize,
        reg: u32,
        register_count: u32,
    },
    ConstantOutOfBounds {
        func: u32,
        pc: usize,
        constant: u32,
        pool_len: usize,
    },
    JumpTargetOutOfBounds {
        func: u32,
        pc: usize,
        target: u32,
        len: usize,
    },
    FuncIdOutOfBounds {
        func: u32,
        pc: usize,
        target_func: u32,
        func_count: usize,
    },
    ClassIdxOutOfBounds {
        func: u32,
        pc: usize,
        class_idx: u32,
        class_count: usize,
    },
    CallSpecOutOfBounds {
        func: u32,
        pc: usize,
        spec: u32,
        len: usize,
    },
    CaptureSpecOutOfBounds {
        func: u32,
        pc: usize,
        spec: u32,
        len: usize,
    },
    InvalidExceptionRegion {
        func: u32,
        region: usize,
    },
    StaticIndexOutOfBounds {
        func: u32,
        pc: usize,
        index: u32,
        count: u32,
    },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProgram => write!(f, "program contains no functions/instructions"),
            Self::TooManyRegisters { func, count, max } => {
                write!(f, "fn#{func}: register count {count} exceeds limit {max}")
            }
            Self::LineMapLengthMismatch {
                func,
                instructions,
                lines,
            } => write!(
                f,
                "fn#{func}: line map length {lines} does not match instruction count {instructions}"
            ),
            Self::RegisterOutOfBounds {
                func,
                pc,
                reg,
                register_count,
            } => write!(
                f,
                "fn#{func} pc {pc}: register r{reg} out of bounds (register_count={register_count})"
            ),
            Self::ConstantOutOfBounds {
                func,
                pc,
                constant,
                pool_len,
            } => write!(
                f,
                "fn#{func} pc {pc}: constant c{constant} out of bounds (pool_len={pool_len})"
            ),
            Self::StaticIndexOutOfBounds {
                func,
                pc,
                index,
                count,
            } => write!(
                f,
                "fn#{func} pc {pc}: static variable {index} out of bounds (static_count={count})"
            ),
            Self::JumpTargetOutOfBounds {
                func,
                pc,
                target,
                len,
            } => write!(
                f,
                "fn#{func} pc {pc}: jump target {target} out of bounds (instructions={len})"
            ),
            Self::FuncIdOutOfBounds {
                func,
                pc,
                target_func,
                func_count,
            } => write!(
                f,
                "fn#{func} pc {pc}: func_id {target_func} out of bounds (functions={func_count})"
            ),
            Self::ClassIdxOutOfBounds {
                func,
                pc,
                class_idx,
                class_count,
            } => write!(
                f,
                "fn#{func} pc {pc}: class_idx {class_idx} out of bounds (classes={class_count})"
            ),
            Self::CallSpecOutOfBounds {
                func,
                pc,
                spec,
                len,
            } => {
                write!(
                    f,
                    "fn#{func} pc {pc}: call_spec {spec} out of bounds (len={len})"
                )
            }
            Self::CaptureSpecOutOfBounds {
                func,
                pc,
                spec,
                len,
            } => write!(
                f,
                "fn#{func} pc {pc}: capture_spec {spec} out of bounds (len={len})"
            ),
            Self::InvalidExceptionRegion { func, region } => {
                write!(f, "fn#{func}: invalid exception region #{region}")
            }
        }
    }
}

/// Verify structural invariants of every compiled function chunk before VM execution.
pub fn verify_program(program: &Program) -> Result<(), VerifyError> {
    if program.functions.is_empty() {
        return Err(VerifyError::EmptyProgram);
    }

    let func_count = program.functions.len();
    let check_func = |target: FuncId| {
        if (target.0 as usize) < func_count {
            return Ok(());
        }
        Err(VerifyError::FuncIdOutOfBounds {
            func: 0,
            pc: 0,
            target_func: target.0,
            func_count,
        })
    };
    for c in &program.constants {
        if let Constant::Thunk(func_id) = c {
            check_func(*func_id)?;
        }
    }
    for func_id in &program.hoisted_functions {
        check_func(*func_id)?;
    }
    for &class_idx in &program.hoisted_classes {
        if class_idx as usize >= program.classes.len() {
            return Err(VerifyError::ClassIdxOutOfBounds {
                func: 0,
                pc: 0,
                class_idx,
                class_count: program.classes.len(),
            });
        }
    }
    for class in &program.classes {
        for m in &class.methods {
            check_func(m.func_id)?;
        }
        let consts = class.constants.iter().map(|c| c.value);
        let defaults = class.properties.iter().filter_map(|p| p.default_const);
        let cases = class.enum_cases.iter().filter_map(|c| c.value);
        for id in consts.chain(defaults).chain(cases) {
            if id.0 as usize >= program.constants.len() {
                return Err(VerifyError::ConstantOutOfBounds {
                    func: 0,
                    pc: 0,
                    constant: id.0,
                    pool_len: program.constants.len(),
                });
            }
        }
    }

    for (func_idx, chunk) in program.functions.iter().enumerate() {
        let f = func_idx as u32;
        if chunk.register_count > MAX_REGISTERS {
            return Err(VerifyError::TooManyRegisters {
                func: f,
                count: chunk.register_count,
                max: MAX_REGISTERS,
            });
        }
        if chunk.instructions.is_empty() {
            return Err(VerifyError::EmptyProgram);
        }
        if chunk.line_map.len() != chunk.instructions.len() {
            return Err(VerifyError::LineMapLengthMismatch {
                func: f,
                instructions: chunk.instructions.len(),
                lines: chunk.line_map.len(),
            });
        }

        let check_reg = |pc: usize, reg: Reg| -> Result<(), VerifyError> {
            if reg.0 >= chunk.register_count {
                Err(VerifyError::RegisterOutOfBounds {
                    func: f,
                    pc,
                    reg: reg.0,
                    register_count: chunk.register_count,
                })
            } else {
                Ok(())
            }
        };

        let check_const = |pc: usize, constant: ConstId| -> Result<(), VerifyError> {
            if (constant.0 as usize) >= program.constants.len() {
                Err(VerifyError::ConstantOutOfBounds {
                    func: f,
                    pc,
                    constant: constant.0,
                    pool_len: program.constants.len(),
                })
            } else {
                Ok(())
            }
        };

        let check_jump = |pc: usize, target: u32| -> Result<(), VerifyError> {
            if (target as usize) >= chunk.instructions.len() {
                Err(VerifyError::JumpTargetOutOfBounds {
                    func: f,
                    pc,
                    target,
                    len: chunk.instructions.len(),
                })
            } else {
                Ok(())
            }
        };

        let check_name = |pc: usize, name: NameRef| match name {
            NameRef::Const(c) => check_const(pc, c),
            NameRef::Reg(r) => check_reg(pc, r),
        };

        let check_keys = |pc: usize, start: Reg, count: u32| match count
            .checked_sub(1)
            .map(|n| start.0.checked_add(n))
        {
            None => Ok(()),
            Some(last) => check_reg(pc, Reg(last.unwrap_or(u32::MAX))),
        };

        let check_fn_name = |pc: usize, name: u32| {
            if (name as usize) < chunk.fn_names.len() {
                return Ok(());
            }
            Err(VerifyError::ConstantOutOfBounds {
                func: f,
                pc,
                constant: name,
                pool_len: chunk.fn_names.len(),
            })
        };

        let check_callee = |pc: usize, callee: CalleeRef| match callee {
            CalleeRef::Named(n) => check_fn_name(pc, n),
            CalleeRef::Value(r) => check_reg(pc, r),
            CalleeRef::Method { obj, method } => {
                check_reg(pc, obj)?;
                check_name(pc, method)
            }
            CalleeRef::Static { class, method } => {
                check_name(pc, class)?;
                check_name(pc, method)
            }
            CalleeRef::New(class) => check_name(pc, class),
        };

        let check_call_spec = |pc: usize, call_spec: u32| -> Result<(), VerifyError> {
            let Some(spec) = chunk.call_specs.get(call_spec as usize) else {
                return Err(VerifyError::CallSpecOutOfBounds {
                    func: f,
                    pc,
                    spec: call_spec,
                    len: chunk.call_specs.len(),
                });
            };
            for arg in &spec.args {
                check_reg(pc, arg.reg)?;
                if let Some(rs) = arg.ref_slot {
                    check_reg(pc, rs)?;
                }
                if let Some(n) = arg.name {
                    check_const(pc, n)?;
                }
            }
            Ok(())
        };

        if let Some(ts) = chunk.this_slot {
            check_reg(0, ts)?;
        }
        for (_, slot) in &chunk.var_slots {
            check_reg(0, *slot)?;
        }
        for (_, slot) in &chunk.superglobal_slots {
            check_reg(0, *slot)?;
        }
        if let Some(s) = chunk.argv_slot {
            check_reg(0, s)?;
        }
        if let Some(s) = chunk.argc_slot {
            check_reg(0, s)?;
        }
        for p in &chunk.params {
            check_reg(0, p.slot)?;
            if let Some(c) = p.default_const {
                check_const(0, c)?;
            }
            for attr in &p.attributes {
                for &(_, ac) in &attr.args {
                    check_const(0, ac)?;
                }
            }
        }
        for cap in &chunk.captures {
            check_reg(0, cap.slot)?;
        }
        for (ri, region) in chunk.exception_regions.iter().enumerate() {
            if region.try_start > region.try_end
                || (region.try_end as usize) > chunk.instructions.len()
            {
                return Err(VerifyError::InvalidExceptionRegion {
                    func: f,
                    region: ri,
                });
            }
            for c in &region.catches {
                if (c.target as usize) >= chunk.instructions.len() {
                    return Err(VerifyError::InvalidExceptionRegion {
                        func: f,
                        region: ri,
                    });
                }
                if let Some(slot) = c.var_slot {
                    check_reg(0, slot)?;
                }
            }
            if let Some(ft) = region.finally_target
                && ((ft as usize) >= chunk.instructions.len() || ft < region.try_end)
            {
                return Err(VerifyError::InvalidExceptionRegion {
                    func: f,
                    region: ri,
                });
            }
        }

        for (pc, &instr) in chunk.instructions.iter().enumerate() {
            match instr {
                Instruction::LoadConst { dst, constant } => {
                    check_reg(pc, dst)?;
                    check_const(pc, constant)?;
                }
                Instruction::ReadConst {
                    dst,
                    name,
                    fallback,
                } => {
                    check_reg(pc, dst)?;
                    check_const(pc, name)?;
                    if let Some(c) = fallback {
                        check_const(pc, c)?;
                    }
                }
                Instruction::ReadVar { dst, slot, name } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, slot)?;
                    check_const(pc, name)?;
                }
                Instruction::IssetVar { dst, slot } | Instruction::EmptyVar { dst, slot } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, slot)?;
                }
                Instruction::IssetElem { dst, arr, key, .. }
                | Instruction::ArrayGet { dst, arr, key, .. } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, arr)?;
                    check_reg(pc, key)?;
                }
                Instruction::IssetProp { dst, obj, prop, .. } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                }
                Instruction::ArrayPushRef { arr, key, src_slot } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, src_slot)?;
                    if let Some(k) = key {
                        check_reg(pc, k)?;
                    }
                }
                Instruction::ArraySpread { arr, src } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, src)?;
                }
                Instruction::SetElemRef {
                    base_slot,
                    key_start,
                    key_count,
                    src_slot,
                    ..
                } => {
                    check_reg(pc, base_slot)?;
                    check_reg(pc, src_slot)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::BindPropElemRef {
                    dst_slot,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    ..
                } => {
                    check_reg(pc, dst_slot)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::BindPropRef {
                    dst_slot: slot,
                    obj,
                    prop,
                }
                | Instruction::SetPropRef {
                    src_slot: slot,
                    obj,
                    prop,
                } => {
                    check_reg(pc, slot)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                }
                Instruction::BindStaticRef {
                    dst_slot: slot,
                    class_name,
                    prop,
                }
                | Instruction::SetStaticRef {
                    src_slot: slot,
                    class_name,
                    prop,
                } => {
                    check_reg(pc, slot)?;
                    check_name(pc, class_name)?;
                    check_name(pc, prop)?;
                }
                Instruction::BindDynVar {
                    dst_slot: dst,
                    name,
                    ..
                }
                | Instruction::SetDynVarRef {
                    src_slot: dst,
                    name,
                    ..
                }
                | Instruction::ReadDynVar { dst, name, .. } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, name)?;
                }
                Instruction::UnsetDynVar { name, .. } => check_reg(pc, name)?,
                Instruction::DeclareFunction { func_id } => check_func(func_id)?,
                Instruction::InitParam { slot, target } => {
                    check_reg(pc, slot)?;
                    check_jump(pc, target)?;
                }
                Instruction::JumpIfRefArg { callee, target, .. } => {
                    check_callee(pc, callee)?;
                    check_jump(pc, target)?;
                }
                Instruction::MakeCallable { dst, callee } => {
                    check_reg(pc, dst)?;
                    check_callee(pc, callee)?;
                }
                Instruction::AssignProps { obj, props } => {
                    check_reg(pc, obj)?;
                    check_reg(pc, props)?;
                }
                Instruction::AssignVar { dst, slot, src } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, slot)?;
                    check_reg(pc, src)?;
                }
                Instruction::BindVarRef { dst_slot, src_slot } => {
                    check_reg(pc, dst_slot)?;
                    check_reg(pc, src_slot)?;
                }
                Instruction::UnsetVar { slot } | Instruction::NewArray { dst: slot } => {
                    check_reg(pc, slot)?;
                }
                Instruction::ArrayPush { arr, val } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, val)?;
                }
                Instruction::ArrayInitSet { arr, key, val } => {
                    check_reg(pc, arr)?;
                    check_reg(pc, key)?;
                    check_reg(pc, val)?;
                }
                Instruction::ArrayPathAssign {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    val,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, base_slot)?;
                    check_reg(pc, val)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::ArrayPathUpdate {
                    dst,
                    base_slot,
                    key_start,
                    key_count,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, base_slot)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::BindArrayElemRef {
                    dst_slot,
                    base_slot,
                    key_start,
                    key_count,
                    ..
                } => {
                    check_reg(pc, dst_slot)?;
                    check_reg(pc, base_slot)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::ArrayPathUnset {
                    base_slot,
                    key_start,
                    key_count,
                } => {
                    check_reg(pc, base_slot)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::ForeachBegin { src, .. } => check_reg(pc, src)?,
                Instruction::ForeachNext {
                    key_slot,
                    val_slot,
                    end_target,
                    ..
                } => {
                    if let Some(k) = key_slot {
                        check_reg(pc, k)?;
                    }
                    check_reg(pc, val_slot)?;
                    check_jump(pc, end_target)?;
                }
                Instruction::Move { dst, src }
                | Instruction::NotNull { dst, src }
                | Instruction::StoreVar { slot: dst, src }
                | Instruction::Plus { dst, src }
                | Instruction::Neg { dst, src }
                | Instruction::Not { dst, src }
                | Instruction::BitNot { dst, src }
                | Instruction::CastInt { dst, src }
                | Instruction::CastFloat { dst, src }
                | Instruction::CastString { dst, src }
                | Instruction::CastBool { dst, src }
                | Instruction::CastArray { dst, src }
                | Instruction::CastObject { dst, src }
                | Instruction::ToBool { dst, src }
                | Instruction::CloneObj { dst, src }
                | Instruction::IncludeFile { dst, path: src, .. } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, src)?;
                }
                Instruction::DefineConst { name, val } => {
                    check_const(pc, name)?;
                    check_reg(pc, val)?;
                }
                Instruction::IncVar { dst, slot, .. } | Instruction::DecVar { dst, slot, .. } => {
                    if let Some(dst) = dst {
                        check_reg(pc, dst)?;
                    }
                    check_reg(pc, slot)?;
                }
                Instruction::Add { dst, lhs, rhs }
                | Instruction::Sub { dst, lhs, rhs }
                | Instruction::Mul { dst, lhs, rhs }
                | Instruction::Div { dst, lhs, rhs }
                | Instruction::Mod { dst, lhs, rhs }
                | Instruction::Pow { dst, lhs, rhs }
                | Instruction::BitAnd { dst, lhs, rhs }
                | Instruction::BitOr { dst, lhs, rhs }
                | Instruction::BitXor { dst, lhs, rhs }
                | Instruction::ShiftLeft { dst, lhs, rhs }
                | Instruction::ShiftRight { dst, lhs, rhs }
                | Instruction::Spaceship { dst, lhs, rhs }
                | Instruction::Concat { dst, lhs, rhs }
                | Instruction::Eq { dst, lhs, rhs }
                | Instruction::Neq { dst, lhs, rhs }
                | Instruction::Identical { dst, lhs, rhs }
                | Instruction::NotIdentical { dst, lhs, rhs }
                | Instruction::Lt { dst, lhs, rhs }
                | Instruction::Lte { dst, lhs, rhs }
                | Instruction::Gt { dst, lhs, rhs }
                | Instruction::Gte { dst, lhs, rhs } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, lhs)?;
                    check_reg(pc, rhs)?;
                }
                Instruction::Jump { target } | Instruction::JumpFinally { target, .. } => {
                    check_jump(pc, target)?;
                }
                Instruction::BindStatic {
                    slot,
                    index,
                    target,
                } => {
                    check_reg(pc, slot)?;
                    check_jump(pc, target)?;
                    if index >= chunk.static_count {
                        return Err(VerifyError::StaticIndexOutOfBounds {
                            func: f,
                            pc,
                            index,
                            count: chunk.static_count,
                        });
                    }
                }
                Instruction::BindGlobal { slot, name } => {
                    check_reg(pc, slot)?;
                    check_name(pc, name)?;
                }
                Instruction::JumpIfFalse { cond, target }
                | Instruction::JumpIfTrue { cond, target } => {
                    check_reg(pc, cond)?;
                    check_jump(pc, target)?;
                }
                Instruction::MakeClosure {
                    dst,
                    func_id,
                    capture_spec,
                } => {
                    check_reg(pc, dst)?;
                    if (func_id.0 as usize) >= program.functions.len() {
                        return Err(VerifyError::FuncIdOutOfBounds {
                            func: f,
                            pc,
                            target_func: func_id.0,
                            func_count: program.functions.len(),
                        });
                    }
                    let Some(bindings) = chunk.capture_bindings.get(capture_spec as usize) else {
                        return Err(VerifyError::CaptureSpecOutOfBounds {
                            func: f,
                            pc,
                            spec: capture_spec,
                            len: chunk.capture_bindings.len(),
                        });
                    };
                    for b in bindings {
                        check_reg(pc, b.src_slot)?;
                    }
                }
                Instruction::CallNamed {
                    dst,
                    name,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_fn_name(pc, name)?;
                    check_call_spec(pc, call_spec)?;
                }
                Instruction::CallValue {
                    dst,
                    callee,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, callee)?;
                    check_call_spec(pc, call_spec)?;
                }
                Instruction::DeclareClass { class_idx }
                | Instruction::DeclareAnonClass { class_idx } => {
                    if (class_idx as usize) >= program.classes.len() {
                        return Err(VerifyError::ClassIdxOutOfBounds {
                            func: f,
                            pc,
                            class_idx,
                            class_count: program.classes.len(),
                        });
                    }
                }
                Instruction::NewObject {
                    dst,
                    class_name,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_name(pc, class_name)?;
                    check_call_spec(pc, call_spec)?;
                }
                Instruction::PropGet { dst, obj, prop, .. }
                | Instruction::PropUpdate { dst, obj, prop, .. }
                | Instruction::InstanceOf {
                    dst,
                    obj,
                    class_name: prop,
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                }
                Instruction::PropSet {
                    dst,
                    obj,
                    prop,
                    val,
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                    check_reg(pc, val)?;
                }
                Instruction::PropPathAssign {
                    dst,
                    obj,
                    prop,
                    key_start,
                    key_count,
                    val,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                    check_keys(pc, key_start, key_count)?;
                    check_reg(pc, val)?;
                }
                Instruction::PropPathUnset {
                    obj,
                    prop,
                    key_start,
                    key_count,
                } => {
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                    check_keys(pc, key_start, key_count)?;
                }
                Instruction::PropUnset { obj, prop } => {
                    check_reg(pc, obj)?;
                    check_name(pc, prop)?;
                }
                Instruction::CallMethod {
                    dst,
                    obj,
                    method,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, obj)?;
                    check_name(pc, method)?;
                    check_call_spec(pc, call_spec)?;
                }
                Instruction::CallStaticMethod {
                    dst,
                    class_name,
                    method,
                    call_spec,
                } => {
                    check_reg(pc, dst)?;
                    check_name(pc, class_name)?;
                    check_name(pc, method)?;
                    check_call_spec(pc, call_spec)?;
                }
                Instruction::StaticPropGet {
                    dst,
                    class_name,
                    prop,
                    ..
                }
                | Instruction::ClassConstGet {
                    dst,
                    class_name,
                    name: prop,
                } => {
                    check_reg(pc, dst)?;
                    check_name(pc, class_name)?;
                    check_name(pc, prop)?;
                }
                Instruction::StaticPropSet {
                    dst,
                    class_name,
                    prop,
                    val,
                } => {
                    check_reg(pc, dst)?;
                    check_name(pc, class_name)?;
                    check_name(pc, prop)?;
                    check_reg(pc, val)?;
                }
                Instruction::Yield { dst, key, val, .. } => {
                    check_reg(pc, dst)?;
                    if let Some(k) = key {
                        check_reg(pc, k)?;
                    }
                    if let Some(v) = val {
                        check_reg(pc, v)?;
                    }
                }
                Instruction::Throw { src }
                | Instruction::Echo { src }
                | Instruction::MatchError { src } => check_reg(pc, src)?,
                Instruction::ConcatVar { slot, name, src } => {
                    check_reg(pc, slot)?;
                    check_const(pc, name)?;
                    check_reg(pc, src)?;
                }
                Instruction::Return { src } | Instruction::Exit { status: src } => {
                    if let Some(r) = src {
                        check_reg(pc, r)?;
                    }
                }
                Instruction::ForeachEnd
                | Instruction::EnterFinally
                | Instruction::EndFinally
                | Instruction::PushSuppress
                | Instruction::PopSuppress
                | Instruction::Halt => {}
            }
        }
    }

    Ok(())
}
