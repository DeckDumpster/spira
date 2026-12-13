//! `gate test-review <item>...` through `test_review::run`, over a fixture repository with a fake
//! session: the reviewed diff, the pack's parts, the duration knobs, the verdict, and that nothing
//! but the pack is written.

use gate::test_review::git::Git;
use gate::test_review::{command, run, Deps, ItemInfo, CUTOFF_KEY, MODEL_KEY};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use testkit::TempDir;

const OLD: &str = "told0001";
const NEW: &str = "tnew0001";

fn attr(id: &str) -> String {
    format!("#[{}({id})]\n#[{}]", "test_id", "test")
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn base_files(root: &Path) {
    write(
        root,
        "ports/Cargo.toml",
        "[package]\nname = \"ports\"\nversion = \"0.1.0\"\n",
    );
    write(
        root,
        "ports/src/lib.rs",
        "pub trait Spawner {\n    fn spawn(&self, program: &str) -> i32;\n}\n",
    );
    write(
        root,
        "kit/Cargo.toml",
        "[package]\nname = \"kit\"\nversion = \"0.1.0\"\n",
    );
    write(
        root,
        "kit/src/lib.rs",
        "pub fn polled() -> bool {\n    true\n}\n",
    );
    write(
        root,
        "krate/Cargo.toml",
        "[package]\nname = \"krate\"\nversion = \"0.1.0\"\n\n[dependencies]\nports = { path = \"../ports\" }\n\n[dev-dependencies]\nkit = { path = \"../kit\" }\n",
    );
    write(
        root,
        "krate/src/lib.rs",
        "pub mod ports;\npub mod prod;\n\npub struct FakeClock {\n    pub now: u64,\n}\n",
    );
    write(
        root,
        "krate/src/ports.rs",
        "pub trait Clock {\n    fn now(&self) -> u64;\n}\n",
    );
    write(
        root,
        "krate/src/prod.rs",
        "pub fn plain() {\n    let n: u64 = std::env::var(\"PLAIN_KNOB\").unwrap().parse().unwrap();\n    std::thread::sleep(std::time::Duration::from_millis(n));\n}\n\npub fn show() {\n    let s = std::env::var(\"PRINT_SECS\").unwrap();\n    println!(\"{s}\");\n}\n\npub fn write() {}\n\npub fn hand() {\n    let v = std::env::var(\"HANDOFF\").unwrap();\n    run(v);\n}\n",
    );
    write(
        root,
        "conc.sh",
        "#!/bin/bash\nLAUNCH_SETTLE=\"${CONCIERGE_LAUNCH_SETTLE:-3}\"\ngo() {\n    sleep \"$LAUNCH_SETTLE\"\n}\n",
    );
    write(
        root,
        "krate/tests/it.rs",
        &format!(
            "{}\nfn old_test() {{\n    assert_eq!(1, 1);\n}}\n",
            attr(OLD)
        ),
    );
}

fn new_test_file() -> String {
    format!(
        "{}\nfn old_test() {{\n    assert_eq!(1, 1);\n}}\n\nfn build_rig() -> u64 {{\n    FakeClock {{ now: 7 }}.now\n}}\n\n{}\nfn new_test() {{\n    let rig = build_rig();\n    let mut c = std::process::Command::new(\"x\");\n    c.env(\"CONCIERGE_LAUNCH_SETTLE\", \"0.15\");\n    c.env(\"PLAIN_KNOB\", \"5\");\n    c.env(\"PRINT_SECS\", \"1\");\n    c.env(\"HANDOFF\", \"2\");\n    assert!(kit::polled());\n    std::fs::write(\"a\", \"b\").unwrap();\n    assert_eq!(rig, 7);\n}}\n",
        attr(OLD),
        attr(NEW)
    )
}

struct Repo {
    dir: TempDir,
}

impl Repo {
    fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }
    fn git(&self, args: &[&str]) -> String {
        testkit::git(&self.root(), args)
    }
    fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }
}

