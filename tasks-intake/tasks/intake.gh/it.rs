//! `intake.gh` through the scheduler's own call path: its row as the host composes it, the engine
//! fetching the store reads it declares from a served `spira-lc` store, and the GitHub read
//! answered by a double of the observe.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use decider::{Ask, Facts};
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_intake::intake_gh as g;
use testkit::lc_store::LcStore;

const SLUG: &str = "org/repo";

fn pinned() -> BTreeMap<String, String> {
    g::KEYS
        .iter()
        .map(|k| (k.to_string(), format!("{k}-value")))
        .collect()
}

/// The store's facts, its refs read answered as the empty list when the served fixture, which
/// has no content store, cannot answer it: the read is still made under the task's name.
struct Refs {
    store: StoreFacts,
    held: String,
    /// Each lifecycle row the store printed is marked DONE: the served fixture cannot take an
    /// item into a terminal state, which asks a content store it does not have.
    done: bool,
}

impl FactSource for Refs {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = self.store.fetch(task, asks).or_else(|_| {
            let rest: Vec<Ask> = asks
                .iter()
                .filter(|a| !matches!(a, Ask::Read { fact, .. } if fact == g::REFS))
                .cloned()
                .collect();
            self.store.fetch(task, &rest)
        })?;
        facts
            .reads
            .entry(g::REFS.into())
            .or_insert_with(|| self.held.clone());
        if let Some(printed) = facts.reads.get_mut(g::LIFECYCLE).filter(|_| self.done) {
            let mut rows: Vec<serde_json::Value> =
                serde_json::from_str(printed).map_err(|e| e.to_string())?;
            rows.iter_mut().for_each(|r| r["state"] = "DONE".into());
            *printed = serde_json::Value::from(rows).to_string();
        }
        Ok(facts)
    }
}

fn rig_holding(store: &LcStore, held: &str, done: bool) -> TaskRig {
    TaskRig::new(1, g::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(Refs {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: runtime_host::facts::FETCH_BOUND,
            },
            held: held.into(),
            done,
        }))
}

