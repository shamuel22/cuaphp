//! INI directives cuaPHP knows.
//!
//! `ini_get()` returns `false` for anything not listed here, and `ini_set()` refuses directives
//! whose value cuaPHP cannot honour, instead of pretending they took effect.

use std::collections::BTreeMap;
use std::time::Duration;

/// Who may change a directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Configuration (`-d`) and `ini_set()`.
    All,
    /// Configuration only.
    System,
    /// Reports how cuaPHP behaves; no other value is implemented.
    Fixed,
}

const DIRECTIVES: &[(&str, &str, Scope)] = &[
    ("allow_url_fopen", "0", Scope::Fixed),
    ("allow_url_include", "0", Scope::Fixed),
    ("auto_detect_line_endings", "0", Scope::Fixed),
    ("date.timezone", "UTC", Scope::All),
    ("default_charset", "UTF-8", Scope::Fixed),
    ("default_mimetype", "text/html", Scope::Fixed),
    ("disable_functions", "", Scope::Fixed),
    ("display_errors", "stderr", Scope::All),
    ("error_append_string", "", Scope::Fixed),
    ("error_log", "", Scope::Fixed),
    ("error_prepend_string", "", Scope::Fixed),
    ("error_reporting", "30719", Scope::All),
    ("fatal_error_backtraces", "1", Scope::All),
    ("file_uploads", "0", Scope::Fixed),
    ("html_errors", "0", Scope::Fixed),
    ("ignore_user_abort", "0", Scope::All),
    ("include_path", ".:", Scope::Fixed),
    ("log_errors", "0", Scope::Fixed),
    ("max_execution_time", "0", Scope::All),
    ("max_input_vars", "1000", Scope::System),
    ("memory_limit", "128M", Scope::All),
    ("open_basedir", "", Scope::Fixed),
    ("output_buffering", "0", Scope::System),
    ("output_handler", "", Scope::Fixed),
    ("pcre.backtrack_limit", "1000000", Scope::All),
    ("pcre.recursion_limit", "100000", Scope::All),
    ("post_max_size", "16M", Scope::System),
    ("precision", "14", Scope::Fixed),
    ("serialize_precision", "-1", Scope::Fixed),
    ("session.cache_expire", "180", Scope::All),
    ("session.cache_limiter", "nocache", Scope::All),
    ("session.cookie_domain", "", Scope::All),
    ("session.cookie_httponly", "1", Scope::All),
    ("session.cookie_lifetime", "0", Scope::All),
    ("session.cookie_partitioned", "0", Scope::All),
    ("session.cookie_path", "/", Scope::All),
    ("session.cookie_samesite", "", Scope::All),
    ("session.cookie_secure", "0", Scope::All),
    ("session.gc_divisor", "100", Scope::All),
    ("session.gc_maxlifetime", "1440", Scope::All),
    ("session.gc_probability", "1", Scope::All),
    ("session.name", "CPHPSESSID", Scope::All),
    ("session.save_handler", "files", Scope::Fixed),
    ("session.use_cookies", "1", Scope::Fixed),
    ("session.use_only_cookies", "1", Scope::Fixed),
    ("session.use_strict_mode", "1", Scope::Fixed),
    ("session.use_trans_sid", "0", Scope::Fixed),
    ("short_open_tag", "0", Scope::Fixed),
    ("zend.assertions", "-1", Scope::Fixed),
];

/// Effective directive values of one VM.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IniSettings {
    overrides: BTreeMap<&'static str, String>,
    configured: BTreeMap<&'static str, String>,
}

fn directive(name: &str) -> Option<&'static (&'static str, &'static str, Scope)> {
    DIRECTIVES
        .binary_search_by(|(n, _, _)| (*n).cmp(name))
        .ok()
        .map(|i| &DIRECTIVES[i])
}

