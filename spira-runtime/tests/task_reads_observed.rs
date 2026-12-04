//! Every task row that declares its store reads is held to them before it lands: its effects that
//! look at the store run against spira-lc's request door over an in-memory store, which records
//! each task's read prefixes as the served door does, and what was recorded is compared with the
//! row by the comparison the field's wake audit makes (`World::undeclared_in`).
//!
//! Its own test target: the config door names one lifecycle socket for the whole process.

#[macro_use]
extern crate spira_test_id;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;
use spira_runtime::tasks::{self, Reads, Task};
use spira_runtime::watchers::wake_audit::Undeclared;
use spira_runtime::{settings::Settings, Effects};

/// An effect that looks at the world and changes nothing: the ones that run against the door.
fn looks(effect: &str) -> bool {
    [".observe", ".look", ".reads"].iter().any(|s| effect.ends_with(s))
}

/// Looks that are not run: each would ask GitHub through the forge.
const NOT_RUN: &[(&str, &str)] = &[
    ("pr-notify.observe", "asks GitHub for each open pull request"),
    ("publish.observe", "asks GitHub for the open pull requests"),
    ("queue.step.observe", "asks GitHub for the open pull requests"),
    ("landing.observe", "asks GitHub for the open pull requests"),
    ("batcher.forge.observe", "asks GitHub for the open pull requests"),
    ("intake.gh.observe", "asks GitHub for issues"),
];

/// A look that ran and failed before it finished its reads, by a fragment of its error.
const UNREACHED: &[(&str, &str, &str)] = &[
    ("asks.observe", "plan is not served", "its plan verb is not served by the door"),
    ("bead-sweep.observe", "composed verb", "reads the content store, which the door does not hold"),
    ("asks.verify.observe", "composed verb", "reads the content store, which the door does not hold"),
    ("asks.moot.observe", "composed verb", "reads the content store, which the door does not hold"),
    ("reconcile.content.observe", "composed verb", "its second pass reads the content store, which the door does not hold"),
    ("reconciler.observe", "no reconciler configured", "needs the reconciler's host, which the rig does not build"),
    ("sift.observe", "spira_landref", "reads each repository's land ref, and the fixture holds no repository"),
    ("batcher.local.observe", "tsd-write", "launches a release binary, which a unit test does not"),
    ("hel.reap_terminal.observe", "cannot read", "reads a worktree directory the fixture does not hold"),
    ("watch.mend.observe", "cannot resolve spira-lc", "launches a release binary, which a unit test does not"),
    ("watch.refusals.observe", "cannot resolve spira-lc", "launches a release binary, which a unit test does not"),
    ("watch.runtime.observe", "cannot resolve spira-lc", "launches a release binary, which a unit test does not"),
    ("watch.tower.observe", "cannot resolve spira-lc", "launches a release binary, which a unit test does not"),
    ("trigger.mimir.observe", "cannot resolve spira-lc", "launches a release binary, which a unit test does not"),
    ("incident.settle.observe", "content list", "its content list is not served by the door"),
    ("sweep.export_beads.observe", "content list", "its content list is not served by the door"),
];

/// Declaring rows whose runs record no read: their calls reach the door under no task, or by a verb the door does not record, so
/// the field audit cannot see them either. A row here that records one fails the test, and one that records none and is not here does too.
const SILENT: &[&str] = &[
    "pr-notify", "asks", "design-asks", "readiness-dependents", "reconciler",
    "sentinel-call", "sift", "batcher.local", "batcher.forge", "queue.step", "publish", "landing", "reconcile.section", "reconcile.content", "reconcile.goodput",
    "reconcile.heimdall", "asks.verify", "incident.alarms", "hel.sweep", "hel.reap_terminal", "roundvm.section", "mail.tidy", "asks.moot", "broker.exec", "watch.mend",
    "watch.refusals", "watch.runtime", "watch.tower", "watch.throughput", "intake.gh", "intake.gh_closeout", "incident.file", "trigger.warden", "trigger.mimir",
    "intake.filings", "intake.kit_bump", "cockpit-tier-60s", "cockpit-tier-600s",
];

