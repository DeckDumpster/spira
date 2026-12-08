//! `spira-runtime serve` hosts what `compose` builds. This builds it the same way, with a double
//! at each edge, and requires every effect a hosted component declares to arrive at its edge.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reconciler_engine::table::MemIncidents;
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, SeededRng, VirtualClock};
use runtime::units::{Backend, ScriptedUnits};
use runtime::{EffectSpec, Mark, Marker, MemJournal};
use spira_lc::door::MemoryDoor;
use spira_otel::logs::LogSink;
use spira_otel::metrics::fixture::Capture;
use spira_pub::{Options, Publisher};
use spira_runtime::compose::{components, compose, run_with, Delivery, Dial, Drive, Edges, Hosted};
use spira_runtime::settings::fixture;
use spira_store::lc_call::LcClient;
use state_store_sqlite::SqliteBackend;
use testkit::broker::Broker;

const NOW: u64 = 1_794_294_300_000;
const ARRIVES_WITHIN: Duration = Duration::from_secs(5);

struct Doubles {
    dir: testkit::TempDir,
    _door: MemoryDoor<SqliteBackend>,
    metrics: Capture,
    broker: Broker,
    clock: VirtualClock,
    units: Arc<ScriptedUnits>,
    marks: Arc<Marks>,
}

/// Counts the handler calls the engine marked and cleared.
#[derive(Default)]
struct Marks {
    set: AtomicUsize,
    cleared: AtomicUsize,
}

impl Marker for Marks {
    fn set(&self, _: &Mark) -> runtime::Result<()> {
        self.set.fetch_add(1, SeqCst);
        Ok(())
    }
    fn clear(&self) -> runtime::Result<()> {
        self.cleared.fetch_add(1, SeqCst);
        Ok(())
    }
    fn take(&self) -> runtime::Result<Option<Mark>> {
        Ok(None)
    }
}

impl Doubles {
    fn start() -> Doubles {
        let dir = testkit::TempDir::new("composition");
        let door =
            MemoryDoor::serve_file(&dir.path().join("lc.sock"), &dir.path().join("control.db"))
                .expect("the control store opens");
        let clock = VirtualClock::new(NOW);
        let units = Arc::new(ScriptedUnits::new(Arc::new(clock.clone())));
        Doubles {
            dir,
            _door: door,
            metrics: Capture::start(),
            broker: Broker::up(),
            clock,
            units,
            marks: Arc::default(),
        }
    }

    fn settings(&self) -> spira_runtime::Settings {
        let mut s = fixture();
        s.lc_socket = self.dir.path().join("lc.sock");
        s.world.lc_socket = s.lc_socket.clone();
        s.metrics_endpoint = Some(self.metrics.addr.clone());
        s.world.metrics_endpoint = s.metrics_endpoint.clone();
        s.forge.metrics_endpoint = s.metrics_endpoint.clone();
        s.run_dir = self.dir.path().join("run");
        std::fs::create_dir_all(&s.run_dir).expect("the run directory");
        s.world.run_dir = s.run_dir.clone();
        s
    }

    fn edges(&self) -> Edges {
        let socket = self.broker.socket().to_path_buf();
        let dial = Dial::new(move |name| {
            let mut options = Options::new(
                &socket,
                Arc::new(VirtualClock::new(0)),
                Box::new(SeededRng::new(1)),
            );
            options.connect_deadline = Duration::from_secs(30);
            Publisher::with(name, options)
        });
        Edges {
            dial,
            bus: heimdall::broker::Bus::At(self.broker.socket().to_path_buf()),
            mail: mail::env::Env {
                repeat_window_s: 0,
                ..crate::task_b_reconcile_heimdall::page_env(self.dir.path())
            },
            units: Backend::Scripted(self.units.clone()),
            logs: LogSink::new(self.dir.path().join("otel"), "composition"),
            log_queue: 16,
            debug: false,
            incidents: Box::new(MemIncidents::default()),
            vm_pool: None,
            marker: self.marks.clone(),
            clock: Arc::new(self.clock.clone()),
        }
    }

