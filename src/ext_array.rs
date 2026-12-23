//! Array functions of `ext-standard`.

use std::cmp::Ordering;

use crate::budget::ELEMENT;
use crate::heap::{ArrayId, ArrayKey, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value};
use crate::value::{Number, Value, given_type_name, parse_strict_numeric_string};
use crate::vm::{E_DEPRECATED, Vm};

type Entry = (ArrayKey, Value);

const SORT_NUMERIC: i64 = 1;
const SORT_STRING: i64 = 2;
const SORT_LOCALE_STRING: i64 = 5;
const SORT_NATURAL: i64 = 6;
const SORT_FLAG_CASE: i64 = 8;
/// Largest array PHP can hold on 64-bit systems.
const MAX_SIZE: i64 = 0x4000_0000;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("in_array(mixed $needle, array $haystack, bool $strict = false)", |vm, c| {
        Ok(Value::Bool(search(vm, c)?.is_some()))
    }),
    ("array_search(mixed $needle, array $haystack, bool $strict = false)", |vm, c| {
        Ok(search(vm, c)?.map_or(Value::Bool(false), |k| k.to_value()))
    }),
    ("count(Countable|array $value, int $mode = COUNT_NORMAL)", count),
    ("sizeof(Countable|array $value, int $mode = COUNT_NORMAL)", count),
    ("array_slice(array $array, int $offset, ?int $length = null, bool $preserve_keys = false)", array_slice),
    ("array_pop(array &$array)", array_pop),
    ("array_push(array &$array, mixed ...$values)", array_push),
    ("array_keys(array $array, mixed $filter_value = UNKNOWN, bool $strict = false)", array_keys),
    ("array_values(array $array)", array_values),
    ("array_reverse(array $array, bool $preserve_keys = false)", array_reverse),
    ("array_merge(array ...$arrays)", array_merge),
    ("array_key_exists(mixed $key, array $array)", array_key_exists),
    ("implode(array|string $separator, ?array $array = null)", implode),
    ("join(array|string $separator, ?array $array = null)", implode),
    ("explode(string $separator, string $string, int $limit = PHP_INT_MAX)", explode),
    ("sort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Value, false, true)),
    ("rsort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Value, true, true)),
    ("asort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Value, false, false)),
    ("arsort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Value, true, false)),
    ("ksort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Key, false, false)),
    ("krsort(array &$array, int $flags = SORT_REGULAR)", |vm, c| sort_flags(vm, c, By::Key, true, false)),
    ("natsort(array &$array)", |vm, c| sort_natural(vm, c, SORT_NATURAL)),
    ("natcasesort(array &$array)", |vm, c| sort_natural(vm, c, SORT_NATURAL | SORT_FLAG_CASE)),
    ("usort(array &$array, callable $callback)", |vm, c| sort_user(vm, c, By::Value, true)),
    ("uasort(array &$array, callable $callback)", |vm, c| sort_user(vm, c, By::Value, false)),
    ("uksort(array &$array, callable $callback)", |vm, c| sort_user(vm, c, By::Key, false)),
    ("array_multisort(mixed &$array, mixed &...$rest)", array_multisort),
    ("array_shift(array &$array)", array_shift),
    ("array_unshift(array &$array, mixed ...$values)", array_unshift),
    ("array_splice(array &$array, int $offset, ?int $length = null, mixed $replacement = [])", array_splice),
    ("array_diff(array $array, array ...$arrays)", |vm, c| set_op(vm, c, false, Test::Strings, Test::Ignore)),
    ("array_diff_key(array $array, array ...$arrays)", |vm, c| set_op(vm, c, false, Test::Ignore, Test::Same)),
    ("array_diff_assoc(array $array, array ...$arrays)", |vm, c| set_op(vm, c, false, Test::Strings, Test::Same)),
    ("array_diff_ukey(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, false, Test::Ignore, Test::User)),
    ("array_diff_uassoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, false, Test::Strings, Test::User)),
    ("array_udiff(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, false, Test::User, Test::Ignore)),
    ("array_udiff_assoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, false, Test::User, Test::Same)),
    ("array_udiff_uassoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, false, Test::User, Test::User)),
    ("array_intersect(array $array, array ...$arrays)", |vm, c| set_op(vm, c, true, Test::Strings, Test::Ignore)),
    ("array_intersect_key(array $array, array ...$arrays)", |vm, c| set_op(vm, c, true, Test::Ignore, Test::Same)),
    ("array_intersect_assoc(array $array, array ...$arrays)", |vm, c| set_op(vm, c, true, Test::Strings, Test::Same)),
    ("array_intersect_ukey(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, true, Test::Ignore, Test::User)),
    ("array_intersect_uassoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, true, Test::Strings, Test::User)),
    ("array_uintersect(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, true, Test::User, Test::Ignore)),
    ("array_uintersect_assoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, true, Test::User, Test::Same)),
    ("array_uintersect_uassoc(array $array, mixed ...$rest)", |vm, c| set_op(vm, c, true, Test::User, Test::User)),
    ("array_sum(array $array)", |vm, c| accumulate(vm, c, false)),
    ("array_product(array $array)", |vm, c| accumulate(vm, c, true)),
    ("array_unique(array $array, int $flags = SORT_STRING)", array_unique),
    ("array_fill(int $start_index, int $count, mixed $value)", array_fill),
    ("array_fill_keys(array $keys, mixed $value)", array_fill_keys),
    ("array_flip(array $array)", array_flip),
    ("array_pad(array $array, int $length, mixed $value)", array_pad),
    ("array_chunk(array $array, int $length, bool $preserve_keys = false)", array_chunk),
    ("array_column(array $array, string|int|null $column_key, string|int|null $index_key = null)", array_column),
    ("array_combine(array $keys, array $values)", array_combine),
    ("array_count_values(array $array)", array_count_values),
    ("array_change_key_case(array $array, int $case = CASE_LOWER)", array_change_key_case),
    ("array_reduce(array $array, callable $callback, mixed $initial = null)", array_reduce),
    ("array_walk(array|object &$array, callable $callback, mixed $arg = UNKNOWN)", |vm, c| walk(vm, c, false)),
    ("array_walk_recursive(array|object &$array, callable $callback, mixed $arg = UNKNOWN)", |vm, c| walk(vm, c, true)),
    ("array_map(?callable $callback, array $array, array ...$arrays)", array_map),
    ("array_filter(array $array, ?callable $callback = null, int $mode = 0)", array_filter),
    ("array_merge_recursive(array ...$arrays)", array_merge_recursive),
    ("array_replace(array $array, array ...$replacements)", |vm, c| replace(vm, c, false)),
    ("array_replace_recursive(array $array, array ...$replacements)", |vm, c| replace(vm, c, true)),
    ("array_rand(array $array, int $num = 1)", array_rand),
    ("shuffle(array &$array)", shuffle),
    ("array_key_first(array $array)", |vm, c| edge(vm, c, false, true)),
    ("array_key_last(array $array)", |vm, c| edge(vm, c, true, true)),
    ("array_first(array $array)", |vm, c| edge(vm, c, false, false)),
    ("array_last(array $array)", |vm, c| edge(vm, c, true, false)),
    ("array_find(array $array, callable $callback)", |vm, c| find(vm, c, true, Found::Value)),
    ("array_find_key(array $array, callable $callback)", |vm, c| find(vm, c, true, Found::Key)),
    ("array_any(array $array, callable $callback)", |vm, c| find(vm, c, true, Found::Is)),
    ("array_all(array $array, callable $callback)", |vm, c| find(vm, c, false, Found::Is)),
    ("key_exists(mixed $key, array $array)", key_exists),
    ("current(array|object $array)", |vm, c| cursor_value(vm, c)),
    ("pos(array|object $array)", |vm, c| cursor_value(vm, c)),
    ("key(array|object $array)", cursor_key),
    ("next(array|object &$array)", |vm, c| move_cursor(vm, c, Move::Next)),
    ("prev(array|object &$array)", |vm, c| move_cursor(vm, c, Move::Prev)),
    ("reset(array|object &$array)", |vm, c| move_cursor(vm, c, Move::First)),
    ("end(array|object &$array)", |vm, c| move_cursor(vm, c, Move::Last)),
    ("compact(mixed $var_name, mixed ...$var_names)", compact),
    ("extract(array &$array, int $flags = EXTR_OVERWRITE, string $prefix = \"\")", extract),
    ("range(string|int|float $start, string|int|float $end, int|float $step = 1)", range),
    ("iterator_to_array(Traversable|array $iterator, bool $preserve_keys = true)", iterator_to_array),
    ("iterator_count(Traversable|array $iterator)", iterator_count),
    ("iterator_apply(Traversable $iterator, callable $callback, ?array $args = null)", iterator_apply),
];

// --- Helpers ---

/// The live entries of an array, without counts of their own.
pub(crate) fn entries(vm: &Vm, id: ArrayId) -> Vec<Entry> {
    vm.heap
        .array(id)
        .iter()
        .map(|(k, v)| (k, v.clone()))
        .collect()
}

fn array_arg(c: &Call, i: usize) -> Option<ArrayId> {
    match c.args.get(i) {
        Some(Value::Array(id)) => Some(*id),
        _ => None,
    }
}

/// The entries of argument `i`, which the signature says is an array.
fn arg_entries(vm: &Vm, c: &Call, i: usize) -> Vec<Entry> {
    array_arg(c, i).map_or_else(Vec::new, |id| entries(vm, id))
}

/// An owned copy of an element for another array. References nothing else shares end there.
pub(crate) fn keep(vm: &mut Vm, v: &Value) -> Value {
    match v {
        Value::Ref(id) if vm.heap.ref_refcount(*id) > 1 => {
            vm.heap.retain_ref(*id);
            v.clone()
        }
        _ => vm.heap.clone_deref(v),
    }
}

/// Add an element under its key, or the next free one if the key is a number.
fn add_renumbered(arr: &mut PhpArray, key: ArrayKey, v: Value) {
    match key {
        ArrayKey::Int(_) => {
            arr.push(v);
        }
        key => {
            arr.insert(key, v);
        }
    }
}

fn push_all(vm: &mut Vm, out: &mut PhpArray, items: &[Entry]) {
    for (k, v) in items {
        let v = keep(vm, v);
        add_renumbered(out, k.clone(), v);
    }
}

pub(crate) fn text(vm: &mut Vm, c: &mut Call, v: &Value) -> Result<Vec<u8>, Fail> {
    let v = vm.heap.clone_deref(v);
    Ok(vm.stringify(c.frames, v, c.host)?)
}

fn call(vm: &mut Vm, c: &mut Call, f: &Value, args: &[&Value]) -> NativeResult {
    let args = args.iter().map(|v| vm.heap.clone_deref(v)).collect();
    c.invoke(vm, f, args)
}

/// `call` for its truth value.
fn holds(vm: &mut Vm, c: &mut Call, f: &Value, args: &[&Value]) -> Result<bool, Fail> {
    let v = call(vm, c, f, args)?;
    let yes = v.to_bool(&vm.heap);
    vm.heap.release_value(&v);
    Ok(yes)
}

// --- Sorting ---

/// Stable merge sort whose comparisons may fail; `after(a, b)` tells whether `a` belongs after `b`.
/// Comparators that contradict themselves give some order. After an error, `items` is meaningless.
pub(crate) fn merge_sort<E>(
    items: &mut [usize],
    after: &mut dyn FnMut(usize, usize) -> Result<bool, E>,
) -> Result<(), E> {
    let middle = items.len() / 2;
    if middle == 0 {
        return Ok(());
    }
    merge_sort(&mut items[..middle], after)?;
    merge_sort(&mut items[middle..], after)?;
    if !after(items[middle - 1], items[middle])? {
        return Ok(());
    }
    let left = items[..middle].to_vec();
    let (mut i, mut right, mut at) = (0, middle, 0);
    while i < left.len() && right < items.len() {
        if after(left[i], items[right])? {
            items[at] = items[right];
            right += 1;
        } else {
            items[at] = left[i];
            i += 1;
        }
        at += 1;
    }
    items[at..at + left.len() - i].copy_from_slice(&left[i..]);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum By {
    Value,
    Key,
}

fn sign(o: Ordering) -> i64 {
    o as i64
}

fn numeric(v: &Value, vm: &Vm) -> Number {
    match vm.heap.deref_value(v) {
        Value::Int(n) => Number::Int(*n),
        Value::Float(f) => Number::Float(*f),
        Value::Bytes(_) => Number::Float(v.to_float(&vm.heap)),
        v => Number::Int(v.to_int(&vm.heap)),
    }
}

/// `strnatcmp()`, after the algorithm of `strnatcmp.c` by Martin Pool (see `THIRD_PARTY_NOTICES.md`).
pub(crate) fn natural_cmp(a: &[u8], b: &[u8], fold: bool) -> Ordering {
    if a.is_empty() || b.is_empty() {
        return a.len().cmp(&b.len());
    }
    let digit = |s: &[u8], i: usize| s.get(i).is_some_and(u8::is_ascii_digit);
    let space = |b: u8| b.is_ascii_whitespace() || b == 0x0b;
    let skip_zeros = |s: &[u8]| {
        let mut i = 0;
        while s[i] == b'0' && digit(s, i + 1) {
            i += 1;
        }
        i
    };
    let (mut i, mut j) = (skip_zeros(a), skip_zeros(b));
    loop {
        while i < a.len() && space(a[i]) {
            i += 1;
        }
        while j < b.len() && space(b[j]) {
            j += 1;
        }
        if digit(a, i) && digit(b, j) {
            let fractional = a[i] == b'0' || b[j] == b'0';
            let mut bias = Ordering::Equal;
            loop {
                match (digit(a, i), digit(b, j)) {
                    (false, false) => break,
                    (false, true) => return Ordering::Less,
                    (true, false) => return Ordering::Greater,
                    (true, true) => {
                        bias = bias.then(a[i].cmp(&b[j]));
                        if fractional && bias.is_ne() {
                            return bias;
                        }
                    }
                }
                i += 1;
                j += 1;
            }
            if bias.is_ne() {
                return bias;
            }
        }
        let at = |s: &[u8], i: usize| {
            let b = s.get(i).copied().unwrap_or(0);
            if fold { b.to_ascii_uppercase() } else { b }
        };
        match (i >= a.len(), j >= b.len()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        let order = at(a, i).cmp(&at(b, j));
        if order.is_ne() {
            return order;
        }
        i += 1;
        j += 1;
        match (i >= a.len(), j >= b.len()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
    }
}

fn compare_text(a: &[u8], b: &[u8], flags: i64) -> i64 {
    let fold = flags & SORT_FLAG_CASE != 0;
    if flags & !SORT_FLAG_CASE == SORT_NATURAL {
        return sign(natural_cmp(a, b, fold));
    }
    if fold {
        return sign(a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    }
    sign(a.cmp(b))
}

/// How two elements compare under sort flags; positive if the first goes last.
fn compare(vm: &mut Vm, c: &mut Call, a: &Value, b: &Value, flags: i64) -> Result<i64, Fail> {
    match flags & !SORT_FLAG_CASE {
        SORT_NUMERIC => Ok(match (numeric(a, vm), numeric(b, vm)) {
            (Number::Int(x), Number::Int(y)) => sign(x.cmp(&y)),
            (x, y) => x.as_f64().partial_cmp(&y.as_f64()).map_or(1, sign),
        }),
        SORT_STRING | SORT_LOCALE_STRING | SORT_NATURAL => {
            if let (Value::Bytes(a), Value::Bytes(b)) = (a, b) {
                vm.spend(c.frames, a.len().min(b.len()))?;
                return Ok(compare_text(a, b, flags));
            }
            let (a, b) = (text(vm, c, a)?, text(vm, c, b)?);
            vm.spend(c.frames, a.len() + b.len())?;
            Ok(compare_text(&a, &b, flags))
        }
        _ => {
            let order = a.php_cmp(b, &vm.heap).map_or(1, sign);
            vm.finish_compare(c.frames)?;
            Ok(order)
        }
    }
}

fn compare_keys(
    vm: &mut Vm,
    c: &mut Call,
    a: &ArrayKey,
    b: &ArrayKey,
    flags: i64,
) -> Result<i64, Fail> {
    match (a, b) {
        (ArrayKey::Int(a), ArrayKey::Int(b)) if flags & !SORT_FLAG_CASE < SORT_STRING => {
            Ok(sign(a.cmp(b)))
        }
        _ => compare(vm, c, &a.to_value(), &b.to_value(), flags),
    }
}

/// Call a user comparison function.
fn compare_user(
    vm: &mut Vm,
    c: &mut Call,
    f: &Value,
    a: &Value,
    b: &Value,
    warned: &mut bool,
) -> Result<i64, Fail> {
    // The dispatch loop, which checks the limits, does not run for a built-in function.
    vm.spend(c.frames, ELEMENT)?;
    let v = call(vm, c, f, &[a, b])?;
    if let Value::Bool(greater) = v {
        if !std::mem::replace(warned, true) {
            let msg = format!(
                "{}(): Returning bool from comparison function is deprecated, return an integer less than, equal to, or greater than zero",
                c.name
            );
            c.raise(vm, E_DEPRECATED, msg);
        }
        if !greater {
            let v = call(vm, c, f, &[b, a])?;
            let order = v.to_int(&vm.heap).signum();
            vm.heap.release_value(&v);
            return Ok(-order);
        }
    }
    let order = v.to_int(&vm.heap).signum();
    vm.heap.release_value(&v);
    Ok(order)
}

type Compare<'a> = dyn FnMut(&mut Vm, &mut Call, &Entry, &Entry) -> Result<i64, Fail> + 'a;

/// Positions of `items` in sorted order. Equal elements keep their order.
fn sorted_order(
    vm: &mut Vm,
    c: &mut Call,
    items: &[Entry],
    cmp: &mut Compare,
) -> Result<Vec<usize>, Fail> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    merge_sort(&mut order, &mut |a, b| {
        Ok::<_, Fail>(match cmp(vm, c, &items[a], &items[b])? {
            0 => a > b,
            n => n > 0,
        })
    })?;
    Ok(order)
}

/// Sort the array in the first argument.
fn sort_with(vm: &mut Vm, c: &mut Call, renumber: bool, cmp: &mut Compare) -> NativeResult {
    let items = arg_entries(vm, c, 0);
    let order = sorted_order(vm, c, &items, cmp)?;
    let mut out = PhpArray::new();
    for i in order {
        let (k, v) = &items[i];
        let v = keep(vm, v);
        if renumber {
            out.push(v);
        } else {
            out.insert(k.clone(), v);
        }
    }
    let out = array_value(vm, out);
    c.assign(vm, 0, out);
    Ok(Value::Bool(true))
}

fn sort_flags(vm: &mut Vm, c: &mut Call, by: By, reverse: bool, renumber: bool) -> NativeResult {
    let flags = c.int(1, 0);
    sort_with(vm, c, renumber, &mut |vm, c, a, b| {
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        match by {
            By::Value => compare(vm, c, &a.1, &b.1, flags),
            By::Key => compare_keys(vm, c, &a.0, &b.0, flags),
        }
    })
}

fn sort_natural(vm: &mut Vm, c: &mut Call, flags: i64) -> NativeResult {
    sort_with(vm, c, false, &mut |vm, c, a, b| {
        compare(vm, c, &a.1, &b.1, flags)
    })
}

fn sort_user(vm: &mut Vm, c: &mut Call, by: By, renumber: bool) -> NativeResult {
    let f = c.args[1].clone();
    let mut warned = false;
    sort_with(vm, c, renumber, &mut |vm, c, a, b| match by {
        By::Value => compare_user(vm, c, &f, &a.1, &b.1, &mut warned),
        By::Key => compare_user(vm, c, &f, &a.0.to_value(), &b.0.to_value(), &mut warned),
    })
}

fn array_multisort(vm: &mut Vm, c: &mut Call) -> NativeResult {
    struct Column {
        arg: usize,
        items: Vec<Entry>,
        descending: Option<bool>,
        flags: Option<i64>,
    }
    let mut columns: Vec<Column> = Vec::new();
    for i in 0..c.args.len() {
        let place = |c: &Call| match i {
            0 => format!("{}(): Argument #1 ($array)", c.name),
            _ => format!("{}(): Argument #{}", c.name, i + 1),
        };
        match c.args[i] {
            Value::Array(id) => columns.push(Column {
                arg: i,
                items: entries(vm, id),
                descending: None,
                flags: None,
            }),
            Value::Int(n) => {
                let again = "must be an array or a sort flag that has not already been specified";
                let what = match (n & !SORT_FLAG_CASE, columns.last_mut()) {
                    (4 | 3, Some(col)) if col.descending.is_none() => {
                        col.descending = Some(n & !SORT_FLAG_CASE == 3);
                        continue;
                    }
                    (0..=2 | 5 | 6, Some(col)) if col.flags.is_none() => {
                        col.flags = Some(n);
                        continue;
                    }
                    (0..=6, Some(_)) => again,
                    (0..=6, None) => "must be an array or a sort flag",
                    _ => {
                        let msg = format!("{} must be a valid sort flag", place(c));
                        return Err(c.throw(vm, b"ValueError", msg));
                    }
                };
                let msg = format!("{} {what}", place(c));
                return Err(c.throw(vm, b"TypeError", msg));
            }
            _ => {
                let msg = format!("{} must be an array or a sort flag", place(c));
                return Err(c.throw(vm, b"TypeError", msg));
            }
        }
    }
    let n = columns.first().map_or(0, |col| col.items.len());
    if columns.iter().any(|col| col.items.len() != n) {
        return Err(c.throw(vm, b"ValueError", "Array sizes are inconsistent"));
    }
    let mut order: Vec<usize> = (0..n).collect();
    merge_sort(&mut order, &mut |a, b| {
        for col in &columns {
            let r = compare(
                vm,
                c,
                &col.items[a].1,
                &col.items[b].1,
                col.flags.unwrap_or(0),
            )?;
            if r != 0 {
                return Ok::<_, Fail>((r > 0) != col.descending.unwrap_or(false));
            }
        }
        Ok(a > b)
    })?;
    for col in columns {
        let mut out = PhpArray::new();
        for &i in &order {
            let v = keep(vm, &col.items[i].1);
            add_renumbered(&mut out, col.items[i].0.clone(), v);
        }
        let out = array_value(vm, out);
        c.assign(vm, col.arg, out);
    }
    Ok(Value::Bool(true))
}

// --- Taking apart and putting together ---

/// Keep active `foreach ($a as &$v)` iterators aligned when `array_shift`, `array_unshift`, or
/// `array_splice` compacts and shifts `id` in place (matching PHP 8.5).
fn adjust_foreach_refs(
    vm: &Vm,
    frames: &mut [crate::vm::CallFrame],
    id: ArrayId,
    start: usize,
    removed: usize,
    inserted: usize,
) {
    let end = start + removed;
    for frame in frames.iter_mut() {
        let Some(cold) = frame.cold.as_deref_mut() else {
            continue;
        };
        for target in &mut cold.foreach_stack {
            if let crate::heap::ForeachTarget::RefArray { ref_id, pos } = target
                && matches!(vm.heap.ref_val(*ref_id), Value::Array(aid) if *aid == id)
            {
                let live_pos = vm.heap.array(id).live_count_before(*pos);
                *pos = if live_pos < start || (live_pos == start && removed > 0) {
                    live_pos
                } else if live_pos >= end {
                    live_pos - removed + inserted
                } else {
                    start + inserted
                };
            }
        }
    }
}

fn array_shift(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if array_arg(c, 0).is_none_or(|id| vm.heap.array(id).is_empty()) {
        return Ok(Value::Null);
    }
    let id = c.own_array(vm, 0)?;
    adjust_foreach_refs(vm, c.frames, id, 0, 1, 0);
    let Some(raw) = vm.heap.array_mut(id).shift() else {
        return Ok(Value::Null);
    };
    let v = match raw {
        Value::Ref(_) => {
            let v = vm.heap.clone_deref(&raw);
            vm.heap.release_value(&raw);
            v
        }
        other => other,
    };
    Ok(v)
}

fn array_unshift(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let add = c.args.len().saturating_sub(1);
    if add > 0 {
        vm.reserve_memory(c.frames, add.saturating_mul(ELEMENT))?;
    }
    let id = c.own_array(vm, 0)?;
    let mut prefix = Vec::with_capacity(add);
    for arg in &mut c.args[1..] {
        prefix.push(std::mem::replace(arg, Value::Null));
    }
    adjust_foreach_refs(vm, c.frames, id, 0, 0, add);
    vm.heap.array_mut(id).unshift(prefix);
    Ok(Value::Int(vm.heap.array(id).len() as i64))
}

/// Bounds of the part of `len` elements that an offset and a length select.
pub(crate) fn part(len: usize, offset: i64, length: Option<i64>) -> (usize, usize) {
    let len = len as i64;
    let start = if offset < 0 {
        len.saturating_add(offset).max(0)
    } else {
        offset.min(len)
    };
    let end = match length {
        None => len,
        Some(n) if n < 0 => len.saturating_add(n).max(start),
        Some(n) => start.saturating_add(n).min(len),
    };
    (start as usize, end as usize)
}

fn array_splice(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let len = array_arg(c, 0).map_or(0, |id| vm.heap.array(id).len());
    let length = c.given(2).then(|| c.int(2, 0));
    let (start, end) = part(len, c.int(1, 0), length);
    let removed_bytes = (end - start).saturating_mul(ELEMENT);
    let rep_bytes = match c.args.get(3) {
        Some(Value::Array(rid)) => vm.array_copy_bytes(*rid),
        _ => 0,
    };
    let need = removed_bytes.saturating_add(rep_bytes);
    if need > 0 {
        vm.reserve_memory(c.frames, need)?;
    }
    let id = c.own_array(vm, 0)?;
    let mut replacement = Vec::new();
    if c.has(3) {
        match c.args[3] {
            Value::Array(rid) => {
                let items = entries(vm, rid);
                replacement.reserve(items.len());
                for (_, v) in items {
                    replacement.push(keep(vm, &v));
                }
            }
            Value::Null => {}
            _ => {
                let raw = std::mem::replace(&mut c.args[3], Value::Null);
                let v = match raw {
                    Value::Ref(_) => {
                        let v = vm.heap.clone_deref(&raw);
                        vm.heap.release_value(&raw);
                        v
                    }
                    other => other,
                };
                replacement.push(v);
            }
        }
    }
    adjust_foreach_refs(vm, c.frames, id, start, end - start, replacement.len());
    let drained = vm
        .heap
        .array_mut(id)
        .splice_in_place(start, end, replacement);
    let mut removed = PhpArray::new();
    for (k, v) in drained {
        let v = match v {
            Value::Ref(rid) if vm.heap.ref_refcount(rid) == 1 => {
                let inner = vm.heap.take_ref_val(rid);
                vm.heap.release_ref(rid);
                inner
            }
            other => other,
        };
        add_renumbered(&mut removed, k, v);
    }
    Ok(array_value(vm, removed))
}

/// How a set function compares one half of an entry.
#[derive(Clone, Copy, PartialEq)]
enum Test {
    Ignore,
    Same,
    Strings,
    User,
}

/// The `array_diff*()` and `array_intersect*()` families.
fn set_op(vm: &mut Vm, c: &mut Call, common: bool, values: Test, keys: Test) -> NativeResult {
    let callbacks = usize::from(values == Test::User) + usize::from(keys == Test::User);
    let arrays = c.args.len().saturating_sub(callbacks);
    if arrays < 1 {
        let msg = format!(
            "At least {} arguments are required, {} passed",
            callbacks + 1,
            c.args.len()
        );
        return Err(c.throw(vm, b"ArgumentCountError", msg));
    }
    let callback = |vm: &mut Vm, c: &mut Call, i: usize| {
        let f = c.args[i].clone();
        if vm.is_callable_from(c.frames, &f, c.host)? {
            return Ok(Some(f));
        }
        let msg = format!(
            "{}(): Argument #{} must be a valid callback, {}",
            c.name,
            i + 1,
            vm.describe_bad_callback(c.frames, &c.args[i])
        );
        Err(c.throw(vm, b"TypeError", msg))
    };
    let mut next = arrays;
    let mut f_value = None;
    if values == Test::User {
        f_value = callback(vm, c, next)?;
        next += 1;
    }
    let mut f_key = None;
    if keys == Test::User {
        f_key = callback(vm, c, next)?;
    }
    for i in 0..arrays {
        if array_arg(c, i).is_none() {
            let given = given_type_name(&c.args[i], &vm.heap);
            let label = if i == 0 { " ($array)" } else { "" };
            let msg = format!(
                "{}(): Argument #{}{label} must be of type array, {given} given",
                c.name,
                i + 1
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
    }
    let items = arg_entries(vm, c, 0);
    let mut texts: Vec<Vec<u8>> = Vec::new();
    if values == Test::Strings {
        for (_, v) in &items {
            texts.push(text(vm, c, v)?);
        }
    }
    // Whether an entry is in every other array (or, for a difference, in any of them).
    let mut matched = vec![common; items.len()];
    let mut warned = true;
    for i in 1..arrays {
        let other = array_arg(c, i).expect("checked above");
        let theirs = entries(vm, other);
        let mut their_texts = Vec::new();
        if values == Test::Strings {
            for (_, v) in &theirs {
                their_texts.push(text(vm, c, v)?);
            }
        }
        let by_text: std::collections::HashSet<&[u8]> = match (values, keys) {
            (Test::Strings, Test::Ignore) => their_texts.iter().map(Vec::as_slice).collect(),
            _ => Default::default(),
        };
        let places: std::collections::HashMap<&ArrayKey, usize> = match (values, keys) {
            (Test::Strings, Test::Same) => {
                theirs.iter().enumerate().map(|(n, e)| (&e.0, n)).collect()
            }
            _ => Default::default(),
        };
        for (n, (k, v)) in items.iter().enumerate() {
            if matched[n] != common {
                continue;
            }
            let found = match (values, keys) {
                (Test::Strings, Test::Ignore) => by_text.contains(texts[n].as_slice()),
                (Test::Ignore, Test::Same) => vm.heap.array(other).get(k).is_some(),
                (Test::Strings, Test::Same) => {
                    places.get(k).is_some_and(|&m| their_texts[m] == texts[n])
                }
                (_, Test::Same) => match vm.heap.array(other).get(k).cloned() {
                    Some(w) => {
                        let f = f_value.as_ref().expect("value callback");
                        compare_user(vm, c, f, v, &w, &mut warned)? == 0
                    }
                    None => false,
                },
                _ => {
                    let mut found = false;
                    for (m, (k2, w)) in theirs.iter().enumerate() {
                        // Every pair may be compared, and by a built-in function at that.
                        vm.spend(c.frames, ELEMENT)?;
                        let value_matches = match values {
                            Test::Ignore => true,
                            Test::User => {
                                let f = f_value.as_ref().expect("value callback");
                                compare_user(vm, c, f, v, w, &mut warned)? == 0
                            }
                            _ => their_texts[m] == texts[n],
                        };
                        if !value_matches {
                            continue;
                        }
                        if let Some(f) = &f_key {
                            let (a, b) = (k.to_value(), k2.to_value());
                            if compare_user(vm, c, f, &a, &b, &mut warned)? != 0 {
                                continue;
                            }
                        }
                        found = true;
                        break;
                    }
                    found
                }
            };
            matched[n] = found;
        }
    }
    let mut out = PhpArray::new();
    for ((k, v), matched) in items.iter().zip(matched) {
        if matched == common {
            out.insert(k.clone(), keep(vm, v));
        }
    }
    Ok(array_value(vm, out))
}

fn accumulate(vm: &mut Vm, c: &mut Call, product: bool) -> NativeResult {
    let mut total = Value::Int(i64::from(product));
    for (_, v) in arg_entries(vm, c, 0) {
        let v = vm.heap.deref_value(&v).clone();
        let numeric = match &v {
            Value::Bytes(b) => parse_strict_numeric_string(b).is_some(),
            v => !v.is_heap_handle(),
        };
        if !numeric {
            let op = if product {
                "Multiplication"
            } else {
                "Addition"
            };
            let kind = match &v {
                Value::Bytes(b) if b.first().is_some_and(|b| b.is_ascii_digit()) => {
                    c.raise(
                        vm,
                        crate::vm::E_WARNING,
                        "A non-numeric value encountered".into(),
                    );
                    None
                }
                v => Some(given_type_name(v, &vm.heap)),
            };
            if let Some(kind) = kind {
                c.warn(vm, format!("{op} is not supported on type {kind}"));
            }
            if !matches!(v, Value::Bytes(_)) {
                continue;
            }
        }
        total = if product {
            total.php_mul(&v, &vm.heap)
        } else {
            total.php_add(&v, &vm.heap)
        };
    }
    Ok(total)
}

fn array_unique(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let items = arg_entries(vm, c, 0);
    let flags = c.int(1, SORT_STRING);
    let mut out = PhpArray::new();
    if flags == SORT_STRING {
        let mut seen = std::collections::HashSet::new();
        for (k, v) in &items {
            let text = text(vm, c, v)?;
            vm.spend(c.frames, text.len() + ELEMENT)?;
            if seen.insert(text) {
                out.insert(k.clone(), keep(vm, v));
            }
        }
        return Ok(array_value(vm, out));
    }
    let order = sorted_order(vm, c, &items, &mut |vm, c, a, b| {
        compare(vm, c, &a.1, &b.1, flags)
    })?;
    let mut dropped = vec![false; items.len()];
    let mut kept = order.first().copied().unwrap_or(0);
    for &i in order.iter().skip(1) {
        if compare(vm, c, &items[kept].1, &items[i].1, flags)? == 0 {
            dropped[i] = true;
        } else {
            kept = i;
        }
    }
    for ((k, v), _) in items.iter().zip(dropped).filter(|(_, dropped)| !dropped) {
        out.insert(k.clone(), keep(vm, v));
    }
    Ok(array_value(vm, out))
}

/// Refuse sizes PHP cannot represent, and those that exceed the memory limit.
fn check_size(vm: &mut Vm, c: &Call, n: usize) -> Result<(), Fail> {
    vm.reserve_memory(c.frames, n.saturating_mul(size_of::<Option<Entry>>()))?;
    Ok(())
}

/// `check_size` for `n` elements that each hold a copy of `v`.
fn check_copies(vm: &mut Vm, c: &Call, n: usize, v: &Value) -> Result<(), Fail> {
    if let Value::Bytes(b) = v {
        vm.reserve_memory(c.frames, n.saturating_mul(b.len()))?;
    }
    check_size(vm, c, n)
}

fn array_fill(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (start, count) = (c.int(0, 0), c.int(1, 0));
    if count < 0 {
        return Err(c.value_error(vm, 1, "count", "must be greater than or equal to 0"));
    }
    if count >= MAX_SIZE {
        return Err(c.value_error(vm, 1, "count", "is too large"));
    }
    check_copies(vm, c, count as usize, &c.args[2])?;
    if start.checked_add(count.max(1) - 1).is_none() {
        let msg = "Cannot add element to the array as the next element is already occupied";
        return Err(c.throw(vm, b"Error", msg));
    }
    let mut out = PhpArray::new();
    for i in 0..count {
        vm.heap.retain_value(&c.args[2]);
        out.insert(ArrayKey::Int(start + i), c.args[2].clone());
    }
    Ok(array_value(vm, out))
}

fn array_fill_keys(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    let keys = arg_entries(vm, c, 0);
    check_copies(vm, c, keys.len(), &c.args[1])?;
    for (_, k) in keys {
        let key = match vm.heap.deref_value(&k) {
            Value::Int(n) => ArrayKey::Int(*n),
            _ => ArrayKey::from_value(&Value::bytes(text(vm, c, &k)?)),
        };
        vm.heap.retain_value(&c.args[1]);
        if let Some(old) = out.insert(key, c.args[1].clone()) {
            vm.heap.release_value(&old);
        }
    }
    Ok(array_value(vm, out))
}

fn array_flip(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for (k, v) in arg_entries(vm, c, 0) {
        match vm.heap.deref_value(&v) {
            v @ (Value::Int(_) | Value::Bytes(_)) => {
                out.insert(ArrayKey::from_value(v), k.to_value());
            }
            _ => c.warn(vm, "Can only flip string and integer values, entry skipped"),
        }
    }
    Ok(array_value(vm, out))
}

fn array_pad(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let items = arg_entries(vm, c, 0);
    let size = c.int(1, 0);
    if size.unsigned_abs() > MAX_SIZE as u64 {
        return Err(c.value_error(
            vm,
            1,
            "length",
            "must not exceed the maximum allowed array size",
        ));
    }
    let missing = (size.unsigned_abs() as usize).saturating_sub(items.len());
    if missing == 0 {
        vm.heap.retain_value(&c.args[0]);
        return Ok(c.args[0].clone());
    }
    check_copies(vm, c, missing, &c.args[2])?;
    let mut out = PhpArray::new();
    let pad = |vm: &mut Vm, c: &Call, out: &mut PhpArray| {
        for _ in 0..missing {
            vm.heap.retain_value(&c.args[2]);
            out.push(c.args[2].clone());
        }
    };
    if size < 0 {
        pad(vm, c, &mut out);
    }
    push_all(vm, &mut out, &items);
    if size > 0 {
        pad(vm, c, &mut out);
    }
    Ok(array_value(vm, out))
}

fn array_chunk(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let size = c.int(1, 0);
    if size < 1 {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    }
    let preserve = c.boolean(2, false);
    let mut out = PhpArray::new();
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    for chunk in arg_entries(vm, c, 0).chunks(size) {
        let mut part = PhpArray::new();
        for (k, v) in chunk {
            let v = keep(vm, v);
            if preserve {
                part.insert(k.clone(), v);
            } else {
                part.push(v);
            }
        }
        let part = array_value(vm, part);
        out.push(part);
    }
    Ok(array_value(vm, out))
}

fn array_column(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (column, index) = (c.args[1].clone(), c.args.get(2).cloned());
    let mut out = PhpArray::new();
    let read =
        |vm: &mut Vm, c: &mut Call, row: &Value, key: &Value| -> Result<Option<Value>, Fail> {
            match vm.heap.deref_value(row).clone() {
                Value::Array(id) => {
                    let found = vm.heap.array(id).get(&ArrayKey::from_value(key)).cloned();
                    Ok(found.map(|v| vm.heap.clone_deref(&v)))
                }
                obj @ Value::Object(_) => {
                    let name = key.to_echo_bytes(&vm.heap);
                    if !vm.isset_property(c.frames, c.host, &obj, &name, false)? {
                        return Ok(None);
                    }
                    Ok(Some(
                        vm.read_property(c.frames, c.host, &obj, &name, false)?,
                    ))
                }
                _ => Ok(None),
            }
        };
    for (_, row) in arg_entries(vm, c, 0) {
        let value = match &column {
            Value::Null => Some(vm.heap.clone_deref(&row)),
            key => read(vm, c, &row, key)?,
        };
        let Some(value) = value else { continue };
        let key = match &index {
            None | Some(Value::Null | Value::Undefined) => None,
            Some(key) => read(vm, c, &row, key)?,
        };
        let old = match key {
            Some(key) => {
                let old = out.insert(ArrayKey::from_value(&key), value);
                vm.heap.release_value(&key);
                old
            }
            None => {
                out.push(value);
                None
            }
        };
        if let Some(old) = old {
            vm.heap.release_value(&old);
        }
    }
    Ok(array_value(vm, out))
}

fn array_combine(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (keys, values) = (arg_entries(vm, c, 0), arg_entries(vm, c, 1));
    if keys.len() != values.len() {
        let msg = "array_combine(): Argument #1 ($keys) and argument #2 ($values) must have the same number of elements";
        return Err(c.throw(vm, b"ValueError", msg));
    }
    let mut out = PhpArray::new();
    for ((_, k), (_, v)) in keys.iter().zip(&values) {
        let key = match vm.heap.deref_value(k) {
            Value::Int(n) => ArrayKey::Int(*n),
            _ => ArrayKey::from_value(&Value::bytes(text(vm, c, k)?)),
        };
        let v = keep(vm, v);
        if let Some(old) = out.insert(key, v) {
            vm.heap.release_value(&old);
        }
    }
    Ok(array_value(vm, out))
}

fn array_count_values(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for (_, v) in arg_entries(vm, c, 0) {
        match vm.heap.deref_value(&v) {
            v @ (Value::Int(_) | Value::Bytes(_)) => {
                let key = ArrayKey::from_value(v);
                match out.get_mut(&key) {
                    Some(Value::Int(n)) => *n += 1,
                    _ => {
                        out.insert(key, Value::Int(1));
                    }
                }
            }
            _ => c.warn(
                vm,
                "Can only count string and integer values, entry skipped",
            ),
        }
    }
    Ok(array_value(vm, out))
}

fn array_change_key_case(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let upper = c.int(1, 0) == 1;
    let mut out = PhpArray::new();
    for (k, v) in arg_entries(vm, c, 0) {
        let key = match k {
            ArrayKey::Bytes(mut b) => {
                if upper {
                    b.make_mut().make_ascii_uppercase();
                } else {
                    b.make_mut().make_ascii_lowercase();
                }
                ArrayKey::Bytes(b)
            }
            k => k,
        };
        let v = keep(vm, &v);
        if let Some(old) = out.insert(key, v) {
            vm.heap.release_value(&old);
        }
    }
    Ok(array_value(vm, out))
}

fn merge_recursive(
    vm: &mut Vm,
    c: &Call,
    into: ArrayId,
    from: &[Entry],
    depth: usize,
) -> Result<(), Fail> {
    if depth > 256 {
        return Err(c.throw(vm, b"ValueError", "Recursion detected"));
    }
    for (k, v) in from {
        let existing = match k {
            ArrayKey::Bytes(_) => vm.heap.array(into).get(k).cloned(),
            ArrayKey::Int(_) => None,
        };
        let Some(old) = existing else {
            let v = keep(vm, v);
            add_renumbered(vm.heap.array_mut(into), k.clone(), v);
            continue;
        };
        // Both sides become arrays, and theirs is appended to ours.
        let target = match vm.heap.clone_deref(&old) {
            Value::Array(id) => {
                vm.heap.array_mut(into).insert(k.clone(), Value::Null);
                vm.heap.release_value(&old);
                vm.heap.separate_array(id)
            }
            single => {
                let mut one = PhpArray::new();
                if !matches!(single, Value::Null) {
                    one.push(single);
                }
                vm.heap.array_mut(into).insert(k.clone(), Value::Null);
                vm.heap.release_value(&old);
                vm.heap.alloc_array(one)
            }
        };
        vm.heap
            .array_mut(into)
            .insert(k.clone(), Value::Array(target));
        match vm.heap.deref_value(v).clone() {
            Value::Array(id) => {
                let theirs = entries(vm, id);
                merge_recursive(vm, c, target, &theirs, depth + 1)?;
            }
            _ => {
                let v = keep(vm, v);
                vm.heap.array_mut(target).push(v);
            }
        }
    }
    Ok(())
}

fn array_merge_recursive(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let out = vm.heap.alloc_array(PhpArray::new());
    for i in 0..c.args.len() {
        let items = arg_entries(vm, c, i);
        if let Err(e) = merge_recursive(vm, c, out, &items, 0) {
            vm.heap.release_array(out);
            return Err(e);
        }
    }
    Ok(Value::Array(out))
}

fn replace_into(
    vm: &mut Vm,
    c: &Call,
    into: ArrayId,
    from: &[Entry],
    deep: bool,
    depth: usize,
) -> Result<(), Fail> {
    if depth > 256 {
        return Err(c.throw(vm, b"ValueError", "Recursion detected"));
    }
    for (k, v) in from {
        let old = vm.heap.array(into).get(k).cloned();
        let both = |vm: &Vm| match (vm.heap.deref_value(old.as_ref()?), vm.heap.deref_value(v)) {
            (Value::Array(ours), Value::Array(theirs)) => Some((*ours, *theirs)),
            _ => None,
        };
        if deep && let Some((ours, theirs)) = both(vm) {
            vm.heap.retain_array(ours);
            let target = vm.heap.array_mut(into).insert(k.clone(), Value::Null);
            vm.heap.release_value(&target.unwrap_or(Value::Null));
            let ours = vm.heap.separate_array(ours);
            vm.heap
                .array_mut(into)
                .insert(k.clone(), Value::Array(ours));
            let theirs = entries(vm, theirs);
            replace_into(vm, c, ours, &theirs, true, depth + 1)?;
            continue;
        }
        let v = keep(vm, v);
        if let Some(old) = vm.heap.array_mut(into).insert(k.clone(), v) {
            vm.heap.release_value(&old);
        }
    }
    Ok(())
}

fn replace(vm: &mut Vm, c: &mut Call, deep: bool) -> NativeResult {
    let first = array_arg(c, 0).expect("declared as array");
    vm.heap.retain_array(first);
    let out = vm.heap.separate_array(first);
    for i in 1..c.args.len() {
        let items = arg_entries(vm, c, i);
        if let Err(e) = replace_into(vm, c, out, &items, deep, 0) {
            vm.heap.release_array(out);
            return Err(e);
        }
    }
    Ok(Value::Array(out))
}

// --- Callbacks ---

fn array_reduce(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let f = c.args[1].clone();
    let mut carry = match c.args.get(2) {
        Some(v) if c.has(2) => {
            let v = v.clone();
            vm.heap.clone_deref(&v)
        }
        _ => Value::Null,
    };
    for (_, v) in arg_entries(vm, c, 0) {
        let v = vm.heap.clone_deref(&v);
        carry = c.invoke(vm, &f, vec![carry, v])?;
    }
    Ok(carry)
}

fn array_map(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let f = c.args[0].clone();
    let plain = matches!(f, Value::Null);
    if c.args.len() == 2 {
        if plain {
            vm.heap.retain_value(&c.args[1]);
            return Ok(c.args[1].clone());
        }
        let out = vm.heap.alloc_array(PhpArray::new());
        vm.native_roots.push(Value::Array(out));
        let mut failed = None;
        for (k, v) in arg_entries(vm, c, 1) {
            match call(vm, c, &f, &[&v]) {
                Ok(v) => {
                    vm.heap.array_mut(out).insert(k, v);
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        vm.native_roots.pop();
        return match failed {
            Some(e) => {
                vm.heap.release_array(out);
                Err(e)
            }
            None => Ok(Value::Array(out)),
        };
    }
    let columns: Vec<Vec<Entry>> = (1..c.args.len()).map(|i| arg_entries(vm, c, i)).collect();
    let longest = columns.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = PhpArray::new();
    for n in 0..longest {
        let row: Vec<Value> = columns
            .iter()
            .map(|col| {
                col.get(n)
                    .map_or(Value::Null, |(_, v)| vm.heap.clone_deref(v))
            })
            .collect();
        let v = if plain {
            let mut arr = PhpArray::new();
            for v in row {
                arr.push(v);
            }
            array_value(vm, arr)
        } else {
            match c.invoke(vm, &f, row) {
                Ok(v) => v,
                Err(e) => {
                    let done = array_value(vm, out);
                    vm.heap.release_value(&done);
                    return Err(e);
                }
            }
        };
        out.push(v);
    }
    Ok(array_value(vm, out))
}

fn array_filter(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mode = c.int(2, 0);
    let f = c.given(1).then(|| c.args[1].clone());
    let mut kept = Vec::new();
    for (k, v) in arg_entries(vm, c, 0) {
        let yes = match &f {
            None => v.to_bool(&vm.heap),
            Some(f) => {
                let key = k.to_value();
                match mode {
                    1 => holds(vm, c, f, &[&v, &key])?,
                    2 => holds(vm, c, f, &[&key])?,
                    _ => holds(vm, c, f, &[&v])?,
                }
            }
        };
        if yes {
            kept.push((k, v));
        }
    }
    let mut out = PhpArray::new();
    for (k, v) in kept {
        out.insert(k, keep(vm, &v));
    }
    Ok(array_value(vm, out))
}

#[derive(Clone, Copy, PartialEq)]
enum Found {
    Value,
    Key,
    Is,
}

fn find(vm: &mut Vm, c: &mut Call, wanted: bool, what: Found) -> NativeResult {
    let f = c.args[1].clone();
    for (k, v) in arg_entries(vm, c, 0) {
        let key = k.to_value();
        if holds(vm, c, &f, &[&v, &key])? == wanted {
            return Ok(match what {
                Found::Value => vm.heap.clone_deref(&v),
                Found::Key => key,
                Found::Is => Value::Bool(wanted),
            });
        }
    }
    Ok(match what {
        Found::Is => Value::Bool(!wanted),
        _ => Value::Null,
    })
}

fn walk(vm: &mut Vm, c: &mut Call, deep: bool) -> NativeResult {
    let f = c.args[1].clone();
    let extra = c.has(2).then(|| c.args[2].clone());
    let id = match c.args[0] {
        Value::Array(_) => c.own_array(vm, 0)?,
        // Properties are walked as a copy with references to them.
        Value::Object(oid) => match vm.property_references(c.frames, oid) {
            Value::Array(id) => id,
            _ => return Ok(Value::Bool(true)),
        },
        _ => return Ok(Value::Bool(true)),
    };
    vm.heap.retain_array(id);
    let result = walk_array(vm, c, id, &f, extra.as_ref(), deep, 0);
    vm.heap.release_array(id);
    if matches!(c.args[0], Value::Object(_)) {
        vm.heap.release_array(id);
    }
    result.map(|()| Value::Bool(true))
}

fn walk_array(
    vm: &mut Vm,
    c: &mut Call,
    id: ArrayId,
    f: &Value,
    extra: Option<&Value>,
    deep: bool,
    depth: usize,
) -> Result<(), Fail> {
    if depth > 256 {
        return Err(c.throw(vm, b"Error", "Recursion detected"));
    }
    let mut pos = 0;
    while pos < vm.heap.array(id).slot_len() {
        let Some(key) = vm.heap.array(id).key_at(pos) else {
            pos += 1;
            continue;
        };
        let key = key.to_value();
        let cell = vm.ensure_array_pos_ref(id, pos);
        pos += 1;
        if deep && let Value::Array(inner) = *vm.heap.ref_val(cell) {
            vm.heap.retain_array(inner);
            let own = vm.heap.separate_array(inner);
            if own != inner {
                vm.heap.set_ref_val(cell, Value::Array(own));
            }
            vm.heap.retain_array(own);
            let result = walk_array(vm, c, own, f, extra, true, depth + 1);
            vm.heap.release_array(own);
            result?;
            continue;
        }
        vm.heap.retain_ref(cell);
        let mut args = vec![Value::Ref(cell), key];
        if let Some(v) = extra {
            args.push(vm.heap.clone_deref(v));
        }
        let v = c.invoke(vm, f, args)?;
        vm.heap.release_value(&v);
    }
    Ok(())
}

// --- Random selection ---

fn array_rand(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let items = arg_entries(vm, c, 0);
    let wanted = c.int(1, 1);
    if items.is_empty() {
        return Err(c.value_error(vm, 0, "array", "must not be empty"));
    }
    if wanted == 1 {
        let i = vm.random.range(0, items.len() as i64 - 1);
        return Ok(items[i as usize].0.to_value());
    }
    if wanted < 1 || wanted > items.len() as i64 {
        let what = "must be between 1 and the number of elements in argument #1 ($array)";
        return Err(c.value_error(vm, 1, "num", what));
    }
    // Pick by exclusion when most are wanted, as PHP does.
    let n = items.len();
    let negative = wanted as usize > n / 2;
    let mut picks = if negative {
        n - wanted as usize
    } else {
        wanted as usize
    };
    let mut picked = vec![false; n];
    while picks > 0 {
        let i = vm.random.range(0, n as i64 - 1) as usize;
        if !std::mem::replace(&mut picked[i], true) {
            picks -= 1;
        }
    }
    let mut out = PhpArray::new();
    for ((k, _), picked) in items.iter().zip(picked) {
        if picked != negative {
            out.push(k.to_value());
        }
    }
    Ok(array_value(vm, out))
}

fn shuffle(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut items = arg_entries(vm, c, 0);
    for left in (1..items.len()).rev() {
        let i = vm.random.range(0, left as i64) as usize;
        items.swap(left, i);
    }
    let mut out = PhpArray::new();
    for (_, v) in items {
        let v = keep(vm, &v);
        out.push(v);
    }
    let out = array_value(vm, out);
    c.assign(vm, 0, out);
    Ok(Value::Bool(true))
}

// --- Single elements ---

fn edge(vm: &mut Vm, c: &mut Call, last: bool, key: bool) -> NativeResult {
    let id = array_arg(c, 0).expect("declared as array");
    let mut live = vm.heap.array(id).iter();
    let entry = if last { live.next_back() } else { live.next() };
    let Some((k, v)) = entry.map(|(k, v)| (k, v.clone())) else {
        return Ok(Value::Null);
    };
    Ok(if key {
        k.to_value()
    } else {
        vm.heap.clone_deref(&v)
    })
}

fn key_exists(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let id = array_arg(c, 1).expect("declared as array");
    let key = ArrayKey::from_value(&c.args[0]);
    Ok(Value::Bool(vm.heap.array(id).get(&key).is_some()))
}

fn cursor_value(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Some(id) = array_arg(c, 0) else {
        return object_cursor(vm, c);
    };
    match vm.heap.array(id).current().map(|(_, v)| v.clone()) {
        Some(v) => Ok(vm.heap.clone_deref(&v)),
        None => Ok(Value::Bool(false)),
    }
}

/// Objects have no internal pointer here: functions see their first property.
fn object_cursor(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let msg = format!(
        "{}(): Calling {}() on an object is deprecated",
        c.name, c.name
    );
    c.raise(vm, E_DEPRECATED, msg);
    let Value::Object(oid) = c.args[0] else {
        return Ok(Value::Bool(false));
    };
    let props = vm.property_references(c.frames, oid);
    let first = match props {
        Value::Array(id) => vm.heap.array(id).iter().next().map(|(k, v)| (k, v.clone())),
        _ => None,
    };
    let v = first.map_or(Value::Bool(false), |(_, v)| vm.heap.clone_deref(&v));
    vm.heap.release_value(&props);
    Ok(v)
}

fn cursor_key(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Some(id) = array_arg(c, 0) else {
        return Ok(Value::Null);
    };
    Ok(vm
        .heap
        .array(id)
        .current()
        .map_or(Value::Null, |(k, _)| k.to_value()))
}

#[derive(Clone, Copy)]
enum Move {
    Next,
    Prev,
    First,
    Last,
}

fn move_cursor(vm: &mut Vm, c: &mut Call, how: Move) -> NativeResult {
    if array_arg(c, 0).is_none() {
        return object_cursor(vm, c);
    }
    let id = c.own_array(vm, 0)?;
    let arr = vm.heap.array_mut(id);
    match how {
        Move::Next => arr.advance(),
        Move::Prev => arr.step_back(),
        Move::First => arr.rewind(),
        Move::Last => arr.wind(),
    }
    match vm.heap.array(id).current().map(|(_, v)| v.clone()) {
        Some(v) => Ok(vm.heap.clone_deref(&v)),
        None => Ok(Value::Bool(false)),
    }
}

// --- Variables ---

fn compact(vm: &mut Vm, c: &mut Call) -> NativeResult {
    fn add(
        vm: &mut Vm,
        c: &mut Call,
        name: &Value,
        out: &mut PhpArray,
        depth: usize,
    ) -> Result<(), Fail> {
        match vm.heap.deref_value(name).clone() {
            Value::Bytes(name) => {
                let v = vm.find_var(c.frames, &name);
                if matches!(v, Value::Undefined) {
                    c.warn(
                        vm,
                        format!("Undefined variable ${}", String::from_utf8_lossy(&name)),
                    );
                } else if let Some(old) = out.insert(ArrayKey::from_value(&Value::Bytes(name)), v) {
                    vm.heap.release_value(&old);
                }
            }
            Value::Array(id) => {
                if depth > 256 {
                    return Err(c.throw(vm, b"Error", "Recursion detected"));
                }
                for (_, v) in entries(vm, id) {
                    add(vm, c, &v, out, depth + 1)?;
                }
            }
            other => {
                let msg = format!(
                    "Argument #1 must be string or array of strings, {} given",
                    given_type_name(&other, &vm.heap)
                );
                c.warn(vm, msg);
            }
        }
        Ok(())
    }
    let mut out = PhpArray::new();
    for i in 0..c.args.len() {
        let name = c.args[i].clone();
        if let Err(e) = add(vm, c, &name, &mut out, 0) {
            let out = array_value(vm, out);
            vm.heap.release_value(&out);
            return Err(e);
        }
    }
    Ok(array_value(vm, out))
}

fn valid_name(name: &[u8]) -> bool {
    let ok = |b: &u8| b.is_ascii_alphabetic() || *b == b'_' || *b >= 0x80;
    name.first().is_some_and(ok) && name.iter().all(|b| ok(b) || b.is_ascii_digit())
}

fn extract(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let flags = c.int(1, 0);
    let by_ref = flags & 256 != 0;
    let mode = flags & 0xff;
    if !(0..=6).contains(&mode) {
        return Err(c.value_error(vm, 1, "flags", "must be a valid extract type"));
    }
    if (2..=5).contains(&mode) && !c.has(2) {
        return Err(c.value_error(vm, 2, "prefix", "is required when using this extract type"));
    }
    let prefix = c.bytes(2).to_vec();
    if !prefix.is_empty() && !valid_name(&prefix) {
        return Err(c.value_error(vm, 2, "prefix", "must be a valid identifier"));
    }
    let id = if by_ref {
        c.own_array(vm, 0)?
    } else {
        array_arg(c, 0).expect("declared as array")
    };
    // A variable that is overwritten may be the last one to hold the array.
    vm.heap.retain_array(id);
    let count = extract_all(vm, c, id, mode, &prefix, by_ref);
    vm.heap.release_array(id);
    count
}

fn extract_all(
    vm: &mut Vm,
    c: &mut Call,
    id: ArrayId,
    mode: i64,
    prefix: &[u8],
    by_ref: bool,
) -> NativeResult {
    let mut count = 0;
    for pos in 0..vm.heap.array(id).slot_len() {
        let Some((key, v)) = vm.heap.array(id).entry_at(pos).map(|(k, v)| (k, v.clone())) else {
            continue;
        };
        let plain = match &key {
            ArrayKey::Bytes(b) => Some(b.to_vec()),
            ArrayKey::Int(_) => None,
        };
        let exists = match &plain {
            Some(name) => {
                let v = vm.find_var(c.frames, name);
                let exists = !matches!(v, Value::Undefined);
                vm.heap.release_value(&v);
                exists
            }
            None => false,
        };
        let reserved = plain.as_deref() == Some(b"this");
        let prefixed = match mode {
            1 | 6 | 0 => None,
            _ => {
                let mut name = [prefix, b"_"].concat();
                name.extend(key.to_value().to_echo_bytes(&vm.heap));
                Some(name)
            }
        };
        let name = match (mode, plain, prefixed) {
            (0, Some(n), _) => Some(n),
            (1, Some(n), _) if !exists => Some(n),
            (6, Some(n), _) if exists => Some(n),
            (2, Some(n), p) => {
                if exists || reserved || n.is_empty() {
                    p
                } else {
                    Some(n)
                }
            }
            (3, Some(n), _) if n.is_empty() => None,
            (3, _, p) => p,
            (4, Some(n), p) => {
                if valid_name(&n) && !reserved {
                    Some(n)
                } else {
                    p
                }
            }
            (4, None, p) => p,
            (5, Some(_), p) if exists => p,
            _ => None,
        };
        let Some(name) = name.filter(|n| valid_name(n)) else {
            continue;
        };
        if name == b"this" {
            if mode == 0 || mode == 6 {
                continue;
            }
            return Err(c.throw(vm, b"Error", "Cannot re-assign $this"));
        }
        if by_ref {
            let cell = vm.ensure_array_pos_ref(id, pos);
            vm.heap.retain_ref(cell);
            vm.bind_var(c.frames, &name, cell);
        } else {
            let v = vm.heap.clone_deref(&v);
            vm.set_var(c.frames, &name, v);
        }
        count += 1;
    }
    Ok(Value::Int(count))
}

// --- Generating ---

fn range(vm: &mut Vm, c: &mut Call) -> NativeResult {
    enum End {
        Int(i64),
        Float(f64),
        Char(u8),
    }
    let step_given = c.has(2);
    let step = match c.args.get(2) {
        Some(Value::Float(f)) => {
            if !f.is_finite() {
                let what = format!(
                    "must be a finite number, {} provided",
                    if f.is_nan() { "NAN" } else { "INF" }
                );
                return Err(c.value_error(vm, 2, "step", &what));
            }
            Number::Float(*f)
        }
        _ => Number::Int(c.int(2, 1)),
    };
    let step = match step {
        Number::Float(f) if f.trunc() == f && f.abs() < 9e18 => Number::Int(f as i64),
        s => s,
    };
    let mut ends = Vec::new();
    for (i, name) in ["start", "end"].into_iter().enumerate() {
        ends.push(match &c.args[i] {
            Value::Int(n) => End::Int(*n),
            Value::Float(f) => {
                if !f.is_finite() {
                    let what = format!("must be a finite number, {} provided", if f.is_nan() { "NAN" } else { "INF" });
                    return Err(c.value_error(vm, i, name, &what));
                }
                End::Float(*f)
            }
            Value::Bytes(b) => match (parse_strict_numeric_string(b), b.first()) {
                (Some(Number::Int(n)), _) => End::Int(n),
                (Some(Number::Float(f)), _) => End::Float(f),
                (None, None) => {
                    c.warn(vm, format!("Argument #{} (${name}) must not be empty, casted to 0", i + 1));
                    End::Int(0)
                }
                (None, Some(&first)) => {
                    if b.len() > 1 {
                        let msg = format!(
                            "Argument #{} (${name}) must be a single byte, subsequent bytes are ignored",
                            i + 1
                        );
                        c.warn(vm, msg);
                    }
                    End::Char(first)
                }
            },
            _ => End::Int(0),
        });
    }
    let zero = match step {
        Number::Int(n) => n == 0,
        Number::Float(f) => f == 0.0,
    };
    if zero {
        return Err(c.value_error(vm, 2, "step", "cannot be 0"));
    }
    let too_large = |vm: &mut Vm, c: &Call| {
        let what = "must not exceed the specified range";
        Err(c.value_error(vm, 2, "step", what))
    };
    let (end, start) = (ends.pop().expect("two"), ends.pop().expect("two"));
    let mut out = PhpArray::new();
    if let (End::Char(a), End::Char(b)) = (&start, &end) {
        let Number::Int(step) = step else {
            c.warn(vm, "Argument #3 ($step) must be of type int when generating an array of characters, inputs converted to 0");
            out.push(Value::Int(0));
            return Ok(array_value(vm, out));
        };
        let (a, b) = (i64::from(*a), i64::from(*b));
        if a < b && step < 0 {
            return Err(c.value_error(
                vm,
                2,
                "step",
                "must be greater than 0 for increasing ranges",
            ));
        }
        let step = step.unsigned_abs().min(i64::MAX as u64) as i64;
        if a != b && step > (a - b).abs() {
            return too_large(vm, c);
        }
        for i in 0..=(a - b).abs() / step {
            let at = if a <= b { a + i * step } else { a - i * step };
            out.push(Value::bytes(vec![at as u8]));
        }
        return Ok(array_value(vm, out));
    }
    for (i, (end, name)) in [(&start, "start"), (&end, "end")].into_iter().enumerate() {
        if matches!(end, End::Char(_)) {
            let other = if i == 0 { "end" } else { "start" };
            let msg = format!(
                "Argument #{} (${other}) must be a single byte string if argument #{} (${name}) is a single byte string, argument #{} (${name}) converted to 0",
                2 - i,
                i + 1,
                i + 1
            );
            c.warn(vm, msg);
        }
    }
    let number = |e: &End| match e {
        End::Int(n) => Number::Int(*n),
        End::Float(f) => Number::Float(*f),
        End::Char(_) => Number::Int(0),
    };
    let size_error = |vm: &mut Vm, c: &Call, size: f64, a: String, b: String, step: String| {
        let msg = format!(
            "The supplied range exceeds the maximum array size by {:.1} elements: start={a}, end={b}, step={step}. Calculated size: {size:.1}. Maximum size: {MAX_SIZE}.",
            size - MAX_SIZE as f64
        );
        Err(c.throw(vm, b"ValueError", msg))
    };
    match (number(&start), number(&end), step) {
        (Number::Int(a), Number::Int(b), Number::Int(step)) => {
            if a < b && step < 0 && step_given {
                return Err(c.value_error(
                    vm,
                    2,
                    "step",
                    "must be greater than 0 for increasing ranges",
                ));
            }
            let distance = a.abs_diff(b);
            let step = step.unsigned_abs();
            if a != b && step > distance {
                return too_large(vm, c);
            }
            let n = distance / step;
            if n >= MAX_SIZE as u64 {
                return size_error(
                    vm,
                    c,
                    n as f64 + 1.0,
                    a.to_string(),
                    b.to_string(),
                    step.to_string(),
                );
            }
            check_size(vm, c, n as usize + 1)?;
            for i in 0..=n {
                let by = i.wrapping_mul(step);
                out.push(Value::Int(if a <= b {
                    a.wrapping_add_unsigned(by)
                } else {
                    a.wrapping_sub_unsigned(by)
                }));
            }
        }
        (a, b, step) => {
            let (a, b, step) = (a.as_f64(), b.as_f64(), step.as_f64());
            if a < b && step < 0.0 {
                return Err(c.value_error(
                    vm,
                    2,
                    "step",
                    "must be greater than 0 for increasing ranges",
                ));
            }
            let (distance, step) = ((a - b).abs(), step.abs());
            if a != b && step > distance {
                return too_large(vm, c);
            }
            let n = (distance / step + 1e-9).floor();
            if n >= MAX_SIZE as f64 {
                return size_error(
                    vm,
                    c,
                    n + 1.0,
                    format!("{a:.1}"),
                    format!("{b:.1}"),
                    format!("{step:.1}"),
                );
            }
            check_size(vm, c, n as usize + 1)?;
            for i in 0..=n as u64 {
                let by = i as f64 * step;
                out.push(Value::Float(if a <= b { a + by } else { a - by }));
            }
        }
    }
    Ok(array_value(vm, out))
}

fn iterator_to_array(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let preserve = c.boolean(1, true);
    let mut out = PhpArray::new();
    let subject = c.args[0].clone();
    let result = vm.iterate(c.frames, c.host, &subject, &mut |vm, _, _, k, v| {
        let old = if preserve {
            out.insert(ArrayKey::from_value(&k), v)
        } else {
            out.push(v);
            None
        };
        vm.heap.release_value(&k);
        vm.heap.release_value(&old.unwrap_or(Value::Null));
        Ok(true)
    });
    let out = array_value(vm, out);
    match result {
        Ok(()) => Ok(out),
        Err(e) => {
            vm.heap.release_value(&out);
            Err(e.into())
        }
    }
}

fn iterator_count(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut n = 0;
    let subject = c.args[0].clone();
    vm.iterate(c.frames, c.host, &subject, &mut |vm, _, _, k, v| {
        vm.heap.release_value(&k);
        vm.heap.release_value(&v);
        n += 1;
        Ok(true)
    })?;
    Ok(Value::Int(n))
}

fn iterator_apply(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (subject, f) = (c.args[0].clone(), c.args[1].clone());
    let args = if c.given(2) {
        arg_entries(vm, c, 2)
    } else {
        Vec::new()
    };
    let mut n = 0;
    vm.iterate(c.frames, c.host, &subject, &mut |vm, frames, host, k, v| {
        vm.heap.release_value(&k);
        vm.heap.release_value(&v);
        n += 1;
        let args = args.iter().map(|(_, v)| vm.heap.clone_deref(v)).collect();
        vm.heap.retain_value(&f);
        let r = vm.invoke_callable_returning_value(frames, f.clone(), args, host)?;
        let more = matches!(r, Value::Bool(true));
        vm.heap.release_value(&r);
        Ok(more)
    })?;
    Ok(Value::Int(n))
}

// --- Everyday functions ---

fn count(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mode = c.int(1, 0);
    if !(0..=1).contains(&mode) {
        let what = "must be either COUNT_NORMAL or COUNT_RECURSIVE";
        return Err(c.value_error(vm, 1, "mode", what));
    }
    match c.args[0] {
        Value::Array(id) if mode == 0 => Ok(Value::Int(vm.heap.array(id).len() as i64)),
        Value::Array(id) => {
            let mut path = Vec::new();
            Ok(Value::Int(count_all(vm, c, id, &mut path)))
        }
        Value::Object(oid) => {
            let v = vm.call_object_method(c.frames, oid, b"count", Vec::new(), c.host)?;
            let n = v.to_int(&vm.heap);
            vm.heap.release_value(&v);
            Ok(Value::Int(n))
        }
        _ => Ok(Value::Int(1)),
    }
}

fn count_all(vm: &mut Vm, c: &mut Call, id: ArrayId, path: &mut Vec<ArrayId>) -> i64 {
    if path.contains(&id) || path.len() > 256 {
        c.warn(vm, "Recursion detected");
        return 0;
    }
    path.push(id);
    let mut n = vm.heap.array(id).len() as i64;
    for (_, v) in entries(vm, id) {
        if let Value::Array(inner) = *vm.heap.deref_value(&v) {
            n += count_all(vm, c, inner, path);
        }
    }
    path.pop();
    n
}

fn array_slice(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let id = array_arg(c, 0).expect("declared as array");
    let length = c.given(2).then(|| c.int(2, 0));
    let (start, end) = part(vm.heap.array(id).len(), c.int(1, 0), length);
    let live = vm.heap.array(id).iter_cloned();
    let items: Vec<Entry> = live.skip(start).take(end - start).collect();
    let mut out = PhpArray::new();
    if c.boolean(3, false) {
        for (k, v) in items {
            let v = keep(vm, &v);
            out.insert(k, v);
        }
    } else {
        push_all(vm, &mut out, &items);
    }
    Ok(array_value(vm, out))
}

fn array_pop(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let id = c.own_array(vm, 0)?;
    let popped = vm.heap.array_mut(id).pop();
    vm.heap.array_mut(id).rewind();
    let Some(raw) = popped else {
        return Ok(Value::Null);
    };
    let v = vm.heap.clone_deref(&raw);
    vm.heap.release_value(&raw);
    Ok(v)
}

fn array_push(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let id = c.own_array(vm, 0)?;
    let values: Vec<Value> = c.args.drain(1..).collect();
    for v in values {
        if !vm.heap.array(id).can_push() {
            vm.heap.release_value(&v);
            let msg = "Cannot add element to the array as the next element is already occupied";
            return Err(c.throw(vm, b"Error", msg));
        }
        vm.heap.array_mut(id).push(v);
    }
    Ok(Value::Int(vm.heap.array(id).len() as i64))
}

/// Key of the first element equal to argument 0.
fn search(vm: &mut Vm, c: &mut Call) -> Result<Option<ArrayKey>, Fail> {
    let strict = c.boolean(2, false);
    let Some(id) = array_arg(c, 1) else {
        return Ok(None);
    };
    let needle = vm.heap.deref_value(&c.args[0]);
    let mut entries = vm.heap.array(id).iter();
    let found = entries.find(|(_, v)| match strict {
        true => needle.php_identical(v, &vm.heap),
        false => needle.php_eq(v, &vm.heap),
    });
    let key = found.map(|(k, _)| k.clone());
    vm.finish_compare(c.frames)?;
    Ok(key)
}

fn array_keys(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    let wanted = c.has(1).then(|| c.args[1].clone());
    let strict = c.boolean(2, false);
    for (k, v) in arg_entries(vm, c, 0) {
        let chosen = wanted.as_ref().is_none_or(|w| match strict {
            true => v.php_identical(w, &vm.heap),
            false => v.php_eq(w, &vm.heap),
        });
        if chosen {
            out.push(k.to_value());
        }
    }
    vm.finish_compare(c.frames)?;
    Ok(array_value(vm, out))
}

fn array_values(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for (_, v) in arg_entries(vm, c, 0) {
        let v = keep(vm, &v);
        out.push(v);
    }
    Ok(array_value(vm, out))
}

fn array_reverse(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let preserve = c.boolean(1, false);
    let mut out = PhpArray::new();
    for (k, v) in arg_entries(vm, c, 0).into_iter().rev() {
        let v = keep(vm, &v);
        if preserve {
            out.insert(k, v);
        } else {
            add_renumbered(&mut out, k, v);
        }
    }
    Ok(array_value(vm, out))
}

fn array_merge(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = PhpArray::new();
    for i in 0..c.args.len() {
        for (k, v) in arg_entries(vm, c, i) {
            let v = keep(vm, &v);
            let old = match k {
                ArrayKey::Int(_) => {
                    out.push(v);
                    None
                }
                k => out.insert(k, v),
            };
            if let Some(old) = old {
                vm.heap.release_value(&old);
            }
        }
    }
    Ok(array_value(vm, out))
}

fn array_key_exists(vm: &mut Vm, c: &mut Call) -> NativeResult {
    match &c.args[0] {
        Value::Null => {
            let msg = format!(
                "Using null as the key parameter for {}() is deprecated, use an empty string instead",
                c.name
            );
            c.raise(vm, E_DEPRECATED, msg);
        }
        v @ (Value::Array(_) | Value::Object(_) | Value::Closure(_) | Value::Generator(_)) => {
            let msg = format!(
                "Cannot access offset of type {} on array",
                given_type_name(v, &vm.heap)
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
        Value::Resource(id) => {
            let msg = format!("Resource ID#{id} used as offset, casting to integer ({id})");
            c.raise(vm, crate::vm::E_WARNING, msg);
        }
        _ => {}
    }
    key_exists(vm, c)
}

fn implode(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (sep, id) = match (&c.args[0], c.args.get(1)) {
        (Value::Bytes(sep), Some(Value::Array(id))) => (sep.clone(), *id),
        (Value::Array(id), None | Some(Value::Undefined | Value::Null)) => {
            (crate::value::PhpStr::empty(), *id)
        }
        (Value::Array(_), Some(_)) => {
            let msg = format!(
                "{}(): Argument #1 ($separator) must be of type string, array given",
                c.name
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
        (_, None | Some(Value::Undefined)) => {
            let msg = format!(
                "{}(): Argument #1 ($array) must be of type array, string given",
                c.name
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
        _ => {
            let msg = format!(
                "{}(): If argument #1 ($separator) is of type string, argument #2 ($array) must be of type array, null given",
                c.name
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
    };
    let (mut out, mut checked) = (Vec::new(), 0);
    for (i, (_, v)) in entries(vm, id).into_iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(&sep);
        }
        match vm.heap.deref_value(&v) {
            Value::Bytes(b) => out.extend_from_slice(b),
            _ => out.extend(text(vm, c, &v)?),
        }
        if out.len() + sep.len() > checked {
            vm.reserve_memory(c.frames, out.len() + sep.len())?;
            checked = out.capacity();
        }
    }
    Ok(Value::bytes(out))
}

fn explode(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let sep = c.bytes(0);
    if sep.is_empty() {
        return Err(c.value_error(vm, 0, "separator", "must not be empty"));
    }
    let limit = c.int(2, i64::MAX);
    let mut rest = c.bytes(1);
    let mut parts: Vec<&[u8]> = Vec::new();
    while limit < 0 || (parts.len() as i64) < limit.max(1) - 1 {
        let Some(at) = crate::search::find(rest, sep) else {
            break;
        };
        if parts.len() == parts.capacity() {
            vm.reserve_memory(c.frames, 2 * size_of_val(parts.as_slice()))?;
        }
        parts.push(&rest[..at]);
        rest = &rest[at + sep.len()..];
    }
    parts.push(rest);
    if limit < 0 {
        let kept = parts.len().saturating_sub(limit.unsigned_abs() as usize);
        parts.truncate(kept);
    }
    vm.reserve_memory(c.frames, parts.len().saturating_mul(size_of::<Entry>()))?;
    let mut out = PhpArray::new();
    for part in parts {
        out.push(Value::bytes(part.to_vec()));
    }
    Ok(array_value(vm, out))
}
