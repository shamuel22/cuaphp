//! Binary form of compiled programs.
//!
//! Every struct is destructured and every enum matched in full, so a field or variant added to
//! the bytecode does not compile until it is listed here. Decoding never panics and never
//! allocates more than the input justifies; whether the result is a valid program is for
//! `bytecode::verify_program` to say.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::bytecode::{
    AttributeSpec, CallArg, CallSpec, CalleeRef, CaptureBinding, CaptureSpec, CatchClause,
    ClassBlueprint, ClassConstSpec, ClassKind, ConstId, Constant, EnumCaseSpec, ExceptionRegion,
    FetchMode, FnName, FuncId, FunctionChunk, IncludeKind, Instruction, MethodSpec, NameRef,
    ParamSpec, Program, PropertySpec, Reg, TypeHint, Visibility,
};
use crate::syntax::ast::TraitRule;

/// Nesting of array constants and types accepted from a file.
const MAX_DEPTH: u32 = 512;

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    depth: u32,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.data.split_first()?;
        self.data = rest;
        Some(b)
    }

    /// LEB128.
    fn number(&mut self) -> Option<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            let bits = u64::from(b & 0x7f);
            if shift == 63 && bits > 1 {
                return None;
            }
            n |= bits << shift;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }

    /// Element count. Every element takes at least one byte.
    fn count(&mut self) -> Option<usize> {
        usize::try_from(self.number()?)
            .ok()
            .filter(|n| *n <= self.data.len())
    }
}

fn put_number(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

trait Codec: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn get(r: &mut Reader) -> Option<Self>;
}

impl Codec for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn get(r: &mut Reader) -> Option<Self> {
        match r.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl Codec for u32 {
    fn put(&self, out: &mut Vec<u8>) {
        put_number(u64::from(*self), out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        r.number()?.try_into().ok()
    }
}

impl Codec for usize {
    fn put(&self, out: &mut Vec<u8>) {
        put_number(*self as u64, out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        r.number()?.try_into().ok()
    }
}

impl Codec for i64 {
    fn put(&self, out: &mut Vec<u8>) {
        put_number(((self << 1) ^ (self >> 63)) as u64, out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let n = r.number()?;
        Some((n >> 1) as i64 ^ -((n & 1) as i64))
    }
}

impl Codec for f64 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_bits().to_le_bytes());
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let (bits, rest) = r.data.split_first_chunk::<8>()?;
        r.data = rest;
        Some(Self::from_bits(u64::from_le_bytes(*bits)))
    }
}

impl Codec for Vec<u8> {
    fn put(&self, out: &mut Vec<u8>) {
        put_number(self.len() as u64, out);
        out.extend_from_slice(self);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        let n = r.count()?;
        let (bytes, rest) = r.data.split_at(n);
        r.data = rest;
        Some(bytes.to_vec())
    }
}

impl Codec for PathBuf {
    fn put(&self, out: &mut Vec<u8>) {
        self.as_os_str().as_bytes().to_vec().put(out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(Self::from(OsStr::from_bytes(&Vec::<u8>::get(r)?)))
    }
}

impl<T: Codec> Codec for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(v) = self {
            v.put(out);
        }
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some(if bool::get(r)? {
            Some(T::get(r)?)
        } else {
            None
        })
    }
}

impl<T: Codec> Codec for Box<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (**self).put(out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        r.depth += 1;
        if r.depth > MAX_DEPTH {
            return None;
        }
        let v = T::get(r)?;
        r.depth -= 1;
        Some(Self::new(v))
    }
}

impl<A: Codec, B: Codec> Codec for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut Reader) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

