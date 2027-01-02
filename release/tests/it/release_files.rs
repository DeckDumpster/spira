// The release's package files and their record, through spira/release-files.sh on fixture trees:
// the workspace itself, copied, so the packages are the ones cargo makes of the real crates.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use testkit::TempDir;

const SDK: &str = "spira-provider-sdk";
const EXECUTOR: &str = "examples/linux-executor";

fn repo_root() -> PathBuf {
    Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf()
}

fn script(args: &[&str]) -> Output {
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("spira/release-files.sh"))
        .args(args)
        .env("CARGO_NET_OFFLINE", "true");
    cmd.output().unwrap()
}

fn ok(o: &Output) -> String {
    assert!(
        o.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn refused(o: &Output) -> String {
    assert!(
        !o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A copy of this workspace's tracked and new files, symlinks kept, in a directory of its own.
fn workspace() -> (TempDir, PathBuf) {
    let dir = TempDir::new("release-files-ws");
    let root = repo_root();
    let listed = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let tree = dir.mkdir("tree");
    for rel in listed.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rel = Path::new(std::str::from_utf8(rel).unwrap());
        let (from, to) = (root.join(rel), tree.join(rel));
        let Ok(meta) = std::fs::symlink_metadata(&from) else {
            continue;
        };
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        if meta.file_type().is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from).unwrap(), &to).unwrap();
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
    (dir, tree)
}

fn commit_all(tree: &Path, message: &str) -> String {
    testkit::git(tree, &["add", "-A"]);
    testkit::git(
        tree,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ],
    );
    testkit::git(tree, &["rev-parse", "HEAD"])
}

fn sha256(file: &Path) -> String {
    let out = Command::new("sha256sum").arg(file).output().unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_string()
}

/// `make` of `tree` into a new directory of `out`, with a stand-in tarball.
fn make(tree: &Path, out: &Path, commit: &str) -> PathBuf {
    let tarball = out.join("tarball-src").join("spira-0.1.50.tar.gz");
    std::fs::create_dir_all(tarball.parent().unwrap()).unwrap();
    std::fs::write(&tarball, "the runtime tarball").unwrap();
    let files = out.join("files");
    ok(&script(&[
        "make",
        "--workspace",
        s(tree),
        "--tarball",
        s(&tarball),
        "--version",
        "spira-0.1.50",
        "--commit",
        commit,
        "--out",
        s(&files),
    ]));
    std::fs::copy(&tarball, files.join("spira-0.1.50.tar.gz")).unwrap();
    files
}

fn record(files: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(files.join("release-record.json")).unwrap())
        .unwrap()
}

