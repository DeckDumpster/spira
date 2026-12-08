//! Acceptance T1–T6 for `intake.filings`, from its contract
//! (`wiki/projects/spira/designs/tasks/intake-filings.md`, Acceptance) on `TaskRig`. The row is ported (in
//! `tasks::f::TASKS`). T6 runs two virtual days (the contract asks seven).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use runtime::event::{EventKind, EFFECT_HELD, HALT_STREAM, SCHEDULER_HALTED, SCHEDULER_RESUMED};
use runtime::journal::Journal;
use runtime::taskrig::{assert_silent_tick, effects_runnable, TaskRig};
use runtime::StreamKey;
use spira_runtime::tasks::f::intake_filings::*;
use spira_runtime::tasks::{self, f};

const CADENCE_MS: u64 = 10 * 60_000;
const BOGUS: &str = "intake.filings.bogus";
const MODULE: &str = include_str!("../../src/tasks/f/intake_filings.rs");
const LAUNCHERS: &[&str] = &[
    "Command::new",
    "std::process",
    "process::Command",
    "libc::fork",
    "libc::exec",
    "posix_spawn",
    "nix::unistd",
];

fn launcher(code: &str) -> Option<&'static str> {
    LAUNCHERS.iter().copied().find(|l| code.contains(l))
}

fn handler() -> IntakeFilings {
    IntakeFilings {
        interval_ms: CADENCE_MS,
        config: BTreeMap::new(),
        observing: false,
    }
}

fn running(r: &TaskRig) {
    if let Some(p) = r.journal.poisoned(&StreamKey(STREAM.into())).unwrap() {
        panic!("{NAME} was quarantined: {}", p.message);
    }
}

fn filing(name: &str) -> Outboxed {
    Outboxed {
        name: name.into(),
        filing: Ok(Filing {
            class: "bug".into(),
            action: "file".into(),
            repo: "deck".into(),
            title: format!("t {name}"),
            body: "b".into(),
        }),
    }
}

fn snap(outbox: Vec<Outboxed>, open: &[(&str, bool)]) -> Snapshot {
    Snapshot {
        hosts: vec![Host {
            name: "h".into(),
            ssh: "u@h".into(),
            home: "home/u".into(),
        }],
        outbox: [("h".to_string(), Ok(outbox))].into(),
        open: open
            .iter()
            .map(|(id, o)| (id.to_string(), Ok(*o)))
            .collect(),
    }
}

fn names(acts: &[runtime::EffectSpec]) -> Vec<&str> {
    acts.iter().map(|a| a.name.as_str()).collect()
}

fn rig(seed: u64, world: impl Fn(u64) -> Snapshot + Send + Sync + 'static) -> TaskRig {
    let calls = AtomicU64::new(0);
    let mut r = TaskRig::new(seed, handler().registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&world(calls.fetch_add(1, Ordering::SeqCst))).unwrap())
        });
    for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
        r = r.double(e, |i| Ok(i.into()));
    }
    let (_, stream, kind) = IntakeFilings::boot();
    r.tick(stream, kind).unwrap();
    r
}

