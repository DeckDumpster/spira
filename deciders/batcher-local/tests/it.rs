//! `batcher.local` through the scheduler's own call path: its row composed from its directory
//! alone, the engine fetching the store reads it declares from a served `spira-lc` store, and the
//! reads outside the store answered by a double of the observe.

use std::sync::Arc;

use deciders::batcher_local as bl;
use runtime::event::EventKind;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime::units::{Exit, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS};
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const REPO: &str = "spira";

fn registration() -> runtime::event::Registration {
    let pinned: Vec<(&str, &str)> = bl::KEYS.iter().map(|k| (*k, "1")).collect();
    registration_with_row::<bl::Decide>(DECLARATION, ROW, &pinned).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = task_declaration::parse(DECLARATION).unwrap();
    let (_, stream, tick) =
        task_kernel::decide::boot_on(&declared.name, Some("task.batcher.local"), None);
    (stream, tick)
}

fn served() -> LcStore {
    let store = LcStore::serving("batcher-it");
    for id in ["sp-one", "sp-two"] {
        store.ok(&["create-bead", id, "--repo", REPO, "--submitted-tip", "abc"]);
    }
    store
}

/// What the read of the world outside the store finds in a running world with no holds: every
/// row the pool handed over is a certified member at its sifted tip, and `open` is the round the
/// queue holds, if any.
fn world(open: Option<bl::Round>) -> impl Fn(&str) -> Result<String, String> + Send + Sync {
    move |input| {
        let asked: bl::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(asked.pool.as_deref().ok_or("no pool was handed over")?)
                .map_err(|e| e.to_string())?;
        let pool = rows
            .iter()
            .map(|r| {
                let id = r["bead_id"].as_str().ok_or("a row without a bead_id")?;
                let tip = r["tip"].as_str().ok_or("a row without a tip")?;
                Ok(bl::Member {
                    id: id.into(),
                    state: "CERTIFIED".into(),
                    tip: tip.into(),
                    sifted_tip: Some(tip.into()),
                    ..bl::Member::default()
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let repo = bl::Repo {
            pool,
            base_sha: "base0".into(),
            open_round: open.clone(),
            ..bl::Repo::default()
        };
        let snap = bl::Snapshot {
            repos: [(REPO.to_string(), repo)].into(),
            now_ms: asked.now_ms,
            ..bl::Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }
}

fn rig(store: &LcStore, open: Option<bl::Round>) -> TaskRig {
    TaskRig::new(1, registration())
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(bl::OBSERVE, world(open))
        .double(bl::FETCH, |_| Ok("{}".into()))
        .double(bl::ASSEMBLE, |_| Err("git broke".into()))
        .double(bl::CERTIFY, |_| Ok("{}".into()))
        .double(bl::LC_CERTIFY, |_| Ok("{}".into()))
        .double(bl::LAND, |_| Ok("{}".into()))
}

fn undriven_round() -> bl::Round {
    bl::Round {
        id: "B1".into(),
        members: vec!["sp-one".into(), "sp-two".into()],
        tips: vec!["abc".into(), "abc".into()],
        head: "head0".into(),
        base: "base0".into(),
        worktree: "wt0".into(),
        phase: "opened".into(),
        age_secs: bl::UNDRIVEN_GRACE_S,
        ..bl::Round::default()
    }
}

fn asked(rig: &TaskRig) -> Vec<String> {
    rig.requested().iter().map(|r| r.name.clone()).collect()
}

fn read_under_the_task(store: &LcStore) {
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(bl::NAME).is_some(),
        "no read recorded under {}: {read}",
        bl::NAME
    );
}

#[test_id(t4gxfrm)]
#[test]
fn a_tick_over_a_store_holding_two_submitted_items_asks_to_fetch_and_assemble_a_round_of_both_from_the_directorys_own_row(
) {
    let store = served();
    let mut rig = rig(&store, None);
    let (stream, tick) = boot();
    assert_eq!(stream, "task.batcher.local");
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(asked(&rig), [bl::OBSERVE, bl::FETCH, bl::ASSEMBLE]);
    let assemble: bl::Leg = serde_json::from_str(&rig.requested()[2].input).unwrap();
    let held: Vec<&str> = assemble.members.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(held, ["sp-one", "sp-two"]);
    read_under_the_task(&store);
}

#[test_id(t7147sw)]
#[test]
fn a_unit_ran_for_the_certify_leg_of_the_round_the_queue_holds_asks_to_certify_and_then_to_land() {
    let store = served();
    let mut rig = rig(&store, Some(undriven_round()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let started = rig
        .requested()
        .iter()
        .find(|r| r.name == bl::CERTIFY)
        .expect("the certify leg is started");
    let unit = serde_json::from_str::<bl::Leg>(&started.input)
        .unwrap()
        .unit;
    let ran = UnitRan {
        handle: UnitHandle::of(bl::NAME, &unit).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    rig.deliver(stream, ran.event_kind())
        .expect("the leg's end is heard");
    let names = asked(&rig);
    let at = |name: &str| names.iter().rposition(|n| n == name).expect(name);
    assert!(at(bl::LC_CERTIFY) < at(bl::LAND), "{names:?}");
    read_under_the_task(&store);
}

/// The rows `local/main` journals a carry as: one for each repository and one for each request in
/// flight, and nothing of what the decider has since added.
const JOURNALED_BY_THE_EARLIER_RELEASE: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "repos",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "asked",
        drop: &[],
    },
];

#[test_id(tnrbmzb)]
#[test]
fn a_restart_over_a_round_certifying_in_the_state_the_earlier_release_journaled_takes_up_the_legs_end_and_cuts_no_second_round(
) {
    let store = served();
    let (stream, tick) = boot();
    let mut earlier = rig(&store, Some(undriven_round()));
    earlier
        .tick(stream, tick.clone())
        .expect("the round is adopted");
    let unit = serde_json::from_str::<bl::Leg>(
        &earlier
            .requested()
            .iter()
            .find(|r| r.name == bl::CERTIFY)
            .expect("the certify leg is started")
            .input,
    )
    .unwrap()
    .unit;
    let body = earlier
        .engine()
        .carry_body(bl::NAME, bl::STATE)
        .expect("the earlier release carried the round");
    assert!(bl::driving(&body), "{body}");
    let state: Vec<StateRow> = runtime::rows::split(&body, JOURNALED_BY_THE_EARLIER_RELEASE)
        .into_iter()
        .map(|(skey, value)| StateRow {
            task: bl::NAME.into(),
            skey,
            value,
            at: 0,
        })
        .collect();
    assert!(
        state.iter().any(|r| r.skey.starts_with("repos/")),
        "{state:?}"
    );

    let handle = UnitHandle::of(bl::NAME, &unit).unwrap();
    let ended = serde_json::to_string(&UnitFacts {
        state: UnitState::Inactive,
        main_pid: None,
        exit: Some(Exit::Code(0)),
        since_ms: None,
    })
    .unwrap();
    let mut rig = rig(&store, Some(undriven_round())).double(UNIT_FACTS, move |input| {
        assert_eq!(serde_json::from_str::<UnitHandle>(input).unwrap(), handle);
        Ok(ended.clone())
    });
    rig.journal
        .commit(&Turn {
            state,
            tasks: [bl::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the earlier release's state is stored");
    rig.reopen(registration()).expect("the runtime restarts");
    rig.tick(stream, tick).expect("the first turn runs");
    let names = asked(&rig);
    let at = |name: &str| names.iter().position(|n| n == name);
    assert!(
        at(bl::LC_CERTIFY)
            .zip(at(bl::LAND))
            .is_some_and(|(c, l)| c < l),
        "the leg's end is taken up: {names:?}"
    );
    for cut in [bl::FETCH, bl::ASSEMBLE, bl::ROUND_OPEN, bl::CERTIFY] {
        assert_eq!(
            at(cut),
            None,
            "{cut} would cut or certify a second time: {names:?}"
        );
    }
}

#[test_id(t89xec7)]
#[test]
fn every_batcher_local_request_has_a_pool_and_the_landing_and_the_kept_output_run_in_the_host_pool() {
    use task_declaration::Pool;
    let mut declared = task_declaration::parse(DECLARATION).unwrap();
    task_declaration::parse_row(&mut declared, ROW).unwrap();
    let unpooled: Vec<&String> = declared
        .effects
        .iter()
        .filter(|e| e.starts_with("batcher.local.") && !declared.pools.contains_key(*e))
        .collect();
    assert!(unpooled.is_empty(), "requests with no pool: {unpooled:?}");
    for host in ["batcher.local.land", "batcher.local.keep_certify_output"] {
        assert_eq!(declared.pools.get(host), Some(&Pool::Host), "{host}");
    }
}

fn last_observe(rig: &TaskRig) -> bl::ObserveIn {
    let asked = rig
        .requested()
        .iter()
        .rev()
        .find(|r| r.name == bl::OBSERVE)
        .expect("an observe was asked");
    serde_json::from_str(&asked.input).expect("the observe's input")
}

#[test_id(tr7s1de)]
#[test]
fn a_tick_after_a_restart_hands_the_observe_every_store_read_the_decider_declared() {
    let store = served();
    let mut rig = rig(&store, None);
    let (stream, tick) = boot();
    rig.tick(stream, tick.clone()).expect("the first tick runs");
    rig.reopen(registration()).expect("the row boots again");
    rig.tick(stream, tick).expect("the tick after the restart runs");
    let observed = last_observe(&rig);
    assert!(observed.pool.is_some(), "{observed:?}");
    assert!(observed.batches.is_some(), "{observed:?}");
    assert!(observed.rows.is_some(), "{observed:?}");
}

struct Unreachable;

impl runtime::facts::FactSource for Unreachable {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Err("the store did not answer".into())
    }
}

#[test_id(tf0r5ee)]
#[test]
fn a_tick_whose_facts_could_not_be_fetched_sends_no_observe() {
    let store = served();
    let mut rig = rig(&store, None).with_facts(Arc::new(Unreachable));
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert!(!asked.contains(&bl::OBSERVE), "{asked:?}");
}

fn restored(journaled: &str) -> bl::Kept {
    let rows = registration().rows.expect("batcher.local keeps its carry as rows");
    serde_json::from_str(&(rows.join)(&(rows.split)(journaled))).expect("a carry")
}

#[test_id(tw8k2ep)]
#[test]
fn a_carried_want_is_kept_through_the_composed_rows_across_a_restart() {
    let kept = bl::Kept {
        want: bl::Want {
            rows: "sp-a,sp-b".into(),
            rounds: vec!["B1".into(); bl::ROUND_SLOTS],
        },
        ..bl::Kept::default()
    };
    assert_eq!(restored(&serde_json::to_string(&kept).unwrap()).want, kept.want);
}

#[test_id(tj3n5qa)]
#[test]
fn a_journal_written_before_want_was_kept_restores_to_a_carry_that_wants_nothing_yet() {
    let before = restored(r#"{"repos":{},"asked":{}}"#);
    assert_eq!(before.want, bl::Want::default());
}

/// The store's clock while a hand round is set up and cut.
const CUT_AT: u64 = 1_700_000_000;

/// A store whose batcher waits 240s on an undriven round, so the sweep's bound is 360s.
fn served_with_a_short_wait(tag: &str) -> LcStore {
    let mut store = LcStore::serving_with(tag, &[("SPIRA_BATCHER_ORPHAN_REDRIVE_SECS", "240")]);
    store.serve_again_at(CUT_AT);
    store
}

/// The age, in seconds, of the round the reconciler took apart before anything drove it.
const AGE_OF_THE_LOST_ROUND: u64 = 142;
const PAST_THE_SWEEPS_BOUND: u64 = 3_600;

fn age(store: &mut LcStore, secs: u64) {
    store.serve_again_at(CUT_AT + secs);
}

fn sweep(store: &LcStore) -> serde_json::Value {
    let said = store.ok(&["requeue-orphans", "--actor", "reconciler", "--apply"]);
    serde_json::from_str(&said).expect("the sweep is json")
}

fn leaves_rounds(store: &LcStore) {
    let said = sweep(store);
    assert_eq!(said["abandoned"], serde_json::json!([]), "{said}");
}

/// The round the store holds as `queue round open` left it, while it is open.
fn hand_round(input: &str) -> Result<String, String> {
    let asked: bl::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let open = asked.batches.as_deref().is_some_and(|b| b.contains("\"OPEN\""));
    let repo = bl::Repo {
        base_sha: "base0".into(),
        open_round: open.then(|| bl::Round {
            members: vec!["sp-one".into()],
            tips: vec!["abc".into()],
            ..undriven_round()
        }),
        ..bl::Repo::default()
    };
    let snap = bl::Snapshot {
        repos: [(REPO.to_string(), repo)].into(),
        now_ms: asked.now_ms,
        ..bl::Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(tq3hm7c)]
#[test]
fn a_round_opened_by_hand_on_a_held_certified_member_is_certified_and_asked_to_land_beside_the_reconciler_though_an_earlier_abandon_was_never_answered(
) {
    let mut store = served_with_a_short_wait("batcher-hand");
    store.ok(&["create-bead", "sp-one", "--repo", REPO, "--submitted-tip", "abc"]);
    store.ok(&["certify", "sp-one", "abc", "pass"]);
    store.ok(&[
        "hold", "sp-one", "manual", "resubmitted by hand", "concierge", "--purpose", "verify",
    ]);
    store.ok(&[
        "cut", "B1", "--repo", REPO, "--head", "head0", "--base", "base0", "--members",
        "sp-one:abc", "--actor", "queue",
    ]);
    age(&mut store, AGE_OF_THE_LOST_ROUND);

    let mut rig = rig(&store, None).double(bl::OBSERVE, hand_round);
    let unanswered = bl::Kept {
        asked: [(
            format!("{}:7ad7b78264d6c572", bl::ABANDON),
            bl::Flight {
                repo: REPO.into(),
                effect: bl::ABANDON.into(),
            },
        )]
        .into(),
        ..bl::Kept::default()
    };
    let rows = registration().rows.expect("batcher.local keeps its carry as rows");
    let state = (rows.split)(&serde_json::to_string(&unanswered).unwrap())
        .into_iter()
        .map(|(skey, value)| StateRow {
            task: bl::NAME.into(),
            skey,
            value,
            at: 0,
        })
        .collect();
    rig.journal
        .commit(&Turn {
            state,
            tasks: [bl::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the unanswered abandon is stored");
    rig.reopen(registration()).expect("the runtime restarts");

    leaves_rounds(&store);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let certify = rig
        .requested()
        .iter()
        .find(|r| r.name == bl::CERTIFY)
        .unwrap_or_else(|| panic!("the round was not taken up: {:?}", asked(&rig)));
    let unit = serde_json::from_str::<bl::Leg>(&certify.input)
        .unwrap()
        .unit;
    leaves_rounds(&store);
    // What the certify leg records of its pass.
    let round = |store: &LcStore| {
        let shown: serde_json::Value =
            serde_json::from_str(&store.ok(&["show-batch", "B1"])).expect("the round is json");
        let text = |v: &serde_json::Value| v.as_str().map_or_else(|| v.to_string(), String::from);
        (text(&shown["state"]), text(&shown["version"]))
    };
    for kind in [
        r#"{"PassStarted":{"n":1,"head":"head0"}}"#,
        r#"{"SuitesStarted":{"n":1}}"#,
        r#"{"PassGreen":{"n":1,"suites_s":1,"build_s":1}}"#,
    ] {
        let (state, version) = round(&store);
        store.ok(&[
            "event", "batch", "B1", "--expect", &state, "--version", &version, "--actor", "queue",
            "--kind", kind,
        ]);
        // A round that has begun is not the sweep's, however old.
        age(&mut store, PAST_THE_SWEEPS_BOUND);
        leaves_rounds(&store);
    }
    let ran = UnitRan {
        handle: UnitHandle::of(bl::NAME, &unit).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    rig.deliver(stream, ran.event_kind())
        .expect("the leg's end is heard");
    let land = rig
        .requested()
        .iter()
        .find(|r| r.name == bl::LAND)
        .unwrap_or_else(|| panic!("no land asked: {:?}", asked(&rig)));
    assert_eq!(serde_json::from_str::<bl::Leg>(&land.input).unwrap().batch, "B1");
    assert_eq!(round(&store).0, "GREEN");
    leaves_rounds(&store);
}

#[test_id(tk9dr4w)]
#[test]
fn a_hand_opened_round_whose_driver_dies_is_abandoned_once_and_leaves_the_reconciler_nothing() {
    let mut store = served_with_a_short_wait("batcher-died");
    store.ok(&["create-bead", "sp-one", "--repo", REPO, "--submitted-tip", "abc"]);
    store.ok(&["certify", "sp-one", "abc", "pass"]);
    store.ok(&[
        "cut", "B1", "--repo", REPO, "--head", "head0", "--base", "base0", "--members",
        "sp-one:abc", "--actor", "queue",
    ]);
    age(&mut store, AGE_OF_THE_LOST_ROUND);
    let early = sweep(&store);
    assert_eq!(early["abandoned"], serde_json::json!([]), "{early}");
    // No leg unit is ever listed: each driver started is dead by the next look.
    let mut rig = rig(&store, None)
        .double(bl::OBSERVE, |input| {
            let mut snap: bl::Snapshot =
                serde_json::from_str(&hand_round(input)?).map_err(|e| e.to_string())?;
            snap.repos.get_mut(REPO).ok_or("no repo")?.live_legs = Some(vec![]);
            serde_json::to_string(&snap).map_err(|e| e.to_string())
        })
        .double(bl::ABANDON, |_| Ok("{}".into()));
    let (stream, tick) = boot();
    let times = |rig: &TaskRig, name: &str| asked(rig).iter().filter(|n| *n == name).count();
    let mut abandoned = false;
    for _ in 0..40 {
        rig.advance(bl::LEG_START_GRACE_MS).expect("the clock moves");
        rig.tick(stream, tick.clone()).expect("the tick runs");
        if !abandoned && times(&rig, bl::ABANDON) > 0 {
            let shown: serde_json::Value =
                serde_json::from_str(&store.ok(&["show-batch", "B1"])).expect("the round is json");
            let version = shown["version"].to_string();
            store.ok(&[
                "abandon-batch", "B1", "--expect", "OPEN", "--version", version.trim_matches('"'),
                "--actor", "queue", "--reason", "no driver",
            ]);
            abandoned = true;
        }
    }
    assert_eq!(times(&rig, bl::CERTIFY), 2, "started, and once more: {:?}", asked(&rig));
    assert_eq!(times(&rig, bl::ABANDON), 1, "{:?}", asked(&rig));
    // A round nothing settles is the sweep's: it takes that one, and not the one already settled.
    store.ok(&[
        "cut", "B2", "--repo", REPO, "--head", "head0", "--base", "base0", "--members",
        "sp-one:abc", "--actor", "queue",
    ]);
    age(&mut store, PAST_THE_SWEEPS_BOUND);
    let late = sweep(&store);
    assert_eq!(late["abandoned"], serde_json::json!(["B2"]), "{late}");
    let after = sweep(&store);
    assert_eq!(after["abandoned"], serde_json::json!([]), "{after}");
    assert_eq!(after["orphans"], serde_json::json!([]), "{after}");
    assert_eq!(store.ok(&["state", "sp-one"]).trim(), "CERTIFIED");
}
