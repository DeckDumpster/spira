//! A row's declared topics, end to end: the real `topic.changed` source over a scripted broker,
//! into the real engine and metrics sink; and the real client against a real broker.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::changes::ScriptedChanges;
use runtime::host::Submit;
use runtime::ports::VirtualClock;
use runtime::sources::Sources;
use runtime::{
    Command, Ctx, Engine, Event, EventKind, EventKindTag, Executor, Handler, MemJournal,
    Projection, Registration, TopicChanged, TopicFeed, TOPIC_CHANGED, TOPIC_FEED,
};
use spira_runtime::sink::{OtlpSink, TASK_RUNS_TOTAL};
use spira_runtime::sources::topic::{Broker, Message, Pending, TopicSource};
use spira_runtime::tasks::{self, Reads, Task};
use tokio::sync::{mpsc, Notify};

const BOOT_AT_MS: u64 = 1_000;
const FAILSAFE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Wire {
    down: bool,
    retained: BTreeMap<String, String>,
    session: Option<mpsc::UnboundedSender<Message>>,
}

/// The test's end of the scripted broker.
#[derive(Clone, Default)]
pub(crate) struct Scripted(Arc<Mutex<Wire>>, Arc<Notify>);

impl Scripted {
    pub(crate) fn publish(&self, topic: &str, payload: &str, retain: bool) {
        let mut wire = self.0.lock().unwrap();
        if retain {
            wire.retained.insert(topic.into(), payload.into());
        }
        if let Some(s) = &wire.session {
            s.send(Message {
                topic: topic.into(),
                payload: payload.into(),
                retain: false,
            })
            .unwrap();
        }
    }

    pub(crate) fn drop_broker(&self) {
        let mut wire = self.0.lock().unwrap();
        (wire.down, wire.session) = (true, None);
    }

    pub(crate) fn restore(&self) {
        self.0.lock().unwrap().down = false;
        self.1.notify_one();
    }
}

pub(crate) struct Link(
    pub(crate) Scripted,
    pub(crate) Option<mpsc::UnboundedReceiver<Message>>,
);

impl Broker for Link {
    fn connect<'a>(&'a mut self, filters: &'a [String]) -> Pending<'a, Result<(), String>> {
        let mut wire = self.0 .0.lock().unwrap();
        let answer = if wire.down {
            Err("connection refused".to_string())
        } else {
            let (tx, rx) = mpsc::unbounded_channel();
            // As a broker does: what it retains once for each filter that selects it, and only that.
            for filter in filters {
                for (topic, payload) in wire
                    .retained
                    .iter()
                    .filter(|(t, _)| spira_pub::topics::filter_selects(filter, t))
                {
                    tx.send(Message {
                        topic: topic.clone(),
                        payload: payload.clone().into(),
                        retain: true,
                    })
                    .unwrap();
                }
            }
            (wire.session, self.1) = (Some(tx), Some(rx));
            Ok(())
        };
        Box::pin(std::future::ready(answer))
    }

    fn next(&mut self) -> Pending<'_, Result<Message, String>> {
        Box::pin(async move {
            self.1
                .as_mut()
                .ok_or("not connected")?
                .recv()
                .await
                .ok_or_else(|| "the broker went away".to_string())
        })
    }

    fn returned(&mut self, _retry: Duration) -> Pending<'_, ()> {
        Box::pin(self.0 .1.notified())
    }
}

