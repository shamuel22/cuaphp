//! String functions of `ext-standard`.

use std::cmp::Ordering;

use crate::budget::{ELEMENT, WORK_INTERVAL};
use crate::ext_array::natural_cmp;
use crate::heap::{ArrayKey, PhpArray};
use crate::html_entities::HTML401;
use crate::native::{
    Call, Fail, MAX_NESTING, NativeDecl, NativeResult, TOO_NESTED, array_value, string,
};
use crate::search::{find, find_last};
use crate::value::Value;
use crate::vm::{E_DEPRECATED, Vm};

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("substr(string $string, int $offset, ?int $length = null)", substr),
    ("strpos(string $haystack, string $needle, int $offset = 0)", |vm, c| position(vm, c, false, false)),
    ("strncmp(string $string1, string $string2, int $length)", |vm, c| compare_start(vm, c, false)),
    ("strncasecmp(string $string1, string $string2, int $length)", |vm, c| compare_start(vm, c, true)),
    ("trim(string $string, string $characters = \" \\n\\r\\t\\v\\x00\")", |_, c| Ok(trimmed(c, true, true))),
    ("ltrim(string $string, string $characters = \" \\n\\r\\t\\v\\x00\")", |_, c| Ok(trimmed(c, true, false))),
    ("rtrim(string $string, string $characters = \" \\n\\r\\t\\v\\x00\")", |_, c| Ok(trimmed(c, false, true))),
    ("chop(string $string, string $characters = \" \\n\\r\\t\\v\\x00\")", |_, c| Ok(trimmed(c, false, true))),
    ("str_repeat(string $string, int $times)", str_repeat),
    ("ord(string $character)", ord),
    ("chr(int $codepoint)", chr),
    ("hex2bin(string $string)", hex2bin),
    ("base64_decode(string $string, bool $strict = false)", |_, c| {
        Ok(from_base64(c.bytes(0), c.boolean(1, false)).map_or(Value::Bool(false), Value::bytes))
    }),
    ("dirname(string $path, int $levels = 1)", dirname),
    ("strval(mixed $value)", strval),
    ("number_format(int|float $num, int $decimals = 0, ?string $decimal_separator = \".\", ?string $thousands_separator = \",\")", number_format),
    ("str_ireplace(array|string $search, array|string $replace, array|string $subject, mixed &$count = null)", |vm, c| replace(vm, c, true)),
    ("str_replace(array|string $search, array|string $replace, array|string $subject, mixed &$count = null)", |vm, c| replace(vm, c, false)),
    ("ucfirst(string $string)", |_, c| Ok(first_byte(c, u8::to_ascii_uppercase))),
    ("lcfirst(string $string)", |_, c| Ok(first_byte(c, u8::to_ascii_lowercase))),
    ("ucwords(string $string, string $separators = \" \\t\\r\\n\\f\\v\")", ucwords),
    ("strrev(string $string)", |_, c| Ok(string(c.bytes(0).iter().rev().copied().collect::<Vec<u8>>()))),
    ("str_pad(string $string, int $length, string $pad_string = \" \", int $pad_type = STR_PAD_RIGHT)", str_pad),
    ("str_split(string $string, int $length = 1)", str_split),
    ("strtr(string $string, array|string $from, ?string $to = null)", strtr),
    ("strstr(string $haystack, string $needle, bool $before_needle = false)", |_, c| Ok(strstr(c, false))),
    ("strchr(string $haystack, string $needle, bool $before_needle = false)", |_, c| Ok(strstr(c, false))),
    ("stristr(string $haystack, string $needle, bool $before_needle = false)", |_, c| Ok(strstr(c, true))),
    ("strrchr(string $haystack, string $needle, bool $before_needle = false)", strrchr),
    ("stripos(string $haystack, string $needle, int $offset = 0)", |vm, c| position(vm, c, true, false)),
    ("strrpos(string $haystack, string $needle, int $offset = 0)", |vm, c| position(vm, c, false, true)),
    ("strripos(string $haystack, string $needle, int $offset = 0)", |vm, c| position(vm, c, true, true)),
    ("substr_count(string $haystack, string $needle, int $offset = 0, ?int $length = null)", substr_count),
    ("substr_replace(array|string $string, array|string $replace, array|int $offset, array|int|null $length = null)", substr_replace),
    ("substr_compare(string $haystack, string $needle, int $offset, ?int $length = null, bool $case_insensitive = false)", substr_compare),
    ("strcmp(string $string1, string $string2)", |_, c| Ok(ordering(c.bytes(0).cmp(c.bytes(1))))),
    ("strcoll(string $string1, string $string2)", |_, c| Ok(ordering(c.bytes(0).cmp(c.bytes(1))))),
    ("strcasecmp(string $string1, string $string2)", |_, c| Ok(caseless(c.bytes(0), c.bytes(1)))),
    ("strnatcmp(string $string1, string $string2)", |_, c| Ok(ordering(natural_cmp(c.bytes(0), c.bytes(1), false)))),
    ("strnatcasecmp(string $string1, string $string2)", |_, c| Ok(ordering(natural_cmp(c.bytes(0), c.bytes(1), true)))),
    ("wordwrap(string $string, int $width = 75, string $break = \"\\n\", bool $cut_long_words = false)", wordwrap),
    ("nl2br(string $string, bool $use_xhtml = true)", nl2br),
    ("strip_tags(string $string, array|string|null $allowed_tags = null)", strip_tags),
    ("addslashes(string $string)", |_, c| Ok(string(add_slashes(c.bytes(0))))),
    ("stripslashes(string $string)", stripslashes),
    ("addcslashes(string $string, string $characters)", addcslashes),
    ("stripcslashes(string $string)", |_, c| Ok(string(strip_c_slashes(c.bytes(0))))),
    ("quotemeta(string $string)", |_, c| Ok(string(escape(c.bytes(0), b".\\+*?[^]$()")))),
    ("chunk_split(string $string, int $length = 76, string $separator = \"\\r\\n\")", chunk_split),
    ("similar_text(string $string1, string $string2, mixed &$percent = null)", similar_text),
    ("levenshtein(string $string1, string $string2, int $insertion_cost = 1, int $replacement_cost = 1, int $deletion_cost = 1)", levenshtein),
    ("soundex(string $string)", soundex),
    ("str_word_count(string $string, int $format = 0, ?string $characters = null)", str_word_count),
    ("strspn(string $string, string $characters, int $offset = 0, ?int $length = null)", |_, c| Ok(span(c, true))),
    ("strcspn(string $string, string $characters, int $offset = 0, ?int $length = null)", |_, c| Ok(span(c, false))),
    ("strpbrk(string $string, string $characters)", strpbrk),
    ("strtok(string $string, ?string $token = null)", strtok),
    ("str_rot13(string $string)", |_, c| Ok(string(c.bytes(0).iter().map(|&b| rot13(b)).collect::<Vec<u8>>()))),
    ("str_shuffle(string $string)", |vm, c| {
        let mut bytes = c.bytes(0).to_vec();
        for left in (1..bytes.len()).rev() {
            bytes.swap(left, vm.random.range(0, left as i64) as usize);
        }
        Ok(string(bytes))
    }),
    ("count_chars(string $string, int $mode = 0)", count_chars),
    ("htmlspecialchars(string $string, int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401, ?string $encoding = null, bool $double_encode = true)", |vm, c| encode_html(vm, c, false)),
    ("htmlentities(string $string, int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401, ?string $encoding = null, bool $double_encode = true)", |vm, c| encode_html(vm, c, true)),
    ("htmlspecialchars_decode(string $string, int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401)", |_, c| Ok(decode_html(c, false))),
    ("html_entity_decode(string $string, int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401, ?string $encoding = null)", |_, c| Ok(decode_html(c, true))),
    ("get_html_translation_table(int $table = HTML_SPECIALCHARS, int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401, string $encoding = \"UTF-8\")", translation_table),
    ("urlencode(string $string)", |_, c| Ok(string(url_encode(c.bytes(0), false)))),
    ("rawurlencode(string $string)", |_, c| Ok(string(url_encode(c.bytes(0), true)))),
    ("urldecode(string $string)", |_, c| Ok(string(url_decode(c.bytes(0), true)))),
    ("rawurldecode(string $string)", |_, c| Ok(string(url_decode(c.bytes(0), false)))),
    ("parse_url(string $url, int $component = -1)", parse_url),
    ("http_build_query(array|object $data, string $numeric_prefix = \"\", ?string $arg_separator = null, int $encoding_type = PHP_QUERY_RFC1738)", http_build_query),
    ("parse_str(string $string, mixed &$result)", parse_str),
    ("str_getcsv(string $string, string $separator = \",\", string $enclosure = \"\\\"\", string $escape = \"\\\\\")", str_getcsv),
    ("uniqid(string $prefix = \"\", bool $more_entropy = false)", uniqid),
    ("md5_file(string $filename, bool $binary = false)", |vm, c| file_digest(vm, c, "md5")),
    ("sha1_file(string $filename, bool $binary = false)", |vm, c| file_digest(vm, c, "sha1")),
    ("utf8_encode(string $string)", |vm, c| {
        c.raise(vm, E_DEPRECATED, "Function utf8_encode() is deprecated since 8.2, visit the php.net documentation for various alternatives".into());
        Ok(string(c.bytes(0).iter().map(|&b| b as char).collect::<String>()))
    }),
    ("utf8_decode(string $string)", |vm, c| {
        c.raise(vm, E_DEPRECATED, "Function utf8_decode() is deprecated since 8.2, visit the php.net documentation for various alternatives".into());
        Ok(string(c.text(0).chars().map(|ch| u8::try_from(u32::from(ch)).unwrap_or(b'?')).collect::<Vec<u8>>()))
    }),
    ("str_increment(string $string)", |vm, c| step_text(vm, c, true)),
    ("str_decrement(string $string)", |vm, c| step_text(vm, c, false)),
    ("ip2long(string $ip)", |_, c| Ok(c.text(0).parse::<std::net::Ipv4Addr>().map_or(Value::Bool(false), |ip| Value::Int(i64::from(u32::from(ip)))))),
    ("long2ip(int $ip)", |_, c| Ok(string(std::net::Ipv4Addr::from(c.int(0, 0) as u32).to_string()))),
];

