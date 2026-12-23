//! `ext-pcre`: PHP's patterns and functions on top of `cuaphp-pcre2`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use cuaphp_pcre2::{self as pcre, MatchError, Regex, Search};

use crate::budget::{ELEMENT, time_check};
use crate::ext_array::{entries, keep, text};
use crate::heap::{ArrayKey, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::Vm;

const PATTERN_ORDER: i64 = 1;
const SET_ORDER: i64 = 2;
const OFFSET_CAPTURE: i64 = 256;
const UNMATCHED_AS_NULL: i64 = 512;
const SPLIT_NO_EMPTY: i64 = 1;
const SPLIT_DELIM_CAPTURE: i64 = 2;
const SPLIT_OFFSET_CAPTURE: i64 = 4;
const GREP_INVERT: i64 = 1;

const INTERNAL_ERROR: i64 = 1;
/// Compiled patterns a thread keeps.
const CACHED_PATTERNS: usize = 1024;
/// Most memory for them. Programs put search terms of their users into patterns, and nothing else
/// counts what PCRE2 allocates.
const CACHED_BYTES: usize = 8 * 1024 * 1024;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("preg_match(string $pattern, string $subject, mixed &$matches = null, int $flags = 0, int $offset = 0)", preg_match),
    ("preg_match_all(string $pattern, string $subject, mixed &$matches = null, int $flags = 0, int $offset = 0)", preg_match_all),
    ("preg_replace(array|string $pattern, array|string $replacement, array|string $subject, int $limit = -1, mixed &$count = null)", |vm, c| preg_replace(vm, c, false)),
    ("preg_filter(array|string $pattern, array|string $replacement, array|string $subject, int $limit = -1, mixed &$count = null)", |vm, c| preg_replace(vm, c, true)),
    ("preg_replace_callback(array|string $pattern, callable $callback, array|string $subject, int $limit = -1, mixed &$count = null, int $flags = 0)", preg_replace_callback),
    ("preg_replace_callback_array(array $pattern, array|string $subject, int $limit = -1, mixed &$count = null, int $flags = 0)", preg_replace_callback_array),
    ("preg_split(string $pattern, string $subject, int $limit = -1, int $flags = 0)", preg_split),
    ("preg_quote(string $str, ?string $delimiter = null)", preg_quote),
    ("preg_grep(string $pattern, array $array, int $flags = 0)", preg_grep),
    ("preg_last_error()", |vm, _| Ok(Value::Int(vm.last_pcre_error))),
    ("preg_last_error_msg()", |vm, _| Ok(string(match vm.last_pcre_error {
        0 => "No error",
        2 => "Backtrack limit exhausted",
        3 => "Recursion limit exhausted",
        4 => "Malformed UTF-8 characters, possibly incorrectly encoded",
        5 => "The offset did not correspond to the beginning of a valid UTF-8 code point",
        6 => "JIT stack exhausted",
        _ => "Internal error",
    }))),
];

thread_local! {
    /// Patterns depend on nothing but their text, so requests can share them.
    static CACHE: RefCell<Cache> = RefCell::default();
}

/// Splits `/pattern/flags` and compiles it.
fn parse(text: &[u8]) -> Result<Regex, String> {
    let start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0x0b);
    let Some(start) = start else {
        return Err("Empty regular expression".into());
    };
    let open = text[start];
    if open.is_ascii_alphanumeric() || open == b'\\' || open == 0 {
        return Err("Delimiter must not be alphanumeric, backslash, or NUL byte".into());
    }
    let close = match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        b => b,
    };
    let body = &text[start + 1..];
    let (mut depth, mut i) = (0usize, 0);
    let end = loop {
        match body.get(i) {
            None => {
                let kind = if open == close { "" } else { "matching " };
                let close = char::from(close);
                return Err(format!("No ending {kind}delimiter '{close}' found"));
            }
            Some(b'\\') => i += 1,
            Some(&b) if b == close => {
                if depth == 0 {
                    break i;
                }
                depth -= 1;
            }
            Some(&b) if b == open => depth += 1,
            Some(_) => {}
        }
        i += 1;
    };
    let mut options = 0;
    for &b in &body[end + 1..] {
        options |= match b {
            b'i' => pcre::CASELESS,
            b'm' => pcre::MULTILINE,
            b's' => pcre::DOTALL,
            b'x' => pcre::EXTENDED,
            b'n' => pcre::NO_AUTO_CAPTURE,
            b'A' => pcre::ANCHORED,
            b'D' => pcre::DOLLAR_ENDONLY,
            b'U' => pcre::UNGREEDY,
            b'J' => pcre::DUPNAMES,
            b'u' => pcre::UTF | pcre::UCP,
            b'S' | b'X' | b' ' | b'\n' | b'\r' => 0,
            0 => return Err("NUL byte is not a valid modifier".into()),
            b => return Err(format!("Unknown modifier '{}'", char::from(b))),
        };
    }
    Regex::new(&body[..end], options).map_err(|e| format!("Compilation failed: {e}"))
}

