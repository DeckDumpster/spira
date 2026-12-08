//! The row engine hosted by the `reconciler` task: what wakes a registered row, what the backstop
//! runs, and what a restart keeps, through the real engine and host on virtual time, with the
//! record on a control store in a SQLite file served behind `spira-lc`'s door.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use reconciler_engine::table::{
    Awaiting, Judgement, MemIncidents, Observation, Reads, Row, Stepped,
};
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources, UNITS_STREAM};
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime::{
    EffectSpec, FileChanged, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink,
    StoreChanged,
};
use serde_json::json;
use spira_lc::door::MemoryDoor;
use spira_runtime::row_host::{RowHost, RowSource};
use spira_runtime::settings::{fixture, Settings};
use spira_runtime::watchers::reconciler_rows::PASS;
use spira_runtime::{open_engine, start_tasks, Effects};
use spira_store::lc_call::LcClient;
use state_store_sqlite::SqliteBackend;

const NOW: u64 = 1_794_294_300_000;
const HORIZON_MS: u64 = 120_000;
const WATCHED_FILE: &str = "watched/one.json";
const UNIT: &str = "probe.service";

struct TestRow {
    name: String,
    reads: Reads,
    gap: Arc<AtomicU64>,
    steps: Arc<Mutex<Vec<String>>>,
}

impl Row for TestRow {
    fn name(&self) -> &str {
        &self.name
    }

    fn desired(&self) -> Option<serde_json::Value> {
        Some(json!(0))
    }

    fn observe(&self) -> Observation {
        Observation::Known(json!(self.gap.load(Ordering::SeqCst)))
    }

    fn gap(&self, _: &serde_json::Value, observed: &serde_json::Value) -> f64 {
        observed.as_f64().unwrap_or(f64::NAN)
    }

    fn resource(&self) -> String {
        format!("resource-of-{}", self.name)
    }

    fn step(&mut self, _: f64) -> Stepped {
        self.steps.lock().unwrap().push(self.name.clone());
        Stepped {
            label: "step".into(),
            expected_gap: 0.0,
            horizon_ms: HORIZON_MS,
        }
    }

    fn judge(&self, awaiting: &Awaiting, gap_now: f64) -> Judgement {
        if gap_now <= awaiting.expected_gap {
            Judgement::Effective
        } else {
            Judgement::Ineffectual
        }
    }

    fn reads(&self) -> Reads {
        self.reads.clone()
    }
}

/// Answers the row engine's pass through the real `Effects`, and every other effect with nothing to say.
struct Runner {
    effects: Effects,
}

impl EffectRunner for Runner {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        match spec.name.as_str() {
            PASS => self.effects.run(key, spec),
            _ => Ok(String::new()),
        }
    }
}

struct Rig {
    _dir: testkit::TempDir,
    socket: std::path::PathBuf,
    _door: MemoryDoor<SqliteBackend>,
    clock: VirtualClock,
    gap: Arc<AtomicU64>,
    steps: Arc<Mutex<Vec<String>>>,
    rows: Vec<(String, Reads)>,
    mode: runtime::Mode,
}

fn prefix(p: &str) -> Reads {
    Reads {
        prefixes: vec![p.into()],
        ..Reads::default()
    }
}

impl Rig {
    fn new(rows: Vec<(&str, Reads)>) -> Rig {
        let dir = testkit::TempDir::new("reconciler-rows");
        let socket = dir.path().join("lc.sock");
        let door = MemoryDoor::serve_file(&socket, &dir.path().join("control.db"))
            .expect("the control store opens");
        Rig {
            _dir: dir,
            socket,
            _door: door,
            clock: VirtualClock::new(NOW),
            gap: Arc::new(AtomicU64::new(5)),
            steps: Arc::default(),
            rows: rows.into_iter().map(|(n, r)| (n.to_string(), r)).collect(),
            mode: runtime::Mode::Act,
        }
    }

    fn settings(&self) -> Settings {
        let (gap, steps, rows) = (self.gap.clone(), self.steps.clone(), self.rows.clone());
        let mut s = fixture();
        s.lc_socket = self.socket.clone();
        s.task_modes
            .insert(spira_runtime::watchers::reconciler::NAME.into(), self.mode);
        s.reconciler_rows = RowSource::new(move || {
            rows.iter()
                .map(|(name, reads)| {
                    Box::new(TestRow {
                        name: name.clone(),
                        reads: reads.clone(),
                        gap: gap.clone(),
                        steps: steps.clone(),
                    }) as Box<dyn Row>
                })
                .collect()
        });
        s
    }