fn parse_str(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.text(0);
    let max = usize::try_from(vm.ini.number("max_input_vars")).unwrap_or(0);
    let out = crate::http::parse_query_string(&text, max, &mut vm.heap);
    if text.split('&').filter(|p| !p.is_empty()).nth(max).is_some() {
        let msg = format!(
            "Input variables exceeded {max}. To increase the limit change max_input_vars in php.ini."
        );
        c.warn(vm, msg);
    }
    let out = array_value(vm, out);
    c.assign(vm, 1, out);
    Ok(Value::Null)
}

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
    if needle.is_empty() || needle.len() > text.len() {
        return text;
    }
    // Where to search, if that is not the text itself.
    let folded = fold.then(|| (text.to_ascii_lowercase(), needle.to_ascii_lowercase()));
    let (hay, needle) = folded
        .as_ref()
        .map_or((&text[..], needle), |(hay, needle)| (hay, needle));
    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0;
    while let Some(skip) = find(&hay[copied..], needle) {
        let out = out.get_or_insert_with(|| Vec::with_capacity(text.len()));
        out.extend_from_slice(&text[copied..copied + skip]);
        out.extend_from_slice(with);
        *count += 1;
        copied += skip + needle.len();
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
            vm.spend(c.frames, text.len() + ELEMENT)?;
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
            out.insert(key, Value::bytes(run(vm, c, text)?));
        }
        array_value(vm, out)
    } else {
        let Value::Bytes(text) = std::mem::replace(&mut c.args[2], Value::Null) else {
            unreachable!("coerced to string");
        };
        Value::bytes(run(vm, c, text.into_vec())?)
    };
    if c.has(3) {
        c.assign(vm, 3, Value::Int(count));
    }
    Ok(result)
}

// --- Case and layout ---

fn first_byte(c: &Call, f: fn(&u8) -> u8) -> Value {
    let mut text = c.bytes(0).to_vec();
    if let Some(b) = text.first_mut() {
        *b = f(b);
    }
    string(text)
}

/// Bytes a character list such as `a..z` names.
fn mask(list: &[u8]) -> [bool; 256] {
    let mut set = [false; 256];
    let mut i = 0;
    while i < list.len() {
        if list.get(i + 1..i + 3) == Some(b"..")
            && list.get(i + 3).is_some_and(|&end| end >= list[i])
        {
            for b in list[i]..=list[i + 3] {
                set[usize::from(b)] = true;
            }
            i += 4;
        } else {
            set[usize::from(list[i])] = true;
            i += 1;
        }
    }
    set
}

fn ucwords(_: &mut Vm, c: &mut Call) -> NativeResult {
    let separators = mask(if c.has(1) {
        c.bytes(1)
    } else {
        b" \t\r\n\x0c\x0b"
    });
    let mut text = c.bytes(0).to_vec();
    let mut start = true;
    for b in &mut text {
        if start {
            b.make_ascii_uppercase();
        }
        start = separators[usize::from(*b)];
    }
    Ok(string(text))
}

fn str_pad(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0).to_vec();
    let missing = usize::try_from(c.int(1, 0))
        .unwrap_or(0)
        .saturating_sub(text.len());
    if missing == 0 {
        return Ok(string(text));
    }
    let pad = if c.has(2) {
        c.bytes(2).to_vec()
    } else {
        b" ".to_vec()
    };
    if pad.is_empty() {
        return Err(c.value_error(vm, 2, "pad_string", "must not be empty"));
    }
    let (left, right) = match c.int(3, 1) {
        0 => (missing, 0),
        1 => (0, missing),
        2 => (missing / 2, missing - missing / 2),
        _ => {
            let what = "must be STR_PAD_LEFT, STR_PAD_RIGHT, or STR_PAD_BOTH";
            return Err(c.value_error(vm, 3, "pad_type", what));
        }
    };
    vm.reserve_memory(c.frames, text.len().saturating_add(missing))?;
    let mut out = Vec::with_capacity(text.len() + missing);
    out.extend(pad.iter().cycle().take(left));
    out.extend_from_slice(&text);
    out.extend(pad.iter().cycle().take(right));
    Ok(string(out))
}

fn str_split(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let size = c.int(1, 1);
    if size < 1 {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    }
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let parts = c.bytes(0).len().div_ceil(size);
    vm.reserve_memory(
        c.frames,
        parts.saturating_mul(size_of::<(ArrayKey, Value)>()),
    )?;
    let mut out = PhpArray::new();
    for part in c.bytes(0).chunks(size) {
        out.push(string(part));
    }
    Ok(array_value(vm, out))
}

fn strtr(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0).to_vec();
    let Value::Array(id) = c.args[1] else {
        if !c.given(2) {
            let msg = "strtr(): Argument #2 ($from) must be of type array, string given";
            return Err(c.throw(vm, b"TypeError", msg));
        }
        let mut map: [u8; 256] = std::array::from_fn(|i| i as u8);
        for (from, to) in c.bytes(1).iter().zip(c.bytes(2)) {
            map[usize::from(*from)] = *to;
        }
        return Ok(string(
            text.into_iter()
                .map(|b| map[usize::from(b)])
                .collect::<Vec<u8>>(),
        ));
    };
    if c.given(2) {
        let msg = "strtr(): Argument #2 ($from) must be of type string, array given";
        return Err(c.throw(vm, b"TypeError", msg));
    }
    let live = vm.heap.array(id).raw_entries().iter().flatten();
    let pairs: Vec<_> = live.cloned().collect();
    let mut map = std::collections::HashMap::new();
    let (mut shortest, mut longest) = (usize::MAX, 0);
    for (k, v) in pairs {
        let from = k.to_value().to_echo_bytes(&vm.heap);
        if from.is_empty() {
            c.warn(vm, "Ignoring replacement of empty string");
            continue;
        }
        shortest = shortest.min(from.len());
        longest = longest.max(from.len());
        let to = element(vm, c, &v)?;
        map.insert(from, to);
    }
    if map.is_empty() {
        return Ok(string(text));
    }
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    'scan: while at < text.len() {
        for n in (shortest..=longest.min(text.len() - at)).rev() {
            vm.spend(c.frames, n)?;
            if let Some(to) = map.get(&text[at..at + n]) {
                vm.reserve_memory(c.frames, out.len().saturating_add(to.len()))?;
                out.extend_from_slice(to);
                at += n;
                continue 'scan;
            }
        }
        out.push(text[at]);
        at += 1;
    }
    Ok(string(out))
}

// --- Searching ---

fn folded(b: &[u8], fold: bool) -> Vec<u8> {
    if fold {
        b.to_ascii_lowercase()
    } else {
        b.to_vec()
    }
}

fn strstr(c: &Call, fold: bool) -> Value {
    let text = c.bytes(0);
    match find(&folded(text, fold), &folded(c.bytes(1), fold)) {
        Some(i) if c.boolean(2, false) => string(&text[..i]),
        Some(i) => string(&text[i..]),
        None => Value::Bool(false),
    }
}

fn strrchr(_: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0);
    let needle = c.bytes(1).first().copied().unwrap_or(0);
    Ok(match text.iter().rposition(|&b| b == needle) {
        Some(i) if c.boolean(2, false) => string(&text[..i]),
        Some(i) => string(&text[i..]),
        None => Value::Bool(false),
    })
}

