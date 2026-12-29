//! The built `release import` on a real `.tar.gz`, then the built `release verify`: the only
//! run that shows real `tar` yields a release the native verify accepts.

use std::process::{Command, Output};
use testkit::ClearedEnv as _;

use release::fsutil;
use release::install::{RealUnpack, Unpack};
use release::symbols::fixture::{elf_image, MAIN};
use testkit::TempDir;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TOP: &str = "spira-20260101T000000Z";
const TOOL: &str = "#!/bin/sh\n# published\n";
const WORK: &str = "#!/bin/sh\n# published work\n";

fn file(path: &std::path::Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

#[test_id(t50rsx2)]
#[test]
fn an_imported_real_tarball_verifies() {
    let dir = TempDir::new("release-import");
    let top = dir.join("stage").join(TOP);
    file(
        &top.join("Cargo.toml"),
        "[workspace]\nmembers = [\"spira-config\", \"spira-lc\", \"tool\", \"work\"]\n",
    );
    for name in ["spira-config", "spira-lc", "tool", "work"] {
        file(
            &top.join(name).join("Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\n"),
        );
        file(&top.join(name).join("src/main.rs"), "fn main() {}\n");
    }
    file(
        &top.join("systemd/spira-job.service"),
        "[Service]\nType=oneshot\nExecStart=@SPIRA_PROD@/job.sh\n",
    );
    // The release's registry, and the real program that indexes it.
    std::fs::create_dir_all(top.join("spira")).unwrap();
    let source = testkit::manifest_dir().join("../spira");
    for part in ["conf.d", "conf.toml.d"] {
        assert!(Command::new("cp")
            .arg("-r")
            .arg(source.join(part))
            .arg(top.join("spira").join(part))
            .status()
            .unwrap()
            .success());
    }
    testkit::write_exe(top.join("spira/job.sh"), "#!/bin/sh\n");
    file(
        &top.join("spira/conf-gen.sh"),
        "echo made > \"$(dirname \"$0\")/generated\"\n",
    );
    std::fs::create_dir_all(top.join("bin")).unwrap();
    let config_program = std::fs::read(testkit::bin_exe("spira-config")).unwrap();
    testkit::write_exe(top.join("bin/spira-config"), "");
    std::fs::write(top.join("bin/spira-config"), &config_program).unwrap();
    std::fs::create_dir_all(top.join("model-bin")).unwrap();
    let lc = elf_image(&[MAIN, "sqlite3_step"], false);
    // `write_exe` sets the mode; the image replaces its text and nothing runs it.
    testkit::write_exe(top.join("bin/spira-lc"), "");
    std::fs::write(top.join("bin/spira-lc"), &lc).unwrap();
    testkit::write_exe(top.join("bin/tool"), TOOL);
    testkit::write_exe(top.join("bin/work"), WORK);
    std::os::unix::fs::symlink("../bin/work", top.join("model-bin/work")).unwrap();
    let mut manifest =
        format!("commit {SHA}\ntimestamp 20260101T000000Z\nrepo spira\nrelease-repo o/r\n");
    for (path, body) in [
        ("bin/spira-config", config_program.as_slice()),
        ("bin/spira-lc", lc.as_slice()),
        ("bin/tool", TOOL.as_bytes()),
        ("bin/work", WORK.as_bytes()),
        ("model-bin/work", WORK.as_bytes()),
    ] {
        manifest.push_str(&format!("{path} {}\n", fsutil::sha256_bytes(body)));
    }
    file(&top.join("MANIFEST"), &manifest);
    let tarball = dir.join(format!("{TOP}.tar.gz"));
    assert!(Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(dir.join("stage"))
        .arg(TOP)
        .status()
        .unwrap()
        .success());

    // The pre-unpack read is what keeps a present release from being unpacked again.
    assert_eq!(RealUnpack.peek_manifest(&tarball), Some(manifest));

    let config = dir.join(spira_config::FILE_NAME);
    std::fs::copy(source.join("testlib/complete.toml"), &config).unwrap();
    let releases = dir.join("releases");
    let release = |args: &[&std::ffi::OsStr]| -> Output {
        Command::new(testkit::bin_exe("release"))
            .args(args)
            .arg("--releases")
            .arg(&releases)
            .arg("--run")
            .arg(dir.join("run"))
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.join("home"))
            .env("SPIRA_TOML", &config)
            .env("SPIRA_HOME", &source)
            .output()
            .unwrap()
    };
    let said = |o: &Output| {
        format!(
            "{}: {}{}",
            o.status,
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    };

    for _ in 0..2 {
        let out = release(&["import".as_ref(), tarball.as_os_str()]);
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            SHA,
            "{}",
            said(&out)
        );
    }
    let imported = releases.join(SHA);
    assert_eq!(
        std::fs::read_to_string(imported.join("spira/generated")).unwrap(),
        "made\n"
    );
    assert!(release::manifest::Manifest::load(&imported)
        .unwrap()
        .entries
        .contains_key("spira/generated"));
    // The same tarball as `install-tarball` leaves it: named by version, with its own MANIFEST.
    RealUnpack.extract(&tarball, &releases).unwrap();
    let verify = |name: &str| {
        release(&[
            "verify".as_ref(),
            name.as_ref(),
            "--no-pre-activate".as_ref(),
        ])
    };
    let out = verify(SHA);
    assert!(out.status.success(), "{}", said(&out));
    let out = verify(TOP);
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("only its programs"), "{}", said(&out));

    fsutil::make_writable(&releases);
    for name in [SHA, TOP] {
        std::fs::write(releases.join(name).join("bin/work"), "damaged").unwrap();
        let out = verify(name);
        assert!(!out.status.success(), "{}", said(&out));
        for want in ["FAILS verify", "bin/work: sha256", "MANIFEST says"] {
            assert!(said(&out).contains(want), "{name} {want}: {}", said(&out));
        }
    }
    std::fs::remove_file(releases.join(TOP).join("bin/tool")).unwrap();
    let out = verify(TOP);
    assert!(said(&out).contains("bin/tool: listed"), "{}", said(&out));
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository with one commit: the workspace `release import` verifies, a registry, a
/// `spira/conf-gen.sh` and a `[[compat]]` entry for `tool`.
fn source_repo(dir: &std::path::Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    file(
        &dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"spira-config\", \"spira-lc\", \"tool\", \"work\"]\n",
    );
    for name in ["spira-config", "spira-lc", "tool", "work"] {
        file(
            &dir.join(name).join("Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\n"),
        );
        file(&dir.join(name).join("src/main.rs"), "fn main() {}\n");
    }
    file(
        &dir.join("systemd/spira-job.service"),
        "[Service]\nType=oneshot\nExecStart=@SPIRA_PROD@/job.sh\n",
    );
    let source = testkit::manifest_dir().join("../spira");
    std::fs::create_dir_all(dir.join("spira")).unwrap();
    for part in ["conf.d", "conf.toml.d"] {
        run(Command::new("cp")
            .arg("-r")
            .arg(source.join(part))
            .arg(dir.join("spira").join(part)));
    }
    testkit::write_exe(dir.join("spira/job.sh"), "#!/bin/sh\n");
    file(
        &dir.join("spira/conf-gen.sh"),
        "echo generated > \"$(dirname \"$0\")/conf.d.keys.generated.sh\"\n",
    );
    file(
        &dir.join("spira/deps.toml"),
        "[[compat]]\nname = \"tool\"\nalias = \"tool.sh\"\n",
    );
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "source"]);
    git(dir, &["rev-parse", "HEAD"])
}

