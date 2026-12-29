//! The attribute on a malformed id, built the way a provider builds it: a crate that depends on this package.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build(tag: &str, source: &str) -> std::process::Output {
    let exe = std::env::current_exe().expect("current_exe");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("<target>/<profile>/deps/<test>");
    let dir = Scratch(profile.join(format!("refuse-{tag}-{}", std::process::id())));
    std::fs::create_dir_all(dir.0.join("src")).unwrap();
    let package = std::env::var("CARGO_MANIFEST_DIR").expect("run under cargo test");
    std::fs::write(
        dir.0.join("Cargo.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\nspira-test-id = {{ path = {package:?} }}\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.0.join("src/lib.rs"), source).unwrap();
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(&dir.0)
        .args(["build", "--offline", "--target-dir"])
        .arg(dir.0.join("target"))
        .output()
        .expect("cargo runs")
}

fn refused(tag: &str, id: &str) -> String {
    let source = format!(
        "#[macro_use] extern crate spira_test_id;\n#[test_id({id})]\n#[test]\nfn a() {{}}\n"
    );
    let out = build(tag, &source);
    assert!(!out.status.success(), "{id} compiled");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test_id(tumip6w)]
#[test]
fn a_well_formed_id_compiles_in_a_dependent_crate() {
    let out = build(
        "accepted",
        "#[macro_use] extern crate spira_test_id;\n#[test_id(t7k3m9q)]\n#[test]\nfn a() {}\n",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test_id(tbvocs6)]
#[test]
fn a_malformed_id_fails_to_compile_with_the_grammar_in_the_error() {
    for (tag, id) in [
        ("short", "t7k3m9"),
        ("no-t", "x7k3m9q"),
        ("upper", "t7K3m9q"),
    ] {
        let stderr = refused(tag, id);
        assert!(stderr.contains(crate::rule::GRAMMAR), "{id}: {stderr}");
    }
}

#[test_id(tc320qf)]
#[test]
fn an_ignore_reason_close_to_the_mark_fails_to_compile_and_names_the_test() {
    for (tag, reason) in [
        ("words", "needs a nested container"),
        ("plural", "needs nested containers."),
        ("other", "requires containers"),
    ] {
        let source = format!(
            "#[macro_use] extern crate spira_test_id;\n#[test_id(t7k3m9q)]\n#[test]\n#[ignore = {reason:?}]\nfn misspelt_one() {{}}\n"
        );
        let out = build(tag, &source);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{reason} compiled");
        assert!(
            stderr.contains("misspelt_one") && stderr.contains("is not it"),
            "{reason}: {stderr}"
        );
    }
}

#[test_id(t6ixfpl)]
#[test]
fn the_mark_and_an_unrelated_ignore_reason_compile() {
    let out = build(
        "marks",
        "#[macro_use] extern crate spira_test_id;\n#[test_id(t7k3m9q)]\n#[test]\n#[ignore = \"needs nested containers\"]\nfn marked() {}\n#[test_id(t7k3m9r)]\n#[test]\n#[ignore = \"needs real bd on PATH\"]\nfn other() {}\n#[test_id(t7k3m9s)]\n#[test]\n#[ignore]\nfn bare() {}\n",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
