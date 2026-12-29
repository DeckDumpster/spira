// The requests of sentinel-call that leave the store, asked through the service's own effect
// path: answered by the running host program, and failing by naming it when it is not running
// while a request no program serves still runs.

use deciders::sentinel_call as sc;

use crate::reconcile::{ask, world, World};
use crate::PROGRAM;

const CLAIMS: &str = r#"{"rev":4,"beads":[]}"#;

fn requests(w: &World) -> Vec<(&'static str, String)> {
    let hold = spira_config::holds::Hold {
        id: "h1".into(),
        placed_by: "t".into(),
        placed_at_ms: 1,
        bead: "b".into(),
        release: spira_config::holds::Release::PressureClear,
    };
    spira_config::holds::place(&w.run, &hold).unwrap();
    vec![
        (
            sc::OBSERVE,
            serde_json::json!({ "claimable": CLAIMS, "recheck": ["builder"] }).to_string(),
        ),
        (
            sc::PREEMPT_LOG,
            serde_json::json!({ "at_ms": 5_000, "rune": "builder", "bead": "sp-one", "express": "sp-two" })
                .to_string(),
        ),
        (
            sc::METRIC,
            serde_json::json!({ "rune": "builder", "result": "started" }).to_string(),
        ),
        (
            sc::HOLD_LIFT,
            serde_json::json!({ "id": "h1", "band": {
                "cpu": 0.1, "io": 0.1, "cpu_over": false, "io_over": false, "at": 5
            }, "at_ms": 5_000 })
            .to_string(),
        ),
    ]
}

#[test_id(tq5wn2h)]
#[test]
fn the_running_program_answers_the_observe_the_preemption_log_the_metric_and_the_hold_lift() {
    let w = world(true);
    let said: Vec<_> = requests(&w)
        .into_iter()
        .map(|(name, input)| (name, ask(&w, name, &input)))
        .collect();
    let answer = |name: &str| said.iter().find(|(n, _)| *n == name).unwrap().1.clone();
    let observed: sc::Snapshot = serde_json::from_str(&answer(sc::OBSERVE).unwrap()).unwrap();
    assert_eq!(observed.world, sc::World::Running);
    assert!(answer(sc::PREEMPT_LOG)
        .unwrap()
        .ends_with("lane-preemptions"));
    assert_eq!(
        std::fs::read_to_string(w.run.join("lane-preemptions")).unwrap(),
        "5\tbuilder\tsp-one\tsp-two\n"
    );
    let metric = answer(sc::METRIC).unwrap_err();
    assert!(
        metric.contains("metrics endpoint is not configured"),
        "the program's own refusal: {metric}"
    );
    assert!(answer(sc::HOLD_LIFT).unwrap().starts_with("lifted h1"));
    assert!(spira_config::holds::standing(&w.run).unwrap().is_empty());
}

#[test_id(tf8mc6y)]
#[test]
fn the_observe_takes_the_revision_of_the_claim_view_it_is_handed_and_reads_none_when_it_is_handed_none(
) {
    let w = world(true);
    let read_at = |claimable: Option<&str>| {
        let input = serde_json::json!({ "claimable": claimable }).to_string();
        let snap: sc::Snapshot =
            serde_json::from_str(&ask(&w, sc::OBSERVE, &input).unwrap()).unwrap();
        snap.read_at.map(|r| r.rev)
    };
    assert_eq!(read_at(Some(CLAIMS)), Some(4));
    assert_eq!(
        read_at(None),
        None,
        "the served store holds a view, and the observe does not ask it"
    );
}