#[derive(Default)]
struct Cache {
    patterns: HashMap<Vec<u8>, Rc<Regex>>,
    bytes: usize,
}

impl Cache {
    fn keep(&mut self, pattern: &[u8], regex: &Rc<Regex>) {
        let size = pattern.len() + regex.size();
        if self.patterns.len() >= CACHED_PATTERNS || self.bytes + size > CACHED_BYTES {
            *self = Self::default();
        }
        if size <= CACHED_BYTES {
            self.bytes += size;
            self.patterns.insert(pattern.to_vec(), regex.clone());
        }
    }
}

fn compile(vm: &mut Vm, c: &mut Call, pattern: &[u8]) -> Option<Rc<Regex>> {
    if let Some(regex) = CACHE.with_borrow(|cache| cache.patterns.get(pattern).cloned()) {
        return Some(regex);
    }
    match parse(pattern) {
        Ok(regex) => {
            let regex = Rc::new(regex);
            CACHE.with_borrow_mut(|cache| cache.keep(pattern, &regex));
            Some(regex)
        }
        Err(message) => {
            c.warn(vm, message);
            vm.last_pcre_error = INTERNAL_ERROR;
            None
        }
    }
}

/// All matches of a pattern in a subject, one after another.
struct Matches<'a> {
    search: Search<'a>,
    subject: &'a [u8],
    utf: bool,
    at: usize,
    after_empty: bool,
}

impl<'a> Matches<'a> {
    fn new(vm: &Vm, regex: &'a Regex, subject: &'a [u8], at: usize) -> Self {
        let limit = |name| {
            let n = vm.ini.get(name).and_then(|v| v.trim().parse().ok());
            n.unwrap_or(u32::MAX)
        };
        let (steps, depth) = (limit("pcre.backtrack_limit"), limit("pcre.recursion_limit"));
        Self {
            search: Search::new(regex, subject, steps, depth, time_check()),
            subject,
            utf: regex.is_utf(),
            at,
            after_empty: false,
        }
    }

    /// The span of the next match, or PHP's error code.
    fn next(&mut self) -> Result<Option<(usize, usize)>, i64> {
        loop {
            let found = self.search.find(self.at, self.after_empty);
            let found = found.map_err(|e| match e {
                MatchError::MatchLimit => 2,
                MatchError::DepthLimit => 3,
                MatchError::BadUtf8 => 4,
                MatchError::BadOffset => 5,
                // The callers check the time after every error.
                MatchError::Expired | MatchError::Other => INTERNAL_ERROR,
            })?;
            if found {
                let (start, end) = self.search.group(0).ok_or(INTERNAL_ERROR)?;
                self.after_empty = start == end;
                self.at = end;
                return Ok(Some((start, end)));
            }
            if !self.after_empty || self.at >= self.subject.len() {
                return Ok(None);
            }
            // Nothing but the empty match here: go on with the next character.
            self.after_empty = false;
            self.at += 1;
            while self.utf && self.subject.get(self.at).is_some_and(|b| b & 0xc0 == 0x80) {
                self.at += 1;
            }
        }
    }

    /// What a group matched, in the form the flags ask for.
    fn capture(&self, vm: &mut Vm, i: usize, flags: i64) -> Value {
        let span = self.search.group(i);
        let value = match span {
            Some((start, end)) => string(&self.subject[start..end]),
            None if flags & UNMATCHED_AS_NULL != 0 => Value::Null,
            None => string(""),
        };
        if flags & OFFSET_CAPTURE == 0 {
            return value;
        }
        with_offset(vm, value, span.map_or(-1, |(start, _)| start as i64))
    }