    /// A runtime started on this rig's clock and control store; each call is a restart.
    fn runtime(&self, deliveries: Vec<(u64, Submit)>) -> VirtualDriver {
        let s = self.settings();
        let host = RowHost::new(
            s.reconciler_table,
            s.reconciler_rows.clone(),
            Arc::new(self.clock.clone()),
            LcClient::socket(&self.socket),
            Box::new(MemIncidents::default()),
        );
        let runner = Arc::new(Runner {
            effects: Effects {
                row_host: Some(Arc::new(host)),
                ..Effects::default()
            },
        });
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        changes.set(1);
        let mut engine = open_engine(
            &s,
            MemJournal::new(),
            Arc::new(self.clock.clone()),
            Arc::new(NullMarker),
            Arc::new(NullSink),
            vec![],
            std::time::Duration::from_secs(10),
        )
        .unwrap()
        .with_sweep(3_600_000, changes);
        start_tasks(&mut engine);
        let mut sources = Sources::default();
        sources
            .register(Box::new(ScriptedSource::new(
                "rows.script",
                Arc::new(self.clock.clone()),
                deliveries,
            )))
            .unwrap();
        VirtualDriver::new(engine, self.clock.clone(), runner)
            .with_sources(sources)
            .unwrap()
    }

    fn stepped(&self) -> Vec<String> {
        let mut names = self.steps.lock().unwrap().clone();
        names.sort();
        names
    }

    fn kept(&self) -> Vec<String> {
        let said = LcClient::socket(&self.socket)
            .answer(&["reconciler-row", "list"])
            .expect("the store lists its rows");
        let mut rows: Vec<String> = serde_json::from_str::<Vec<serde_json::Value>>(&said)
            .unwrap()
            .iter()
            .map(|r| r["row"].as_str().unwrap().to_string())
            .collect();
        rows.sort();
        rows
    }
}

fn store_write(id: &str, key: &str) -> Submit {
    Submit::new(
        id,
        runtime::event::STORE_STREAM,
        StoreChanged {
            rev: 1,
            keys: vec![key.into()],
            reload: false,
            ..Default::default()
        }
        .kind(),
    )
}

fn file_write(id: &str, path: &str) -> Submit {
    Submit::new(
        id,
        runtime::event::FILE_STREAM,
        FileChanged {
            seq: 1,
            paths: vec![path.into()],
            overflow: false,
            ..Default::default()
        }
        .kind(),
    )
}

fn unit_ran(id: &str, unit: &str) -> Submit {
    let ran = UnitRan {
        handle: UnitHandle::named(unit),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    Submit::new(id, UNITS_STREAM, ran.event_kind())
}

fn forge_delivery(id: &str, kind: ForgeKind) -> Submit {
    Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        ForgeChanged {
            repository: "acme/widgets".into(),
            kind,
            number: Some(7),
        }
        .kind(),
    )
}

fn backstop_ms() -> u64 {
    fixture().reconciler_table.backstop_ms
}

#[test_id(tle2vyz)]
#[test]
fn a_store_write_under_a_prefix_a_row_reads_runs_that_row_and_no_other_and_a_write_under_no_row_prefix_runs_none(
) {
    let rig = Rig::new(vec![("alpha", prefix("alpha/")), ("beta", prefix("beta/"))]);
    let mut d = rig.runtime(vec![
        (NOW + 60_000, store_write("w1", "beta/key")),
        (NOW + 120_000, store_write("w2", "gamma/key")),
    ]);
    d.run_until(NOW + 30_000).unwrap();
    assert_eq!(
        rig.stepped(),
        Vec::<String>::new(),
        "no row runs because the runtime started"
    );
    d.run_until(NOW + 100_000).unwrap();
    assert_eq!(rig.stepped(), ["beta"]);
    d.run_until(NOW + 200_000).unwrap();
    assert_eq!(
        rig.stepped(),
        ["beta"],
        "a write under a prefix no row reads runs no row"
    );
}

#[test_id(tbi83jb)]
#[test]
fn a_file_a_unit_and_a_forge_delivery_each_run_only_the_row_that_reads_it() {
    let rows = vec![
        (
            "on-file",
            Reads {
                files: vec![WATCHED_FILE.into()],
                ..Reads::default()
            },
        ),
        (
            "on-unit",
            Reads {
                units: vec![UNIT.into()],
                ..Reads::default()
            },
        ),
        (
            "on-forge",
            Reads {
                forge: vec![ForgeKind::Check.as_str().into()],
                ..Reads::default()
            },
        ),
    ];
    let rig = Rig::new(rows);
    let deliveries = vec![
        (NOW + 60_000, file_write("f1", WATCHED_FILE)),
        (NOW + 120_000, unit_ran("u1", UNIT)),
        (NOW + 180_000, forge_delivery("g1", ForgeKind::Check)),
    ];
    let mut d = rig.runtime(deliveries);
    for (until, want) in [
        (NOW + 100_000, vec!["on-file"]),
        (NOW + 150_000, vec!["on-file", "on-unit"]),
        (NOW + 220_000, vec!["on-file", "on-forge", "on-unit"]),
    ] {
        d.run_until(until).unwrap();
        assert_eq!(rig.stepped(), want, "at {until}");
    }
}

