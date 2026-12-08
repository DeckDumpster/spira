//! The `pr/<repo>/<n>` topics are published by the tasks that read the pull request, each under
//! its own name: a batch PR by `queue.step`, through the real engine with a scripted forge and
//! `forge.changed` deliveries; and every open one again by a restarted task to a broker that
//! kept nothing.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, SeededRng, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink};
use spira_pub::{Options, Publisher};
use spira_runtime::open_engine;
use spira_runtime::pr_topics::{PrTopics, Told, FAIL_RED, GREEN, OPENED, SOURCE};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::{publish, queue_step};
use testkit::broker::{Broker, Subscriber};

const NOW: u64 = 1_794_294_300_000;
const STEP: u64 = 150_000;
const FLUSH: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Debug)]
struct Ask {
    name: String,
    input: String,
}

struct Forge {
    clock: VirtualClock,
    asked: Mutex<Vec<Ask>>,
}

fn batch_snapshot(state: queue_step::PrState, check: queue_step::Check, fail: &str) -> String {
    let batch = queue_step::OpenBatch {
        id: "batch-7".into(),
        version: 3,
        pr: Some(88),
        branch: "spira/queue/batch-7".into(),
        sealed_head: "h7".into(),
        members: vec!["sp-a".into()],
        batcher_owned: true,
        owner: "batcher".into(),
        flip: queue_step::Flip::No,
        judged: false,
        fail: fail.into(),
    };
    let repo = queue_step::Repo {
        mode: "queue".into(),
        lc_ok: true,
        base_sha: "b1".into(),
        open_batch: Some(batch),
        pr_state: state,
        check,
        sealed_base: Some("b1".into()),
        ..queue_step::Repo::default()
    };
    serde_json::to_string(&queue_step::Snapshot {
        repos: [("spira".to_string(), repo)].into(),
        world_running: true,
        batches_on_store: true,
    })
    .unwrap()
}

impl EffectRunner for Forge {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(Ask {
            name: spec.name.clone(),
            input: spec.input.clone(),
        });
        if spec.name == queue_step::OBSERVE {
            use queue_step::{Check, PrState};
            let read = asked
                .iter()
                .filter(|a| a.name == queue_step::OBSERVE)
                .count();
            let _ = self.clock.now_ms();
            return Ok(match read {
                1 | 2 => batch_snapshot(PrState::Open, Check::Pending, ""),
                3 => batch_snapshot(PrState::Open, Check::Red, "build,lint"),
                4 => batch_snapshot(PrState::Open, Check::Red, "lint,build"),
                5 => batch_snapshot(PrState::Open, Check::Green, ""),
                _ => batch_snapshot(PrState::Merged, Check::None, ""),
            });
        }
        Ok(String::new())
    }
}

fn delivery(id: &str, kind: ForgeKind) -> Submit {
    let c = ForgeChanged {
        repository: "acme/widgets".into(),
        kind,
        number: Some(88),
    };
    Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        c.kind(),
    )
}

