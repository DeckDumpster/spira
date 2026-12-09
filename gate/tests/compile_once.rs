//! A unit gate's tools and build commands, as the gate composes them, run by the real cargo over a
//! throwaway workspace: whether a unit is compiled twice is cargo's to say, not a model's.

#[macro_use]
extern crate spira_test_id;
use gate::buildtiming::{self, Build};
use gate::compose::{self, Changed, Composition, Forces};
use std::path::Path;
use std::process::Command;
use testkit::TempDir;

fn write(dir: &Path, path: &str, text: &str) {
    let at = dir.join(path);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, text).unwrap();
}

/// `tool` enables `shared/extra`, which `selected`'s tests build without; the unifier names it.
fn fixture(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    let member = |name: &str, rest: &str, lib: &str| {
        write(
            &dir,
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\n{rest}"),
        );
        write(&dir, &format!("{name}/src/lib.rs"), lib);
    };
    write(
        &dir,
        "Cargo.toml",
        "[workspace]\nmembers = [\"shared\", \"selected\", \"tool\", \"unify\"]\nresolver = \"2\"\n",
    );
    member("shared", "extra = []\n", "pub fn one() {}\n");
    member(
        "selected",
        "integration = []\n[dependencies]\nshared = { path = \"../shared\" }\n",
        "#[cfg(test)]\nmod tests {\n    fn uses() {\n        shared::one()\n    }\n}\n",
    );
    member(
        "tool",
        "[dependencies]\nshared = { path = \"../shared\", features = [\"extra\"] }\n",
        "",
    );
    write(
        &dir,
        "tool/src/main.rs",
        "fn main() {\n    shared::one()\n}\n",
    );
    member(
        "unify",
        "[dependencies]\nshared = { path = \"../shared\", features = [\"extra\"] }\n",
        "",
    );
    let unify = dir.join("unify/Cargo.toml");
    let named = std::fs::read_to_string(&unify).unwrap().replace(
        "name = \"unify\"",
        &format!("name = \"{}\"", spira_config::unit_tier::UNIFIER_PACKAGE),
    );
    std::fs::write(unify, named).unwrap();
    dir
}

fn cargo_env(c: &mut Command, dir: &Path) {
    let toolchain = Path::new(env!("CARGO")).parent().unwrap();
    c.current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", toolchain.display(), system_paths::SYSTEM_PATH_MIN),
        )
        .env("HOME", dir)
        .env("CARGO_HOME", dir.join("cargo-home"))
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("TMPDIR", dir);
}

/// The commands a unit gate compiles with for a change to `selected`: the tools phase's (the
/// build phase's first command, when the tree builds `tools`), then the build phase's.
fn compiles(dir: &Path, tools: &[String]) -> Build {
    let mut meta = Command::new(env!("CARGO"));
    cargo_env(&mut meta, dir);
    let meta = meta
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .unwrap();
    let members = compose::parse_metadata(&String::from_utf8_lossy(&meta.stdout)).unwrap();
    let changed = [Changed {
        path: "selected/src/lib.rs".into(),
        exec: false,
    }];
    let comp = compose::compose(
        spira_config::GateMode::Fences,
        &Forces::default(),
        &changed,
        Ok(&members),
    );
    let Composition::Unit {
        crates, test_bins, ..
    } = &comp
    else {
        panic!("{comp:?}");
    };
    let build = compose::unit_build_commands(crates, test_bins, tools, 2);
    let tools_phase = (!tools.is_empty()).then(|| build[0].clone());
    let mut all: Option<Build> = None;
    for line in tools_phase.iter().chain(&build) {
        let report = dir.join(buildtiming::REPORT);
        let _ = std::fs::remove_file(&report);
        let mut sh = Command::new("sh");
        cargo_env(&mut sh, dir);
        let o = sh.args(["-c", line]).output().unwrap();
        assert!(
            o.status.success(),
            "{line}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let this = buildtiming::parse(&std::fs::read_to_string(report).unwrap()).unwrap();
        all = Some(match all.take() {
            Some(a) => a.plus(this),
            None => this,
        });
    }
    all.unwrap()
}

fn built_shared(b: &Build) -> bool {
    b.units.iter().any(|(package, ..)| package == "shared")
}

#[test_id(tt3fof0)]
#[test]
fn a_library_a_tool_package_gives_a_feature_is_compiled_once_by_a_gate_that_builds_its_tools() {
    let f = fixture("compile-once-tools");
    let b = compiles(&f, &["tool".to_string()]);
    assert!(built_shared(&b), "{b:?}");
    assert_eq!(b.twice, 0, "{b:?}");
}

#[test_id(tjtxwkr)]
#[test]
fn a_gate_on_the_releases_tools_compiles_no_unit_twice() {
    let f = fixture("compile-once-release");
    let b = compiles(&f, &[]);
    assert!(built_shared(&b), "{b:?}");
    assert_eq!(b.twice, 0, "{b:?}");
}
