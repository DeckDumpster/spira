//! `scheduler firings <secs>` over the control socket: each run an engine begins is counted once, under what began it.

use spira_runtime::status;

use std::sync::Arc;

use runtime::engine::StatusBoard;
use runtime::event::{FileChanged, StoreChanged, FILE_STREAM, STORE_STREAM};
use runtime::journal::MemJournal;
use runtime::ports::VirtualClock;
use runtime::socket::{answer, lc_call};
use runtime::*;

/// Ticks on `tag`; on its boot tick it arms an `alarm` timer and sends `ping` to the `sink` stream when asked to.
struct Task {
    tag: &'static str,
    alarm: bool,
    ping: bool,
    interests: Vec<EventKindTag>,
}

impl Handler for Task {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        let mut cmds = vec![];
        if ev.kind.tag == self.tag {
            cmds.push(Command::Timer {
                at: ev.at + 30_000,
                kind: EventKind::new(self.tag, "again"),
            });
            if ev.kind.body.is_empty() && self.alarm {
                cmds.push(Command::Timer {
                    at: ev.at + 5_000,
                    kind: EventKind::new("alarm", ""),
                });
            }
            if ev.kind.body.is_empty() && self.ping {
                cmds.push(Command::EmitTo {
                    stream: StreamKey("sink".into()),
                    kind: EventKind::new("ping", ""),
                });
            }
        }
        cmds
    }
}

fn task(tag: &'static str, alarm: bool, ping: bool, wake: runtime::event::Wake) -> Registration {
    let mut interests = vec![tag];
    if alarm {
        interests.push("alarm");
    }
    Registration::new(
        tag,
        Task {
            tag,
            alarm,
            ping,
            interests,
        },
    )
    .with_wake(wake)
}

fn reads(prefix: &'static str) -> runtime::event::Wake {
    runtime::event::Wake {
        reads: vec![prefix],
        ..Default::default()
    }
}

fn ask(path: &std::path::Path, secs: &str) -> serde_json::Value {
    serde_json::from_str(&lc_call(path, &["scheduler", "firings", secs]).unwrap()).unwrap()
}

fn row<'a>(doc: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    doc["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
}

fn details(doc: &serde_json::Value, name: &str) -> Vec<(String, String, u64)> {
    row(doc, name).map_or(vec![], |t| {
        t["by_detail"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["kind"].as_str().unwrap().into(),
                    d["detail"].as_str().unwrap().into(),
                    d["runs"].as_u64().unwrap(),
                )
            })
            .collect()
    })
}

