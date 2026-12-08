//! `deploy.verdict` gives a verdict when a push or check delivery wakes it or when the give-up time it
//! armed falls due, and reads the forge at no other time: a stub forge that answers by the clock, scripted
//! `forge.changed` deliveries and virtual time, through the real engine and host.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink};
use spira_runtime::open_engine;
use spira_runtime::settings::fixture;
use spira_runtime::watchers::deploy_verdict::{
    self as dv, Carry, DeployRun, RepoObs, Run, Snapshot,
};

const NOW: u64 = 1_794_294_300_000;
const REPO: &str = "acme/widgets";
const OLD: &str = "bdab763500000000";
const NEW: &str = "70bf904e00000000";
const PUSH_AT: u64 = NOW + 60_000;
const RUN_DONE_AT: u64 = PUSH_AT + 2_000;
const CHECK_AT: u64 = RUN_DONE_AT + 500;
const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Copy)]
enum Scene {
    /// The tip moves at `PUSH_AT`; its deploy run completes green at `RUN_DONE_AT`.
    Green,
    /// The same, red.
    Red,
    /// The tip moves and its deploy run never completes.
    Never,
    /// The home repository: a red acceptance run from `RUN_DONE_AT`, and a later green one from `GREEN_AT`.
    Home,
}

const GREEN_AT: u64 = RUN_DONE_AT + 3_600_000;
/// What the fixture gives `SPIRA_PR_DEPLOY_GIVEUP`, in ms, and the moment after it a commit queued at `PUSH_AT` is given up on.
fn giveup_due() -> u64 {
    PUSH_AT + fixture().deploy_verdict.deploy_giveup_secs * 1000 + 1_000
}

struct Forge {
    clock: VirtualClock,
    scene: Scene,
    asked: Mutex<Vec<(u64, String, String)>>,
}

impl Forge {
    fn asked(&self, effect: &str) -> Vec<(u64, String)> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n, _)| n == effect)
            .map(|(at, _, input)| (*at, input.clone()))
            .collect()
    }

    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked(effect).into_iter().map(|(at, _)| at).collect()
    }
}

fn run(id: u64, conclusion: &str, lines: &[&str]) -> DeployRun {
    DeployRun::Completed(Run {
        id,
        conclusion: conclusion.into(),
        secs: 61,
        url: "http://run".into(),
        sha: NEW.into(),
        failed: lines.iter().map(|l| l.to_string()).collect(),
        ..Run::default()
    })
}

impl EffectRunner for Forge {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked
            .lock()
            .unwrap()
            .push((now, spec.name.clone(), spec.input.clone()));
        if spec.name != dv::OBSERVE {
            return Ok(String::new());
        }
        let moved = now >= PUSH_AT;
        let obs = match self.scene {
            Scene::Home => {
                let acceptance = if now >= GREEN_AT {
                    run(6, "success", &[])
                } else if now >= RUN_DONE_AT {
                    run(5, "failure", &["FAIL: a", "FAIL: b"])
                } else {
                    DeployRun::NotYet
                };
                RepoObs {
                    slug: "acme/widgets".into(),
                    home: true,
                    acceptance: Some(acceptance),
                    ..RepoObs::default()
                }
            }
            scene => {
                let finished = match scene {
                    Scene::Green if now >= RUN_DONE_AT => run(9, "success", &[]),
                    Scene::Red if now >= RUN_DONE_AT => {
                        run(9, "failure", &["apply-mcp.sh failed (exit 1)"])
                    }
                    _ => DeployRun::NotYet,
                };
                let runs: BTreeMap<String, DeployRun> = if moved {
                    [(NEW.to_string(), finished)].into()
                } else {
                    BTreeMap::new()
                };
                RepoObs {
                    slug: "acme/widgets".into(),
                    tip: Some(if moved { NEW } else { OLD }.into()),
                    runs,
                    ..RepoObs::default()
                }
            }
        };
        Ok(serde_json::to_string(&Snapshot {
            repos: vec![("widgets".into(), obs)],
        })
        .unwrap())
    }
}

fn delivery(id: &str, kind: ForgeKind) -> Submit {
    let c = ForgeChanged {
        repository: REPO.into(),
        kind,
        number: None,
    };
    Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        c.kind(),
    )
}

fn drive(scene: Scene, deliveries: Vec<(u64, Submit)>, until: u64) -> Arc<Forge> {
    let clock = VirtualClock::new(NOW);
    let forge = Arc::new(Forge {
        clock: clock.clone(),
        scene,
        asked: Mutex::new(vec![]),
    });
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(
        &fixture(),
        MemJournal::new(),
        Arc::new(clock.clone()),
        Arc::new(NullMarker),
        Arc::new(NullSink),
        vec![],
        std::time::Duration::from_secs(10),
    )
    .unwrap()
    .with_sweep(3_600_000, changes)
    .with_forge_repos([REPO.to_string()].into());
    spira_runtime::fixture::start_causes(&mut engine, &fixture(), 1);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "forge.script",
            Arc::new(clock.clone()),
            deliveries,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, forge.clone())
        .with_sources(sources)
        .unwrap();
    d.run_until(until).unwrap();
    forge
}

/// `deliveries` after an earlier one, whose look seeds the carry: a start looks at nothing.
fn seeded(deliveries: Vec<(u64, Submit)>) -> Vec<(u64, Submit)> {
    std::iter::once((NOW, delivery("earlier", ForgeKind::Check)))
        .chain(deliveries)
        .collect()
}