/// Each run of each row, with the topics it carried.
type Runs = Arc<Mutex<Vec<(&'static str, Vec<(String, String)>)>>>;

struct Probe(&'static str, [EventKindTag; 1], Runs);

impl Handler for Probe {
    fn interests(&self) -> &[EventKindTag] {
        &self.1
    }

    fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        let heard = ctx
            .delivered()
            .iter()
            .filter_map(|d| TopicChanged::from_delivery(d))
            .map(|c| (c.topic, c.payload))
            .collect();
        self.2.lock().unwrap().push((self.0, heard));
        vec![]
    }
}

fn row(name: &'static str, topics: &'static [&'static str]) -> Task {
    Task {
        name,
        topics,
        reads: Reads::None,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        period: None,
        cadence_ms: |_| 0,
        ..*tasks::all().next().unwrap()
    }
}

pub(crate) async fn next(rx: &mut mpsc::Receiver<Submit>) -> Submit {
    tokio::time::timeout(FAILSAFE, rx.recv())
        .await
        .expect("the source says it in time")
        .expect("the source is running")
}

struct Rig {
    engine: Engine,
    clock: VirtualClock,
    runs: Runs,
}

impl Rig {
    fn take(&mut self, said: Submit) {
        self.engine
            .submit(&said.id, &said.stream, said.kind)
            .unwrap();
        self.settle();
    }

    fn settle(&mut self) {
        self.engine.run_until_idle().unwrap();
        self.clock.advance(BOOT_AT_MS);
        self.engine.run_until_idle().unwrap();
    }

    fn ran(&mut self) -> Vec<(&'static str, Vec<(String, String)>)> {
        let mut ran = std::mem::take(&mut *self.runs.lock().unwrap());
        ran.sort();
        ran
    }
}

fn heard(topic: &str, payload: &str) -> Vec<(String, String)> {
    vec![(topic.to_string(), payload.to_string())]
}

fn feed(said: &Submit) -> bool {
    assert_eq!(
        said.kind.tag.as_str(),
        TOPIC_FEED,
        "{said:?}",
        said = said.kind
    );
    TopicFeed::parse(&said.kind.body).unwrap().up
}

async fn scenario(sink: Arc<OtlpSink>) {
    let rows: &'static [Task] = Box::leak(Box::new([
        row("probe.y", &["x/+/y"]),
        row("probe.z", &["x/a/z"]),
        row("probe.state", &["s/state", "s/+"]),
    ]));
    let s = spira_runtime::settings::fixture();
    let runs = Runs::default();
    let regs: Vec<Registration> = rows
        .iter()
        .map(|t| {
            spira_runtime::waking(
                t,
                &s,
                Registration::new(t.name, Probe(t.name, [t.name], runs.clone())),
            )
        })
        .collect();
    let clock = VirtualClock::new(0);
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_sweep(3_600_000, changes)
        .with_sink(sink);
    // Each row's tick kind is its own name.
    for t in rows {
        engine.start_at(
            &format!("task.{}", t.name),
            EventKind::new(t.name, ""),
            BOOT_AT_MS,
        );
    }
    let mut rig = Rig {
        engine,
        clock,
        runs,
    };

    let broker = Scripted::default();
    broker.publish("s/state", "stood", true);
    let (tx, mut rx) = mpsc::channel(8);
    let mut sources = Sources::default();
    sources
        .register(Box::new(TopicSource {
            filters: tasks::topics_of(rows.iter()),
            broker: Some(Box::new(Link(broker.clone(), None))),
        }))
        .unwrap();
    sources.start(tx);

    let up = next(&mut rx).await;
    assert!(feed(&up));
    let retained = next(&mut rx).await;
    assert_eq!(retained.kind.tag.as_str(), TOPIC_CHANGED);
    rig.engine.submit(&up.id, &up.stream, up.kind).unwrap();
    rig.take(retained);
    assert_eq!(
        rig.ran(),
        [
            ("probe.state", heard("s/state", "stood")),
            ("probe.y", vec![]),
            ("probe.z", vec![])
        ],
        "what stood before the start runs its row once"
    );

    broker.publish("x/a/y", "one", false);
    let said = next(&mut rx).await;
    assert_eq!(
        TopicChanged::parse(&said.kind.body).unwrap().topic,
        "x/a/y",
        "the retained value two filters select was said once"
    );
    rig.take(said);
    assert_eq!(rig.ran(), [("probe.y", heard("x/a/y", "one"))]);

    broker.publish("x/a/z", "two", false);
    rig.take(next(&mut rx).await);
    assert_eq!(
        rig.ran(),
        [("probe.z", heard("x/a/z", "two"))],
        "x/+/y does not select x/a/z"
    );

    broker.drop_broker();
    assert!(!feed(&next(&mut rx).await));
    broker.restore();
    let back = next(&mut rx).await;
    assert!(feed(&back));
    rig.take(back);
    assert_eq!(rig.ran(), []);
    rig.take(next(&mut rx).await);
    assert_eq!(
        rig.ran(),
        [("probe.state", heard("s/state", "stood"))],
        "a resubscribe says what stands again"
    );
}

#[test_id(t00xice)]
#[test]
fn a_row_runs_for_each_message_its_topics_select_and_for_what_stands_at_each_subscribe() {
    let dir = testkit::TempDir::new("topic-wakes");
    let ((), samples) = spira_otel::metrics::fixture::capture(|metrics| {
        let sink = Arc::new(OtlpSink::with_metrics(
            spira_otel::logs::LogSink::new(dir.path(), "svc"),
            64,
            metrics.clone(),
            false,
        ));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(scenario(sink.clone()));
        drop(rt);
        Arc::into_inner(sink).expect("the engine is gone").close();
    });
    let mut pushed: Vec<(&str, &str)> = samples
        .iter()
        .filter(|s| s.name == TASK_RUNS_TOTAL)
        .map(|s| (s.label("task").unwrap(), s.label("cause").unwrap()))
        .collect();
    pushed.sort();
    assert_eq!(
        pushed,
        [
            ("probe.state", "topic"),
            ("probe.state", "topic"),
            ("probe.y", "boot"),
            ("probe.y", "topic"),
            ("probe.z", "boot"),
            ("probe.z", "topic")
        ]
    );
}