fn position(vm: &mut Vm, c: &mut Call, fold: bool, last: bool) -> NativeResult {
    let (text, needle) = (folded(c.bytes(0), fold), folded(c.bytes(1), fold));
    let (len, offset) = (text.len() as i64, c.int(2, 0));
    if offset > len || offset < -len {
        let what = "must be contained in argument #1 ($haystack)";
        return Err(c.value_error(vm, 2, "offset", what));
    }
    let found = if !last {
        let from = if offset < 0 { len + offset } else { offset } as usize;
        find(&text[from..], &needle).map(|i| i + from)
    } else if offset >= 0 {
        find_last(&text[offset as usize..], &needle).map(|i| i + offset as usize)
    } else {
        // A match may start at the offset at the latest.
        let end = (len + offset + needle.len() as i64).min(len) as usize;
        find_last(&text[..end], &needle)
    };
    Ok(found.map_or(Value::Bool(false), |i| Value::Int(i as i64)))
}

fn substr_count(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let needle = c.bytes(1).to_vec();
    if needle.is_empty() {
        return Err(c.value_error(vm, 1, "needle", "must not be empty"));
    }
    let text = c.bytes(0).to_vec();
    let len = text.len() as i64;
    let mut start = c.int(2, 0);
    if start < 0 {
        start += len;
    }
    if !(0..=len).contains(&start) {
        let what = "must be contained in argument #1 ($haystack)";
        return Err(c.value_error(vm, 2, "offset", what));
    }
    let mut size = len - start;
    if c.given(3) {
        size = c.int(3, 0);
        if size < 0 {
            size += len - start;
        }
        if !(0..=len - start).contains(&size) {
            let what = "must be contained in argument #1 ($haystack)";
            return Err(c.value_error(vm, 3, "length", what));
        }
    }
    let mut text = &text[start as usize..(start + size) as usize];
    let mut n = 0;
    while let Some(i) = find(text, &needle) {
        n += 1;
        text = &text[i + needle.len()..];
    }
    Ok(Value::Int(n))
}

fn substr_replace(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let list = |vm: &Vm, v: Option<&Value>| match v {
        Some(Value::Array(id)) => {
            let live = vm.heap.array(*id).raw_entries().iter().flatten();
            Some(live.map(|(_, v)| v.clone()).collect::<Vec<_>>())
        }
        _ => None,
    };
    let (with, offsets, lengths) = (
        list(vm, c.args.get(1)),
        list(vm, c.args.get(2)),
        list(vm, c.args.get(3)),
    );
    let one = |vm: &mut Vm, c: &mut Call, text: Vec<u8>, n: usize| -> Result<Vec<u8>, Fail> {
        let new = match &with {
            Some(items) => match items.get(n) {
                Some(v) => element(vm, c, v)?,
                None => Vec::new(),
            },
            None => c.bytes(1).to_vec(),
        };
        let pick = |vm: &Vm, items: &Option<Vec<Value>>, single: i64, missing: i64| match items {
            Some(items) => items.get(n).map_or(missing, |v| v.to_int(&vm.heap)),
            None => single,
        };
        let len = text.len() as i64;
        let offset = pick(vm, &offsets, c.int(2, 0), 0);
        let length = pick(vm, &lengths, c.int(3, len), len);
        let start = if offset < 0 {
            (len + offset).max(0)
        } else {
            offset.min(len)
        };
        let end = if length < 0 {
            (len + length).max(start)
        } else {
            start.saturating_add(length).min(len)
        };
        Ok([&text[..start as usize], &new, &text[end as usize..]].concat())
    };
    let Value::Array(id) = c.args[0] else {
        if offsets.is_some() != lengths.is_some() && c.given(3) {
            let msg = "substr_replace(): Argument #3 ($offset) and argument #4 ($length) must have the same type - int or array";
            return Err(c.throw(vm, b"TypeError", msg));
        }
        if offsets.is_some() {
            let msg = "substr_replace(): Argument #3 ($offset) cannot be an array when working on a single string";
            return Err(c.throw(vm, b"TypeError", msg));
        }
        let text = c.bytes(0).to_vec();
        return Ok(string(one(vm, c, text, 0)?));
    };
    let live = vm.heap.array(id).raw_entries().iter().flatten();
    let items: Vec<_> = live.cloned().collect();
    let mut out = PhpArray::new();
    for (n, (k, v)) in items.into_iter().enumerate() {
        let text = element(vm, c, &v)?;
        out.insert(k, string(one(vm, c, text, n)?));
    }
    Ok(array_value(vm, out))
}

fn ordering(o: Ordering) -> Value {
    Value::Int(o as i64)
}

fn caseless(a: &[u8], b: &[u8]) -> Value {
    ordering(a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
}

fn substr_compare(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (text, other) = (c.bytes(0), c.bytes(1));
    let len = text.len() as i64;
    let mut offset = c.int(2, 0);
    if offset < 0 {
        offset = (offset + len).max(0);
    }
    let size = c.int(3, 0);
    if c.given(3) && size == 0 {
        return Ok(Value::Int(0));
    }
    if size < 0 {
        return Err(c.value_error(vm, 3, "length", "must be greater than or equal to 0"));
    }
    if offset > len {
        let what = "must be contained in argument #1 ($main_str)";
        return Err(c.value_error(vm, 2, "offset", what));
    }
    let size = if c.given(3) {
        size as usize
    } else {
        usize::MAX
    };
    let fold = c.boolean(4, false);
    let a = &text[offset as usize..];
    let (a, b) = (&a[..a.len().min(size)], &other[..other.len().min(size)]);
    Ok(ordering(folded(a, fold).cmp(&folded(b, fold))))
}

fn span(c: &Call, inside: bool) -> Value {
    let mut set = [false; 256];
    for &b in c.bytes(1) {
        set[usize::from(b)] = true;
    }
    let text = c.bytes(0);
    let len = text.len() as i64;
    let offset = c.int(2, 0);
    let start = if offset < 0 {
        (len + offset).max(0)
    } else {
        offset.min(len)
    };
    let size = if c.given(3) { c.int(3, 0) } else { len };
    let end = if size < 0 {
        (len + size).max(start)
    } else {
        start.saturating_add(size).min(len)
    };
    let part = &text[start as usize..end as usize];
    Value::Int(
        part.iter()
            .take_while(|&&b| set[usize::from(b)] == inside)
            .count() as i64,
    )
}

fn strpbrk(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let set = c.bytes(1);
    if set.is_empty() {
        return Err(c.value_error(vm, 1, "characters", "must be a non-empty string"));
    }
    let text = c.bytes(0);
    let found = text.iter().position(|b| set.contains(b));
    Ok(found.map_or(Value::Bool(false), |i| string(&text[i..])))
}

fn strtok(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let separators = if c.given(1) {
        vm.strtok = Some((c.bytes(0).to_vec(), 0));
        c.bytes(1).to_vec()
    } else {
        c.bytes(0).to_vec()
    };
    let Some((text, at)) = &mut vm.strtok else {
        c.warn(
            vm,
            "Both arguments must be provided when starting tokenization",
        );
        return Ok(Value::Bool(false));
    };
    let is_separator = |b: &u8| separators.contains(b);
    let skipped = text[*at..].iter().take_while(|b| is_separator(b)).count();
    let start = *at + skipped;
    if start >= text.len() {
        vm.strtok = None;
        return Ok(Value::Bool(false));
    }
    let size = text[start..]
        .iter()
        .take_while(|b| !is_separator(b))
        .count();
    let token = text[start..start + size].to_vec();
    *at = (start + size + 1).min(text.len());
    Ok(string(token))
}

// --- Transforming ---

fn wordwrap(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0).to_vec();
    let width = c.int(1, 75);
    let brk = if c.has(2) {
        c.bytes(2).to_vec()
    } else {
        b"\n".to_vec()
    };
    let cut = c.boolean(3, false);
    if text.is_empty() {
        return Ok(string(text));
    }
    if brk.is_empty() {
        return Err(c.value_error(vm, 2, "break", "must not be empty"));
    }
    if width == 0 && cut {
        let msg = "wordwrap(): Argument #4 ($cut_long_words) cannot be true when argument #2 ($width) is 0";
        return Err(c.throw(vm, b"ValueError", msg));
    }
    let width = usize::try_from(width).unwrap_or(0);
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_slice();
    while !rest.is_empty() {
        // Up to the next break that is already there.
        let own = find(rest, &brk);
        let mut line = &rest[..own.unwrap_or(rest.len())];
        while line.len() > width {
            let is_space = |i: &usize| line[*i] == b' ';
            let (end, next) = match (1..=width).rev().find(is_space) {
                Some(space) => (space, space + 1),
                None if cut => (width, width),
                None => match (width..line.len()).find(is_space) {
                    Some(space) => (space, space + 1),
                    None => break,
                },
            };
            vm.reserve_memory(c.frames, out.len() + end + brk.len())?;
            out.extend_from_slice(&line[..end]);
            out.extend_from_slice(&brk);
            line = &line[next..];
        }
        out.extend_from_slice(line);
        rest = match own {
            Some(at) => {
                out.extend_from_slice(&brk);
                &rest[at + brk.len()..]
            }
            None => &[],
        };
    }
    Ok(string(out))
}

