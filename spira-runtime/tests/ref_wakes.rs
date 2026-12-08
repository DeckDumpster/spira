//! A ref move reaches a row by its `ref/` topic, held on a real broker from before the runtime
//! started, and a write to a ref file reaches none. Its own target: it points the repository map
//! at a planted repository through the environment.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::changes::ScriptedChanges;
use runtime::host::Submit;
use runtime::ports::{SeededRng, VirtualClock};
use runtime::sources::Sources;
use runtime::EffectSpec;
use runtime::{
    Command, Ctx, Engine, Event, EventKind, EventKindTag, Executor, FileChanged, Handler,
    MemJournal, Projection, Registration, TopicChanged, TOPIC_CHANGED,
};
use spira_runtime::sources::topic::TopicSource;
use spira_runtime::tasks::a::landing::Leg;
use spira_runtime::tasks::a::publish::edge::{push_branch, push_forge, settle as publish_settle};
use spira_runtime::tasks::a::queue_step::{self, Step};
use spira_runtime::tasks::{self, Task};
use spira_runtime::Effects;
use tokio::sync::mpsc;

const BOOT_AT_MS: u64 = 1_000;
const FAILSAFE: Duration = Duration::from_secs(30);

type Runs = Arc<Mutex<BTreeMap<&'static str, usize>>>;

