use std::io::{self, Write};
use std::path::PathBuf;

use crate::source::LineCol;

/// Severity level of an engine or PHP diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    ParseError,
    CompileError,
    Warning,
    RuntimeError,
    LimitExceeded,
    InternalError,
}

/// Structured diagnostic preserving file identity and source location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub message: String,
    pub path: Option<PathBuf>,
    pub location: Option<LineCol>,
    /// Replaces the prefix derived from `kind` (e.g. `Notice`).
    pub label: Option<&'static str>,
}

impl Diagnostic {
    pub fn parse_error(message: impl Into<String>, path: PathBuf, location: LineCol) -> Self {
        Self {
            kind: DiagnosticKind::ParseError,
            message: message.into(),
            path: Some(path),
            location: Some(location),
            label: None,
        }
    }

    pub fn compile_error(message: impl Into<String>, path: PathBuf, location: LineCol) -> Self {
        Self {
            kind: DiagnosticKind::CompileError,
            message: message.into(),
            path: Some(path),
            location: Some(location),
            label: None,
        }
    }

    pub fn warning(message: impl Into<String>, path: Option<PathBuf>, line: Option<u32>) -> Self {
        Self {
            kind: DiagnosticKind::Warning,
            message: message.into(),
            path,
            location: line.map(|l| LineCol { line: l, col: 1 }),
            label: None,
        }
    }

    pub fn runtime_error(
        message: impl Into<String>,
        path: Option<PathBuf>,
        line: Option<u32>,
    ) -> Self {
        Self {
            kind: DiagnosticKind::RuntimeError,
            message: message.into(),
            path,
            location: line.map(|l| LineCol { line: l, col: 1 }),
            label: None,
        }
    }

    pub fn limit_exceeded(message: impl Into<String>) -> Self {
        Self {
            kind: DiagnosticKind::LimitExceeded,
            message: message.into(),
            path: None,
            location: None,
            label: None,
        }
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self {
            kind: DiagnosticKind::InternalError,
            message: message.into(),
            path: None,
            location: None,
            label: None,
        }
    }

    /// Format diagnostic matching PHP CLI (`display_errors=stderr`, `html_errors=0`).
    pub fn format_cli(&self) -> Vec<u8> {
        let prefix = self.label.unwrap_or(match self.kind {
            DiagnosticKind::ParseError => "Parse error",
            DiagnosticKind::CompileError => "Fatal error",
            DiagnosticKind::Warning => "Warning",
            DiagnosticKind::RuntimeError => "Fatal error",
            DiagnosticKind::LimitExceeded => "Fatal error",
            DiagnosticKind::InternalError => "Internal error",
        });
        let mut out = format!("{prefix}: {}", self.message);
        if let Some(path) = &self.path {
            out.push_str(&format!(" in {}", path.display()));
            if let Some(loc) = self.location {
                out.push_str(&format!(" on line {}", loc.line));
            }
        }
        out.push('\n');
        out.into_bytes()
    }
}

/// Host I/O abstraction injected into the VM for testability and isolation.
pub trait Host {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Diagnostics hidden from the user (`display_errors=0`). Services write them to their log.
    fn log(&mut self, _bytes: &[u8]) {}

    /// Whether the client of the current request has gone away.
    fn client_aborted(&self) -> bool {
        false
    }

    /// Status and headers of an HTTP response; called once, before its first body byte.
    fn begin_response(&mut self, _status: u16, _headers: &[(String, String)]) -> io::Result<()> {
        Ok(())
    }

    /// A whole response whose length is known, sent when the script has finished.
    fn complete_response(
        &mut self,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
    ) -> io::Result<()> {
        self.begin_response(status, headers)?;
        self.write_stdout(body)
    }
}

/// Standard OS stdio host writing raw bytes directly without UTF-8 conversion.
pub struct StdHost;

impl Host for StdHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(bytes)?;
        stdout.flush()
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut stderr = io::stderr().lock();
        stderr.write_all(bytes)?;
        stderr.flush()
    }
}

/// In-memory byte buffer host for deterministic unit and integration tests.
#[derive(Debug, Default, Clone)]
pub struct BufferHost {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Host for BufferHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stdout.extend_from_slice(bytes);
        Ok(())
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stderr.extend_from_slice(bytes);
        Ok(())
    }
}