fn nl2br(_: &mut Vm, c: &mut Call) -> NativeResult {
    let tag: &[u8] = if c.boolean(1, true) {
        b"<br />"
    } else {
        b"<br>"
    };
    let text = c.bytes(0);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        i += 1;
        if b != b'\n' && b != b'\r' {
            out.push(b);
            continue;
        }
        out.extend_from_slice(tag);
        out.push(b);
        if let Some(&n) = text.get(i)
            && matches!(n, b'\n' | b'\r')
            && n != b
        {
            out.push(n);
            i += 1;
        }
    }
    Ok(string(out))
}

/// Whether a kept tag, `<A href="x">` or `</a>`, is on the list `<a><b>`.
fn is_allowed_tag(tag: &[u8], allowed: &[u8]) -> bool {
    let mut name = vec![b'<'];
    for (i, &b) in tag.iter().enumerate().skip(1) {
        match b {
            b'>' => break,
            b' ' | b'\t'..=b'\r' if name.len() > 1 => break,
            b' ' | b'\t'..=b'\r' | b'<' => {}
            // The slash of `</a>` and `<a/>`.
            b'/' if tag[i - 1] == b'<' || tag.get(i + 1) == Some(&b'>') => {}
            b => name.push(b.to_ascii_lowercase()),
        }
    }
    name.push(b'>');
    find(allowed, &name).is_some()
}

/// Where [`strip_markup`] is.
#[derive(Clone, Copy, PartialEq)]
enum Markup {
    Text,
    Tag,
    /// `<? ... ?>`
    Code,
    /// `<! ... >`
    Declaration,
    /// `<!-- ... -->`
    Comment,
}

/// `text` without tags, except for the allowed ones. This follows PHP's scanner step by step, in
/// particular in what it leaves out of the tags it keeps: `<` and `>` within quotes or nested in
/// the tag, which a browser would take for the end of the tag or the start of another.
fn strip_markup(text: &[u8], allowed: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut tag = Vec::new();
    let mut state = Markup::Text;
    let (mut depth, mut brackets) = (0usize, 0i64);
    // The quote the scanner is within, and the last character of note in code.
    let (mut quote, mut last) = (None, 0u8);
    let mut xml = false;
    for (i, &b) in text.iter().enumerate() {
        let before = |n: usize| i.checked_sub(n).map_or(0, |at| text[at]);
        let precedes = |word: &[u8]| {
            let start = i.checked_sub(word.len());
            start.is_some_and(|at| text[at..i].eq_ignore_ascii_case(word))
        };
        let toggle = |quote: Option<u8>| match quote {
            None => Some(b),
            Some(q) if q == b => None,
            other => other,
        };
        let blank_next = matches!(text.get(i + 1), Some(b' ' | b'\t'..=b'\r'));
        match (state, b) {
            (Markup::Text, 0) => {}
            (Markup::Text, b'<') if !blank_next => {
                last = b'<';
                tag.clear();
                tag.push(b);
                state = Markup::Tag;
            }
            // Nested. A comment ends a tag, but leaves what is nested in it open.
            (Markup::Text | Markup::Tag | Markup::Code | Markup::Declaration, b'>')
                if depth > 0 =>
            {
                depth -= 1;
            }
            (Markup::Text, b) => out.push(b),
            (_, b'>') if quote.is_some() => {}
            (Markup::Tag, b'>') => {
                last = b'>';
                if xml && before(1) == b'-' {
                    continue;
                }
                (state, xml) = (Markup::Text, false);
                tag.push(b);
                if !allowed.is_empty() && is_allowed_tag(&tag, allowed) {
                    out.extend_from_slice(&tag);
                }
            }
            (Markup::Code, b'>') => {
                if brackets == 0 && last != b'"' && before(1) == b'?' {
                    state = Markup::Text;
                }
            }
            (Markup::Declaration, b'>') => state = Markup::Text,
            (Markup::Comment, b'>') => {
                if before(1) == b'-' && before(2) == b'-' {
                    state = Markup::Text;
                }
            }
            (Markup::Tag, 0) => {}
            (Markup::Tag, b'<') if quote.is_some() => {}
            (Markup::Tag, b'<') if !blank_next => depth += 1,
            (Markup::Tag, b'!') if before(1) == b'<' => {
                state = Markup::Declaration;
                last = b;
            }
            (Markup::Tag, b'?') if before(1) == b'<' => {
                state = Markup::Code;
                brackets = 0;
            }
            (Markup::Tag, b) => {
                if matches!(b, b'"' | b'\'') {
                    quote = toggle(quote);
                }
                tag.push(b);
            }
            (Markup::Code, b'(' | b')') if !matches!(last, b'"' | b'\'') => {
                last = b;
                brackets += if b == b'(' { 1 } else { -1 };
            }
            (Markup::Code, b'"' | b'\'') if before(1) != b'\\' => {
                if last == b {
                    last = 0;
                } else if last != b'\\' {
                    last = b;
                }
                quote = toggle(quote);
            }
            // Not at the start of the text, as in PHP.
            (Markup::Code, b'l' | b'L') if i > 4 && precedes(b"<?xm") => {
                state = Markup::Tag;
                xml = true;
            }
            (Markup::Declaration, b'"' | b'\'') if before(1) != b'\\' => quote = toggle(quote),
            (Markup::Declaration, b'-') if before(1) == b'-' && before(2) == b'!' => {
                state = Markup::Comment;
            }
            (Markup::Declaration, b'e' | b'E') if precedes(b"<!doctyp") => state = Markup::Tag,
            _ => {}
        }
    }
    out
}

fn strip_tags(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut allowed = Vec::new();
    match c.args.get(1).cloned() {
        Some(Value::Array(id)) => {
            let live = vm.heap.array(id).raw_entries().iter().flatten();
            let items: Vec<Value> = live.map(|(_, v)| v.clone()).collect();
            for v in &items {
                allowed.push(b'<');
                allowed.extend(element(vm, c, v)?);
                allowed.push(b'>');
            }
        }
        Some(Value::Bytes(list)) => allowed = list.into_vec(),
        _ => {}
    }
    allowed.make_ascii_lowercase();
    Ok(string(strip_markup(c.bytes(0), &allowed)))
}

fn escape(text: &[u8], special: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &b in text {
        if special.contains(&b) {
            out.push(b'\\');
        }
        out.push(b);
    }
    out
}

pub(crate) fn add_slashes(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &b in text {
        match b {
            0 => out.extend_from_slice(b"\\0"),
            b'\'' | b'"' | b'\\' => out.extend_from_slice(&[b'\\', b]),
            _ => out.push(b),
        }
    }
    out
}

fn stripslashes(_: &mut Vm, c: &mut Call) -> NativeResult {
    let mut out = Vec::new();
    let mut bytes = c.bytes(0).iter();
    while let Some(&b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
        } else if let Some(&next) = bytes.next() {
            out.push(if next == b'0' { 0 } else { next });
        }
    }
    Ok(string(out))
}

fn addcslashes(_: &mut Vm, c: &mut Call) -> NativeResult {
    let list = strip_c_slashes(c.bytes(1));
    let set = mask(&list);
    let mut out = Vec::new();
    for &b in c.bytes(0) {
        if !set[usize::from(b)] {
            out.push(b);
            continue;
        }
        out.push(b'\\');
        match b {
            b'\n' => out.push(b'n'),
            b'\t' => out.push(b't'),
            b'\r' => out.push(b'r'),
            7 => out.push(b'a'),
            11 => out.push(b'v'),
            8 => out.push(b'b'),
            12 => out.push(b'f'),
            32..=126 => out.push(b),
            _ => out.extend(format!("{b:03o}").into_bytes()),
        }
    }
    Ok(string(out))
}

fn strip_c_slashes(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        i += 1;
        if b != b'\\' || i == text.len() {
            out.push(b);
            continue;
        }
        let kind = text[i];
        i += 1;
        let digits = |from: usize, max: usize, base: u32| {
            let part = text[from..].iter().take(max);
            part.take_while(|b| (**b as char).is_digit(base)).count()
        };
        let number = |from: usize, n: usize, base: u32| {
            let digits = text[from..from + n].iter();
            digits.fold(0u32, |t, b| {
                t * base + (*b as char).to_digit(base).unwrap_or(0)
            }) as u8
        };
        match kind {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'v' => out.push(11),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'x' if digits(i, 2, 16) > 0 => {
                let n = digits(i, 2, 16);
                out.push(number(i, n, 16));
                i += n;
            }
            b'0'..=b'7' => {
                let n = digits(i - 1, 3, 8);
                out.push(number(i - 1, n, 8));
                i += n - 1;
            }
            other => out.push(other),
        }
    }
    out
}