#[test_id(trbchbz)]
#[test]
fn t1_the_task_is_registered_boots_and_arms_its_cadence() {
    let row = tasks::all()
        .find(|t| t.name == NAME)
        .unwrap_or_else(|| panic!("{NAME} is not in tasks::all()"));
    assert_eq!(row.stream(), STREAM);
    assert!(
        row.keys
            .iter()
            .flat_map(|k| k.iter())
            .any(|k| *k == CADENCE_KEY),
        "the cadence is pinned config"
    );
    let mut r = TaskRig::new(1, handler().registration()).unwrap();
    let (_, stream, kind) = (row.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
}

#[test_id(t2u3acq)]
#[test]
fn t2_an_empty_outbox_journals_nothing_and_asks_only_for_its_probe() {
    let mut r = rig(1, |_| snap(vec![], &[]));
    running(&r);
    assert_silent_tick(&mut r, STREAM);
    running(&r);
}

#[test_id(tusvhau)]
#[test]
fn t3_seen_applied_acked_is_legal_and_acking_an_unapplied_filing_is_refused_naming_the_state() {
    for t in TRANSITIONS {
        assert_eq!(step(t.from, t.on), Ok(t.to), "{:?} on {}", t.from, t.on);
    }
    let refused =
        step(FilingState::Seen, "ack").expect_err("a filing not applied is never acknowledged");
    assert!(refused.contains("Seen"), "{refused}");
}

#[test_id(t42oqr6)]
#[test]
fn t3_an_apply_is_carried_in_flight_and_is_not_applied_acked_or_requested_again_until_it_answers() {
    let world = snap(vec![filing("f1.json"), filing("f2.json")], &[]);
    let (next, acts, _) = decide(&Carry::default(), &world);
    assert_eq!(names(&acts), [FILE]);
    assert!(
        next.applied.is_empty(),
        "nothing is applied before its effect succeeds: {next:?}"
    );
    let back: Carry = serde_json::from_str(&serde_json::to_string(&next).unwrap()).unwrap();
    assert_eq!(back, next);
    let (_, again, _) = decide(&back, &world);
    assert!(
        again.is_empty(),
        "neither the filing in flight nor a second of its class: {:?}",
        names(&again)
    );
}

/// A rig over one filing that stays in the outbox until acknowledged.
fn one_filing() -> TaskRig {
    let mut r = TaskRig::new(1, handler().registration())
        .unwrap()
        .double(OBSERVE, |_| {
            Ok(serde_json::to_string(&snap(vec![filing("f1.json")], &[])).unwrap())
        });
    for e in [APPEND, ACK, "watch.publish"] {
        r = r.double(e, |i| Ok(i.into()));
    }
    r
}

fn boot(r: &mut TaskRig) {
    let (_, stream, kind) = IntakeFilings::boot();
    r.tick(stream, kind).unwrap();
}

fn asked(r: &TaskRig, effect: &str) -> usize {
    r.requested().iter().filter(|q| q.name == effect).count()
}

fn published(r: &TaskRig, text: &str) -> bool {
    r.requested().iter().any(|q| {
        q.name == "watch.publish"
            && q.input.contains("filings-collect: ALARM h/f1.json")
            && q.input.contains(text)
    })
}

#[test_id(thrs81p)]
#[test]
fn a_failed_apply_leaves_the_filing_unacked_alarms_with_the_failure_and_is_applied_again() {
    let mut r = one_filing().double(FILE, |_| Err("store said no".into()));
    boot(&mut r);
    running(&r);
    assert_eq!(asked(&r, FILE), 1);
    assert!(published(&r, "store said no"), "{:?}", r.requested());
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        asked(&r, ACK),
        0,
        "a filing that was not applied stays in the outbox"
    );
    assert_eq!(asked(&r, FILE), 2, "the next tick applies it again");
}

#[test_id(tfchvph)]
#[test]
fn a_timed_out_apply_leaves_the_filing_unacked_alarms_and_is_applied_again() {
    let mut r = one_filing().hanging(FILE);
    boot(&mut r);
    running(&r);
    assert_eq!(asked(&r, FILE), 1);
    r.advance(CADENCE_MS / 2).unwrap();
    assert!(published(&r, "timed out"), "{:?}", r.requested());
    r.advance(CADENCE_MS / 2).unwrap();
    assert_eq!(
        asked(&r, ACK),
        0,
        "a filing that was not applied stays in the outbox"
    );
    assert_eq!(asked(&r, FILE), 2, "the next tick applies it again");
}

