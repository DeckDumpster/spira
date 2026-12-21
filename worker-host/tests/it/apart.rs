// An observe answers while the registered attempts' executors do not: their answers are held until
// the test releases them, and reply deadlines are judged on a clock that stands still.

use std::sync::Arc;

use serde_json::Value;

use deciders::sentinel_call as sc;
use runtime::host::EffectRunner;
use runtime::ports::VirtualClock;
use runtime::EffectSpec;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;

use crate::attempts::{held_open, rig, Rig, OTHER_SLOT, SLOT};
use crate::{hour_staged, Program, Stage, PROGRAM};

const THIRD_SLOT: &str = "spira-dwarf-builder-3.service";
const SLOTS: [&str; 3] = [SLOT, OTHER_SLOT, THIRD_SLOT];
const WATCHES: usize = 12;
const ELIGIBLE: &str = "sp-eligible";

fn claim_view() -> String {
    let row =
        serde_json::json!({ "bead_id": ELIGIBLE, "state": "READY", "holds": [], "tip": null });
    let item = serde_json::json!({
        "id": ELIGIBLE, "title": ELIGIBLE, "priority": 2, "issue_type": "task",
        "labels": ["spira", "plan", "repo:spira"], "dependencies": []
    });
    serde_json::json!({ "rev": 9, "cannot_tell": 0, "beads": [
        { "bead_id": ELIGIBLE, "verdict": "claimable", "blocker": null,
          "runes": ["builder"], "row": row, "content": item }
    ] })
    .to_string()
}

/// A release holding the store client, which the claim reads run.
fn release_of(rig: &Rig) -> String {
    let release = rig.root.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("spira-lc"), release.join("bin/spira-lc")).unwrap();
    release.to_string_lossy().into_owned()
}

/// The program's config text registering the rig's executor.
fn executors(rig: &Rig) -> String {
    format!(
        "\n{}",
        std::fs::read_to_string(rig.root.join("executors.toml")).unwrap()
    )
}

fn program_env(rig: &Rig, config: &str) -> Vec<(&'static str, String)> {
    let toml = spira_config::process::fixture_toml(
        rig.root.path(),
        &[
            ("SPIRA_RUN", &rig.root.join("run").to_string_lossy()),
            ("SPIRA_LC_SOCKET", &rig.store.socket().to_string_lossy()),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_RUNES_DIR", &runes_dir()),
        ],
    );
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str(config);
    std::fs::write(&toml, text).unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    vec![
        ("SPIRA_RELEASE", release_of(rig)),
        (
            spira_config::vtime::VAR,
            spira_config::vtime::wall_epoch().to_string(),
        ),
        (
            spira_config::process::TOML_ENV,
            toml.to_string_lossy().into_owned(),
        ),
        ("SPIRA_HOME", home.to_string_lossy().into_owned()),
        ("PATH", std::env::var("PATH").unwrap_or_default()),
    ]
}

fn standing_effects(rig: &Rig) -> Effects {
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let effects = declared
        .into_iter()
        .find(|d| d.program == PROGRAM)
        .map(|d| d.effects)
        .unwrap_or_default();
    let env = program_env(rig, &executors(rig));
    let programs = Hosted::new([PROGRAM.to_string()], Arc::new(Program { env, up: true }))
        .on_virtual_clock(VirtualClock::new(0))
        .running(PROGRAM, effects);
    Effects {
        world: task_kernel::world::World {
            lc_socket: rig.store.socket().to_path_buf(),
            run_dir: rig.root.join("run"),
            ..Default::default()
        },
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    }
}

fn pinned() -> Value {
    serde_json::json!({ "SPIRA_RUNES": "builder" })
}

fn runes_dir() -> String {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    home.join("runes").to_string_lossy().into_owned()
}

fn observe(effects: &Effects) -> Result<sc::Snapshot, String> {
    let input = serde_json::json!({ "claimable": claim_view(), "pinned": pinned() }).to_string();
    let spec = EffectSpec::keyed(sc::OBSERVE, sc::OBSERVE, input, sc::OBSERVE_DEADLINE_MS);
    effects
        .run(sc::OBSERVE, &spec)
        .and_then(|said| serde_json::from_str(&said).map_err(|e| e.to_string()))
}

