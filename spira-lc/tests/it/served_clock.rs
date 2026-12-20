//! The served filing store under a server held past each of its clock bounds: the verdict is the
//! code's. A hold is the stimulus, never a thing asserted.

use std::process::Output;
use std::time::Duration;

use testkit::clock_relay::Clock;
use testkit::filing_store::FilingStore;

/// Past a guard step's bound under the fixture's deadline, and short of the deadline itself.
const PAST_A_STEP: Duration = Duration::from_millis(900);
/// A create is judged as a filing only when its labels name a persona's partition.
const KEYS: [(&str, &str); 2] = [
    ("SPIRA_RUNES", r#"["builder","skuld","source-check"]"#),
    ("SPIRA_SKULD_LABEL", "skuld"),
];

fn filing(store: &FilingStore, title: &str, body: &str) -> Output {
    store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["content", "create", title, "--silent"])
        .args(["-l", "spira,repo:demo,skuld", "-d", body])
        .output()
        .expect("spira-lc runs")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `filing` while the statute registry, read by the `policy` guard step, is held.
fn filing_held_in_a_guard_step(store: &FilingStore, title: &str, body: &str) -> Output {
    let held = store.hold_file("guards");
    std::thread::scope(|s| {
        let filed = s.spawn(|| filing(store, title, body));
        held.release(|| std::thread::sleep(PAST_A_STEP));
        filed.join().expect("the filing")
    })
}

fn titled(store: &FilingStore, title: &str) -> usize {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    rows.iter().filter(|r| r["title"] == title).count()
}

fn cut(store: &FilingStore, verb: &str, kind: Clock) -> bool {
    store.clock_cuts().contains(&(verb.to_string(), kind))
}

/// Blocks until the server has cut `verb` at its deadline. A request that ends first was not held:
/// it fails here with what it said, not after the relay's cap with only the cuts seen.
fn await_cut_of<T: std::fmt::Debug>(
    store: &FilingStore,
    verb: &str,
    held: &std::thread::ScopedJoinHandle<'_, T>,
) {
    while !cut(store, verb, Clock::DeadlineCut) {
        assert!(
            !held.is_finished(),
            "`{verb}` ended without a deadline cut; the cuts were {:?}",
            store.clock_cuts()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test_id(twkbc5g)]
#[test]
fn a_served_store_held_past_its_clock_bounds_answers_as_the_code_would() {
    let store = FilingStore::serving("served-clock", &KEYS);

    // A guard step overrun, then the statute guard's own refusal through the same hold.
    let out = filing_held_in_a_guard_step(&store, "overran", "x");
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(titled(&store, "overran"), 1);
    assert!(
        cut(&store, "content create", Clock::StepOverran),
        "{:?}",
        store.clock_cuts()
    );
    let before = store.clock_cuts().len();
    let out = filing_held_in_a_guard_step(&store, "guarded", "the forbidden phrase");
    assert!(!out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("law-fixture"), "{}", said(&out));
    assert_eq!(titled(&store, "guarded"), 0);
    assert!(store.clock_cuts().len() > before, "the step was not cut");

    // A write held past its deadline and the client's retry budget.
    let paused = store.pause_content();
    let out = std::thread::scope(|s| {
        // `--json` and a named work type, each of which still owes the row the reply left unwritten.
        let filed = s.spawn(|| {
            store.ok(&[
                "content",
                "create",
                "written late",
                "--json",
                "-t",
                "task",
                "-l",
                "spira,repo:demo,skuld",
                "-d",
                "x",
            ])
        });
        await_cut_of(&store, "content create", &filed);
        drop(paused);
        filed.join().expect("the filing")
    });
    let created: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    let id = created.get(0).unwrap_or(&created)["id"]
        .as_str()
        .expect("an id")
        .to_string();
    assert_eq!(titled(&store, "written late"), 1);
    assert!(store.ok(&["show", &id]).contains(&id));

    // A read held past its deadline.
    let paused = store.pause_content();
    let shown = std::thread::scope(|s| {
        let read = s.spawn(|| store.ok(&["content", "show", &id, "--json"]));
        await_cut_of(&store, "content show", &read);
        drop(paused);
        read.join().expect("the read")
    });
    assert!(shown.contains("written late"), "{shown}");
}

#[test_id(tuo79gq)]
#[test]
fn a_contract_check_still_running_is_waited_out_and_its_refusal_is_what_the_test_sees() {
    let store = FilingStore::serving_enforcing_contract("served-clock-contract", &KEYS);
    testkit::write_exe(
        store.dir().join("release/bin/repo-contract"),
        &format!(
            "#!/bin/sh\ncat '{}' >/dev/null\necho 'not met submit-checks: none declared'\nexit 1\n",
            store.dir().join("checked").display()
        ),
    );
    std::fs::write(store.dir().join("checked"), "go\n").unwrap();
    let repo = store.dir().join("repo");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "base"],
        &["update-ref", "refs/remotes/local/main", "HEAD"],
    ] {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git runs");
        assert!(done.success(), "git {args:?}");
    }
    let held = store.hold_file("checked");
    let out = std::thread::scope(|s| {
        let filed = s.spawn(|| filing(&store, "unchecked", "x"));
        held.release(|| store.await_clock_cut("content create", Clock::ContractRunning));
        filed.join().expect("the filing")
    });
    assert!(!out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("demo does not meet the landing contract"),
        "{}",
        said(&out)
    );

    // The same refusal through a guard step held past its bound.
    let out = filing_held_in_a_guard_step(&store, "unchecked again", "x");
    assert!(!out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("demo does not meet the landing contract"),
        "{}",
        said(&out)
    );
    assert!(
        cut(&store, "content create", Clock::StepOverran),
        "{:?}",
        store.clock_cuts()
    );
}

#[test_id(tsm257s)]
#[test]
fn a_store_nothing_serves_runs_a_command_again_when_its_own_guard_step_overran() {
    let store = FilingStore::unserved("direct-clock", &KEYS);
    let held = store.hold_file("guards");
    let out = std::thread::scope(|s| {
        let filed = s.spawn(|| {
            store.run(|| {
                let mut c = store.command(&testkit::bin_exe("spira-lc"));
                c.args(["content", "create", "direct", "--silent"]).args([
                    "-l",
                    "spira,repo:demo,skuld",
                    "-d",
                    "x",
                ]);
                c
            })
        });
        held.release(|| std::thread::sleep(PAST_A_STEP));
        filed.join().expect("the filing")
    });
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(titled(&store, "direct"), 1);
}

/// What `content <args>`, held past its deadline in the content store, printed.
fn written_late(store: &FilingStore, args: &[&str]) -> String {
    let verb = format!("content {}", args[1]);
    let paused = store.pause_content();
    let before = store.clock_cuts().len();
    std::thread::scope(|s| {
        let wrote = s.spawn(|| store.ok(args));
        store.await_clock_cuts(before, &verb, Clock::DeadlineCut);
        drop(paused);
        wrote.join().expect("the write")
    })
}

fn claim(store: &FilingStore, id: &str) -> serde_json::Value {
    let out = store.ok(&["show", id]);
    let record: serde_json::Value = serde_json::from_str(out.trim()).expect("a record");
    record["bead"]["claim"].clone()
}

#[test_id(tiy33ti)]
#[test]
fn each_write_the_deadline_cut_is_on_the_record_when_it_is_answered() {
    let store = FilingStore::serving("served-clock-owed", &KEYS);
    let create = |title: &str| {
        let id = filing(&store, title, "x");
        assert!(id.status.success(), "{}", said(&id));
        said(&id).lines().last().expect("an id").to_string()
    };
    let (a, b) = (create("waits"), create("blocker"));

    written_late(&store, &["content", "label", "add", &a, "late"]);
    let labels = claim(&store, &a)["labels"].clone();
    assert!(
        labels.as_array().unwrap().iter().any(|l| l == "late"),
        "{labels}"
    );

    written_late(&store, &["content", "dep", "add", &a, &b]);
    assert_eq!(claim(&store, &a)["blocks"], serde_json::json!([b]));

    written_late(&store, &["content", "dep", "remove", &a, &b]);
    assert_eq!(claim(&store, &a)["blocks"], serde_json::json!([]));
}
