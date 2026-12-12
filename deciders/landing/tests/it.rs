//! `landing` through the scheduler's own call path: the row composed from its directory's
//! declarations, the lifecycle row read from a served `spira-lc` store, the observe and the
//! requests answered by `worker-git`'s double at the program boundary, and the carry a predecessor
//! journaled resumed.

use std::path::Path;
use std::sync::Arc;

use decider::Ask;
use deciders::landing::{
    self as landing, Branch, Leg, PrState, Repo, Snapshot, ASK, CONFINE, LAND_WANTED, NAME,
    OBSERVE, REBASE,
};
use runtime::event::{
    Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
};
use runtime::host::VirtualDriver;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::ports::VirtualClock;
use runtime::programs::{Message, Programs, Reply};
use runtime::taskrig::TaskRig;
use runtime::{Engine, MemJournal};
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use sim::doubles::Doubles;
use sim::programs::{ProgramDouble, Step};
use testkit::lc_store::LcStore;

use super::ContentFacts;

const PROGRAM: &str = "worker-git";
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BEAD: &str = "sp-c";

fn directory() -> &'static Path {
    Box::leak(testkit::manifest_dir().into_boxed_path())
}

/// The declaration of `landing` as the build finds it: from the deciders directory alone.
fn declared() -> task_declaration::Declaration {
    task_declaration::scan(directory())
        .expect("the deciders directory scans")
        .into_iter()
        .find(|d| d.name == NAME)
        .expect("landing is declared by its own directory")
}