impl IniSettings {
    /// Apply configuration (`-d name=value`). Returns false if cuaPHP does not implement the
    /// directive or that value of it.
    pub fn configure(&mut self, name: &str, value: &str) -> bool {
        let Some((key, default, scope)) = directive(name) else {
            return false;
        };
        let value = normalize(key, value);
        if *scope == Scope::Fixed {
            return value == *default;
        }
        if !is_acceptable(key, &value) {
            return false;
        }
        self.configured.insert(key, value);
        true
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        let (key, default, _) = directive(name)?;
        Some(
            self.overrides
                .get(key)
                .or_else(|| self.configured.get(key))
                .map_or(default, String::as_str),
        )
    }

    /// `ini_set()`: the previous value, or `None` if the change is refused.
    pub fn set(&mut self, name: &str, value: &str) -> Option<String> {
        let old = self.get(name)?.to_string();
        let (key, _, scope) = directive(name)?;
        let value = normalize(key, value);
        if !is_acceptable(key, &value) {
            return None;
        }
        match scope {
            Scope::All => {
                self.overrides.insert(key, value);
                Some(old)
            }
            _ => (value == old).then_some(old),
        }
    }

    /// Whether a value would lift the time or memory limit above the configured one.
    pub(crate) fn exceeds_configured_limit(&self, name: &str, value: &str) -> bool {
        // Limits that stand for none at all.
        let unlimited = match name {
            "memory_limit" => |n: i64| n < 0,
            "max_execution_time" => |n: i64| n <= 0,
            _ => return false,
        };
        let configured = self.configured.get(name).map(String::as_str);
        let default = directive(name).map(|d| d.1);
        let max = parse_quantity(configured.or(default).unwrap_or(""));
        let new = parse_quantity(&normalize(name, value));
        !unlimited(max) && (unlimited(new) || new > max)
    }

    /// `ini_restore()`.
    pub fn restore(&mut self, name: &str) {
        self.overrides.remove(name);
    }

    /// Directives set by configuration.
    pub(crate) fn configured(&self) -> impl Iterator<Item = (&str, &str)> {
        self.configured.iter().map(|(k, v)| (*k, v.as_str()))
    }

    pub fn names() -> impl Iterator<Item = &'static str> {
        DIRECTIVES.iter().map(|(n, _, _)| *n)
    }

    /// `memory_limit` in bytes, `None` for unlimited (`-1`).
    pub fn memory_limit(&self) -> Option<usize> {
        Self::parse_memory_limit(self.get("memory_limit").unwrap_or("-1"))
    }

    /// Parse a `memory_limit` value into bytes, or `None` for unlimited (`-1`).
    pub(crate) fn parse_memory_limit(value: &str) -> Option<usize> {
        let n = parse_quantity(&normalize("memory_limit", value));
        usize::try_from(n).ok()
    }

    /// Configured (or default) `memory_limit` in bytes, ignoring script `ini_set` overrides.
    pub(crate) fn configured_memory_limit(&self) -> Option<usize> {
        let configured = self.configured.get("memory_limit").map(String::as_str);
        let default = directive("memory_limit").map(|d| d.1);
        Self::parse_memory_limit(configured.or(default).unwrap_or("-1"))
    }

    /// `max_execution_time`, `None` for unlimited (`0`).
    pub fn max_execution_time(&self) -> Option<Duration> {
        seconds(self.get("max_execution_time"))
    }

    /// The same as the operator configured it, whatever the script has set.
    pub(crate) fn configured_execution_time(&self) -> Option<Duration> {
        seconds(
            self.configured
                .get("max_execution_time")
                .map(String::as_str),
        )
    }

    /// A directive that holds a number.
    pub fn number(&self, name: &str) -> i64 {
        self.get(name).map_or(0, parse_quantity)
    }

    pub fn error_reporting(&self) -> i64 {
        parse_quantity(self.get("error_reporting").unwrap_or("30719"))
    }

    pub fn display_errors(&self) -> DisplayErrors {
        match self.get("display_errors").unwrap_or("") {
            "stderr" => DisplayErrors::Stderr,
            "" | "0" => DisplayErrors::Off,
            _ => DisplayErrors::Stdout,
        }
    }
}