#[test_id(truz16z)]
#[test]
fn the_release_files_step_makes_the_packages_and_a_record_whose_checksums_are_the_files() {
    let (dir, tree) = workspace();
    let files = make(&tree, dir.path(), "c0ffee");
    let rec = record(&files);
    assert_eq!(rec["release"], "spira-0.1.50");
    assert_eq!(rec["commit"], "c0ffee");
    let mut named = vec![(
        rec["runtime"]["file"].as_str().unwrap().to_string(),
        rec["runtime"]["sha256"].as_str().unwrap().to_string(),
    )];
    for p in rec["packages"].as_array().unwrap() {
        assert_eq!(
            p["file"],
            format!(
                "{}-{}.crate",
                p["name"].as_str().unwrap(),
                p["version"].as_str().unwrap()
            )
        );
        named.push((
            p["file"].as_str().unwrap().to_string(),
            p["sha256"].as_str().unwrap().to_string(),
        ));
    }
    let names: Vec<&str> = rec["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [SDK, "spira-test-support", "spira-test-id"]);
    assert_eq!(named[0].0, "spira-0.1.50.tar.gz");
    for (file, sha) in named {
        assert_eq!(sha256(&files.join(&file)), sha, "{file}");
    }
    ok(&script(&[
        "verify",
        "--dir",
        s(&files),
        "--commit",
        "c0ffee",
    ]));
}

#[test_id(tvc30ga)]
#[test]
fn a_package_whose_source_is_unchanged_has_the_same_checksum_from_two_commits() {
    let (dir, tree) = workspace();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    let first = commit_all(&tree, "one");
    let a = make(&tree, &dir.mkdir("a"), &first);
    let second = commit_all(&tree, "two, which changes no package");
    assert_ne!(first, second);
    let b = make(&tree, &dir.mkdir("b"), &second);
    for p in record(&a)["packages"].as_array().unwrap() {
        let file = p["file"].as_str().unwrap();
        assert_eq!(sha256(&a.join(file)), sha256(&b.join(file)), "{file}");
    }
}

fn fixture_files(extra: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let dir = TempDir::new("release-files-verify");
    let files = dir.mkdir("files");
    let mut packages = vec![];
    for (file, body) in [
        ("spira-provider-sdk-0.1.0.crate", "sdk"),
        ("spira-test-id-0.1.0.crate", "id"),
    ] {
        std::fs::write(files.join(file), body).unwrap();
        packages.push(serde_json::json!({
            "name": file.trim_end_matches("-0.1.0.crate"), "version": "0.1.0", "file": file, "sha256": sha256(&files.join(file)),
        }));
    }
    std::fs::write(files.join("spira-0.1.50.tar.gz"), "tarball").unwrap();
    let rec = serde_json::json!({
        "release": "spira-0.1.50", "commit": "c0ffee",
        "runtime": {"file": "spira-0.1.50.tar.gz", "sha256": sha256(&files.join("spira-0.1.50.tar.gz"))},
        "packages": packages,
    });
    std::fs::write(files.join("release-record.json"), rec.to_string()).unwrap();
    for (file, body) in extra {
        std::fs::write(files.join(file), body).unwrap();
    }
    (dir, files)
}

#[test_id(t53taki)]
#[test]
fn publish_accepts_files_that_match_the_record() {
    let (_dir, files) = fixture_files(&[]);
    ok(&script(&[
        "verify",
        "--dir",
        s(&files),
        "--commit",
        "c0ffee",
    ]));
}

#[test_id(tjmadda)]
#[test]
fn publish_refuses_a_package_changed_after_the_record_naming_the_file() {
    let (_dir, files) = fixture_files(&[("spira-test-id-0.1.0.crate", "changed after the record")]);
    let why = refused(&script(&["verify", "--dir", s(&files)]));
    assert!(why.contains("spira-test-id-0.1.0.crate"), "{why}");
    assert!(!why.contains("spira-provider-sdk-0.1.0.crate"), "{why}");
}

#[test_id(tizh8m7)]
#[test]
fn publish_refuses_a_changed_tarball_a_missing_file_a_foreign_file_and_another_commit() {
    let (_d1, files) = fixture_files(&[("spira-0.1.50.tar.gz", "another build")]);
    assert!(refused(&script(&["verify", "--dir", s(&files)])).contains("spira-0.1.50.tar.gz"));
    let (_d2, files) = fixture_files(&[]);
    std::fs::remove_file(files.join("spira-provider-sdk-0.1.0.crate")).unwrap();
    assert!(refused(&script(&["verify", "--dir", s(&files)]))
        .contains("spira-provider-sdk-0.1.0.crate"));
    let (_d3, files) = fixture_files(&[("spira-extra-0.1.0.crate", "x")]);
    assert!(refused(&script(&["verify", "--dir", s(&files)])).contains("spira-extra-0.1.0.crate"));
    let (_d4, files) = fixture_files(&[]);
    assert!(
        refused(&script(&["verify", "--dir", s(&files), "--commit", "abc"])).contains("c0ffee")
    );
    std::fs::remove_file(files.join("release-record.json")).unwrap();
    assert!(refused(&script(&["verify", "--dir", s(&files)])).contains("release-record.json"));
}

#[test_id(t3qt0ox)]
#[test]
fn the_rehearsal_and_the_notes_name_every_file_with_its_version_and_checksum() {
    let (_dir, files) = fixture_files(&[]);
    let rec = record(&files);
    for text in [
        ok(&script(&["describe", "--dir", s(&files)])),
        ok(&script(&["describe", "--dir", s(&files), "--notes"])),
    ] {
        for p in rec["packages"].as_array().unwrap() {
            for key in ["file", "version", "sha256"] {
                assert!(
                    text.contains(p[key].as_str().unwrap()),
                    "{key} of {p} in {text}"
                );
            }
        }
        assert!(
            text.contains(rec["runtime"]["sha256"].as_str().unwrap()),
            "{text}"
        );
        assert!(text.contains("release-record.json"), "{text}");
    }
}

/// `executor` of the executor source and the package files, copied alone into an empty directory.
fn build_alone(files: &Path, out: &Path, target: &Path) -> Output {
    let source = out.join("source");
    ok(&Command::new("cp")
        .args(["-r"])
        .arg(repo_root().join(EXECUTOR))
        .arg(&source)
        .output()
        .unwrap());
    script(&[
        "executor",
        "--from",
        s(&source),
        "--files",
        s(files),
        "--target-dir",
        s(target),
        "--work",
        s(&out.join("work")),
    ])
}

#[test_id(tfhuhdh)]
#[test]
fn the_executor_builds_and_passes_its_tests_alone_with_only_the_package_files() {
    let (dir, tree) = workspace();
    let files = make(&tree, dir.path(), "c0ffee");
    let out = ok(&build_alone(
        &files,
        &dir.mkdir("alone"),
        &dir.mkdir("target"),
    ));
    let binary = out
        .lines()
        .find_map(|l| l.strip_prefix("executor: "))
        .expect("the built executor is named");
    assert!(Path::new(binary).is_file(), "{out}");
    assert!(out.contains("test result: ok"), "{out}");
    let work = dir.path().join("alone/work");
    assert!(
        !work.join("Cargo.toml").exists() && !work.join("executor/spira-provider-sdk").exists()
    );
    assert!(work
        .join("executor/vendor/spira-provider-sdk/Cargo.toml")
        .is_file());
}

#[test_id(t572hkd)]
#[test]
fn the_same_executor_source_builds_against_two_compatible_sdk_packages_changing_only_the_pins() {
    let (dir, tree) = workspace();
    let first = make(&tree, &dir.mkdir("one"), "c0ffee");
    let (was, now) = bump_sdk(&tree);
    let second = make(&tree, &dir.mkdir("two"), "c0ffef");
    let (pins_one, pins_two) = (
        ok(&script(&["pins", "--dir", s(&first)])),
        ok(&script(&["pins", "--dir", s(&second)])),
    );
    let changed: Vec<(&str, &str)> = pins_one
        .lines()
        .zip(pins_two.lines())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert!(
        changed[0]
            .0
            .starts_with(&format!("spira-provider-sdk {was} "))
            && changed[0]
                .1
                .starts_with(&format!("spira-provider-sdk {now} "))
    );
    let target = dir.mkdir("target");
    for (n, files) in [&first, &second].into_iter().enumerate() {
        let out = ok(&build_alone(
            files,
            &dir.mkdir(&format!("built-{n}")),
            &target,
        ));
        assert!(out.contains("test result: ok"), "{out}");
    }
}

/// Moves the SDK in `tree` to its next patch version: the version it had, and the one it has.
fn bump_sdk(tree: &Path) -> (String, String) {
    let manifest = tree.join(SDK).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let was = text
        .lines()
        .find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("the SDK states its version")
        .to_string();
    let (series, patch) = was.rsplit_once('.').unwrap();
    let now = format!("{series}.{}", patch.parse::<u32>().unwrap() + 1);
    let bumped = text.replacen(
        &format!("version = \"{was}\""),
        &format!("version = \"{now}\""),
        1,
    );
    std::fs::write(manifest, bumped).unwrap();
    (was, now)
}

/// A scratch git repository with `files` (path, body), tagged `tag` once committed.
fn repo_with(tag: Option<&str>, files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let dir = TempDir::new("release-files-repo");
    let repo = dir.mkdir("repo");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    for (path, body) in files {
        std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.join(path), body).unwrap();
    }
    commit_all(&repo, "one");
    if let Some(tag) = tag {
        testkit::git(&repo, &["tag", tag]);
    }
    (dir, repo)
}

