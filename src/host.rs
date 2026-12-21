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
}

impl Diagnostic {
    pub fn parse_error(message: impl Into<String>, path: PathBuf, location: LineCol) -> Self {
        Self {
            kind: DiagnosticKind::ParseError,
            message: message.into(),
            path: Some(path),
            location: Some(location),
        }
    }

    pub fn compile_error(message: impl Into<String>, path: PathBuf, location: LineCol) -> Self {
        Self {
            kind: DiagnosticKind::CompileError,
            message: message.into(),
            path: Some(path),
            location: Some(location),
        }
    }

    pub fn warning(message: impl Into<String>, path: Option<PathBuf>, line: Option<u32>) -> Self {
        Self {
            kind: DiagnosticKind::Warning,
            message: message.into(),
            path,
            location: line.map(|l| LineCol { line: l, col: 1 }),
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
        }
    }

    pub fn limit_exceeded(message: impl Into<String>) -> Self {
        Self {
            kind: DiagnosticKind::LimitExceeded,
            message: message.into(),
            path: None,
            location: None,
        }
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self {
            kind: DiagnosticKind::InternalError,
            message: message.into(),
            path: None,
            location: None,
        }
    }

    /// Format diagnostic matching PHP CLI (`display_errors=stderr`, `html_errors=0`).
    pub fn format_cli(&self) -> Vec<u8> {
        let prefix = match self.kind {
            DiagnosticKind::ParseError => "Parse error",
            DiagnosticKind::CompileError => "Fatal error",
            DiagnosticKind::Warning => "Warning",
            DiagnosticKind::RuntimeError => "Fatal error",
            DiagnosticKind::LimitExceeded => "Fatal error",
            DiagnosticKind::InternalError => "Internal error",
        };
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
