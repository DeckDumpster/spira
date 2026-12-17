use super::*;

use crate::plane::Plane;
use crate::work::{open_items, plan, split_reserved, ChangedPaths, Step};
use serde_json::{json, Value};

fn landed<B: Backend>(r: &Rig<B>, from: usize, to: usize) {
    let rows: Vec<_> = (from..to)
        .map(|i| (format!("sp-z{i:04}"), "spira", BeadState::Landed))
        .collect();
    put_records(r, &rows);
}

/// READY and REWORK items in two repositories, one WORKING item, and 200 LANDED ones.
fn open_fixture<B: Backend>(r: &Rig<B>) {
    landed(r, 0, 200);
    put_records(
        r,
        &[
            ("sp-a1".into(), "spira", BeadState::Ready),
            ("sp-a2".into(), "spira", BeadState::Rework),
            ("sp-a3".into(), "spira", BeadState::Ready),
            ("sp-a4".into(), "spira", BeadState::Working),
            ("sp-a5".into(), "spira", BeadState::Submitted),
            ("sp-a6".into(), "spira", BeadState::Certified),
            ("sp-a7".into(), "spira", BeadState::Landed),
            ("sp-b1".into(), "other", BeadState::Ready),
            ("sp-b2".into(), "other", BeadState::Rework),
        ],
    );
}

fn content(ids: &[&str]) -> Result<Vec<Value>, String> {
    Ok(ids
        .iter()
        .map(|id| {
            let body = if *id == "sp-a3" { "## Build\nno outcome here".to_string() } else if *id == "sp-a5" { "## Outcome\nsp-a5 works\n\n## Build\nx".to_string() } else { format!("## Outcome\n{id} works\n\n## Build\nx") };
            let labels = match *id {
                "sp-a4" | "sp-a5" => vec![format!("branch:spira/{id}")],
                _ => vec![],
            };
            json!({ "id": id, "title": format!("title of {id}"), "priority": 1, "description": body, "labels": labels })
        })
        .collect())
}

fn no_git(branch: &str) -> ChangedPaths {
    panic!("no git read expected for {branch}")
}

/// `work open-items <args>` as the service runs it, over the rig's store.
fn ask<B: Backend>(r: &Rig<B>, args: &[&str]) -> (i32, String) {
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let Step::OpenItems {
        repo,
        exclude,
        in_flight,
        json,
    } = plan("sp", "open-items", "-", &split_reserved(&argv))
        .unwrap()
        .remove(0)
    else {
        panic!("not open-items")
    };
    let store = Plane(&r.s, crate::control::served::process().now());
    open_items(
        &|a| store.read(a),
        &content,
        &no_git,
        &repo,
        &exclude,
        in_flight,
        json,
    )
}

fn ids(out: &str) -> Vec<String> {
    let rows: Vec<Value> = serde_json::from_str(out).unwrap();
    rows.iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

#[test_id(tp4ewbg)]
#[test]
fn open_items_answers_one_repositorys_ready_and_rework_items_with_title_and_outcome() {
    let r = Rig::new();
    open_fixture(&r);
    let (rc, out) = ask(&r, &["--repo", "spira", "--json"]);
    assert_eq!(rc, 0, "{out}");
    let rows: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        rows,
        json!([
            { "id": "sp-a1", "state": "READY", "priority": 1, "title": "title of sp-a1", "outcome": "sp-a1 works" },
            { "id": "sp-a2", "state": "REWORK", "priority": 1, "title": "title of sp-a2", "outcome": "sp-a2 works" },
            { "id": "sp-a3", "state": "READY", "priority": 1, "title": "title of sp-a3", "outcome": null },
        ])
    );
    let (rc, out) = ask(&r, &["--repo", "spira", "--exclude", "sp-a1,sp-a3"]);
    assert_eq!(
        (rc, out.as_str()),
        (0, "sp-a2 REWORK P1 title of sp-a2\n    sp-a2 works")
    );
}