/// Lists. Not implemented for every `Vec<T>` because byte strings have a form of their own.
macro_rules! lists {
    ($($t:ty),* $(,)?) => {$(
        impl Codec for Vec<$t> {
            fn put(&self, out: &mut Vec<u8>) {
                put_number(self.len() as u64, out);
                for v in self {
                    v.put(out);
                }
            }
            fn get(r: &mut Reader) -> Option<Self> {
                let n = r.count()?;
                r.depth += 1;
                if r.depth > MAX_DEPTH {
                    return None;
                }
                // Elements are larger in memory than here: grow instead of trusting the count.
                let mut list = Self::with_capacity(n.min(1024));
                for _ in 0..n {
                    list.push(Codec::get(r)?);
                }
                r.depth -= 1;
                list.shrink_to_fit();
                Some(list)
            }
        }
    )*};
}

macro_rules! id {
    ($($t:ident),*) => {$(
        impl Codec for $t {
            fn put(&self, out: &mut Vec<u8>) {
                self.0.put(out);
            }
            fn get(r: &mut Reader) -> Option<Self> {
                Codec::get(r).map(Self)
            }
        }
    )*};
}

macro_rules! record {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl Codec for $t {
            fn put(&self, out: &mut Vec<u8>) {
                let Self { $($f),* } = self;
                $($f.put(out);)*
            }
            fn get(r: &mut Reader) -> Option<Self> {
                Some(Self { $($f: Codec::get(r)?),* })
            }
        }
    };
}

macro_rules! choice {
    ($t:ident { $($v:ident $(($p:ident))? $({ $($f:ident),* })?),* $(,)? }) => {
        impl Codec for $t {
            fn put(&self, out: &mut Vec<u8>) {
                enum Tag { $($v),* }
                match self {
                    $(Self::$v $(($p))? $({ $($f),* })? => {
                        out.push(Tag::$v as u8);
                        $($p.put(out);)?
                        $($($f.put(out);)*)?
                    })*
                }
            }
            fn get(r: &mut Reader) -> Option<Self> {
                enum Tag { $($v),* }
                let tag = r.byte()?;
                $(if tag == Tag::$v as u8 {
                    return Some(Self::$v $(({
                        let $p = Codec::get(r)?;
                        $p
                    }))? $({ $($f: Codec::get(r)?),* })?);
                })*
                None
            }
        }
    };
}