    /// The groups of the last match by number and name.
    fn captures(&self, vm: &mut Vm, regex: &Regex, flags: i64) -> PhpArray {
        let count = if flags & UNMATCHED_AS_NULL != 0 {
            regex.groups()
        } else {
            self.search.found()
        };
        let mut out = PhpArray::new();
        for i in 0..count {
            if let Some((name, _)) = regex.names().iter().find(|(_, group)| *group == i) {
                // Groups that share a name: the one that matched counts.
                let key = ArrayKey::from_value(&string(name.clone()));
                if out.get(&key).is_none() || self.search.group(i).is_some() {
                    let value = self.capture(vm, i, flags);
                    if let Some(old) = out.insert(key, value) {
                        vm.heap.release_value(&old);
                    }
                }
            }
            let value = self.capture(vm, i, flags);
            out.insert(ArrayKey::Int(i as i64), value);
        }
        out
    }
}

fn with_offset(vm: &mut Vm, value: Value, offset: i64) -> Value {
    let mut pair = PhpArray::new();
    pair.push(value);
    pair.push(Value::Int(offset));
    array_value(vm, pair)
}

/// `$offset`, which counts from the end if negative. `None` if it is beyond the end.
fn start_offset(c: &Call, len: usize) -> Option<usize> {
    let offset = c.int(4, 0);
    let from_end = usize::try_from(offset.unsigned_abs()).unwrap_or(usize::MAX);
    if offset < 0 {
        return Some(len.saturating_sub(from_end));
    }
    (from_end <= len).then_some(from_end)
}

fn preg_match(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (pattern, subject) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    let Some(regex) = compile(vm, c, &pattern) else {
        return Ok(Value::Bool(false));
    };
    let flags = c.int(3, 0);
    if flags & 0xff != 0 {
        return Err(c.value_error(vm, 3, "flags", "must be a PREG_* constant"));
    }
    vm.last_pcre_error = 0;
    let mut captures = PhpArray::new();
    let result = match start_offset(c, subject.len()) {
        None => Err(INTERNAL_ERROR),
        Some(at) => {
            let mut matches = Matches::new(vm, &regex, &subject, at);
            let found = matches.next();
            if let Ok(Some(_)) = found
                && c.has(2)
            {
                captures = matches.captures(vm, &regex, flags);
            }
            found
        }
    };
    vm.after_wait(c.frames)?;
    let captures = array_value(vm, captures);
    c.assign(vm, 2, captures);
    Ok(match result {
        Ok(found) => Value::Int(i64::from(found.is_some())),
        Err(code) => {
            vm.last_pcre_error = code;
            Value::Bool(false)
        }
    })
}

fn preg_match_all(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (pattern, subject) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    let Some(regex) = compile(vm, c, &pattern) else {
        return Ok(Value::Bool(false));
    };
    let flags = c.int(3, 0);
    let order = match flags & 0xff {
        0 => PATTERN_ORDER,
        n @ (PATTERN_ORDER | SET_ORDER) => n,
        _ => return Err(c.value_error(vm, 3, "flags", "must be a PREG_* constant")),
    };
    vm.last_pcre_error = 0;
    let wanted = c.has(2);
    let mut sets = PhpArray::new();
    let mut columns: Vec<PhpArray> = Vec::new();
    if order == PATTERN_ORDER {
        columns.resize_with(regex.groups(), PhpArray::new);
    }
    let mut count = 0i64;
    let mut error = None;
    match start_offset(c, subject.len()) {
        None => error = Some(INTERNAL_ERROR),
        Some(at) => {
            let mut matches = Matches::new(vm, &regex, &subject, at);
            loop {
                match matches.next() {
                    Ok(Some(_)) => count += 1,
                    Ok(None) => break,
                    Err(code) => {
                        vm.after_wait(c.frames)?;
                        error = Some(code);
                        break;
                    }
                }
                vm.spend(c.frames, if wanted { ELEMENT * regex.groups() } else { 1 })?;
                if !wanted {
                    continue;
                }
                if order == SET_ORDER {
                    let set = matches.captures(vm, &regex, flags);
                    let set = array_value(vm, set);
                    sets.push(set);
                } else {
                    for (i, column) in columns.iter_mut().enumerate() {
                        column.push(matches.capture(vm, i, flags));
                    }
                }
            }
        }
    }
    if wanted {
        let mut out = sets;
        for (i, column) in columns.into_iter().enumerate() {
            let column = array_value(vm, column);
            if let Some((name, _)) = regex.names().iter().find(|(_, group)| *group == i) {
                let key = ArrayKey::from_value(&string(name.clone()));
                vm.heap.retain_value(&column);
                if let Some(old) = out.insert(key, column.clone()) {
                    vm.heap.release_value(&old);
                }
            }
            out.insert(ArrayKey::Int(i as i64), column);
        }
        let out = array_value(vm, out);
        c.assign(vm, 2, out);
    }
    match error {
        Some(code) => {
            vm.last_pcre_error = code;
            Ok(Value::Bool(false))
        }
        None => Ok(Value::Int(count)),
    }
}

