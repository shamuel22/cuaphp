//! Built-in classes and interfaces written in PHP.
//!
//! Each file is compiled once per process, when one of its classes is first needed, and each
//! class is declared in a VM on first use. Units without a source path are these files: their
//! frames do not show up in stack traces and errors in them point at the caller.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crate::bytecode::Program;
use crate::heap::normalize_class_name;
use crate::source::SourceFile;

const FILES: [&str; 4] = [
    include_str!("prelude/core.php"),
    include_str!("prelude/spl.php"),
    include_str!("prelude/date.php"),
    include_str!("prelude/extensions.php"),
];

/// Number of prelude files.
pub(crate) const COUNT: usize = FILES.len();

/// Lowercase class name -> `(file, name)`.
fn index() -> &'static HashMap<String, (usize, String)> {
    static INDEX: OnceLock<HashMap<String, (usize, String)>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        for (file, text) in FILES.iter().enumerate() {
            let mut namespace = "";
            for line in text.lines() {
                if let Some(ns) = line.strip_prefix("namespace ") {
                    namespace = ns.trim_end_matches(';');
                }
                let line = line
                    .trim_start_matches("abstract ")
                    .trim_start_matches("final ");
                let decl = line
                    .strip_prefix("class ")
                    .or_else(|| line.strip_prefix("interface "))
                    .or_else(|| line.strip_prefix("enum "))
                    .or_else(|| line.strip_prefix("trait "));
                let Some(name) = decl.and_then(|d| d.split(' ').next()) else {
                    continue;
                };
                let name = match namespace {
                    "" => name.to_string(),
                    ns => format!("{ns}\\{name}"),
                };
                map.insert(name.to_ascii_lowercase(), (file, name));
            }
        }
        map
    })
}

/// File that declares a class, given its normalized name.
pub(crate) fn file_of(key: &str) -> Option<usize> {
    index().get(key).map(|(file, _)| *file)
}

/// Compiled code of a file.
pub(crate) fn program(file: usize) -> Arc<Program> {
    static PROGRAMS: [OnceLock<Arc<Program>>; COUNT] = [const { OnceLock::new() }; COUNT];
    let program = PROGRAMS[file].get_or_init(|| {
        let source = SourceFile::new(PathBuf::from("prelude"), FILES[file].as_bytes().to_vec());
        let mut program = match crate::compile(&source) {
            Ok(p) => p,
            Err(diag) => panic!(
                "prelude file {file}: {} at {:?}",
                diag.message, diag.location
            ),
        };
        program.source_path = None;
        Arc::new(program)
    });
    Arc::clone(program)
}

/// Position of a class in the class table of its file.
pub(crate) fn class_index(program: &Program, key: &str) -> Option<u32> {
    let at = program
        .classes
        .iter()
        .position(|c| normalize_class_name(&c.name) == key)?;
    Some(at as u32)
}
