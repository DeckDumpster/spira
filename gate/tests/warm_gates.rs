//! Two gates of one repository, with real cargo and the real selective clean: the second builds
//! in the first's directory and compiles only what its tree changed.

use gate::ports::{BuildsFor, World};
use gate::real::Real;
use gate::target::Limits;
use gate::telemetry::BuildDir;
use spira_test_id::test_id;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let o = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let named = ["-c", "user.name=t", "-c", "user.email=t@t"];
    run(dir, "git", &[&named[..], args].concat())
}

fn write(root: &Path, file: &str, text: &str) {
    let p = root.join(file);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

/// `base`, `middle` on it and the leaf `top` on that, with a tracked symlink and a file outside
/// every crate that `base` includes.
fn workspace(repo: &Path) {
    write(
        repo,
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"middle\", \"top\"]\nresolver = \"2\"\n",
    );
    for (name, dep, body) in [
        (
            "base",
            "",
            "pub const WORD: &str = include_str!(\"../../shared.txt\");\n",
        ),
        ("middle", "base", "pub use base::WORD;\n"),
        (
            "top",
            "middle",
            "pub fn word() -> &'static str { middle::WORD }\n",
        ),
    ] {
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n")
        };
        write(
            repo,
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{deps}"
            ),
        );
        write(repo, &format!("{name}/src/lib.rs"), body);
    }
    write(repo, "shared.txt", "one");
    write(repo, ".gitignore", "target/\n");
    std::os::unix::fs::symlink("shared.txt", repo.join("link.txt")).unwrap();
    run(repo, "cargo", &["generate-lockfile", "--offline"]);
    git(repo, &["init", "-q"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
}

/// One gate over `rev`: prepare, build, finish. How the directory was filled, and the crates compiled.
fn gate(t: &Path, real: &Real, name: &str, rev: &str) -> (BuildDir, BTreeSet<String>) {
    gate_with(t, real, name, rev, None)
}

fn gate_with(
    t: &Path,
    real: &Real,
    name: &str,
    rev: &str,
    builder: Option<&gate::ports::Builder>,
) -> (BuildDir, BTreeSet<String>) {
    let tree = t.join("worktree").join(name);
    git(
        &t.join("repo"),
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            tree.to_str().unwrap(),
            rev,
        ],
    );
    let lim = Limits {
        cap_mib: 1 << 20,
        shed_free_mib: 0,
    };
    let path = std::env::var("PATH").unwrap();
    let out = real
        .target_on_tmpfs(
            &tree,
            t.join("root").to_str().unwrap(),
            t.to_str().unwrap(),
            &lim,
            builder,
            BuildsFor {
                repo: "r",
                path: &path,
            },
        )
        .unwrap();
    let built = run(
        &tree,
        "cargo",
        &["build", "--offline", "--locked", "--message-format=json"],
    );
    let compiled = built
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["fresh"] == false)
        .map(|m| m["target"]["name"].as_str().unwrap().to_string())
        .collect();
    real.release_target(&tree, false, true, lim.cap_mib, "r");
    (out.build_dir, compiled)
}

#[test_id(tsg9m2u)]
#[test]
fn a_second_gate_compiles_only_the_leaf_crate_its_tree_changed() {
    let t = testkit::TempDir::new("gate-two-gates");
    let repo = t.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    workspace(&repo);
    let first = git(&repo, &["rev-parse", "HEAD"]);
    write(
        &repo,
        "top/src/lib.rs",
        "pub fn word() -> &'static str { middle::WORD.trim() }\n",
    );
    git(&repo, &["commit", "-qam", "leaf"]);
    let second = git(&repo, &["rev-parse", "HEAD"]);
    let real = Real::new(testkit::manifest_dir().join("../spira"));

    let (_, compiled) = gate(t.path(), &real, ".gate.r.first", &first);
    assert_eq!(compiled.len(), 3, "{compiled:?}");

    let (build_dir, compiled) = gate(t.path(), &real, ".gate.r.second", &second);
    assert!(matches!(build_dir, BuildDir::Warm { .. }), "{build_dir:?}");
    assert_eq!(compiled, BTreeSet::from(["top".to_string()]));
}

/// The donor never rebuilds a crate its tree changed: the next gate must not call the old unit fresh.
#[test_id(t4wxnke)]
#[test]
fn a_crate_the_donating_gate_never_rebuilt_is_rebuilt_by_the_next() {
    let t = testkit::TempDir::new("gate-stale-unit");
    let repo = t.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    workspace(&repo);
    let first = git(&repo, &["rev-parse", "HEAD"]);
    write(&repo, "shared.txt", "two");
    git(&repo, &["commit", "-qam", "included file"]);
    let second = git(&repo, &["rev-parse", "HEAD"]);
    let real = Real::new(testkit::manifest_dir().join("../spira"));
    gate(t.path(), &real, ".gate.r.first", &first);

    // A gate of `second` that is judged without building anything.
    let tree = t.path().join("worktree/.gate.r.idle");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            tree.to_str().unwrap(),
            &second,
        ],
    );
    let lim = Limits {
        cap_mib: 1 << 20,
        shed_free_mib: 0,
    };
    let path = std::env::var("PATH").unwrap();
    let root = t.path().join("root");
    real.target_on_tmpfs(
        &tree,
        root.to_str().unwrap(),
        t.path().to_str().unwrap(),
        &lim,
        None,
        BuildsFor {
            repo: "r",
            path: &path,
        },
    )
    .unwrap();
    real.release_target(&tree, false, true, lim.cap_mib, "r");

    let (build_dir, compiled) = gate(t.path(), &real, ".gate.r.third", &second);
    assert!(matches!(build_dir, BuildDir::Warm { .. }), "{build_dir:?}");
    assert_eq!(compiled.len(), 3, "{compiled:?}");
}