    fn arrived(&self, delivery: &Delivery) -> bool {
        let until = Instant::now() + ARRIVES_WITHIN;
        loop {
            let there = match delivery {
                Delivery::Metric(name) => self.metrics.samples(0).iter().any(|s| s.name == *name),
                Delivery::Topic { sample, .. } => !self.broker.retained(sample).is_empty(),
                Delivery::Unit(call) => self.units.calls().iter().any(|c| c == call),
                Delivery::Mail { mailbox } => {
                    any_file(&self.dir.path().join("mail").join(mailbox), &|_| true)
                }
                Delivery::Alert { mailbox, subject } => {
                    any_file(&self.dir.path().join("mail").join(mailbox), &|f| {
                        std::fs::read_to_string(f).is_ok_and(|t| {
                            t.contains(subject) && !t.contains("X-Spira-Delivery: fallback")
                        })
                    })
                }
                Delivery::Row { family, mark } => self.metrics.samples(0).iter().any(|s| {
                    (s.name == tsd::store::VALUE || s.name == tsd::store::ROW)
                        && s.label("tsd_family") == Some(family)
                        && s.labels.iter().any(|(_, v)| v == mark)
                }),
                Delivery::Store { read, holds, .. } => {
                    LcClient::socket(self.dir.path().join("lc.sock"))
                        .call(read)
                        .is_ok_and(|r| r.code == 0 && r.out.contains(holds))
                }
                Delivery::Mark => {
                    self.marks.set.load(SeqCst) > 0 && self.marks.cleared.load(SeqCst) > 0
                }
            };
            if there || Instant::now() >= until {
                // clock-safe: caps the wait for the declared effect to reach its edge double
                return there;
            }
            std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the edge double for the named effect, capped above
        }
    }
}

/// Answers every effect with nothing: the turns are run for what the engine itself delivers.
struct Quiet;

impl EffectRunner for Quiet {
    fn run(&self, _: &str, _: &EffectSpec) -> Result<String, String> {
        Ok(String::new())
    }
}

fn any_file(dir: &Path, wanted: &dyn Fn(&Path) -> bool) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().map(|e| e.path()).any(|p| {
            if p.is_file() {
                wanted(&p)
            } else {
                any_file(&p, wanted)
            }
        })
    })
}

fn name_of(delivery: &Delivery) -> String {
    match delivery {
        Delivery::Metric(name) => format!("pushes {name} to the metrics endpoint"),
        Delivery::Topic { family, .. } => format!("publishes {family} to the broker"),
        Delivery::Unit(call) => format!("asks the unit backend to {call}"),
        Delivery::Mail { mailbox } => format!("delivers mail to the {mailbox} mailbox"),
        Delivery::Alert { mailbox, subject } => {
            format!("delivers the alert '{subject}' to the {mailbox} mailbox")
        }
        Delivery::Row { family, .. } => format!("pushes a {family} row to the metrics endpoint"),
        Delivery::Store { write, .. } => format!("{write} in the lifecycle store"),
        Delivery::Mark => "marks a handler call at the marker".into(),
    }
}

/// Each declared effect that did not arrive, by component, and the components that declare none.
fn undelivered(
    doubles: &Doubles,
    hosted: &Hosted,
    settings: &spira_runtime::Settings,
) -> (Vec<String>, Vec<&'static str>, usize) {
    let (mut failed, mut silent, mut checked) = (vec![], vec![], 0);
    let clock = doubles.clock.clone();
    let advance = move |ms: u64| clock.advance(ms);
    let turns = |hosted: &Hosted| {
        let startup = Arc::new(spira_runtime::Startup::new(Duration::from_secs(10)));
        let (engine, _) = hosted.boot(settings, MemJournal::new(), &startup)?;
        let mut driver = VirtualDriver::new(engine, doubles.clock.clone(), Arc::new(Quiet));
        driver
            .run_until(doubles.clock.now_ms() + 60_000)
            .map_err(|e| e.to_string())
    };
    let drive = Drive {
        settings,
        advance_ms: &advance,
        turns: &turns,
    };
    for component in components() {
        if component.declared.is_empty() {
            silent.push(component.name);
        }
        for declared in component.declared {
            checked += 1;
            let said = (declared.drive)(hosted, &drive)
                .err()
                .map(|e| format!(" (driving it: {e})"))
                .unwrap_or_default();
            if !doubles.arrived(&declared.delivers) {
                failed.push(format!(
                    "{}: {} did not arrive{said}",
                    component.name,
                    name_of(&declared.delivers)
                ));
            }
        }
    }
    (failed, silent, checked)
}

/// What a source reads of its configuration, every optional source left dormant.
fn source_key(doubles: &Doubles, key: &str) -> String {
    match key {
        "SPIRA_BROKER_SOCKET" => doubles.broker.socket().display().to_string(),
        "SPIRA_MAIL_READERS" => "concierge=".into(),
        "SPIRA_MAIL" => doubles.dir.path().join("mail").display().to_string(),
        "SPIRA_FORGE_HOOK_MAX_BYTES"
        | "SPIRA_FORGE_HOOK_IO_SECS"
        | "SPIRA_FORGE_HOOK_MAX_CONNS"
        | "SPIRA_FORGE_HOOK_FUNNEL_PORT" => "1".into(),
        "SPIRA_CTX_WARN" | "SPIRA_CTX_HIGH" | "SPIRA_CTX_LIMIT" | "SPIRA_CTX_IDLE" => "1".into(),
        _ => String::new(),
    }
}

