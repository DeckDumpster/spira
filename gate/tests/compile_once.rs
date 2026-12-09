//! A unit gate's tools and build commands, as the gate composes them, run by the real cargo over a
//! throwaway workspace: whether a unit is compiled twice is cargo's to say, not a model's.

#[macro_use]
extern crate spira_test_id;
use gate::buildtiming::{self, Build};
use gate::compose::{self, Changed, Composition, Forces};
use std::path::{Path, PathBuf};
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

const REGISTRY: &str = "regdep";

/// `selected` and `tool` ask the registry package for different features, `selected`'s tests
/// launch `tool`, and the unifier is the shipped one.
fn registry_fixture(tag: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    let tree = dir.join("builder");
    testkit::cargo_fixture::registry_package(
        &dir.join("published"),
        &dir.join("cargo-home"),
        REGISTRY,
    );
    write(
        &tree,
        "Cargo.toml",
        "[workspace]\nmembers = [\"selected\", \"tool\", \"unify\"]\nresolver = \"2\"\n[profile.dev]\nincremental = false\n",
    );
    let package = |name: &str, rest: &str| {
        write(
            &tree,
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}"
            ),
        );
    };
    package(
        "selected",
        "[package.metadata.spira]\ntest-bins = [\"selected\", \"tool\"]\n[features]\nintegration = []\n[dependencies]\nregdep = \"0.1\"\n",
    );
    write(&tree, "selected/src/lib.rs", "pub use regdep::generated;\n");
    write(
        &tree,
        "selected/src/main.rs",
        "fn main() {\n    selected::generated()\n}\n",
    );
    package(
        "tool",
        "[dependencies]\nregdep = { version = \"0.1\", features = [\"extra\"] }\n",
    );
    write(
        &tree,
        "tool/src/main.rs",
        "fn main() {\n    regdep::generated()\n}\n",
    );
    testkit::cargo_fixture::unifier(
        &testkit::manifest_dir().join("../unify"),
        &tree,
        "regdep = { version = \"0.1\", features = [\"extra\"] }",
    );
    let mut lock = Command::new(env!("CARGO"));
    cargo_env(&mut lock, &tree);
    let lock = lock
        .env("CARGO_HOME", dir.join("cargo-home"))
        .arg("generate-lockfile")
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    testkit::git(&tree, &["init", "-q"]);
    testkit::git(&tree, &["add", "-A"]);
    testkit::git(&tree, &["commit", "-qm", "base"]);
    (dir, tree)
}

fn members(dir: &Path, tree: &Path) -> Vec<compose::Member> {
    let mut meta = Command::new(env!("CARGO"));
    cargo_env(&mut meta, tree);
    let meta = meta
        .env("CARGO_HOME", dir.join("cargo-home"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .unwrap();
    compose::parse_metadata(&String::from_utf8_lossy(&meta.stdout)).unwrap()
}

/// Runs `line` in `tree` over the one build directory every tree of `dir` shares. What cargo
/// compiled, as the gate's `rebuilt_` token says it.
fn rebuilt(dir: &Path, tree: &Path, line: &str) -> String {
    let mut sh = Command::new("sh");
    cargo_env(&mut sh, tree);
    let o = sh
        .env("CARGO_HOME", dir.join("cargo-home"))
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env("CARGO_TERM_VERBOSE", "true")
        .args(["-c", line])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{line}: {said}");
    gate::rebuilt::groups(&said)
}

/// The tools phase's command and the build phase's, for a change to `selected`.
fn gate_commands(dir: &Path, tree: &Path) -> Vec<String> {
    let members = members(dir, tree);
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
    compose::unit_build_commands(crates, test_bins, &["tool".to_string()], 2)
}

/// A gate's tree over a kept build directory: the same commit at another path, its files aged as
/// the gate ages what did not change.
fn another_tree(dir: &Path, tree: &Path, name: &str) -> PathBuf {
    let to = dir.join(name);
    let o = Command::new("cp")
        .arg("-a")
        .args([tree, &to])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    gate::warm::normalize(&to, "HEAD").unwrap();
    to
}

#[test_id(tdcp2m1)]
#[test]
fn a_gate_after_its_builders_checks_compiles_no_registry_package_and_no_member() {
    let (dir, tree) = registry_fixture("compile-once-builder");
    let plan = work::test_plan(
        &["-p".to_string(), "selected".to_string()],
        &members(&dir, &tree),
        &[],
    )
    .unwrap();
    let built: Vec<String> = plan
        .iter()
        .map(|argv| {
            let mut argv = argv.clone();
            if argv[1] == "test" {
                argv.push("--no-run".into());
            }
            rebuilt(&dir, &tree, &argv.join(" "))
        })
        .collect();
    assert!(built[0].contains(REGISTRY), "{built:?}");
    // The unifier: the tests, selecting fewer packages, reuse the features the binaries had.
    assert!(!built[1].contains(REGISTRY), "{built:?}");

    let gate_tree = another_tree(&dir, &tree, "gate");

    for line in gate_commands(&dir, &gate_tree) {
        assert_eq!(
            rebuilt(&dir, &gate_tree, &line),
            "cargo_named_no_unit",
            "{line}"
        );
    }
}

#[test_id(ti4iux4)]
#[test]
fn a_gates_build_after_its_tools_does_not_rebuild_the_unifier() {
    let (dir, tree) = registry_fixture("compile-once-unifier");
    for line in gate_commands(&dir, &tree) {
        rebuilt(&dir, &tree, &line);
    }
    let next = another_tree(&dir, &tree, "next");
    let [tools, build] = &gate_commands(&dir, &next)[..] else {
        panic!("a tools command and a build command");
    };
    rebuilt(&dir, &next, tools);

    let said = rebuilt(&dir, &next, build);

    assert!(
        !said.contains(spira_config::unit_tier::UNIFIER_PACKAGE),
        "{said}"
    );
}
