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

/// `gate`'s take-on alone: the tree's `debug` directory, still held by the gate.
fn take_on(
    t: &Path,
    real: &Real,
    name: &str,
    rev: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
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
            None,
            BuildsFor {
                repo: "r",
                path: &path,
            },
        )
        .unwrap();
    assert!(
        matches!(out.build_dir, BuildDir::Warm { .. }),
        "{}",
        out.line
    );
    let debug = fs::read_link(tree.join("target/debug")).unwrap();
    (tree, debug)
}

/// Every file under `dir`, by path relative to it.
fn files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(d) = left.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            match e.file_type().unwrap() {
                k if k.is_dir() => left.push(e.path()),
                k if k.is_file() => found.push(e.path().strip_prefix(dir).unwrap().to_path_buf()),
                _ => {}
            }
        }
    }
    found.sort();
    found
}

/// Every file but the ones cargo or rustc were seen to write into: dep-info, split debug info,
/// fingerprints, a build script's `out` and logs, and the top-level locks and `.rustc_info.json`.
fn build_outputs(dir: &Path) -> Vec<std::path::PathBuf> {
    files(dir)
        .into_iter()
        .filter(|f| {
            let path = f.to_string_lossy();
            let name = f.file_name().unwrap().to_string_lossy();
            let script = path.contains("build/")
                && (path.contains("/out/")
                    || ["output", "root-output", "stderr"].contains(&&*name));
            let written = [".d", ".dwo", ".timestamp", ".json"]
                .iter()
                .any(|x| name.ends_with(x))
                || name.starts_with(".cargo-");
            !(script || written || path.contains(".fingerprint/"))
        })
        .collect()
}

/// Every build output under `dir`'s `debug` and `spawn-tally` is the file of that name in `of`.
fn assert_shares_build_output(dir: &Path, of: &Path) {
    for sub in ["debug", "spawn-tally"] {
        let outputs = build_outputs(&dir.join(sub));
        assert!(!outputs.is_empty(), "{sub}");
        for f in outputs {
            let f = Path::new(sub).join(f);
            assert_eq!(inode(&dir.join(&f)), inode(&of.join(&f)), "{f:?}");
        }
    }
}

fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).unwrap().ino()
}

fn pooled(t: &Path) -> std::path::PathBuf {
    let mut entries: Vec<_> = fs::read_dir(t.join("root/warm-debug/r"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    entries.pop().unwrap()
}

/// The bytes and mtime of every file under `dir`.
fn snapshot(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>, std::time::SystemTime)> {
    files(dir)
        .into_iter()
        .map(|f| {
            let p = dir.join(&f);
            let at = fs::metadata(&p).unwrap().modified().unwrap();
            (f, fs::read(&p).unwrap(), at)
        })
        .collect()
}

/// A library with a build script and a test, a program on it and a procedural macro, split debug
/// info on: every kind of file a build rewrites.
fn every_kind(repo: &Path, word: &str) {
    write(
        repo,
        "Cargo.toml",
        "[workspace]\nmembers = [\"lib\", \"bin\", \"mac\"]\nresolver = \"2\"\n[profile.dev]\nsplit-debuginfo = \"unpacked\"\nincremental = false\n",
    );
    for (name, extra) in [
        ("lib", ""),
        ("bin", "[dependencies]\nlib = { path = \"../lib\" }\n"),
        ("mac", "[lib]\nproc-macro = true\n"),
    ] {
        write(
            repo,
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            ),
        );
    }
    write(
        repo,
        "lib/build.rs",
        "fn main() {\n    println!(\"cargo:rerun-if-changed=src\");\n    let out = std::env::var(\"OUT_DIR\").unwrap() + \"/word.rs\";\n    std::fs::write(out, std::fs::read_to_string(\"src/word.txt\").unwrap()).unwrap();\n}\n",
    );
    write(repo, "lib/src/word.txt", &format!("\"{word}\""));
    write(
        repo,
        "lib/src/lib.rs",
        "pub const WORD: &str = include!(concat!(env!(\"OUT_DIR\"), \"/word.rs\"));\n#[test]\nfn t() {}\n",
    );
    write(
        repo,
        "bin/src/main.rs",
        &format!("fn main() {{ println!(\"{{}} {word}\", lib::WORD) }}\n"),
    );
    write(repo, "mac/src/lib.rs", &format!("// {word}\n"));
}

fn build_everything(tree: &Path) {
    for into in ["target", "target/spawn-tally"] {
        run(
            tree,
            "cargo",
            &[
                "build",
                "--offline",
                "--locked",
                "--all-targets",
                "--target-dir",
                into,
            ],
        );
    }
}

/// A pool holding one finished gate's build of `every_kind`, and that commit and the next.
fn gated_every_kind(name: &str) -> (testkit::TempDir, Real, String, String) {
    let t = testkit::TempDir::new(name);
    let repo = t.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    every_kind(&repo, "one");
    write(&repo, ".gitignore", "target/\n");
    run(&repo, "cargo", &["generate-lockfile", "--offline"]);
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "one"]);
    let first = git(&repo, &["rev-parse", "HEAD"]);
    every_kind(&repo, "two");
    git(&repo, &["commit", "-qam", "two"]);
    let second = git(&repo, &["rev-parse", "HEAD"]);
    let real = Real::new(testkit::manifest_dir().join("../spira"));

    let tree = t.path().join("worktree/.gate.r.first");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            tree.to_str().unwrap(),
            &first,
        ],
    );
    let path = std::env::var("PATH").unwrap();
    real.target_on_tmpfs(
        &tree,
        t.path().join("root").to_str().unwrap(),
        t.path().to_str().unwrap(),
        &Limits {
            cap_mib: 1 << 20,
            shed_free_mib: 0,
        },
        None,
        BuildsFor {
            repo: "r",
            path: &path,
        },
    )
    .unwrap();
    build_everything(&tree);
    real.release_target(&tree, false, true, 1 << 20, "r");
    (t, real, first, second)
}