#[test_id(t8ucoqr)]
#[test]
fn every_effect_a_hosted_component_declares_reaches_its_edge_through_the_composition_serve_builds()
{
    let doubles = Doubles::start();
    let settings = doubles.settings();
    let hosted = compose(&settings, doubles.edges());
    let (failed, silent, checked) = undelivered(&doubles, &hosted, &settings);
    println!("components declaring no effect: {}", silent.join(", "));
    assert!(checked > 0, "the composition declared nothing to assert");
    assert!(
        failed.is_empty(),
        "declared effects that did not arrive:\n{}",
        failed.join("\n")
    );
}

#[test_id(t6otywl)]
#[test]
fn the_sources_serve_starts_are_the_ones_the_composition_builds_over_its_unit_backend() {
    let doubles = Doubles::start();
    let settings = doubles.settings();
    let hosted = compose(&settings, doubles.edges());
    let cfg = |k: &str| -> Result<String, String> { Ok(source_key(&doubles, k)) };
    let sources = hosted
        .sources(&settings, &cfg, None, Default::default())
        .unwrap();
    for name in [
        "mail.arrived",
        "unit.ran",
        "file.changed",
        "topic.changed",
        "forge.changed",
    ] {
        assert!(
            sources.names().iter().any(|n| *n == name),
            "{name} is not among {:?}",
            sources.names()
        );
    }
}

#[test_id(t6u11hy)]
#[test]
fn a_topic_published_on_the_broker_arrives_through_the_sources_the_composition_builds() {
    let doubles = Doubles::start();
    let mut settings = doubles.settings();
    settings.topics = vec!["probe/+".into()];
    // Started sources write here.
    settings.run_dir = doubles.dir.path().join("run");
    let hosted = compose(&settings, doubles.edges());
    let socket = doubles.broker.socket().to_path_buf();
    testkit::broker::retain(&socket, &[("probe/state".into(), "stood".into())]);
    let cfg = |k: &str| -> Result<String, String> { Ok(source_key(&doubles, k)) };
    let sources = hosted
        .sources(&settings, &cfg, None, Default::default())
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let heard = rt.block_on(async {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let _running = sources.start(tx);
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let said = rx.recv().await.expect("the sources run");
                if said.kind.tag.as_str() == runtime::TOPIC_CHANGED {
                    return runtime::TopicChanged::parse(&said.kind.body).unwrap();
                }
            }
        })
        .await
        .expect("the retained value reaches the engine")
    });
    assert_eq!(
        (heard.topic.as_str(), heard.payload.as_str()),
        ("probe/state", "stood")
    );
}

#[test_id(tpme6zo)]
#[test]
fn the_gate_workers_claim_and_settle_are_each_retained_on_the_jobs_gate_topic() {
    use spira_runtime::tasks::a::gate_worker::{Filing, Job, SlotJob, CLAIM, COMPLETE};
    let doubles = Doubles::start();
    let settings = doubles.settings();
    let hosted = compose(&settings, doubles.edges());
    let queued = landing_pass::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false);
    landing_pass::gateq::GateQueue::new(&settings.world.run_dir)
        .enqueue(&queued)
        .unwrap();
    let job = Job {
        repo: queued.repo.clone(),
        branch: queued.branch.clone(),
        tip: queued.tip.clone(),
        bead: queued.bead.clone(),
        fix: false,
        express: false,
        priority: 2,
        enqueued_ms: 0,
    };
    let said = || -> Vec<(String, String)> {
        doubles
            .broker
            .retained("gate/spira/sp-a")
            .into_iter()
            .map(|(topic, payload)| {
                let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
                (topic, v["phase"].as_str().unwrap_or_default().to_string())
            })
            .collect()
    };
    let at = |phase: &str| vec![("gate/spira/sp-a".to_string(), phase.to_string())];

    run_with(
        &hosted,
        CLAIM,
        &SlotJob {
            slot: 0,
            job: job.clone(),
        },
    )
    .unwrap();
    assert_eq!(said(), at("claimed"));

    let out = doubles.dir.path().join("leg.out");
    std::fs::write(&out, "gate: VERDICT=PASS branch=spira/sp-a repo=spira\n").unwrap();
    run_with(
        &hosted,
        COMPLETE,
        &Filing {
            slot: 0,
            job,
            rc: Some(0),
            out_path: out.display().to_string(),
            started_ms: 1,
            finished_ms: 2,
        },
    )
    .unwrap();
    assert_eq!(said(), at("verdict"));
}

