//! Links the alert drill's stand-in receiver statically; `gate` carries it and mounts it into a
//! container whose libc it cannot know. On a Mac the container is Linux all the same, so there it
//! is built for Linux, and once more for the Mac, for the test that runs it outside a container.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=src/stand_in.rs");
    let target = var("TARGET");
    if var("CARGO_CFG_TARGET_OS") == "macos" {
        let linux = format!("{}-unknown-linux-musl", var("CARGO_CFG_TARGET_ARCH"));
        // The target's own C library and the toolchain's own linker: a Mac has neither for Linux.
        link(
            "stand-in",
            &linux,
            &["-Clinker=rust-lld".into()],
            &format!("on a Mac it needs that Rust target: rustup target add {linux}"),
        );
        link(
            "stand-in-here",
            &target,
            &[],
            "it needs the Mac's own linker",
        );
    } else {
        let linker = std::env::var("RUSTC_LINKER").ok();
        let linker: Vec<String> = linker.iter().map(|l| format!("-Clinker={l}")).collect();
        let needs = "it needs the static C library (libc.a)";
        link("stand-in", &target, &linker, needs);
    }
}

fn var(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"))
}

fn link(name: &str, target: &str, linker: &[String], needs: &str) {
    let status = Command::new(var("RUSTC"))
        .args([
            "--edition",
            "2021",
            "--crate-name",
            "stand_in",
            "--target",
            target,
        ])
        .args(["-C", "target-feature=+crt-static", "-C", "panic=abort"])
        .args(["-C", "opt-level=2", "-C", "strip=symbols", "-o"])
        .arg(PathBuf::from(var("OUT_DIR")).join(name))
        .arg("src/stand_in.rs")
        .args(linker)
        .status()
        .expect("rustc did not start");
    assert!(
        status.success(),
        "the stand-in receiver did not link; {needs}"
    );
}
