//! Safe-Rust implementations of `ext-ctype`, `ext-mbstring`, `ext-filter`, `ext-tokenizer`,
//! `ext-zlib` (via `phpx-zlib`), `ext-fileinfo`, `ext-xml`/`DOMDocument`, output buffering
//! (`ob_*`), and core Composer/Laravel runtime helpers.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use phpx_zlib::{ZlibFormat, compress as zlib_compress, decompress as zlib_decompress};

use crate::bytecode::CallSpec;
use crate::heap::{ArrayKey, ObjectId, ObjectInstance, PhpArray, normalize_class_name};
use crate::host::{Diagnostic, Host};
use crate::source::SourceFile;
use crate::stdlib::BuiltinOutcome;
use crate::syntax::lexer::{TokenKind, lex};
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

pub const FILTER_VALIDATE_INT: i64 = 257;
pub const FILTER_VALIDATE_BOOLEAN: i64 = 258;
pub const FILTER_VALIDATE_FLOAT: i64 = 259;
pub const FILTER_VALIDATE_URL: i64 = 273;
pub const FILTER_VALIDATE_EMAIL: i64 = 274;
pub const FILTER_VALIDATE_IP: i64 = 275;
pub const FILTER_SANITIZE_SPECIAL_CHARS: i64 = 515;
pub const FILTER_SANITIZE_NUMBER_INT: i64 = 519;

impl Vm {
    pub(crate) fn try_invoke_text_and_misc_builtin(
        &mut self,
        lower: &[u8],
        spec: &CallSpec,
        frames: &mut Vec<CallFrame>,
        host: &mut dyn Host,
    ) -> Result<Option<BuiltinOutcome>, Diagnostic> {
        let arg_b = |this: &Self, i: usize| -> Vec<u8> {
            spec.args
                .get(i)
                .map(|a| frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&this.heap))
                .unwrap_or_default()
        };
        let arg_s = |this: &Self, i: usize| -> String {
            String::from_utf8_lossy(&arg_b(this, i)).into_owned()
        };
        let arg_i = |this: &Self, i: usize, def: i64| -> i64 {
            spec.args.get(i).map_or(def, |a| {
                frames.last().unwrap().regs[a.reg.0 as usize].to_int(&this.heap)
            })
        };

