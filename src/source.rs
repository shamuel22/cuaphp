use std::path::{Path, PathBuf};

/// Byte offset span within a `SourceFile` (`start..end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }
}

/// 1-based line and column (in bytes) inside a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCol {
    pub line: u32,
    pub col: u32,
}

/// Raw-byte PHP source file. Never assumes UTF-8 validity.
#[derive(Debug, Clone)]
pub struct SourceFile {
    path: PathBuf,
    bytes: Vec<u8>,
    line_starts: Vec<usize>,
}

impl SourceFile {
    pub fn new(path: PathBuf, bytes: Vec<u8>) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self {
            path,
            bytes,
            line_starts,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Resolve a byte offset into a 1-based line and column.
    pub fn line_col(&self, offset: usize) -> LineCol {
        let clamped = offset.min(self.bytes.len());
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        LineCol {
            line: (line_idx + 1) as u32,
            col: (clamped - line_start + 1) as u32,
        }
    }
}