/// A repository whose `pinned` crate bakes in the path it was built at, built and submitted by
/// `sp-a` in a folder of the pool; the gate configured to lease from it.
fn submitted(name: &str) -> (testkit::TempDir, Real, gate::ports::Builder) {
    use spira_config::build_dir as bd;
    let t = testkit::TempDir::new(name);
    let repo = t.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    workspace(&repo);
    write(
        &repo,
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"middle\", \"top\", \"pinned\"]\nresolver = \"2\"\n",
    );
    write(
        &repo,
        "pinned/Cargo.toml",
        "[package]\nname = \"pinned\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        &repo,
        "pinned/src/lib.rs",
        "pub const AT: &str = env!(\"CARGO_MANIFEST_DIR\");\n",
    );
    run(&repo, "cargo", &["generate-lockfile", "--offline"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "pinned"]);
    let tip = git(&repo, &["rev-parse", "HEAD"]);
    let home = testkit::manifest_dir().join("../spira");
    let path = std::env::var("PATH").unwrap();
    let script = home.join(bd::CLEAN_SCRIPT);

    let work = t.path().join("worktree/sp-a");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            work.to_str().unwrap(),
            &tip,
        ],
    );
    let bases = vec![t.path().join("pool")];
    let mut lease = bd::lease_for(&bases, "sp-a", "r", 4, bd::HolderKind::Hand).unwrap();
    let folder = lease.dir().to_path_buf();
    bd::clean(&script, &work, &folder, &path, false, "sp-a", None).unwrap();
    run(
        &work,
        "cargo",
        &[
            "build",
            "--offline",
            "--locked",
            "--target-dir",
            folder.to_str().unwrap(),
        ],
    );
    lease.note_root(&work);
    bd::clean(&script, &work, &folder, &path, true, "sp-a", None).unwrap();
    lease.release_reserved("sp-a").1.unwrap();

    let mut real = Real::new(home);
    real.bases = Some(bases);
    let builder = gate::ports::Builder {
        bead: "sp-a".into(),
        tip,
        dir: folder,
        wait: std::time::Duration::ZERO,
        path,
    };
    (t, real, builder)
}

fn fingerprinted(folder: &Path, package: &str) -> bool {
    let prefix = format!("{package}-");
    fs::read_dir(folder.join("debug/.fingerprint"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
}

/// A builder compiles in its own folder, outside its worktree; the gate links that folder into
/// its tree and compiles only what the merged tree changed, and what baked in the builder's path.
#[test_id(tfgxrws)]
#[test]
fn a_gate_in_its_builders_directory_compiles_only_what_changed_since_the_submit() {
    let (t, real, builder) = submitted("gate-builder-warm");
    let repo = t.path().join("repo");
    write(
        &repo,
        "top/src/lib.rs",
        "pub fn word() -> &'static str { middle::WORD.trim() }\n",
    );
    git(&repo, &["commit", "-qam", "landed meanwhile"]);
    let merged = git(&repo, &["rev-parse", "HEAD"]);

    let (build_dir, compiled) = gate_with(t.path(), &real, ".gate.r.a", &merged, Some(&builder));
    assert_eq!(build_dir, BuildDir::Builder);
    assert_eq!(
        compiled,
        BTreeSet::from(["pinned".to_string(), "top".to_string()])
    );
}

/// The gate's release keeps what it did not rebuild: a root manifest it made newer is no edit.
#[test_id(t45fekq)]
#[test]
fn a_gate_that_builds_nothing_leaves_its_builders_units() {
    let (t, real, builder) = submitted("gate-builder-release");
    let repo = t.path().join("repo");
    let manifest = fs::read_to_string(repo.join("Cargo.toml")).unwrap();
    write(&repo, "Cargo.toml", &format!("{manifest}# landed\n"));
    git(&repo, &["commit", "-qam", "landed meanwhile"]);
    let tree = t.path().join("worktree/.gate.r.a");
    git(
        &repo,
        &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
    );
    let lim = Limits {
        cap_mib: 1 << 20,
        shed_free_mib: 0,
    };
    let out = real
        .target_on_tmpfs(
            &tree,
            t.path().join("root").to_str().unwrap(),
            t.path().to_str().unwrap(),
            &lim,
            Some(&builder),
            BuildsFor {
                repo: "r",
                path: &builder.path,
            },
        )
        .unwrap();
    assert_eq!(out.build_dir, BuildDir::Builder);
    real.release_target(&tree, false, true, lim.cap_mib, "r");
    for package in ["base", "middle", "top"] {
        assert!(
            fingerprinted(&builder.dir, package),
            "{package} was dropped"
        );
    }
}