        match lower {
            // --- ext-ctype ---
            b"ctype_alnum" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_alphanumeric,
            ))))),
            b"ctype_alpha" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_alphabetic,
            ))))),
            b"ctype_cntrl" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_control,
            ))))),
            b"ctype_digit" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_digit,
            ))))),
            b"ctype_graph" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_graphic,
            ))))),
            b"ctype_lower" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_lowercase,
            ))))),
            b"ctype_print" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                |b| b.is_ascii_graphic() || *b == b' ',
            ))))),
            b"ctype_punct" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_punctuation,
            ))))),
            b"ctype_space" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_whitespace,
            ))))),
            b"ctype_upper" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_uppercase,
            ))))),
            b"ctype_xdigit" => Ok(Some(BuiltinOutcome::Value(Value::Bool(ctype_check(
                &arg_b(self, 0),
                u8::is_ascii_hexdigit,
            ))))),

            // --- ext-mbstring (UTF-8 aware) ---
            b"mb_strlen" => {
                let s = arg_s(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Int(
                    s.chars().count() as i64
                ))))
            }
            b"mb_strtolower" => {
                let s = arg_s(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    s.to_lowercase().into_bytes(),
                ))))
            }
            b"mb_strtoupper" => {
                let s = arg_s(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    s.to_uppercase().into_bytes(),
                ))))
            }
            b"mb_substr" => {
                let s = arg_s(self, 0);
                let chars: Vec<char> = s.chars().collect();
                let total = chars.len() as i64;
                let start_raw = arg_i(self, 1, 0);
                let start = if start_raw < 0 {
                    (total + start_raw).max(0) as usize
                } else {
                    (start_raw as usize).min(chars.len())
                };
                let end = if spec.args.len() > 2
                    && !matches!(
                        self.heap
                            .deref_value(&frames.last().unwrap().regs[spec.args[2].reg.0 as usize]),
                        Value::Null | Value::Undefined
                    ) {
                    let len = arg_i(self, 2, 0);
                    if len < 0 {
                        (total + len).max(start as i64) as usize
                    } else {
                        (start + len as usize).min(chars.len())
                    }
                } else {
                    chars.len()
                };
                let out: String = chars[start..end].iter().collect();
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out.into_bytes()))))
            }
            b"mb_strpos" | b"mb_stripos" => {
                let hay = arg_s(self, 0);
                let needle = arg_s(self, 1);
                let offset = arg_i(self, 2, 0).max(0) as usize;
                let (h, n) = if lower == b"mb_stripos" {
                    (hay.to_lowercase(), needle.to_lowercase())
                } else {
                    (hay, needle)
                };
                let h_chars: Vec<char> = h.chars().collect();
                let n_chars: Vec<char> = n.chars().collect();
                if n_chars.is_empty() {
                    return Ok(Some(BuiltinOutcome::Value(Value::Int(
                        offset.min(h_chars.len()) as i64,
                    ))));
                }
                let found = h_chars
                    .get(offset..)
                    .and_then(|sub| {
                        sub.windows(n_chars.len())
                            .position(|w| w == n_chars.as_slice())
                    })
                    .map(|p| (p + offset) as i64);
                Ok(Some(BuiltinOutcome::Value(
                    found.map_or(Value::Bool(false), Value::Int),
                )))
            }
            b"mb_strrpos" => {
                let hay = arg_s(self, 0);
                let needle = arg_s(self, 1);
                let h_chars: Vec<char> = hay.chars().collect();
                let n_chars: Vec<char> = needle.chars().collect();
                if n_chars.is_empty() {
                    return Ok(Some(BuiltinOutcome::Value(
                        Value::Int(h_chars.len() as i64),
                    )));
                }
                let found = h_chars
                    .windows(n_chars.len())
                    .rposition(|w| w == n_chars.as_slice())
                    .map(|p| p as i64);
                Ok(Some(BuiltinOutcome::Value(
                    found.map_or(Value::Bool(false), Value::Int),
                )))
            }
            b"mb_str_split" => {
                let s = arg_s(self, 0);
                let chunk_len = arg_i(self, 1, 1).max(1) as usize;
                let chars: Vec<char> = s.chars().collect();
                let mut arr = PhpArray::new();
                for ch in chars.chunks(chunk_len) {
                    let piece: String = ch.iter().collect();
                    arr.push(Value::Bytes(piece.into_bytes()));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                ))))
            }
            b"mb_check_encoding" => {
                let b = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bool(
                    std::str::from_utf8(&b).is_ok(),
                ))))
            }
            b"mb_detect_encoding" => {
                let b = arg_b(self, 0);
                let enc = if b.is_ascii() {
                    "ASCII"
                } else if std::str::from_utf8(&b).is_ok() {
                    "UTF-8"
                } else {
                    "ISO-8859-1"
                };
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    enc.as_bytes().to_vec(),
                ))))
            }
            b"mb_convert_encoding" => {
                let b = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    String::from_utf8_lossy(&b).into_owned().into_bytes(),
                ))))
            }
            b"mb_internal_encoding" => {
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(b"UTF-8".to_vec()))))
            }
            b"mb_ord" => {
                let s = arg_s(self, 0);
                let cp = s.chars().next().map_or(0, |c| c as i64);
                Ok(Some(BuiltinOutcome::Value(Value::Int(cp))))
            }
            b"mb_chr" => {
                let cp = arg_i(self, 0, 0) as u32;
                match char::from_u32(cp) {
                    Some(c) => {
                        let mut buf = [0u8; 4];
                        let s = c.encode_utf8(&mut buf);
                        Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                            s.as_bytes().to_vec(),
                        ))))
                    }
                    None => Ok(Some(BuiltinOutcome::Value(Value::Bool(false)))),
                }
            }

            // --- ext-filter ---
            b"filter_var" => {
                let raw = arg_s(self, 0);
                let filter = arg_i(self, 1, 516);
                let res = apply_filter_var(&raw, filter);
                Ok(Some(BuiltinOutcome::Value(res)))
            }

            // --- ext-tokenizer ---
            b"token_get_all" => {
                let code = arg_b(self, 0);
                let sf = SourceFile::new(PathBuf::from("token_get_all.php"), code);
                let mut out = PhpArray::new();
                if let Ok(tokens) = lex(&sf) {
                    for tok in tokens {
                        if matches!(tok.kind, TokenKind::Eof) {
                            continue;
                        }
                        let line = i64::from(sf.line_col(tok.span.start).line);
                        let raw_text = sf.bytes()[tok.span.start..tok.span.end].to_vec();
                        if let Some(tid) = token_kind_id(&tok.kind) {
                            let mut entry = PhpArray::new();
                            entry.push(Value::Int(tid));
                            entry.push(Value::Bytes(raw_text));
                            entry.push(Value::Int(line));
                            out.push(Value::Array(self.heap.alloc_array(entry)));
                        } else {
                            out.push(Value::Bytes(raw_text));
                        }
                    }
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"token_name" => {
                let id = arg_i(self, 0, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    token_id_name(id).as_bytes().to_vec(),
                ))))
            }

            // --- ext-zlib ---
            b"gzencode" => {
                let data = arg_b(self, 0);
                let lvl = arg_i(self, 1, -1) as i32;
                Ok(Some(BuiltinOutcome::Value(
                    zlib_compress(&data, ZlibFormat::Gzip, lvl)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }
            b"gzdecode" => {
                let data = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(
                    zlib_decompress(&data, ZlibFormat::Gzip)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }
            b"gzcompress" => {
                let data = arg_b(self, 0);
                let lvl = arg_i(self, 1, -1) as i32;
                Ok(Some(BuiltinOutcome::Value(
                    zlib_compress(&data, ZlibFormat::Zlib, lvl)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }
            b"gzuncompress" => {
                let data = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(
                    zlib_decompress(&data, ZlibFormat::Zlib)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }
            b"gzdeflate" => {
                let data = arg_b(self, 0);
                let lvl = arg_i(self, 1, -1) as i32;
                Ok(Some(BuiltinOutcome::Value(
                    zlib_compress(&data, ZlibFormat::RawDeflate, lvl)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }
            b"gzinflate" => {
                let data = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(
                    zlib_decompress(&data, ZlibFormat::RawDeflate)
                        .map_or(Value::Bool(false), Value::Bytes),
                )))
            }

            // --- ext-fileinfo ---
            b"mime_content_type" => {
                let path = arg_s(self, 0);
                match fs::read(&path) {
                    Ok(bytes) => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                        detect_mime(&bytes).as_bytes().to_vec(),
                    )))),
                    Err(_) => Ok(Some(BuiltinOutcome::Value(Value::Bool(false)))),
                }
            }

            // --- Output buffering (`ob_*`) ---
            b"ob_start" => {
                self.ob_stack.push(Vec::new());
                Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
            }
            b"ob_get_level" => Ok(Some(BuiltinOutcome::Value(Value::Int(
                self.ob_stack.len() as i64
            )))),
            b"ob_get_contents" => {
                let out = self
                    .ob_stack
                    .last()
                    .map_or(Value::Bool(false), |b| Value::Bytes(b.clone()));
                Ok(Some(BuiltinOutcome::Value(out)))
            }
            b"ob_get_clean" => {
                let out = self.ob_stack.pop().map_or(Value::Bool(false), Value::Bytes);
                Ok(Some(BuiltinOutcome::Value(out)))
            }
            b"ob_end_clean" => Ok(Some(BuiltinOutcome::Value(Value::Bool(
                self.ob_stack.pop().is_some(),
            )))),
            b"ob_end_flush" => {
                if let Some(buf) = self.ob_stack.pop() {
                    let _ = self.write_output(&buf, host);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
                } else {
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }
            b"ob_flush" => {
                if let Some(buf) = self.ob_stack.last_mut() {
                    let data = std::mem::take(buf);
                    let _ = host.write_stdout(&data);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
                } else {
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }

            // --- Lifecycle & Composer/Laravel Runtime Helpers ---
            b"register_shutdown_function" => {
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.shutdown_callbacks.push(cb);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Null)))
            }
            b"set_error_handler" => {
                let prev = self.error_handlers.last().cloned().unwrap_or(Value::Null);
                self.heap.retain_value(&prev);
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.error_handlers.push(cb);
                }
                Ok(Some(BuiltinOutcome::Value(prev)))
            }
            b"restore_error_handler" => {
                if let Some(old) = self.error_handlers.pop() {
                    self.heap.release_value(&old);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
            }
            b"error_get_last" => Ok(Some(BuiltinOutcome::Value(Value::Null))),
            b"setlocale" => {
                let loc = arg_b(self, 1);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                    if loc.is_empty() { b"C".to_vec() } else { loc },
                ))))
            }
            b"version_compare" => {
                let v1 = arg_s(self, 0);
                let v2 = arg_s(self, 1);
                let cmp = compare_versions(&v1, &v2);
                if spec.args.len() > 2 {
                    let op = arg_s(self, 2);
                    let ok = match op.as_str() {
                        "<" | "lt" => cmp < 0,
                        "<=" | "le" => cmp <= 0,
                        ">" | "gt" => cmp > 0,
                        ">=" | "ge" => cmp >= 0,
                        "==" | "=" | "eq" => cmp == 0,
                        "!=" | "<>" | "ne" => cmp != 0,
                        _ => false,
                    };
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(ok))))
                } else {
                    Ok(Some(BuiltinOutcome::Value(Value::Int(i64::from(cmp)))))
                }
            }
            b"class_alias" => {
                let orig = arg_b(self, 0);
                let alias = arg_b(self, 1);
                let orig_key = normalize_class_name(&orig);
                if let Some(cdef) = self.classes.get(&orig_key).cloned() {
                    let alias_key = normalize_class_name(&alias);
                    self.classes.insert(alias_key, cdef);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
                } else {
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }
            b"spl_object_id" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let id = match v {
                    Value::Object(oid) => ((oid.generation << 16) ^ (oid.index as u64)) as i64,
                    _ => 0,
                };
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(Value::Int(id))))
            }
            b"spl_object_hash" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let s = match v {
                    Value::Object(oid) => format!("{:016x}{:016x}", oid.generation, oid.index),
                    _ => String::new(),
                };
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(s.into_bytes()))))
            }
            b"call_user_func" => {
                let cb = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut vals = Vec::new();
                for a in spec.args.iter().skip(1) {
                    vals.push(self.read_deref(frames, a.reg));
                }
                let res = self.invoke_callable_returning_value(frames, cb, vals, host)?;
                Ok(Some(BuiltinOutcome::Value(res)))
            }
            b"call_user_func_array" => {
                let cb = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let arr_v = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut vals = Vec::new();
                if let Value::Array(aid) = arr_v {
                    let entries: Vec<Value> = self
                        .heap
                        .array(aid)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .map(|(_, v)| v.clone())
                        .collect();
                    for ev in entries {
                        vals.push(self.heap.clone_deref(&ev));
                    }
                    self.heap.release_array(aid);
                } else {
                    self.heap.release_value(&arr_v);
                }
                let res = self.invoke_callable_returning_value(frames, cb, vals, host)?;
                Ok(Some(BuiltinOutcome::Value(res)))
            }
            b"array_reverse" => {
                let av = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let mut out = PhpArray::new();
                if let Value::Array(aid) = av {
                    let entries: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(aid)
                        .raw_entries()
                        .iter()
                        .rev()
                        .flatten()
                        .cloned()
                        .collect();
                    for (k, v) in entries {
                        let cv = self.heap.clone_deref(&v);
                        match k {
                            ArrayKey::Int(_) => {
                                out.push(cv);
                            }
                            ArrayKey::Bytes(_) => {
                                out.insert(k, cv);
                            }
                        }
                    }
                    self.heap.release_array(aid);
                } else {
                    self.heap.release_value(&av);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"array_search" => {
                let needle = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let hay = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let strict = spec.args.get(2).is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let mut found: Value = Value::Bool(false);
                if let Value::Array(aid) = hay {
                    for (k, v) in self.heap.array(aid).raw_entries().iter().flatten() {
                        let ok = if strict {
                            needle.php_identical(v, &self.heap)
                        } else {
                            needle.php_eq(v, &self.heap)
                        };
                        if ok {
                            found = k.to_value();
                            break;
                        }
                    }
                    self.heap.release_array(aid);
                } else {
                    self.heap.release_value(&hay);
                }
                self.heap.release_value(&needle);
                Ok(Some(BuiltinOutcome::Value(found)))
            }
            b"chr" => {
                let c = (arg_i(self, 0, 0) & 0xff) as u8;
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(vec![c]))))
            }
            b"ord" => {
                let b = arg_b(self, 0);
                Ok(Some(BuiltinOutcome::Value(Value::Int(
                    b.first().map_or(0, |&c| i64::from(c)),
                ))))
            }
            b"php_uname" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                b"Linux localhost x86_64".to_vec(),
            )))),
            b"scandir" => {
                let dir = arg_s(self, 0);
                let mut out = PhpArray::new();
                if let Ok(rd) = fs::read_dir(&dir) {
                    let mut names: Vec<String> = vec![".".to_string(), "..".to_string()];
                    for entry in rd.flatten() {
                        names.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    names.sort();
                    for n in names {
                        out.push(Value::Bytes(n.into_bytes()));
                    }
                    Ok(Some(BuiltinOutcome::Value(Value::Array(
                        self.heap.alloc_array(out),
                    ))))
                } else {
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn construct_dom_object(&mut self, class_key: &str) -> Option<BuiltinOutcome> {
        if class_key == "domdocument" {
            let mut props = HashMap::new();
            props.insert(b"__xml".to_vec(), Value::Bytes(Vec::new()));
            let oid = self.heap.alloc_object(ObjectInstance {
                class_name: b"DOMDocument".to_vec(),
                prop_order: vec![b"__xml".to_vec()],
                props,
                destroyed: false,
            });
            return Some(BuiltinOutcome::Value(Value::Object(oid)));
        }
        None
    }

    pub(crate) fn call_dom_object_method(
        &mut self,
        oid: ObjectId,
        ckey: &str,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &[CallFrame],
    ) -> Option<BuiltinOutcome> {
        if ckey != "domdocument" {
            return None;
        }
        match mlower {
            b"loadxml" => {
                let xml = spec
                    .args
                    .first()
                    .map(|a| {
                        frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap)
                    })
                    .unwrap_or_default();
                let valid = xml.contains(&b'<') && xml.contains(&b'>');
                if valid {
                    self.heap
                        .object_mut(oid)
                        .props
                        .insert(b"__xml".to_vec(), Value::Bytes(xml));
                }
                Some(BuiltinOutcome::Value(Value::Bool(valid)))
            }
            b"savexml" => {
                let xml = self
                    .heap
                    .object(oid)
                    .props
                    .get(b"__xml".as_slice())
                    .cloned()
                    .unwrap_or_else(|| Value::Bytes(Vec::new()));
                Some(BuiltinOutcome::Value(xml))
            }
            b"getelementsbytagname" => {
                let tag = spec
                    .args
                    .first()
                    .map(|a| {
                        String::from_utf8_lossy(
                            &frames.last().unwrap().regs[a.reg.0 as usize]
                                .to_echo_bytes(&self.heap),
                        )
                        .into_owned()
                    })
                    .unwrap_or_default();
                let xml = match self.heap.object(oid).props.get(b"__xml".as_slice()) {
                    Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
                    _ => String::new(),
                };
                let mut arr = PhpArray::new();
                for text in extract_xml_tag_texts(&xml, &tag) {
                    let mut props = HashMap::new();
                    props.insert(b"tagName".to_vec(), Value::Bytes(tag.as_bytes().to_vec()));
                    props.insert(b"textContent".to_vec(), Value::Bytes(text.into_bytes()));
                    let el_oid = self.heap.alloc_object(ObjectInstance {
                        class_name: b"DOMElement".to_vec(),
                        prop_order: vec![b"tagName".to_vec(), b"textContent".to_vec()],
                        props,
                        destroyed: false,
                    });
                    arr.push(Value::Object(el_oid));
                }
                Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(arr),
                )))
            }
            _ => Some(BuiltinOutcome::Undefined),
        }
    }
}