#[test_id(t64c2hu)]
#[test]
fn a_gate_adopting_the_last_pooled_directory_shares_its_build_output_with_it() {
    let (t, real, first, _) = gated_every_kind("gate-share-adopt");

    let (_, one) = take_on(t.path(), &real, ".gate.r.one", &first);
    let (_, two) = take_on(t.path(), &real, ".gate.r.two", &first);

    let entry = pooled(t.path());
    for debug in [&one, &two] {
        assert_shares_build_output(debug.parent().unwrap(), &entry);
    }
}

#[test_id(tdcuxlz)]
#[test]
fn a_gates_build_writes_into_no_file_the_pool_or_another_gate_reads() {
    let (t, real, first, second) = gated_every_kind("gate-share-isolated");

    let (_, other) = take_on(t.path(), &real, ".gate.r.other", &first);
    let (building, built) = take_on(t.path(), &real, ".gate.r.building", &second);
    let entry = pooled(t.path());
    let before = (snapshot(&entry), snapshot(&other));
    let had = snapshot(&built);

    build_everything(&building);

    assert!(had != snapshot(&built), "the build rewrote nothing");
    assert_eq!(snapshot(&entry), before.0, "the pooled entry changed");
    assert_eq!(snapshot(&other), before.1, "the other gate's units changed");
}

#[test_id(tg7vw4g)]
#[test]
fn a_builder_directory_gate_handing_on_to_an_empty_pool_writes_no_build_output() {
    let (t, real, builder) = submitted("gate-share-builder");
    write(&builder.dir, "spawn-tally/debug/deps/libclippy.rmeta", "x");
    let rev = builder.tip.clone();
    let (build_dir, _) = gate_with(t.path(), &real, ".gate.r.a", &rev, Some(&builder));
    assert_eq!(build_dir, BuildDir::Builder);
    assert_shares_build_output(&pooled(t.path()), &builder.dir);
}

