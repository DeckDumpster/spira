//! Generates the loop world's table of modelled store calls from the files under `src/calls/`:
//! one module per file, so a call is modelled by adding its file and no list names it.

use std::fmt::Write;
use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("calls");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut places: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("a call file").path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| {
            let name = p
                .file_stem()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            (name, p)
        })
        .collect();
    places.sort();
    let mut out = String::new();
    for (name, path) in &places {
        writeln!(out, "#[path = {path:?}]\npub(crate) mod {name};").unwrap();
    }
    out.push_str("pub(crate) const CALLS: &[(&str, crate::storefacts::Answer)] = &[\n");
    for (name, _) in &places {
        writeln!(out, "    ({name:?}, {name}::answer),").unwrap();
    }
    out.push_str("];\n#[cfg(test)]\npub(crate) const SOURCES: &[(&str, &str)] = &[\n");
    for (name, path) in &places {
        writeln!(out, "    ({name:?}, include_str!({path:?})),").unwrap();
    }
    out.push_str("];\n");
    let target = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("calls.rs");
    std::fs::write(target, out).expect("the call table");
}