#[test_id(t88u4fs)]
#[test]
fn the_backstop_period_runs_every_row_once_and_not_before() {
    let rig = Rig::new(vec![("alpha", prefix("alpha/")), ("beta", prefix("beta/"))]);
    let mut d = rig.runtime(vec![]);
    d.run_until(NOW + backstop_ms() - 1_000).unwrap();
    assert_eq!(rig.stepped(), Vec::<String>::new());
    d.run_until(NOW + backstop_ms() + 60_000).unwrap();
    assert_eq!(rig.stepped(), ["alpha", "beta"]);
}

#[test_id(tjy5k7k)]
#[test]
fn a_restart_takes_no_second_step_on_a_gap_still_waiting_to_be_judged_and_a_satisfied_gap_leaves_no_record(
) {
    let rig = Rig::new(vec![("alpha", prefix("alpha/"))]);
    let mut first = rig.runtime(vec![(NOW + 10_000, store_write("w1", "alpha/key"))]);
    first.run_until(NOW + 30_000).unwrap();
    assert_eq!(rig.stepped(), ["alpha"]);
    assert_eq!(
        rig.kept(),
        ["alpha"],
        "the step is kept on the control store"
    );
    drop(first);
    let at = rig.clock.now_ms();
    let mut second = rig.runtime(vec![(at + 10_000, store_write("w2", "alpha/key"))]);
    second.run_until(at + 40_000).unwrap();
    assert_eq!(
        rig.stepped(),
        ["alpha"],
        "the rebuilt runtime took no second step before the judge's time"
    );
    rig.gap.store(0, Ordering::SeqCst);
    let judged = rig.clock.now_ms() + HORIZON_MS;
    second.submit(store_write("w3", "alpha/key")).unwrap();
    second.run_until(judged).unwrap();
    assert_eq!(
        rig.kept(),
        Vec::<String>::new(),
        "a gap that reads zero leaves no record"
    );
}

#[test_id(tu2gbgg)]
#[test]
fn a_missing_or_zero_engine_key_stops_the_runtime_starting_and_names_the_key() {
    use reconciler_engine::table::{BACKSTOP_KEY, HANDOFF_KEY, STEP_BUDGET_KEY};
    let base = spira_runtime::fixture::lookup("7");
    for key in [BACKSTOP_KEY, STEP_BUDGET_KEY, HANDOFF_KEY] {
        let missing = Settings::from_lookup(&|k| {
            if k == key {
                Err(format!("{k} is unset"))
            } else {
                base(k)
            }
        });
        assert!(missing.is_err_and(|e| e.contains(key)), "{key} missing");
        let zero = Settings::from_lookup(&|k| if k == key { Ok("0".into()) } else { base(k) });
        assert!(zero.is_err_and(|e| e.contains(key)), "{key} zero");
    }
    assert!(Settings::from_lookup(&base).is_ok());
}

#[test_id(tqaobgo)]
#[test]
fn a_stepped_row_is_judged_at_its_horizon_with_no_wake_and_its_record_goes_when_its_gap_reads_zero()
{
    let rig = Rig::new(vec![("alpha", prefix("alpha/"))]);
    let mut d = rig.runtime(vec![(NOW + 10_000, store_write("w1", "alpha/key"))]);
    d.run_until(NOW + 30_000).unwrap();
    assert_eq!(
        (rig.stepped(), rig.kept()),
        (vec!["alpha".to_string()], vec!["alpha".to_string()])
    );
    rig.gap.store(0, Ordering::SeqCst);
    d.run_until(NOW + 10_000 + HORIZON_MS - 1_000).unwrap();
    assert_eq!(
        rig.kept(),
        ["alpha"],
        "nothing looks at the row before its judge's time"
    );
    d.run_until(NOW + 10_000 + HORIZON_MS + 5_000).unwrap();
    assert_eq!(
        rig.kept(),
        Vec::<String>::new(),
        "the deadline the pass armed ran the row, and a gap of zero leaves no record"
    );
}

