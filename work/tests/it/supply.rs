//! `work test --confined --crate`, what a box's host runs for `work crates --add`, with the host's
//! cargo against a stand-in registry.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use spira_config::toolbox::Toolbox;
use testkit::registry::{Package, Registry};
use testkit::{git, TempDir};

/// A host whose cargo home holds nothing and reads `registry` where crates.io is.
struct Host {
    dir: TempDir,
    cargo_home: PathBuf,
    registry: Registry,
}

impl Host {
    fn new(registry: &[Package]) -> Host {
        let dir = TempDir::new("work-supply");
        let cargo_home = dir.join("home/.cargo");
        std::fs::create_dir_all(&cargo_home).unwrap();
        std::fs::create_dir_all(dir.join("published")).unwrap();
        let registry = Registry::serve(&dir.join("published"), registry);
        std::fs::write(
            cargo_home.join("config.toml"),
            registry.in_place_of_crates_io(),
        )
        .unwrap();
        Host {
            dir,
            cargo_home,
            registry,
        }
    }

    fn work(&self, cwd: &Path, args: &[&str]) -> Output {
        // The toolchain's own cargo, which needs no rustup home.
        let cargo = PathBuf::from(std::env::var("CARGO").unwrap());
        let path = cargo.parent().unwrap().display().to_string();
        let tools = Toolbox {
            env: vec![("PATH".into(), path)],
            cargo_home: self.cargo_home.clone(),
            ..Default::default()
        };
        Command::new(testkit::bin_exe("work"))
            .args(["test", "--confined"])
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .env(system_paths::boxed::TOOLBOX_ENV, tools.to_json())
            .output()
            .unwrap()
    }

