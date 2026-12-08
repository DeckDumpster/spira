//! `publish` acts on a pull-request delivery, on a change under what it reads, and at the moment its open
//! publish PR goes stale; it looks at the forge at no spacing — a fake forge, scripted deliveries, virtual time,
//! through the real engine and host.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{
    EffectSpec, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink, StoreChanged,
};
use spira_runtime::open_engine;
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::publish;

const NOW: u64 = 1_794_294_300_000;
const REPO: &str = "acme/widgets";
const DAY_MS: u64 = 86_400_000;
const NO_RUN_SECS: u64 = 777;
const OPENED_S: u64 = NOW / 1000;

#[derive(Clone, Copy)]
enum Scene {
    /// An open PR, no gate run since it opened, and no round on the hypervisor.
    NoRun,
    /// A red PR the local head has moved past, behind a round that releases the hypervisor at `RELEASED_AT`.
    RoundHolds,
    /// The same PR, and a round that never lets go.
    RoundStays,
    /// An open PR that the forge reports merged from `MERGED_AT`.
    Merged,
    /// A green PR whose settle finds the queue lock busy.
    LockBusy,
    /// The forge answers nothing about the record's PR.
    Unanswered,
    /// The fetch of the forge branch fails.
    FetchFails,
}

const RELEASED_AT: u64 = NOW + 200_000;
const MERGED_AT: u64 = NOW + 100_000;

struct Forge {
    clock: VirtualClock,
    scene: Scene,
    fails: &'static str,
    asked: Mutex<Vec<(u64, String)>>,
    /// Whether each observe, in order, was told to read the forge.
    told_to_read: Mutex<Vec<bool>>,
}

impl Forge {
    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n)| n == effect)
            .map(|(at, _)| *at)
            .collect()
    }
}

