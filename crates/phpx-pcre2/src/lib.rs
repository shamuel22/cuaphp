//! Audited minimal FFI boundary to system `libpcre2-8` (`-lpcre2-8`).
//!
//! Keeps core `phpx` 100% `#![forbid(unsafe_code)]` while providing exact PHP-compatible
//! PCRE2 regex compilation, execution, capture groups (numbered & named), and flags.

use std::ffi::{c_int, c_void};
use std::ptr;

#[repr(C)]
struct pcre2_code_8 {
    _private: [u8; 0],
}

#[repr(C)]
struct pcre2_match_data_8 {
    _private: [u8; 0],
}

const PCRE2_ANCHORED: u32 = 0x8000_0000;
const PCRE2_CASELESS: u32 = 0x0000_0008;
const PCRE2_DOLLAR_ENDONLY: u32 = 0x0000_0010;
const PCRE2_DOTALL: u32 = 0x0000_0020;
const PCRE2_EXTENDED: u32 = 0x0000_0080;
const PCRE2_MULTILINE: u32 = 0x0000_0400;
const PCRE2_UNGREEDY: u32 = 0x0004_0000;
const PCRE2_UTF: u32 = 0x0008_0000;

const PCRE2_INFO_NAMECOUNT: u32 = 17;
const PCRE2_INFO_NAMEENTRYSIZE: u32 = 18;
const PCRE2_INFO_NAMETABLE: u32 = 19;

const PCRE2_ERROR_NOMATCH: c_int = -1;

#[link(name = "pcre2-8")]
unsafe extern "C" {
    fn pcre2_compile_8(
        pattern: *const u8,
        length: usize,
        options: u32,
        errorcode: *mut c_int,
        erroroffset: *mut usize,
        ccontext: *mut c_void,
    ) -> *mut pcre2_code_8;
    fn pcre2_code_free_8(code: *mut pcre2_code_8);
    fn pcre2_match_data_create_from_pattern_8(
        code: *const pcre2_code_8,
        gcontext: *mut c_void,
    ) -> *mut pcre2_match_data_8;
    fn pcre2_match_data_free_8(match_data: *mut pcre2_match_data_8);
    fn pcre2_match_8(
        code: *const pcre2_code_8,
        subject: *const u8,
        length: usize,
        startoffset: usize,
        options: u32,
        match_data: *mut pcre2_match_data_8,
        mcontext: *mut c_void,
    ) -> c_int;
    fn pcre2_get_ovector_pointer_8(match_data: *mut pcre2_match_data_8) -> *mut usize;
    fn pcre2_pattern_info_8(code: *const pcre2_code_8, what: u32, where_ptr: *mut c_void) -> c_int;
    fn pcre2_get_error_message_8(errorcode: c_int, buffer: *mut u8, bufflen: usize) -> c_int;
}

/// Single regex match containing byte `(start, end)` spans for group 0..N.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcreMatch {
    /// `None` indicates an unmatched optional capture group.
    pub groups: Vec<Option<(usize, usize)>>,
}

/// Compiled PHP-delimited PCRE2 regular expression.
pub struct PcreRegex {
    code: *mut pcre2_code_8,
    named_groups: Vec<(String, usize)>,
}

