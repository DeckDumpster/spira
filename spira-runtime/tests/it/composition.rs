//! `spira-runtime serve` hosts what `compose` builds. This builds it the same way, with a double
//! at each edge, and requires every effect a hosted component declares to arrive at its edge.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reconciler_engine::table::MemIncidents;
use runtime::ports::{SeededRng, VirtualClock};
use runtime::units::{Backend, ScriptedUnits};
use spira_lc::door::MemoryDoor;
use spira_otel::logs::LogSink;
use spira_otel::metrics::fixture::Capture;
use spira_pub::{Options, Publisher};
use spira_runtime::compose::{compose, components, Delivery, Dial, Drive, Edges, Hosted};
use spira_runtime::settings::fixture;
use state_store_sqlite::SqliteBackend;
use testkit::broker::Broker;

const NOW: u64 = 1_794_294_300_000;
const ARRIVES_WITHIN: Duration = Duration::from_secs(5);

fn mail_env(dir: &Path) -> mail::env::Env {
    mail::env::Env {
        mail_root: dir.join("mail"),
        kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
        index_file: dir.join("index"),
        mute: false,
        loom_budget_ms: 1000,
        repeat_window_s: 0,
        tidy_fresh_s: 0,
        id_prefix: "sp".into(),
        ask_label: String::new(),
        db: String::new(),
        bd_conn_retries: 1,
        operator_actor: "operator".into(),
        run_dir: dir.to_path_buf(),
        home: dir.to_path_buf(),
        mail_from: None,
        lint_considered: None,
        repeat_considered: None,
        operator_considered: None,
        statute_guards: String::new(),
        statute_considered: None,
        allow_blocking: false,
        bead_id: None,
        lock_timeout_ms: 1000,
        condition: None,
    }
}

struct Doubles {
    dir: testkit::TempDir,
    _door: MemoryDoor<SqliteBackend>,
    metrics: Capture,
    broker: Broker,
    clock: VirtualClock,
}

impl Doubles {
    fn start() -> Doubles {
        let dir = testkit::TempDir::new("composition");
        let door = MemoryDoor::serve_file(&dir.path().join("lc.sock"), &dir.path().join("control.db")).expect("the control store opens");
        Doubles { dir, _door: door, metrics: Capture::start(), broker: Broker::up(), clock: VirtualClock::new(NOW) }
    }

    fn settings(&self) -> spira_runtime::Settings {
        let mut s = fixture();
        s.lc_socket = self.dir.path().join("lc.sock");
        s.metrics_endpoint = Some(self.metrics.addr.clone());
        s
    }

    fn edges(&self) -> Edges {
        let socket = self.broker.socket().to_path_buf();
        let dial = Dial::new(move |name| Publisher::with(name, Options::new(&socket, Arc::new(VirtualClock::new(0)), Box::new(SeededRng::new(1)))));
        Edges {
            dial,
            mail: mail_env(self.dir.path()),
            units: Backend::Scripted(Arc::new(ScriptedUnits::new(Arc::new(self.clock.clone())))),
            logs: LogSink::new(self.dir.path().join("otel"), "composition"),
            log_queue: 16,
            debug: false,
            incidents: Box::new(MemIncidents::default()),
            vm_pool: None,
            clock: Arc::new(self.clock.clone()),
        }
    }

    fn arrived(&self, delivery: &Delivery) -> bool {
        let until = Instant::now() + ARRIVES_WITHIN;
        loop {
            let there = match delivery {
                Delivery::Metric(name) => self.metrics.samples(0).iter().any(|s| s.name == *name),
                Delivery::Topic { sample, .. } => !self.broker.retained(sample).is_empty(),
                Delivery::Mail { mailbox } => has_file(&self.dir.path().join("mail").join(mailbox)),
            };
            if there || Instant::now() >= until { // clock-safe: caps the wait for the declared effect to reach its edge double
                return there;
            }
            std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the edge double for the named effect, capped above
        }
    }
}

fn has_file(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| e.path().is_file() || has_file(&e.path())))
}

fn name_of(delivery: &Delivery) -> String {
    match delivery {
        Delivery::Metric(name) => format!("pushes {name} to the metrics endpoint"),
        Delivery::Topic { family, .. } => format!("publishes {family} to the broker"),
        Delivery::Mail { mailbox } => format!("delivers mail to the {mailbox} mailbox"),
    }
}

/// Each declared effect that did not arrive, by component, and the components that declare none.
fn undelivered(doubles: &Doubles, hosted: &Hosted, settings: &spira_runtime::Settings) -> (Vec<String>, Vec<&'static str>, usize) {
    let (mut failed, mut silent, mut checked) = (vec![], vec![], 0);
    let clock = doubles.clock.clone();
    let advance = move |ms: u64| clock.advance(ms);
    let drive = Drive { settings, advance_ms: &advance };
    for component in components() {
        if component.declared.is_empty() {
            silent.push(component.name);
        }
        for declared in component.declared {
            checked += 1;
            let said = (declared.drive)(hosted, &drive).err().map(|e| format!(" (driving it: {e})")).unwrap_or_default();
            if !doubles.arrived(&declared.delivers) {
                failed.push(format!("{}: {} did not arrive{said}", component.name, name_of(&declared.delivers)));
            }
        }
    }
    (failed, silent, checked)
}

#[test_id(t8ucoqr)]
#[test]
fn every_effect_a_hosted_component_declares_reaches_its_edge_through_the_composition_serve_builds() {
    let doubles = Doubles::start();
    let settings = doubles.settings();
    let hosted = compose(&settings, doubles.edges());
    let (failed, silent, checked) = undelivered(&doubles, &hosted, &settings);
    println!("components declaring no effect: {}", silent.join(", "));
    assert!(checked > 0, "the composition declared nothing to assert");
    assert!(failed.is_empty(), "declared effects that did not arrive:\n{}", failed.join("\n"));
}