id!(Reg, ConstId, FuncId);
lists!(
    (u32, Vec<u8>),
    Vec<u8>,
    u32,
    FuncId,
    TypeHint,
    Constant,
    (Option<Constant>, Constant),
    (Option<Vec<u8>>, ConstId),
    (Vec<u8>, Reg),
    AttributeSpec,
    ParamSpec,
    CaptureSpec,
    PropertySpec,
    ClassConstSpec,
    MethodSpec,
    EnumCaseSpec,
    TraitRule,
    ClassBlueprint,
    CatchClause,
    ExceptionRegion,
    CallArg,
    CallSpec,
    CaptureBinding,
    Vec<CaptureBinding>,
    FnName,
    Instruction,
    FunctionChunk,
);
choice!(NameRef { Const(a), Reg(a) });
choice!(CalleeRef { Named(a), Value(a), Method { obj, method }, Static { class, method }, New(a) });
choice!(Visibility {
    Public,
    Protected,
    Private
});
choice!(ClassKind {
    Class,
    AbstractClass,
    FinalClass,
    Interface,
    Trait,
    Enum
});
choice!(Constant { Null, Bool(a), Int(a), Float(a), Bytes(a), Array(a), Thunk(a) });
choice!(TypeHint { Int, Float, String, Bool, Array, Null, Void, Mixed, Callable, Object, False, True, Never, Named(a), Nullable(a), Union(a), Intersection(a) });
choice!(IncludeKind {
    Include,
    IncludeOnce,
    Require,
    RequireOnce,
    Eval
});
choice!(FetchMode {
    Read,
    Quiet,
    List,
    Modify
});
choice!(TraitRule { InsteadOf { winner, method, losers }, Alias { origin, method, alias, visibility } });
record!(FnName {
    display,
    lower,
    fallback
});
record!(AttributeSpec { name, args });
record!(ParamSpec {
    name,
    slot,
    type_hint,
    by_ref,
    variadic,
    default_const,
    attributes
});
record!(CaptureSpec { slot, by_ref });
record!(PropertySpec {
    name,
    visibility,
    set_visibility,
    is_static,
    is_readonly,
    type_hint,
    default_const,
    attributes
});
record!(ClassConstSpec {
    name,
    visibility,
    value
});
record!(MethodSpec {
    name,
    visibility,
    is_static,
    is_abstract,
    is_final,
    func_id,
    attributes
});
record!(EnumCaseSpec { name, value });
record!(ClassBlueprint {
    name,
    kind,
    is_readonly,
    parent,
    interfaces,
    traits,
    trait_rules,
    properties,
    constants,
    methods,
    attributes,
    enum_backing,
    enum_cases,
    line
});
record!(CatchClause {
    class_name,
    var_slot,
    target
});
record!(ExceptionRegion {
    try_start,
    try_end,
    catches,
    finally_target,
    foreach_depth,
    finally_depth
});
record!(CallArg {
    name,
    reg,
    ref_slot,
    temporary,
    unpack
});
record!(CallSpec { args });
record!(CaptureBinding { src_slot, by_ref });
record!(FunctionChunk {
    name,
    params,
    captures,
    return_type,
    strict_types,
    is_generator,
    this_slot,
    var_slots,
    superglobal_slots,
    argv_slot,
    argc_slot,
    instructions,
    line_map,
    register_count,
    call_specs,
    fn_names,
    capture_bindings,
    exception_regions,
    static_count,
    line,
    keeps_extra_args
});
record!(Program {
    source_path,
    constants,
    functions,
    classes,
    hoisted_functions,
    hoisted_classes,
    halt_offset,
    deprecations
});
choice!(Instruction { LoadConst { dst, constant }, Move { dst, src }, AssignVar { dst, slot, src }, BindVarRef { dst_slot, src_slot }, ReadVar { dst, slot, name }, IssetVar { dst, slot }, IssetElem { dst, arr, key, non_empty, take }, IssetProp { dst, obj, prop, non_empty }, NotNull { dst, src }, EmptyVar { dst, slot }, UnsetVar { slot }, ReadConst { dst, name, fallback }, NewArray { dst }, ArrayPush { arr, val }, ArrayInitSet { arr, key, val }, ArrayPushRef { arr, key, src_slot }, ArraySpread { arr, src }, ArrayGet { dst, arr, key, mode, take }, ArrayPathAssign { dst, base_slot, key_start, key_count, append, val }, ArrayPathUpdate { dst, base_slot, key_start, key_count, inc, pre }, BindArrayElemRef { dst_slot, base_slot, key_start, key_count, append }, SetElemRef { base_slot, key_start, key_count, append, src_slot }, BindPropRef { dst_slot, obj, prop }, SetPropRef { obj, prop, src_slot }, BindPropElemRef { dst_slot, obj, prop, key_start, key_count, append }, BindStaticRef { dst_slot, class_name, prop }, SetStaticRef { class_name, prop, src_slot }, BindDynVar { dst_slot, name, global }, SetDynVarRef { name, src_slot, global }, UnsetDynVar { name, global }, ReadDynVar { dst, name, global, quiet }, ArrayPathUnset { base_slot, key_start, key_count }, ForeachBegin { src, by_ref }, ForeachNext { key_slot, val_slot, by_ref, end_target }, ForeachEnd, Add { dst, lhs, rhs }, Sub { dst, lhs, rhs }, Mul { dst, lhs, rhs }, Div { dst, lhs, rhs }, Mod { dst, lhs, rhs }, Pow { dst, lhs, rhs }, BitAnd { dst, lhs, rhs }, BitOr { dst, lhs, rhs }, BitXor { dst, lhs, rhs }, ShiftLeft { dst, lhs, rhs }, ShiftRight { dst, lhs, rhs }, Spaceship { dst, lhs, rhs }, Concat { dst, lhs, rhs }, Plus { dst, src }, Neg { dst, src }, Not { dst, src }, BitNot { dst, src }, CastInt { dst, src }, CastFloat { dst, src }, CastString { dst, src }, CastBool { dst, src }, CastArray { dst, src }, CastObject { dst, src }, DefineConst { name, val }, ToBool { dst, src }, Eq { dst, lhs, rhs }, Neq { dst, lhs, rhs }, Identical { dst, lhs, rhs }, NotIdentical { dst, lhs, rhs }, Lt { dst, lhs, rhs }, Lte { dst, lhs, rhs }, Gt { dst, lhs, rhs }, Gte { dst, lhs, rhs }, IncVar { dst, slot, pre }, DecVar { dst, slot, pre }, Jump { target }, JumpFinally { target, foreach_depth }, EnterFinally, JumpIfFalse { cond, target }, JumpIfTrue { cond, target }, BindStatic { slot, index, target }, BindGlobal { slot, name }, MakeClosure { dst, func_id, capture_spec }, DeclareFunction { func_id }, InitParam { slot, target }, MakeCallable { dst, callee }, DeclareAnonClass { class_idx }, StoreVar { slot, src }, ConcatVar { slot, name, src }, MatchError { src }, JumpIfRefArg { callee, index, target }, AssignProps { obj, props }, CallNamed { dst, name, call_spec }, CallValue { dst, callee, call_spec }, DeclareClass { class_idx }, NewObject { dst, class_name, call_spec }, CloneObj { dst, src }, PropGet { dst, obj, prop, quiet }, PropSet { dst, obj, prop, val }, PropPathAssign { dst, obj, prop, key_start, key_count, append, val }, PropPathUnset { obj, prop, key_start, key_count }, PropUpdate { dst, obj, prop, inc, pre }, PropUnset { obj, prop }, CallMethod { dst, obj, method, call_spec }, CallStaticMethod { dst, class_name, method, call_spec }, StaticPropGet { dst, class_name, prop, quiet }, StaticPropSet { dst, class_name, prop, val }, ClassConstGet { dst, class_name, name }, InstanceOf { dst, obj, class_name }, Yield { dst, key, val, delegated }, IncludeFile { dst, path, kind }, Throw { src }, EndFinally, Return { src }, Echo { src }, Exit { status }, PushSuppress, PopSuppress, Halt });