#[test_id(tkv1f2x)]
#[test]
fn every_run_is_counted_once_under_the_event_that_began_it_and_a_window_holds_only_what_it_covers()
{
    let (clock, changes) = (
        VirtualClock::new(0),
        Arc::new(runtime::changes::ScriptedChanges::default()),
    );
    changes.set(1);
    let board = Arc::new(StatusBoard::default());
    let regs = vec![
        task(
            "pollster",
            false,
            false,
            runtime::event::Wake {
                reads: vec!["x/"],
                period_ms: Some(30_000),
                ..Default::default()
            },
        ),
        task("alarmist", true, false, Default::default()),
        task("reader", false, false, reads("bead/")),
        task(
            "watcher",
            false,
            false,
            runtime::event::Wake {
                files: vec!["d".into()],
                ..Default::default()
            },
        ),
        task(
            "unitary",
            false,
            false,
            runtime::event::Wake {
                units: vec!["x.service".into()],
                ..Default::default()
            },
        ),
        task("emitter", false, true, Default::default()),
        Registration::new(
            "receiver",
            Task {
                tag: "receiver",
                alarm: false,
                ping: false,
                interests: vec!["ping"],
            },
        ),
    ];
    let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_sweep(60_000, changes.clone())
        .with_status_board(board.clone());
    for s in [
        "pollster", "alarmist", "reader", "watcher", "unitary", "emitter",
    ] {
        e.start(s, EventKind::new(s, ""));
    }
    let submit: status::SubmitFn = Arc::new(|_: &str, _: &str, _: EventKind| Ok(()));
    let dir = testkit::TempDir::new("firings-sock");
    let path = dir.path().join("control.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let control = status::Control::new(board.clone(), submit, Arc::new(clock.clone()));
    std::thread::spawn(move || answer(&listener, &|argv| control.respond(argv)));

    let step = |e: &mut Engine, at: u64| {
        clock.advance_to(at);
        e.run_until_idle().unwrap();
    };
    step(&mut e, 0);
    step(&mut e, 5_000);
    e.submit(
        "s1",
        STORE_STREAM,
        StoreChanged {
            rev: 1,
            keys: vec!["bead/1".into()],
            reload: false,
            ..Default::default()
        }
        .kind(),
    )
    .unwrap();
    step(&mut e, 10_000);
    step(&mut e, 30_000);
    e.submit(
        "f1",
        FILE_STREAM,
        FileChanged {
            seq: 1,
            paths: vec!["d/x".into()],
            overflow: false,
            ..Default::default()
        }
        .kind(),
    )
    .unwrap();
    step(&mut e, 45_000);
    let ran = runtime::units::UnitRan {
        handle: runtime::units::UnitHandle::named("x.service"),
        exit: runtime::units::Exit::Code(0),
        duration_ms: 1,
    }
    .event_kind();
    e.submit("u1", "units", ran).unwrap();
    step(&mut e, 50_000);
    changes.set(7);
    step(&mut e, 60_000);
    step(&mut e, 62_000);

    let all = ask(&path, "600");
    type Causes = Vec<(&'static str, &'static str, u64)>;
    let want: Vec<(&str, Causes)> = vec![
        (
            "pollster",
            vec![("boot", "pollster", 1), ("period", "pollster", 2)],
        ),
        (
            "alarmist",
            vec![("boot", "alarmist", 1), ("timer", "alarm", 1)],
        ),
        (
            "reader",
            vec![
                ("boot", "reader", 1),
                ("store", "bead/1", 1),
                ("sweep", "", 1),
            ],
        ),
        ("watcher", vec![("boot", "watcher", 1), ("file", "d/x", 1)]),
        (
            "unitary",
            vec![("boot", "unitary", 1), ("unit", "x.service", 1)],
        ),
        ("emitter", vec![("boot", "emitter", 1)]),
        ("receiver", vec![("event", "emitter", 1)]),
    ];
    for (name, details_want) in want {
        let mut got = details(&all, name);
        got.sort();
        let mut w: Vec<(String, String, u64)> = details_want
            .into_iter()
            .map(|(k, d, n)| (k.into(), d.into(), n))
            .collect();
        w.sort();
        assert_eq!(got, w, "{name}: {all}");
        assert_eq!(
            row(&all, name).unwrap()["runs"],
            w.iter().map(|d| d.2).sum::<u64>(),
            "{name} is counted once per run"
        );
    }
    assert_eq!(
        all["held_secs"], 62,
        "the record holds the process's life so far"
    );

    let recent = ask(&path, "20");
    assert_eq!(recent["since_secs"], 20);
    assert_eq!(recent["held_secs"], 20);
    assert_eq!(
        details(&recent, "watcher"),
        vec![("file".to_string(), "d/x".to_string(), 1)],
        "a run 17 s old is inside 20 s"
    );
    assert_eq!(
        details(&recent, "reader"),
        vec![("sweep".to_string(), String::new(), 1)],
        "the boot and the store run are older than the window"
    );
    assert_eq!(
        details(&recent, "pollster"),
        vec![("period".to_string(), "pollster".to_string(), 1)],
        "its boot and first period are older, its second is not"
    );
    assert!(row(&recent, "alarmist").is_none(), "{recent}");

    let long = ask(&path, "7200");
    assert_eq!(
        (long["since_secs"].as_u64(), long["held_secs"].as_u64()),
        (Some(7200), Some(62)),
        "a window past what is held says how much is"
    );
    assert_eq!(long["tasks"], all["tasks"]);

    let refused = lc_call(&path, &["scheduler", "firings", "soon"]).unwrap_err();
    assert!(refused.is_refused(), "{refused}");
}

struct Rig {
    e: Engine,
    clock: VirtualClock,
    path: std::path::PathBuf,
    sink: Arc<runtime::wide::MemSink>,
    submitted: std::sync::mpsc::Receiver<(String, String, EventKind)>,
    _dir: testkit::TempDir,
}

impl Rig {
    fn new() -> Self {
        let clock = VirtualClock::new(0);
        let (board, sink) = (
            Arc::new(StatusBoard::default()),
            runtime::wide::MemSink::new(),
        );
        let regs = vec![
            task("alpha", false, false, Default::default()),
            task("beta", false, false, Default::default()),
        ];
        let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1)
            .unwrap()
            .with_status_board(board.clone())
            .with_sink(sink.clone());
        for s in ["alpha", "beta"] {
            e.start(s, EventKind::new(s, ""));
        }
        let (tx, submitted) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let submit: status::SubmitFn = Arc::new(move |id: &str, stream: &str, kind: EventKind| {
            tx.lock()
                .unwrap()
                .send((id.into(), stream.into(), kind))
                .map_err(|e| e.to_string())
        });
        let dir = testkit::TempDir::new("look-sock");
        let path = dir.path().join("control.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let control = status::Control::new(board, submit, Arc::new(clock.clone()));
        std::thread::spawn(move || answer(&listener, &|argv| control.respond(argv)));
        e.run_until_idle().unwrap();
        Rig {
            e,
            clock,
            path,
            sink,
            submitted,
            _dir: dir,
        }
    }

    fn look(&mut self, args: &[&str]) -> std::result::Result<String, runtime::RuntimeError> {
        let argv: Vec<&str> = ["scheduler", "look"]
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        let answered = lc_call(&self.path, &argv);
        while let Ok((id, stream, kind)) = self.submitted.try_recv() {
            self.clock.advance(1_000);
            self.e.submit(&id, &stream, kind).unwrap();
            self.e.run_until_idle().unwrap();
        }
        answered
    }

    fn looks(&self) -> Vec<(String, String)> {
        let runs = self.sink.records();
        let looked = runs.iter().filter(|r| {
            r.get("unit") == Some(&runtime::engine::RUN_UNIT.into())
                && r.get("cause") == Some(&"look".into())
        });
        looked
            .map(|r| {
                (
                    format!("{:?}", r["task"]),
                    format!("{:?}", r["cause.detail"]),
                )
            })
            .collect()
    }
}

#[test_id(tg9zcrl)]
#[test]
fn a_look_runs_the_named_task_once_under_its_own_cause_and_records_who_and_why() {
    let mut l = Rig::new();
    l.look(&[
        "--task",
        "alpha",
        "--actor",
        "ada",
        "--reason",
        "restored the store",
    ])
    .unwrap();
    let doc = ask(&l.path, "600");
    assert_eq!(
        details(&doc, "alpha"),
        vec![
            ("boot".to_string(), "alpha".to_string(), 1),
            ("look".to_string(), "ada: restored the store".to_string(), 1)
        ],
        "{doc}"
    );
    assert_eq!(
        details(&doc, "beta"),
        vec![("boot".to_string(), "beta".to_string(), 1)],
        "{doc}"
    );
    let looks = l.looks();
    assert_eq!(looks.len(), 1, "{looks:?}");
    assert!(
        looks[0].0.contains("alpha")
            && looks[0].1.contains("ada")
            && looks[0].1.contains("restored the store"),
        "{looks:?}"
    );
}

#[test_id(tea9a95)]
#[test]
fn a_look_at_all_runs_every_task_once() {
    let mut l = Rig::new();
    l.look(&["--all", "--actor", "ada", "--reason", "r"])
        .unwrap();
    let doc = ask(&l.path, "600");
    for name in ["alpha", "beta"] {
        assert_eq!(row(&doc, name).unwrap()["by_kind"]["look"], 1, "{doc}");
        assert_eq!(row(&doc, name).unwrap()["runs"], 2, "{doc}");
    }
}

#[test_id(twyqm83)]
#[test]
fn a_malformed_look_is_refused_with_the_fix_and_runs_nothing() {
    let mut l = Rig::new();
    let cases: [(&[&str], &str); 6] = [
        (
            &["--task", "nope", "--actor", "a", "--reason", "r"],
            "alpha, beta",
        ),
        (&["--task", "alpha", "--actor", "a"], "--reason"),
        (
            &["--task", "alpha", "--all", "--actor", "a", "--reason", "r"],
            "exactly one",
        ),
        (&["alpha", "--actor", "a", "--reason", "r"], "--task alpha"),
        (&["--task", "alpha", "--reason", "r"], "--actor"),
        (&["--actor", "a", "--reason", "r"], "exactly one"),
    ];
    for (args, fix) in cases {
        let refused = l.look(args).unwrap_err();
        assert!(refused.0.contains(fix), "{args:?}: {refused}");
    }
    let doc = ask(&l.path, "600");
    assert!(
        l.looks().is_empty() && row(&doc, "alpha").unwrap()["by_kind"].get("look").is_none(),
        "{doc}"
    );
}