#[test_id(twd84fo)]
#[test]
fn the_previous_executor_is_skipped_by_name_when_there_is_none_or_it_shipped_none_or_is_not_compatible(
) {
    let (dir, tree) = repo_with(Some("spira-0.1.49"), &[("a.txt", "a")]);
    let (_d, files) = fixture_files(&[]);
    let work = dir.mkdir("work");
    let run = |prev: &str, tree: &Path| {
        ok(&script(&[
            "prev-executor",
            "--prev",
            prev,
            "--tree",
            s(tree),
            "--files",
            s(&files),
            "--work",
            s(&work),
        ]))
    };
    assert!(run("", &tree).contains("no previous release"));
    let missing = refused(&script(&[
        "prev-executor",
        "--prev",
        "spira-0.1.2",
        "--tree",
        s(&tree),
        "--files",
        s(&files),
        "--work",
        s(&work),
    ]));
    assert!(
        missing.contains("spira-0.1.2") && missing.contains("fetch the tags"),
        "{missing}"
    );
    assert!(run("spira-0.1.49", &tree).contains("shipped no executor source"));

    let sdk_manifest = "[package]\nname = \"x\"\nversion = \"0.0.5\"\n";
    let paths: Vec<String> = [EXECUTOR, SDK, "spira-test-support", "spira-test-id"]
        .iter()
        .map(|p| {
            format!(
                "{p}/{}",
                if *p == EXECUTOR {
                    "build.sh"
                } else {
                    "Cargo.toml"
                }
            )
        })
        .collect();
    let shipped: Vec<(&str, &str)> = paths
        .iter()
        .map(|p| {
            (
                p.as_str(),
                if p.ends_with("build.sh") {
                    "exit 1\n"
                } else {
                    sdk_manifest
                },
            )
        })
        .collect();
    let (_d2, old) = repo_with(Some("spira-0.1.48"), &shipped);
    let said = run("spira-0.1.48", &old);
    assert!(
        said.contains("is not compatible with 0.0.5") && said.contains("not built"),
        "{said}"
    );
}