/// `$1`, `${1}` or `\1` at the start of `text`: the group and the length.
fn group_reference(text: &[u8]) -> Option<(usize, usize)> {
    let braces = text.starts_with(b"${");
    let digits = &text[if braces { 2 } else { 1 }..];
    let len = digits
        .iter()
        .take(2)
        .take_while(|b| b.is_ascii_digit())
        .count();
    let group = std::str::from_utf8(&digits[..len]).ok()?.parse().ok()?;
    match (braces, digits.get(len)) {
        (false, _) => Some((group, len + 1)),
        (true, Some(b'}')) => Some((group, len + 3)),
        (true, _) => None,
    }
}

enum Replacement<'a> {
    Text(&'a [u8]),
    Callback(&'a Value, i64),
}

impl Replacement<'_> {
    fn write(
        &self,
        vm: &mut Vm,
        c: &mut Call,
        regex: &Regex,
        matches: &Matches,
        out: &mut Vec<u8>,
    ) -> Result<(), Fail> {
        let mut rest = match self {
            Replacement::Text(text) => *text,
            Replacement::Callback(callback, flags) => {
                let captures = matches.captures(vm, regex, *flags);
                let captures = array_value(vm, captures);
                let result = c.invoke(vm, callback, vec![captures])?;
                let result = vm.stringify(c.frames, result, c.host)?;
                out.extend_from_slice(&result);
                return Ok(());
            }
        };
        while let Some(at) = rest.iter().position(|b| matches!(b, b'\\' | b'$')) {
            out.extend_from_slice(&rest[..at]);
            rest = &rest[at..];
            if let Some((group, len)) = group_reference(rest) {
                if let Some((start, end)) = matches.search.group(group) {
                    out.extend_from_slice(&matches.subject[start..end]);
                }
                rest = &rest[len..];
            } else if rest[0] == b'\\' && matches!(rest.get(1), Some(b'\\' | b'$')) {
                out.push(rest[1]);
                rest = &rest[2..];
            } else {
                out.push(rest[0]);
                rest = &rest[1..];
            }
        }
        out.extend_from_slice(rest);
        Ok(())
    }
}

/// `subject` with matches replaced. `None` after an error, which is on record then.
fn replace(
    vm: &mut Vm,
    c: &mut Call,
    pattern: &[u8],
    with: &Replacement,
    subject: Vec<u8>,
    count: &mut i64,
) -> Result<Option<Vec<u8>>, Fail> {
    let limit = c.int(
        if c.name == "preg_replace_callback_array" {
            2
        } else {
            3
        },
        -1,
    );
    let Some(regex) = compile(vm, c, pattern) else {
        return Ok(None);
    };
    let mut out: Option<Vec<u8>> = None;
    let (mut copied, mut done, mut checked) = (0, 0i64, 0);
    let mut matches = Matches::new(vm, &regex, &subject, 0);
    while limit < 0 || done < limit {
        match matches.next() {
            Ok(Some((start, end))) => {
                let out = out.get_or_insert_with(|| Vec::with_capacity(subject.len()));
                out.extend_from_slice(&subject[copied..start]);
                with.write(vm, c, &regex, &matches, out)?;
                copied = end;
                done += 1;
                vm.spend(c.frames, ELEMENT)?;
                if out.len() > checked {
                    vm.reserve_memory(c.frames, out.len())?;
                    checked = out.capacity();
                }
            }
            Ok(None) => break,
            Err(code) => {
                vm.after_wait(c.frames)?;
                vm.last_pcre_error = code;
                return Ok(None);
            }
        }
    }
    drop(matches);
    *count += done;
    Ok(Some(match out {
        Some(mut out) => {
            out.extend_from_slice(&subject[copied..]);
            out
        }
        None => subject,
    }))
}

