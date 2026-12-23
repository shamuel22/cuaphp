//! Audited minimal FFI boundary to the system's `libpcre2-8`.
//!
//! Contract: a [`Regex`] owns one compiled pattern, a [`Search`] borrows a pattern and a subject
//! and owns the match data. All offsets handed out lie within the subject. Matching stops at the
//! given limits, or when the caller's [`Expired`] says so.

use std::ffi::{c_int, c_void};
use std::ptr;
use std::time::{Duration, Instant};

macro_rules! opaque {
    ($($name:ident)*) => {$(
        #[repr(C)]
        struct $name {
            _private: [u8; 0],
        }
    )*};
}
opaque!(Code MatchData MatchContext);

pub const ANCHORED: u32 = 0x8000_0000;
pub const CASELESS: u32 = 0x0000_0008;
pub const DOLLAR_ENDONLY: u32 = 0x0000_0010;
pub const DOTALL: u32 = 0x0000_0020;
pub const DUPNAMES: u32 = 0x0000_0040;
pub const EXTENDED: u32 = 0x0000_0080;
pub const MULTILINE: u32 = 0x0000_0400;
pub const NO_AUTO_CAPTURE: u32 = 0x0000_2000;
/// Unicode properties for `\w`, `\d` and the like.
pub const UCP: u32 = 0x0002_0000;
pub const UNGREEDY: u32 = 0x0004_0000;
pub const UTF: u32 = 0x0008_0000;

const NO_UTF_CHECK: u32 = 0x4000_0000;
const NOTEMPTY_ATSTART: u32 = 0x0000_0008;

const INFO_CAPTURECOUNT: u32 = 4;
const INFO_NAMECOUNT: u32 = 17;
const INFO_NAMEENTRYSIZE: u32 = 18;
const INFO_NAMETABLE: u32 = 19;
const INFO_SIZE: u32 = 22;

const ERROR_NOMATCH: c_int = -1;
const ERROR_BADUTFOFFSET: c_int = -36;
const ERROR_CALLOUT: c_int = -37;
const ERROR_MATCHLIMIT: c_int = -47;
const ERROR_DEPTHLIMIT: c_int = -53;
const ERROR_HEAPLIMIT: c_int = -63;
/// Item put before every pattern. It makes PCRE2 call [`on_attempt`] wherever it tries to match:
/// the match limit is for one place only, and a subject can have millions of them.
const CALLOUT: &[u8] = b"(?C)";
/// Attempts between two looks at the clock, and the time between two questions whether the time is
/// up, which can take a system call.
const ATTEMPTS: u32 = 16;
const INTERVAL: Duration = Duration::from_millis(1);
/// Most memory one match may use for backtracking.
const HEAP_LIMIT_KIB: u32 = 64 * 1024;

