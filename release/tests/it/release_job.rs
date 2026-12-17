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

/// A repository for `release-notes.sh`: a base commit, then what the caller adds.
struct Notes {
    dir: TempDir,
    base: String,
}

impl Notes {
    fn new() -> Notes {
        let dir = TempDir::new("release-notes");
        testkit::git(dir.path(), &["init", "-q"]);
        testkit::git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = testkit::git(dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        Notes { dir, base }
    }

    fn land(&self, bead: &str, title: &str) {
        let subject = format!("spira: land {bead} — {title}");
        testkit::git(
            self.dir.path(),
            &["commit", "-q", "--allow-empty", "-m", &subject],
        );
    }

    fn upgrading(&self, page: &str) {
        let docs = self.dir.mkdir("docs");
        std::fs::write(docs.join("upgrading.md"), page).unwrap();
        testkit::git(self.dir.path(), &["add", "docs"]);
        testkit::git(self.dir.path(), &["commit", "-q", "-m", "page"]);
    }

    fn render(&self, extra: &[&str]) -> String {
        let o = Command::new("bash")
            .arg(repo_root().join("spira/release-notes.sh"))
            .args(["--prev", &self.base, "--this", "HEAD", "--repo"])
            .arg(self.dir.path())
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", stderr(&o));
        String::from_utf8(o.stdout).unwrap()
    }

    /// The bytes the publish job puts after the notes.
    fn trailer_len() -> usize {
        let o = Command::new("bash")
            .arg(repo_root().join("spira/release-trailer.sh"))
            .arg("f".repeat(40))
            .arg("ghcr.io/deckdumpster/spira-testenv:3610a77dbd2e")
            .arg(DIGEST)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", stderr(&o));
        o.stdout.len()
    }

    /// Oldest first, and the oldest are cut first: short lines straddle the cut, so the notes
    /// fill the room to within a few bytes of it.
    fn land_past_the_limit(&self) {
        for i in 0..495 {
            let width = if i < 200 { 1 } else { 400 };
            self.land(&format!("sp-b{i:04}"), &"x".repeat(width));
        }
    }
}

#[test_id(tepexk2)]
#[test]
fn cut_notes_and_the_trailer_with_both_fixture_lines_fit_the_release_body_limit() {
    let notes = Notes::new();
    notes.land_past_the_limit();
    let text = notes.render(&[]);
    assert!(
        text.contains("more items left out"),
        "the notes were not cut"
    );
    let total = text.len() + Notes::trailer_len();
    assert!(total <= 125_000, "{total} bytes");
}

const PAGE: &str = "# Upgrading\n\n## 0.1.2\n\n- Set the new key.\n- Restart the unit.\n\n## What is coming\n\nLater things.\n";
const SECTION: &str = "## 0.1.2\n\n- Set the new key.\n- Restart the unit.\n\n";

#[test_id(tdzixjr)]
#[test]
fn a_tagged_releases_notes_open_with_its_upgrading_section_or_say_it_asks_nothing() {
    let notes = Notes::new();
    notes.upgrading(PAGE);
    let opening = |tag: &str| {
        let text = notes.render(&["--tag", tag]);
        let (head, _) = text.split_once("## What changed").expect("what changed");
        head.to_string()
    };
    let asks = opening("spira-0.1.2");
    assert!(asks.ends_with(&format!(".\n\n{SECTION}")), "{asks}");
    assert!(!asks.contains("Later things"), "{asks}");
    let none = opening("spira-0.1.3");
    assert!(
        none.ends_with(".\n\nThis release asks nothing of an installation.\n\n"),
        "{none}"
    );
    let untagged = notes.render(&[]);
    assert!(!untagged.contains("asks nothing"), "{untagged}");
    assert!(!untagged.contains("Set the new key"), "{untagged}");
}

#[test_id(tg6dtrm)]
#[test]
fn notes_cut_to_the_body_limit_keep_the_upgrading_section_whole() {
    let notes = Notes::new();
    notes.upgrading(PAGE);
    notes.land_past_the_limit();
    let text = notes.render(&["--tag", "spira-0.1.2"]);
    assert!(
        text.contains("more items left out"),
        "the notes were not cut"
    );
    assert!(text.contains(SECTION), "the opening section was cut");
    let total = text.len() + Notes::trailer_len();
    assert!(total <= 125_000, "{total} bytes");
}

/// A forge the release scripts talk to through `gh`, kept as files: the tags of published
/// releases, of drafts, and of tags pushed, plus a log of what was deleted.
struct Forge {
    dir: TempDir,
}

impl Forge {
    fn new(published: &[&str], drafts: &[&str], tags: &[&str]) -> Forge {
        let dir = TempDir::new("release-forge");
        let p = dir.path();
        std::fs::create_dir_all(p.join("bin")).unwrap();
        let lines = |v: &[&str]| v.iter().map(|t| format!("{t}\n")).collect::<String>();
        std::fs::write(p.join("published"), lines(published)).unwrap();
        std::fs::write(p.join("drafts"), lines(drafts)).unwrap();
        std::fs::write(p.join("tags"), lines(tags)).unwrap();
        std::fs::write(p.join("log"), "").unwrap();
        let gh = format!(
            r#"#!/bin/bash
d="{d}"
[ -e "$d/mute" ] && {{ echo 'gh: HTTP 502 Bad Gateway' >&2; exit 1; }}
case "$1 $2" in
  "release list") cat "$d/published" ;;
  "release view")
    if grep -qx "$3" "$d/published"; then echo false
    elif grep -qx "$3" "$d/drafts"; then echo true
    else echo 'release not found' >&2; exit 1; fi ;;
  "release delete") grep -vx "$3" "$d/drafts" > "$d/drafts.new"; mv "$d/drafts.new" "$d/drafts"; echo "release $3" >> "$d/log" ;;
  "api --method")
    t="${{4##*/}}"
    if grep -qx "$t" "$d/tags"; then grep -vx "$t" "$d/tags" > "$d/tags.new"; mv "$d/tags.new" "$d/tags"; echo "tag $t" >> "$d/log"
    else echo 'gh: Reference does not exist (HTTP 422)' >&2; exit 1; fi ;;
  *) echo "fake gh: unexpected $*" >&2; exit 1 ;;