#[test_id(tb9ke4s)]
#[test]
fn with_the_program_not_running_each_request_fails_naming_it_and_a_request_no_program_serves_still_runs(
) {
    let w = world(false);
    for (name, input) in requests(&w) {
        let why = ask(&w, name, &input).unwrap_err();
        assert!(why.contains(PROGRAM), "{name}: {why}");
    }
    assert!(!w.run.join("lane-preemptions").exists());
    assert_eq!(spira_config::holds::standing(&w.run).unwrap().len(), 1);
    let other = "store.call";
    let ran = ask(&w, other, r#"{"argv":["list-duties"]}"#);
    assert!(
        !ran.as_ref().is_err_and(|e| e.contains(PROGRAM)),
        "{other}: {ran:?}"
    );
}

#[test_id(trtwyts)]
#[test]
fn the_observe_reports_a_refusal_whose_input_still_refuses_and_ends_the_episode_of_one_that_does_not(
) {
    use spira_config::start_refusal::{self as refusals, Kind, Refusal};
    let w = world(true);
    let present = w.run.join("agent-bin");
    testkit::write_exe(&present, "#!/bin/sh\n");
    let missing = w.run.join("no-such-agent");
    let refusal = |input: &std::path::Path| Refusal {
        kind: Kind::Agent,
        rune: "builder".into(),
        input: input.display().to_string(),
        text: "builder: no agent. Fix: install it".into(),
    };
    let signed = w.run.join("signed-in");
    let unsigned = w.run.join("unsigned");
    std::fs::create_dir_all(&signed).unwrap();
    std::fs::create_dir_all(&unsigned).unwrap();
    std::fs::write(
        signed.join(".credentials.json"),
        r#"{"claudeAiOauth":{"refreshToken":"t"}}"#,
    )
    .unwrap();
    let sign_in = |dir: &std::path::Path| Refusal {
        kind: Kind::SignIn,
        ..refusal(dir)
    };
    let unregistered = Refusal {
        kind: Kind::Repo,
        ..refusal(std::path::Path::new("ghost-repo"))
    };
    for r in [
        refusal(&present),
        refusal(&missing),
        sign_in(&signed),
        sign_in(&unsigned),
        unregistered.clone(),
    ] {
        refusals::record(&w.run, &r).unwrap();
    }
    let observed = |claimable: &str| -> sc::Snapshot {
        let input = serde_json::json!({ "claimable": claimable }).to_string();
        serde_json::from_str(&ask(&w, sc::OBSERVE, &input).unwrap()).unwrap()
    };
    let mut standing = vec![refusal(&missing), sign_in(&unsigned), unregistered];
    standing.sort();
    assert_eq!(observed(CLAIMS).start_refusals, standing);
    assert_eq!(refusals::read_all(&w.run), standing);
    std::fs::write(
        unsigned.join(".credentials.json"),
        r#"{"claudeAiOauth":{"refreshToken":"t"}}"#,
    )
    .unwrap();
    standing.retain(|r| *r != sign_in(&unsigned));
    assert_eq!(observed(CLAIMS).start_refusals, standing);
}

#[test_id(tsr4k8w)]
#[test]
fn the_observe_says_how_many_sessions_a_runes_sign_ins_can_still_carry() {
    let w = world(true);
    let dirs = [w.run.join("acct-a"), w.run.join("acct-b")];
    let toml = w.run.parent().unwrap().join(spira_config::FILE_NAME);
    let two =
        serde_json::json!(dirs.each_ref().map(|d| format!("claude:{}", d.display()))).to_string();
    let doc = spira_config::load(&toml).unwrap();
    let doc = spira_config::set_path(&doc, "persona.builder.sign_ins", &two).unwrap();
    spira_config::serialize_and_write(&toml, &doc).unwrap();
    let now = spira_config::vtime::wall_epoch() as i64;
    for d in &dirs {
        spira_config::claude_usage::record_used_up(&w.run, d, now + 3_600, now).unwrap();
    }
    let pinned = serde_json::json!({ "SPIRA_RUNES": "builder" });
    let input = serde_json::json!({ "claimable": CLAIMS, "pinned": pinned }).to_string();
    let snap: sc::Snapshot = serde_json::from_str(&ask(&w, sc::OBSERVE, &input).unwrap()).unwrap();
    assert_eq!(snap.sign_in_room.get("builder"), Some(&0));
}
