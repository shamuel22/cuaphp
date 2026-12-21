//! Safe-Rust `ext-pcre` implementation backed by audited `phpx-pcre2` (`libpcre2-8`).

use phpx_pcre2::{PcreMatch, PcreRegex};

use crate::bytecode::CallSpec;
use crate::heap::{ArrayKey, PhpArray};
use crate::host::{Diagnostic, Host};
use crate::stdlib::BuiltinOutcome;
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

pub const PREG_PATTERN_ORDER: i64 = 1;
pub const PREG_SET_ORDER: i64 = 2;
pub const PREG_OFFSET_CAPTURE: i64 = 256;
pub const PREG_SPLIT_NO_EMPTY: i64 = 1;
pub const PREG_SPLIT_DELIM_CAPTURE: i64 = 2;

impl Vm {
    pub(crate) fn try_invoke_pcre_builtin(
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
        let arg_i = |this: &Self, i: usize, def: i64| -> i64 {
            spec.args.get(i).map_or(def, |a| {
                frames.last().unwrap().regs[a.reg.0 as usize].to_int(&this.heap)
            })
        };

        match lower {
            b"preg_quote" => {
                let s = arg_b(self, 0);
                let delim = spec.args.get(1).and_then(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize]
                        .to_echo_bytes(&self.heap)
                        .first()
                        .copied()
                });
                let mut out = Vec::with_capacity(s.len() * 2);
                for b in s {
                    if matches!(
                        b,
                        b'.' | b'\\'
                            | b'+'
                            | b'*'
                            | b'?'
                            | b'['
                            | b'^'
                            | b']'
                            | b'$'
                            | b'('
                            | b')'
                            | b'{'
                            | b'}'
                            | b'='
                            | b'!'
                            | b'<'
                            | b'>'
                            | b'|'
                            | b':'
                            | b'-'
                            | b'#'
                    ) || delim == Some(b)
                    {
                        out.push(b'\\');
                    }
                    out.push(b);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }
            b"preg_last_error" => Ok(Some(BuiltinOutcome::Value(Value::Int(
                self.last_pcre_error,
            )))),
            b"preg_last_error_msg" => {
                let msg = if self.last_pcre_error == 0 {
                    b"No error".to_vec()
                } else {
                    b"PCRE error".to_vec()
                };
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(msg))))
            }
            b"preg_match" => {
                let pat = arg_b(self, 0);
                let subj = arg_b(self, 1);
                let flags = arg_i(self, 3, 0);
                let offset = arg_i(self, 4, 0).max(0) as usize;
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                };
                match re.find_at(&subj, offset) {
                    Ok(Some(m)) => {
                        self.last_pcre_error = 0;
                        if let Some(m_arg) = spec.args.get(2)
                            && let Some(slot) = m_arg.ref_slot
                        {
                            let arr = self.build_single_match_array(&re, &subj, &m, flags);
                            let aid = self.heap.alloc_array(arr);
                            self.assign_var_slot(frames, slot, Value::Array(aid));
                        }
                        Ok(Some(BuiltinOutcome::Value(Value::Int(1))))
                    }
                    Ok(None) => {
                        self.last_pcre_error = 0;
                        if let Some(m_arg) = spec.args.get(2)
                            && let Some(slot) = m_arg.ref_slot
                        {
                            let aid = self.heap.alloc_array(PhpArray::new());
                            self.assign_var_slot(frames, slot, Value::Array(aid));
                        }
                        Ok(Some(BuiltinOutcome::Value(Value::Int(0))))
                    }
                    Err(_) => {
                        self.last_pcre_error = 1;
                        Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                    }
                }
            }
            b"preg_match_all" => {
                let pat = arg_b(self, 0);
                let subj = arg_b(self, 1);
                let flags = arg_i(self, 3, PREG_PATTERN_ORDER);
                let offset = arg_i(self, 4, 0).max(0) as usize;
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                };
                match re.find_all(&subj, offset) {
                    Ok(matches) => {
                        self.last_pcre_error = 0;
                        let count = matches.len() as i64;
                        if let Some(m_arg) = spec.args.get(2)
                            && let Some(slot) = m_arg.ref_slot
                        {
                            let mut outer = PhpArray::new();
                            if (flags & PREG_SET_ORDER) != 0 {
                                for m in &matches {
                                    let sub = self.build_single_match_array(&re, &subj, m, flags);
                                    outer.push(Value::Array(self.heap.alloc_array(sub)));
                                }
                            } else {
                                let max_groups =
                                    matches.iter().map(|m| m.groups.len()).max().unwrap_or(1);
                                for g in 0..max_groups {
                                    let mut col = PhpArray::new();
                                    for m in &matches {
                                        let span = m.groups.get(g).copied().flatten();
                                        col.push(self.match_span_value(&subj, span, flags));
                                    }
                                    outer.push(Value::Array(self.heap.alloc_array(col)));
                                }
                            }
                            let aid = self.heap.alloc_array(outer);
                            self.assign_var_slot(frames, slot, Value::Array(aid));
                        }
                        Ok(Some(BuiltinOutcome::Value(Value::Int(count))))
                    }
                    Err(_) => {
                        self.last_pcre_error = 1;
                        Ok(Some(BuiltinOutcome::Value(Value::Bool(false))))
                    }
                }
            }
            b"preg_replace" => {
                let pat = arg_b(self, 0);
                let repl = arg_b(self, 1);
                let subj = arg_b(self, 2);
                let limit = arg_i(self, 3, -1);
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Null)));
                };
                let Ok(matches) = re.find_all(&subj, 0) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Null)));
                };
                self.last_pcre_error = 0;
                let mut out = Vec::with_capacity(subj.len());
                let mut last = 0usize;
                let mut replaced = 0i64;
                for m in matches {
                    if limit >= 0 && replaced >= limit {
                        break;
                    }
                    let (s, e) = m.groups[0].unwrap_or((last, last));
                    out.extend_from_slice(&subj[last..s]);
                    expand_pcre_replacement(&repl, &subj, &m, &mut out);
                    last = e;
                    replaced += 1;
                }
                out.extend_from_slice(&subj[last..]);
                if let Some(c_arg) = spec.args.get(4)
                    && let Some(slot) = c_arg.ref_slot
                {
                    self.assign_var_slot(frames, slot, Value::Int(replaced));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }
            b"preg_replace_callback" => {
                let pat = arg_b(self, 0);
                let cb = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let subj = arg_b(self, 2);
                let limit = arg_i(self, 3, -1);
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.heap.release_value(&cb);
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Null)));
                };
                let Ok(matches) = re.find_all(&subj, 0) else {
                    self.heap.release_value(&cb);
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Null)));
                };
                self.last_pcre_error = 0;
                let mut out = Vec::with_capacity(subj.len());
                let mut last = 0usize;
                for (replaced, m) in matches.into_iter().enumerate() {
                    if limit >= 0 && (replaced as i64) >= limit {
                        break;
                    }
                    let (s, e) = m.groups[0].unwrap_or((last, last));
                    out.extend_from_slice(&subj[last..s]);
                    let m_arr = self.build_single_match_array(&re, &subj, &m, 0);
                    let m_id = self.heap.alloc_array(m_arr);
                    self.heap.retain_value(&cb);
                    let res = self.invoke_callable_returning_value(
                        frames,
                        cb.clone(),
                        vec![Value::Array(m_id)],
                        host,
                    )?;
                    out.extend_from_slice(&res.to_echo_bytes(&self.heap));
                    self.heap.release_value(&res);
                    last = e;
                }
                self.heap.release_value(&cb);
                out.extend_from_slice(&subj[last..]);
                Ok(Some(BuiltinOutcome::Value(Value::Bytes(out))))
            }
            b"preg_split" => {
                let pat = arg_b(self, 0);
                let subj = arg_b(self, 1);
                let limit = arg_i(self, 2, -1);
                let flags = arg_i(self, 3, 0);
                let no_empty = (flags & PREG_SPLIT_NO_EMPTY) != 0;
                let delim_cap = (flags & PREG_SPLIT_DELIM_CAPTURE) != 0;
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                };
                let Ok(matches) = re.find_all(&subj, 0) else {
                    self.last_pcre_error = 1;
                    return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                };
                self.last_pcre_error = 0;
                let mut out = PhpArray::new();
                let mut last = 0usize;
                let mut parts = 0i64;
                for m in matches {
                    if limit > 0 && parts + 1 >= limit {
                        break;
                    }
                    let (s, e) = m.groups[0].unwrap_or((last, last));
                    let piece = &subj[last..s];
                    if !no_empty || !piece.is_empty() {
                        out.push(Value::Bytes(piece.to_vec()));
                        parts += 1;
                    }
                    if delim_cap {
                        for grp in m.groups.iter().skip(1).flatten() {
                            let sub = &subj[grp.0..grp.1];
                            if !no_empty || !sub.is_empty() {
                                out.push(Value::Bytes(sub.to_vec()));
                            }
                        }
                    }
                    last = e;
                }
                let tail = &subj[last..];
                if !no_empty || !tail.is_empty() {
                    out.push(Value::Bytes(tail.to_vec()));
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            b"preg_grep" => {
                let pat = arg_b(self, 0);
                let arr_val = spec
                    .args
                    .get(1)
                    .map_or(Value::Null, |a| self.read_deref(frames, a.reg));
                let Ok(re) = PcreRegex::compile_php(&pat) else {
                    self.heap.release_value(&arr_val);
                    return Ok(Some(BuiltinOutcome::Value(Value::Bool(false))));
                };
                let mut out = PhpArray::new();
                if let Value::Array(aid) = arr_val {
                    let entries: Vec<(ArrayKey, Value)> = self
                        .heap
                        .array(aid)
                        .raw_entries()
                        .iter()
                        .flatten()
                        .cloned()
                        .collect();
                    for (k, v) in entries {
                        let s = v.to_echo_bytes(&self.heap);
                        if re.find_at(&s, 0).ok().flatten().is_some() {
                            let cv = self.heap.clone_deref(&v);
                            out.insert(k, cv);
                        }
                    }
                    self.heap.release_array(aid);
                } else {
                    self.heap.release_value(&arr_val);
                }
                Ok(Some(BuiltinOutcome::Value(Value::Array(
                    self.heap.alloc_array(out),
                ))))
            }
            _ => Ok(None),
        }
    }

    fn match_span_value(
        &mut self,
        subject: &[u8],
        span: Option<(usize, usize)>,
        flags: i64,
    ) -> Value {
        if (flags & PREG_OFFSET_CAPTURE) != 0 {
            let mut pair = PhpArray::new();
            match span {
                Some((s, e)) => {
                    pair.push(Value::Bytes(subject[s..e].to_vec()));
                    pair.push(Value::Int(s as i64));
                }
                None => {
                    pair.push(Value::Bytes(Vec::new()));
                    pair.push(Value::Int(-1));
                }
            }
            Value::Array(self.heap.alloc_array(pair))
        } else {
            match span {
                Some((s, e)) => Value::Bytes(subject[s..e].to_vec()),
                None => Value::Bytes(Vec::new()),
            }
        }
    }

    fn build_single_match_array(
        &mut self,
        re: &PcreRegex,
        subject: &[u8],
        m: &PcreMatch,
        flags: i64,
    ) -> PhpArray {
        let mut arr = PhpArray::new();
        let named = re.named_groups();
        for (idx, span) in m.groups.iter().enumerate() {
            for (gname, gnum) in named {
                if *gnum == idx {
                    let v = self.match_span_value(subject, *span, flags);
                    arr.insert(ArrayKey::Bytes(gname.as_bytes().to_vec()), v);
                }
            }
            let v = self.match_span_value(subject, *span, flags);
            arr.insert(ArrayKey::Int(idx as i64), v);
        }
        arr
    }
}