fn rig(store: &LcStore) -> TaskRig {
    rig_holding(store, r#"{"items":[]}"#, false)
}

/// One open issue by an author whose access GitHub vouches for, on a repository whose existing
/// issues are to be filed.
fn one_open_issue_from_a_trusted_author(_: &str) -> Result<String, String> {
    let snap = g::Snapshot {
        halted: false,
        targets: vec![g::Target {
            slug: SLUG.into(),
            bead_repo: "brepo".into(),
            root_ok: true,
            existing_issues: Some(g::ExistingIssues::File),
        }],
        store: vec![],
        now: 1_000,
        pages: [(
            SLUG.to_string(),
            g::Pages::Issues(vec![g::GhIssue {
                number: 1,
                title: "a bug".into(),
                body: "it breaks".into(),
                author: "maintainer".into(),
                is_pr: false,
                reopened: false,
            }]),
        )]
        .into(),
        accept: vec![g::Accept {
            slug: SLUG.into(),
            number: 1,
            actor: None,
            has_access: true,
            hidden: false,
        }],
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(tn53ku4)]
#[test]
fn an_open_issue_from_a_trusted_author_is_filed_as_work_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("intake-gh-it");
    let mut rig = rig(&store)
        .double(g::OBSERVE, one_open_issue_from_a_trusted_author)
        .double(g::FILE_WORK, |_| Ok("filed".into()))
        .double(g::PUBLISH, |_| Ok("published".into()));
    let (_, stream, tick) = g::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    assert!(
        asked.contains(&(g::FILE_WORK.to_string(), "github:org/repo#1".to_string())),
        "no work filed for the issue: {asked:?}"
    );
    let filed = rig
        .requested()
        .iter()
        .find(|q| q.name == g::FILE_WORK)
        .expect("filed");
    let pinned: g::Pinned<g::Filing> = serde_json::from_str(&filed.input).expect("a pinned filing");
    assert_eq!(pinned.cfg["SPIRA_SCOPE_LABEL"], "SPIRA_SCOPE_LABEL-value");
    assert_eq!(pinned.act.bead_repo, "brepo");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes = read[g::NAME].to_string();
    assert!(
        prefixes.contains("planning/"),
        "no read recorded under {}: {read}",
        g::NAME
    );
}

/// The open issue 1, reopened, with the work bead the store holds for it.
fn a_reopened_issue_with_one_bead(input: &str) -> Result<String, String> {
    let asked: g::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let reopens = asked
        .settled
        .iter()
        .map(|s| g::Reopened {
            slug: s.slug.clone(),
            number: s.number,
            at: 1_000_000_000_000,
            at_text: "later".into(),
            actor: "maintainer".into(),
            has_access: true,
            hidden: false,
            comments: vec![],
        })
        .collect();
    let snap = g::Snapshot {
        halted: false,
        targets: vec![g::Target {
            slug: SLUG.into(),
            bead_repo: "brepo".into(),
            root_ok: true,
            existing_issues: Some(g::ExistingIssues::File),
        }],
        store: vec![g::KnownRef {
            id: "sp-gh1".into(),
            ext_ref: "github:org/repo#1".into(),
            labels: vec![],
            state: String::new(),
            updated_at: 0,
        }],
        now: 1_000,
        pages: [(
            SLUG.to_string(),
            g::Pages::Issues(vec![g::GhIssue {
                number: 1,
                title: "a bug".into(),
                body: "it breaks".into(),
                author: "maintainer".into(),
                is_pr: false,
                reopened: true,
            }]),
        )]
        .into(),
        accept: vec![],
        contributor_hidden: vec![],
        reopens,
        closed: vec![],
        offline: false,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(tp8fihf)]
#[test]
fn a_reopened_issues_terminal_bead_is_read_from_the_store_under_the_task_and_the_issue_is_filed_again(
) {
    let store = LcStore::serving("intake-gh-reopen-it");
    store.ok(&["create-bead", "sp-gh1", "--repo", "spira", "--ready"]);
    let held = r#"{"items":[{"id":"sp-gh1","external_ref":"github:org/repo#1","labels":[]}]}"#;
    let mut rig = rig_holding(&store, held, true)
        .double(g::OBSERVE, a_reopened_issue_with_one_bead)
        .double(g::FILE_WORK, |_| Ok("filed".into()))
        .double(g::PUBLISH, |_| Ok("published".into()));
    let (_, stream, tick) = g::boot();
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(1).expect("the decider's own next turn runs");
    let filed = rig
        .requested()
        .iter()
        .find(|q| q.name == g::FILE_WORK)
        .expect("the reopened issue is filed again");
    let pinned: g::Pinned<g::Filing> = serde_json::from_str(&filed.input).expect("a pinned filing");
    assert_eq!(pinned.act.reopen_of, ["sp-gh1"]);
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read[g::NAME].to_string().contains("lifecycle/"),
        "no lifecycle read recorded under {}: {read}",
        g::NAME
    );
}

#[test_id(tbnokkq)]
#[test]
fn what_the_decider_copies_of_the_intake_logic_says_is_what_the_original_says() {
    use deciders::intake_gh::text as ours;
    use gh_intake::logic as theirs;

    assert_eq!(ours::RATE_LIMIT_ALARM_SECS, theirs::RATE_LIMIT_ALARM_SECS);
    for state in [
        "OPEN",
        "READY",
        "WORKING",
        "SUBMITTED",
        "CERTIFIED",
        "IN_DELIVERY",
        "REWORK",
        "LANDED",
        "SUPERSEDED",
        "DROPPED",
        "DONE",
        "",
        "unknown",
    ] {
        let beads = [("b-1".to_string(), state.to_string(), 5)];
        assert_eq!(
            ours::in_flight(&beads),
            theirs::in_flight(&beads),
            "{state:?}"
        );
    }
    let beads = |states: &[(&str, u64)]| -> Vec<(String, String, u64)> {
        states
            .iter()
            .enumerate()
            .map(|(i, (s, at))| (format!("b-{i}"), s.to_string(), *at))
            .collect()
    };
    for held in [
        beads(&[("LANDED", 100)]),
        beads(&[("LANDED", 100), ("DROPPED", 200)]),
        beads(&[("LANDED", 100), ("WORKING", 200)]),
    ] {
        for reopened_at in [None, Some(50), Some(150), Some(500)] {
            let (a, b) = (
                ours::reopen_verdict(&held, reopened_at),
                theirs::reopen_verdict(&held, reopened_at),
            );
            assert_eq!(
                format!("{a:?}"),
                format!("{b:?}"),
                "{held:?} {reopened_at:?}"
            );
        }
    }
    assert_eq!(ours::empty_bead_repo("o/r"), theirs::empty_bead_repo("o/r"));
    assert_eq!(
        ours::set_choice_command("r"),
        theirs::set_choice_command("r")
    );
    assert_eq!(
        ours::seen_again_note("github:o/r#1", 1),
        theirs::seen_again_note("github:o/r#1", 1)
    );
    for actor in ["", "maint"] {
        assert_eq!(ours::promoted_reason(actor), theirs::promoted_reason(actor));
    }
    assert_eq!(
        ours::reopened_reason("maint"),
        theirs::reopened_reason("maint")
    );
}
