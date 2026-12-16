//! Filings that arrive while `demo`'s landing contract is unsettled, against a served store: the
//! check is a release `repo-contract` held until every filing has asked.

use std::process::{Command, Output};

use testkit::clock_relay::Clock;
use testkit::filing_store::FilingStore;

const KEYS: [(&str, &str); 2] = [
    ("SPIRA_RUNES", r#"["builder","skuld","source-check"]"#),
    ("SPIRA_SKULD_LABEL", "skuld"),
];

/// A store whose `demo` repository has a landing ref, and whose check realises the dev shell:
/// one that is told to realise none says so, as `repo-contract` does. It meets the contract once
/// `checked` is released, and records each run in `checks`.
fn demo(tag: &str) -> FilingStore {
    let store = FilingStore::serving_enforcing_contract(tag, &KEYS);
    testkit::write_exe(
        store.dir().join("release/bin/repo-contract"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in *--cached-shell*)\n  echo 'cannot tell environment: the dev shell for flake f1 is not realised; repo-contract check demo realises it'\n  exit 2;;\nesac\ncat '{}' >/dev/null\necho 'met environment: ok'\n",
            store.dir().join("checks").display(),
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
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let done = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git runs");
        assert!(done.success(), "git {args:?}");
    }
    store
}

fn run(mut c: Command) -> Output {
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = c.output().expect("the program runs");
    out
}

fn filing(store: &FilingStore, title: &str) -> Output {
    let mut c = store.command(&testkit::bin_exe("spira-lc"));
    c.args(["content", "create", title, "--silent"]).args([
        "-l",
        "spira,repo:demo,skuld",
        "-d",
        "x",
    ]);
    run(c)
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn titles(store: &FilingStore) -> Vec<String> {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    rows.iter()
        .filter_map(|r| r["title"].as_str().map(str::to_string))
        .collect()
}

fn checks(store: &FilingStore) -> Vec<String> {
    std::fs::read_to_string(store.dir().join("checks"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test_id(tuy5dq4)]
#[test]
fn a_filing_for_an_unrealised_dev_shell_is_filed_once_the_one_check_has_realised_it() {
    let store = demo("contract-unrealised");
    let held = store.hold_file("checked");
    let out = std::thread::scope(|s| {
        let filed = s.spawn(|| filing(&store, "waited for the shell"));
        held.release(|| store.await_clock_cut("content create", Clock::ContractRunning));
        filed.join().expect("the filing")
    });
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(titles(&store), ["waited for the shell"]);
    assert_eq!(checks(&store), ["check demo"]);
}

#[test_id(tjti8oe)]
#[test]
fn a_burst_of_door_filings_and_a_bead_file_share_one_check_and_are_all_filed() {
    const DOOR: usize = 26;
    let store = demo("contract-burst");
    let body = store.dir().join("body.md");
    std::fs::write(&body, "## Build\nthe artifact, and where\n").unwrap();
    let held = store.hold_file("checked");
    let outs = std::thread::scope(|s| {
        let mut filed: Vec<_> = (0..DOOR)
            .map(|n| {
                let store = &store;
                s.spawn(move || filing(store, &format!("issue {n}")))
            })
            .collect();
        filed.push(s.spawn(|| {
            let mut c = store.command(&testkit::bin_exe("bead"));
            // As installed: the door is the socket, not a stand-in program with a call deadline.
            c.env_remove("SPIRA_LC_BIN");
            c.arg("--home")
                .arg(testkit::manifest_dir().join("../spira"))
                .args(["file", "by hand", "--for", "builder", "--repo", "demo"])
                .arg("--body-file")
                .arg(&body);
            run(c)
        }));
        held.release(|| {
            store.await_clock_cut_count("content create", Clock::ContractRunning, DOOR);
            store.await_clock_cut("contract-verdict", Clock::ContractRunning);
        });
        filed
            .into_iter()
            .map(|f| f.join().expect("a filing"))
            .collect::<Vec<_>>()
    });
    for out in &outs {
        assert!(out.status.success(), "{}", said(out));
    }
    assert_eq!(checks(&store), ["check demo"], "one check for the state");
    assert_eq!(titles(&store).len(), DOOR + 1, "{:?}", titles(&store));
}