#[test_id(tcug7ap)]
#[test]
fn a_task_in_observe_mode_steps_no_row() {
    let mut rig = Rig::new(vec![("alpha", prefix("alpha/"))]);
    rig.mode = runtime::Mode::Observe;
    let mut d = rig.runtime(vec![(NOW + 10_000, store_write("w1", "alpha/key"))]);
    d.run_until(NOW + backstop_ms() + 60_000).unwrap();
    assert_eq!(rig.stepped(), Vec::<String>::new());
}

#[test_id(tywjts6)]
#[test]
fn a_pass_hands_its_due_stranded_repositories_to_the_rows_and_answers_the_builder_calls_they_asked_for(
) {
    use reconciler_engine::table::Parts;
    let rig = Rig::new(vec![]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let source = {
        let seen = seen.clone();
        RowSource::linked(move |links| {
            let (stranded, calls, seen) =
                (links.stranded.clone(), links.calls.clone(), seen.clone());
            let row = Parts::named("linked")
                .desired(|| Some(json!(0)))
                .observe(move || {
                    *seen.lock().unwrap() =
                        stranded.lock().unwrap().iter().cloned().collect::<Vec<_>>();
                    Observation::Known(json!(1))
                })
                .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
                .step("linked", move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Stepped {
                        label: "call".into(),
                        expected_gap: 0.0,
                        horizon_ms: HORIZON_MS,
                    }
                })
                .judge(|awaiting: &Awaiting, now| {
                    if now <= awaiting.expected_gap {
                        Judgement::Effective
                    } else {
                        Judgement::Ineffectual
                    }
                })
                .reads(prefix("alpha/"));
            row.build().into_iter().collect()
        })
    };
    let host = RowHost::new(
        fixture().reconciler_table,
        source,
        Arc::new(rig.clock.clone()),
        LcClient::socket(&rig.socket),
        Box::new(MemIncidents::default()),
    );
    let woken = vec![spira_runtime::row_host::Woken::Store("alpha/key".into())];
    let out = host
        .pass(&spira_runtime::row_host::PassIn {
            at: NOW,
            tick: false,
            woken,
            stranded: ["acme/widgets".to_string()].into(),
        })
        .unwrap();
    assert_eq!(out.calls, 1);
    assert_eq!(*seen.lock().unwrap(), ["acme/widgets"]);
}

#[test_id(t65xprs)]
#[test]
fn the_host_serve_builds_pushes_each_rows_gap_and_the_backstop_pass_to_the_settings_metrics_endpoint(
) {
    use spira_otel::metrics::fixture::Capture;
    let rig = Rig::new(vec![("alpha", prefix("alpha/")), ("beta", prefix("beta/"))]);
    let cap = Capture::start();
    let mut s = rig.settings();
    s.metrics_endpoint = Some(cap.addr.clone());
    let host = RowHost::from_settings(
        &s,
        Arc::new(rig.clock.clone()),
        Box::new(MemIncidents::default()),
    );
    let tick = |at: u64| spira_runtime::row_host::PassIn {
        at,
        tick: true,
        woken: vec![],
        stranded: Default::default(),
    };
    host.pass(&tick(NOW)).unwrap();
    rig.clock.advance(backstop_ms() + 1_000);
    host.pass(&tick(NOW + backstop_ms() + 1_000)).unwrap();
    let got = cap.samples(2);
    assert!(got
        .iter()
        .any(|x| x.name == "spira_reconciler_passes" && x.label("trigger") == Some("backstop")));
    for row in ["alpha", "beta"] {
        assert!(
            got.iter()
                .any(|x| x.name == "spira_reconciler_gap_open" && x.label("row") == Some(row)),
            "{row}"
        );
    }
}

#[test_id(tzzzzzz)]
#[test]
fn a_pass_whose_metrics_endpoint_is_unreachable_steps_and_records_as_before() {
    let rig = Rig::new(vec![("alpha", prefix("alpha/"))]);
    let mut s = rig.settings();
    s.metrics_endpoint = Some("127.0.0.1:9".into());
    let host = RowHost::from_settings(
        &s,
        Arc::new(rig.clock.clone()),
        Box::new(MemIncidents::default()),
    );
    let woken = vec![spira_runtime::row_host::Woken::Store("alpha/key".into())];
    let out = host
        .pass(&spira_runtime::row_host::PassIn {
            at: NOW,
            tick: false,
            woken,
            stranded: Default::default(),
        })
        .unwrap();
    assert_eq!(
        (rig.stepped(), rig.kept(), out.errors),
        (
            vec!["alpha".to_string()],
            vec!["alpha".to_string()],
            Vec::<String>::new()
        )
    );
}