/// `main` holds the base and one unrelated landing; `spira/sp-landed` adds a test and is
/// merged with the landing subject; `spira/sp-sub` changes the old test and is left unlanded.
fn fixture() -> Repo {
    let repo = Repo {
        dir: TempDir::new("test-review"),
    };
    std::fs::create_dir_all(repo.root()).unwrap();
    repo.git(&["init", "-q", "-b", "main"]);
    base_files(&repo.root());
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "spira/sp-landed"]);
    write(&repo.root(), "krate/tests/it.rs", &new_test_file());
    repo.commit("sp-landed: adds a test");
    repo.git(&["checkout", "-q", "main"]);
    write(&repo.root(), "unrelated.txt", "previous landing\n");
    repo.commit("spira: land sp-prev — an earlier item");
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "spira: land sp-landed — adds a test",
        "spira/sp-landed",
    ]);
    repo.git(&["checkout", "-q", "-b", "spira/sp-sub", "HEAD~1"]);
    write(
        &repo.root(),
        "krate/tests/it.rs",
        &format!(
            "{}\nfn old_test() {{\n    assert_eq!(2, 2);\n}}\n",
            attr(OLD)
        ),
    );
    repo.commit("sp-sub: changes the old test");
    repo.git(&["checkout", "-q", "main"]);
    write(&repo.root(), "later.txt", "main moved on\n");
    repo.commit("spira: land sp-later — something else");
    repo
}

#[derive(Default)]
struct Fake {
    run: Option<PathBuf>,
    states: BTreeMap<String, String>,
    times: Option<Result<BTreeMap<String, u64>, String>>,
    answer: String,
    session_fails: Option<String>,
    missing: Vec<&'static str>,
    seen: RefCell<Vec<(String, Duration, String)>>,
}

impl Deps for Fake {
    fn cfg(&self, key: &str) -> Result<String, String> {
        if self.missing.contains(&key) {
            return Err("not in the registry".into());
        }
        Ok(match key {
            MODEL_KEY => "fixture-model".into(),
            CUTOFF_KEY => "33".into(),
            _ => return Err(format!("unexpected key {key}")),
        })
    }
    fn item(&self, id: &str) -> Result<ItemInfo, String> {
        Ok(ItemInfo {
            state: self.states.get(id).cloned().ok_or("no such item")?,
            description: "## Outcome\nx\n\n## Acceptance\nThe new test fails without the change.\n\nDepends: none\n".into(),
        })
    }
    fn landing_times(&self) -> Result<BTreeMap<String, u64>, String> {
        self.times.clone().unwrap_or_else(|| Ok(BTreeMap::new()))
    }
    fn run_dir(&self) -> Result<PathBuf, String> {
        Ok(self.run.clone().unwrap())
    }
    fn session(
        &self,
        model: &str,
        _prompt: &str,
        input: &str,
        cutoff: Duration,
        _tree: &gate::test_review::Tree,
    ) -> Result<String, String> {
        self.seen
            .borrow_mut()
            .push((model.to_string(), cutoff, input.to_string()));
        match &self.session_fails {
            Some(why) => Err(why.clone()),
            None => Ok(self.answer.clone()),
        }
    }
}

struct Outcome {
    code: i32,
    out: String,
    err: String,
    fake: Fake,
}

fn review(repo: &Repo, mut fake: Fake, ids: &[&str]) -> Outcome {
    let run_dir = repo.dir.path().join("run");
    fake.run = Some(run_dir);
    let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        &fake,
        &Git::new(&repo.root()),
        "main",
        &ids,
        &mut out,
        &mut err,
    );
    Outcome {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        fake,
    }
}

fn with_states(answer: &str) -> Fake {
    Fake {
        states: BTreeMap::from([
            ("sp-landed".to_string(), "LANDED".to_string()),
            ("sp-sub".to_string(), "SUBMITTED".to_string()),
        ]),
        answer: answer.to_string(),
        ..Fake::default()
    }
}