fn chunk_split(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let size = c.int(1, 76);
    if size < 1 {
        return Err(c.value_error(vm, 1, "length", "must be greater than 0"));
    }
    let end = if c.has(2) {
        c.bytes(2).to_vec()
    } else {
        b"\r\n".to_vec()
    };
    let text = c.bytes(0);
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let parts = text.len().div_ceil(size).max(1);
    let total = text.len().saturating_add(parts.saturating_mul(end.len()));
    vm.reserve_memory(c.frames, total)?;
    let mut out = Vec::with_capacity(total);
    for part in c.bytes(0).chunks(size) {
        out.extend_from_slice(part);
        out.extend_from_slice(&end);
    }
    if out.is_empty() {
        out = end;
    }
    Ok(string(out))
}

fn rot13(b: u8) -> u8 {
    match b {
        b'a'..=b'z' => (b - b'a' + 13) % 26 + b'a',
        b'A'..=b'Z' => (b - b'A' + 13) % 26 + b'A',
        _ => b,
    }
}

fn step_text(vm: &mut Vm, c: &mut Call, up: bool) -> NativeResult {
    let mut text = c.bytes(0).to_vec();
    if text.is_empty() {
        return Err(c.value_error(vm, 0, "string", "must not be empty"));
    }
    if !text.iter().all(u8::is_ascii_alphanumeric) {
        let what = "must be composed only of alphanumeric ASCII characters";
        return Err(c.value_error(vm, 0, "string", what));
    }
    let out_of_range = |vm: &mut Vm, c: &Call| {
        let what = format!("\"{}\" is out of decrement range", c.text(0));
        Err(c.value_error(vm, 0, "string", &what))
    };
    if !up && text[0] == b'0' {
        return out_of_range(vm, c);
    }
    for i in (0..text.len()).rev() {
        let (low, high) = match text[i] {
            b'0'..=b'9' => (b'0', b'9'),
            b'a'..=b'z' => (b'a', b'z'),
            _ => (b'A', b'Z'),
        };
        if up {
            if text[i] != high {
                text[i] += 1;
                return Ok(string(text));
            }
            text[i] = low;
            if i == 0 {
                text.insert(0, if low == b'0' { b'1' } else { low });
            }
        } else {
            if text[i] != low {
                text[i] -= 1;
                break;
            }
            text[i] = high;
            if i == 0 {
                if text.len() == 1 {
                    return out_of_range(vm, c);
                }
                text.remove(0);
            }
        }
    }
    if !up && text.len() > 1 && text[0] == b'0' {
        text.remove(0);
    }
    Ok(string(text))
}

// --- Measuring ---

/// `spend` is told how many bytes were compared.
fn similar<E>(
    a: &[u8],
    b: &[u8],
    mut spend: impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    let mut total = 0;
    let mut work = vec![(a, b)];
    while let Some((a, b)) = work.pop() {
        let (mut best, mut at) = (0, (0, 0));
        for i in 0..a.len() {
            if a.len() - i <= best {
                break;
            }
            let mut compared = 0;
            for j in 0..b.len() {
                if b.len() - j <= best {
                    break;
                }
                let n = a[i..]
                    .iter()
                    .zip(&b[j..])
                    .take_while(|(x, y)| x == y)
                    .count();
                if n > best {
                    (best, at) = (n, (i, j));
                }
                compared += n + 1;
                if compared >= WORK_INTERVAL {
                    spend(std::mem::take(&mut compared))?;
                }
            }
            spend(compared)?;
        }
        if best > 0 {
            total += best;
            work.push((&a[..at.0], &b[..at.1]));
            work.push((&a[at.0 + best..], &b[at.1 + best..]));
        }
    }
    Ok(total)
}

fn similar_text(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (a, b) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    let n = similar(&a, &b, |bytes| vm.spend(c.frames, bytes))?;
    let all = a.len() + b.len();
    if c.has(2) {
        let percent = if all == 0 {
            0.0
        } else {
            n as f64 * 2.0 * 100.0 / all as f64
        };
        c.assign(vm, 2, Value::Float(percent));
    }
    Ok(Value::Int(n as i64))
}

fn levenshtein(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (a, b) = (c.bytes(0).to_vec(), c.bytes(1).to_vec());
    vm.reserve_memory(c.frames, b.len() * size_of::<i64>())?;
    let (insert, replace, delete) = (c.int(2, 1), c.int(3, 1), c.int(4, 1));
    let mut row: Vec<i64> = (0..=b.len() as i64)
        .map(|n| n.wrapping_mul(insert))
        .collect();
    for x in &a {
        vm.spend(c.frames, b.len() + 1)?;
        let mut diagonal = row[0];
        row[0] = row[0].wrapping_add(delete);
        for (j, y) in b.iter().enumerate() {
            let keep = diagonal.wrapping_add(if x == y { 0 } else { replace });
            diagonal = row[j + 1];
            row[j + 1] = keep
                .min(row[j + 1].wrapping_add(delete))
                .min(row[j].wrapping_add(insert));
        }
    }
    Ok(Value::Int(row[b.len()]))
}

fn soundex(_: &mut Vm, c: &mut Call) -> NativeResult {
    let code = |b: u8| match b {
        b'B' | b'F' | b'P' | b'V' => b'1',
        b'C' | b'G' | b'J' | b'K' | b'Q' | b'S' | b'X' | b'Z' => b'2',
        b'D' | b'T' => b'3',
        b'L' => b'4',
        b'M' | b'N' => b'5',
        b'R' => b'6',
        b'H' | b'W' => 0,
        _ => b'0',
    };
    let mut out = Vec::new();
    let mut last = 0;
    for b in c.bytes(0).iter().filter(|b| b.is_ascii_alphabetic()) {
        let b = b.to_ascii_uppercase();
        let this = code(b);
        if out.is_empty() {
            out.push(b);
            last = this;
        } else if this != 0 && this != last {
            last = this;
            if this != b'0' {
                out.push(this);
            }
        }
        if out.len() == 4 {
            break;
        }
    }
    if !out.is_empty() {
        out.resize(4, b'0');
    }
    Ok(string(out))
}

fn str_word_count(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let extra = mask(c.bytes(2));
    let format = c.int(1, 0);
    if !(0..=2).contains(&format) {
        return Err(c.value_error(vm, 1, "format", "must be a valid format value"));
    }
    let text = c.bytes(0);
    let mut start = 0;
    let mut end = text.len();
    if !extra[usize::from(b'\'')] && text.first() == Some(&b'\'') {
        start = 1;
    }
    if text.first() == Some(&b'-') && !extra[usize::from(b'-')] {
        start = 1;
    }
    if end > start && text[end - 1] == b'-' && !extra[usize::from(b'-')] {
        end -= 1;
    }
    let letter =
        |b: u8| b.is_ascii_alphabetic() || extra[usize::from(b)] || matches!(b, b'\'' | b'-');
    let mut words = 0;
    let mut out = PhpArray::new();
    let mut i = start;
    while i < end {
        let n = text[i..end].iter().take_while(|&&b| letter(b)).count();
        if n > 0 {
            words += 1;
            let word = &text[i..i + n];
            if format == 1 {
                out.push(string(word));
            } else if format == 2 {
                out.insert(ArrayKey::Int(i as i64), string(word));
            }
            vm.spend(c.frames, ELEMENT + n)?;
        }
        i += n + 1;
    }
    Ok(match format {
        0 => Value::Int(words),
        _ => array_value(vm, out),
    })
}

fn count_chars(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mode = c.int(1, 0);
    if !(0..=4).contains(&mode) {
        let what = "must be between 0 and 4 (inclusive)";
        return Err(c.value_error(vm, 1, "mode", what));
    }
    let mut counts = [0i64; 256];
    for &b in c.bytes(0) {
        counts[usize::from(b)] += 1;
    }
    if mode >= 3 {
        let used = (0..=255u8).filter(|&b| (counts[usize::from(b)] > 0) == (mode == 3));
        return Ok(string(used.collect::<Vec<u8>>()));
    }
    let mut out = PhpArray::new();
    for (b, &n) in counts.iter().enumerate() {
        if mode == 0 || (mode == 1) == (n > 0) {
            out.insert(ArrayKey::Int(b as i64), Value::Int(n));
        }
    }
    Ok(array_value(vm, out))
}

// --- HTML ---

const ENT_COMPAT: i64 = 2;
const ENT_SINGLE: i64 = 1;
const ENT_IGNORE: i64 = 4;
const ENT_SUBSTITUTE: i64 = 8;
const ENT_DEFAULT: i64 = 11;

fn single_quote(flags: i64) -> &'static str {
    // HTML 4.01 has no name for it.
    if flags & 0x30 == 0 { "#039" } else { "apos" }
}