/// The root `base`, `middle` on it, and the leaves `spira-runtime` and `top` on that.
fn fanned(name: &str) -> (testkit::TempDir, Real, String) {
    let t = testkit::TempDir::new(name);
    let repo = t.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    write(
        &repo,
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"middle\", \"spira-runtime\", \"top\"]\nresolver = \"2\"\n",
    );
    for (name, dep) in [
        ("base", ""),
        ("middle", "base"),
        ("spira-runtime", "middle"),
        ("top", "middle"),
    ] {
        // As the tree's crates do: a crate's `integration` forwards to each dependency's.
        let (forward, deps) = if dep.is_empty() {
            (String::new(), String::new())
        } else {
            (
                format!("\"{dep}/integration\""),
                format!("[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n"),
            )
        };
        write(
            &repo,
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = [{forward}]\n{deps}"),
        );
        write(
            &repo,
            &format!("{name}/src/lib.rs"),
            "pub fn one() -> u32 {\n    1\n}\n",
        );
    }
    let clippy = fs::read_to_string(testkit::manifest_dir().join("spawn-tally/clippy.toml"));
    write(&repo, "gate/spawn-tally/clippy.toml", &clippy.unwrap());
    write(&repo, ".gitignore", "target/\n");
    run(&repo, "cargo", &["generate-lockfile", "--offline"]);
    git(&repo, &["init", "-q", "-b", "local/main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "A"]);
    let a = git(&repo, &["rev-parse", "HEAD"]);
    (t, Real::new(testkit::manifest_dir().join("../spira")), a)
}

/// Land a change to `krate` on the landing ref.
fn land(t: &Path, krate: &str) -> String {
    let repo = t.join("repo");
    git(&repo, &["checkout", "-q", "local/main"]);
    write(
        &repo,
        &format!("{krate}/src/lib.rs"),
        "pub fn one() -> u32 {\n    1\n}\npub fn two() -> u32 {\n    2\n}\n",
    );
    git(&repo, &["commit", "-qam", krate]);
    git(&repo, &["rev-parse", "HEAD"])
}

/// A branch on the landing ref touching the leaf `krate`.
fn branch(t: &Path, krate: &str) -> String {
    let repo = t.join("repo");
    git(&repo, &["checkout", "-q", "--detach", "local/main"]);
    write(
        &repo,
        &format!("{krate}/src/lib.rs"),
        "pub fn one() -> u32 {\n    1\n}\npub fn mine() -> u32 {\n    3\n}\n",
    );
    git(&repo, &["commit", "-qam", "branch"]);
    git(&repo, &["rev-parse", "HEAD"])
}

fn toolchain_path() -> String {
    let toolchain = Path::new(env!("CARGO")).parent().unwrap();
    let bins = testkit::bin_exe("spira-config");
    format!(
        "{}:{}:{}",
        toolchain.display(),
        bins.parent().unwrap().display(),
        system_paths::SYSTEM_PATH_MIN
    )
}

/// `program` in the environment a gate of this fixture compiles in, the prebuild's own.
fn hermetic(t: &Path, cwd: &Path, program: &str, args: &[&str]) -> std::process::Output {
    Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", toolchain_path())
        .env("HOME", t)
        .env("CARGO_NET_OFFLINE", "true")
        .env("TMPDIR", t)
        .output()
        .unwrap()
}

fn succeeded(o: std::process::Output) -> String {
    assert!(
        o.status.success(),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// `gate prebuild repo`, as a landing starts it.
fn prebuild(t: &Path) {
    let map = spira_config::process::fixture_repo_map(t, &["repo"]);
    let path = toolchain_path();
    let toolchain = Path::new(env!("CARGO")).parent().unwrap();
    let box_path = format!("{}:{}", toolchain.display(), system_paths::SYSTEM_PATH_MIN);
    let root = t.join("root");
    let release = t.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    let config = testkit::bin_exe("spira-config");
    std::os::unix::fs::symlink(&config, release.join("bin/spira-config")).unwrap();
    let source = testkit::manifest_dir().parent().unwrap().join("spira");
    std::os::unix::fs::symlink(source, release.join("spira")).unwrap();
    let toml = spira_config::process::fixture_toml(
        t,
        &[
            ("SPIRA_PATH", &box_path),
            ("SPIRA_RUN", t.to_str().unwrap()),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_GATE_TARGET_ROOT", root.to_str().unwrap()),
        ],
    );
    let o = Command::new(testkit::bin_exe("gate"))
        .args(["prebuild", "repo"])
        .env_clear()
        .env("PATH", &path)
        .env("HOME", t)
        .env("CARGO_NET_OFFLINE", "true")
        .env("TMPDIR", t)
        .env("SPIRA_TOML", toml)
        .env(spira_config::build::CACHE_ENV, "off")
        .env("SPIRA_TMPFS_SHED_FREE_MIB", "0")
        .env(spira_config::RELEASE_ENV, &release)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

/// What a unit gate of a branch touching `krate` compiles at `rev`: in its debug directory by
/// the build phase's commands, and in its spawn-tally directory by the fence.
fn unit_gate(
    t: &Path,
    real: &Real,
    name: &str,
    rev: &str,
    krate: &str,
    builder: Option<&gate::ports::Builder>,
) -> (BuildDir, BTreeSet<String>, BTreeSet<String>) {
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
    let path = toolchain_path();
    let out = real
        .target_on_tmpfs(
            &tree,
            t.join("root").to_str().unwrap(),
            t.to_str().unwrap(),
            &lim,
            builder,
            BuildsFor {
                repo: "repo",
                path: &path,
            },
        )
        .unwrap();
    let mut compiled = BTreeSet::new();
    for line in gate::compose::unit_build_commands(&[krate.to_string()], &[], &[], 2) {
        let line = format!("{line} --message-format=json");
        let built = succeeded(hermetic(t, &tree, "sh", &["-c", &line]));
        compiled.extend(
            built
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter(|m| m["reason"] == "compiler-artifact" && m["fresh"] == false)
                .map(|m| m["target"]["name"].as_str().unwrap().replace('_', "-")),
        );
    }
    write(&tree, "target/spira-row-units", "");
    succeeded(hermetic(
        t,
        &tree,
        testkit::bin_exe("gate").to_str().unwrap(),
        &["spawn-tally", "--tree", ".", "--base", "local/main"],
    ));
    let ledger = fs::read_to_string(tree.join("target/spira-row-units")).unwrap();
    let tallied = gate::units::units(&ledger).compiled.into_iter().collect();
    real.release_target(&tree, false, true, lim.cap_mib, "repo");
    (out.build_dir, compiled, tallied)
}

fn only(krate: &str) -> BTreeSet<String> {
    BTreeSet::from([krate.to_string()])
}

#[test_id(t6u4x9z)]
#[test]
fn a_gate_after_a_landing_compiles_only_its_branchs_crate_not_the_crate_that_landed() {
    let (t, real, a) = fanned("gate-landed");
    unit_gate(t.path(), &real, ".gate.r.a", &a, "spira-runtime", None);
    land(t.path(), "base");
    prebuild(t.path());

    // The landed build is shared, so the second gate after the landing starts as warm.
    for (name, leaf) in [(".gate.r.b", "spira-runtime"), (".gate.r.c", "top")] {
        let rev = branch(t.path(), leaf);
        let (build_dir, compiled, _) = unit_gate(t.path(), &real, name, &rev, leaf, None);
        assert!(matches!(build_dir, BuildDir::Warm { .. }), "{build_dir:?}");
        assert_eq!(compiled, only(leaf), "{name}");
    }
}

#[test_id(tc2uf2q)]
#[test]
fn a_gates_spawn_tally_after_a_landing_checks_only_its_branchs_crate() {
    let (t, real, a) = fanned("gate-landed-tally");
    unit_gate(t.path(), &real, ".gate.r.a", &a, "spira-runtime", None);
    land(t.path(), "base");
    prebuild(t.path());

    let rev = branch(t.path(), "spira-runtime");
    let (_, _, tallied) = unit_gate(t.path(), &real, ".gate.r.b", &rev, "spira-runtime", None);

    assert_eq!(tallied, only("spira-runtime"));
}

/// `sp-a`'s builder folder, holding a build of the landing ref as it stands.
fn built_by_sp_a(t: &Path, real: &mut Real) -> gate::ports::Builder {
    use spira_config::build_dir as bd;
    let repo = t.join("repo");
    let tip = git(&repo, &["rev-parse", "local/main"]);
    let work = t.join("worktree/sp-a");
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
    let path = std::env::var("PATH").unwrap();
    let script = testkit::manifest_dir()
        .join("../spira")
        .join(bd::CLEAN_SCRIPT);
    let bases = vec![t.join("pool")];
    let mut lease = bd::lease_for(&bases, "sp-a", "repo", 4, bd::HolderKind::Hand).unwrap();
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
    real.bases = Some(bases);
    gate::ports::Builder {
        bead: "sp-a".into(),
        tip,
        dir: folder,
        wait: std::time::Duration::ZERO,
        path,
    }
}

#[test_id(tzacsrv)]
#[test]
fn a_gate_whose_builder_built_before_a_landing_compiles_only_its_branchs_crate() {
    let (t, mut real, _) = fanned("gate-landed-builder");
    let builder = built_by_sp_a(t.path(), &mut real);
    land(t.path(), "base");
    prebuild(t.path());

    let landed = git(&t.path().join("repo"), &["rev-parse", "local/main"]);
    let reservation = builder.dir.with_file_name("1.gate");
    assert!(
        reservation.exists(),
        "the builder's release reserved its folder"
    );

    let rev = branch(t.path(), "spira-runtime");
    let (build_dir, compiled, tallied) = unit_gate(
        t.path(),
        &real,
        ".gate.r.a",
        &rev,
        "spira-runtime",
        Some(&builder),
    );

    let from = |c: &str| BuildDir::Warm { from: c.into() };
    assert_eq!(
        build_dir,
        from(&landed),
        "the builder's directory was passed over for the pool's"
    );
    assert!(
        !reservation.exists(),
        "a folder the gate does not build in is not kept for it"
    );
    assert_eq!(compiled, only("spira-runtime"));
    assert_eq!(tallied, only("spira-runtime"));
}

#[test_id(t4woad2)]
#[test]
fn a_gate_whose_builder_built_on_the_prebuilt_commit_keeps_its_builders_directory() {
    let (t, mut real, _) = fanned("gate-landed-current-builder");
    prebuild(t.path());
    let builder = built_by_sp_a(t.path(), &mut real);

    let rev = branch(t.path(), "spira-runtime");
    let (build_dir, _, _) = unit_gate(
        t.path(),
        &real,
        ".gate.r.a",
        &rev,
        "spira-runtime",
        Some(&builder),
    );

    assert_eq!(build_dir, BuildDir::Builder);
}