fn pack_of(o: &Outcome, n: usize) -> String {
    o.fake.seen.borrow()[n].2.clone()
}

const CLEAN: &str = "VERDICT: clean";

#[test_id(twoh6pq)]
#[test]
fn a_landed_item_is_reviewed_as_its_merge_against_its_first_parent_and_its_added_test_is_new() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.times = Some(Ok(BTreeMap::from([(NEW.to_string(), 4000)])));
    let o = review(&repo, fake, &["sp-landed"]);
    assert_eq!(o.code, 0, "{}", o.err);
    let pack = pack_of(&o, 0);
    let merge = repo.git(&["rev-parse", "spira/sp-landed"]);
    let landed = repo.git(&[
        "log",
        "--merges",
        "-1",
        "--format=%H",
        "main",
        "--grep=land sp-landed",
    ]);
    let parent = repo.git(&["rev-parse", &format!("{landed}^1")]);
    assert!(
        pack.contains(&format!("Reviewed diff: {landed} against {parent}")),
        "{pack}"
    );
    assert_ne!(merge, parent);
    assert!(
        pack.contains(&format!("### {NEW} — new — krate/tests/it.rs")),
        "{pack}"
    );
    assert!(pack.contains("landing-ref time: new"), "{pack}");
    assert!(!pack.contains("4.000s"), "{pack}");
    assert!(!pack.contains(&format!("### {OLD}")), "{pack}");
}

#[test_id(tw6cawj)]
#[test]
fn a_submitted_item_is_reviewed_as_its_tip_against_its_merge_base_with_the_landing_ref() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.times = Some(Ok(BTreeMap::from([(OLD.to_string(), 2500)])));
    let o = review(&repo, fake, &["sp-sub"]);
    assert_eq!(o.code, 0, "{}", o.err);
    let pack = pack_of(&o, 0);
    let tip = repo.git(&["rev-parse", "spira/sp-sub"]);
    let base = repo.git(&["merge-base", "main", "spira/sp-sub"]);
    assert!(
        pack.contains(&format!("Reviewed diff: {tip} against {base}")),
        "{pack}"
    );
    assert!(pack.contains(&format!("### {OLD} — changed")), "{pack}");
    assert!(
        pack.contains("landing-ref time: 2.500s on the landing ref"),
        "{pack}"
    );
    assert!(!pack.contains("later.txt"), "{pack}");
}

#[test_id(t9mpegw)]
#[test]
fn the_pack_holds_the_test_whole_its_helper_the_ports_and_fakes_and_the_acceptance() {
    let repo = fixture();
    let o = review(&repo, with_states(CLEAN), &["sp-landed"]);
    let pack = pack_of(&o, 0);
    for want in [
        "fn new_test() {",
        "assert_eq!(rig, 7);",
        "fn build_rig() -> u64 {",
        "FakeClock { now: 7 }.now",
        "pub trait Clock {",
        "pub trait Spawner {",
        "pub struct FakeClock {",
        "pub fn polled() -> bool {",
        "The new test fails without the change.",
    ] {
        assert!(pack.contains(want), "{want}\n{pack}");
    }
    assert!(!pack.contains("pub fn write() {}"), "{pack}");
    assert!(o.out.contains("pack: "), "{}", o.out);
    let path = o
        .out
        .lines()
        .find_map(|l| l.strip_prefix("pack: "))
        .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), pack);
}

#[test_id(tx9rqbb)]
#[test]
fn an_unreadable_landing_ref_is_an_error_line_in_the_pack_and_the_session_still_runs() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.times = Some(Err("the log store is down".into()));
    let o = review(&repo, fake, &["sp-sub"]);
    assert_eq!(o.fake.seen.borrow().len(), 1);
    assert!(pack_of(&o, 0).contains("UNREADABLE: the log store is down"));
    assert!(o.out.contains("verdict: clean"), "{}", o.out);
}