fn hung_attempts(rig: &Rig, slots: &[&str], state: &str) -> Vec<String> {
    rig.adapter_says("held");
    slots.iter().map(|s| rig.on_executor(s, state)).collect()
}

/// Waits on the store's watch, after each `kick`, until `ready` holds of every attempt.
fn until(rig: &Rig, ids: &[String], kick: &dyn Fn(), ready: impl Fn(&Value) -> bool) {
    let mut from = u64::MAX.to_string();
    for _ in 0..WATCHES {
        kick();
        if ids.iter().all(|id| ready(&rig.show(id))) {
            return;
        }
        let (code, said) = rig.lc(&[
            "watch",
            "lifecycle/",
            "--from-rev",
            &from,
            "--wait-ms",
            "10000",
        ]);
        assert_eq!(code, 0, "{said}");
        let said: Value = serde_json::from_str(&said).unwrap_or(Value::Null);
        if let Some(next) = said["future_rev"]["head"]
            .as_u64()
            .or_else(|| said["through"].as_u64())
        {
            from = next.to_string();
        }
    }
    panic!(
        "the attempts were not ready: {:?}",
        ids.iter().map(|i| rig.show(i)).collect::<Vec<_>>()
    );
}

fn asked(effects: &Effects) {
    observe(effects).expect("the observe answers");
}

fn is_awaiting(shown: &Value) -> bool {
    shown["awaiting_why"].is_string()
}

fn observed_with_open_attempts(count: usize, state: &str) -> (Rig, Effects, Vec<String>) {
    let rig = rig();
    let ids = hung_attempts(&rig, &SLOTS[..count], state);
    let effects = standing_effects(&rig);
    let snap = observe(&effects).expect("the observe answers");
    assert_eq!(snap.world, sc::World::Running);
    assert_eq!(
        snap.ready_by_rune.get("builder"),
        Some(&Some(1)),
        "the eligible bead is read: {:?}",
        snap.ready_by_rune
    );
    release_unanswered(&rig, &ids);
    (rig, effects, ids)
}

/// Releases the executor's answers, none of which has reached the program yet.
fn release_unanswered(rig: &Rig, ids: &[String]) {
    for id in ids {
        let shown = rig.show(id);
        assert!(!is_awaiting(&shown), "{shown}");
    }
    rig.release();
}

fn held_in(rig: &Rig, ids: &[String], state: &str) {
    for id in ids {
        let shown = held_open(rig, id, state);
        assert_eq!(shown["executor"], "far");
        assert!(is_awaiting(&shown), "{shown}");
    }
}

#[test_id(tn3v7qd)]
#[test]
fn an_observe_with_one_unreachable_running_attempt_answers_and_leaves_it_open_and_holding_its_slot()
{
    let (rig, _effects, ids) = observed_with_open_attempts(1, "RUNNING");
    until(&rig, &ids, &|| (), is_awaiting);
    held_in(&rig, &ids, "RUNNING");
}

#[test_id(tk8bz4m)]
#[test]
fn an_observe_with_two_and_with_three_unreachable_running_attempts_answers_and_leaves_each_open() {
    for count in [2, 3] {
        let (rig, _effects, ids) = observed_with_open_attempts(count, "RUNNING");
        until(&rig, &ids, &|| (), is_awaiting);
        held_in(&rig, &ids, "RUNNING");
    }
}

#[test_id(tw6hc1x)]
#[test]
fn an_observe_with_an_unreachable_cancelling_attempt_answers_and_the_attempt_stays_cancelling() {
    let rig = rig();
    rig.flag("hang-stop");
    let ids = hung_attempts(&rig, &SLOTS[..1], "CANCELLING");
    let effects = standing_effects(&rig);
    observe(&effects).expect("the observe answers");
    release_unanswered(&rig, &ids);
    until(&rig, &ids, &|| (), is_awaiting);
    held_in(&rig, &ids, "CANCELLING");
}