#[test_id(t6tkvz0)]
#[test]
fn the_previous_executor_is_built_against_the_new_packages_when_the_versions_are_compatible() {
    let (dir, tree) = workspace();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    commit_all(&tree, "the previous release");
    testkit::git(&tree, &["tag", "spira-0.1.49"]);
    let files = make(&tree, &dir.mkdir("new"), "c0ffee");
    let said = ok(&script(&[
        "prev-executor",
        "--prev",
        "spira-0.1.49",
        "--tree",
        s(&tree),
        "--files",
        s(&files),
        "--work",
        s(&dir.mkdir("prev")),
        "--target-dir",
        s(&dir.mkdir("target")),
    ]));
    assert!(
        said.contains("building spira-0.1.49's executor against spira-0.1.50's packages"),
        "{said}"
    );
    assert!(said.contains("test result: ok"), "{said}");
}

/// The tree of a release: the workspace as a repository with one tag, which carries the packages.
fn tagged_workspace() -> (TempDir, PathBuf) {
    let (dir, tree) = workspace();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    commit_all(&tree, "the release");
    testkit::git(&tree, &["tag", "spira-0.1.49"]);
    (dir, tree)
}

fn change_sdk(tree: &Path) {
    let lib = tree.join(SDK).join("src/toolkit.rs");
    let mut text = std::fs::read_to_string(&lib).unwrap();
    text.push_str("\n// a change of the package's shipped source\n");
    std::fs::write(lib, text).unwrap();
}

#[test_id(te7zknm)]
#[test]
fn the_gate_is_red_for_changed_sdk_source_under_a_version_a_release_carries_and_green_under_a_new_one(
) {
    let (_dir, tree) = tagged_workspace();
    let green = ok(&script(&["gate", s(&tree)]));
    assert!(
        green.contains("fence: release-files checked 3 packages"),
        "{green}"
    );
    let declared = spira_config::gate_input::declared(&green);
    assert_eq!(declared[0].argv, ["git", "tag", "--list"]);
    assert!(declared[0].matches(&testkit::git(&tree, &["tag", "--list"])));

    change_sdk(&tree);
    commit_all(&tree, "change the SDK");
    let why = refused(&script(&["gate", s(&tree)]));
    let (was, _) = bump_sdk(&tree);
    assert!(
        why.contains(SDK) && why.contains(&was) && why.contains("spira-0.1.49"),
        "{why}"
    );

    ok(&script(&["gate", s(&tree)]));
}

#[test_id(t3k55kl)]
#[test]
fn the_gate_is_green_when_no_release_tag_carries_the_package_yet() {
    let (dir, tree) = workspace();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    for p in [SDK, "spira-test-support", "spira-test-id"] {
        std::fs::rename(tree.join(p), dir.path().join(p)).unwrap();
    }
    commit_all(&tree, "a release before the packages");
    testkit::git(&tree, &["tag", "spira-0.1.40"]);
    for p in [SDK, "spira-test-support", "spira-test-id"] {
        std::fs::rename(dir.path().join(p), tree.join(p)).unwrap();
    }
    commit_all(&tree, "the packages");
    ok(&script(&["gate", s(&tree)]));
}