fn html_name(ch: char, flags: i64, all: bool) -> Option<&'static str> {
    match ch {
        '&' => Some("amp"),
        '<' => Some("lt"),
        '>' => Some("gt"),
        '"' if flags & ENT_COMPAT != 0 => Some("quot"),
        '\'' if flags & ENT_SINGLE != 0 => Some(single_quote(flags)),
        _ if all => {
            let i = HTML401.binary_search_by_key(&ch, |(c, _)| *c).ok()?;
            Some(HTML401[i].1)
        }
        _ => None,
    }
}

/// Length of the character reference `text` starts with.
fn reference(text: &[u8]) -> Option<usize> {
    let end = text.iter().take(34).position(|&b| b == b';')?;
    let valid = match &text[1..end] {
        [b'#', b'x' | b'X', hex @ ..] => !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit),
        [b'#', digits @ ..] => !digits.is_empty() && digits.iter().all(u8::is_ascii_digit),
        name => !name.is_empty() && name.iter().all(u8::is_ascii_alphanumeric),
    };
    valid.then_some(end + 1)
}

fn encode_html(vm: &mut Vm, c: &mut Call, all: bool) -> NativeResult {
    let special = c.bytes(0).iter().filter(|b| b"&<>\"'".contains(b)).count();
    vm.reserve_memory(c.frames, c.bytes(0).len() + 5 * special)?;
    let flags = c.int(1, ENT_DEFAULT);
    let double = c.boolean(3, true);
    let single_byte = c.has(2)
        && matches!(
            c.text(2).to_ascii_lowercase().as_str(),
            "iso-8859-1" | "windows-1252" | "cp1252" | "latin1"
        );
    let text = c.bytes(0);
    let mut out = Vec::with_capacity(text.len() + text.len() / 8);
    let write = |out: &mut Vec<u8>, ch: char, raw: &[u8]| match html_name(ch, flags, all) {
        Some(name) => {
            out.push(b'&');
            out.extend_from_slice(name.as_bytes());
            out.push(b';');
        }
        None => out.extend_from_slice(raw),
    };
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        if b == b'&'
            && !double
            && let Some(n) = reference(&text[i..])
        {
            out.extend_from_slice(&text[i..i + n]);
            i += n;
            continue;
        }
        if b < 0x80 || single_byte {
            write(&mut out, b as char, &[b]);
            i += 1;
            continue;
        }
        let size = match b {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 1,
        };
        let whole = text
            .get(i..i + size)
            .and_then(|s| std::str::from_utf8(s).ok());
        match whole.and_then(|s| s.chars().next()) {
            Some(ch) => {
                write(&mut out, ch, &text[i..i + size]);
                i += size;
            }
            None if flags & ENT_SUBSTITUTE != 0 => {
                out.extend_from_slice("\u{fffd}".as_bytes());
                // One replacement for the longest prefix of a character.
                let error = std::str::from_utf8(&text[i..text.len().min(i + 4)]).err();
                i += error.and_then(|e| e.error_len()).unwrap_or(1).max(1);
            }
            None if flags & ENT_IGNORE != 0 => i += 1,
            None => return Ok(string("")),
        }
    }
    Ok(string(out))
}

fn decode_html(c: &Call, all: bool) -> Value {
    let flags = c.int(1, ENT_DEFAULT);
    let text = c.bytes(0);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] != b'&' {
            out.push(text[i]);
            i += 1;
            continue;
        }
        let Some(n) = reference(&text[i..]) else {
            out.push(b'&');
            i += 1;
            continue;
        };
        let name = &text[i + 1..i + n - 1];
        let ch = match name {
            [b'#', rest @ ..] => {
                let code =
                    std::str::from_utf8(rest)
                        .ok()
                        .and_then(|r| match r.strip_prefix(['x', 'X']) {
                            Some(hex) => u32::from_str_radix(hex, 16).ok(),
                            None => r.parse().ok(),
                        });
                // HTML 4.01 has no control characters but these.
                code.and_then(char::from_u32)
                    .filter(|&ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
                    .filter(|&ch| all || matches!(ch, '\'' | '"' | '<' | '>' | '&'))
            }
            b"amp" => Some('&'),
            b"lt" => Some('<'),
            b"gt" => Some('>'),
            b"quot" => Some('"'),
            b"apos" if flags & 0x30 != 0 => Some('\''),
            name if all => {
                let found = HTML401.iter().find(|(_, n)| n.as_bytes() == name);
                found.map(|(ch, _)| *ch)
            }
            _ => None,
        };
        let ch = ch.filter(|ch| match ch {
            '"' => flags & ENT_COMPAT != 0,
            '\'' => flags & ENT_SINGLE != 0,
            _ => true,
        });
        match ch {
            Some(ch) => out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
            None => out.extend_from_slice(&text[i..i + n]),
        }
        i += n;
    }
    string(out)
}

fn translation_table(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let all = c.int(0, 0) != 0;
    let flags = c.int(1, ENT_DEFAULT);
    let mut out = PhpArray::new();
    let basic = ['"', '&', '\'', '<', '>'].into_iter();
    let named = HTML401.iter().filter(|_| all).map(|(ch, _)| *ch);
    for ch in basic.chain(named) {
        if let Some(name) = html_name(ch, flags, all) {
            let key = ArrayKey::bytes(ch.to_string().into_bytes());
            out.insert(key, string(format!("&{name};")));
        }
    }
    Ok(array_value(vm, out))
}

// --- URLs ---

pub(crate) fn url_encode(text: &[u8], raw: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &b in text {
        match b {
            b if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') => out.push(b),
            b'~' if raw => out.push(b),
            b' ' if !raw => out.push(b'+'),
            _ => out.extend(format!("%{b:02X}").into_bytes()),
        }
    }
    out
}

fn url_decode(text: &[u8], plus: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%'
            && let (Some(high), Some(low)) = (hex(text.get(i + 1)), hex(text.get(i + 2)))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        out.push(if plus && text[i] == b'+' {
            b' '
        } else {
            text[i]
        });
        i += 1;
    }
    out
}

#[derive(Default)]
struct Url {
    scheme: Option<Vec<u8>>,
    host: Option<Vec<u8>>,
    port: Option<i64>,
    user: Option<Vec<u8>>,
    pass: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
    query: Option<Vec<u8>>,
    fragment: Option<Vec<u8>>,
}