    /// Every file and directory of the crate cache whose name holds `word`, the index aside.
    fn cached(&self, word: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut dirs: Vec<PathBuf> = ["cache", "src"]
            .iter()
            .map(|d| self.cargo_home.join("registry").join(d))
            .collect();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(word) {
                    found.push(name);
                } else if entry.path().is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
        found.sort();
        found
    }
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn published() -> Vec<Package> {
    let mut named = Package::new("standin", "0.1.0");
    named.manifest =
        "[dependencies]\nstandin-extra = { version = \"1\", optional = true }\n[features]\nmore = [\"standin-extra\"]\n";
    named.deps = r#"[{"name":"standin-extra","req":"^1","features":[],"optional":true,"default_features":true,"target":null,"kind":"normal"}]"#;
    named.features = r#"{"more":["standin-extra"]}"#;
    vec![named, Package::new("standin-extra", "1.0.0")]
}

#[test_id(tsup0a1)]
#[test]
fn a_named_crate_and_what_its_feature_brings_reach_the_cache_and_run_nothing() {
    let mut packages = published();
    let ran = TempDir::new("work-supply-ran");
    let marker = ran.join("build-script-ran");
    packages[0].build = format!(
        "fn main() {{ std::fs::write({:?}, \"\").unwrap(); }}\n",
        marker.display().to_string()
    );
    let host = Host::new(&packages);
    let o = host.work(
        host.dir.path(),
        &["--crate", "standin@0.1.0", "--features", "more"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", said(&o));
    assert_eq!(
        host.cached(".crate"),
        ["standin-0.1.0.crate", "standin-extra-1.0.0.crate"]
    );
    // Unpacked too: the box cannot, its cache being read-only.
    assert!(host
        .cached("standin-extra-1.0.0")
        .contains(&"standin-extra-1.0.0".to_string()));
    assert!(!marker.exists());
}

#[test_id(tsup0a2)]
#[test]
fn a_crate_with_a_wrong_checksum_is_refused_and_none_of_it_is_left() {
    let mut packages = published();
    packages[0].wrong_checksum = true;
    let host = Host::new(&packages);
    let o = host.work(host.dir.path(), &["--crate", "standin@0.1.0"]);
    let said = said(&o);
    assert_eq!(o.status.code(), Some(3), "{said}");
    assert!(said.contains("cannot supply standin@0.1.0"), "{said}");
    assert!(said.contains("checksum"), "{said}");
    assert!(said.contains("work blocked"), "{said}");
    assert_eq!(host.cached("standin-0.1.0"), Vec::<String>::new());
}

#[test_id(tsup0a3)]
#[test]
fn a_crate_that_cannot_be_supplied_is_named_and_the_session_told_to_ask() {
    let host = Host::new(&published());
    for spec in ["no-such-crate@1.0.0", "standin@git+https://example/x"] {
        let o = host.work(host.dir.path(), &["--crate", spec]);
        let said = said(&o);
        assert_eq!(o.status.code(), Some(3), "{said}");
        let name = spec.split('@').next().unwrap();
        assert!(said.contains(&format!("cannot supply {name}")), "{said}");
        assert!(said.contains("work blocked"), "{said}");
        assert!(said.contains("Do not work around it"), "{said}");
    }
}

#[test_id(tsup0a4)]
#[test]
fn the_committed_locks_crates_are_supplied_and_the_ones_that_cannot_be_are_named() {
    let host = Host::new(&published());
    let tree = host.dir.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    git(&tree, &["init", "-q", "-b", "main"]);
    let package = |name: &str, version: &str, source: &str| {
        format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\n")
    };
    let io = "registry+https://github.com/rust-lang/crates.io-index";
    // A git entry sharing name@version with a crates.io entry is reported without suppressing
    // the crates.io fetch.
    let lock = [
        package("standin", "0.1.0", "git+https://example/standin#0"),
        package("standin", "0.1.0", io),
        package("gone", "1.0.0", io),
        package("pinned", "1.0.0", "git+https://example/x#0"),
    ]
    .concat();
    std::fs::write(tree.join("Cargo.lock"), lock).unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-q", "-m", "lock"]);

    let o = host.work(&tree, &["--locked-crates"]);
    let said = said(&o);
    assert_eq!(o.status.code(), Some(3), "{said}");
    assert!(said.contains("cannot supply gone@1.0.0"), "{said}");
    assert!(said.contains("cannot supply pinned@1.0.0"), "{said}");
    assert!(
        said.contains("cannot supply standin@0.1.0: it is a git dependency"),
        "{said}"
    );
    assert_eq!(host.cached(".crate"), ["standin-0.1.0.crate"]);
}

#[test_id(tsup0a5)]
#[test]
fn separate_locks_supply_patch_versions_and_skip_cached_yanked_crates() {
    let mut standin_a = Package::new("standin-a", "1.0.0");
    standin_a.manifest = "[dependencies]\nstandin = \"^0.1\"\n";
    standin_a.deps = r#"[{"name":"standin","req":"^0.1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}]"#;
    let packages = vec![
        Package::new("standin", "0.1.0"),
        Package::new("standin", "0.1.1"),
        standin_a,
        Package::new("standin-b", "1.0.0"),
        Package::new("standin-yanked", "0.1.0"),
    ];
    let host = Host::new(&packages);
    // Seed the yanked crate into the stand-in registry's real cache directory, then yank it.
    let seed = host.work(host.dir.path(), &["--crate", "standin-yanked@0.1.0"]);
    assert_eq!(seed.status.code(), Some(0), "{}", said(&seed));
    host.registry.yank("standin-yanked", "0.1.0");
    // A copy under another registry's cache directory must not suppress fetching from crates.io.
    std::fs::create_dir_all(host.cargo_home.join("registry/cache/other-1")).unwrap();
    std::fs::write(
        host.cargo_home
            .join("registry/cache/other-1/standin-0.1.1.crate"),
        "",
    )
    .unwrap();
    std::fs::create_dir_all(host.cargo_home.join("registry/src/other-1/standin-0.1.1")).unwrap();
    std::fs::write(
        host.cargo_home
            .join("registry/src/other-1/standin-0.1.1/.cargo-ok"),
        "{\"v\":1}",
    )
    .unwrap();

    let tree = host.dir.join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    git(&tree, &["init", "-q", "-b", "main"]);
    let io = "registry+https://github.com/rust-lang/crates.io-index";
    let lock = |entries: &[(&str, &str, &str)]| -> String {
        entries
            .iter()
            .map(|(n, v, extra)| {
                format!(
                    "[[package]]\nname = \"{n}\"\nversion = \"{v}\"\nsource = \"{io}\"\n{extra}"
                )
            })
            .collect()
    };
    std::fs::write(
        tree.join("Cargo.lock"),
        lock(&[
            ("standin", "0.1.0", ""),
            ("standin-a", "1.0.0", "dependencies = [\"standin 0.1.0\"]\n"),
            ("standin-yanked", "0.1.0", ""),
        ]),
    )
    .unwrap();
    std::fs::write(
        tree.join("sub/Cargo.lock"),
        lock(&[("standin", "0.1.1", ""), ("standin-b", "1.0.0", "")]),
    )
    .unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-q", "-m", "locks"]);

    let before = host.registry.hits().len();
    let o = host.work(&tree, &["--locked-crates"]);
    assert_eq!(o.status.code(), Some(0), "{}", said(&o));
    let hits = host.registry.hits();
    let after = &hits[before..];
    let pos = |path: &str| {
        after
            .iter()
            .position(|p| p == path)
            .unwrap_or_else(|| panic!("missing {path} in {after:?}"))
    };
    // Both crates of Cargo.lock resolved in one batch (both index reads before either download);
    // merging the two lockfiles fails batch resolution on standin@0.1.0 vs 0.1.1 and falls back
    // to fetching one crate at a time.
    assert!(
        pos("st/an/standin").max(pos("st/an/standin-a"))
            < pos("dl/standin/0.1.0/download").min(pos("dl/standin-a/1.0.0/download")),
        "{after:?}"
    );
    // Another registry's cache must not skip fetching from the active crates.io registry.
    let _ = pos("dl/standin/0.1.1/download");
    let _ = pos("dl/standin-b/1.0.0/download");
    assert!(
        !after
            .iter()
            .any(|p| p == "dl/standin-yanked/0.1.0/download"),
        "already-cached yanked crate should not be re-downloaded: {after:?}"
    );
}
