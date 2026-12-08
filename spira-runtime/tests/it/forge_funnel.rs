//! The Funnel condition under virtual time: a scripted `tailscaled` state stream into the real
//! `forge-hook` task, whose effects a recorder answers.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, Engine, FunnelState, MemJournal, FUNNEL_STREAM};
use spira_runtime::watch_topics::Change;
use spira_runtime::watchers::forge_hook::{ForgeHook, FUNNEL_RETURNED};
use spira_runtime::watchers::WATCH_PUBLISH;

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Default)]
struct Recorder(Mutex<Vec<(String, String)>>);

impl EffectRunner for Recorder {
    fn run(&self, _key: &str, spec: &EffectSpec) -> Result<String, String> {
        self.0
            .lock()
            .unwrap()
            .push((spec.name.clone(), spec.input.clone()));
        Ok(String::new())
    }
}

fn said(n: u64, forwarding: bool) -> Submit {
    let why = if forwarding {
        ""
    } else {
        "tailscaled is Stopped, not Running"
    };
    Submit::new(
        &format!("{FUNNEL_STREAM}/{n}"),
        FUNNEL_STREAM,
        FunnelState {
            forwarding,
            why: why.into(),
        }
        .kind(),
    )
}

/// Runs a day of virtual time in which `tailscaled` says `script`, and returns what the task asked for.
fn day(script: Vec<(u64, Submit)>) -> Vec<(String, String)> {
    let clock = VirtualClock::new(0);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut engine = Engine::open(MemJournal::new(), c, vec![ForgeHook.registration()], 1).unwrap();
    let (id, _, kind) = ForgeHook::boot();
    engine.start(id, kind);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "funnel.script",
            Arc::new(clock.clone()),
            script,
        )))
        .unwrap();
    let recorder = Arc::new(Recorder::default());
    let mut driver = VirtualDriver::new(engine, clock, recorder.clone())
        .with_sources(sources)
        .unwrap();
    driver.run_until(DAY_MS).unwrap();
    let asked = recorder.0.lock().unwrap().clone();
    asked
}

fn raised_and_cleared(asked: &[(String, String)]) -> Vec<bool> {
    asked
        .iter()
        .filter(|(n, _)| n == WATCH_PUBLISH)
        .map(|(_, input)| serde_json::from_str::<Change>(input).unwrap())
        .map(|c| c.set.contains_key("funnel"))
        .collect()
}

fn causes(asked: &[(String, String)]) -> usize {
    asked.iter().filter(|(n, _)| n == FUNNEL_RETURNED).count()
}

#[test_id(twl70qr)]
#[test]
fn funnel_going_away_raises_the_condition_once_and_returning_clears_it_with_one_cause() {
    let asked = day(vec![
        (HOUR_MS, said(1, false)),
        (2 * HOUR_MS, said(2, true)),
    ]);
    assert_eq!(
        (raised_and_cleared(&asked), causes(&asked)),
        (vec![true, false], 1)
    );
}

#[test_id(tefakh0)]
#[test]
fn a_day_with_no_state_change_raises_clears_and_causes_nothing() {
    let asked = day(vec![]);
    assert_eq!((raised_and_cleared(&asked), causes(&asked)), (vec![], 0));
    let up = day(vec![(0, said(1, true))]);
    assert_eq!(
        (raised_and_cleared(&up), causes(&up)),
        (vec![], 0),
        "a first sight of Funnel forwarding says nothing"
    );
}

#[test_id(t1qg5wq)]
#[test]
fn a_scheduler_started_while_funnel_is_down_raises_the_condition_at_start() {
    let asked = day(vec![(0, said(1, false))]);
    assert_eq!(
        (raised_and_cleared(&asked), causes(&asked)),
        (vec![true], 0)
    );
}