#[test_id(t9t91s3)]
#[test]
fn a_write_of_world_halted_wakes_no_row_and_a_delivered_world_state_runs_trigger_groom_once() {
    // Longer than any row's gap between two runs.
    const PAST_EVERY_GAP_MS: u64 = 86_400_000;
    let s = spira_runtime::settings::fixture();
    let runs = Runs::default();
    let regs: Vec<Registration> = tasks::all()
        .map(|t| {
            let only_causes = Task { period: None, ..*t };
            spira_runtime::waking(
                &only_causes,
                &s,
                Registration::new(t.name, Probe(t.name, [t.name], runs.clone())),
            )
        })
        .collect();
    let clock = VirtualClock::new(0);
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_sweep(10 * PAST_EVERY_GAP_MS, changes);
    for t in tasks::all() {
        engine.start_at(
            &format!("task.{}", t.name),
            EventKind::new(t.name, ""),
            BOOT_AT_MS,
        );
    }
    let settle = |engine: &mut Engine| {
        engine.run_until_idle().unwrap();
        clock.advance(PAST_EVERY_GAP_MS);
        engine.run_until_idle().unwrap();
        std::mem::take(&mut *runs.lock().unwrap())
    };
    assert!(
        settle(&mut engine).iter().any(|r| r.0 == "trigger.groom"),
        "positive control: the row booted"
    );

    let written = runtime::FileChanged {
        seq: 1,
        paths: vec![s.world.run_dir.join("world.halted").display().to_string()],
        ..Default::default()
    }
    .submit();
    engine
        .submit(&written.id, &written.stream, written.kind)
        .unwrap();
    let woken: Vec<&str> = settle(&mut engine).iter().map(|r| r.0).collect();
    assert_eq!(woken, Vec::<&str>::new());

    let change = TopicChanged {
        topic: spira_pub::topics::WORLD_STATE.into(),
        payload: "{}".into(),
    };
    engine
        .submit("topic.changed/1", runtime::TOPIC_STREAM, change.kind())
        .unwrap();
    let groomed = settle(&mut engine)
        .iter()
        .filter(|r| r.0 == "trigger.groom")
        .count();
    assert_eq!(groomed, 1);
}

#[test_id(tqb8ekl)]
#[test]
fn each_small_state_topic_runs_watch_tower_once_and_a_write_of_a_published_file_wakes_no_row() {
    const PAST_EVERY_GAP_MS: u64 = 86_400_000;
    let s = spira_runtime::settings::fixture();
    let runs = Runs::default();
    let regs: Vec<Registration> = tasks::all()
        .map(|t| {
            let only_causes = Task { period: None, ..*t };
            spira_runtime::waking(
                &only_causes,
                &s,
                Registration::new(t.name, Probe(t.name, [t.name], runs.clone())),
            )
        })
        .collect();
    let clock = VirtualClock::new(0);
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_sweep(100 * PAST_EVERY_GAP_MS, changes);
    for t in tasks::all() {
        engine.start_at(
            &format!("task.{}", t.name),
            EventKind::new(t.name, ""),
            BOOT_AT_MS,
        );
    }
    let settle = |engine: &mut Engine| {
        engine.run_until_idle().unwrap();
        clock.advance(PAST_EVERY_GAP_MS);
        engine.run_until_idle().unwrap();
        std::mem::take(&mut *runs.lock().unwrap())
    };
    assert!(
        settle(&mut engine).iter().any(|r| r.0 == "watch.tower"),
        "positive control: the row booted"
    );

    for (seq, file) in ["queue-throttled", "gate-yield", "noverdict", "lapsed"]
        .iter()
        .enumerate()
    {
        let written = runtime::FileChanged {
            seq: seq as u64 + 1,
            paths: vec![s.world.run_dir.join(file).display().to_string()],
            ..Default::default()
        }
        .submit();
        engine
            .submit(&written.id, &written.stream, written.kind)
            .unwrap();
        let woken: Vec<&str> = settle(&mut engine).iter().map(|r| r.0).collect();
        assert_eq!(woken, Vec::<&str>::new(), "{file}");
    }

    // A lift publishes empty, and wakes as the set did.
    for (n, (topic, payload)) in [
        ("gate/spira/yield/record", "{}"),
        ("gate/spira/sp-a/noverdict", "{}"),
        ("throttle/queue", "{}"),
        ("throttle/queue", ""),
        ("claim/sp-a/lapsed", "{}"),
    ]
    .into_iter()
    .enumerate()
    {
        let change = TopicChanged {
            topic: topic.into(),
            payload: payload.into(),
        };
        engine
            .submit(
                &format!("topic.changed/{n}"),
                runtime::TOPIC_STREAM,
                change.kind(),
            )
            .unwrap();
        let mut woken: Vec<&str> = settle(&mut engine).iter().map(|r| r.0).collect();
        woken.sort();
        let want: &[&str] = if topic == "throttle/queue" {
            &["sentinel-call", "watch.tower"]
        } else {
            &["watch.tower"]
        };
        assert_eq!(woken, want, "{topic} {payload:?}");
    }
}