struct Probe(&'static str, [EventKindTag; 1], Runs);

impl Handler for Probe {
    fn interests(&self) -> &[EventKindTag] {
        &self.1
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        *self.2.lock().unwrap().entry(self.0).or_default() += 1;
        vec![]
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path) -> String {
    git(dir, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn effects(socket: &Path) -> Effects {
    let socket = socket.to_path_buf();
    let refs = spira_pub::refs::RefBus::with(move || {
        let mut options = spira_pub::Options::new(
            &socket,
            Arc::new(VirtualClock::new(0)),
            Box::new(SeededRng::new(1)),
        );
        options.connect_deadline = std::time::Duration::from_secs(3600);
        spira_pub::Publisher::with("ref-moves", options)
    });
    Effects {
        refs,
        ..Effects::default()
    }
}

fn settle(engine: &mut Engine, clock: &VirtualClock) {
    engine.run_until_idle().unwrap();
    clock.advance(BOOT_AT_MS);
    engine.run_until_idle().unwrap();
}

/// A queue.local repository named `planted`, in the map the process and `Settings` both read.
fn planted() -> (
    testkit::TempDir,
    std::path::PathBuf,
    testkit::EnvGuard,
    spira_runtime::Settings,
) {
    let tree = testkit::TempDir::new("ref-wakes");
    let repo = tree.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "local/main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"]);
    let map = tree.path().join("repos.map");
    std::fs::write(
        &map,
        format!("planted|{}|queue.local|local/main||\n", repo.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        tree.path(),
        &[
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "planted"),
        ],
    );
    let env = testkit::env(&[
        ("SPIRA_REPO_MAP", map.to_str()),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_REPO", Some("")),
        ("SPIRA_HOME_REPO", Some("planted")),
    ]);
    let mut s = spira_runtime::settings::fixture();
    s.world.repo_map = map;
    (tree, repo, env, s)
}

/// Every row with its own wake, run for nothing but that: no period, no gap between runs.
fn rows() -> &'static [Task] {
    Box::leak(
        tasks::all()
            .map(|t| Task {
                cadence_ms: |_| 0,
                period: None,
                ..*t
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    )
}

/// The rows past their boot runs, and the count of runs since.
fn booted(rows: &'static [Task], s: &spira_runtime::Settings) -> (Engine, VirtualClock, Runs) {
    let runs = Runs::default();
    let regs: Vec<Registration> = rows
        .iter()
        .map(|t| {
            spira_runtime::waking(
                t,
                s,
                Registration::new(t.name, Probe(t.name, [t.name], runs.clone())),
            )
        })
        .collect();
    let clock = VirtualClock::new(0);
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_sweep(3_600_000, changes);
    for t in rows {
        engine.start_at(
            &format!("task.{}", t.name),
            EventKind::new(t.name, ""),
            BOOT_AT_MS,
        );
    }
    clock.advance(BOOT_AT_MS);
    settle(&mut engine, &clock);
    runs.lock().unwrap().clear();
    (engine, clock, runs)
}

#[test_id(thh1nuc)]
#[test]
fn queue_step_runs_once_for_its_land_refs_topic_and_a_branch_write_wakes_no_row() {
    let (_tree, repo, _env, s) = planted();

    let topic = "ref/planted/refs/heads/local/main";
    let broker = testkit::broker::Broker::up();
    testkit::broker::retain(
        broker.socket(),
        &[(topic.into(), r#"{"repo":"planted","new":"b"}"#.into())],
    );

    let rows = rows();
    let (mut engine, clock, runs) = booted(rows, &s);

    let socket = broker.socket().to_path_buf();
    let cfg = move |k: &str| -> Result<String, String> {
        Ok(if k == "SPIRA_BROKER_SOCKET" {
            socket.display().to_string()
        } else {
            String::new()
        })
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    let mut sources = Sources::default();
    sources
        .register(Box::new(
            TopicSource::configured(&cfg, tasks::topics_of(rows.iter())).unwrap(),
        ))
        .unwrap();
    rt.block_on(async {
        sources.start(tx);
        loop {
            let said = tokio::time::timeout(FAILSAFE, rx.recv())
                .await
                .expect("the retained value is delivered")
                .expect("the source is running");
            let heard = said.kind.tag.as_str() == TOPIC_CHANGED
                && TopicChanged::parse(&said.kind.body).is_some_and(|c| c.topic == topic);
            engine.submit(&said.id, &said.stream, said.kind).unwrap();
            if heard {
                break;
            }
        }
    });
    settle(&mut engine, &clock);
    assert_eq!(
        runs.lock().unwrap().get(tasks::a::queue_step::NAME),
        Some(&1),
        "{:?}",
        runs.lock().unwrap()
    );
    runs.lock().unwrap().clear();

    git(&repo, &["checkout", "-q", "-b", "spira/sp-x"]);
    git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "a builder's commit"],
    );
    let heads = repo.join(".git/refs/heads");
    let paths = [
        heads.join("spira/sp-x"),
        heads.join("spira"),
        heads.join("local/main"),
        heads.join("local"),
    ];
    assert!(paths[0].is_file(), "the commit wrote the loose ref");
    let change = FileChanged {
        seq: 1,
        paths: paths.iter().map(|p| p.display().to_string()).collect(),
        overflow: false,
        ..Default::default()
    };
    engine
        .submit("ref-write", runtime::event::FILE_STREAM, change.kind())
        .unwrap();
    settle(&mut engine, &clock);
    assert_eq!(
        *runs.lock().unwrap(),
        BTreeMap::new(),
        "a write under refs/heads/ woke a row"
    );
}

#[test_id(t1ffwqi)]
#[test]
fn each_ref_topic_wakes_exactly_the_rows_that_decide_from_that_ref() {
    const EVERY_REF: [&str; 9] = [
        "batcher.forge",
        "cockpit-tier-5s",
        "cockpit-tier-600s",
        "gate.worker",
        "landing",
        "sentinel-pass",
        "watch.runtime",
        "watch.skew",
        "watch.tower",
    ];
    const LAND: [&str; 14] = [
        "batcher.local",
        "hel.reap_stale",
        "hel.sweep",
        "intake.kit_bump",
        "publish",
        "publish-backlog",
        "queue.step",
        "reconciler",
        "sift",
        "trigger.groom",
        "trigger.mimir",
        "watch.ci_spill",
        "watch.throughput",
        "watch.transitions",
    ];
    const SPIRA_BRANCH: [&str; 5] = [
        "batcher.local",
        "hel.sweep",
        "hold-sweep",
        "reconciler",
        "sift",
    ];
    const PUBLISHED: [&str; 1] = ["publish-backlog"];
    let (_tree, _repo, _env, s) = planted();
    let (mut engine, clock, runs) = booted(rows(), &s);
    let cases: [(&str, &[&str]); 4] = [
        ("ref/planted/refs/heads/local/main", &LAND),
        ("ref/planted/refs/heads/spira/sp-x", &SPIRA_BRANCH),
        ("ref/planted/refs/remotes/origin/main", &PUBLISHED),
        ("ref/planted/refs/heads/unrelated", &[]),
    ];
    for (n, (topic, deciding)) in cases.into_iter().enumerate() {
        let said = TopicChanged {
            topic: topic.into(),
            payload: "{}".into(),
        };
        engine
            .submit(
                &format!("said-{n}"),
                runtime::event::TOPIC_STREAM,
                said.kind(),
            )
            .unwrap();
        settle(&mut engine, &clock);
        let mut expected: BTreeMap<&str, usize> =
            deciding.iter().chain(&EVERY_REF).map(|r| (*r, 1)).collect();
        assert_eq!(
            std::mem::take(&mut *runs.lock().unwrap()),
            std::mem::take(&mut expected),
            "{topic}"
        );
    }
}

#[test_id(tklt7w1)]
#[test]
fn a_publish_push_and_a_local_fast_forward_each_publish_the_ref_they_moved_retained() {
    let broker = testkit::broker::Broker::up();
    let tree = testkit::TempDir::new("publish-ref");
    let (forge, repo) = (tree.path().join("forge.git"), tree.path().join("repo"));
    std::fs::create_dir_all(&repo).unwrap();
    git(tree.path(), &["init", "-q", "--bare", "forge.git"]);
    git(&repo, &["init", "-q", "-b", "local/main"]);
    let first = commit(&repo);
    git(&repo, &["remote", "add", "origin", forge.to_str().unwrap()]);
    git(
        &repo,
        &["push", "-q", "origin", "local/main:refs/heads/main"],
    );
    git(&repo, &["checkout", "-q", "-b", "round"]);
    let second = commit(&repo);
    let map = tree.path().join("repos.map");
    std::fs::write(
        &map,
        format!("planted|{}|queue.local|local/main||\n", repo.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        tree.path(),
        &[
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "planted"),
        ],
    );
    let _env = testkit::env(&[
        ("SPIRA_REPO_MAP", map.to_str()),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_REPO", Some("")),
        ("SPIRA_HOME_REPO", Some("planted")),
    ]);

    let fx = effects(broker.socket());
    let input = serde_json::json!({"repo": "planted", "head": second}).to_string();
    push_forge(
        &fx,
        "k",
        &EffectSpec::keyed("publish.push_forge", "k", input, 1),
    )
    .unwrap();
    let step = serde_json::to_string(&Step {
        repo: "planted".into(),
        head: second.clone(),
        ..Step::default()
    })
    .unwrap();
    queue_step::edge::push(&fx, "k", &EffectSpec::keyed("queue.push", "k", step, 1)).unwrap();
    drop(fx);

    for refname in ["refs/remotes/origin/main", "refs/heads/local/main"] {
        let held: Vec<serde_json::Value> = broker
            .retained(&format!("ref/planted/{refname}"))
            .iter()
            .map(|(_, p)| serde_json::from_str(p).unwrap())
            .collect();
        assert_eq!(
            held,
            [serde_json::json!({"repo": "planted", "ref": refname, "old": first, "new": second})],
            "{refname}"
        );
    }
}

#[test_id(t650y2f)]
#[test]
fn a_landing_fetch_that_brings_a_forge_merge_publishes_the_tracking_ref() {
    let _env = testkit::env_read();
    let broker = testkit::broker::Broker::up();
    let tree = testkit::TempDir::new("landing-fetch");
    let (forge, repo) = (tree.path().join("forge"), tree.path().join("repo"));
    std::fs::create_dir_all(&forge).unwrap();
    git(&forge, &["init", "-q", "-b", "main"]);
    let first = commit(&forge);
    git(tree.path(), &["clone", "-q", "forge", "repo"]);
    let merged = commit(&forge);

    let fx = effects(broker.socket());
    let input = serde_json::to_string(&Leg {
        repo: "planted".into(),
        path: repo.display().to_string(),
        landref: "origin/main".into(),
        ..Leg::default()
    })
    .unwrap();
    spira_runtime::tasks::a::landing::fetch(&fx.refs, &input).unwrap();
    drop(fx);

    let held: Vec<serde_json::Value> = broker
        .retained("ref/planted/refs/remotes/origin/main")
        .iter()
        .map(|(_, p)| serde_json::from_str(p).unwrap())
        .collect();
    assert_eq!(
        held,
        [
            serde_json::json!({"repo": "planted", "ref": "refs/remotes/origin/main", "old": first, "new": merged})
        ]
    );
}

#[test_id(t825010)]
#[test]
fn a_publish_branch_push_and_a_green_settle_each_publish_the_ref_they_moved() {
    let broker = testkit::broker::Broker::up();
    let tree = testkit::TempDir::new("publish-settle-ref");
    let (forge, repo) = (tree.path().join("forge.git"), tree.path().join("repo"));
    std::fs::create_dir_all(&repo).unwrap();
    git(tree.path(), &["init", "-q", "--bare", "forge.git"]);
    git(&repo, &["init", "-q", "-b", "local/main"]);
    let first = commit(&repo);
    git(&repo, &["remote", "add", "origin", forge.to_str().unwrap()]);
    git(
        &repo,
        &["push", "-q", "origin", "local/main:refs/heads/main"],
    );
    let second = commit(&repo);
    let map = tree.path().join("repos.map");
    std::fs::write(
        &map,
        format!("planted|{}|queue.local|local/main||\n", repo.display()),
    )
    .unwrap();
    let gh = tree.path().join("forge-stub");
    testkit::write_exe(
        &gh,
        "#!/bin/sh\ncase \"$1\" in pr-state) echo OPEN;; check-status) echo green;; esac\n",
    );
    let toml = spira_config::process::fixture_toml(
        tree.path(),
        &[
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "planted"),
            ("SPIRA_FORGE", gh.to_str().unwrap()),
        ],
    );
    let _env = testkit::env(&[
        ("SPIRA_REPO_MAP", map.to_str()),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_REPO", Some("")),
        ("SPIRA_HOME_REPO", Some("planted")),
    ]);

    let mut fx = effects(broker.socket());
    fx.world.queue_dir = tree.path().join("queue");
    fx.world.run_dir = tree.path().join("run");
    std::fs::create_dir_all(fx.world.queue_dir.join("planted")).unwrap();
    std::fs::create_dir_all(&fx.world.run_dir).unwrap();
    std::fs::write(
        fx.world.queue_dir.join("planted/publish"),
        format!("pr=7\nhead={second}\nbranch=spira/publish/1\nremote=origin\nforge_branch=main\n"),
    )
    .unwrap();

    let input = serde_json::json!({"repo": "planted", "head": second}).to_string();
    let pushed = push_branch(
        &fx,
        "k",
        &EffectSpec::keyed("publish.push_branch", "k", input, 1),
    )
    .unwrap();
    let branch = serde_json::from_str::<serde_json::Value>(&pushed).unwrap()["branch"]
        .as_str()
        .unwrap()
        .to_string();
    let input = serde_json::json!({"repo": "planted", "pr": 7}).to_string();
    let settled = publish_settle(
        &fx,
        "k",
        &EffectSpec::keyed("publish.settle", "k", input, 1),
    )
    .unwrap();
    drop(fx);

    let tracking = format!("refs/remotes/origin/{branch}");
    for (refname, old) in [
        (tracking.as_str(), serde_json::Value::Null),
        ("refs/remotes/origin/main", serde_json::json!(first)),
    ] {
        let held: Vec<serde_json::Value> = broker
            .retained(&format!("ref/planted/{refname}"))
            .iter()
            .map(|(_, p)| serde_json::from_str(p).unwrap())
            .collect();
        assert_eq!(
            held,
            [serde_json::json!({"repo": "planted", "ref": refname, "old": old, "new": second})],
            "{refname}: {settled}"
        );
    }
}
