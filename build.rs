//! Fingerprints the engine's sources, so that bytecode cached by one build is never read by
//! another.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("source directory");
    for entry in entries {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            collect(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// 128-bit FNV-1a: identifies builds, not meant to resist forgery.
fn mix(state: &mut u128, bytes: &[u8]) {
    for b in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
        *state = (*state ^ u128::from(*b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = vec![PathBuf::from("Cargo.toml"), PathBuf::from("build.rs")];
    collect(Path::new("src"), &mut files);
    files.sort();
    let mut state = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128;
    for path in &files {
        mix(&mut state, path.to_string_lossy().as_bytes());
        mix(&mut state, &fs::read(path).expect("source file"));
    }
    let rustc = std::env::var_os("RUSTC").expect("RUSTC");
    let version = Command::new(rustc).arg("-vV").output().expect("rustc -vV");
    mix(&mut state, &version.stdout);
    for var in ["TARGET", "PROFILE", "OPT_LEVEL"] {
        mix(
            &mut state,
            std::env::var(var).unwrap_or_default().as_bytes(),
        );
    }
    println!("cargo:rustc-env=CUAPHP_BUILD_ID={state:032x}");
}