#[test_id(tr2yp9e)]
#[test]
fn when_the_executor_later_confirms_each_attempt_settles_once_and_its_slot_is_free() {
    let (rig, effects, ids) = observed_with_open_attempts(2, "RUNNING");
    until(&rig, &ids, &|| (), is_awaiting);
    held_in(&rig, &ids, "RUNNING");
    rig.adapter_says("ended");
    until(&rig, &ids, &|| asked(&effects), |shown| {
        shown["holds_slot"] == false
    });
    for id in &ids {
        let shown = rig.show(id);
        assert_eq!(shown["state"], "FAILED", "{shown}");
        let settled = shown.to_string();
        assert_eq!(
            settled
                .matches("executor far confirmed the invocation ended")
                .count(),
            1,
            "{settled}"
        );
    }
    assert!(rig.reserve_result(SLOT).is_ok());
}

struct Claims;

impl runtime::facts::FactSource for Claims {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts {
            reads: [(sc::CLAIMABLE.to_string(), claim_view())].into(),
            ..decider::Facts::default()
        })
    }
}

#[test_id(tp4sg8j)]
#[test]
fn a_scheduler_pass_claims_the_eligible_bead_while_two_unreachable_attempts_stay_fenced() {
    let rig = rig();
    let ids = hung_attempts(&rig, &SLOTS[..2], "RUNNING");
    let run = rig.root.join("run");
    let wait = || {
        release_unanswered(&rig, &ids);
        until(&rig, &ids, &|| (), is_awaiting);
    };
    let stage = Stage {
        store: Some(&rig.store),
        config: executors(&rig),
        before_end: Some(&wait),
        env: vec![("SPIRA_RELEASE", release_of(&rig))],
        scheduler: vec![("SPIRA_RUNES", "builder")],
    };
    let runes = runes_dir();
    let said = hour_staged(
        sc::NAME,
        true,
        &run,
        &[("SPIRA_RUNES_DIR", &runes)],
        Arc::new(Claims),
        Box::new(|_| None),
        &stage,
    );
    let observed = said.iter().find(|(n, _)| n == sc::OBSERVE);
    assert!(observed.is_some_and(|(_, r)| r.is_ok()), "{said:#?}");
    assert!(said.iter().any(|(n, _)| n == sc::UNIT_START), "{said:#?}");
    held_in(&rig, &ids, "RUNNING");
}

#[test_id(tg5nv3c)]
#[test]
fn a_pass_started_while_one_runs_is_declined_and_the_running_one_leaves_the_attempt_fenced() {
    let rig = rig();
    let ids = hung_attempts(&rig, &SLOTS[..1], "RUNNING");
    let units = || -> Arc<dyn runtime::units::Units> {
        Arc::new(runtime::units::ScriptedUnits::new(Arc::new(
            runtime::ports::VirtualClock::new(0),
        )))
    };
    let start = || {
        worker_host::attempts::reconcile_apart(
            Arc::new(worker_host::attempts::LcAttempts::socket(
                rig.store.socket(),
            )),
            units(),
            rig.adapters("executors.toml"),
            0,
        )
    };
    assert!(start(), "the first start runs a pass");
    assert!(!start(), "a start while a pass runs is declined");
    release_unanswered(&rig, &ids);
    until(&rig, &ids, &|| (), is_awaiting);
    held_in(&rig, &ids, "RUNNING");
}

#[test_id(tl9fa2u)]
#[test]
fn a_local_attempt_whose_unit_is_gone_is_settled_before_the_observe_answers() {
    let rig = rig();
    let id = rig.reserve(SLOT);
    rig.ok(&["start-attempt", &id]);
    rig.ok(&["run-attempt", &id]);
    let effects = standing_effects(&rig);
    observe(&effects).expect("the observe answers");
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "FAILED", "{shown}");
    assert_eq!(shown["holds_slot"], false, "{shown}");
}