impl PcreRegex {
    /// Parse a PHP delimited pattern like `/foo(\d+)/iu` or `#bar#m` and compile it with PCRE2.
    pub fn compile_php(raw_pattern: &[u8]) -> Result<Self, String> {
        let trimmed_start = raw_pattern
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            .ok_or_else(|| "Empty regular expression".to_string())?;
        let slice = &raw_pattern[trimmed_start..];
        if slice.len() < 2 {
            return Err("Delimiter must not be alphanumeric, backslash, or NUL".to_string());
        }
        let open_delim = slice[0];
        if open_delim.is_ascii_alphanumeric() || open_delim == b'\\' || open_delim == 0 {
            return Err("Delimiter must not be alphanumeric, backslash, or NUL".to_string());
        }
        let close_delim = match open_delim {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'<' => b'>',
            other => other,
        };

        // Find the last unescaped closing delimiter.
        let mut end_idx = None;
        let mut i = 1usize;
        let mut escaped = false;
        while i < slice.len() {
            let b = slice[i];
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == close_delim {
                end_idx = Some(i);
            }
            i += 1;
        }
        let end = end_idx
            .ok_or_else(|| format!("No ending delimiter '{}' found", close_delim as char))?;
        let inner = &slice[1..end];
        let modifiers = &slice[end + 1..];

        let mut options = 0u32;
        for &m in modifiers {
            match m {
                b'i' => options |= PCRE2_CASELESS,
                b'm' => options |= PCRE2_MULTILINE,
                b's' => options |= PCRE2_DOTALL,
                b'x' => options |= PCRE2_EXTENDED,
                b'u' => options |= PCRE2_UTF,
                b'U' => options |= PCRE2_UNGREEDY,
                b'D' => options |= PCRE2_DOLLAR_ENDONLY,
                b'A' => options |= PCRE2_ANCHORED,
                b'S' | b' ' | b'\t' | b'\n' | b'\r' => {}
                other => {
                    return Err(format!("Unknown modifier '{}'", other as char));
                }
            }
        }

        let mut err_code: c_int = 0;
        let mut err_offset: usize = 0;
        let code = unsafe {
            pcre2_compile_8(
                inner.as_ptr(),
                inner.len(),
                options,
                &mut err_code,
                &mut err_offset,
                ptr::null_mut(),
            )
        };
        if code.is_null() {
            let mut buf = [0u8; 256];
            let len = unsafe { pcre2_get_error_message_8(err_code, buf.as_mut_ptr(), buf.len()) };
            let msg = if len > 0 {
                String::from_utf8_lossy(&buf[..(len as usize)]).into_owned()
            } else {
                format!("PCRE2 compile error {err_code}")
            };
            return Err(format!("{msg} at offset {err_offset}"));
        }

        // Extract named capture groups (`(?P<name>...)` or `(?<name>...)`)
        let mut name_count: u32 = 0;
        let mut entry_size: u32 = 0;
        let mut table_ptr: *const u8 = ptr::null();
        let mut named_groups = Vec::new();
        unsafe {
            pcre2_pattern_info_8(
                code,
                PCRE2_INFO_NAMECOUNT,
                (&mut name_count as *mut u32).cast::<c_void>(),
            );
            if name_count > 0 {
                pcre2_pattern_info_8(
                    code,
                    PCRE2_INFO_NAMEENTRYSIZE,
                    (&mut entry_size as *mut u32).cast::<c_void>(),
                );
                pcre2_pattern_info_8(
                    code,
                    PCRE2_INFO_NAMETABLE,
                    (&mut table_ptr as *mut *const u8).cast::<c_void>(),
                );
                if !table_ptr.is_null() && entry_size >= 3 {
                    for idx in 0..(name_count as usize) {
                        let row = std::slice::from_raw_parts(
                            table_ptr.add(idx * entry_size as usize),
                            entry_size as usize,
                        );
                        let group_num = u16::from_be_bytes([row[0], row[1]]) as usize;
                        let nul = row[2..]
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(row.len() - 2);
                        let name = String::from_utf8_lossy(&row[2..2 + nul]).into_owned();
                        named_groups.push((name, group_num));
                    }
                }
            }
        }

        Ok(Self { code, named_groups })
    }

    pub fn named_groups(&self) -> &[(String, usize)] {
        &self.named_groups
    }

    /// Find the first match starting at `offset` (byte index into `subject`).
    pub fn find_at(&self, subject: &[u8], offset: usize) -> Result<Option<PcreMatch>, String> {
        if offset > subject.len() {
            return Ok(None);
        }
        let mdata = unsafe { pcre2_match_data_create_from_pattern_8(self.code, ptr::null_mut()) };
        if mdata.is_null() {
            return Err("Failed to allocate PCRE2 match data".to_string());
        }
        let rc = unsafe {
            pcre2_match_8(
                self.code,
                subject.as_ptr(),
                subject.len(),
                offset,
                0,
                mdata,
                ptr::null_mut(),
            )
        };
        if rc == PCRE2_ERROR_NOMATCH {
            unsafe { pcre2_match_data_free_8(mdata) };
            return Ok(None);
        }
        if rc < 0 {
            unsafe { pcre2_match_data_free_8(mdata) };
            return Err(format!("PCRE2 match error {rc}"));
        }
        let count = rc as usize;
        let ovec_ptr = unsafe { pcre2_get_ovector_pointer_8(mdata) };
        let ovec = unsafe { std::slice::from_raw_parts(ovec_ptr, count * 2) };
        let mut groups = Vec::with_capacity(count);
        for g in 0..count {
            let s = ovec[g * 2];
            let e = ovec[g * 2 + 1];
            if s == usize::MAX || e == usize::MAX || s > e || e > subject.len() {
                groups.push(None);
            } else {
                groups.push(Some((s, e)));
            }
        }
        unsafe { pcre2_match_data_free_8(mdata) };
        Ok(Some(PcreMatch { groups }))
    }

    /// Find all non-overlapping matches in `subject` starting at `offset`.
    pub fn find_all(&self, subject: &[u8], mut offset: usize) -> Result<Vec<PcreMatch>, String> {
        let mut all = Vec::new();
        while offset <= subject.len() {
            let Some(m) = self.find_at(subject, offset)? else {
                break;
            };
            let (s, e) = m.groups[0].unwrap_or((offset, offset));
            all.push(m);
            if e == s {
                if e >= subject.len() {
                    break;
                }
                offset = e + 1;
            } else {
                offset = e;
            }
        }
        Ok(all)
    }
}

impl Drop for PcreRegex {
    fn drop(&mut self) {
        if !self.code.is_null() {
            unsafe {
                pcre2_code_free_8(self.code);
            }
            self.code = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcre2_named_groups_and_find_all() {
        let re = PcreRegex::compile_php(b"/(?P<word>[a-z]+)=(?P<num>\\d+)/i").expect("compile");
        let matches = re.find_all(b"Foo=12, bar=99", 0).expect("find_all");
        assert_eq!(matches.len(), 2);
        assert_eq!(
            re.named_groups(),
            &[("num".to_string(), 2), ("word".to_string(), 1)]
        );
        assert_eq!(matches[0].groups[1], Some((0, 3)));
        assert_eq!(matches[0].groups[2], Some((4, 6)));
    }
}