impl EffectRunner for Forge {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked.lock().unwrap().push((now, spec.name.clone()));
        if spec.name == publish::OBSERVE {
            self.told_to_read.lock().unwrap().push(
                serde_json::from_str::<publish::Probe>(&spec.input)
                    .unwrap_or_default()
                    .read,
            );
        }
        // As the real probe: the first read, and each it is told to make, are new.
        let kept = self
            .told_to_read
            .lock()
            .unwrap()
            .split_first()
            .is_some_and(|(_, rest)| rest.last() == Some(&false));
        if spec.name == self.fails {
            return Err("the forge refused".into());
        }
        if spec.name != publish::OBSERVE {
            let busy = matches!(self.scene, Scene::LockBusy) && spec.name == publish::SETTLE;
            return Ok(if busy {
                r#"{"settled":false,"busy":true}"#.into()
            } else {
                String::new()
            });
        }
        let rec = publish::PublishRec {
            pr: 55,
            head: "h1".into(),
            branch: "spira/publish/1".into(),
            opened: OPENED_S,
            ..publish::PublishRec::default()
        };
        let (pr, pr_word, head_sha, holds) = match self.scene {
            Scene::NoRun => (
                publish::Pr::Open {
                    ci: "no_run".into(),
                    behind: false,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h1",
                false,
            ),
            Scene::RoundHolds => (
                publish::Pr::Open {
                    ci: "red".into(),
                    behind: true,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h2",
                now < RELEASED_AT,
            ),
            Scene::RoundStays => (
                publish::Pr::Open {
                    ci: "red".into(),
                    behind: true,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h2",
                true,
            ),
            Scene::Merged if now >= MERGED_AT => (publish::Pr::Gone, "MERGED", "h1", false),
            Scene::LockBusy => (
                publish::Pr::Open {
                    ci: "green".into(),
                    behind: false,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h1",
                false,
            ),
            Scene::Unanswered => (publish::Pr::Unknown, "", "h1", false),
            Scene::FetchFails => (
                publish::Pr::Open {
                    ci: "pending".into(),
                    behind: false,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h1",
                false,
            ),
            Scene::Merged => (
                publish::Pr::Open {
                    ci: "pending".into(),
                    behind: false,
                    tries: 0,
                    fail: String::new(),
                },
                "",
                "h1",
                false,
            ),
        };
        let repo = publish::Repo {
            mode: "queue.local".into(),
            publish_mode: "pr".into(),
            publish_rec: Some(rec),
            pr,
            pr_word: pr_word.into(),
            open_publish_prs: vec![55],
            forge_sha: Some("f0".into()),
            head_sha: head_sha.into(),
            diverged: Some(false),
            round_holds_hypervisor: holds,
            observed_at: now / 1000,
            kept,
            unanswered: matches!(self.scene, Scene::Unanswered),
            fetch_error: matches!(self.scene, Scene::FetchFails).then(|| "no route".to_string()),
            ..publish::Repo::default()
        };
        Ok(serde_json::to_string(&publish::Snapshot {
            repos: [("spira".to_string(), repo)].into(),
            world_running: true,
        })
        .unwrap())
    }
}

fn pull_request(id: &str) -> Submit {
    let c = ForgeChanged {
        repository: REPO.into(),
        kind: ForgeKind::PullRequest,
        number: Some(55),
    };
    Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        c.kind(),
    )
}

fn round_released() -> Submit {
    StoreChanged {
        rev: 2,
        keys: vec!["batches/spira/b1".into()],
        after: Some(1),
        ..Default::default()
    }
    .submit()
}

fn run(scene: Scene, deliveries: Vec<(u64, Submit)>, until: u64) -> Arc<Forge> {
    run_failing(scene, "", deliveries, until)
}

fn run_failing(
    scene: Scene,
    fails: &'static str,
    deliveries: Vec<(u64, Submit)>,
    until: u64,
) -> Arc<Forge> {
    let clock = VirtualClock::new(NOW);
    let forge = Arc::new(Forge {
        clock: clock.clone(),
        scene,
        fails,
        asked: Mutex::new(vec![]),
        told_to_read: Mutex::new(vec![]),
    });
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(2);
    let mut settings = fixture();
    settings
        .task_config
        .insert("SPIRA_PUBLISH_NO_RUN_SECS".into(), NO_RUN_SECS.to_string());
    let mut engine = open_engine(
        &settings,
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
    spira_runtime::fixture::start_causes(&mut engine, &settings, 2);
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

#[test_id(t7dk9e4)]
#[test]
fn a_publish_pr_with_no_run_is_looked_at_only_when_it_goes_stale() {
    let forge = run(Scene::NoRun, vec![], NOW + DAY_MS);
    let boot = forge.times(publish::OBSERVE)[0];
    let stale = boot + (OPENED_S + NO_RUN_SECS - boot / 1000) * 1000;
    let looks = forge.times(publish::OBSERVE);
    assert_eq!(
        looks.len(),
        2,
        "the boot tick, then its stale moment: {:?}",
        forge.asked.lock().unwrap()
    );
    assert!(
        (stale..stale + 1_000).contains(&looks[1]),
        "looked at {} for a stale moment of {stale}",
        looks[1]
    );
    assert_eq!(
        forge.times(publish::START_CI).len(),
        1,
        "it settles at the stale moment"
    );
}

#[test_id(t4id8ck)]
#[test]
fn a_pull_request_delivery_for_a_merged_publish_pr_is_acted_on_at_once() {
    let forge = run(
        Scene::Merged,
        vec![(MERGED_AT + 500, pull_request("merged"))],
        NOW + 3_600_000,
    );
    assert_eq!(
        forge.times(publish::RETIRE),
        vec![MERGED_AT + 500],
        "{:?}",
        forge.asked.lock().unwrap()
    );
}

#[test_id(ti63gb4)]
#[test]
fn a_deferred_publish_proceeds_when_the_round_releases_the_hypervisor_with_no_spacing_tick() {
    let forge = run(
        Scene::RoundHolds,
        vec![(RELEASED_AT + 500, round_released())],
        NOW + DAY_MS,
    );
    assert_eq!(
        forge.times(publish::PR_CLOSE),
        vec![RELEASED_AT + 500],
        "{:?}",
        forge.asked.lock().unwrap()
    );
    let boot = forge.times(publish::OBSERVE)[0];
    let spacing = boot + publish::CADENCE_MS / 2;
    assert!(
        forge
            .times(publish::OBSERVE)
            .iter()
            .all(|at| *at < spacing - 1_000 || *at > spacing + 1_000),
        "a look at the spacing: {:?}",
        forge.times(publish::OBSERVE)
    );
}

#[test_id(t9c5til)]
#[test]
fn a_deferral_is_given_up_once_at_its_deadline_when_the_round_never_releases() {
    let forge = run(Scene::RoundStays, vec![], NOW + DAY_MS);
    let boot = forge.times(publish::OBSERVE)[0];
    let deadline = boot + 3 * publish::CADENCE_MS / 2;
    let looks = forge.times(publish::OBSERVE);
    assert_eq!(looks.len(), 2, "{:?}", forge.asked.lock().unwrap());
    assert!(
        (deadline..deadline + 1_000).contains(&looks[1]),
        "looked at {} for a deadline of {deadline}",
        looks[1]
    );
    assert_eq!(
        forge.times(publish::PR_CLOSE),
        vec![looks[1]],
        "it gives up and supersedes at the deadline"
    );
}

#[test_id(tn27ziw)]
#[test]
fn a_failed_effect_re_wakes_publish_one_retry_spacing_later() {
    let forge = run_failing(
        Scene::Merged,
        publish::RETIRE,
        vec![(MERGED_AT + 500, pull_request("merged"))],
        MERGED_AT + publish::CADENCE_MS + 60_000,
    );
    let retires = forge.times(publish::RETIRE);
    assert_eq!(retires.len(), 2, "{:?}", forge.asked.lock().unwrap());
    assert!(
        (publish::CADENCE_MS..publish::CADENCE_MS + 1_000).contains(&(retires[1] - retires[0])),
        "retried {} ms after the failure",
        retires[1] - retires[0]
    );
}

#[test_id(tt0s8ap)]
#[test]
fn a_due_publish_armed_reads_the_forge_and_a_round_release_does_not() {
    let read = |forge: &Forge| forge.told_to_read.lock().unwrap().clone();
    let stale = run(Scene::NoRun, vec![], NOW + DAY_MS);
    assert_eq!(read(&stale), [false, true], "the no-run bound");
    let deferred = run(Scene::RoundStays, vec![], NOW + DAY_MS);
    assert_eq!(read(&deferred), [false, true], "the deferral's end");
    let released = run(
        Scene::RoundHolds,
        vec![(RELEASED_AT + 500, round_released())],
        NOW + 3_600_000,
    );
    assert_eq!(
        read(&released),
        [false, false],
        "a change under batches/ decides from the last read"
    );
}

#[test_id(ty6ccxy)]
#[test]
fn the_retry_after_a_failed_effect_reads_the_forge_though_another_wake_came_between() {
    let deliveries = vec![
        (MERGED_AT + 500, pull_request("merged")),
        (MERGED_AT + 600_000, round_released()),
    ];
    let forge = run_failing(
        Scene::Merged,
        publish::RETIRE,
        deliveries,
        MERGED_AT + publish::CADENCE_MS + 60_000,
    );
    assert_eq!(
        *forge.told_to_read.lock().unwrap(),
        [false, true, false, true],
        "{:?}",
        forge.asked.lock().unwrap()
    );
}

#[test_id(tgnj2l8)]
#[test]
fn a_busy_lock_or_a_read_the_forge_did_not_answer_is_read_again_and_not_before() {
    for (scene, after) in [
        (Scene::LockBusy, publish::MIN_GAP_MS),
        (Scene::Unanswered, publish::CADENCE_MS),
        (Scene::FetchFails, publish::CADENCE_MS),
    ] {
        let forge = run(scene, vec![], NOW + after + 20_000);
        let looks = forge.times(publish::OBSERVE);
        assert_eq!(
            *forge.told_to_read.lock().unwrap(),
            [false, true],
            "after {after} ms: {looks:?}"
        );
        assert!(
            (after..after + 1_000).contains(&(looks[1] - looks[0])),
            "read again {} ms later",
            looks[1] - looks[0]
        );
    }
}
