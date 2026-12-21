//! Links the alert drill's stand-in receiver statically; `gate` carries it and mounts it into a
//! container whose libc it cannot know.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=src/stand_in.rs");
    let var = |k: &str| std::env::var_os(k).unwrap_or_else(|| panic!("{k} is not set"));
    let out = PathBuf::from(var("OUT_DIR")).join("stand-in");
    let mut rustc = Command::new(var("RUSTC"));
    rustc
        .args(["--edition", "2021", "--crate-name", "stand_in", "--target"])
        .arg(var("TARGET"))
        .args(["-C", "target-feature=+crt-static", "-C", "panic=abort"])
        .args(["-C", "opt-level=2", "-C", "strip=symbols", "-o"])
        .arg(&out)
        .arg("src/stand_in.rs");
    if let Some(linker) = std::env::var_os("RUSTC_LINKER") {
        rustc.arg(format!("-Clinker={}", linker.to_string_lossy()));
    }
    let status = rustc.status().expect("rustc did not start");
    assert!(
        status.success(),
        "the stand-in receiver did not link; it needs the static C library (libc.a)"
    );
}