#[test_id(t12b93g)]
#[test]
fn the_watch_towers_wanted_sweep_is_retained_on_the_ops_pass_topic_with_its_prompt() {
    use spira_runtime::tasks::d::watch_tower::{Prompt, PROMPT};
    let doubles = Doubles::start();
    let hosted = compose(&doubles.settings(), doubles.edges());
    let sweep = |text: &str| {
        let prompt = Prompt {
            text: text.into(),
            lapsed_now: None,
        };
        run_with(&hosted, PROMPT, &prompt).unwrap();
        let retained = doubles.broker.retained("persona/ops/pass");
        let [(_, payload)] = &retained[..] else {
            panic!("nothing is retained: {retained:?}")
        };
        let v: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert!(v["at"].as_u64().is_some(), "{v}");
        (v["state"].clone(), v["prompt"].clone())
    };
    let rendered = "## Spira pipeline, T1\n## Your task\n";
    assert_eq!(sweep(rendered), ("wanted".into(), rendered.into()));
    assert_eq!(
        sweep("SWEEP:NOMINAL lapsed=0 nv_worst=0\n"),
        ("nominal".into(), serde_json::Value::Null),
        "a nominal sweep wants none"
    );
}

#[test_id(t2bikx1)]
#[test]
fn each_persona_rows_real_observe_reads_the_pass_its_handler_hands_it() {
    use spira_runtime::tasks::f::{persona_ops, trigger_groom, trigger_mimir};
    let doubles = Doubles::start();
    let settings = doubles.settings();
    let hosted = compose(&settings, doubles.edges());
    let handed = |name: &str, registration, effect: &str, topic: &str, said: serde_json::Value| {
        let row = spira_runtime::tasks::all()
            .find(|t| t.name == name)
            .expect("the row");
        let reg = spira_runtime::waking(row, &settings, registration);
        let mut rig = runtime::taskrig::TaskRig::new(1, reg)
            .unwrap()
            .with_sweep()
            .double(effect, |_| Err("not answered here".into()));
        let change = runtime::TopicChanged {
            topic: topic.into(),
            payload: said.to_string(),
        };
        rig.deliver(runtime::TOPIC_STREAM, change.kind()).unwrap();
        rig.tick(row.stream(), (row.boot)().2).unwrap();
        let asked = rig.requested().iter().rfind(|q| q.name == effect);
        asked.expect("the observe is asked").input.clone()
    };
    let observed = |effect: &str, input: String| {
        let answer = hosted
            .run(effect, &input)
            .unwrap_or_else(|e| panic!("{effect}: {e}"));
        serde_json::from_str::<serde_json::Value>(&answer).unwrap()
    };
    let finished = serde_json::json!({"state": "finished", "at": 1_234, "session": "brokkr"});

    let groom = trigger_groom::TriggerGroom::from_settings(&settings).unwrap();
    let input = handed(
        trigger_groom::NAME,
        groom.registration(),
        trigger_groom::OBSERVE,
        spira_pub::persona::GROOM_TOPIC,
        finished.clone(),
    );
    let snap = observed(trigger_groom::OBSERVE, input);
    assert_eq!(snap["lastpass"], 1_234, "{snap}");

    // Its runner needs a configured release, so its input is read as the type the runner reads.
    let mimir = trigger_mimir::TriggerMimir::from_settings(&settings).unwrap();
    let input = handed(
        trigger_mimir::NAME,
        mimir.registration(),
        trigger_mimir::OBSERVE,
        spira_pub::persona::MIMIR_TOPIC,
        finished,
    );
    let look: trigger_groom::Look = serde_json::from_str(&input).unwrap();
    assert_eq!(look.lastpass, 1_234);

    let ops = persona_ops::PersonaOps::from_settings(&settings).unwrap();
    let input = handed(
        persona_ops::NAME,
        ops.registration(),
        persona_ops::OBSERVE,
        spira_pub::persona::OPS_TOPIC,
        serde_json::json!({"state": "wanted", "at": 1_234, "prompt": "## head\nbody"}),
    );
    let snap = observed(persona_ops::OBSERVE, input);
    assert_eq!(
        (&snap["prompt_head"], &snap["prompt"]),
        (&"## head".into(), &"## head\nbody".into()),
        "{snap}"
    );
}