esac
"#,
            d = p.display()
        );
        testkit::write_exe(p.join("bin/gh"), &gh);
        Forge { dir }
    }

    fn mute(&self) {
        std::fs::write(self.dir.path().join("mute"), "").unwrap();
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }

    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap()
        )
    }

    fn retract(&self, tag: &str) -> Output {
        Command::new("bash")
            .arg(repo_root().join("spira/release-retract.sh"))
            .args([tag, "--repo", "o/r"])
            .env_clear()
            .env("PATH", self.path())
            .output()
            .unwrap()
    }
}

/// `release.sh cut` of a scratch repository's HEAD, against the forge.
fn cut(forge: &Forge, repo: &Path, extra: &[&str]) -> Output {
    let config_dir = forge.dir.path().join("config-bin");
    std::fs::create_dir_all(&config_dir).unwrap();
    let target = config_dir.join("spira-config");
    if !target.exists() {
        std::fs::copy(testkit::bin_exe("spira-config"), &target).unwrap();
    }
    let root = repo_root();
    Command::new("bash")
        .arg(root.join("spira/release.sh"))
        .args(["cut"])
        .arg(repo)
        .args(["--at", "HEAD"])
        .args(extra)
        .env_clear()
        .env("PATH", format!("{}:{}", config_dir.display(), forge.path()))
        .env("HOME", forge.dir.path())
        .env("SPIRA_TOML", root.join("spira/testlib/complete.toml"))
        .env("SPIRA_HOME", root.join("spira"))
        .env("SPIRA_RUN", forge.dir.path().join("run"))
        .env("SPIRA_GH", forge.dir.path().join("bin/gh"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap()
}

/// A repository checked out under the home repository's own name, so a cut of it is versioned.
/// `released` are tagged on its first commit; one more commit follows, to be cut.
fn scratch_repo(tag: &str, released: &[&str]) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    let repo = dir.mkdir("spira");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "sp-aaaaaa first"],
    );
    for t in released {
        testkit::git(&repo, &["tag", t]);
    }
    testkit::git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "sp-bbbbbb second"],
    );
    (dir, repo)
}

fn tags_1_to(n: u32) -> Vec<String> {
    (1..=n).map(|i| format!("spira-0.1.{i}")).collect()
}

