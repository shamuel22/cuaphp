#![forbid(unsafe_code)]

pub mod budget;
pub mod bytecode;
pub mod capability;
pub mod cli;
mod codec;
pub mod codecache;
pub mod compiler;
mod constants;
mod date;
mod dump;
mod ext_array;
mod ext_class;
mod ext_core;
pub mod ext_files;
mod ext_filter;
mod ext_format;
mod ext_fs;
pub mod ext_hash;
mod ext_math;
mod ext_mbstring;
mod ext_output;
mod ext_pack;
mod ext_password;
pub mod ext_pcre;
mod ext_runtime;
mod ext_serialize;
mod ext_session;
mod ext_string;
pub mod ext_text;
mod ext_zlib;
pub mod heap;
pub mod host;
mod html_entities;
pub mod http;
pub mod ini;
mod ipc;
pub mod json;
mod native;
pub mod pdo;
pub mod pdo_pgsql;
pub mod phpinfo;
mod prelude;
mod search;
pub mod service;
pub mod source;
pub mod stdlib;
pub mod syntax;
pub mod tables;
pub mod value;
pub mod vm;
mod worker;

use std::path::PathBuf;
use std::sync::Arc;

use crate::bytecode::Program;
use crate::host::{Diagnostic, Host};
use crate::source::SourceFile;
use crate::vm::{ExecOutcome, ExecutionBudget, Vm};

/// PHP version whose behaviour cuaPHP reproduces.
pub const PHP_VERSION: &str = "8.5.14";

/// Compile raw PHP source bytes into an immutable, verified bytecode program.
pub fn compile(source: &SourceFile) -> Result<Program, Diagnostic> {
    let ast = syntax::parse(source)?;
    compiler::compile(source, &ast)
}

/// Like [`compile`], checking the invariants the VM relies on.
pub(crate) fn compile_verified(source: &SourceFile) -> Result<Arc<Program>, Diagnostic> {
    let program = compile(source)?;
    bytecode::verify_program(&program).map_err(|err| {
        Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
    })?;
    Ok(Arc::new(program))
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
