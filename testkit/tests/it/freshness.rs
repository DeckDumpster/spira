//! The staleness check against what the real cargo writes and what it calls current.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use testkit::{built_beside, TempDir};

fn build(root: &Path) -> String {
    let out = Command::new("cargo")
        .current_dir(root)
        .args([
            "build",
            "--bins",
            "--offline",
            "-v",
            "--target-dir",
            "target",
        ])
        .output()
        .expect("cargo runs");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}");
    said
}

fn date(path: &Path, at: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(at))
        .unwrap();
}

/// Cargo's stamp of each compiled unit of the workspace's members.
fn stamps(root: &Path) -> Vec<PathBuf> {
    let list = |dir: PathBuf| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path())
    };
    list(root.join("target/debug/build"))
        .flat_map(list)
        .flat_map(|unit| list(unit.join("fingerprint")))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str());
            name.is_some_and(|n| n.starts_with("dep-"))
        })
        .collect()
}

#[test_id(twbbjv2)]
#[test]
fn what_cargo_calls_current_is_accepted_and_what_it_would_rebuild_is_refused() {
    let t = TempDir::new("testkit-freshness");
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"me\", \"dep\"]\n"),
        (
            "me/Cargo.toml",
            "[package]\nname = \"me\"\nedition = \"2021\"\n[dependencies]\ndep = { path = \"../dep\" }\n",
        ),
        ("me/src/bin/tool.rs", "fn main() { dep::f() }\n"),
        ("me/src/bin/other.rs", "fn main() { dep::f() }\n"),
        ("me/src/bin/third.rs", "fn main() { dep::f() }\n"),
        (
            "dep/build.rs",
            "fn main() { println!(\"cargo:rerun-if-changed=src/watched\"); }\n",
        ),
        ("dep/src/watched", ""),
        (
            "dep/Cargo.toml",
            "[package]\nname = \"dep\"\nedition = \"2021\"\n",
        ),
        ("dep/src/lib.rs", "pub fn f() {}\n"),
    ] {
        let at = t.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }
    build(&t);
    let exe = t.join("target/debug/build/me/1/out/x-1");
    let checked = |name: &str| built_beside(&t.join("me"), &exe, name);

    // A reused build folder: the sources re-dated, and cargo's stamps dated after them.
    let now = SystemTime::now();
    let later = |secs| now + Duration::from_secs(secs);
    for source in [
        "me/src/bin/tool.rs",
        "me/src/bin/other.rs",
        "me/src/bin/third.rs",
        "dep/src/lib.rs",
    ] {
        date(&t.join(source), later(100));
    }
    let stamps = stamps(&t);
    // Three programs, the library and its build script.
    assert_eq!(stamps.len(), 5, "{stamps:?}");
    for stamp in &stamps {
        date(stamp, later(200));
    }
    let said = build(&t);
    assert!(!said.contains("Compiling"), "cargo rebuilt: {said}");
    assert_eq!(checked("tool"), t.join("target/debug/tool"));

    for (changed, name) in [("dep/src/lib.rs", "other"), ("dep/src/watched", "third")] {
        date(&t.join(changed), later(300));
        let why = std::panic::catch_unwind(|| checked(name)).expect_err("cargo would rebuild it");
        let why = why.downcast_ref::<String>().unwrap();
        assert!(
            why.contains(&format!("{changed} changed ("))
                && why.contains("after the unit that read it was compiled"),
            "{why}"
        );
        date(&t.join(changed), later(100));
    }
}