/// The number of a port at the start of `text`, if it has 1 to 5 digits and then ends or `/` follows.
fn leading_port(text: &[u8]) -> Option<i64> {
    let end = text.iter().position(|&b| b == b'/').unwrap_or(text.len());
    let digits = &text[..end];
    if digits.is_empty() || digits.len() > 5 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// `[user[:password]@]host[:port]`; false if it is not valid.
fn split_authority(text: &[u8], url: &mut Url) -> bool {
    let mut host = text;
    if let Some(at) = text.iter().rposition(|&b| b == b'@') {
        let mut login = text[..at].splitn(2, |&b| b == b':');
        url.user = login.next().map(<[u8]>::to_vec);
        url.pass = login.next().map(<[u8]>::to_vec);
        host = &text[at + 1..];
    }
    let literal = host.starts_with(b"[") && host.ends_with(b"]");
    if !literal && let Some(colon) = host.iter().rposition(|&b| b == b':') {
        let port = &host[colon + 1..];
        host = &host[..colon];
        if !port.is_empty() {
            url.port = leading_port(port).filter(|p| *p <= 65535);
            if url.port.is_none() {
                return false;
            }
        }
    }
    url.host = Some(host.to_vec());
    !host.is_empty()
}

/// Splits what may be a URL, a URL without a scheme (`//host/path`), a host with a port, or a path.
fn split_url(text: &[u8]) -> Option<Url> {
    let mut url = Url::default();
    // What follows the scheme, and whether that begins with a host.
    let (mut rest, mut with_host) = match text.strip_prefix(b"//") {
        Some(rest) => (rest, true),
        None => (text, false),
    };
    let head = text
        .iter()
        .position(|b| matches!(b, b'?' | b'#'))
        .unwrap_or(text.len());
    let colon = text.iter().position(|&b| b == b':');
    if !with_host && let Some(colon) = colon {
        let (name, after) = (&text[..colon], &text[colon + 1..]);
        let is_scheme = !name.is_empty()
            && name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'));
        if colon < head && leading_port(after).is_some() {
            with_host = true;
        } else if is_scheme {
            url.scheme = Some(name.to_vec());
            rest = after;
            if after.is_empty() {
                return Some(url);
            }
            if let Some(after) = after.strip_prefix(b"//") {
                rest = after;
                with_host = true;
                // `file:///path` has no host; `file:///C:/path` is a Windows path.
                if name.eq_ignore_ascii_case(b"file") && after.starts_with(b"/") {
                    with_host = false;
                    if after.get(2) == Some(&b':') {
                        rest = &after[1..];
                    }
                }
            }
        } else if name.is_empty() && after.is_empty() {
            return None;
        }
    }
    if with_host {
        let end = rest
            .iter()
            .position(|b| matches!(b, b'/' | b'?' | b'#'))
            .unwrap_or(rest.len());
        if !split_authority(&rest[..end], &mut url) {
            return None;
        }
        rest = &rest[end..];
    }
    if let Some(i) = rest.iter().position(|&b| b == b'#') {
        url.fragment = Some(rest[i + 1..].to_vec());
        rest = &rest[..i];
    }
    if let Some(i) = rest.iter().position(|&b| b == b'?') {
        url.query = Some(rest[i + 1..].to_vec());
        rest = &rest[..i];
    }
    let nothing = url.host.is_none() && url.query.is_none() && url.fragment.is_none();
    if !rest.is_empty() || nothing {
        url.path = Some(rest.to_vec());
    }
    let parts = [&mut url.scheme, &mut url.host, &mut url.user, &mut url.pass];
    let more = [&mut url.path, &mut url.query, &mut url.fragment];
    for part in parts.into_iter().chain(more).flatten() {
        for b in part.iter_mut().filter(|b| b.is_ascii_control()) {
            *b = b'_';
        }
    }
    Some(url)
}

fn parse_url(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let component = c.int(1, -1);
    let Some(url) = split_url(c.bytes(0)) else {
        return Ok(Value::Bool(false));
    };
    let port = url.port.map(Value::Int);
    let text = |b: Option<Vec<u8>>| b.map(Value::bytes);
    let parts = [
        ("scheme", text(url.scheme)),
        ("host", text(url.host)),
        ("port", port),
        ("user", text(url.user)),
        ("pass", text(url.pass)),
        ("path", text(url.path)),
        ("query", text(url.query)),
        ("fragment", text(url.fragment)),
    ];
    if component == -1 {
        let mut out = PhpArray::new();
        for (name, v) in parts {
            if let Some(v) = v {
                out.insert(ArrayKey::Bytes(name.into()), v);
            }
        }
        return Ok(array_value(vm, out));
    }
    let found = usize::try_from(component)
        .ok()
        .and_then(|i| parts.into_iter().nth(i));
    match found {
        Some((_, v)) => Ok(v.unwrap_or(Value::Null)),
        None => {
            let what = "must be a valid URL component identifier, ";
            let what = format!("{what}{component} given");
            Err(c.value_error(vm, 1, "component", &what))
        }
    }
}

fn http_build_query(vm: &mut Vm, c: &mut Call) -> NativeResult {
    struct Query<'a> {
        raw: bool,
        separator: &'a [u8],
        out: Vec<u8>,
        /// Arrays and objects around the current element.
        path: Vec<Value>,
        seen: u32,
    }
    fn add(
        vm: &mut Vm,
        c: &mut Call,
        prefix: Option<&[u8]>,
        v: &Value,
        q: &mut Query,
    ) -> Result<(), Fail> {
        let v = vm.heap.deref_value(v).clone();
        if q.path.contains(&v) {
            return Ok(());
        }
        if q.path.len() >= MAX_NESTING {
            return Err(c.throw(vm, b"Error", TOO_NESTED));
        }
        q.path.push(v.clone());
        let added = members(vm, c, prefix, v, q);
        q.path.pop();
        added
    }
    fn members(
        vm: &mut Vm,
        c: &mut Call,
        prefix: Option<&[u8]>,
        v: Value,
        q: &mut Query,
    ) -> Result<(), Fail> {
        let entries: Vec<_> = match v {
            Value::Array(id) => vm
                .heap
                .array(id)
                .raw_entries()
                .iter()
                .flatten()
                .cloned()
                .collect(),
            Value::Object(_) => {
                let object = vm.heap.clone_deref(&v);
                let props = c.invoke(vm, &string("get_object_vars"), vec![object])?;
                let list = match props {
                    Value::Array(id) => vm
                        .heap
                        .array(id)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .cloned()
                        .collect(),
                    _ => Vec::new(),
                };
                let result = list
                    .iter()
                    .try_for_each(|(k, v)| pair(vm, c, prefix, k, v, q));
                vm.heap.release_value(&props);
                return result;
            }
            _ => return Ok(()),
        };
        entries
            .iter()
            .try_for_each(|(k, v)| pair(vm, c, prefix, k, v, q))
    }
    fn pair(
        vm: &mut Vm,
        c: &mut Call,
        prefix: Option<&[u8]>,
        k: &ArrayKey,
        v: &Value,
        q: &mut Query,
    ) -> Result<(), Fail> {
        vm.reserve_memory(c.frames, prefix.map_or(0, <[u8]>::len) + 4096)?;
        q.seen = q.seen.wrapping_add(1);
        if q.seen.is_multiple_of(1024) {
            vm.after_wait(c.frames)?;
        }
        let key = k.to_value().to_echo_bytes(&vm.heap);
        let mut name = match (prefix, k) {
            (None, ArrayKey::Int(_)) => c.bytes(1).to_vec(),
            _ => Vec::new(),
        };
        match prefix {
            Some(p) => {
                name.extend_from_slice(p);
                name.extend_from_slice(b"%5B");
                name.extend(url_encode(&key, q.raw));
                name.extend_from_slice(b"%5D");
            }
            None => name.extend(url_encode(&key, q.raw)),
        }
        let text = match vm.heap.deref_value(v) {
            Value::Null | Value::Undefined | Value::Resource(_) => return Ok(()),
            Value::Bool(b) => vec![b'0' + u8::from(*b)],
            v if v.is_heap_handle() => {
                return add(vm, c, Some(&name), &v.clone(), q);
            }
            v => v.to_echo_bytes(&vm.heap),
        };
        if !q.out.is_empty() {
            q.out.extend_from_slice(q.separator);
        }
        q.out.extend(name);
        q.out.push(b'=');
        q.out.extend(url_encode(&text, q.raw));
        Ok(())
    }
    let sep = if c.given(2) {
        c.bytes(2).to_vec()
    } else {
        b"&".to_vec()
    };
    let raw = c.int(3, 1) == 2;
    let mut query = Query {
        raw,
        separator: &sep,
        out: Vec::new(),
        path: Vec::new(),
        seen: 0,
    };
    let data = c.args[0].clone();
    add(vm, c, None, &data, &mut query)?;
    Ok(string(query.out))
}

// --- Records and digests ---