/// Apply every pattern to each subject. `filter`: leave out subjects nothing matched in.
fn replace_in_subjects(
    vm: &mut Vm,
    c: &mut Call,
    subject: usize,
    filter: bool,
    steps: &[(Vec<u8>, Replacement)],
    total: &mut i64,
) -> NativeResult {
    let mut one = |vm: &mut Vm, c: &mut Call, mut text: Vec<u8>| -> Result<Option<Vec<u8>>, Fail> {
        let mut count = 0;
        for (pattern, with) in steps {
            match replace(vm, c, pattern, with, text, &mut count)? {
                Some(next) => text = next,
                None => return Ok(None),
            }
        }
        *total += count;
        Ok((!filter || count > 0).then_some(text))
    };
    if let Value::Array(id) = c.args[subject] {
        let mut out = PhpArray::new();
        for (key, v) in entries(vm, id) {
            let before = text(vm, c, &v)?;
            if let Some(after) = one(vm, c, before)? {
                out.insert(key, string(after));
            }
        }
        return Ok(array_value(vm, out));
    }
    let before = c.bytes(subject).to_vec();
    Ok(one(vm, c, before)?.map_or(Value::Null, string))
}

/// An argument that is a string or an array of them.
fn strings(vm: &mut Vm, c: &mut Call, i: usize) -> Result<Vec<Vec<u8>>, Fail> {
    match c.args[i] {
        Value::Array(id) => {
            let list = entries(vm, id);
            list.iter().map(|(_, v)| text(vm, c, v)).collect()
        }
        _ => Ok(vec![c.bytes(i).to_vec()]),
    }
}

fn preg_replace(vm: &mut Vm, c: &mut Call, filter: bool) -> NativeResult {
    let many = matches!(c.args[1], Value::Array(_));
    if many && !matches!(c.args[0], Value::Array(_)) {
        let msg = format!(
            "{}(): Argument #1 ($pattern) must be of type array when argument #2 ($replacement) is an array, string given",
            c.name
        );
        return Err(c.throw(vm, b"TypeError", msg));
    }
    vm.last_pcre_error = 0;
    let patterns = strings(vm, c, 0)?;
    let with = strings(vm, c, 1)?;
    let steps: Vec<_> = patterns
        .into_iter()
        .enumerate()
        .map(|(i, pattern)| {
            let with = with.get(if many { i } else { 0 });
            (pattern, Replacement::Text(with.map_or(b"", |t| t)))
        })
        .collect();
    let mut count = 0;
    let out = replace_in_subjects(vm, c, 2, filter, &steps, &mut count)?;
    c.assign(vm, 4, Value::Int(count));
    Ok(out)
}

fn preg_replace_callback(vm: &mut Vm, c: &mut Call) -> NativeResult {
    vm.last_pcre_error = 0;
    let (callback, flags) = (c.args[1].clone(), c.int(5, 0));
    let patterns = strings(vm, c, 0)?;
    let steps: Vec<_> = patterns
        .into_iter()
        .map(|pattern| (pattern, Replacement::Callback(&callback, flags)))
        .collect();
    let mut count = 0;
    let out = replace_in_subjects(vm, c, 2, false, &steps, &mut count)?;
    c.assign(vm, 4, Value::Int(count));
    Ok(out)
}