#[test_id(t54ku25)]
#[test]
fn the_gate_that_cannot_read_the_release_tags_says_so_and_refuses() {
    let (_dir, tree) = workspace();
    let why = refused(&script(&["gate", s(&tree)]));
    assert!(
        why.contains("release tags") && why.contains("cannot be read"),
        "{why}"
    );
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    commit_all(&tree, "no tag at all");
    let why = refused(&script(&["gate", s(&tree)]));
    assert!(why.contains("no release tag"), "{why}");
}

#[test_id(tozo51f)]
#[test]
fn the_gate_reads_no_tag_for_a_branch_that_changes_no_package() {
    let (_dir, tree) = workspace();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    let base = commit_all(&tree, "base, with no release tag in the repository");
    std::fs::write(tree.join("elsewhere.txt"), "x").unwrap();
    commit_all(&tree, "a change outside the packages");
    let said = ok(&script(&["gate", s(&tree), "--base", &base]));
    assert!(said.contains("source unchanged"), "{said}");
}

/// What a reader's glob of the runtime tarball (`spira-*.tar.gz`, `tested/*.tar.gz`) selects.
fn glob_matches(pattern: &str, name: &str) -> bool {
    let (head, tail) = pattern.split_once('*').expect("a glob with one star");
    name.len() >= head.len() + tail.len() && name.starts_with(head) && name.ends_with(tail)
}

#[test_id(td04gvo)]
#[test]
fn with_the_packages_and_the_record_beside_it_each_reader_selects_exactly_the_runtime_tarball() {
    let beside = [
        "spira-0.1.50.tar.gz",
        "spira-provider-sdk-0.1.0.crate",
        "spira-test-support-0.1.0.crate",
        "spira-test-id-0.1.0.crate",
        "release-record.json",
    ];
    for (workflow, at_least) in [
        (".github/workflows/acceptance.yml", 4),
        (".github/workflows/gate.yml", 2),
    ] {
        let text = std::fs::read_to_string(repo_root().join(workflow)).unwrap();
        let globs: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '(' || c == ')')
            .filter(|w| w.ends_with("*.tar.gz"))
            .map(|w| w.rsplit('/').next().unwrap())
            .collect();
        assert!(globs.len() >= at_least, "{workflow}: {globs:?}");
        for glob in globs {
            let hit: Vec<&&str> = beside.iter().filter(|n| glob_matches(glob, n)).collect();
            assert_eq!(hit, [&"spira-0.1.50.tar.gz"], "{workflow}: {glob}");
        }
    }
}

#[test_id(tjwbvv8)]
#[test]
fn deploy_finds_exactly_the_runtime_tarball_among_a_releases_files() {
    let dir = TempDir::new("release-files-deploy");
    let bin = dir.mkdir("bin");
    testkit::write_exe(
        bin.join("gh"),
        r#"#!/bin/sh
case "$*" in
  *"release view"*assets*) printf '{"assets":[{"name":"spira-0.1.50.tar.gz"},{"name":"spira-provider-sdk-0.1.0.crate"},{"name":"spira-test-id-0.1.0.crate"},{"name":"spira-test-support-0.1.0.crate"},{"name":"release-record.json"}]}' ;;
  *"release view"*isDraft*) printf '{"isDraft":false}' ;;
  *) exit 1 ;;
esac
"#,
    );
    let config = bin.join("spira-config");
    std::fs::copy(testkit::bin_exe("spira-config"), &config).unwrap();
    let root = repo_root();
    let out = Command::new("bash")
        .arg(root.join("spira/deploy.sh"))
        .args(["--dry-run", "spira-0.1.50"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("HOME", dir.path())
        .env("SPIRA_TOML", root.join("spira/testlib/complete.toml"))
        .env("SPIRA_HOME", root.join("spira"))
        .env("SPIRA_RUN", dir.mkdir("run"))
        .env("SPIRA_RELEASES", dir.mkdir("releases"))
        .env("GH_REPO", "o/r")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("would install asset: spira-0.1.50.tar.gz"),
        "{text}"
    );
}
