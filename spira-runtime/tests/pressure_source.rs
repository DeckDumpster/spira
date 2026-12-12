//! The `host/pressure` source against a real broker and a `spira-sub` core subscribed to it: the
//! publisher whose going its subscribers are told about lives as long as the scheduler, not as
//! long as the program instance that runs one turn.

#[macro_use]
extern crate spira_test_id;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ports::{SeededRng, VirtualClock};
use runtime::host::EffectRunner;
use runtime::programs::{Message, Programs, Reply};
use runtime::EffectSpec;
use serde_json::json;
use spira_pub::{Options, Publisher};
use spira_runtime::Effects;
use spira_sub::core::{Core, Mode, Saved, TopicRow};
use testkit::broker::{Broker, Delivered, Subscriber};
use testkit::TempDir;

const MARKER: &str = "zz/marker";
const GRACE: Duration = Duration::from_secs(60);

/// Answers every effect: the host section's program instance, which exists for the one turn.
struct Turn;

impl Programs for Turn {
    fn names(&self) -> Vec<String> {
        vec!["worker-host".into()]
    }

    fn runs(&self, _: &str, _: &str) -> bool {
        true
    }

    fn ask(&self, _: &Message) -> Reply {
        Reply::Answered("{}".into())
    }
}

struct Rig {
    run: TempDir,
    psi: TempDir,
    clock: VirtualClock,
    names: Arc<Mutex<Vec<String>>>,
    _env: testkit::EnvGuard,
}

fn psi_file(dir: &Path, name: &str, avg300: f64) {
    let line = |kind: &str| format!("{kind} avg10=0.00 avg60=0.00 avg300={avg300:.2} total=0\n");
    std::fs::write(dir.join(name), format!("{}{}", line("some"), line("full"))).unwrap();
}

impl Rig {
    fn new() -> Rig {
        let psi = TempDir::new("pressure-psi");
        let toml = psi.path().join("config.toml");
        std::fs::write(&toml, spira_config::process::complete_fixture_text()).unwrap();
        let env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_PSI_DIR", Some(psi.path().to_str().unwrap())),
            ("SPIRA_CGROUP_ROOT", Some(psi.path().to_str().unwrap())),
            ("SPIRA_PRESSURE_CPU_AVG300", Some("20")),
            ("SPIRA_PRESSURE_IO_AVG300", Some("20")),
        ]);
        Rig {
            run: TempDir::new("pressure-run"),
            psi,
            clock: VirtualClock::new(1_000_000),
            names: Arc::default(),
            _env: env,
        }
    }

    /// The service's effects, dialing `broker`; dropping them is the scheduler ending.
    fn scheduler(&self, broker: &Broker) -> Effects {
        let (socket, clock, names) = (
            broker.socket().to_path_buf(),
            self.clock.clone(),
            self.names.clone(),
        );
        let mut effects = Effects {
            programs: Some(Arc::new(Turn)),
            dial: runtime_host::dial::Dial::new(move |name| {
                names.lock().unwrap().push(name.to_string());
                let mut options = Options::new(
                    &socket,
                    Arc::new(clock.clone()),
                    Box::new(SeededRng::new(7)),
                );
                // clock-safe: only ends a hung dial; the default second is a loaded host's to spend.
                options.connect_deadline = Duration::from_secs(3600);
                Publisher::with(name, options)
            }),
            ..Effects::default()
        };
        effects.world.run_dir = self.run.path().to_path_buf();
        effects
    }

    /// One sentinel pass with the pressure at `cpu`, run as the program's turn is.
    fn turn(&self, effects: &Effects, cpu: f64) {
        psi_file(self.psi.path(), "cpu", cpu);
        psi_file(self.psi.path(), "io", 0.0);
        let spec = EffectSpec::keyed(deciders::host_checks_wire::HOST_SECTION, "k", "{}", 1_000);
        effects.run("k", &spec).unwrap();
    }
}

/// A core watching `host/pressure` as production records it: the scheduler is its resident.
fn watcher(clock: &VirtualClock) -> Core {
    let mut core = Core::new(Arc::new(clock.clone()), Saved::default(), GRACE);
    core.set_topics(vec![TopicRow {
        family: "host/pressure".into(),
        resident: vec![runtime_host::pr_topics::SOURCE.into()],
        ended: Default::default(),
    }]);
    core.add("host/pressure", "", false, Mode::Spending)
        .unwrap();
    core
}

/// One delivery, fed to `core`: the lines it gave go to `lines`, a `publisher/` message to
/// `presence`.
fn hear(
    d: &Delivered,
    core: &mut Core,
    lines: &mut Vec<String>,
    presence: &mut Vec<serde_json::Value>,
) {
    if d.topic.starts_with("publisher/") {
        presence.push(serde_json::from_slice(&d.payload).unwrap());
    }
    lines.extend(
        core.message(&d.topic, &d.payload, d.retain, Mode::Spending)
            .lines
            .into_iter()
            .filter(|l| l.starts_with("[publisher]")),
    );
}

/// Everything the broker delivers up to a marker published after it, fed to `core`: the lines
/// the core gave, and the `publisher/` messages heard.
fn heard(
    socket: &Path,
    core: &mut Core,
    sub: &mut Subscriber,
) -> (Vec<String>, Vec<serde_json::Value>) {
    testkit::broker::retain(socket, &[(MARKER.into(), "1".into())]);
    let (mut lines, mut presence) = (vec![], vec![]);
    loop {
        let d = sub.recv();
        if d.topic == MARKER {
            return (lines, presence);
        }
        hear(&d, core, &mut lines, &mut presence);
    }
}

