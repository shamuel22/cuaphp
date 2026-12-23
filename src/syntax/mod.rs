pub mod ast;
pub mod lexer;
pub mod parser;

use crate::host::Diagnostic;
use crate::source::SourceFile;

/// Adapter entry point: parse raw PHP source bytes into cuaPHP's internal AST.
pub fn parse(source: &SourceFile) -> Result<ast::Program, Diagnostic> {
    let tokens = lexer::lex(source)?;
    parser::parse(source, &tokens)
}