/// What `spira/build-tarball.sh` makes of `repo`'s HEAD, with `generated` as the config file
/// it would generate.
fn packed_tarball(
    dir: &std::path::Path,
    repo: &std::path::Path,
    generated: &str,
) -> std::path::PathBuf {
    let stage = dir.join("pack");
    std::fs::create_dir_all(&stage).unwrap();
    let archive = dir.join("source.tar");
    git(
        repo,
        &[
            "archive",
            "--format=tar",
            &format!("--prefix={TOP}/"),
            "-o",
            archive.to_str().unwrap(),
            "HEAD",
        ],
    );
    run(Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage));
    let top = stage.join(TOP);
    file(&top.join("spira/conf.d.keys.generated.sh"), generated);
    std::fs::create_dir_all(top.join("bin")).unwrap();
    std::fs::create_dir_all(top.join("model-bin")).unwrap();
    let config_program = std::fs::read(testkit::bin_exe("spira-config")).unwrap();
    testkit::write_exe(top.join("bin/spira-config"), "");
    std::fs::write(top.join("bin/spira-config"), &config_program).unwrap();
    let lc = elf_image(&[MAIN, "sqlite3_step"], false);
    testkit::write_exe(top.join("bin/spira-lc"), "");
    std::fs::write(top.join("bin/spira-lc"), &lc).unwrap();
    testkit::write_exe(top.join("bin/tool"), TOOL);
    testkit::write_exe(top.join("bin/work"), WORK);
    std::os::unix::fs::symlink("tool", top.join("bin/tool.sh")).unwrap();
    std::os::unix::fs::symlink("../bin/tool", top.join("spira/tool.sh")).unwrap();
    std::os::unix::fs::symlink("../bin/work", top.join("model-bin/work")).unwrap();
    let mut manifest =
        format!("commit {SHA}\ntimestamp 20260101T000000Z\nrepo spira\nrelease-repo o/r\n");
    for (path, body) in [
        ("bin/spira-config", config_program.as_slice()),
        ("bin/spira-lc", lc.as_slice()),
        ("bin/tool", TOOL.as_bytes()),
        ("bin/work", WORK.as_bytes()),
        ("bin/tool.sh", TOOL.as_bytes()),
        ("model-bin/work", WORK.as_bytes()),
    ] {
        manifest.push_str(&format!("{path} {}\n", fsutil::sha256_bytes(body)));
    }
    file(&top.join("MANIFEST"), &manifest);
    let tarball = dir.join(format!("{TOP}-{}.tar.gz", generated.len()));
    run(Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(&stage)
        .arg(TOP));
    std::fs::remove_dir_all(&stage).unwrap();
    tarball
}