/// Waits for the publisher to rejoin, which it does on its own thread: the `publisher/`
/// messages and the band it says there, fed to `core`.
fn rejoined(core: &mut Core, sub: &mut Subscriber) -> (Vec<serde_json::Value>, serde_json::Value) {
    let (mut presence, mut band) = (vec![], None);
    while presence.is_empty() || band.is_none() {
        let d = sub.recv();
        if d.topic == "host/pressure" {
            band = Some(serde_json::from_slice(&d.payload).unwrap());
        }
        hear(&d, core, &mut vec![], &mut presence);
    }
    (presence, band.unwrap())
}

fn after_grace(core: &mut Core, clock: &VirtualClock) -> Vec<String> {
    clock.advance(GRACE.as_millis() as u64);
    core.flush_due(Mode::Spending).lines
}

fn states(presence: &[serde_json::Value]) -> Vec<&str> {
    presence
        .iter()
        .map(|p| p["state"].as_str().unwrap())
        .collect()
}

#[test_id(tw8wjvx)]
#[test]
fn turns_whose_program_instances_end_tell_the_pressure_subscribers_nothing_gone() {
    let (broker, rig) = (Broker::up(), Rig::new());
    let mut core = watcher(&rig.clock);
    let mut sub = Subscriber::to(broker.socket(), &["publisher/#", "host/pressure", MARKER]);
    let scheduler = rig.scheduler(&broker);
    rig.turn(&scheduler, 90.0);
    rig.turn(&scheduler, 90.0);
    rig.turn(&scheduler, 1.0);
    let (_, presence) = heard(broker.socket(), &mut core, &mut sub);
    assert_eq!(states(&presence), ["up"], "{presence:?}");
    assert_eq!(
        presence[0]["families"],
        json!(["pr/+/+", "host/pressure", "issue/+/+", "run/+/+"]),
        "the source announces every family it is the resident of"
    );
    assert_eq!(
        *rig.names.lock().unwrap(),
        [runtime_host::pr_topics::SOURCE],
        "the band goes out under the scheduler's one source name"
    );
    assert_eq!(broker.retained("host/pressure").len(), 1);
    assert!(after_grace(&mut core, &rig.clock).is_empty());
}

#[test_id(trv5tl6)]
#[test]
fn a_broker_restart_is_one_reconnect_one_up_and_the_band_held_again() {
    let (mut broker, rig) = (Broker::up(), Rig::new());
    let mut core = watcher(&rig.clock);
    let scheduler = rig.scheduler(&broker);
    rig.turn(&scheduler, 90.0);
    broker.restart();
    let mut sub = Subscriber::to(broker.socket(), &["publisher/#", "host/pressure", MARKER]);
    let (mut presence, band) = rejoined(&mut core, &mut sub);
    assert_eq!(band["cpu_over"], json!(true), "held before any turn");
    rig.turn(&scheduler, 1.0);
    rig.turn(&scheduler, 90.0);
    presence.extend(heard(broker.socket(), &mut core, &mut sub).1);
    assert_eq!(states(&presence), ["up"], "{presence:?}");
    let held = broker.retained("host/pressure");
    let [(_, band)] = held.as_slice() else {
        panic!("one band held: {held:?}")
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(band).unwrap()["cpu_over"],
        json!(true)
    );
    assert!(after_grace(&mut core, &rig.clock).is_empty());
}

#[test_id(thi21za)]
#[test]
fn the_source_ending_is_told_gone_once_after_the_grace_and_its_return_once() {
    let (broker, rig) = (Broker::up(), Rig::new());
    let mut core = watcher(&rig.clock);
    let mut sub = Subscriber::to(broker.socket(), &["publisher/#", "host/pressure", MARKER]);
    let scheduler = rig.scheduler(&broker);
    rig.turn(&scheduler, 90.0);
    drop(scheduler);
    let (lines, presence) = heard(broker.socket(), &mut core, &mut sub);
    assert_eq!(states(&presence), ["up", "gone"], "{presence:?}");
    assert!(lines.is_empty(), "{lines:?}");
    let told = after_grace(&mut core, &rig.clock);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("publisher/spira-runtime state=gone"),
        "{told:?}"
    );
    assert!(after_grace(&mut core, &rig.clock).is_empty(), "once");

    let again = rig.scheduler(&broker);
    rig.turn(&again, 1.0);
    let (lines, presence) = heard(broker.socket(), &mut core, &mut sub);
    assert_eq!(states(&presence), ["up"], "{presence:?}");
    let back: Vec<_> = lines.iter().filter(|l| l.contains("state=up")).collect();
    assert_eq!(back.len(), 1, "{lines:?}");
}

#[test_id(tnlo2rj)]
#[test]
fn the_issue_topics_go_out_under_the_scheduler_source_and_no_intake_publisher_is_ever_told_gone() {
    let (broker, rig) = (Broker::up(), Rig::new());
    let mut sub = Subscriber::to(broker.socket(), &["issue/#", "publisher/#"]);
    let scheduler = rig.scheduler(&broker);
    let observe = EffectSpec::keyed(deciders::intake_gh::OBSERVE, "o", "{}", 1_000);
    scheduler.run("o", &observe).unwrap();
    assert_eq!(
        sub.recv().topic,
        "publisher/spira-runtime",
        "the source reads up before any issue moves"
    );
    let said = r#"{"issue/r/7":{"state":"filed","at":1}}"#;
    let spec = EffectSpec::keyed(deciders::intake_gh::PUBLISH, "k", said, 1_000);
    assert_eq!(
        scheduler.run("k", &spec),
        Ok("published 1 of 1 topic(s)".into())
    );
    assert_eq!(
        *rig.names.lock().unwrap(),
        [runtime_host::pr_topics::SOURCE]
    );
    assert_eq!(sub.recv().topic, "issue/r/7");
    assert!(broker.retained("publisher/intake.gh").is_empty());
}
