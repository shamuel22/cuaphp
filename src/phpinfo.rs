//! Built-in `phpinfo()` renderer (CLI plain text and HTTP HTML).
//!
//! Renders honest, live PHPX runtime state with strict HTML escaping on all
//! dynamic/request-derived values (`$_SERVER`, `$_GET`, `$_POST`, `$_COOKIE`).

use std::fmt::Write as _;
use std::sync::OnceLock;

use crate::ext_hash::base64_encode;
use crate::heap::{ArrayKey, Heap};
use crate::value::Value;
use crate::vm::Vm;

const PHPX_LOGO_PNG: &[u8] = include_bytes!("../assets/logo-phpinfo.png");
static PHPX_LOGO_DATA_URI: OnceLock<String> = OnceLock::new();

fn phpx_logo_data_uri() -> &'static str {
    PHPX_LOGO_DATA_URI.get_or_init(|| {
        let b64 = String::from_utf8(base64_encode(PHPX_LOGO_PNG)).unwrap_or_default();
        format!("data:image/png;base64,{b64}")
    })
}

pub const INFO_GENERAL: i64 = 1;
pub const INFO_CREDITS: i64 = 2;
pub const INFO_CONFIGURATION: i64 = 4;
pub const INFO_MODULES: i64 = 8;
pub const INFO_ENVIRONMENT: i64 = 16;
pub const INFO_VARIABLES: i64 = 32;
pub const INFO_LICENSE: i64 = 64;
pub const INFO_ALL: i64 = -1;

/// Names of the extensions PHPX implements: the one source for `phpx -m`,
/// `extension_loaded()` and `phpinfo()`.
pub fn extension_names() -> impl Iterator<Item = &'static str> {
    LOADED_MODULES.iter().map(|(name, _, _)| *name)
}

pub const LOADED_MODULES: &[(&str, &str, &str)] = &[
    (
        "Core",
        "enabled",
        "PHPX Register Bytecode VM (Safe Rust Core)",
    ),
    ("ctype", "enabled", "Pure safe-Rust character type checks"),
    (
        "date",
        "enabled",
        "DateTimeImmutable, DateTime, DateTimeZone, DateInterval",
    ),
    ("dom", "enabled", "DOMDocument XML/HTML tree API"),
    ("fileinfo", "enabled", "Magic-byte MIME detection (finfo_*)"),
    ("filter", "enabled", "filter_var validation & sanitization"),
    (
        "hash",
        "enabled",
        "Pure safe-Rust SHA-256, SHA-512, SHA-1, MD5, CRC32, HMAC, CSPRNG",
    ),
    ("json", "enabled", "Pure safe-Rust RFC 8259 encoder/decoder"),
    ("mbstring", "enabled", "UTF-8 multibyte string operations"),
    (
        "pcre",
        "enabled",
        "libpcre2-8 via audited FFI boundary (phpx-pcre2)",
    ),
    ("PDO", "enabled", "PDO drivers: sqlite, pgsql"),
    (
        "pdo_pgsql",
        "enabled",
        "Pure safe-Rust PostgreSQL v3.0 wire protocol driver",
    ),
    (
        "pdo_sqlite",
        "enabled",
        "libsqlite3 via audited FFI boundary (phpx-pdo-sqlite)",
    ),
    (
        "Reflection",
        "enabled",
        "ReflectionClass, ReflectionMethod, ReflectionProperty, ReflectionParameter, ReflectionAttribute",
    ),
    (
        "session",
        "enabled",
        "File-backed sessions, CSPRNG IDs, 0700/0600 permissions, HttpOnly cookie",
    ),
    (
        "SPL",
        "enabled",
        "stdClass, ArrayObject, SplStack, SplQueue, autoloaders",
    ),
    (
        "standard",
        "enabled",
        "Arrays, strings, math, streams, output buffering, HTTP helpers",
    ),
    (
        "tokenizer",
        "enabled",
        "token_get_all / token_name backed by PHPX lexer",
    ),
    ("xml", "enabled", "XML parser utilities"),
    (
        "zlib",
        "enabled",
        "libz via audited FFI boundary (phpx-zlib)",
    ),
];

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#039;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_value_preview(val: &Value, heap: &Heap) -> String {
    match heap.deref_value(val) {
        Value::Undefined | Value::Null => "no value".to_string(),
        Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Value::Int(n) => n.to_string(),
        Value::Resource(n) => format!("Resource id #{n}"),
        Value::Float(f) => format!("{f}"),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        Value::Array(aid) => {
            let arr = heap.array(*aid);
            format!("Array ({} elements)", arr.len())
        }
        Value::Object(oid) => {
            let name = String::from_utf8_lossy(&heap.object(*oid).class_name);
            format!("Object ({name})")
        }
        Value::Closure(_) => "Closure".to_string(),
        Value::Exception(_) => "Throwable".to_string(),
        Value::Generator(_) => "Generator".to_string(),
        Value::WeakRef(_) => "WeakReference".to_string(),
        Value::Ref(_) => unreachable!(),
    }
}

