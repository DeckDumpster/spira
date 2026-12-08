//! What is said on `persona/<rune>/pass` is what the rows decide from, with no file between them.

use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;
use runtime::units::UNIT_START;
use runtime::{TopicChanged, TOPIC_STREAM};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::f::{persona_ops, trigger_groom, trigger_mimir};
use spira_runtime::tasks::{self, Task};

const NOW: i64 = 1_800_000_000;
const HOUR_MS: u64 = 3_600_000;

fn row(name: &str) -> &'static Task {
    tasks::all().find(|t| t.name == name).expect("the row")
}

fn says(rig: &mut TaskRig, topic: &str, payload: serde_json::Value) {
    let said = TopicChanged {
        topic: topic.into(),
        payload: payload.to_string(),
    };
    rig.deliver(TOPIC_STREAM, said.kind()).unwrap();
}

fn asked<'a>(rig: &'a TaskRig, effect: &str) -> Vec<&'a runtime::taskrig::Requested> {
    rig.requested()
        .iter()
        .filter(|q| q.name == effect)
        .collect()
}

fn input_of(spec: &str) -> serde_json::Value {
    serde_json::from_str(spec).unwrap_or_default()
}

#[test_id(txaus3s)]
#[test]
fn trigger_groom_decides_its_next_pass_from_the_delivered_finished_pass() {
    let s = fixture();
    let number = |k: &str| s.task_config[k].trim().parse::<i64>().unwrap();
    let cadence = number(trigger_groom::CADENCE_KEY);
    let threshold = number(trigger_groom::THRESHOLD_KEY) as u64;
    let looks = AtomicI64::new(0);
    let task = trigger_groom::TriggerGroom::from_settings(&s).unwrap();
    let reg = spira_runtime::waking(row(trigger_groom::NAME), &s, task.registration());
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .with_sweep()
        .double(trigger_groom::OBSERVE, move |input| {
            let snap = trigger_groom::Snapshot {
                halted: false,
                open_triggers: Ok(0),
                lane_admitted: true,
                lastpass: input_of(input)["lastpass"].as_i64().unwrap_or(0),
                now: NOW + 3 * looks.fetch_add(1, SeqCst),
                live_owing: Ok(threshold),
                landings_since_lastpass: 0,
                home_repo: "spira".into(),
            };
            Ok(serde_json::to_string(&snap).unwrap())
        })
        .double(trigger_groom::FILE, |_| Ok(String::new()));
    let ended = NOW - cadence + 3;
    says(
        &mut rig,
        spira_pub::persona::GROOM_TOPIC,
        serde_json::json!({"state": "finished", "at": ended, "session": "brokkr"}),
    );
    let (_, stream, kind) = trigger_groom::TriggerGroom::boot();
    rig.tick(stream, kind).unwrap();
    assert_eq!(asked(&rig, trigger_groom::OBSERVE).len(), 1);
    assert_eq!(
        asked(&rig, trigger_groom::FILE).len(),
        0,
        "the pass just finished holds the next one for its cooldown"
    );
    rig.advance(3_000).unwrap();
    let keys: Vec<&str> = asked(&rig, trigger_groom::FILE)
        .iter()
        .map(|q| q.key.as_str())
        .collect();
    assert_eq!(keys, [trigger_groom::filing_key(ended)]);
}

#[test_id(tvsx9nx)]
#[test]
fn trigger_mimir_keeps_the_delivered_finished_pass_across_later_looks_and_a_filing() {
    let s = fixture();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let seen = heard.clone();
    let task = trigger_mimir::TriggerMimir::from_settings(&s).unwrap();
    let reg = spira_runtime::waking(row(trigger_mimir::NAME), &s, task.registration());
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .with_sweep()
        .double(trigger_mimir::OBSERVE, move |input| {
            let lastpass = input_of(input)["lastpass"].as_i64().unwrap_or(0);
            seen.lock().unwrap().push(lastpass);
            let snap = trigger_mimir::Snapshot {
                halted: false,
                open_triggers: Ok(0),
                lane_admitted: true,
                now: NOW,
                lastpass,
                watermark: 0,
                landings_since_watermark: 0,
                invalid_closed_raw: String::new(),
            };
            Ok(serde_json::to_string(&snap).unwrap())
        })
        .double(trigger_mimir::FILE, |_| Ok(String::new()));
    // Long enough ago that the time rule files.
    let ended = 1_000;
    says(
        &mut rig,
        spira_pub::persona::MIMIR_TOPIC,
        serde_json::json!({"state": "finished", "at": ended, "session": "brokkr"}),
    );
    let (_, stream, kind) = trigger_mimir::TriggerMimir::boot();
    rig.tick(stream, kind.clone()).unwrap();
    assert_eq!(asked(&rig, trigger_mimir::FILE).len(), 1);
    rig.tick(stream, kind).unwrap();
    assert_eq!(*heard.lock().unwrap(), [ended, ended]);
}

