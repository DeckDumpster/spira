//! The built `release import` on a real `.tar.gz`, then the built `release verify`: the only
//! run that shows real `tar` yields a release the native verify accepts.

use std::process::{Command, Output};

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
            .env_clear()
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
    let out = release(&[
        "verify".as_ref(),
        SHA.as_ref(),
        "--no-pre-activate".as_ref(),
    ]);
    assert!(out.status.success(), "{}", said(&out));
    fsutil::make_writable(&releases);
}