fn ctype_check(bytes: &[u8], pred: fn(&u8) -> bool) -> bool {
    !bytes.is_empty() && bytes.iter().all(pred)
}

fn apply_filter_var(raw: &str, filter: i64) -> Value {
    let trimmed = raw.trim();
    match filter {
        FILTER_VALIDATE_INT => trimmed
            .parse::<i64>()
            .map_or(Value::Bool(false), Value::Int),
        FILTER_VALIDATE_FLOAT => trimmed
            .parse::<f64>()
            .map_or(Value::Bool(false), Value::Float),
        FILTER_VALIDATE_BOOLEAN => match trimmed.to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Value::Bool(true),
            "0" | "false" | "off" | "no" | "" => Value::Bool(false),
            _ => Value::Bool(false),
        },
        FILTER_VALIDATE_EMAIL => {
            if let Some((local, domain)) = trimmed.split_once('@')
                && !local.is_empty()
                && !domain.is_empty()
                && domain.contains('.')
                && !trimmed.contains(char::is_whitespace)
                && !domain.starts_with('.')
                && !domain.ends_with('.')
            {
                Value::Bytes(trimmed.as_bytes().to_vec())
            } else {
                Value::Bool(false)
            }
        }
        FILTER_VALIDATE_URL => {
            if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
                && !trimmed.contains(char::is_whitespace)
                && trimmed.len() > 10
            {
                Value::Bytes(trimmed.as_bytes().to_vec())
            } else {
                Value::Bool(false)
            }
        }
        FILTER_VALIDATE_IP => {
            if trimmed.parse::<std::net::IpAddr>().is_ok() {
                Value::Bytes(trimmed.as_bytes().to_vec())
            } else {
                Value::Bool(false)
            }
        }
        FILTER_SANITIZE_NUMBER_INT => {
            let out: String = raw
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '+' || *c == '-')
                .collect();
            Value::Bytes(out.into_bytes())
        }
        FILTER_SANITIZE_SPECIAL_CHARS => {
            let mut out = String::with_capacity(raw.len());
            for ch in raw.chars() {
                match ch {
                    '<' => out.push_str("&#60;"),
                    '>' => out.push_str("&#62;"),
                    '&' => out.push_str("&#38;"),
                    '"' => out.push_str("&#34;"),
                    '\'' => out.push_str("&#39;"),
                    other => out.push(other),
                }
            }
            Value::Bytes(out.into_bytes())
        }
        _ => Value::Bytes(raw.as_bytes().to_vec()),
    }
}