fn config(refresh_max: &str) -> std::collections::BTreeMap<String, String> {
    [
        ("SPIRA_PR_REFRESH_MAX", refresh_max),
        ("SPIRA_HOME_REPO", "home"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into()
}

fn registration(refresh_max: &str) -> Registration {
    let d = declared();
    let keys: Vec<&str> = d.keys.iter().map(String::as_str).collect();
    let effects: Vec<&str> = d.effects.iter().map(String::as_str).collect();
    task_kernel::decide::registration_on::<landing::Decide>(
        &d.name,
        d.stream.as_deref(),
        d.tick.as_deref(),
        d.period.is_some(),
        &keys,
        &effects,
        &config(refresh_max),
    )
}

fn boot() -> (&'static str, &'static str, EventKind) {
    let d = declared();
    task_kernel::decide::boot_on(&d.name, d.stream.as_deref(), d.tick.as_deref())
}

fn submitted(store: &LcStore) {
    let event = |expect: &str, version: u32, kind: &str| {
        store.ok(&[
            "event",
            "bead",
            BEAD,
            "--expect",
            expect,
            "--version",
            &version.to_string(),
            "--actor",
            "t",
            "--kind",
            kind,
        ]);
    };
    store.ok(&["create-bead", BEAD, "--repo", "r", "--ready"]);
    event(
        "READY",
        0,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#,
    );
    event("WORKING", 1, &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#));
}

fn facts(store: &LcStore) -> Arc<ContentFacts> {
    Arc::new(ContentFacts {
        store: StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        },
        beads: format!(r#"[{{"id":"{BEAD}","labels":["repo:r"],"priority":1}}]"#),
        claimable: "[]".into(),
        by_id: None,
        by_parent: None,
        live: None,
    })
}

fn snapshot(pr_state: PrState, behind: bool) -> String {
    serde_json::to_string(&Snapshot {
        forge_enabled: true,
        repos: vec![Repo {
            name: "r".into(),
            path: "r".into(),
            landref: "origin/main".into(),
            base_fq: "refs/remotes/origin/main".into(),
            base_sha: "base1".into(),
            branches: vec![Branch {
                br: format!("spira/{BEAD}"),
                tip: "tip".into(),
                pr_state,
                behind,
                ..Branch::default()
            }],
            ..Repo::default()
        }],
    })
    .unwrap()
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(tvvoq91)]
#[test]
fn the_row_is_composed_from_the_directory_alone_and_a_cause_it_declares_wakes_it_to_ask_for_the_rebase(
) {
    let d = declared();
    assert!(
        d.wakes == ["lifecycle/", "planning/"],
        "{d:?}"
    );
    assert_eq!(d.stream_name(), "task.landing");
    assert!(
        landing::ACTS
            .iter()
            .all(|(effect, _)| d.effects.iter().any(|e| e == effect)),
        "each request the decider asks is among the effects its declaration names"
    );
    let store = LcStore::serving("landing-it");
    submitted(&store);
    let answer = snapshot(PrState::None, false);
    let mut rig = TaskRig::new(1, registration("5"))
        .expect("the row boots")
        .with_facts(facts(&store))
        .double(OBSERVE, move |_| Ok(answer.clone()))
        .double(REBASE, |_| Ok(r#"{"outcome":"ok"}"#.into()))
        .double(CONFINE, |_| Ok(r#"{"status":2,"detail":"x"}"#.into()))
        .double(landing::REOPEN, |_| Ok(String::new()));
    let (_, stream, tick) = boot();
    assert_eq!(
        (stream, tick.tag.as_str()),
        ("task.landing", "landing.tick")
    );
    rig.tick(stream, tick).expect("the boot tick runs");
    rig.run_until_idle().expect("the legs run to their end");
    let sent: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
    for effect in [REBASE, CONFINE, landing::REOPEN] {
        assert!(sent.contains(&effect), "{effect} is not among {sent:?}");
    }
    assert_eq!(
        asked(&rig, OBSERVE),
        2,
        "the observe is asked again once the carry names the bead"
    );
    let rebase = rig
        .requested()
        .iter()
        .find(|q| q.name == REBASE)
        .unwrap()
        .clone();
    assert_eq!(serde_json::from_str::<Leg>(&rebase.input).unwrap().id, BEAD);
    let (_, read) = (0, store.ok(&["task-reads"]));
    let read: serde_json::Value = serde_json::from_str(&read).expect("task-reads is json");
    let read: Vec<&str> = read[NAME]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under {NAME}: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    let named: Vec<&str> = d.wakes.iter().chain(&d.reads).map(String::as_str).collect();
    assert!(
        read.iter().all(|p| named.iter().any(|n| p.starts_with(n))),
        "{read:?} reads outside {named:?}"
    );
    assert!(!read.is_empty());
}

#[test_id(t1v3tsm)]
#[test]
fn an_event_another_task_sends_to_landing_wakes_it_to_look_again() {
    let store = LcStore::serving("landing-it-wanted");
    submitted(&store);
    let answer = snapshot(PrState::Open, false);
    let mut rig = TaskRig::new(1, registration("5"))
        .expect("the row boots")
        .with_facts(facts(&store))
        .double(OBSERVE, move |_| Ok(answer.clone()));
    rig.deliver(
        "task.other",
        EventKind::new(Box::leak(LAND_WANTED.to_string().into_boxed_str()), ""),
    )
    .expect("the event is delivered");
    rig.run_until_idle().expect("the look runs");
    assert!(asked(&rig, OBSERVE) >= 1, "{:?}", rig.requested());
}

#[test_id(tm6ob3h)]
#[test]
fn a_check_finishing_on_a_pull_request_wakes_landing() {
    const N: usize = task_kernel::decide::forge_len::<landing::Decide>();
    let kinds = task_kernel::decide::forge_kinds::<landing::Decide, N>();
    assert!(kinds.contains(&runtime::event::ForgeKind::Check), "{kinds:?}");
}

/// The rows of the carry as `local/main` journals it: one per entry of each map.
fn journaled_by_main(carry: &str) -> Vec<StateRow> {
    const PARTS: &[runtime::rows::Part] = &[
        runtime::rows::Part::Map {
            name: "branches",
            drop: &[],
        },
        runtime::rows::Part::Map {
            name: "prs",
            drop: &[],
        },
        runtime::rows::Part::Map {
            name: "waits",
            drop: &[],
        },
    ];
    runtime::rows::split(carry, PARTS)
        .into_iter()
        .map(|(skey, value)| StateRow {
            task: NAME.into(),
            skey,
            value,
            at: 0,
        })
        .collect()
}

#[test_id(tuoeo0x)]
#[test]
fn the_first_turn_after_activation_acts_on_the_state_the_earlier_release_journaled() {
    let store = LcStore::serving("landing-it-carry");
    submitted(&store);
    let main = format!(
        r#"{{"branches":{{"spira/{BEAD}":{{"state":"done","refreshes":5,"requeues":0}}}},"prs":{{}},"waits":{{}}}}"#
    );
    let answer = snapshot(PrState::Open, true);
    let reg = || registration("5");
    let mut rig = TaskRig::new(1, reg())
        .expect("the row boots")
        .with_facts(facts(&store))
        .double(OBSERVE, move |_| Ok(answer.clone()))
        .double(ASK, |_| Ok("asked".into()))
        .double(REBASE, |_| Ok(r#"{"outcome":"ok"}"#.into()));
    rig.journal
        .commit(&Turn {
            state: journaled_by_main(&main),
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(reg()).expect("the runtime restarts");
    let (_, stream, tick) = boot();
    rig.tick(stream, tick).expect("the first turn runs");
    rig.run_until_idle().expect("the look runs");
    assert_eq!(
        asked(&rig, ASK),
        1,
        "the five refreshes it carried are the cap: {:?}",
        rig.requested()
    );
    assert_eq!(asked(&rig, REBASE), 0, "{:?}", rig.requested());
    let ask = rig
        .requested()
        .iter()
        .find(|q| q.name == ASK)
        .unwrap()
        .clone();
    assert_eq!(ask.key, format!("{BEAD}: spira/{BEAD} refreshed 5 times"));
    assert!(
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag == "landing.state")
            .all(|e| !e.kind.body.contains("rebasing")),
        "the branch stays done"
    );
}

/// `worker-git` as the host routes the effects its `program.json` names.
struct WorkerGit {
    double: Arc<ProgramDouble>,
    effects: Vec<String>,
}

impl WorkerGit {
    fn of(double: Arc<ProgramDouble>) -> Self {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let shipped = declared.into_iter().find(|d| d.program == PROGRAM).unwrap();
        WorkerGit {
            double,
            effects: shipped.effects,
        }
    }
}

impl Programs for WorkerGit {
    fn names(&self) -> Vec<String> {
        self.double.names()
    }

    fn runs(&self, program: &str, name: &str) -> bool {
        program == PROGRAM && self.effects.iter().any(|e| e == name)
    }

    fn ask(&self, message: &Message) -> Reply {
        self.double.ask(message)
    }
}

const TICKER: EventKindTag = "ticker.tick";

/// Another task on the same clock: it ticks every ten virtual seconds.
struct Ticker(Arc<std::sync::atomic::AtomicU64>);

impl Handler for Ticker {
    fn interests(&self) -> &[EventKindTag] {
        &[TICKER]
    }

    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        vec![Command::Timer {
            at: ev.at + 10_000,
            kind: EventKind::new(TICKER, ""),
        }]
    }
}

/// The program's replies to the observe, twice (the carry names the bead after the first), and
/// then what `last` says the ask was answered with.
fn script(last: Step) -> ProgramDouble {
    let snap = snapshot(PrState::Open, true);
    ProgramDouble::new(PROGRAM, "{}")
        .then(Step::Answer(snap.clone()))
        .then(Step::Answer(snap))
        .then(last)
}

fn run_to_the_ask(program: ProgramDouble) -> (Arc<ProgramDouble>, Vec<(String, String)>, u64) {
    let store = LcStore::serving("landing-it-ask");
    submitted(&store);
    let clock = VirtualClock::new(1_000_000);
    let journal = MemJournal::new();
    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let main = format!(
        r#"{{"branches":{{"spira/{BEAD}":{{"state":"done","refreshes":5,"requeues":0}}}},"prs":{{}},"waits":{{}}}}"#
    );
    journal
        .commit(&Turn {
            state: journaled_by_main(&main),
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .unwrap();
    let rows = vec![
        registration("5"),
        Registration::new("ticker", Ticker(ticks.clone())),
    ];
    let engine = Engine::open(journal.clone(), Arc::new(clock.clone()), rows, 1)
        .unwrap()
        .with_facts(facts(&store));
    let program = Arc::new(program);
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(Arc::new(WorkerGit::of(program.clone())));
    let (_, stream, tick) = boot();
    driver.engine_mut().start(stream, tick);
    driver
        .engine_mut()
        .start("ticker", EventKind::new(TICKER, ""));
    driver.run_until(1_000_000 + 60_000).unwrap();
    let answered = journal
        .log()
        .into_iter()
        .filter(|e| e.stream.0 == "task.landing" && e.kind.tag.starts_with("effect."))
        .map(|e| (e.kind.tag.to_string(), e.kind.body))
        .collect();
    (
        program,
        answered,
        ticks.load(std::sync::atomic::Ordering::SeqCst),
    )
}

#[test_id(t7n5kev)]
#[test]
fn the_ask_to_the_operator_is_answered_by_the_running_program() {
    let (program, answered, _) = run_to_the_ask(script(Step::Answer("delivered".into())));
    let sent: Vec<_> = program.asked().into_iter().map(|m| m.fact).collect();
    assert_eq!(sent, [OBSERVE, OBSERVE, ASK], "{answered:?}");
    assert!(
        answered
            .iter()
            .any(|(tag, body)| tag == runtime::EFFECT_SUCCEEDED && body == "delivered"),
        "{answered:?}"
    );
}

#[test_id(timrsie)]
#[test]
fn with_the_program_gone_the_ask_fails_naming_it_while_another_task_still_ticks() {
    let (program, answered, ticks) = run_to_the_ask(script(Step::Exit("exit status: 3".into())));
    let failed: Vec<&str> = answered
        .iter()
        .filter(|(tag, _)| tag == runtime::EFFECT_FAILED)
        .map(|(_, body)| body.as_str())
        .collect();
    assert!(
        failed
            .iter()
            .any(|why| why.contains(PROGRAM) && why.contains("exit status: 3")),
        "{answered:?}"
    );
    assert!(
        ticks >= 5,
        "the other task's ticks ran on the same clock: {ticks}"
    );
    assert!(program.asked().iter().any(|m| m.fact == ASK));
}

#[test_id(t5wu0we)]
#[test]
fn the_decider_asks_for_the_facts_the_carry_names_and_reads_nothing_else() {
    let asks = landing::Decide::default();
    let reads: Vec<&str> = <landing::Decide as decider::Decider>::declares(&asks)
        .iter()
        .filter_map(|a| match a {
            Ask::Read { fact, .. } => Some(fact.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reads, [landing::ROWS, landing::CONTENT]);
}
