//! `work done` on a Skuld request that reviews a follow-up and owes no steward pass, served.

use testkit::filing_store::FilingStore;

const DRAFT: &str = "### Draft: One\n\n## Build\nthe thing\nDepends: none";
/// No source checker rostered, so a `work done` replaces a follow-up's body in its own process.
const CONFIG_NO_CHECKER: &[(&str, &str)] = &[
    ("SPIRA_RUNES", r#"["builder","skuld","steward"]"#),
    ("SPIRA_SKULD_LABEL", "skuld"),
];
const CONFIG: &[(&str, &str)] = &[
    (
        "SPIRA_RUNES",
        r#"["builder","skuld","steward","source-check"]"#,
    ),
    ("SPIRA_SKULD_LABEL", "skuld"),
];

fn create(store: &FilingStore, title: &str, labels: &str) -> String {
    let out = store.ok(&[
        "content", "create", title, "--silent", "-l", labels, "-d", "x",
    ]);
    out.lines().last().expect("an id").trim().to_string()
}

fn json(store: &FilingStore, args: &[&str]) -> serde_json::Value {
    let out = store.ok(args);
    let from = out.find(['[', '{']).expect("json");
    serde_json::from_str(&out[from..]).expect("parses")
}

/// A request whose one draft is its waiting follow-up's title, done by its own session. Returns the
/// request's row, the follow-up's row and the follow-ups of the follow-up titled as passes.
fn done_reviewing(
    store: &FilingStore,
    express: bool,
) -> (serde_json::Value, serde_json::Value, Vec<String>) {
    let request = create(store, "Plan the work", "repo:demo,skuld");
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    store.ok(&["work", &request, "note", DRAFT, "--writer", "session"]);
    let item = create(store, "One", "plan,repo:demo");
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    if express {
        store.ok(&["express", &item]);
    }
    store.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
    let done = store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["work", &request, "done", "--delivers", "the drafts"])
        .args(["--actor", "skuld"])
        .output()
        .expect("spira-lc runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
    assert!(done.status.success(), "{said}");
    let passes = json(
        store,
        &["content", "list", "--all", "--limit", "0", "--json"],
    )
    .as_array()
    .expect("a list")
    .iter()
    .filter(|r| {
        r["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("Source-check pass:"))
    })
    .map(|r| {
        let id = r["id"].as_str().expect("an id");
        json(store, &["content", "show", id, "--json"]).to_string()
    })
    .inspect(|shown| assert!(shown.contains(&item), "waits on {item}: {shown}"))
    .collect();
    (
        json(store, &["show", &request]),
        json(store, &["show", &item]),
        passes,
    )
}

#[test_id(t2g92ua)]
#[test]
fn done_on_a_review_of_an_express_follow_up_files_its_source_check_pass_and_is_done() {
    let store = FilingStore::serving("follow-up-pass-express", CONFIG);
    let (request, _, passes) = done_reviewing(&store, true);
    assert_eq!(request["bead"]["state"], "DONE", "{request}");
    assert_eq!(passes.len(), 1, "{passes:?}");
}

#[test_id(t198p6a)]
#[test]
fn done_on_a_review_of_a_follow_up_that_is_not_express_holds_it_and_files_no_pass() {
    let store = FilingStore::serving("follow-up-pass-plain", CONFIG);
    let (request, item, passes) = done_reviewing(&store, false);
    assert_eq!(request["bead"]["state"], "DONE", "{request}");
    assert!(passes.is_empty(), "{passes:?}");
    assert!(
        item["bead"]["holds"].to_string().contains("manual"),
        "{item}"
    );
}

#[test_id(tz594pu)]
#[test]
fn done_on_a_review_makes_a_child_follow_up_wait_on_its_unlanded_parent_in_the_store() {
    let store = FilingStore::serving("follow-up-waits-on-parent", CONFIG);
    let parent = create(&store, "The work", "plan,repo:demo");
    store.ok(&["create-bead", &parent, "--repo", "demo", "--ready"]);
    let out = store.ok(&[
        "content",
        "create",
        "One",
        "--silent",
        "-l",
        "plan,repo:demo",
        "-d",
        "x",
        "--parent",
        &parent,
    ]);
    let item = out.lines().last().expect("an id").trim().to_string();
    assert_eq!(item, format!("{parent}.1"));
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    store.ok(&["express", &item]);
    let body = format!(
        "Review {item} (\"One\"), a follow-up builder filed from {parent}. The follow-up waits on this request.\n"
    );
    let out = store.ok(&[
        "content",
        "create",
        "Plan the work",
        "--silent",
        "-l",
        "repo:demo,skuld",
        "-d",
        &body,
    ]);
    let request = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    store.ok(&["work", &request, "note", DRAFT, "--writer", "session"]);
    store.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
    store.ok(&[
        "work",
        &request,
        "done",
        "--delivers",
        "the drafts",
        "--actor",
        "skuld",
    ]);

    let shown = json(&store, &["content", "show", &item, "--json"]).to_string();
    assert!(shown.contains(&format!("Depends: {parent}")), "{shown}");
    let edges = json(&store, &["content", "show", &item, "--json"])[0]["dependencies"].clone();
    let onto_parent: Vec<String> = edges
        .as_array()
        .expect("edges")
        .iter()
        .filter(|e| e.to_string().contains(&format!("\"{parent}\"")))
        .map(|e| e.to_string())
        .collect();
    assert_eq!(onto_parent.len(), 1, "{edges}");
    assert!(onto_parent[0].contains("\"blocks\""), "{edges}");
    // The claim view holds the follow-up back on its parent, not only the content store.
    let claimable = json(&store, &["claimable"]);
    let blocks = claimable["beads"]
        .as_array()
        .expect("beads")
        .iter()
        .find(|b| b["bead_id"] == item.as_str())
        .map(|b| b["row"]["claim"]["blocks"].clone())
        .expect("the follow-up");
    assert!(
        blocks
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == parent.as_str())),
        "{blocks}"
    );
}

