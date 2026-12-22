#![forbid(unsafe_code)]

pub mod budget;
pub mod bytecode;
pub mod capability;
pub mod cli;
pub mod compiler;
mod constants;
mod dump;
pub mod ext_date;
mod ext_fs;
pub mod ext_hash;
pub mod ext_pcre;
mod ext_runtime;
pub mod ext_text;
pub mod heap;
pub mod host;
pub mod http;
pub mod ini;
mod ipc;
pub mod json;
mod native;
pub mod pdo;
pub mod pdo_pgsql;
pub mod phpinfo;
mod prelude;
pub mod service;
pub mod source;
pub mod stdlib;
pub mod syntax;
pub mod value;
pub mod vm;
mod worker;

use std::path::PathBuf;

use crate::bytecode::Program;
use crate::host::{Diagnostic, Host};
use crate::source::SourceFile;
use crate::vm::{ExecOutcome, ExecutionBudget, Vm};

/// PHP version whose behaviour PHPX reproduces.
pub const PHP_VERSION: &str = "8.5.14";

/// Compile raw PHP source bytes into an immutable, verified bytecode program.
pub fn compile(source: &SourceFile) -> Result<Program, Diagnostic> {
    let ast = syntax::parse(source)?;
    compiler::compile(source, &ast)
}

/// Compile and execute a PHP source file against the provided host and budget.
pub fn execute_source(
    source: &SourceFile,
    host: &mut dyn Host,
    budget: ExecutionBudget,
) -> Result<ExecOutcome, Diagnostic> {
    let program = compile(source)?;
    let mut vm = Vm::new(budget);
    vm.execute(&program, host)
}

/// Convenience helper to construct a `SourceFile` from raw bytes and path.
pub fn source_from_bytes(path: impl Into<PathBuf>, bytes: Vec<u8>) -> SourceFile {
    SourceFile::new(path.into(), bytes)
}