fn expand_pcre_replacement(repl: &[u8], subj: &[u8], m: &PcreMatch, out: &mut Vec<u8>) {
    let mut i = 0;
    while i < repl.len() {
        if (repl[i] == b'$' || repl[i] == b'\\') && i + 1 < repl.len() {
            let next = repl[i + 1];
            if next == b'\\' || next == b'$' {
                out.push(next);
                i += 2;
                continue;
            }
            if next.is_ascii_digit() {
                let mut num = (next - b'0') as usize;
                i += 2;
                if i < repl.len() && repl[i].is_ascii_digit() {
                    let two = num * 10 + (repl[i] - b'0') as usize;
                    if two < m.groups.len() {
                        num = two;
                        i += 1;
                    }
                }
                if let Some(Some((s, e))) = m.groups.get(num) {
                    out.extend_from_slice(&subj[*s..*e]);
                }
                continue;
            }
            if repl[i] == b'$'
                && next == b'{'
                && let Some(close) = repl[i + 2..].iter().position(|&b| b == b'}')
                && let Ok(txt) = std::str::from_utf8(&repl[i + 2..i + 2 + close])
                && let Ok(num) = txt.parse::<usize>()
            {
                if let Some(Some((s, e))) = m.groups.get(num) {
                    out.extend_from_slice(&subj[*s..*e]);
                }
                i += 3 + close;
                continue;
            }
        }
        out.push(repl[i]);
        i += 1;
    }
}