#[link(name = "pcre2-8")]
unsafe extern "C" {
    fn pcre2_compile_8(
        pattern: *const u8,
        length: usize,
        options: u32,
        errorcode: *mut c_int,
        erroroffset: *mut usize,
        ccontext: *mut c_void,
    ) -> *mut Code;
    fn pcre2_code_free_8(code: *mut Code);
    fn pcre2_match_data_create_from_pattern_8(
        code: *const Code,
        gcontext: *mut c_void,
    ) -> *mut MatchData;
    fn pcre2_match_data_free_8(match_data: *mut MatchData);
    fn pcre2_match_context_create_8(gcontext: *mut c_void) -> *mut MatchContext;
    fn pcre2_match_context_free_8(mcontext: *mut MatchContext);
    fn pcre2_set_match_limit_8(mcontext: *mut MatchContext, value: u32) -> c_int;
    fn pcre2_set_depth_limit_8(mcontext: *mut MatchContext, value: u32) -> c_int;
    fn pcre2_set_heap_limit_8(mcontext: *mut MatchContext, value: u32) -> c_int;
    fn pcre2_set_callout_8(
        mcontext: *mut MatchContext,
        callout: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
        callout_data: *mut c_void,
    ) -> c_int;
    fn pcre2_match_8(
        code: *const Code,
        subject: *const u8,
        length: usize,
        startoffset: usize,
        options: u32,
        match_data: *mut MatchData,
        mcontext: *mut MatchContext,
    ) -> c_int;
    fn pcre2_get_ovector_pointer_8(match_data: *mut MatchData) -> *mut usize;
    fn pcre2_pattern_info_8(code: *const Code, what: u32, where_ptr: *mut c_void) -> c_int;
    fn pcre2_get_error_message_8(errorcode: c_int, buffer: *mut u8, bufflen: usize) -> c_int;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchError {
    MatchLimit,
    DepthLimit,
    BadUtf8,
    /// The offset is within a UTF-8 character.
    BadOffset,
    /// The time is up.
    Expired,
    Other,
}

/// Whether matching should stop. Must not panic. `None` if it never has to, which is faster.
pub type Expired = Option<fn() -> bool>;

struct Watch {
    expired: fn() -> bool,
    attempts: u32,
    asked: Instant,
}

/// Called by PCRE2 at the start of each attempt to match, and for callouts of the pattern itself.
unsafe extern "C" fn on_attempt(_: *mut c_void, data: *mut c_void) -> c_int {
    // SAFETY: `find` passes its `Watch` here, which is alive and not used by anything else while
    // PCRE2 runs.
    let watch = unsafe { &mut *data.cast::<Watch>() };
    watch.attempts = watch.attempts.wrapping_add(1);
    if !watch.attempts.is_multiple_of(ATTEMPTS) || watch.asked.elapsed() < INTERVAL {
        return 0;
    }
    watch.asked = Instant::now();
    if (watch.expired)() { ERROR_CALLOUT } else { 0 }
}

/// Length of the settings such as `(*UTF)` and `(*LIMIT_MATCH=9)`, which must come first.
fn settings(pattern: &[u8]) -> usize {
    let mut at = 0;
    while let Some(item) = pattern[at..].strip_prefix(b"(*") {
        let name = |b: &&u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_=".contains(b);
        let len = item.iter().take_while(name).count();
        if len == 0 || item.get(len) != Some(&b')') {
            break;
        }
        at += len + 3;
    }
    at
}

/// A compiled pattern.
pub struct Regex {
    /// Never null; freed once, in `drop`. The pointer keeps the type off other threads.
    code: *mut Code,
    utf: bool,
    groups: usize,
    names: Vec<(Vec<u8>, usize)>,
}

impl Regex {
    /// Compile a pattern, without delimiters. The error is PCRE2's message and offset.
    pub fn new(pattern: &[u8], options: u32) -> Result<Self, String> {
        let start = settings(pattern);
        let pattern = [&pattern[..start], CALLOUT, &pattern[start..]].concat();
        let mut error: c_int = 0;
        let mut offset: usize = 0;
        // SAFETY: `pattern` is valid for its length (PCRE2 copies what it needs), both
        // out-pointers are live locals, and a null context selects the defaults.
        let code = unsafe {
            pcre2_compile_8(
                pattern.as_ptr(),
                pattern.len(),
                options,
                &mut error,
                &mut offset,
                ptr::null_mut(),
            )
        };
        if code.is_null() {
            let mut buf = [0u8; 256];
            // SAFETY: PCRE2 writes at most `buf.len()` bytes and returns how many, or an error.
            let len = unsafe { pcre2_get_error_message_8(error, buf.as_mut_ptr(), buf.len()) };
            let len = usize::try_from(len).unwrap_or(0).min(buf.len());
            let msg = String::from_utf8_lossy(&buf[..len]);
            if offset > start {
                offset = offset.saturating_sub(CALLOUT.len()).max(start);
            }
            return Err(format!("{msg} at offset {offset}"));
        }
        let mut regex = Self {
            code,
            utf: options & UTF != 0,
            groups: 1,
            names: Vec::new(),
        };
        regex.groups += regex.number(INFO_CAPTURECOUNT);
        let rows = regex.number(INFO_NAMECOUNT);
        let width = regex.number(INFO_NAMEENTRYSIZE);
        let mut table: *const u8 = ptr::null();
        // SAFETY: this item's result is a pointer, and `table` is one.
        unsafe { pcre2_pattern_info_8(code, INFO_NAMETABLE, (&raw mut table).cast::<c_void>()) };
        if rows > 0 && width > 2 && !table.is_null() {
            // SAFETY: the table has `rows` rows of `width` bytes and belongs to `code`, which is
            // alive. The names are copied out of it here.
            let table = unsafe { std::slice::from_raw_parts(table, rows * width) };
            for row in table.chunks_exact(width) {
                let group = usize::from(u16::from_be_bytes([row[0], row[1]]));
                let name = row[2..].split(|b| *b == 0).next().unwrap_or_default();
                regex.names.push((name.to_vec(), group));
            }
        }
        Ok(regex)
    }

    /// Only for the items used here, whose result is a `uint32_t`.
    fn number(&self, item: u32) -> usize {
        let mut value: u32 = 0;
        // SAFETY: `self.code` is live and the result of these items is a `uint32_t`.
        unsafe { pcre2_pattern_info_8(self.code, item, (&raw mut value).cast::<c_void>()) };
        value as usize
    }

    /// Bytes PCRE2 has allocated for the compiled pattern.
    pub fn size(&self) -> usize {
        let mut value: usize = 0;
        // SAFETY: `self.code` is live and the result of this item is a `size_t`.
        unsafe { pcre2_pattern_info_8(self.code, INFO_SIZE, (&raw mut value).cast::<c_void>()) };
        value
    }

    /// Number of groups, counting the whole match.
    pub fn groups(&self) -> usize {
        self.groups
    }

    /// Names with their group numbers.
    pub fn names(&self) -> &[(Vec<u8>, usize)] {
        &self.names
    }

    pub fn is_utf(&self) -> bool {
        self.utf
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: `self.code` came from `pcre2_compile` and is freed only here.
        unsafe { pcre2_code_free_8(self.code) };
    }
}

/// Repeated matching of one pattern against one subject.
pub struct Search<'a> {
    regex: &'a Regex,
    subject: &'a [u8],
    /// Both never null, freed once in `drop`.
    data: *mut MatchData,
    limits: *mut MatchContext,
    watch: Option<Watch>,
    /// Offset from which the subject is known to be valid UTF-8.
    valid_from: Option<usize>,
    /// Groups the last successful match has set.
    found: usize,
}