/// Destination of diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayErrors {
    Off,
    /// cuaPHP default: diagnostics never mix with program output.
    Stderr,
    Stdout,
}

fn seconds(limit: Option<&str>) -> Option<Duration> {
    let n = parse_quantity(limit.unwrap_or("0"));
    u64::try_from(n)
        .ok()
        .filter(|n| *n > 0)
        .map(Duration::from_secs)
}

/// Whether PHP allows the value.
fn is_acceptable(key: &str, value: &str) -> bool {
    match key {
        "date.timezone" => crate::date::is_identifier(value),
        "session.name" => {
            value.parse::<f64>().is_err()
                && !value.is_empty()
                && !value.contains(|c| "=,;.[ \t\r\n\x0b\x0c\0".contains(c))
        }
        // They become part of a header.
        "session.cookie_path" | "session.cookie_domain" | "session.cookie_samesite" => {
            !value.contains(|c| ",; \t\r\n\x0b\x0c\0".contains(c))
        }
        _ => true,
    }
}

fn normalize(key: &str, value: &str) -> String {
    let lower = value.trim().to_ascii_lowercase();
    match lower.as_str() {
        "on" | "yes" | "true" => "1".to_string(),
        "off" | "no" | "false" | "none" => {
            if key == "display_errors" {
                "0".to_string()
            } else {
                String::new()
            }
        }
        _ if key == "error_reporting" && lower == "e_all" => "30719".to_string(),
        _ => value.trim().to_string(),
    }
}

/// PHP shorthand byte notation: `128M`, `1G`, `-1`.
pub fn parse_quantity(s: &str) -> i64 {
    let s = s.trim();
    let digits_end = s
        .char_indices()
        .find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && matches!(c, '-' | '+'))))
        .map_or(s.len(), |(i, _)| i);
    let n: i64 = s[..digits_end].parse().unwrap_or(0);
    let unit = match s.as_bytes().last() {
        Some(b'k' | b'K') => 1 << 10,
        Some(b'm' | b'M') => 1 << 20,
        Some(b'g' | b'G') => 1 << 30,
        _ => 1,
    };
    n.saturating_mul(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directives_are_sorted_for_binary_search() {
        assert!(DIRECTIVES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn precedence_scope_and_restore() {
        let mut ini = IniSettings::default();
        assert_eq!(ini.memory_limit(), Some(128 << 20));
        assert!(ini.configure("memory_limit", "1G"));
        assert_eq!(ini.set("memory_limit", "-1").as_deref(), Some("1G"));
        assert_eq!(ini.memory_limit(), None);
        ini.restore("memory_limit");
        assert_eq!(ini.memory_limit(), Some(1 << 30));
        for (value, exceeds) in [
            ("1G", false),
            ("1048576k", false),
            ("0", false),
            ("1073741825", true),
            ("2G", true),
            ("-1", true),
            ("-9223372036854775809", false),
            ("99999999999G", true),
        ] {
            let found = ini.exceeds_configured_limit("memory_limit", value);
            assert_eq!(found, exceeds, "{value}");
        }
        assert!(!ini.exceeds_configured_limit("max_execution_time", "0"));
        assert!(ini.configure("max_execution_time", "5"));
        for (value, exceeds) in [
            ("5", false),
            ("1", false),
            ("6", true),
            ("0", true),
            ("-1", true),
        ] {
            let found = ini.exceeds_configured_limit("max_execution_time", value);
            assert_eq!(found, exceeds, "{value}");
        }
        assert!(ini.exceeds_configured_limit("max_execution_time", "off"));
        assert_eq!(ini.get("no.such"), None);
        assert_eq!(ini.set("precision", "17"), None);
        assert!(!ini.configure("open_basedir", "/tmp"));
    }
}
