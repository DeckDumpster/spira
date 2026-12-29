//! The build script of the `deciders` crate: its code is whatever `<decider>/src/lib.rs` the
//! subdirectories of the crate hold (a decider whose row its group still declares has code and no `task.toml`), and its engine-path tests whatever `<decider>/tests/it.rs`.
//! No decider is named here or anywhere a person edits.

use std::path::{Path, PathBuf};

include!("src/ident.rs");

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    println!("cargo:rerun-if-changed={}", root.display());
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("the deciders directory")
        .map(|e| e.expect("a directory entry").path())
        .filter(|p| p.join("src/lib.rs").is_file() && !p.ends_with("src"))
        .collect();
    dirs.sort();
    // A macro, so a relative `#[path]` resolves from the file that calls it, not from OUT_DIR.
    let (mut modules, mut tests) = (String::new(), String::new());
    for dir in &dirs {
        println!("cargo:rerun-if-changed={}", dir.display());
        let name = dir
            .file_name()
            .expect("a directory has a name")
            .to_string_lossy();
        // Relative, so the generated code is the same in every checkout and the cache shares it.
        modules.push_str(&module_line(Path::new(".."), &name, true));
        let it = dir.join("tests/it.rs");
        if it.is_file() {
            tests.push_str(
                &module_line(Path::new("../.."), &name, false).replace("src/lib.rs", "tests/it.rs"),
            );
        }
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets it"));
    let modules = format!("macro_rules! declared_modules {{ () => {{\n{modules}}} }}\n");
    let tests = format!("macro_rules! declared_tests {{ () => {{\n{tests}}} }}\n");
    std::fs::write(out.join("modules.rs"), modules).expect("the generated modules");
    std::fs::write(out.join("it_modules.rs"), tests).expect("the generated test modules");
}