#[test_id(tw5j95x)]
#[test]
fn a_filing_is_acknowledged_on_the_tick_after_its_file_or_append_succeeds() {
    let mut r = one_filing().double(FILE, |_| Ok(r#"{"key":"h/bug","id":"sp-9"}"#.into()));
    boot(&mut r);
    assert_eq!((asked(&r, FILE), asked(&r, ACK)), (1, 0));
    r.advance(CADENCE_MS).unwrap();
    assert_eq!((asked(&r, FILE), asked(&r, ACK)), (1, 1));

    let calls = AtomicU64::new(0);
    let mut r = one_filing().double(OBSERVE, move |_| {
        let name = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            "f1.json"
        } else {
            "f2.json"
        };
        Ok(serde_json::to_string(&snap(vec![filing(name)], &[("sp-9", true)])).unwrap())
    });
    r = r.double(FILE, |_| Ok(r#"{"key":"h/bug","id":"sp-9"}"#.into()));
    boot(&mut r);
    r.advance(CADENCE_MS * 2).unwrap();
    assert_eq!(
        (asked(&r, APPEND), asked(&r, ACK)),
        (1, 1),
        "{:?}",
        r.requested()
    );
}

#[test_id(t4xlow0)]
#[test]
fn a_halted_apply_is_held_once_however_many_ticks_pass_and_is_applied_on_resume() {
    let mut r = one_filing().double(FILE, |_| Ok(r#"{"key":"h/bug","id":"sp-9"}"#.into()));
    r.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, ""))
        .unwrap();
    boot(&mut r);
    r.advance(CADENCE_MS * 3).unwrap();
    let held = r
        .journaled()
        .iter()
        .filter(|e| e.kind.tag == EFFECT_HELD && e.kind.body.contains(FILE))
        .count();
    assert_eq!((held, asked(&r, FILE), asked(&r, ACK)), (1, 0, 0));
    r.deliver(HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
        .unwrap();
    assert_eq!(asked(&r, FILE), 1);
    r.advance(CADENCE_MS).unwrap();
    assert_eq!((asked(&r, FILE), asked(&r, ACK)), (1, 1));
}

#[test_id(t8whcur)]
#[test]
fn an_apply_shadowed_while_observing_is_requested_once_the_task_acts() {
    let observing = IntakeFilings {
        observing: true,
        ..handler()
    };
    let mut r = TaskRig::new(
        1,
        observing.registration().with_mode(runtime::Mode::Observe),
    )
    .unwrap()
    .double(OBSERVE, |_| {
        Ok(serde_json::to_string(&snap(vec![filing("f1.json")], &[])).unwrap())
    })
    .double(FILE, |_| Err("no".into()))
    .double("watch.publish", |i| Ok(i.into()));
    boot(&mut r);
    assert_eq!(
        asked(&r, FILE),
        0,
        "an observing task only shadows its writes"
    );
    r.reopen(handler().registration()).unwrap();
    boot(&mut r);
    assert_eq!(asked(&r, FILE), 1, "{:?}", r.requested());
}

#[test_id(tfzaa6i)]
#[test]
fn t4_every_effect_has_a_real_runner_and_a_sim_double() {
    let row = f::TASKS
        .iter()
        .find(|t| t.name == NAME)
        .expect("the row is ported");
    assert_eq!(
        row.effects, EFFECTS,
        "the row declares the module's effects"
    );
    let real: Vec<&str> = tasks::routes().keys().copied().collect();
    let doubles = sim::doubles::service().names();
    let sim: Vec<&str> = doubles.iter().map(String::as_str).collect();
    assert!(
        effects_runnable(&[BOGUS], &real, &sim).is_err(),
        "the planted {BOGUS} must be refused"
    );
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

#[test_id(tlgvmil)]
#[test]
fn t4_the_module_launches_no_process() {
    for l in LAUNCHERS {
        assert_eq!(
            launcher(&format!("{l}(\"x\")")),
            Some(*l),
            "the scan must see {l}"
        );
    }
    assert_eq!(launcher(MODULE), None);
}

#[test_id(tnv7d02)]
#[test]
fn t5_parity_an_applied_filing_is_never_applied_twice() {
    let carry = Carry {
        applied: ["h/f1.json".to_string()].into(),
        ..Carry::default()
    };
    let (_, acts, _) = decide(&carry, &snap(vec![filing("f1.json")], &[]));
    assert_eq!(names(&acts), [ACK], "only acknowledged");
}

#[test_id(thmamq9)]
#[test]
fn t5_parity_a_closed_bead_gets_a_new_bead_and_an_open_one_an_append() {
    let carry = Carry {
        beads: [("h/bug".to_string(), "sp-1".to_string())].into(),
        ..Carry::default()
    };
    let (_, acts, _) = decide(&carry, &snap(vec![filing("f2.json")], &[("sp-1", false)]));
    assert_eq!(names(&acts), [FILE]);
    assert!(
        acts[0].input.contains("Collected from h: f2.json"),
        "{}",
        acts[0].input
    );
    let (_, acts, _) = decide(&carry, &snap(vec![filing("f2.json")], &[("sp-1", true)]));
    assert_eq!(names(&acts), [APPEND]);
}

fn unparsable(name: &str) -> Outboxed {
    Outboxed {
        name: name.into(),
        filing: Err("not json".into()),
    }
}

/// One alarm raised, one filing applied and its bead recorded; the outbox then gains a second filing of the same class.
fn applied_and_alarmed() -> TaskRig {
    let calls = AtomicU64::new(0);
    let world = move |_: &str| {
        let outbox = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![unparsable("f0.json"), filing("f1.json")]
        } else {
            vec![unparsable("f0.json"), filing("f1.json"), filing("f2.json")]
        };
        Ok(serde_json::to_string(&snap(outbox, &[("sp-9", true)])).unwrap())
    };
    let mut r = TaskRig::new(1, handler().registration())
        .unwrap()
        .double(OBSERVE, world)
        .double(FILE, |_| Ok(r#"{"key":"h/bug","id":"sp-9"}"#.into()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, FILE].contains(e)) {
        r = r.double(e, |i| Ok(i.into()));
    }
    let (_, stream, kind) = IntakeFilings::boot();
    r.tick(stream, kind).unwrap();
    r
}

#[test_id(tsmz8cw)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&applied_and_alarmed(), NAME);
    for k in ["beads/h/bug", "applied", "alarmed"] {
        assert!(rows.iter().any(|r| r == k), "{k} missing from {rows:?}");
    }
}

#[test_id(trmz1tp)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        applied_and_alarmed,
        || handler().registration(),
        STREAM,
        runtime::event::EventKind::new(TICK, ""),
    );
}