fn detect_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else if bytes.starts_with(b"\x1f\x8b") {
        "application/gzip"
    } else if bytes.starts_with(b"PK\x03\x04") {
        "application/zip"
    } else if bytes.starts_with(b"<?xml") {
        "application/xml"
    } else if bytes.starts_with(b"<!DOCTYPE html") || bytes.starts_with(b"<html") {
        "text/html"
    } else if bytes.starts_with(b"{") || bytes.starts_with(b"[") {
        "application/json"
    } else {
        "text/plain"
    }
}

fn extract_xml_tag_texts(xml: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut pos = 0;
    while let Some(idx) = xml[pos..].find(&open) {
        let start = pos + idx + open.len();
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let content_start = start + gt + 1;
        let Some(end_rel) = xml[content_start..].find(&close) else {
            break;
        };
        out.push(xml[content_start..content_start + end_rel].to_string());
        pos = content_start + end_rel + close.len();
    }
    out
}

fn compare_versions(a: &str, b: &str) -> i32 {
    let pa: Vec<i64> = a
        .split(['.', '-', '+'])
        .filter_map(|p| p.parse::<i64>().ok())
        .collect();
    let pb: Vec<i64> = b
        .split(['.', '-', '+'])
        .filter_map(|p| p.parse::<i64>().ok())
        .collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x < y {
            return -1;
        }
        if x > y {
            return 1;
        }
    }
    0
}