/// A new repository whose one root commit holds `git archive` of `repo`'s HEAD, `mode_change`
/// optionally flipping one file to executable.
fn snapshot_repo(
    dir: &std::path::Path,
    repo: &std::path::Path,
    mode_change: Option<&str>,
) -> String {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    let archive = dir.join("..").join(format!(
        "{}.tar",
        dir.file_name().unwrap().to_string_lossy()
    ));
    git(
        repo,
        &[
            "archive",
            "--format=tar",
            "-o",
            archive.to_str().unwrap(),
            "HEAD",
        ],
    );
    run(Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(dir));
    git(dir, &["add", "-A"]);
    if let Some(path) = mode_change {
        git(dir, &["update-index", "--chmod=+x", path]);
    }
    git(dir, &["commit", "-q", "-m", "snapshot"]);
    git(dir, &["rev-parse", "HEAD"])
}

#[test_id(t2ssz86)]
#[test]
fn a_release_binds_to_a_snapshot_commit_only_when_its_source_tree_is_exactly_the_commits() {
    let dir = TempDir::new("release-bind");
    let origin = dir.join("origin");
    source_repo(&origin);
    let tarball = packed_tarball(&dir, &origin, "generated\n");
    let edited = packed_tarball(&dir, &origin, "edited\n");
    let root = snapshot_repo(&dir.join("snapshot"), &origin, None);
    let flipped = snapshot_repo(&dir.join("flipped"), &origin, Some("tool/Cargo.toml"));
    assert_ne!(root, flipped);

    let source = testkit::manifest_dir().join("../spira");
    let config = dir.join(spira_config::FILE_NAME);
    std::fs::copy(source.join("testlib/complete.toml"), &config).unwrap();
    let releases = dir.join("releases");
    let release = |args: &[&std::ffi::OsStr]| -> Output {
        Command::new(testkit::bin_exe("release"))
            .args(args)
            .arg("--releases")
            .arg(&releases)
            .arg("--run")
            .arg(dir.join("run"))
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.join("home"))
            .env("SPIRA_TOML", &config)
            .env("SPIRA_HOME", &source)
            .output()
            .unwrap()
    };
    let said = |o: &Output| {
        format!(
            "{}: {}{}",
            o.status,
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    };
    let bind = |repo: &str, commit: &str, tarball: &std::path::Path| {
        release(&[
            "bind".as_ref(),
            "create".as_ref(),
            SHA.as_ref(),
            commit.as_ref(),
            tarball.as_os_str(),
            "--repo".as_ref(),
            dir.join(repo).as_os_str(),
        ])
    };
    let out = release(&["import".as_ref(), tarball.as_os_str()]);
    assert!(out.status.success(), "{}", said(&out));

    for (repo, commit, with, path) in [
        (
            "flipped",
            flipped.as_str(),
            &tarball,
            "tool/Cargo.toml: mode differs",
        ),
        (
            "snapshot",
            root.as_str(),
            &edited,
            "spira/conf.d.keys.generated.sh: not what build-tarball.sh adds",
        ),
    ] {
        let out = bind(repo, commit, with);
        assert!(!out.status.success(), "{}", said(&out));
        assert!(said(&out).contains(path), "{}", said(&out));
        let out = release(&["bind".as_ref(), "list".as_ref()]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{}", said(&out));
    }

    let out = bind("snapshot", &root, &tarball);
    assert!(out.status.success(), "{}", said(&out));
    let out = release(&["bind".as_ref(), "read".as_ref(), SHA.as_ref()]);
    let tree = git(
        &dir.join("snapshot"),
        &["rev-parse", &format!("{root}^{{tree}}")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("{SHA} {root} {tree}"),
        "{}",
        said(&out)
    );
    fsutil::make_writable(&releases);
}

#[test_id(tj3nq8w)]
#[test]
fn a_release_whose_source_tracks_a_symlink_binds_to_a_snapshot_with_the_same_link_only() {
    let dir = TempDir::new("release-bind-link");
    let origin = dir.join("origin");
    source_repo(&origin);
    std::os::unix::fs::symlink("Cargo.toml", origin.join("tool/linked.toml")).unwrap();
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "-q", "-m", "link"]);
    let tarball = packed_tarball(&dir, &origin, "generated\n");

    let exact = snapshot_repo(&dir.join("exact"), &origin, None);
    snapshot_repo(&dir.join("retargeted"), &origin, None);
    let link = dir.join("retargeted/tool/linked.toml");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("elsewhere", &link).unwrap();
    git(
        &dir.join("retargeted"),
        &["commit", "-q", "-am", "retarget"],
    );
    let retargeted = git(&dir.join("retargeted"), &["rev-parse", "HEAD"]);
    snapshot_repo(&dir.join("plain"), &origin, None);
    let file_in_place = dir.join("plain/tool/linked.toml");
    std::fs::remove_file(&file_in_place).unwrap();
    std::fs::write(&file_in_place, "Cargo.toml").unwrap();
    git(&dir.join("plain"), &["commit", "-q", "-am", "plain"]);
    let plain = git(&dir.join("plain"), &["rev-parse", "HEAD"]);

    let source = testkit::manifest_dir().join("../spira");
    let config = dir.join(spira_config::FILE_NAME);
    std::fs::copy(source.join("testlib/complete.toml"), &config).unwrap();
    let releases = dir.join("releases");
    let release = |args: &[&std::ffi::OsStr]| -> Output {
        Command::new(testkit::bin_exe("release"))
            .args(args)
            .arg("--releases")
            .arg(&releases)
            .arg("--run")
            .arg(dir.join("run"))
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.join("home"))
            .env("SPIRA_TOML", &config)
            .env("SPIRA_HOME", &source)
            .output()
            .unwrap()
    };
    let said = |o: &Output| {
        format!(
            "{}: {}{}",
            o.status,
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    };
    let bind = |repo: &str, commit: &str| {
        release(&[
            "bind".as_ref(),
            "create".as_ref(),
            SHA.as_ref(),
            commit.as_ref(),
            tarball.as_os_str(),
            "--repo".as_ref(),
            dir.join(repo).as_os_str(),
        ])
    };
    let out = release(&["import".as_ref(), tarball.as_os_str()]);
    assert!(out.status.success(), "{}", said(&out));

    for (repo, commit, path) in [
        (
            "retargeted",
            &retargeted,
            "tool/linked.toml: symlink target differs",
        ),
        ("plain", &plain, "tool/linked.toml: kind differs"),
    ] {
        let out = bind(repo, commit);
        assert!(!out.status.success(), "{}", said(&out));
        assert!(said(&out).contains(path), "{}", said(&out));
        let out = release(&["bind".as_ref(), "list".as_ref()]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{}", said(&out));
    }

    let out = bind("exact", &exact);
    assert!(out.status.success(), "{}", said(&out));
    let out = release(&["bind".as_ref(), "read".as_ref(), SHA.as_ref()]);
    let tree = git(
        &dir.join("exact"),
        &["rev-parse", &format!("{exact}^{{tree}}")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("{SHA} {exact} {tree}"),
        "{}",
        said(&out)
    );
    fsutil::make_writable(&releases);
}