#[test_id(t6213q1)]
#[test]
fn a_duration_knob_is_recognised_by_its_use_in_shell_and_in_rust_whatever_its_name() {
    let repo = fixture();
    let o = review(&repo, with_states(CLEAN), &["sp-landed"]);
    let pack = pack_of(&o, 0);
    let knobs = pack.split("## Duration knobs").nth(1).unwrap();
    assert!(
        knobs.contains("conc.sh:2: LAUNCH_SETTLE=\"${CONCIERGE_LAUNCH_SETTLE:-3}\""),
        "{knobs}"
    );
    assert!(
        knobs.contains("conc.sh:4: sleep \"$LAUNCH_SETTLE\""),
        "{knobs}"
    );
    assert!(
        knobs.contains("krate/src/prod.rs:2: let n: u64 = std::env::var(\"PLAIN_KNOB\")"),
        "{knobs}"
    );
    assert!(
        knobs.contains(
            "krate/src/prod.rs:3: std::thread::sleep(std::time::Duration::from_millis(n));"
        ),
        "{knobs}"
    );
}

#[test_id(tw99y0n)]
#[test]
fn a_value_only_printed_brings_nothing_and_one_passed_on_is_marked_not_followed() {
    let repo = fixture();
    let o = review(&repo, with_states(CLEAN), &["sp-landed"]);
    let pack = pack_of(&o, 0);
    let knobs = pack.split("## Duration knobs").nth(1).unwrap();
    assert!(!knobs.contains("PRINT_SECS"), "{knobs}");
    assert!(
        knobs.contains("krate/src/prod.rs:14: let v = std::env::var(\"HANDOFF\").unwrap();   [use not followed]"),
        "{knobs}"
    );
    assert!(!knobs.contains("run(v)"), "{knobs}");
}

#[test_id(t90l3p2)]
#[test]
fn an_answer_naming_file_line_and_question_prints_as_a_send_back() {
    let repo = fixture();
    let answer = "VERDICT: send-back\n- krate/tests/it.rs:12 — question 3 — the knob is shrunk so the product sleeps on the real clock\nNOTE: the name is long";
    let o = review(&repo, with_states(answer), &["sp-landed"]);
    assert!(
        o.out.contains("verdict: send-back\n  - krate/tests/it.rs:12 — question 3 — the knob is shrunk so the product sleeps on the real clock"),
        "{}",
        o.out
    );
    assert!(o.out.contains("note: the name is long"), "{}", o.out);
}

#[test_id(tj5knb4)]
#[test]
fn an_answer_outside_the_form_and_a_session_past_its_cutoff_are_no_verdict() {
    let repo = fixture();
    let o = review(&repo, with_states("Looks fine to me."), &["sp-landed"]);
    assert!(
        o.out
            .contains("verdict: none — the answer is outside the form"),
        "{}",
        o.out
    );
    let mut fake = with_states(CLEAN);
    fake.session_fails = Some("the session ran past its 33s cutoff".into());
    let o = review(&repo, fake, &["sp-landed"]);
    assert!(
        o.out
            .contains("verdict: none — the session ran past its 33s cutoff"),
        "{}",
        o.out
    );
    assert_eq!(o.code, 0);
    let seen = o.fake.seen.borrow();
    assert_eq!(
        (seen[0].0.as_str(), seen[0].1),
        ("fixture-model", Duration::from_secs(33))
    );
}