fn preg_replace_callback_array(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Value::Array(id) = c.args[0] else {
        return Ok(Value::Null);
    };
    let (list, flags) = (entries(vm, id), c.int(4, 0));
    let mut callbacks = Vec::new();
    for (key, callback) in &list {
        let ArrayKey::Bytes(pattern) = key else {
            let msg = "preg_replace_callback_array(): Argument #1 ($pattern) must contain only string patterns as keys";
            return Err(c.throw(vm, b"TypeError", msg));
        };
        let callback = vm.heap.deref_value(callback).clone();
        if !vm.is_callable_from(c.frames, &callback, c.host)? {
            let msg = "preg_replace_callback_array(): Argument #1 ($pattern) must contain only valid callbacks";
            return Err(c.throw(vm, b"TypeError", msg));
        }
        callbacks.push((pattern.clone(), callback));
    }
    vm.last_pcre_error = 0;
    let steps: Vec<_> = callbacks
        .iter()
        .map(|(pattern, callback)| (pattern.to_vec(), Replacement::Callback(callback, flags)))
        .collect();
    let mut count = 0;
    let out = replace_in_subjects(vm, c, 1, false, &steps, &mut count)?;
    c.assign(vm, 3, Value::Int(count));
    Ok(out)
}

fn preg_split(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (pattern, subject) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    let Some(regex) = compile(vm, c, &pattern) else {
        return Ok(Value::Bool(false));
    };
    vm.last_pcre_error = 0;
    let flags = c.int(3, 0);
    let mut left = match c.int(2, -1) {
        0 => -1,
        n => n,
    };
    let mut out = PhpArray::new();
    let add = |vm: &mut Vm, out: &mut PhpArray, start: usize, end: usize| {
        if start == end && flags & SPLIT_NO_EMPTY != 0 {
            return false;
        }
        let mut piece = string(&subject[start..end]);
        if flags & SPLIT_OFFSET_CAPTURE != 0 {
            piece = with_offset(vm, piece, start as i64);
        }
        out.push(piece);
        true
    };
    let mut matches = Matches::new(vm, &regex, &subject, 0);
    let mut last = 0;
    while left != 1 {
        let (start, end) = match matches.next() {
            Ok(Some(span)) => span,
            Ok(None) => break,
            Err(code) => {
                vm.after_wait(c.frames)?;
                vm.last_pcre_error = code;
                let out = array_value(vm, out);
                vm.heap.release_value(&out);
                return Ok(Value::Bool(false));
            }
        };
        if add(vm, &mut out, last, start) && left > 0 {
            left -= 1;
        }
        if flags & SPLIT_DELIM_CAPTURE != 0 {
            for i in 1..matches.search.found() {
                let (start, end) = matches.search.group(i).unwrap_or_default();
                add(vm, &mut out, start, end);
            }
        }
        last = end;
        vm.spend(c.frames, ELEMENT * matches.search.found())?;
    }
    add(vm, &mut out, last, subject.len());
    Ok(array_value(vm, out))
}

fn preg_quote(_: &mut Vm, c: &mut Call) -> NativeResult {
    let delimiter = c.bytes(1).first().copied();
    let text = c.bytes(0);
    let mut out = Vec::with_capacity(text.len() + text.len() / 8);
    for &b in text {
        match b {
            0 => out.extend_from_slice(b"\\000"),
            b if b".\\+*?[^]$(){}=!<>|:-#".contains(&b) || Some(b) == delimiter => {
                out.extend_from_slice(&[b'\\', b]);
            }
            b => out.push(b),
        }
    }
    Ok(string(out))
}

fn preg_grep(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let pattern = c.bytes(0).to_vec();
    let Some(regex) = compile(vm, c, &pattern) else {
        return Ok(Value::Bool(false));
    };
    vm.last_pcre_error = 0;
    let Value::Array(id) = c.args[1] else {
        return Ok(Value::Bool(false));
    };
    let invert = c.int(2, 0) & GREP_INVERT != 0;
    let mut out = PhpArray::new();
    for (key, v) in entries(vm, id) {
        let subject = text(vm, c, &v)?;
        vm.spend(c.frames, ELEMENT)?;
        match Matches::new(vm, &regex, &subject, 0).next() {
            Ok(found) => {
                if found.is_some() != invert {
                    out.insert(key, keep(vm, &v));
                }
            }
            Err(code) => {
                vm.after_wait(c.frames)?;
                vm.last_pcre_error = code;
                break;
            }
        }
    }
    Ok(array_value(vm, out))
}
