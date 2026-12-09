//! The build script of the `deciders` crate: its code is whatever `<decider>/src/lib.rs` the
//! subdirectories of the crate hold, and its engine-path tests whatever `<decider>/tests/it.rs`.
//! No decider is named here or anywhere a person edits.

use std::fmt::Write;
use std::path::PathBuf;

include!("src/ident.rs");

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    println!("cargo:rerun-if-changed={}", root.display());
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("the deciders directory")
        .map(|e| e.expect("a directory entry").path())
        .filter(|p| p.join("task.toml").is_file())
        .collect();
    dirs.sort();
    let (mut modules, mut tests) = (String::new(), String::new());
    for dir in &dirs {
        println!("cargo:rerun-if-changed={}", dir.display());
        let name = dir.file_name().expect("a directory has a name").to_string_lossy();
        let ident = module_ident(&name);
        let lib = dir.join("src/lib.rs");
        assert!(lib.is_file(), "{} has a task.toml and no src/lib.rs", dir.display());
        writeln!(modules, "#[path = {:?}]\npub mod {ident};", lib.display().to_string()).unwrap();
        let it = dir.join("tests/it.rs");
        if it.is_file() {
            writeln!(tests, "#[path = {:?}]\nmod {ident};", it.display().to_string()).unwrap();
        }
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets it"));
    std::fs::write(out.join("modules.rs"), modules).expect("the generated modules");
    std::fs::write(out.join("it_modules.rs"), tests).expect("the generated test modules");
}