#[test_id(t4aep9a)]
#[test]
fn open_items_reads_the_content_once_and_never_for_an_excluded_item() {
    let r = Rig::new();
    open_fixture(&r);
    let store = Plane(&r.s, crate::control::served::process().now());
    let asked = std::cell::RefCell::new(Vec::new());
    let seen = |ids: &[&str]| {
        asked.borrow_mut().push(ids.join(","));
        content(ids)
    };
    let (rc, out) = open_items(
        &|a| store.read(a),
        &seen,
        &no_git,
        "spira",
        &["sp-a2".to_string()],
        false,
        true,
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(*asked.borrow(), vec!["sp-a1,sp-a3".to_string()]);
    let (rc, out) = open_items(
        &|a| store.read(a),
        &|_| Err("cannot tell: the content store is gone".into()),
        &no_git,
        "spira",
        &[],
        false,
        true,
    );
    assert_eq!(
        (rc, out.as_str()),
        (crate::CANNOT_TELL, "cannot tell: the content store is gone")
    );
}

/// law-list-reads-paginate-in-the-database: only the state index of READY and REWORK is read.
#[test_id(t2fc13w)]
#[test]
fn open_items_reads_no_landed_record_however_many_there_are() {
    let r = Rig::on(Counting::default(), &clock());
    open_fixture(&r);
    let reads = || {
        r.s.contract().backend().take();
        let (rc, out) = ask(&r, &["--repo", "spira", "--json"]);
        assert_eq!(rc, 0, "{out}");
        assert_eq!(ids(&out), ["sp-a1", "sp-a2", "sp-a3"]);
        r.s.contract().backend().take()
    };
    let small = reads();
    let states: Vec<&str> = small
        .iter()
        .filter(|(k, _, _)| *k == "range_in_state")
        .map(|(_, key, _)| key.as_str())
        .collect();
    let live = [
        format!("{}Ready", keys::LIFECYCLE),
        format!("{}Rework", keys::LIFECYCLE),
    ];
    assert!(
        !states.is_empty() && states.iter().all(|s| live.iter().any(|l| l == s)),
        "{small:?}"
    );
    assert!(
        !small
            .iter()
            .any(|(k, key, _)| *k == "range" && key.starts_with(keys::LIFECYCLE)),
        "{small:?}"
    );
    assert!(
        !small.iter().any(|(_, key, _)| key.contains("sp-z")),
        "a LANDED record was read: {small:?}"
    );
    landed(&r, 200, 2_000);
    let large = reads();
    assert_eq!(small.len(), large.len(), "{large:?}");
    assert!(
        !large.iter().any(|(_, key, _)| key.contains("sp-z")),
        "{large:?}"
    );
}

/// On the real store, `open-items` costs what the waiting items cost, not what history holds.
#[test_id(ty727vy)]
#[test]
fn open_items_costs_the_same_over_a_longer_history_on_the_real_store() {
    let dir = testkit::TempDir::new("lc-open-items-steps");
    let b = SqliteBackend::open(
        &dir.path().join("c.db"),
        state_store_sqlite::Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            ..Default::default()
        },
    )
    .unwrap();
    let r = Rig::on(b, &clock());
    open_fixture(&r);
    let steps = || -> u64 {
        r.s.contract().backend().take_read_steps();
        let (rc, out) = ask(&r, &["--repo", "spira", "--json"]);
        assert_eq!(rc, 0, "{out}");
        assert_eq!(ids(&out), ["sp-a1", "sp-a2", "sp-a3"]);
        r.s.contract().backend().take_read_steps()
    };
    let small = steps();
    landed(&r, 200, 2_000);
    let large = steps();
    assert!(
        large <= small + small / 4 + 50,
        "{small} VM steps over 200 LANDED, {large} over 2000"
    );
}