fn token_kind_id(kind: &TokenKind) -> Option<i64> {
    match kind {
        TokenKind::InlineHtml(_) => Some(312),
        TokenKind::Echo => Some(316),
        TokenKind::Function => Some(333),
        TokenKind::Class => Some(352),
        TokenKind::Namespace => Some(380),
        TokenKind::Use => Some(340),
        TokenKind::Return => Some(335),
        TokenKind::If => Some(301),
        TokenKind::Else => Some(303),
        TokenKind::While => Some(318),
        TokenKind::For => Some(320),
        TokenKind::Foreach => Some(322),
        TokenKind::Variable(_) => Some(309),
        TokenKind::Ident(_) => Some(311),
        TokenKind::Int(_) => Some(305),
        TokenKind::Float(_) => Some(306),
        TokenKind::Bytes(_) | TokenKind::InterpolatedString(_) => Some(315),
        _ => None,
    }
}

fn token_id_name(id: i64) -> &'static str {
    match id {
        301 => "T_IF",
        303 => "T_ELSE",
        305 => "T_LNUMBER",
        306 => "T_DNUMBER",
        309 => "T_VARIABLE",
        311 => "T_STRING",
        312 => "T_INLINE_HTML",
        315 => "T_CONSTANT_ENCAPSED_STRING",
        316 => "T_ECHO",
        318 => "T_WHILE",
        320 => "T_FOR",
        322 => "T_FOREACH",
        333 => "T_FUNCTION",
        335 => "T_RETURN",
        340 => "T_USE",
        352 => "T_CLASS",
        380 => "T_NAMESPACE",
        _ => "UNKNOWN",
    }
}