fn drive() -> Vec<Ask> {
    let clock = VirtualClock::new(NOW);
    let forge = Arc::new(Forge {
        clock: clock.clone(),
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
    .with_sweep(3_600_000, changes);
    spira_runtime::fixture::start_causes(&mut engine, &fixture(), 1);
    let script = vec![
        (NOW + STEP, delivery("pr-opened", ForgeKind::PullRequest)),
        (NOW + 2 * STEP, delivery("check-red", ForgeKind::Check)),
        (
            NOW + 3 * STEP,
            delivery("check-red-again", ForgeKind::Check),
        ),
        (NOW + 4 * STEP, delivery("check-green", ForgeKind::Check)),
        (
            NOW + 5 * STEP,
            delivery("pr-merged", ForgeKind::PullRequest),
        ),
    ];
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "forge.script",
            Arc::new(clock.clone()),
            script,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, forge.clone())
        .with_sources(sources)
        .unwrap();
    d.run_until(NOW + 7 * STEP).unwrap();
    let asked = forge.asked.lock().unwrap().clone();
    asked
}

fn told(asked: &[Ask], effect: &str) -> Vec<(String, String)> {
    asked
        .iter()
        .filter(|a| a.name == effect)
        .flat_map(|a| {
            serde_json::from_str::<std::collections::BTreeMap<String, serde_json::Value>>(&a.input)
                .unwrap()
        })
        .map(|(topic, v)| {
            (
                topic,
                format!(
                    "{}|{}",
                    v["state"].as_str().unwrap(),
                    v["fail"].as_str().unwrap()
                ),
            )
        })
        .collect()
}

#[test_id(td2h62g)]
#[test]
fn a_batch_prs_deliveries_publish_opened_red_green_and_merged_once_each_by_queue_step() {
    let asked = drive();
    let want: Vec<(String, String)> = [
        format!("{OPENED}|"),
        format!("{FAIL_RED}|build,lint"),
        format!("{GREEN}|"),
        "MERGED|".to_string(),
    ]
    .into_iter()
    .map(|s| ("pr/spira/88".to_string(), s))
    .collect();
    assert_eq!(told(&asked, queue_step::PR_TOPIC), want, "each state once, the red naming its failing checks, and a reordering of them no second red");
    assert!(told(&asked, publish::PR_TOPIC).is_empty());
}

fn options(socket: &std::path::Path) -> Options {
    let mut options = Options::new(
        socket,
        Arc::new(VirtualClock::new(0)),
        Box::new(SeededRng::new(1)),
    );
    options.connect_deadline = std::time::Duration::from_secs(30);
    options
}

/// The service's effects with the pr/# publisher on `broker`.
fn effects_publishing(broker: &Broker) -> (spira_runtime::Effects, Arc<PrTopics>) {
    let fx = spira_runtime::Effects::default();
    let topics = fx.pr_topics.install(PrTopics::new(
        Publisher::with(SOURCE, options(broker.socket())).unwrap(),
    ));
    (fx, topics)
}

fn retained(broker: &Broker, topic: &str) -> serde_json::Value {
    let held = broker.retained(topic);
    serde_json::from_str(
        &held
            .first()
            .unwrap_or_else(|| panic!("nothing retained on {topic}"))
            .1,
    )
    .unwrap()
}

fn queue_carry(pr: u64, state: &str, fail: &str) -> String {
    let mut told = Told::default();
    told.say("r", pr, state, "", fail, 50);
    let rc = queue_step::RepoCarry {
        told,
        ..queue_step::RepoCarry::default()
    };
    serde_json::to_string(&queue_step::Carry {
        repos: [("r".to_string(), rc)].into(),
        ..queue_step::Carry::default()
    })
    .unwrap()
}

fn publish_carry(pr: u64, state: &str, fail: &str) -> String {
    let mut told = Told::default();
    told.say("r", pr, state, "", fail, 50);
    let rc = publish::RepoCarry {
        told,
        ..publish::RepoCarry::default()
    };
    serde_json::to_string(&publish::Carry {
        repos: [("r".to_string(), rc)].into(),
    })
    .unwrap()
}

#[test_id(te1u2fw)]
#[test]
fn a_restarted_notifier_republishes_every_tracked_pr_to_a_broker_that_kept_nothing() {
    for (task, observe, carry) in [
        (
            queue_step::NAME,
            queue_step::OBSERVE,
            queue_carry(7, OPENED, ""),
        ),
        (
            publish::NAME,
            publish::OBSERVE,
            publish_carry(7, OPENED, ""),
        ),
    ] {
        let broker = Broker::up();
        assert!(broker.retained("pr/#").is_empty());
        let (fx, topics) = effects_publishing(&broker);
        // The observe's own answer needs a forge; what it carried is published either way.
        let _ = fx.run("observe", &EffectSpec::probe(observe, carry, 1000));
        topics.flush(FLUSH).unwrap();
        assert_eq!(retained(&broker, "pr/r/7")["state"], OPENED, "{task}");
    }
}

#[test_id(tqjvoha)]
#[test]
fn a_restarted_notifier_republishes_the_failing_checks_of_a_red_pr() {
    for (task, observe, carry) in [
        (
            queue_step::NAME,
            queue_step::OBSERVE,
            queue_carry(7, FAIL_RED, "build"),
        ),
        (
            publish::NAME,
            publish::OBSERVE,
            publish_carry(7, FAIL_RED, "build"),
        ),
    ] {
        let broker = Broker::up();
        let (fx, topics) = effects_publishing(&broker);
        let _ = fx.run("observe", &EffectSpec::probe(observe, carry, 1000));
        topics.flush(FLUSH).unwrap();
        let said = retained(&broker, "pr/r/7");
        assert_eq!(
            (said["state"].as_str(), said["fail"].as_str()),
            (Some("FAIL RED"), Some("build")),
            "{task}: {said}"
        );
    }
}

#[test_id(tkjox4r)]
#[test]
fn a_pr_topic_is_published_resident_and_stamped_with_the_one_source_name_whichever_task_published()
{
    use runtime::host::EffectRunner as _;
    for effect in [queue_step::PR_TOPIC, publish::PR_TOPIC] {
        let broker = Broker::up();
        let mut watching = Subscriber::to_v5(broker.socket(), &["pr/r/7"]);
        let (fx, topics) = effects_publishing(&broker);
        fx.run(
            "publish",
            &EffectSpec::keyed(
                effect,
                "k",
                r#"{"pr/r/7":{"state":"GREEN","sha":"","at":60,"fail":""}}"#,
                1000,
            ),
        )
        .unwrap();
        topics.flush(FLUSH).unwrap();
        let mut stamp = watching.recv().user_properties;
        stamp.sort_unstable();
        assert_eq!(
            stamp,
            [
                ("spira-publisher".to_string(), SOURCE.to_string()),
                ("spira-resident".to_string(), "true".to_string())
            ]
        );
    }
}

#[test_id(tpd67g5)]
#[test]
fn the_pr_source_is_up_before_any_task_has_published_or_tracked_anything() {
    let broker = Broker::up();
    let mut watching = Subscriber::to_v5(broker.socket(), &[&format!("publisher/{SOURCE}")]);
    let (_fx, _topics) = effects_publishing(&broker);
    watching.recv();
    let said = retained(&broker, &format!("publisher/{SOURCE}"));
    assert_eq!(said["state"], "up", "{said}");
}

#[test_id(t9sqxv5)]
#[test]
fn two_tasks_tracking_one_source_keep_each_others_open_topics_and_each_is_said_once_held() {
    let broker = Broker::up();
    let (_fx, topics) = effects_publishing(&broker);
    let open = |n: u64| -> spira_runtime::resident_topics::Topics {
        [(format!("pr/r/{n}"), serde_json::json!({"state": OPENED}))].into()
    };
    topics.track(queue_step::NAME, open(7));
    topics.track(publish::NAME, open(8));
    topics.flush(FLUSH).unwrap();
    assert_eq!(
        (
            retained(&broker, "pr/r/7")["state"].clone(),
            retained(&broker, "pr/r/8")["state"].clone()
        ),
        (OPENED.into(), OPENED.into())
    );
    topics.track(queue_step::NAME, Default::default());
    let held = broker.retained("pr/#");
    assert_eq!(
        held.len(),
        2,
        "a task that holds no more says nothing, and the other's topic stays held"
    );
}
