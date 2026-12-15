// The release job's own scripts, run under the shell options a runner gives a step, with
// the registry's answers supplied by a fake curl.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use testkit::TempDir;

const DIGEST: &str = "sha256:55b3953358da9887b34588e608f7185b3c0acfe62dcb5f56d6df07874f06192d";

fn repo_root() -> PathBuf {
    Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf()
}

struct Job {
    dir: TempDir,
}

impl Job {
    /// `answers`: what the manifest request returns, as the digest the registry's manifest
    /// list names for linux/amd64; `fail_first` makes the first request die in transport.
    fn new(digest: &str, fail_first: bool, never_answers: bool) -> Job {
        let dir = TempDir::new("release-fixture");
        let p = dir.path();
        std::fs::create_dir_all(p.join("bin")).unwrap();
        std::fs::write(
            p.join("served.json"),
            format!(
                "{{\"manifests\":[{{\"digest\":\"{digest}\",\"platform\":{{\"os\":\"linux\",\"architecture\":\"amd64\"}}}}]}}"
            ),
        )
        .unwrap();
        testkit::write_exe(p.join("bin/testenv"), "#!/bin/sh\necho 3610a77dbd2e\n");
        let curl = format!(
            r#"#!/bin/bash
n="$(cat "{d}/calls" 2>/dev/null || echo 0)"; echo $((n + 1)) > "{d}/calls"
case "$*" in
  *token*) echo '{{"token":"t"}}'; exit 0 ;;
esac
if [ {never} = 1 ] || {{ [ {fail} = 1 ] && [ ! -e "{d}/failed" ]; }}; then
  touch "{d}/failed"; echo 'curl: (28) Operation timed out' >&2; exit 28
fi
out=""; while [ $# -gt 0 ]; do [ "$1" = -o ] && out="$2"; shift; done
cp "{d}/served.json" "$out"; printf 200
"#,
            d = p.display(),
            never = u8::from(never_answers),
            fail = u8::from(fail_first),
        );
        testkit::write_exe(p.join("bin/curl"), &curl);
        Job { dir }
    }

    fn run(&self, wait_s: &str) -> (Output, String) {
        let p = self.dir.path();
        let out = p.join("github_output");
        let path = format!(
            "{}:{}",
            p.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        let o = Command::new("bash")
            .arg("-e")
            .arg(repo_root().join("spira/release-fixture.sh"))
            .arg(p.join("bin/testenv"))
            .current_dir(p)
            .env_clear()
            .env("PATH", path)
            .env("GITHUB_REPOSITORY_OWNER", "Owner")
            .env("RUNNER_TEMP", p)
            .env("GITHUB_OUTPUT", &out)
            .env("RELEASE_FIXTURE_WAIT_S", wait_s)
            .env("RELEASE_FIXTURE_POLL_S", "0")
            .output()
            .unwrap();
        (o, std::fs::read_to_string(out).unwrap_or_default())
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test_id(tn12zh0)]
#[test]
fn a_real_sha256_digest_is_handed_on_as_the_fixtures_digest() {
    let (o, out) = Job::new(DIGEST, false, false).run("60");
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(out.contains(&format!("digest={DIGEST}")), "{out}");
    assert!(
        out.contains("image=ghcr.io/owner/spira-testenv:3610a77dbd2e"),
        "{out}"
    );
}

#[test_id(tmamm39)]
#[test]
fn a_digest_that_is_not_exactly_64_lowercase_hex_is_refused() {
    let hex = &DIGEST["sha256:".len()..];
    let upper = format!("sha256:{}", hex.to_uppercase());
    let bad_last = format!("sha256:{}g", &hex[..63]);
    let cases = [
        format!("sha256:{}", &hex[..61]),
        format!("sha256:{}", &hex[..63]),
        format!("sha256:{hex}0"),
        upper,
        bad_last,
    ];
    for bad in cases {
        let (o, out) = Job::new(&bad, false, false).run("60");
        assert!(!o.status.success(), "{bad} was accepted");
        assert!(
            stderr(&o).contains("names no usable digest"),
            "{bad}: {}",
            stderr(&o)
        );
        assert!(stderr(&o).contains(&bad), "{}", stderr(&o));
        assert!(out.is_empty(), "{bad} reached the output: {out}");
    }
}

#[test_id(tsh2zoq)]
#[test]
fn a_registry_request_that_fails_in_transport_once_is_waited_on() {
    let (o, out) = Job::new(DIGEST, true, false).run("60");
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(out.contains(&format!("digest={DIGEST}")), "{out}");
}

#[test_id(t2tfvgk)]
#[test]
fn a_registry_that_never_answers_fails_the_step_at_the_deadline() {
    let (o, out) = Job::new(DIGEST, false, true).run("0");
    assert!(!o.status.success());
    assert!(stderr(&o).contains("cannot read"), "{}", stderr(&o));
    assert!(stderr(&o).contains("Operation timed out"), "{}", stderr(&o));
    assert!(out.is_empty(), "{out}");
}

#[test_id(tepexk2)]
#[test]
fn cut_notes_and_the_trailer_with_both_fixture_lines_fit_the_release_body_limit() {
    let dir = TempDir::new("release-notes");
    let p = dir.path();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .args(args)
            .current_dir(p)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]).trim().to_string();
    // Oldest first, and the oldest are cut first: short lines straddle the cut, so the notes
    // fill the room to within a few bytes of it.
    for i in 0..495 {
        let title = if i < 200 {
            "x".to_string()
        } else {
            "x".repeat(400)
        };
        git(&[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("spira: land sp-b{i:04} — {title}"),
        ]);
    }
    let notes = Command::new("bash")
        .arg(repo_root().join("spira/release-notes.sh"))
        .args(["--prev", &base, "--this", "HEAD", "--repo"])
        .arg(p)
        .output()
        .unwrap();
    assert!(notes.status.success());
    let trailer = Command::new("bash")
        .arg(repo_root().join("spira/release-trailer.sh"))
        .arg("f".repeat(40))
        .arg("ghcr.io/deckdumpster/spira-testenv:3610a77dbd2e")
        .arg(DIGEST)
        .output()
        .unwrap();
    assert!(trailer.status.success());
    let text = String::from_utf8_lossy(&notes.stdout);
    assert!(
        text.contains("more items left out"),
        "the notes were not cut"
    );
    let total = notes.stdout.len() + trailer.stdout.len();
    assert!(total <= 125_000, "{total} bytes");
}
