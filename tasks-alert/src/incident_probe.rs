//! `incident.probe`'s row: the decision is the `incident-probe` decider's, called on the decider
//! contract. Here are the look, which reads the alarm-attempt record the alarms component writes,
//! and the send, which mails the note through the primary path alone.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::incident_probe::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream: it asks for no fact.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "incident.probe.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("incident.probe/boot", STREAM, EventKind::new(TICK, ""))
}

/// `incident.probe.observe`, which the host program runs: the latest probe attempt in the
/// alarm-attempt family, the record `probe_health` reads.
pub fn observe() -> Result<String, String> {
    let run = spira_config::process::cfg("SPIRA_RUN")?;
    let last_probe = incident::alarms_pass::last_probe(std::path::Path::new(&run)).and_then(|a| {
        let outcome = match a.outcome {
            tsd::alarm::Outcome::Delivered { id } => Attempt::Delivered { id },
            tsd::alarm::Outcome::Failed { reason } => Attempt::Failed { reason },
            tsd::alarm::Outcome::DeliveredFallback => return None,
        };
        Some(Probe { at: a.at, outcome })
    });
    serde_json::to_string(&Snapshot { last_probe }).map_err(|e| e.to_string())
}

/// `alarms_pass::probe` through the primary path alone, in-process. Refuses any mailbox but the
/// probe's own; the outcome body is the line the loop printed.
pub fn send(
    env: Option<&mail::env::Env>,
    clock: &dyn runtime::ports::Clock,
    run_dir: &std::path::Path,
    input: &str,
) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| format!("{SEND}: bad input: {e}"))?;
    if s.mailbox != MAILBOX {
        return Err(format!(
            "{SEND}: refused: mailbox {} is not {MAILBOX}",
            s.mailbox
        ));
    }
    let env = env.ok_or("no mail environment configured")?.clone();
    let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
    let primary = incident::alarms_pass::MailPrimary { env, bd };
    let host = incident::intake::hostname();
    match incident::alarms_pass::probe_primary(&primary, clock, run_dir, &host, &s.mailbox) {
        Ok(id) => Ok(format!("probe delivered as {id}")),
        Err(e) => Err(format!("probe FAILED: {e}")),
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Signal,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Probe,
            "an hourly end-to-end probe mail, with nothing to wake on",
            |_| CADENCE_MS,
        )),
        effects: EFFECTS,
        runners: &[],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.probe.observe", runtime::pools::EffectClass::Host),
    ("incident.probe.send", runtime::pools::EffectClass::Store),
];