#[test_id(tdnx7q1)]
#[test]
fn the_next_number_is_one_past_the_highest_published_release_whatever_failed_cuts_left() {
    let published = tags_1_to(30);
    let refs: Vec<&str> = published.iter().map(String::as_str).collect();
    // spira-0.1.31 and spira-0.1.32 are known only from failed cuts.
    let forge = Forge::new(&refs, &["spira-0.1.32"], &[]);
    let (_keep, repo) = scratch_repo("release-next", &refs);
    testkit::git(&repo, &["tag", "spira-0.1.31"]);
    let o = cut(&forge, &repo, &["--plan"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("tag=spira-0.1.31\n"), "{out}\n{}", stderr(&o));
    assert!(out.contains("prev=spira-0.1.30\n"), "{out}");
}

#[test_id(tlft4w2)]
#[test]
fn a_tag_with_no_published_release_does_not_block_a_cut_of_the_same_commit() {
    let forge = Forge::new(&["spira-0.1.30"], &[], &["spira-0.1.31"]);
    let (_keep, repo) = scratch_repo("release-leftover", &["spira-0.1.30"]);
    testkit::git(&repo, &["tag", "-a", "-m", "leftover", "spira-0.1.31"]);
    let o = cut(&forge, &repo, &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "spira-0.1.31");
    let msg = testkit::git(
        &repo,
        &["tag", "-l", "--format=%(contents)", "spira-0.1.31"],
    );
    assert!(msg.contains("prev: spira-0.1.30"), "{msg}");
    assert!(msg.contains("bead: sp-bbbbbb"), "{msg}");
}

#[test_id(tcut2pn)]
#[test]
fn a_cut_whose_number_moved_since_the_tarball_was_named_is_refused() {
    let forge = Forge::new(&["spira-0.1.30", "spira-0.1.31"], &[], &[]);
    let (_keep, repo) = scratch_repo("release-moved", &["spira-0.1.30", "spira-0.1.31"]);
    let o = cut(&forge, &repo, &["--tag", "spira-0.1.31"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("spira-0.1.32"), "{}", stderr(&o));
    assert!(testkit::git(&repo, &["tag", "-l", "spira-0.1.32"]).is_empty());
}

#[test_id(tnrd5x3)]
#[test]
fn a_cut_that_cannot_read_the_forge_refuses_to_guess_a_number() {
    let forge = Forge::new(&["spira-0.1.30"], &[], &[]);
    forge.mute();
    let (_keep, repo) = scratch_repo("release-mute", &["spira-0.1.30"]);
    let o = cut(&forge, &repo, &["--plan"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("refusing to guess"), "{}", stderr(&o));
}

#[test_id(trt1a9k)]
#[test]
fn retracting_a_tag_with_no_release_removes_the_tag() {
    let forge = Forge::new(&["spira-0.1.30"], &[], &["spira-0.1.31"]);
    let o = forge.retract("spira-0.1.31");
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(forge.file("tags"), "");
}

#[test_id(trt2b8m)]
#[test]
fn retracting_a_draft_with_no_tag_removes_the_draft() {
    let forge = Forge::new(&["spira-0.1.30"], &["spira-0.1.31"], &[]);
    let o = forge.retract("spira-0.1.31");
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(forge.file("drafts"), "");
}

#[test_id(trt3c7n)]
#[test]
fn retracting_a_draft_and_its_tag_removes_both() {
    let forge = Forge::new(&[], &["spira-0.1.31"], &["spira-0.1.31"]);
    let o = forge.retract("spira-0.1.31");
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        (forge.file("drafts"), forge.file("tags")),
        (String::new(), String::new())
    );
}

#[test_id(trt4d6p)]
#[test]
fn retracting_a_published_release_leaves_it_and_its_tag() {
    let forge = Forge::new(&["spira-0.1.31"], &[], &["spira-0.1.31"]);
    let o = forge.retract("spira-0.1.31");
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(forge.file("published"), "spira-0.1.31\n");
    assert_eq!(forge.file("tags"), "spira-0.1.31\n");
    assert_eq!(forge.file("log"), "");
}

#[test_id(trt5e5q)]
#[test]
fn a_forge_that_does_not_answer_makes_the_retraction_delete_nothing_and_fail_naming_the_tag() {
    let forge = Forge::new(&[], &["spira-0.1.31"], &["spira-0.1.31"]);
    forge.mute();
    let o = forge.retract("spira-0.1.31");
    assert!(!o.status.success());
    assert!(stderr(&o).contains("spira-0.1.31"), "{}", stderr(&o));
    assert_eq!(forge.file("log"), "");
    assert_eq!(forge.file("tags"), "spira-0.1.31\n");
}

#[test_id(trh9f4a)]
#[test]
fn a_rehearsal_names_a_candidate_for_a_commit_off_the_base_branch_and_a_real_cut_refuses_it() {
    let forge = Forge::new(&["spira-0.1.30"], &[], &[]);
    let (_keep, repo) = scratch_repo("release-rehearsal", &["spira-0.1.30"]);
    testkit::git(&repo, &["checkout", "-q", "-b", "side"]);
    testkit::git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "sp-cccccc side"],
    );
    testkit::git(&repo, &["checkout", "-q", "main"]);
    let o = cut(&forge, &repo, &["--at", "side", "--plan", "--rehearsal"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("tag=spira-0.1.31\n"));
    assert!(!cut(&forge, &repo, &["--at", "side", "--plan"])
        .status
        .success());
    assert!(!cut(&forge, &repo, &["--at", "side"]).status.success());
    assert!(testkit::git(&repo, &["tag", "-l", "spira-0.1.31"]).is_empty());
}