/// The rows as they were declared before the audit named their reads, and what each was missing.
const BEFORE: &[(&str, &[&str])] = &[
    ("cockpit-tier-60s", &["deliveries/"]),
    ("intake.gh_closeout", &["deliveries/", "lifecycle/", "locks/lifecycle/", "readiness/"]),
    ("skuld-drafts", &["locks/lifecycle/"]),
];

/// A pair the audit named that the run does not reach.
const NOT_DRIVEN: &[(&str, &str, &str)] = &[
    ("cockpit-tier-60s", "deliveries/", "its probes recorded no read through the door"),
    ("intake.gh_closeout", "deliveries/", "the drain that reads it asks GitHub through the forge"),
    ("intake.gh_closeout", "lifecycle/", "the drain that reads it asks GitHub through the forge"),
    ("intake.gh_closeout", "locks/lifecycle/", "the drain that reads it asks GitHub through the forge"),
    ("intake.gh_closeout", "readiness/", "the drain that reads it asks GitHub through the forge"),
];

type Ran = Arc<Mutex<Vec<(String, Result<(), String>)>>>;

#[derive(Default)]
struct Drove {
    rows: usize,
    ran: usize,
    unreached: Vec<String>,
    unexplained: Vec<String>,
    doubled: BTreeSet<String>,
    matched: BTreeSet<(String, String)>,
    not_run: Vec<String>,
}