#[test_id(t6b4702)]
#[test]
fn open_items_in_flight_adds_working_submitted_and_certified_items_with_what_their_branches_changed(
) {
    let r = Rig::new();
    open_fixture(&r);
    let store = Plane(&r.s, crate::control::served::process().now());
    let asked = std::cell::RefCell::new(Vec::new());
    let changed = |branch: &str| {
        asked.borrow_mut().push(branch.to_string());
        let shown = if branch == "spira/sp-a5" {
            vec!["a.rs".to_string(), "b/c.rs".to_string()]
        } else {
            vec![]
        };
        ChangedPaths::Paths {
            total: shown.len(),
            shown,
        }
    };
    let run = |json: bool| {
        open_items(
            &|a| store.read(a),
            &content,
            &changed,
            "spira",
            &[],
            true,
            json,
        )
    };
    let (rc, out) = run(true);
    assert_eq!(rc, 0, "{out}");
    let rows: Value = serde_json::from_str(&out).unwrap();
    let ready = |id: &str, state: &str| json!({ "id": id, "state": state, "priority": 1, "title": format!("title of {id}"), "outcome": format!("{id} works") });
    assert_eq!(
        rows,
        json!([
            ready("sp-a1", "READY"),
            ready("sp-a2", "REWORK"),
            { "id": "sp-a3", "state": "READY", "priority": 1, "title": "title of sp-a3", "outcome": null },
            { "id": "sp-a4", "state": "WORKING", "priority": 1, "title": "title of sp-a4", "outcome": "sp-a4 works", "branch": "spira/sp-a4", "changed": [], "changed_total": 0 },
            { "id": "sp-a5", "state": "SUBMITTED", "priority": 1, "title": "title of sp-a5", "outcome": "sp-a5 works", "branch": "spira/sp-a5", "changed": ["a.rs", "b/c.rs"], "changed_total": 2 },
            { "id": "sp-a6", "state": "CERTIFIED", "priority": 1, "title": "title of sp-a6", "outcome": "sp-a6 works", "changed": null },
        ])
    );
    assert_eq!(
        *asked.borrow(),
        ["spira/sp-a4", "spira/sp-a5"],
        "no git read for READY, REWORK or a branchless item"
    );
    let (rc, plain) = run(false);
    assert_eq!(rc, 0);
    for want in [
        "Changed on spira/sp-a5: a.rs, b/c.rs",
        "Changed on spira/sp-a4: nothing yet",
        "Changed: no branch",
    ] {
        assert!(plain.contains(want), "{want} in {plain}");
    }
    assert_eq!(plain.matches("Changed").count(), 3, "{plain}");
}

#[test_id(twya8ox)]
#[test]
fn open_items_in_flight_names_why_a_branch_read_failed_instead_of_listing_nothing() {
    let r = Rig::new();
    open_fixture(&r);
    let store = Plane(&r.s, crate::control::served::process().now());
    let changed = |branch: &str| {
        if branch == "spira/sp-a4" {
            ChangedPaths::NoRef
        } else {
            ChangedPaths::CannotTell("fatal: bad object".to_string())
        }
    };
    let run = |json: bool| {
        open_items(
            &|a| store.read(a),
            &content,
            &changed,
            "spira",
            &[],
            true,
            json,
        )
    };
    let (rc, out) = run(true);
    assert_eq!(rc, 0, "{out}");
    let rows: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        rows[3]["changed_error"],
        "spira/sp-a4 does not resolve to a commit"
    );
    assert_eq!(rows[4]["changed_error"], "fatal: bad object");
    assert!(
        rows[3].get("changed").is_none() && rows[4].get("changed").is_none(),
        "{out}"
    );
    let (_, plain) = run(false);
    assert!(
        plain.contains("Changed: cannot tell: spira/sp-a4 does not resolve to a commit"),
        "{plain}"
    );
    assert!(
        plain.contains("Changed: cannot tell: fatal: bad object"),
        "{plain}"
    );
}