#[test_id(tu1i78d)]
#[test]
fn two_ids_give_two_packs_and_two_verdicts_and_the_repository_and_run_dir_hold_nothing_else() {
    let repo = fixture();
    let heads = repo.git(&["for-each-ref"]);
    let o = review(&repo, with_states(CLEAN), &["sp-landed", "sp-sub"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(o.out.matches("pack: ").count(), 2, "{}", o.out);
    assert_eq!(o.out.matches("verdict: clean").count(), 2, "{}", o.out);
    assert_eq!(o.fake.seen.borrow().len(), 2);
    let packs: Vec<_> = std::fs::read_dir(repo.dir.path().join("run/test-review"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(packs.len(), 2, "{packs:?}");
    assert_eq!(repo.git(&["for-each-ref"]), heads);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test_id(tcyw5lx)]
#[test]
fn a_missing_model_or_cutoff_key_is_refused_by_name_and_no_session_starts() {
    let repo = fixture();
    for key in [MODEL_KEY, CUTOFF_KEY] {
        let mut fake = with_states(CLEAN);
        fake.missing = vec![key];
        let o = review(&repo, fake, &["sp-landed"]);
        assert_eq!(o.code, 1);
        assert!(o.err.contains(key), "{}", o.err);
        assert!(o.fake.seen.borrow().is_empty());
    }
}

#[test_id(top4wzy)]
#[test]
fn an_item_with_no_landing_or_branch_is_named_and_the_others_are_still_reviewed() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.states.insert("sp-ghost".into(), "LANDED".into());
    let o = review(&repo, fake, &["sp-ghost", "sp-sub"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("sp-ghost"), "{}", o.err);
    assert!(o.out.contains("sp-sub"), "{}", o.out);
}

fn invoke(repo: &Repo, mut fake: Fake, args: &[&str]) -> Outcome {
    fake.run = Some(repo.dir.path().join("run"));
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = command(
        &fake,
        &args,
        || Ok((repo.root(), "main".to_string())),
        &mut out,
        &mut err,
    );
    Outcome {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        fake,
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test_id(tf9mvqi)]
#[test]
fn a_child_item_id_is_reviewed_beside_its_parent() {
    let repo = fixture();
    repo.git(&["branch", "spira/sp-sub.1", "spira/sp-sub"]);
    let mut fake = with_states(CLEAN);
    fake.states.insert("sp-sub.1".into(), "SUBMITTED".into());
    let o = invoke(&repo, fake, &["sp-sub", "sp-sub.1"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(o.out.matches("pack: ").count(), 2, "{}", o.out);
    assert_eq!(o.out.matches("verdict: clean").count(), 2, "{}", o.out);
    assert!(o.out.contains("sp-sub.1-"), "{}", o.out);
    assert_eq!(o.fake.seen.borrow().len(), 2);
}

#[test_id(tlwu5kl)]
#[test]
fn an_unsafe_id_is_named_with_its_reason_and_the_others_are_still_reviewed() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.states.insert("../x".into(), "SUBMITTED".into());
    let refused = ["../x", "-y", "", "a..b", "a/b", "a b", "a\u{1}b", "sp-sub"];
    let o = invoke(&repo, fake, &refused);
    assert_eq!(o.code, 1);
    for want in [
        "gate test-review: ../x: starts with `.`",
        "gate test-review: -y: starts with `-`",
        "gate test-review: : is empty",
        "gate test-review: a..b: holds `..`",
        "gate test-review: a/b: holds `/`",
        "gate test-review: a b: holds whitespace",
        "gate test-review: a\\u{1}b: holds a control character",
    ] {
        assert!(o.err.contains(want), "{want}\n{}", o.err);
    }
    assert!(!o.err.contains("usage:"), "{}", o.err);
    assert_eq!(o.fake.seen.borrow().len(), 1);
    assert_eq!(names(repo.dir.path()), ["repo", "run"]);
    assert_eq!(names(&repo.dir.path().join("run")), ["test-review"]);
    assert_eq!(names(&repo.dir.path().join("run/test-review")).len(), 1);
}

#[test_id(t1mwxzj)]
#[test]
fn a_refusal_of_the_whole_call_names_every_id() {
    let repo = fixture();
    let mut fake = with_states(CLEAN);
    fake.missing = vec![MODEL_KEY];
    let o = invoke(&repo, fake, &["sp-sub", "sp-sub.1"]);
    assert_eq!(o.code, 1);
    for id in ["sp-sub", "sp-sub.1"] {
        let want = format!("gate test-review: {id}: refusing: {MODEL_KEY} ");
        assert!(o.err.contains(&want), "{}", o.err);
    }
    assert!(o.fake.seen.borrow().is_empty());

    let ids = ["sp-sub".to_string(), "sp-sub.1".to_string()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let locate = || Err("no checkout".to_string());
    let code = command(&with_states(CLEAN), &ids, locate, &mut out, &mut err);
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "gate test-review: sp-sub: no checkout\ngate test-review: sp-sub.1: no checkout\n"
    );
}

#[test_id(tu8y01h)]
#[test]
fn with_no_harness_home_the_command_still_names_each_id() {
    let dir = TempDir::new("test-review-no-home");
    let start = |ids: &[&str]| {
        let out = std::process::Command::new(testkit::bin_exe("gate"))
            .arg("test-review")
            .args(ids)
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .env("HOME", dir.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, err) = start(&["sp-a", "sp-a.1"]);
    assert_eq!(code, Some(1), "{err}");
    for id in ["sp-a", "sp-a.1"] {
        assert!(err.contains(&format!("gate test-review: {id}: ")), "{err}");
    }
    let (code, err) = start(&[]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("usage:"), "{err}");
}

#[test_id(tj9q6aj)]
#[test]
fn the_detached_entry_takes_a_child_id_and_refuses_an_unsafe_one_as_usage() {
    let repo = fixture();
    let start = |bead: &str| {
        let out = std::process::Command::new(testkit::bin_exe("gate"))
            .args(["test-review-run", "not-the-home-repo", bead, "abc123"])
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .env("HOME", repo.dir.path())
            .env("SPIRA_HOME", repo.root().join("spira"))
            .env("SPIRA_REPO", repo.root())
            .env(
                "SPIRA_TOML",
                testkit::manifest_dir().join("../spira/testlib/complete.toml"),
            )
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, err) = start("sp-x.1");
    assert_ne!(code, Some(2), "{err}");
    assert!(!err.contains("usage:"), "{err}");
    let (code, err) = start("../x");
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("usage:"), "{err}");
}

#[test_id(t61yiti)]
#[test]
fn the_real_session_gives_the_agent_the_pack_on_stdin_and_the_four_tools_and_reads_its_result() {
    let dir = TempDir::new("test-review-agent");
    let agent = dir.path().join("agent");
    testkit::write_exe(
        &agent,
        "#!/bin/sh\nargs=\"$*\"\nin=$(cat)\ncase \"$args\" in *'--tools '*) ;; *) exit 8;; esac\nprintf '{\"result\":\"VERDICT: clean\\\\nNOTE: read %s\"}' \"$in\"\n",
    );
    let tree = gate::test_review::Tree {
        root: dir.path(),
        rev: "abc",
    };
    let argv = gate::test_review::session::argv("m", "the rune", "gate-bin", &tree);
    let got = gate::test_review::session::ask(
        agent.to_str().unwrap(),
        &argv,
        "THE-PACK",
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(got.contains("NOTE: read THE-PACK"), "{got}");
}

#[test_id(t24og9x)]
#[test]
fn the_real_session_past_its_cutoff_is_ended_and_gives_no_answer() {
    let dir = TempDir::new("test-review-cutoff");
    let agent = dir.path().join("agent");
    let fifo = dir.path().join("never");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    testkit::write_exe(
        &agent,
        &format!("#!/bin/sh\nexec 3<>{}\nread line <&3\n", fifo.display()),
    );
    let e = gate::test_review::session::ask(
        agent.to_str().unwrap(),
        &[],
        "pack",
        Duration::from_secs(1),
    )
    .unwrap_err();
    assert!(e.contains("cutoff"), "{e}");
}