async fn payload_of(rx: &mut mpsc::Receiver<Submit>) -> String {
    let said = next(rx).await;
    assert_eq!(said.kind.tag.as_str(), TOPIC_CHANGED, "{}", said.kind.body);
    TopicChanged::parse(&said.kind.body).unwrap().payload
}

#[test_id(tf5euqu)]
#[test]
fn the_client_hears_a_real_broker_and_hears_it_again_after_the_broker_is_gone() {
    let mut broker = testkit::broker::Broker::up();
    let socket = broker.socket().to_path_buf();
    testkit::broker::retain(&socket, &[("s/state".into(), "before".into())]);
    let cfg = |k: &str| -> Result<String, String> {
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
    let (tx, mut rx) = mpsc::channel(8);
    let mut sources = Sources::default();
    sources
        .register(Box::new(
            TopicSource::configured(&cfg, vec!["s/+".into()]).unwrap(),
        ))
        .unwrap();
    rt.block_on(async {
        sources.start(tx);
        assert!(feed(&next(&mut rx).await));
        assert_eq!(payload_of(&mut rx).await, "before");
        broker.stop();
        assert!(!feed(&next(&mut rx).await));
        broker.restart();
        assert!(feed(&next(&mut rx).await));
        let at = socket.clone();
        tokio::task::spawn_blocking(move || {
            testkit::broker::retain(&at, &[("s/state".into(), "after".into())])
        })
        .await
        .unwrap();
        assert_eq!(payload_of(&mut rx).await, "after");
    });
}

#[test_id(t7h41w8)]
#[test]
fn a_broker_that_never_acknowledges_the_subscription_is_said_unreachable() {
    use std::io::{Read, Write};
    let dir = testkit::TempDir::new("topic-mute");
    let socket = dir.path().join("s");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mute = std::thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        // The deadline bounds the whole dial, so a loaded box may see the client hang up at any step.
        // CONNACK, success, no properties; then nothing.
        let _ = client.write_all(&[0x20, 0x03, 0x00, 0x00, 0x00]);
        let mut buf = [0u8; 1024];
        while client.read(&mut buf).is_ok_and(|n| n > 0) {}
    });
    let mut broker = spira_runtime::sources::topic::Mqtt::new(&socket);
    broker.deadline = Duration::from_millis(200);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let why = rt
        .block_on(async {
            tokio::time::timeout(FAILSAFE, broker.connect(&["s/+".to_string()])).await
        })
        .expect("the dial gives up")
        .unwrap_err();
    assert!(why.contains("did not acknowledge"), "{why}");
    drop(broker);
    drop(rt);
    mute.join().unwrap();
}

#[test_id(tpxzakh)]
#[test]
fn a_store_server_restart_runs_writer_grants_once_by_its_topic_and_its_socket_file_wakes_no_row() {
    let dir = testkit::TempDir::new("serve-wakes");
    let socket = dir.path().join("lc.sock");
    let mut s = spira_runtime::settings::fixture();
    s.lc_socket = socket.clone();
    let rows: &'static [Task] = Box::leak(
        tasks::all()
            .map(|t| Task {
                cadence_ms: |_| 0,
                period: None,
                ..*t
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let runs = Runs::default();
    let regs: Vec<Registration> = rows
        .iter()
        .map(|t| {
            spira_runtime::waking(
                t,
                &s,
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
    let mut rig = Rig {
        engine,
        clock,
        runs,
    };
    rig.clock.advance(BOOT_AT_MS);
    rig.settle();
    rig.ran();

    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    std::fs::remove_file(&socket).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let remade = runtime::FileChanged {
        seq: 1,
        paths: vec![socket.display().to_string()],
        overflow: false,
        ..Default::default()
    };
    rig.engine
        .submit("socket-remade", runtime::event::FILE_STREAM, remade.kind())
        .unwrap();
    rig.settle();
    assert_eq!(rig.ran(), [], "the socket file woke a row");

    let said = TopicChanged {
        topic: "serve/spira-lc".into(),
        payload: "{}".into(),
    };
    rig.engine
        .submit("served", runtime::event::TOPIC_STREAM, said.kind())
        .unwrap();
    rig.settle();
    assert_eq!(
        rig.ran(),
        [("writer-grants", heard("serve/spira-lc", "{}"))]
    );
}