fn collect_superglobal_entries(vm: &Vm, name: &[u8]) -> Vec<(String, String)> {
    let Some(&rid) = vm.superglobals.get(name) else {
        return Vec::new();
    };
    let Value::Array(aid) = vm.heap.ref_val(rid) else {
        return Vec::new();
    };
    let arr = vm.heap.array(*aid);
    let mut rows = Vec::with_capacity(arr.len());
    for (k, v) in arr.raw_entries().iter().flatten() {
        let key_str = match k {
            ArrayKey::Int(n) => n.to_string(),
            ArrayKey::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        };
        rows.push((key_str, format_value_preview(v, &vm.heap)));
    }
    rows
}

fn current_sapi(vm: &Vm) -> String {
    match vm.constants.get(b"PHP_SAPI".as_slice()) {
        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        _ => "cli".to_string(),
    }
}

/// Render `phpinfo()` output according to current SAPI (`cli` => plain text, HTTP => HTML).
pub fn render_phpinfo(vm: &Vm, flags: i64) -> String {
    let sapi = current_sapi(vm);
    let effective_flags = if flags == INFO_ALL { !0i64 } else { flags };
    if sapi == "cli" {
        render_text(vm, &sapi, effective_flags)
    } else {
        render_html(vm, &sapi, effective_flags)
    }
}

fn render_text(vm: &Vm, sapi: &str, flags: i64) -> String {
    let mut out = String::with_capacity(4096);
    let phpx_ver = env!("CARGO_PKG_VERSION");
    let system = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);

    out.push_str("phpinfo()\n");
    if (flags & INFO_GENERAL) != 0 {
        let _ = writeln!(out, "PHP Version => 8.5.14");
        let _ = writeln!(out);
        let _ = writeln!(out, "Runtime => PHPX {phpx_ver} (Safe Rust)");
        let _ = writeln!(out, "System => {system}");
        let _ = writeln!(out, "Server API => {sapi}");
        let _ = writeln!(out, "Core Engine => Register Bytecode VM (Safe Rust Core)");
        let _ = writeln!(
            out,
            "Isolation Model => Strict per-request VM (zero shared PHP heap)"
        );
        let _ = writeln!(out, "Loaded Extensions => {}", LOADED_MODULES.len());
    }

    if (flags & INFO_CONFIGURATION) != 0 {
        let _ = writeln!(out);
        let _ = writeln!(out, "Configuration");
        let _ = writeln!(out);
        let _ = writeln!(out, "Core");
        let _ = writeln!(out, "default_timezone => {}", vm.default_timezone);
        let _ = writeln!(out, "error_reporting => 30719");
        let _ = writeln!(out, "output_buffering => {}", vm.ob_stack.len());
        let _ = writeln!(
            out,
            "session.save_path => {}",
            vm.http.session_dir.display()
        );
        let _ = writeln!(out, "session.name => PHPXSESSID");
        let _ = writeln!(out, "session.cookie_httponly => On");
    }

    if (flags & INFO_MODULES) != 0 {
        let _ = writeln!(out);
        let _ = writeln!(out, "Loaded Modules");
        for (name, status, detail) in LOADED_MODULES {
            let _ = writeln!(out, "{name} => {status} ({detail})");
        }
    }

    if (flags & INFO_VARIABLES) != 0 {
        let _ = writeln!(out);
        let _ = writeln!(out, "PHP Variables");
        for (label, sg) in [
            ("$_SERVER", b"_SERVER".as_slice()),
            ("$_GET", b"_GET".as_slice()),
            ("$_POST", b"_POST".as_slice()),
            ("$_COOKIE", b"_COOKIE".as_slice()),
        ] {
            for (k, v) in collect_superglobal_entries(vm, sg) {
                let _ = writeln!(out, "{label}['{k}'] => {v}");
            }
        }
    }

    if (flags & INFO_LICENSE) != 0 {
        let _ = writeln!(out);
        let _ = writeln!(out, "PHPX License");
        let _ = writeln!(
            out,
            "MIT License — Independent Rust PHP 8.5 runtime (https://github.com/shamuel22/phpx)"
        );
    }

    out
}