fn pushed_then_checked() -> Vec<(u64, Submit)> {
    vec![
        (PUSH_AT, delivery("push", ForgeKind::Push)),
        (CHECK_AT, delivery("check", ForgeKind::Check)),
    ]
}

/// The carry the last look was asked with.
fn last_carry(forge: &Forge) -> Carry {
    serde_json::from_str(&forge.asked(dv::OBSERVE).last().unwrap().1).unwrap()
}

fn published(forge: &Forge) -> Vec<spira_runtime::watch_topics::Change> {
    forge
        .asked("watch.publish")
        .into_iter()
        .filter_map(|(_, input)| serde_json::from_str(&input).ok())
        .filter(|c: &spira_runtime::watch_topics::Change| c.prefix == "watch/deploy-verdict")
        .collect()
}

#[test_id(tcry8w7)]
#[test]
fn a_push_then_a_check_delivery_gives_a_green_deploy_exactly_one_verdict_and_mails_nothing() {
    assert!(
        giveup_due() > CHECK_AT,
        "the check arrives inside the give-up window"
    );
    let forge = drive(Scene::Green, seeded(pushed_then_checked()), NOW + DAY_MS);
    let looks = forge.times(dv::OBSERVE);
    assert_eq!(looks[1..], [PUSH_AT, CHECK_AT, giveup_due()], "after the earlier delivery: the push, the check at its delivery without waiting out the cadence, and the give-up time the push armed");
    let carried = last_carry(&forge);
    assert_eq!(
        (
            carried.repos["widgets"].judged.clone(),
            carried.repos["widgets"].deploys.len()
        ),
        (vec![NEW.to_string()], 0),
        "judged once, queued no more"
    );
    assert!(forge.asked(dv::OPERATOR_NOTE).is_empty() && published(&forge).is_empty());
}

#[test_id(t5wezjl)]
#[test]
fn a_push_then_a_check_delivery_gives_a_red_deploy_one_note_and_a_held_condition() {
    let forge = drive(Scene::Red, seeded(pushed_then_checked()), NOW + DAY_MS);
    let notes = forge.asked(dv::OPERATOR_NOTE);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note: dv::Note = serde_json::from_str(&notes[0].1).unwrap();
    assert_eq!(note.subject, "DEPLOY FAILED [widgets] 70bf904e0");
    let held = published(&forge);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        held[0].set["widgets"].text,
        "DEPLOY FAILED [widgets] 70bf904e0: apply-mcp.sh failed (exit 1) http://run"
    );
    assert!(
        notes[0].0 >= CHECK_AT,
        "the verdict waited for the check delivery"
    );
}

#[test_id(t8qnit9)]
#[test]
fn a_commit_whose_run_never_completes_is_not_live_when_its_armed_give_up_falls_due_with_no_delivery(
) {
    let forge = drive(
        Scene::Never,
        seeded(vec![(PUSH_AT, delivery("push", ForgeKind::Push))]),
        NOW + DAY_MS,
    );
    let notes = forge.asked(dv::OPERATOR_NOTE);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(serde_json::from_str::<dv::Note>(&notes[0].1)
        .unwrap()
        .subject
        .starts_with("NOT LIVE [widgets] 70bf904e0"));
    assert_eq!(
        forge.times(dv::OBSERVE)[1..],
        [PUSH_AT, giveup_due()],
        "after the earlier delivery: the push and the armed time, and nothing between"
    );
    assert!(notes[0].0 >= giveup_due());
}

#[test_id(tbutk1m)]
#[test]
fn a_check_delivery_on_the_home_repository_holds_a_red_acceptance_run_until_a_green_one_clears_it()
{
    let deliveries = vec![
        (CHECK_AT, delivery("red", ForgeKind::Check)),
        (GREEN_AT + 1_000, delivery("green", ForgeKind::Check)),
    ];
    let forge = drive(Scene::Home, seeded(deliveries), NOW + DAY_MS);
    let changes = published(&forge);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(
        changes[0].set["widgets"].text,
        "ACCEPTANCE RED [widgets] 70bf904e0: FAIL: a; FAIL: b http://run"
    );
    assert_eq!(changes[1].clear, ["widgets"]);
    assert!(forge.asked(dv::OPERATOR_NOTE).is_empty());
}

#[test_id(txszw8d)]
#[test]
fn a_start_and_a_day_with_no_delivery_ask_the_forge_nothing() {
    let forge = drive(Scene::Green, vec![], NOW + DAY_MS);
    assert!(forge.times(dv::OBSERVE).is_empty());
}

#[test_id(to5svw6)]
#[test]
fn a_delivery_of_a_kind_it_did_not_declare_or_for_another_repository_wakes_it_not_at_all() {
    let other = ForgeChanged {
        repository: "acme/elsewhere".into(),
        kind: ForgeKind::Push,
        number: None,
    };
    let issue = ForgeChanged {
        repository: REPO.into(),
        kind: ForgeKind::Issue,
        number: Some(3),
    };
    let script = vec![
        (
            PUSH_AT,
            Submit::new(
                &ForgeChanged::submit_id("other"),
                runtime::FORGE_STREAM,
                other.kind(),
            ),
        ),
        (
            PUSH_AT + 1_000,
            Submit::new(
                &ForgeChanged::submit_id("issue"),
                runtime::FORGE_STREAM,
                issue.kind(),
            ),
        ),
    ];
    let forge = drive(Scene::Green, seeded(script), NOW + DAY_MS);
    assert_eq!(
        forge.times(dv::OBSERVE).len(),
        1,
        "only the earlier delivery looks"
    );
}
