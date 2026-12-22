//! String functions of `ext-standard`.

use crate::heap::PhpArray;
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value};
use crate::value::Value;
use crate::vm::Vm;

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "str_ireplace(array|string $search, array|string $replace, array|string $subject, mixed &$count = null)",
        |vm, c| replace(vm, c, true),
    ),
    (
        "str_replace(array|string $search, array|string $replace, array|string $subject, mixed &$count = null)",
        |vm, c| replace(vm, c, false),
    ),
];

/// Bytes of an array element where a string is expected.
fn element(vm: &mut Vm, c: &mut Call, v: &Value) -> Result<Vec<u8>, Fail> {
    let v = vm.heap.clone_deref(v);
    Ok(vm.stringify(c.frames, v, c.host)?)
}

/// The elements of an array argument, or a string argument as the only one.
fn texts(vm: &mut Vm, c: &mut Call, i: usize) -> Result<Vec<Vec<u8>>, Fail> {
    let Value::Array(id) = c.args[i] else {
        return Ok(vec![c.bytes(i).to_vec()]);
    };
    let entries = vm.heap.array(id).raw_entries().iter().flatten();
    let items: Vec<Value> = entries.map(|(_, v)| v.clone()).collect();
    items.iter().map(|v| element(vm, c, v)).collect()
}

/// Replace every occurrence of `needle`, adding to `count`.
fn replace_all(text: Vec<u8>, needle: &[u8], with: &[u8], fold: bool, count: &mut i64) -> Vec<u8> {
    let Some(&first) = needle.first() else {
        return text;
    };
    if needle.len() > text.len() {
        return text;
    }
    let other = if fold {
        first.to_ascii_uppercase() ^ first.to_ascii_lowercase() ^ first
    } else {
        first
    };
    let mut out: Option<Vec<u8>> = None;
    let (mut copied, mut at) = (0, 0);
    let last = text.len() - needle.len();
    while at <= last {
        let Some(skip) = text[at..=last]
            .iter()
            .position(|&b| b == first || b == other)
        else {
            break;
        };
        at += skip;
        let candidate = &text[at..at + needle.len()];
        if candidate == needle || (fold && candidate.eq_ignore_ascii_case(needle)) {
            let out = out.get_or_insert_with(|| Vec::with_capacity(text.len()));
            out.extend_from_slice(&text[copied..at]);
            out.extend_from_slice(with);
            *count += 1;
            at += needle.len();
            copied = at;
        } else {
            at += 1;
        }
    }
    match out {
        Some(mut out) => {
            out.extend_from_slice(&text[copied..]);
            out
        }
        None => text,
    }
}

fn replace(vm: &mut Vm, c: &mut Call, fold: bool) -> NativeResult {
    let one_needle = !matches!(c.args[0], Value::Array(_));
    let one_replacement = !matches!(c.args[1], Value::Array(_));
    if one_needle && !one_replacement {
        let msg = format!(
            "{}(): Argument #2 ($replace) must be of type string when argument #1 ($search) is a string",
            c.name
        );
        return Err(c.throw(vm, b"TypeError", msg));
    }
    let needles = texts(vm, c, 0)?;
    let replacements = texts(vm, c, 1)?;
    let mut count = 0;
    let mut run = |vm: &mut Vm, c: &Call, mut text: Vec<u8>| -> Result<Vec<u8>, Fail> {
        for (i, needle) in needles.iter().enumerate() {
            let with = match one_replacement {
                true => replacements.first(),
                false => replacements.get(i),
            };
            let with = with.map_or(&b""[..], Vec::as_slice);
            if (text.len() / needle.len().max(1)).saturating_mul(with.len()) >= 1 << 20 {
                // Know the size of the result before building it.
                let mut found = 0;
                replace_all(text.clone(), needle, b"", fold, &mut found);
                let grown = (found as usize).saturating_mul(with.len());
                vm.reserve_memory(c.frames, text.len().saturating_add(grown))?;
            }
            text = replace_all(text, needle, with, fold, &mut count);
        }
        Ok(text)
    };
    let result = if let Value::Array(id) = c.args[2] {
        let entries = vm.heap.array(id).raw_entries().iter().flatten();
        let entries: Vec<_> = entries.cloned().collect();
        let mut out = PhpArray::new();
        for (key, v) in entries {
            let text = element(vm, c, &v)?;
            out.insert(key, Value::Bytes(run(vm, c, text)?));
        }
        array_value(vm, out)
    } else {
        let Value::Bytes(text) = std::mem::replace(&mut c.args[2], Value::Null) else {
            unreachable!("coerced to string");
        };
        Value::Bytes(run(vm, c, text)?)
    };
    if c.has(3) {
        c.assign(vm, 3, Value::Int(count));
    }
    Ok(result)
}
