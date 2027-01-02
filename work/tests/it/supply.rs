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
        self.work_with_env(cwd, args, &[])
    }

    fn work_with_env(&self, cwd: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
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
            .envs(extra.iter().copied())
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

#[test_id(tsup0g1)]
#[test]
fn landed_and_fork_git_dependencies_are_supplied_at_their_pinned_commit_and_branch_additions_are_refused(
) {
    use std::os::unix::fs::PermissionsExt as _;

    let work_dir = TempDir::new("work-supply-git");
    let marker = work_dir.join("build-script-ran");

    // A workspace git dependency whose tag is later moved past the commit the landing ref pinned.
    let dep = work_dir.join("dep-repo");
    std::fs::create_dir_all(dep.join("kit/src")).unwrap();
    std::fs::write(
        dep.join("Cargo.toml"),
        "[workspace]\nmembers = [\"kit\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::write(
        dep.join("kit/Cargo.toml"),
        "[package]\nname = \"kit\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        dep.join("kit/build.rs"),
        format!(
            "fn main() {{ std::fs::write({:?}, \"\").unwrap(); }}\n",
            marker.display().to_string()
        ),
    )
    .unwrap();
    std::fs::write(
        dep.join("kit/src/lib.rs"),
        "pub fn pinned() -> &'static str { \"pinned-sha1\" }\n",
    )
    .unwrap();
    git(&dep, &["init", "-q", "-b", "main"]);
    git(&dep, &["add", "."]);
    git(&dep, &["commit", "-q", "-m", "v0.2.0"]);
    git(&dep, &["tag", "v0.2.0"]);
    let sha1 = git(&dep, &["rev-parse", "HEAD"]);
    let short1 = &sha1[..7];

    std::fs::write(
        dep.join("kit/src/lib.rs"),
        "pub fn pinned() -> &'static str { \"moved-sha2\" }\n",
    )
    .unwrap();
    git(&dep, &["commit", "-q", "-am", "later"]);
    git(&dep, &["tag", "-f", "v0.2.0"]);
    let sha2 = git(&dep, &["rev-parse", "HEAD"]);
    let short2 = &sha2[..7];
    let dep_url = format!("file://{}", dep.display());

    // Consumer repository with a non-default landing ref (`landed`).
    let tree = work_dir.join("consumer");
    std::fs::create_dir_all(tree.join("src")).unwrap();
    git(&tree, &["init", "-q", "-b", "landed"]);
    std::fs::write(
        tree.join("Cargo.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n\
             [dependencies]\nkit = {{ git = \"{dep_url}\", tag = \"v0.2.0\" }}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        tree.join("src/main.rs"),
        "fn main() { println!(\"{}\", kit::pinned()); }\n",
    )
    .unwrap();
    let lock_of = |extra: &str| {
        format!(
            "version = 4\n\n\
             [[package]]\nname = \"consumer\"\nversion = \"0.1.0\"\ndependencies = [\n \"kit\",\n]\n\n\
             [[package]]\nname = \"kit\"\nversion = \"0.2.0\"\nsource = \"git+{dep_url}?tag=v0.2.0#{sha1}\"\n\
             {extra}"
        )
    };
    std::fs::write(tree.join("Cargo.lock"), lock_of("")).unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-q", "-m", "landed lock"]);

    let toml = spira_config::process::fixture_toml(work_dir.path(), &[]);
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str(&format!(
        "\n[repo.consumer]\npath = \"{}\"\nmode = \"hold\"\nbase = \"landed\"\n",
        tree.display()
    ));
    std::fs::write(&toml, text).unwrap();
    let toml_str = toml.display().to_string();
    let spira_home = spira_config::process::spira_home().display().to_string();
    let env = [
        ("SPIRA_TOML", toml_str.as_str()),
        ("SPIRA_HOME", spira_home.as_str()),
    ];

    git(&tree, &["checkout", "-q", "-b", "spira/sp-git"]);
    std::fs::write(tree.join("note.txt"), "branch\n").unwrap();
    git(&tree, &["add", "note.txt"]);
    git(&tree, &["commit", "-q", "-m", "branch work"]);

    // 1. Supply the landed pinned commit; no build script runs and only the pinned commit checks out.
    let host = Host::new(&[]);
    let o = host.work_with_env(&tree, &["--locked-crates"], &env);
    assert_eq!(o.status.code(), Some(0), "{}", said(&o));
    assert!(!marker.exists(), "build script must not run during supply");
    let checkouts = host.cargo_home.join("git/checkouts");
    let has_checkout = |short: &str| {
        std::fs::read_dir(&checkouts)
            .into_iter()
            .flatten()
            .flatten()
            .any(|d| d.path().join(short).join(".cargo-ok").is_file())
    };
    assert!(has_checkout(short1), "missing checkout for {short1}");
    assert!(!has_checkout(short2), "moved tag {short2} was checked out");

    // Building offline against a read-only `$CARGO_HOME/git` succeeds using the pinned commit.
    let set_tree_mode = |root: &Path, dir_mode: u32, file_mode: u32| {
        let mut stack = vec![root.to_path_buf()];
        let mut dirs = Vec::new();
        while let Some(d) = stack.pop() {
            dirs.push(d.clone());
            for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let _ =
                        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(file_mode));
                }
            }
        }
        for d in dirs.into_iter().rev() {
            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(dir_mode));
        }
    };
    let git_cache = host.cargo_home.join("git");
    set_tree_mode(&git_cache, 0o555, 0o444);
    let built = Command::new(std::env::var("CARGO").unwrap())
        .args(["run", "-q", "--offline"])
        .current_dir(&tree)
        .env("CARGO_HOME", &host.cargo_home)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", work_dir.join("target"))
        .output()
        .unwrap();
    set_tree_mode(&git_cache, 0o755, 0o644);
    assert!(built.status.success(), "{}", said(&built));
    assert_eq!(String::from_utf8_lossy(&built.stdout).trim(), "pinned-sha1");

    // 2. Branch behind `landed`: `landed` drops `kit`, but the fork point still supplies it.
    git(&tree, &["checkout", "-q", "landed"]);
    std::fs::write(tree.join("Cargo.lock"), "version = 4\n").unwrap();
    git(&tree, &["commit", "-q", "-am", "drop git dep on landed"]);
    git(&tree, &["checkout", "-q", "spira/sp-git"]);
    let behind_host = Host::new(&[]);
    let o = behind_host.work_with_env(&tree, &["--locked-crates"], &env);
    assert_eq!(o.status.code(), Some(0), "{}", said(&o));

    // 3. A branch that adds or changes a git dependency is refused by name and nothing is fetched.
    let rogue = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let rogue_addr = rogue.local_addr().unwrap();
    rogue.set_nonblocking(true).unwrap();
    let changed = format!(
        "version = 4\n\n\
         [[package]]\nname = \"kit\"\nversion = \"0.2.0\"\nsource = \"git+{dep_url}?tag=v0.2.0#{sha2}\"\n\n\
         [[package]]\nname = \"rogue\"\nversion = \"0.1.0\"\nsource = \"git+http://{rogue_addr}/rogue#{sha2}\"\n"
    );
    std::fs::write(tree.join("Cargo.lock"), changed).unwrap();
    git(&tree, &["commit", "-q", "-am", "branch git deps"]);
    let fresh = Host::new(&[]);
    let o = fresh.work_with_env(&tree, &["--locked-crates"], &env);
    let out = said(&o);
    assert_eq!(o.status.code(), Some(3), "{out}");
    assert!(
        out.contains(
            "cannot supply kit@0.2.0: it is a git dependency not pinned on the landing ref"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "cannot supply rogue@0.1.0: it is a git dependency not pinned on the landing ref"
        ),
        "{out}"
    );
    assert!(out.contains("work blocked"), "{out}");
    assert_eq!(
        rogue.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "nothing may be fetched from a branch-chosen git address"
    );

    // 4. A pinned commit on `landed` that the host cannot fetch is refused by name with the reason.
    let dead_lock = format!(
        "version = 4\n\n\
         [[package]]\nname = \"dead\"\nversion = \"0.1.0\"\nsource = \"git+file://{}/absent#{sha1}\"\n",
        work_dir.path().display()
    );
    git(&tree, &["checkout", "-q", "landed"]);
    std::fs::write(tree.join("Cargo.lock"), &dead_lock).unwrap();
    git(&tree, &["commit", "-q", "-am", "dead pinned git dep"]);
    git(&tree, &["checkout", "-q", "spira/sp-git"]);
    std::fs::write(tree.join("Cargo.lock"), &dead_lock).unwrap();
    git(&tree, &["commit", "-q", "-am", "follow dead pin"]);
    let o = fresh.work_with_env(&tree, &["--locked-crates"], &env);
    let out = said(&o);
    assert_eq!(o.status.code(), Some(3), "{out}");
    assert!(
        out.contains("cannot supply dead@0.1.0: `cargo fetch` failed"),
        "{out}"
    );
    assert!(out.contains("work blocked"), "{out}");
}