/// Array of the fields of one CSV record.
pub(crate) fn csv_record(
    vm: &mut Vm,
    c: &Call,
    text: &[u8],
    sep: u8,
    quote: u8,
    escape: Option<u8>,
) -> NativeResult {
    let mut end = text.len();
    if text[..end].ends_with(b"\n") {
        end -= 1;
    }
    if text[..end].ends_with(b"\r") {
        end -= 1;
    }
    let (body, _) = text.split_at(end);
    let mut fields = PhpArray::new();
    let mut i = 0;
    loop {
        let blank = body[i..]
            .iter()
            .take_while(|&&b| b != sep && matches!(b, b' ' | b'\t'))
            .count();
        let mut field = Vec::new();
        if body.get(i + blank) == Some(&quote) {
            i += blank + 1;
            let mut closed = false;
            while i < body.len() {
                let b = body[i];
                if Some(b) == escape && b != quote && body.get(i + 1) == Some(&quote) {
                    field.extend_from_slice(&[b, quote]);
                    i += 2;
                } else if b == quote {
                    if body.get(i + 1) == Some(&quote) {
                        field.push(quote);
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    field.push(b);
                    i += 1;
                }
            }
            if !closed {
                field.extend_from_slice(&text[end..]);
            }
            // What follows the closing quote belongs to the field as it is.
            let tail = body[i..].iter().take_while(|&&b| b != sep).count();
            field.extend_from_slice(&body[i..i + tail]);
            i += tail;
        } else {
            let n = body[i..].iter().take_while(|&&b| b != sep).count();
            field.extend_from_slice(&body[i..i + n]);
            i += n;
        }
        vm.spend(c.frames, ELEMENT + field.len())?;
        fields.push(Value::bytes(field));
        if i >= body.len() {
            return Ok(array_value(vm, fields));
        }
        i += 1;
    }
}

/// The separator, enclosure and escape arguments of the CSV functions, from argument `at`.
pub(crate) fn csv_options(
    vm: &mut Vm,
    c: &mut Call,
    at: usize,
) -> Result<(u8, u8, Option<u8>), Fail> {
    let mut one = |c: &mut Call, i: usize, name: &str, default: u8| {
        if !c.has(i) {
            return Ok(default);
        }
        match c.bytes(i) {
            [b] => Ok(*b),
            _ => Err(c.value_error(vm, i, name, "must be a single character")),
        }
    };
    let sep = one(c, at, "separator", b',')?;
    let quote = one(c, at + 1, "enclosure", b'"')?;
    let escape = match c.has(at + 2) {
        false => {
            let msg = format!(
                "{}(): the $escape parameter must be provided as its default value will change",
                c.name
            );
            c.raise(vm, E_DEPRECATED, msg);
            Some(b'\\')
        }
        true => match c.bytes(at + 2) {
            [] => None,
            [b] => Some(*b),
            _ => {
                return Err(c.value_error(
                    vm,
                    at + 2,
                    "escape",
                    "must be empty or a single character",
                ));
            }
        },
    };
    Ok((sep, quote, escape))
}

fn str_getcsv(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (sep, quote, escape) = csv_options(vm, c, 1)?;
    if matches!(c.bytes(0), b"" | b"\n" | b"\r" | b"\r\n") {
        let mut out = PhpArray::new();
        out.push(Value::Null);
        return Ok(array_value(vm, out));
    }
    csv_record(vm, c, c.bytes(0), sep, quote, escape)
}

fn uniqid(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap_or_default();
    let mut out = c.bytes(0).to_vec();
    // Two calls within a microsecond must differ.
    let micros = (now.as_micros() as u64).max(vm.last_uniqid + 1);
    vm.last_uniqid = micros;
    out.extend(format!("{:08x}{:05x}", micros / 1_000_000, micros % 1_000_000).into_bytes());
    if c.boolean(1, false) {
        let extra = f64::from(vm.random.next()) / 4_294_967_296.0 * 10.0;
        out.extend(format!("{extra:.8}").into_bytes());
    }
    Ok(string(out))
}

fn file_digest(vm: &mut Vm, c: &mut Call, algo: &str) -> NativeResult {
    let binary = c.boolean(1, false);
    let args = vec![string(algo), c.args[0].clone(), Value::Bool(binary)];
    c.invoke(vm, &string("hash_file"), args)
}

// --- Parts of strings, characters, and simple encodings ---

fn substr(_: &mut Vm, c: &mut Call) -> NativeResult {
    let len = c.bytes(0).len();
    let length = c.given(2).then(|| c.int(2, 0));
    let (start, end) = crate::ext_array::part(len, c.int(1, 0), length);
    // The whole string can be handed back without copying it.
    if (start, end) == (0, len) {
        return Ok(std::mem::replace(&mut c.args[0], Value::Null));
    }
    Ok(string(&c.bytes(0)[start..end]))
}

fn compare_start(vm: &mut Vm, c: &mut Call, fold: bool) -> NativeResult {
    let Ok(n) = usize::try_from(c.int(2, 0)) else {
        let what = "must be greater than or equal to 0";
        return Err(c.value_error(vm, 2, "length", what));
    };
    let (a, b) = (c.bytes(0), c.bytes(1));
    let (a, b) = (&a[..a.len().min(n)], &b[..b.len().min(n)]);
    Ok(if fold {
        caseless(a, b)
    } else {
        ordering(a.cmp(b))
    })
}

fn trimmed(c: &Call, left: bool, right: bool) -> Value {
    let set = mask(if c.has(1) {
        c.bytes(1)
    } else {
        b" \n\r\t\x0b\0"
    });
    let mut text = c.bytes(0);
    while let [first, rest @ ..] = text
        && left
        && set[usize::from(*first)]
    {
        text = rest;
    }
    while let [rest @ .., last] = text
        && right
        && set[usize::from(*last)]
    {
        text = rest;
    }
    string(text)
}

fn str_repeat(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let Ok(times) = usize::try_from(c.int(1, 0)) else {
        let what = "must be greater than or equal to 0";
        return Err(c.value_error(vm, 1, "times", what));
    };
    let len = c.bytes(0).len().saturating_mul(times);
    vm.reserve_memory(c.frames, len)?;
    if len > crate::stdlib::MAX_UNLIMITED_STRING {
        // Without a memory limit.
        return Err(vm
            .limit_error(c.frames, crate::budget::LimitKind::Memory, len)
            .into());
    }
    Ok(string(c.bytes(0).repeat(times)))
}

fn ord(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let advice = match c.bytes(0).len() {
        1 => None,
        0 => Some("Providing an empty string is deprecated"),
        _ => Some(
            "Providing a string that is not one byte long is deprecated. Use ord($str[0]) instead",
        ),
    };
    if let Some(advice) = advice {
        c.raise(vm, E_DEPRECATED, format!("ord(): {advice}"));
    }
    Ok(Value::Int(c.bytes(0).first().map_or(0, |&b| b.into())))
}

fn chr(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let n = c.int(0, 0);
    if !(0..=255).contains(&n) {
        let msg = "chr(): Providing a value not in-between 0 and 255 is deprecated, this is because a byte value must be in the [0, 255] interval. The value used will be constrained using % 256";
        c.raise(vm, E_DEPRECATED, msg.to_string());
    }
    Ok(Value::Bytes(crate::value::PhpStr::from_byte(
        (n & 0xff) as u8,
    )))
}

fn hex2bin(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0);
    if !text.len().is_multiple_of(2) {
        c.warn(vm, "Hexadecimal input string must have an even length");
        return Ok(Value::Bool(false));
    }
    let digit = |b: u8| char::from(b).to_digit(16);
    let bytes: Option<Vec<u8>> = text
        .chunks_exact(2)
        .map(|pair| Some((digit(pair[0])? << 4 | digit(pair[1])?) as u8))
        .collect();
    match bytes {
        Some(bytes) => Ok(Value::bytes(bytes)),
        None => {
            c.warn(vm, "Input string must be hexadecimal string");
            Ok(Value::Bool(false))
        }
    }
}

/// `base64_decode()`. Characters outside the alphabet are skipped, or errors if `strict`.
pub(crate) fn from_base64(text: &[u8], strict: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut digits, mut padding, mut last) = (0usize, 0usize, 0u8);
    for &b in text {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ if strict => return None,
            _ => continue,
        };
        if strict && padding > 0 {
            return None;
        }
        match digits % 4 {
            1 => out.push(last << 2 | digit >> 4),
            2 => out.push(last << 4 | digit >> 2),
            3 => out.push(last << 6 | digit),
            _ => {}
        }
        last = digit;
        digits += 1;
    }
    let complete =
        digits % 4 != 1 && (padding == 0 || (padding <= 2 && (digits + padding).is_multiple_of(4)));
    (complete || !strict).then_some(out)
}

fn dirname(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let levels = c.int(1, 1);
    if levels < 1 {
        let what = "must be greater than or equal to 1";
        return Err(c.value_error(vm, 1, "levels", what));
    }
    let mut path = c.bytes(0);
    if path.is_empty() {
        return Ok(string(""));
    }
    let cut = |path: &[u8], slash: bool| {
        let end = path.iter().rposition(|&b| (b == b'/') != slash);
        end.map_or(0, |i| i + 1)
    };
    for _ in 0..levels {
        let before = path.len();
        let bare = &path[..cut(path, true)];
        if bare.is_empty() {
            return Ok(string("/"));
        }
        let parent = &bare[..cut(bare, false)];
        if parent.is_empty() {
            return Ok(string("."));
        }
        path = &parent[..cut(parent, true)];
        if path.is_empty() {
            return Ok(string("/"));
        }
        if path.len() == before {
            break;
        }
    }
    Ok(string(path))
}

fn strval(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let v = std::mem::replace(&mut c.args[0], Value::Null);
    Ok(Value::bytes(vm.stringify(c.frames, v, c.host)?))
}

fn number_format(vm: &mut Vm, c: &mut Call) -> NativeResult {
    use crate::ext_math::{Rounding, round_to};
    let n = c.args[0].to_float(&vm.heap);
    let places = c.int(1, 0).clamp(-i64::from(i32::MAX), i64::from(i32::MAX)) as i32;
    let shown = usize::try_from(places).unwrap_or(0);
    let rounded = match c.args[0] {
        // Not rounded through a float, which has fewer digits.
        Value::Int(i) if places >= 0 => i.unsigned_abs().to_string(),
        _ => {
            let f = round_to(n.abs(), places, Rounding::HalfUp);
            if !f.is_finite() {
                let sign = if n < 0.0 { "-" } else { "" };
                return Ok(string(format!(
                    "{sign}{}",
                    if f.is_nan() { "nan" } else { "inf" }
                )));
            }
            format!("{f:.*}", shown.min(500))
        }
    };
    vm.reserve_memory(c.frames, shown)?;
    let point = if c.given(2) { c.bytes(2) } else { b"." };
    let thousands = if c.given(3) { c.bytes(3) } else { b"," };
    let (whole, fraction) = rounded.split_once('.').unwrap_or((&rounded, ""));
    let mut out = Vec::with_capacity(rounded.len() * 2 + shown);
    if n < 0.0 && rounded.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        out.push(b'-');
    }
    for (i, d) in whole.bytes().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.extend_from_slice(thousands);
        }
        out.push(d);
    }
    if shown > 0 {
        out.extend_from_slice(point);
        out.extend_from_slice(fraction.as_bytes());
        out.resize(out.len() + shown - fraction.len(), b'0');
    }
    Ok(Value::bytes(out))
}
