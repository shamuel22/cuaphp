//! Safe-Rust implementations of `ext-ctype`, `ext-mbstring`, `ext-filter`, `ext-tokenizer`,
//! `ext-zlib` (via `phpx-zlib`), `ext-fileinfo`, `ext-xml`/`DOMDocument`, output buffering
//! (`ob_*`), and core Composer/Laravel runtime helpers.

use std::path::PathBuf;

use crate::bytecode::CallSpec;
use crate::heap::{ObjectId, ObjectInstance, PhpArray, normalize_class_name};
use crate::host::{Diagnostic, Host};
use crate::source::SourceFile;
use crate::stdlib::BuiltinOutcome;
use crate::syntax::lexer::{TokenKind, lex};
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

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

            // --- ext-fileinfo ---
            b"mime_content_type" => {
                let path = arg_s(self, 0);
                match self.read_file(&path) {
                    Ok(bytes) => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                        detect_mime(&bytes).as_bytes().to_vec(),
                    )))),
                    Err(_) => Ok(Some(BuiltinOutcome::Value(Value::Bool(false)))),
                }
            }

            // --- Output buffering (`ob_*`) ---
            // --- Lifecycle & Composer/Laravel Runtime Helpers ---
            b"register_shutdown_function" => {
                if let Some(first) = spec.args.first() {
                    let cb = self.read_deref(frames, first.reg);
                    self.shutdown_callbacks.push(cb);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Null)))
            }
            b"class_alias" => {
                let orig = arg_b(self, 0);
                let alias = arg_b(self, 1);
                let orig_key = normalize_class_name(&orig);
                self.ensure_class_loaded(frames, &orig, host)?;
                if let Some(cdef) = self.classes.get(&orig_key).cloned() {
                    let alias_key = normalize_class_name(&alias);
                    self.classes.insert(alias_key, cdef);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(true))))
                } else {
                    let msg = format!("Class \"{}\" not found", String::from_utf8_lossy(&orig));
                    let (unit, line) = self.current_site(frames);
                    self.emit_warning(host, msg, unit, line);
                    Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                }
            }
            b"spl_object_id" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let id = i64::from(self.heap.object_handle(&v));
                self.heap.release_value(&v);
                Ok(Some(BuiltinOutcome::Value(Value::Int(id))))
            }
            b"spl_object_hash" => {
                let v = spec
                    .args
                    .first()
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let s = format!("{:032x}", self.heap.object_handle(&v));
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
            b"php_uname" => Ok(Some(BuiltinOutcome::Value(Value::Bytes(
                b"Linux localhost x86_64".to_vec(),
            )))),
            _ => Ok(None),
        }
    }

    pub(crate) fn construct_dom_object(&mut self, class_key: &str) -> Option<BuiltinOutcome> {
        if class_key == "domdocument" {
            let mut props = crate::tables::PropMap::new();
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
                    let mut props = crate::tables::PropMap::new();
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