impl<'a> Search<'a> {
    pub fn new(
        regex: &'a Regex,
        subject: &'a [u8],
        match_limit: u32,
        depth_limit: u32,
        expired: Expired,
    ) -> Self {
        // SAFETY: `regex.code` is live; null contexts select the default allocator.
        let (data, limits) = unsafe {
            (
                pcre2_match_data_create_from_pattern_8(regex.code, ptr::null_mut()),
                pcre2_match_context_create_8(ptr::null_mut()),
            )
        };
        assert!(!data.is_null() && !limits.is_null(), "out of memory");
        // SAFETY: `limits` was just created. These calls only store a number in it.
        unsafe {
            pcre2_set_match_limit_8(limits, match_limit);
            pcre2_set_depth_limit_8(limits, depth_limit);
            pcre2_set_heap_limit_8(limits, HEAP_LIMIT_KIB);
        }
        Self {
            regex,
            subject,
            data,
            limits,
            watch: expired.map(|expired| Watch {
                expired,
                attempts: 0,
                asked: Instant::now(),
            }),
            valid_from: None,
            found: 0,
        }
    }

    /// Look for a match at or after `from`. With `after_empty`, only for one that starts right
    /// there and is not empty, as is right after an empty match.
    pub fn find(&mut self, from: usize, after_empty: bool) -> Result<bool, MatchError> {
        self.found = 0;
        if from > self.subject.len() {
            return Err(MatchError::Other);
        }
        let mut options = if after_empty {
            NOTEMPTY_ATSTART | ANCHORED
        } else {
            0
        };
        // Checked once per subject. Both conditions are what PCRE2 requires without its check.
        let within = self.subject.get(from).is_some_and(|b| b & 0xc0 == 0x80);
        if self.valid_from.is_some_and(|valid| from >= valid) && !within {
            options |= NO_UTF_CHECK;
        }
        // SAFETY: the subject is valid for its length and `from` is within it. `data` was made
        // for this pattern. If PCRE2 is told to skip its UTF-8 check, an earlier call has done it
        // for this part of the subject, and `from` is not inside a character.
        // `limits` is live, and `self.watch` stays where it is until the match is over.
        let result = unsafe {
            if let Some(watch) = &mut self.watch {
                let watch = ptr::from_mut(watch).cast::<c_void>();
                pcre2_set_callout_8(self.limits, Some(on_attempt), watch);
            }
            pcre2_match_8(
                self.regex.code,
                self.subject.as_ptr(),
                self.subject.len(),
                from,
                options,
                self.data,
                self.limits,
            )
        };
        if result >= 0 || result == ERROR_NOMATCH {
            self.valid_from = Some(self.valid_from.map_or(from, |v| v.min(from)));
        }
        match result {
            ERROR_NOMATCH => Ok(false),
            ERROR_MATCHLIMIT | ERROR_HEAPLIMIT => Err(MatchError::MatchLimit),
            ERROR_CALLOUT => Err(MatchError::Expired),
            ERROR_DEPTHLIMIT => Err(MatchError::DepthLimit),
            ERROR_BADUTFOFFSET => Err(MatchError::BadOffset),
            -23..=-3 => Err(MatchError::BadUtf8),
            n => {
                self.found = usize::try_from(n).map_err(|_| MatchError::Other)?;
                Ok(true)
            }
        }
    }

    /// Number of groups up to the last one the match has set.
    pub fn found(&self) -> usize {
        self.found
    }