fn ops_rig(heads: Arc<Mutex<Vec<String>>>) -> TaskRig {
    let s = fixture();
    let task = persona_ops::PersonaOps::from_settings(&s).unwrap();
    let reg = spira_runtime::waking(row(persona_ops::NAME), &s, task.registration());
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .with_sweep()
        .double(persona_ops::OBSERVE, move |input| {
            let prompt = input_of(input)["sweep"].as_str().unwrap_or("").to_string();
            let head = prompt.lines().next().unwrap_or("").to_string();
            heads.lock().unwrap().push(head.clone());
            let snap = persona_ops::Snapshot {
                halted: false,
                rune_present: true,
                prompt_head: head,
                prompt,
                live: 0,
                max: 1,
                draining: false,
                pause: persona_ops::Pause::Open,
            };
            Ok(serde_json::to_string(&snap).unwrap())
        })
        .double(persona_ops::BRIEF, |_| {
            Ok(r#"{"name":"ops-1","sys_file":"s.md","task_file":"t.md","argv":["claude"]}"#.into())
        });
    for e in [
        persona_ops::INTAKE_INSTALL,
        persona_ops::LEDGER,
        persona_ops::CLEANUP,
        UNIT_START,
    ] {
        rig = rig.double(e, |i| Ok(i.into()));
    }
    let (_, stream, kind) = persona_ops::PersonaOps::boot();
    rig.tick(stream, kind).unwrap();
    rig
}

fn ops_says(rig: &mut TaskRig, payload: serde_json::Value) {
    says(rig, spira_pub::persona::OPS_TOPIC, payload);
}

fn wanted(prompt: &str) -> serde_json::Value {
    serde_json::json!({"state": "wanted", "at": NOW, "prompt": prompt})
}

#[test_id(t7q0bl1)]
#[test]
fn persona_ops_sweeps_the_delivered_wanted_prompt_though_a_session_finishes_before_it_looks() {
    let mut rig = ops_rig(Arc::default());
    assert_eq!(
        asked(&rig, persona_ops::BRIEF).len(),
        0,
        "nothing is wanted, so nothing is swept"
    );
    ops_says(&mut rig, wanted("## Spira pipeline, T1\nbody"));
    ops_says(
        &mut rig,
        serde_json::json!({"state": "finished", "at": NOW, "session": "eitri"}),
    );
    rig.advance(HOUR_MS).unwrap();
    let briefs = asked(&rig, persona_ops::BRIEF);
    let [brief] = &briefs[..] else {
        panic!("one sweep: {briefs:?}")
    };
    assert_eq!(
        input_of(&brief.input)["act"]["prompt"],
        "## Spira pipeline, T1\nbody"
    );
    assert_eq!(asked(&rig, UNIT_START).len(), 1);
}

#[test_id(txzphuw)]
#[test]
fn a_nominal_word_withdraws_the_wanted_sweep() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let mut rig = ops_rig(heads.clone());
    ops_says(&mut rig, wanted("## Spira pipeline, T1\nbody"));
    ops_says(&mut rig, serde_json::json!({"state": "nominal", "at": NOW}));
    rig.advance(HOUR_MS).unwrap();
    assert!(
        heads.lock().unwrap().len() > 1,
        "the messages woke a look, so the silence below is a decision"
    );
    assert_eq!(asked(&rig, persona_ops::BRIEF).len(), 0);
}