#[test_id(tvxwzkp)]
#[test]
fn a_detached_grandchild_is_still_refused_a_blocks_edge_onto_its_grandparent() {
    let store = FilingStore::serving("follow-up-grandchild", CONFIG);
    let top = create(&store, "The work", "plan,repo:demo");
    let child_of = |parent: &str| {
        let out = store.ok(&[
            "content",
            "create",
            "One",
            "--silent",
            "-l",
            "plan,repo:demo",
            "-d",
            "x",
            "--parent",
            parent,
        ]);
        out.lines().last().expect("an id").trim().to_string()
    };
    let child = child_of(&top);
    let grandchild = child_of(&child);
    store.ok(&["content", "dep", "remove", &grandchild, &child]);
    let out = store
        .command(&testkit::bin_exe("spira-lc"))
        .args([
            "content",
            "dep",
            "add",
            &grandchild,
            &top,
            "--type",
            "blocks",
        ])
        .output()
        .expect("spira-lc runs");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("not its direct parent"), "{said}");
}

/// A runes dir holding the shipped runes and one no parser accepts, so a process that reads
/// every persona says so on stderr, naming it.
fn runes_with_a_tripwire() -> testkit::TempDir {
    let runes = testkit::TempDir::new("follow-up-pass-runes");
    let shipped = testkit::manifest_dir().join("../spira/runes");
    for rune in std::fs::read_dir(shipped).expect("the shipped runes") {
        let rune = rune.expect("an entry").path();
        std::fs::copy(&rune, runes.join(rune.file_name().expect("a name"))).expect("copies");
    }
    std::fs::write(runes.join("zz-tripwire.rune"), "RUNE_LABELS=$(true)\n").expect("writes");
    runes
}

/// What `spira-lc <args>` printed on stderr in the process `args` ran in.
fn stderr_of(store: &FilingStore, args: &[&str]) -> String {
    let out = store.run(|| {
        let mut command = store.command(&testkit::bin_exe("spira-lc"));
        command.args(args);
        command
    });
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {said}");
    said
}

/// A Skuld request whose draft is noted and whose waiting follow-up is titled by it, ready for
/// its `work done`. Returns the request and the follow-up.
fn waiting_review(store: &FilingStore) -> (String, String) {
    let item = create(store, "One", "plan,repo:demo");
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let body = format!(
        "Review {item} (\"One\"), a follow-up builder filed. The follow-up waits on this request.\n"
    );
    let out = store.ok(&[
        "content",
        "create",
        "Plan the work",
        "--silent",
        "-l",
        "repo:demo,skuld",
        "-d",
        &body,
    ]);
    let request = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    store.ok(&["work", &request, "note", DRAFT, "--writer", "session"]);
    store.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
    (request, item)
}

#[test_id(tgg4pch)]
#[test]
fn a_work_done_that_replaces_a_follow_ups_body_reads_no_persona_rune() {
    let runes = runes_with_a_tripwire();
    let dir = runes.path().display().to_string();
    let config = [CONFIG_NO_CHECKER, &[("SPIRA_RUNES_DIR", &dir)]].concat();

    // Unserved, every verb runs in the process the test starts, so its stderr is the whole story.
    let store = FilingStore::unserved("follow-up-rune-reads", &config);
    let filed = stderr_of(
        &store,
        &[
            "content",
            "create",
            "One",
            "--silent",
            "-l",
            "plan,repo:demo",
            "-d",
            "x",
        ],
    );
    assert!(
        filed.contains("zz-tripwire"),
        "a filing reads every rune: {filed}"
    );

    let (request, item) = waiting_review(&store);

    let done = stderr_of(
        &store,
        &[
            "work",
            &request,
            "done",
            "--delivers",
            "the drafts",
            "--actor",
            "skuld",
        ],
    );
    let shown = json(&store, &["content", "show", &item, "--json"]).to_string();
    assert!(
        shown.contains("Drafted by Skuld"),
        "the body was replaced: {shown}"
    );
    assert_eq!(done.matches("zz-tripwire").count(), 0, "{done}");
}