/// Beads in three states, made after a row's first look so that the looks after it find something changed.
fn seed(sock: &std::path::Path, row: usize) {
    let lc = |argv: &[&str]| runtime::socket::lc_call(sock, argv).unwrap_or_else(|e| panic!("seed {argv:?}: {e}"));
    let (a, b, c) = (format!("sp-r{row}a"), format!("sp-r{row}b"), format!("sp-r{row}c"));
    lc(&["create-bead", &a, "--repo", "spira", "--ready"]);
    lc(&["event", "bead", &a, "--expect", "READY", "--version", "0", "--actor", "t", "--kind", r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#]);
    lc(&["event", "bead", &a, "--expect", "WORKING", "--version", "1", "--actor", "t", "--kind", r#"{"Submit":{"tip":"0123456789abcdef0123456789abcdef01234567"}}"#]);
    lc(&["create-bead", &b, "--repo", "spira", "--ready"]);
    lc(&["event", "bead", &b, "--expect", "READY", "--version", "0", "--actor", "t", "--kind", r#"{"Claim":{"holder":"dwarf-2","lease_until":1767229200}}"#]);
    lc(&["create-bead", &c, "--repo", "spira"]);
}

fn drive(row: &'static Task, index: usize, settings: &Settings, effects: &Arc<Effects>, sock: &std::path::Path, out: &mut Drove) {
    let ran: Ran = Arc::default();
    let mut rig = TaskRig::new(1, (row.build)(settings)).unwrap();
    for effect in row.effects {
        let (effects, ran, name) = (effects.clone(), ran.clone(), effect.to_string());
        let runner = row.runners.iter().find(|r| r.0 == *effect).map(|r| r.1).filter(|_| looks(effect) && !NOT_RUN.iter().any(|n| n.0 == *effect));
        rig = rig.double(effect, move |input| {
            let Some(run) = runner else { return Ok(String::new()) };
            let spec = runtime::EffectSpec::keyed(name.clone(), name.clone(), input, 5_000);
            let result = spira_store::lc_call::as_task(row.name, || run(&effects, &name, &spec));
            ran.lock().unwrap().push((name.clone(), result.clone().map(|_| ())));
            result
        });
    }
    let (_, stream, kind) = (row.boot)();
    rig.tick(stream, kind).unwrap();
    let gap = (row.cadence_ms)(settings);
    for round in 0..3 {
        if round == 1 {
            seed(sock, index);
        }
        rig.advance(gap + 1).unwrap();
    }
    out.rows += 1;
    for q in rig.requested() {
        if !runnable(row, &q.name) {
            out.doubled.insert(format!("{}: {}", row.name, q.name));
        }
    }
    for (name, result) in ran.lock().unwrap().iter() {
        out.ran += 1;
        if let Err(why) = result {
            match UNREACHED.iter().find(|u| u.0 == name && why.contains(u.1)) {
                Some(u) => {
                    out.matched.insert((u.0.to_string(), u.1.to_string()));
                    out.unreached.push(format!("{name}: {}", u.2));
                }
                None => out.unexplained.push(format!("{name}: {why}")),
            }
        }
    }
    for effect in row.effects {
        if let Some(n) = NOT_RUN.iter().find(|n| n.0 == *effect) {
            out.not_run.push(format!("{effect}: {}", n.1));
        }
    }
}

fn runnable(row: &Task, effect: &str) -> bool {
    row.runners.iter().any(|r| r.0 == effect) && looks(effect) && !NOT_RUN.iter().any(|n| n.0 == effect)
}

fn declaring() -> impl Iterator<Item = &'static Task> {
    tasks::all().filter(|t| !matches!(t.reads, Reads::None | Reads::Undeclarable(_)))
}

fn undeclared(settings: &Settings, read: &BTreeMap<String, Vec<String>>, rows: &[Task]) -> Vec<(String, String)> {
    let said = settings.world.undeclared_in(read, rows.iter()).unwrap();
    serde_json::from_str::<Vec<Undeclared>>(&said).unwrap().into_iter().map(|u| (u.task, u.prefix)).collect()
}

fn plant(e: &Effects, _: &str, _: &runtime::EffectSpec) -> Result<String, String> {
    spira_store::lc_call::LcClient::socket(&e.world.lc_socket).call(&["history", "sp-r0a"]).map(|r| r.out).map_err(|e| format!("{e:?}"))
}

fn before(row: &Task) -> Task {
    let missing = BEFORE.iter().find(|b| b.0 == row.name).map(|b| b.1).unwrap();
    let declared: Vec<&'static str> = row.reads.declared().into_iter().filter(|p| !missing.contains(p)).collect();
    let only: &'static [&'static str] = Box::leak(declared.into_boxed_slice());
    Task { reads: Reads::Only(only), ..*row }
}

fn pairs(found: &[(String, String)]) -> String {
    found.iter().map(|(t, p)| format!("{t} {p}")).collect::<Vec<_>>().join(", ")
}

#[test_id(tkfuiq1)]
#[test]
fn every_row_declares_the_store_prefixes_its_looks_record_and_a_narrower_row_is_named() {
    let dir = testkit::TempDir::new("task-reads-observed");
    let sock = dir.path().join("lc.sock");
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(&dir, &[("SPIRA_LC_SOCKET", sock.to_str().unwrap()), ("SPIRA_RUN", run.to_str().unwrap())]);
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let door = spira_lc::door::MemoryDoor::serve(&sock).unwrap();
    let mut settings = spira_runtime::fixture::fixture();
    settings.world.lc_socket = sock.clone();
    let units = Arc::new(runtime::units::ScriptedUnits::new(Arc::new(runtime::ports::WallClock)));
    let effects = Arc::new(Effects { world: settings.world.clone(), units: Some(units), ..Effects::default() });
    let mut out = Drove::default();
    for (index, row) in declaring().enumerate() {
        drive(row, index, &settings, &effects, &sock, &mut out);
    }
    let read = door.task_reads().unwrap();
    let all: Vec<Task> = tasks::all().copied().collect();
    let silent: Vec<&str> = declaring().map(|t| t.name).filter(|n| !read.contains_key(*n)).collect();
    let driven = declaring().filter(|t| t.effects.iter().any(|e| runnable(t, e))).count();
    eprintln!(
        "task-reads: {} rows declare their reads; {driven} have a look run against the door ({} runs, {} of them stopped short and each is named below); {} effects of theirs were answered by a double and not run; {} rows recorded reads\n  stopped short: {:?}\n  not run: {:?}\n  rows whose runs recorded no read: {silent:?}\n  answered by a double: {:?}",
        out.rows, out.ran, out.unreached.len(), out.doubled.len(), read.len(), out.unreached.iter().collect::<BTreeSet<_>>(), out.not_run, out.doubled,
    );

    assert!(out.unexplained.is_empty(), "a look stopped short with no reason named in UNREACHED: {:#?}", out.unexplained);
    let stale: Vec<_> = UNREACHED.iter().filter(|u| !out.matched.contains(&(u.0.to_string(), u.1.to_string()))).collect();
    assert!(stale.is_empty(), "UNREACHED names a stop that did not happen: {stale:?}");
    assert_eq!(out.rows, declaring().count(), "every declaring row was driven");
    assert!(read.len() >= 13, "rows that recorded reads fell to {}: a call is reaching the door under no task again", read.len());
    assert!(out.ran >= driven, "each row with a look ran it at least once: {} runs, {driven} rows", out.ran);
    let unnamed: Vec<&&str> = silent.iter().filter(|n| !SILENT.contains(n)).collect();
    assert!(unnamed.is_empty(), "rows whose runs record no read, and SILENT does not name them: {unnamed:?}");
    let recorded_after_all: Vec<&&str> = SILENT.iter().filter(|n| read.contains_key(**n)).collect();
    assert!(recorded_after_all.is_empty(), "SILENT names rows that record reads: {recorded_after_all:?}");
    let found = undeclared(&settings, &read, &all);
    assert!(found.is_empty(), "read and not declared by the row: {}", pairs(&found));

    let row = *tasks::all().find(|t| t.name == "hel.reap_stale").unwrap();
    let narrower = Task { reads: Reads::Only(&["lifecycle/", "planning/"]), ..row };
    let named = undeclared(&settings, &read, &[narrower]);
    assert!(named.contains(&("hel.reap_stale".to_string(), "readiness/".to_string())), "control: a row that reads past its declaration is named: {named:?}");
    let as_looks = Task { reads: Reads::Looks { wakes: &["lifecycle/", "planning/"], looks: &["readiness/", "locks/lifecycle/"] }, ..row };
    assert_eq!(undeclared(&settings, &read, &[as_looks]), [], "control: a prefix declared as a look is not named");

    let groom = *tasks::all().find(|t| t.name == "trigger.groom").unwrap();
    let planted: &'static Task = Box::leak(Box::new(Task { runners: &[("trigger.groom.observe", plant)], ..groom }));
    drive(planted, declaring().count(), &settings, &effects, &sock, &mut Drove::default());
    let after = door.task_reads().unwrap();
    let named = undeclared(&settings, &after, &[*planted]);
    assert!(named.contains(&("trigger.groom".to_string(), "history/".to_string())), "control: an effect added to a row that reads an undeclared prefix is run, recorded and named: {named:?}");
    let declared = Task { reads: Reads::Looks { wakes: &["planning/", "lifecycle/"], looks: &["readiness/", "locks/lifecycle/", "history/"] }, ..*planted };
    assert_eq!(undeclared(&settings, &after, &[declared]), [], "control: the same read declared as a look is not named");

    let mut reached = vec![];
    for (name, missing) in BEFORE {
        let was = before(tasks::all().find(|t| t.name == *name).unwrap());
        let found = undeclared(&settings, &read, &[was]);
        for prefix in *missing {
            let pair = (name.to_string(), prefix.to_string());
            let said = found.contains(&pair);
            let listed = NOT_DRIVEN.iter().find(|n| n.0 == *name && n.1 == *prefix);
            assert!(said != listed.is_some(), "{name} {prefix}: {}", if said { "named, and also listed as not driven" } else { "neither named nor listed as not driven" });
            if said {
                reached.push(pair);
            }
        }
    }
    eprintln!("control: of the {} pairs the audit named, the run names {} ({}) and lists {} as not driven", BEFORE.iter().map(|b| b.1.len()).sum::<usize>(), reached.len(), pairs(&reached), NOT_DRIVEN.len());
    assert!(!reached.is_empty(), "control: the run names none of the pairs the audit named");
}