    /// Start and end of a group of the last match, if it took part in it.
    pub fn group(&self, i: usize) -> Option<(usize, usize)> {
        if i >= self.found {
            return None;
        }
        // SAFETY: `data` is live, and its vector has a pair for each group of the pattern. The
        // last call to PCRE2 set the first `found` of them.
        let (start, end) = unsafe {
            let pairs = pcre2_get_ovector_pointer_8(self.data);
            (*pairs.add(2 * i), *pairs.add(2 * i + 1))
        };
        // `\K` in a lookahead can put the start after the end.
        (start <= end && end <= self.subject.len()).then_some((start, end))
    }
}

impl Drop for Search<'_> {
    fn drop(&mut self) {
        // SAFETY: both were created in `new` and are freed only here.
        unsafe {
            pcre2_match_data_free_8(self.data);
            pcre2_match_context_free_8(self.limits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search<'a>(regex: &'a Regex, subject: &'a [u8]) -> Search<'a> {
        Search::new(regex, subject, 1_000_000, 100_000, Some(|| false))
    }

    #[test]
    fn a_match_ends_when_the_time_is_up() {
        let subject = [b'a'; 100_000];
        // Each place takes 200 steps, far from the limit for one.
        for pattern in ["(?:a{1,200}|b)[cd]", "(*UTF)(*UCP)(?:b|a{1,200})[cd]"] {
            let re = Regex::new(pattern.as_bytes(), 0).unwrap();
            let mut late = Search::new(&re, &subject, 1_000_000, 100_000, Some(|| true));
            assert_eq!(late.find(0, false), Err(MatchError::Expired), "{pattern}");
            assert_eq!(search(&re, &subject).find(0, false), Ok(false));
        }
    }

    #[test]
    fn errors_are_placed_in_the_pattern_as_written() {
        let offset = |pattern: &[u8]| {
            let error = Regex::new(pattern, 0).err().expect("an error");
            error.rsplit(' ').next().unwrap().parse::<usize>().unwrap()
        };
        assert_eq!(offset(b"*a"), 0);
        assert_eq!(offset(b"(*UTF8)*a"), 7);
        assert_eq!(offset(b"a("), 2);
        assert_eq!(offset(b"(*UTF8)a("), 9);
    }

    #[test]
    fn names_groups_and_offsets() {
        let re = Regex::new(b"(?<word>[a-z]+)=(?<num>\\d+)|(x)", CASELESS).unwrap();
        assert_eq!(re.groups(), 4);
        assert_eq!(re.names(), &[(b"num".to_vec(), 2), (b"word".to_vec(), 1)]);
        let mut s = search(&re, b"-- Foo=12");
        assert_eq!(s.find(0, false), Ok(true));
        assert_eq!((s.found(), s.group(0), s.group(3)), (3, Some((3, 9)), None));
        assert_eq!((s.group(1), s.group(2)), (Some((3, 6)), Some((7, 9))));
        assert_eq!(s.find(9, false), Ok(false));
        assert_eq!(s.group(0), None);
        assert_eq!(s.find(10, false), Err(MatchError::Other));
    }

    #[test]
    fn utf8_is_checked_wherever_a_search_starts() {
        let long = Regex::new(&b"abc".repeat(5000), 0).unwrap();
        assert!((15_000..100_000).contains(&long.size()), "{}", long.size());
        let re = Regex::new(b".", UTF).unwrap();
        let mut s = search(&re, "aé€".as_bytes());
        assert_eq!(s.find(3, false), Ok(true));
        assert_eq!(s.group(0), Some((3, 6)));
        assert_eq!(s.find(2, false), Err(MatchError::BadOffset));
        assert_eq!(s.find(0, false), Ok(true));
        assert_eq!(s.find(4, false), Err(MatchError::BadOffset));
        assert_eq!(
            search(&re, b"a\xff").find(0, false),
            Err(MatchError::BadUtf8)
        );
        // Only what lies before the offset is damaged.
        let mut s = search(&re, b"\xffabc");
        assert_eq!(s.find(1, false), Ok(true));
        assert_eq!(s.find(0, false), Err(MatchError::BadUtf8));
    }

    #[test]
    fn limits_and_errors() {
        let re = Regex::new(b"(a+)+$", 0).unwrap();
        let subject = [&[b'a'; 40][..], b"!"].concat();
        let mut s = Search::new(&re, &subject, 1000, 100_000, None);
        assert_eq!(s.find(0, false), Err(MatchError::MatchLimit));
        let error = Regex::new(b"(a", 0).err().unwrap();
        assert_eq!(error, "missing closing parenthesis at offset 2");
        let re = Regex::new(b"(?=ab\\K)", 0).unwrap_or_else(|_| Regex::new(b"", 0).unwrap());
        let mut s = search(&re, b"ab");
        let _ = s.find(0, false);
        assert!(s.group(0).is_none_or(|(start, end)| start <= end));
    }
}