fn push_kv_row(out: &mut String, key: &str, val: &str) {
    let _ = writeln!(
        out,
        "<tr><td class=\"e\">{}</td><td class=\"v\">{}</td></tr>",
        escape_html(key),
        escape_html(val)
    );
}

fn render_html(vm: &Vm, sapi: &str, flags: i64) -> String {
    let phpx_ver = env!("CARGO_PKG_VERSION");
    let system = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    let session_dir = vm.http.session_dir.display().to_string();
    let logo_uri = phpx_logo_data_uri();

    let mut out = String::with_capacity(42_000);
    out.push_str(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>PHP 8.5.14 — PHPX phpinfo()</title>
<style>
:root {
  --bg: #f4f5f7;
  --surface: #ffffff;
  --ink: #1e2430;
  --muted: #5a6478;
  --border: #d5dae3;
  --header-bg: #272e4f;
  --header-accent: #e06c3a;
  --col-key: #e8ecf5;
  --col-val: #fafbfd;
  --badge-bg: #eef7f1;
  --badge-ink: #17693a;
}
* { box-sizing: border-box; }
body {
  margin: 0;
  padding: 24px 16px 48px;
  background: var(--bg);
  color: var(--ink);
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, sans-serif;
  font-size: 14px;
  line-height: 1.45;
}
.center {
  max-width: 960px;
  margin: 0 auto;
}
.hero {
  background: linear-gradient(135deg, #1f2544 0%, #313a66 65%, #3d3257 100%);
  color: #ffffff;
  border-radius: 10px;
  padding: 20px 26px;
  margin-bottom: 20px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  box-shadow: 0 6px 20px rgba(24, 30, 56, 0.14);
  border-bottom: 4px solid var(--header-accent);
}
.hero-brand {
  min-width: 0;
}
.hero h1 {
  margin: 0 0 4px;
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.02em;
}
.hero .sub {
  margin: 0;
  color: #cfd6f0;
  font-size: 13.5px;
}
.hero .pills {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  justify-content: flex-end;
  flex-shrink: 0;
}
.pill {
  background: rgba(255, 255, 255, 0.12);
  border: 1px solid rgba(255, 255, 255, 0.22);
  color: #fff;
  padding: 5px 12px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
}
.pill.rust {
  background: rgba(224, 108, 58, 0.26);
  border-color: rgba(224, 108, 58, 0.68);
}
.runtime-cell {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  line-height: 1.3;
}
.runtime-logo {
  width: 22px;
  height: 22px;
  flex-shrink: 0;
  object-fit: contain;
  display: block;
}
h2 {
  margin: 26px 0 10px;
  font-size: 18px;
  font-weight: 700;
  color: var(--header-bg);
  text-align: center;
}
table {
  width: 100%;
  border-collapse: collapse;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
  margin-bottom: 16px;
  box-shadow: 0 1px 4px rgba(16, 24, 40, 0.05);
}
th {
  background: var(--header-bg);
  color: #ffffff;
  text-align: left;
  padding: 9px 12px;
  font-size: 13px;
  font-weight: 600;
}
td {
  padding: 7px 12px;
  border-top: 1px solid var(--border);
  vertical-align: middle;
  word-break: break-word;
}
td.e {
  width: 30%;
  background: var(--col-key);
  font-weight: 600;
  color: #22293a;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12.5px;
}
table.vars-table td.e {
  width: 42%;
}
td.v {
  background: var(--col-val);
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12.5px;
  color: #1f2937;
}
td.s {
  width: 12%;
  text-align: center;
  background: var(--col-val);
}
.badge {
  display: inline-block;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--badge-bg);
  color: var(--badge-ink);
  font-weight: 600;
  font-size: 11.5px;
}
.footer {
  margin-top: 24px;
  padding: 14px 18px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  color: var(--muted);
  font-size: 12.5px;
  text-align: center;
}
.footer a {
  color: var(--header-bg);
  font-weight: 600;
  text-decoration: none;
}
.footer a:hover {
  color: var(--header-accent);
  text-decoration: underline;
}
</style>
</head>
<body>
<div class="center">
"#,
    );

    if (flags & INFO_GENERAL) != 0 {
        let _ = writeln!(
            out,
            r#"<div class="hero">
  <div class="hero-brand">
    <h1>PHP Version 8.5.14</h1>
    <p class="sub">PHPX {}</p>
  </div>
  <div class="pills">
    <span class="pill rust">Safe Rust Core</span>
    <span class="pill">{} Extensions</span>
  </div>
</div>"#,
            escape_html(phpx_ver),
            LOADED_MODULES.len()
        );

        out.push_str("<table><tbody>\n");
        let _ = writeln!(
            out,
            r#"<tr><td class="e">Runtime</td><td class="v"><span class="runtime-cell"><img class="runtime-logo" src="{logo_uri}" alt="PHPX"><span>PHPX {} (Safe Rust)</span></span></td></tr>"#,
            escape_html(phpx_ver)
        );
        push_kv_row(&mut out, "PHP Target Specification", "8.5.14");
        push_kv_row(&mut out, "System", &system);
        push_kv_row(&mut out, "Server API", sapi);
        push_kv_row(
            &mut out,
            "Engine Architecture",
            "Hand-written Lexer/Parser -> Register Bytecode Compiler -> VM + RC/Cycle GC",
        );
        push_kv_row(
            &mut out,
            "Memory Safety",
            "100% safe Rust core with isolated audited FFI boundaries",
        );
        push_kv_row(
            &mut out,
            "HTTP Isolation Model",
            "Fresh isolated VM per request (zero shared PHP heap, statics, or DB handles)",
        );
        push_kv_row(
            &mut out,
            "Loaded Extensions",
            &format!("{} active modules", LOADED_MODULES.len()),
        );
        out.push_str("</tbody></table>\n");
    }

    if (flags & INFO_CONFIGURATION) != 0 {
        out.push_str("<h2>Configuration &mdash; Core</h2>\n");
        out.push_str(
            "<table><thead><tr><th>Directive</th><th>Active Value</th></tr></thead><tbody>\n",
        );
        push_kv_row(&mut out, "default_timezone", &vm.default_timezone);
        push_kv_row(&mut out, "error_reporting", "30719 (E_ALL)");
        push_kv_row(
            &mut out,
            "output_buffering_level",
            &vm.ob_stack.len().to_string(),
        );
        push_kv_row(&mut out, "session.name", "PHPXSESSID");
        push_kv_row(&mut out, "session.save_path", &session_dir);
        push_kv_row(&mut out, "session.cookie_httponly", "On");
        push_kv_row(&mut out, "session.use_strict_mode", "On");
        push_kv_row(&mut out, "PDO drivers", "sqlite, pgsql");
        out.push_str("</tbody></table>\n");
    }

    if (flags & INFO_MODULES) != 0 {
        out.push_str("<h2>Loaded Modules</h2>\n");
        out.push_str(
            "<table><thead><tr><th>Extension</th><th>Status</th><th>Implementation</th></tr></thead><tbody>\n",
        );
        for (name, status, detail) in LOADED_MODULES {
            let _ = writeln!(
                out,
                "<tr><td class=\"e\">{}</td><td class=\"s\"><span class=\"badge\">{}</span></td><td class=\"v\">{}</td></tr>",
                escape_html(name),
                escape_html(status),
                escape_html(detail)
            );
        }
        out.push_str("</tbody></table>\n");
    }

    if (flags & INFO_VARIABLES) != 0 {
        out.push_str("<h2>PHP Variables</h2>\n");
        out.push_str(
            "<table class=\"vars-table\"><thead><tr><th>Variable</th><th>Value</th></tr></thead><tbody>\n",
        );
        let mut any = false;
        for (label, sg) in [
            ("$_SERVER", b"_SERVER".as_slice()),
            ("$_GET", b"_GET".as_slice()),
            ("$_POST", b"_POST".as_slice()),
            ("$_COOKIE", b"_COOKIE".as_slice()),
        ] {
            for (k, v) in collect_superglobal_entries(vm, sg) {
                any = true;
                push_kv_row(&mut out, &format!("{label}['{k}']"), &v);
            }
        }
        if !any {
            push_kv_row(&mut out, "(none)", "no request variables populated");
        }
        out.push_str("</tbody></table>\n");
    }

    if (flags & INFO_LICENSE) != 0 {
        out.push_str(
            r#"<div class="footer">
  <strong><a href="https://github.com/shamuel22/phpx" target="_blank" rel="noopener noreferrer">PHPX</a> License:</strong> MIT License &mdash; Independent PHP 8.5 runtime written in safe Rust.
</div>
"#,
        );
    }

    out.push_str("</div>\n</body>\n</html>\n");
    out
}