/// Past a content request's guard step bound under the fixture's deadline.
const PAST_A_STEP: std::time::Duration = std::time::Duration::from_millis(900);

#[test_id(tkxpwh9)]
#[test]
fn a_work_done_whose_body_replace_is_held_past_a_content_requests_step_bound_still_lands_it() {
    let store = FilingStore::unserved("follow-up-held-replace", CONFIG_NO_CHECKER);
    let (request, item) = waiting_review(&store);

    let held = store.hold_file("guards");
    let done = std::thread::scope(|s| {
        let done = s.spawn(|| {
            store
                .command(&testkit::bin_exe("spira-lc"))
                .args(["work", &request, "done", "--delivers", "the drafts"])
                .args(["--actor", "skuld"])
                .output()
                .expect("spira-lc runs")
        });
        held.release(|| std::thread::sleep(PAST_A_STEP));
        done.join().expect("the work done")
    });

    let said = [&done.stdout[..], &done.stderr[..]].concat();
    let said = String::from_utf8_lossy(&said);
    assert!(done.status.success(), "{said}");
    let shown = json(&store, &["content", "show", &item, "--json"]).to_string();
    assert!(shown.contains("Drafted by Skuld"), "{shown}");
}

#[test_id(t9ajw2r)]
#[test]
fn text_written_onto_an_item_is_still_refused_by_the_identity_terms_and_statute_guards() {
    let terms = testkit::TempDir::new("follow-up-identity");
    let file = terms.join("identity");
    std::fs::write(&file, "elsewhere | bulbasaur\n").expect("writes");
    let file = file.display().to_string();
    let store = FilingStore::unserved("follow-up-text-guards", &[("SPIRA_REPO_IDENTITY", &file)]);
    let item = create(&store, "One", "plan,repo:demo");

    for (text, said) in [
        ("a forbidden phrase", "law-fixture"),
        ("about bulbasaur", "bulbasaur"),
    ] {
        for args in [
            vec![
                "content",
                "note",
                item.as_str(),
                text,
                "--writer",
                "concierge",
            ],
            vec!["content", "update", item.as_str(), "--body-file", "-"],
        ] {
            let body = terms.join("body");
            std::fs::write(&body, text).expect("writes");
            let out = store.run(|| {
                let mut command = store.command(&testkit::bin_exe("spira-lc"));
                command.args(&args);
                command.stdin(std::fs::File::open(&body).expect("opens"));
                command
            });
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?} {text:?}: {stderr}");
            assert!(stderr.contains(said), "{args:?} {text:?}: {stderr}");
        }
    }
}

#[test_id(t1tt4y8)]
#[test]
fn done_refuses_a_step_for_the_concierge_that_nothing_would_hold_the_draft_for() {
    let store = FilingStore::serving("follow-up-owed-refusal", CONFIG);
    let request = create(&store, "Plan the work", "repo:demo,skuld");
    store.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
    let done = |draft: &str| {
        store.ok(&["work", &request, "note", draft, "--writer", "session"]);
        let out = store
            .command(&testkit::bin_exe("spira-lc"))
            .args([
                "work",
                &request,
                "done",
                "--delivers",
                "the drafts",
                "--actor",
                "skuld",
            ])
            .output()
            .expect("spira-lc runs");
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let runbook = format!("{DRAFT}\n\n## Runbook (Concierge)\nwrite it first");
    for refused in [
        runbook.clone(),
        format!("{DRAFT}\nBefore filing: write the runbook"),
    ] {
        let (ok, said) = done(&refused);
        assert!(
            !ok && said.contains("\"One\"")
                && said.contains("Before filing: <what is owed>; by <who>"),
            "{refused}: {said}"
        );
    }
    let (ok, said) = done(&format!(
        "{runbook}\nBefore filing: write the runbook; by the Concierge"
    ));
    assert!(ok, "{said}");

    let control = create(&store, "Plan more", "repo:demo,skuld");
    store.ok(&["create-bead", &control, "--repo", "demo", "--ready"]);
    store.ok(&[
        "work",
        &control,
        "note",
        "### Draft: Two\n\n## Control run (Concierge)\nmeasure it",
        "--writer",
        "session",
    ]);
    let out = store
        .command(&testkit::bin_exe("spira-lc"))
        .args([
            "work",
            &control,
            "done",
            "--delivers",
            "the drafts",
            "--actor",
            "skuld",
        ])
        .output()
        .expect("spira-lc runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