pub(crate) fn encode(program: &Program) -> Vec<u8> {
    let mut out = Vec::new();
    program.put(&mut out);
    out
}

/// `None` if `data` is not exactly one program.
pub(crate) fn decode(data: &[u8]) -> Option<Program> {
    let mut r = Reader { data, depth: 0 };
    let program = Program::get(&mut r)?;
    r.data.is_empty().then_some(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::verify_program;
    use crate::source::SourceFile;

    /// Every language fixture survives a round trip, and damaged data is an error or a program
    /// that can be verified, never a panic.
    #[test]
    fn programs_round_trip_and_damage_is_contained() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/language");
        let mut seed = 1u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "php") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let program = crate::compile(&SourceFile::new(path, bytes)).unwrap();
            let data = encode(&program);
            assert!(decode(&data).unwrap() == program);
            assert!(decode(&data[..data.len() - 1]).is_none());
            for _ in 0..200 {
                let mut bad = data.clone();
                for _ in 0..=random() % 3 {
                    let at = random() % bad.len();
                    bad[at] = random() as u8;
                }
                if let Some(p) = decode(&bad) {
                    let _ = verify_program(&p);
                }
            }
        }
        // Nesting that would overflow the stack.
        assert!(
            TypeHint::get(&mut Reader {
                data: &[14; 100_000],
                depth: 0
            })
            .is_none()
        );
    }
}
