//! # incident.probe — contract
//!
//! watchd row `alarms-probe` (`spira/watchers:196`), target `incident page --no-fallback --probe alarms-probe --interval 3600` (crate `incident`, `incident/src/main.rs:752-780`); pattern P1 (§3 of [[scheduler-consolidation-2026-11-03]]).
//!
//! Catalogue differs: `mail` is not a child — the primary path is in-process (`MailPrimary` → `mail::cmds::send`, `incident/src/alarms_pass.rs:114-130`); the child is `bdq`, which `mail::bead::BdCli` forks for the bead store (`mail/src/bead.rs:44-77`, wired at `incident/src/main.rs:695`).
//!
//! This task is not an observer: its whole job is one write — prove the alarms component's primary delivery path by using it (law-a-fallback-has-a-forced-mode). So its "observe" is trivial and its act is the probe.
//!
//! ## Tick
//!
//! - Cadence 3600 s (`--interval 3600`, `spira/watchers:196`; loop `main.rs:769-779`). No waking events. Single-flight. Calendar alignment is not required (P1, not P4).
//!
//! ## Observe
//!
//! `incident.probe.observe` (host class) returns:
//!
//! ```text
//! Snapshot { last_probe: Option<{ at, outcome: Delivered{id} | Failed{reason} }> }
//! ```
//!
//! - From the alarm-attempt family `$SPIRA_RUN/tsd/alarm-attempt.jsonl` (`tsd/src/alarm.rs:108-112`, `tsd/src/lib.rs:23`), the record the alarms component itself writes for every delivery attempt (`alarms_pass.rs:203-233`), filtered to caller `alarms-probe` (`PROBE_CALLER`, `alarms_pass.rs:34`) — exactly what `probe_health` reads (`:702-712`).
//! - Used only for `scheduler status` and for the T3 read-back; decide does not gate the send on it (today the loop sends every interval unconditionally).
//!
//! ## Decide
//!
//! - Every tick → one `incident.probe.send`. No carried state: the attempt record is the memory, and it lives in the alarms component's own family, not in the task.
//! - On the outcome event: `effect.succeeded` → nothing more; `effect.failed` → nothing more either (today a failed probe is printed and the next hour tries again, `main.rs:773`). The alarms pass and `probe_health` own the consequence of a failed probe.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `incident.probe.observe` | host | 5 s | (probe) | — |
//! | `incident.probe.send` | store (mail through the bead store) | 30 s | `incident_probe/<tick event id>` — a redelivery of the same tick sends no second note | the fallback: runs `deliver(…, fallback=false)` only (`alarms_pass.rs:698`, `:219-221`); a mailbox other than the configured one |
//!
//! `send` = `incident::alarms_pass::probe(ports, cfg, "alarms-probe")` (`alarms_pass.rs:689-699`): mailbox `alarms-probe`, subject `alarms probe of the primary delivery path`, kind `note`, body `## Note\nThe alarms component's hourly probe: the primary path delivered this.\n`; it appends the attempt row (`:204-209`) and returns the message id. Its config is `alarms_config(env, false)` (`main.rs:677-688`), of which the probe uses only `run_dir` and `host`.
//!
//! No inbox line, today or after. The script's stdout (`main.rs:772-773`):
//!
//! ```text
//! <YYYY-MM-DDTHH:MM:SSZ> probe delivered as <id>
//! <YYYY-MM-DDTHH:MM:SSZ> probe FAILED: <reason>
//! ```
//!
//! lands in `run/watchd/alarms-probe.log`. Readers of that log: none by name in the release or `run/concierge-notes`; watchd's generic walkers only (`watchd notify`'s actionable filter would surface a `FAILED` line); no cursor exists. After the move these become the effect's `effect.succeeded` / `effect.failed` bodies; nothing writes the log.
//!
//! Health (4th field `incident page --probe-health --max-age 7200`, `main.rs:754-762`) keeps its meaning and moves to S13 `scheduler status` as the task's last outcome plus the same `probe_health` read, so "the latest probe failed or is over two hours old" stays red.
//!
//! ## Silence
//!
//! Not applicable in the usual sense: every tick sends by design (one journaled effect per hour, which is the budget). Between ticks nothing is emitted.
//!
//! ## Replaces
//!
//! - The `alarms-probe` watcher row and its unit.
//! - Children: none; `BdCli` calls the content door (`main.rs:695`); `with_ports` also builds `spira_lc()` and a `systemctl is-enabled` closure (`main.rs:699-705`) that the probe never calls — neither is carried over.
//! - Files: `run/watchd/alarms-probe.{log,restarts}` retired; `run/tsd/alarm-attempt.jsonl` kept (shared with the alarms pass).
//!
//! ## Reverse
//!
//! Release rollback restores unit and row. `Observe` mode shadows `send` — which means no probe is sent and `probe_health` goes red after 2 h; that is the correct signal, not a fault of the shadow.

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;

use task_kernel::pattern;

pub const NAME: &str = "incident.probe";
pub const STREAM: &str = "incident.probe";
pub const TICK: EventKindTag = "incident.probe.tick";
pub const OBSERVE: &str = "incident.probe.observe";
pub const SEND: &str = "incident.probe.send";
pub const EFFECTS: &[&str] = &[OBSERVE, SEND];
/// `alarms_config(env, false)` (`main.rs:677-688`), pinned once though the probe uses only
/// `run_dir` and `host`.
pub const KEYS: &[&str] = &["SPIRA_RUN"];
/// `--interval 3600`.
pub const CADENCE_MS: u64 = 3_600_000;
const OBSERVE_DEADLINE_MS: u64 = 5_000;
/// `PROBE_CALLER` (`alarms_pass.rs:34`).
pub const MAILBOX: &str = "alarms-probe";
pub const SUBJECT: &str = "alarms probe of the primary delivery path";
pub const BODY: &str =
    "## Note\nThe alarms component's hourly probe: the primary path delivered this.\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            run: cfg("SPIRA_RUN")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Delivered { id: String },
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub at: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub last_probe: Option<Probe>,
}

const SEND_DEADLINE_MS: u64 = 30_000;

/// What `send` is asked: the note `alarms_pass::probe` sends, under the tick's key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    pub key: String,
    pub mailbox: String,
    pub subject: String,
    pub body: String,
}

/// Every tick sends once, keyed by the tick that asked: `incident_probe/<tick event id>`.
pub fn decide(_snap: &Snapshot, tick_id: &str, _cfg: &Config) -> Vec<EffectSpec> {
    let send = Send {
        key: format!("incident_probe/{tick_id}"),
        mailbox: MAILBOX.into(),
        subject: SUBJECT.into(),
        body: BODY.into(),
    };
    vec![EffectSpec::keyed(
        SEND,
        send.key.clone(),
        serde_json::to_string(&send).unwrap_or_default(),
        SEND_DEADLINE_MS,
    )]
}

/// The latest probe attempt in the alarm-attempt family, the record `probe_health` reads.
pub fn observe() -> Result<String, String> {
    let config = Config::pinned()?;
    let last_probe =
        incident::alarms_pass::last_probe(std::path::Path::new(&config.run)).and_then(|a| {
            let outcome = match a.outcome {
                tsd::alarm::Outcome::Delivered { id } => Outcome::Delivered { id },
                tsd::alarm::Outcome::Failed { reason } => Outcome::Failed { reason },
                tsd::alarm::Outcome::DeliveredFallback => return None,
            };
            Some(Probe { at: a.at, outcome })
        });
    serde_json::to_string(&Snapshot { last_probe }).map_err(|e| e.to_string())
}

/// `alarms_pass::probe` through the primary path alone, in-process: the mail environment and
/// `bdq` as `incident page` built them (`incident/src/main.rs:257-262`). Refuses any mailbox but
/// the probe's own; the outcome body is the line the loop printed.
pub fn send(e: &(impl crate::Host + Needs), input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| format!("{SEND}: bad input: {e}"))?;
    if s.mailbox != MAILBOX {
        return Err(format!(
            "{SEND}: refused: mailbox {} is not {MAILBOX}",
            s.mailbox
        ));
    }
    let env = e
        .base_mail()
        .ok_or("no mail environment configured")?
        .clone();
    let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
    let primary = incident::alarms_pass::MailPrimary { env, bd };
    let host = incident::intake::hostname();
    match incident::alarms_pass::probe_primary(
        &primary,
        &runtime::ports::WallClock,
        e.run_dir(),
        &host,
        &s.mailbox,
    ) {
        Ok(id) => Ok(format!("probe delivered as {id}")),
        Err(e) => Err(format!("probe FAILED: {e}")),
    }
}

pub struct IncidentProbe {
    pub config: Result<Config, String>,
}

impl IncidentProbe {
    pub fn new(config: Config) -> Self {
        IncidentProbe { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        IncidentProbe {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("incident.probe/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self).with_refused(refused)
    }
}

impl Handler for IncidentProbe {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return pattern::tick(
                ev,
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
                ev.at + CADENCE_MS,
            );
        }
        let Some(snap) = pattern::answer::<Snapshot>(view, ev, OBSERVE) else {
            return vec![];
        };
        let config = match &self.config {
            Ok(c) => c,
            Err(e) => {
                ctx.event().set("config.refused", e.as_str());
                return vec![];
            }
        };
        let tick = ev.cause.as_ref().map(|c| c.0.as_str()).unwrap_or_default();
        decide(&snap, tick, config)
            .into_iter()
            .map(Command::Effect)
            .collect()
    }
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The mail environment `incident.probe` sends under.
    fn base_mail(&self) -> Option<&mail::env::Env>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Signal,
        signal: &[],
        boot: IncidentProbe::boot,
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
        runners: &[
            (OBSERVE, |_, _, _| observe()),
            (SEND, |e, _, s| send(e, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| IncidentProbe::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.probe.observe", runtime::pools::EffectClass::Host),
    ("incident.probe.send", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn config() -> Config {
        Config {
            run: "nowhere/run".into(),
        }
    }

    fn rig(config: Result<Config, String>, send: Result<String, String>) -> TaskRig {
        let mut r = TaskRig::new(3, IncidentProbe { config }.registration())
            .unwrap()
            .double(OBSERVE, |_| {
                Ok(serde_json::to_string(&Snapshot::default()).unwrap())
            })
            .double(SEND, move |_| send.clone());
        let (_, stream, kind) = IncidentProbe::boot();
        r.tick(stream, kind).unwrap();
        r
    }

    fn sends(r: &TaskRig) -> Vec<&runtime::taskrig::Requested> {
        r.requested().iter().filter(|q| q.name == SEND).collect()
    }

    #[test_id(t3f6uc1)]
    #[test]
    fn a_tick_decides_one_send_of_the_probe_note_keyed_by_the_tick() {
        let acts = decide(&Snapshot::default(), "ev-9", &config());
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, SEND);
        assert_eq!(acts[0].key, "incident_probe/ev-9");
        assert_eq!(acts[0].deadline_ms, SEND_DEADLINE_MS);
        let s: Send = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(s.key, acts[0].key);
        assert_eq!(s.mailbox, MAILBOX);
        assert_eq!(s.subject, SUBJECT);
        assert_eq!(s.body, BODY);
    }

    #[test_id(tin21s5)]
    #[test]
    fn the_send_does_not_depend_on_what_the_last_probe_was() {
        let failed = Snapshot {
            last_probe: Some(Probe {
                at: 5,
                outcome: Outcome::Failed {
                    reason: "bd down".into(),
                },
            }),
        };
        let delivered = Snapshot {
            last_probe: Some(Probe {
                at: 5,
                outcome: Outcome::Delivered { id: "m1".into() },
            }),
        };
        let base = decide(&Snapshot::default(), "t", &config());
        assert_eq!(decide(&failed, "t", &config()), base);
        assert_eq!(decide(&delivered, "t", &config()), base);
    }

    #[test_id(trcsgla)]
    #[test]
    fn a_tick_asks_a_memory_only_observe_and_sends_only_once_it_is_answered() {
        let r = rig(Ok(config()), Ok("probe delivered as m1".into()));
        let names: Vec<_> = r.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, [OBSERVE, SEND]);
        assert!(!r.requested()[0].journaled);
        assert!(r.requested()[1].journaled);
        assert_eq!(r.requested()[0].at, 0);
    }

    #[test_id(tpb7zaf)]
    #[test]
    fn the_send_is_keyed_under_the_observe_answer_it_followed() {
        let r = rig(Ok(config()), Ok("ok".into()));
        let sent = sends(&r);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].key.starts_with("incident_probe/"));
        assert!(sent[0].key.len() > "incident_probe/".len());
    }

    #[test_id(thmorii)]
    #[test]
    fn the_task_wakes_on_the_hour_and_probes_again_not_sooner() {
        let mut r = rig(Ok(config()), Ok("ok".into()));
        r.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(sends(&r).len(), 1);
        r.advance(1).unwrap();
        assert_eq!(sends(&r).len(), 2);
        assert_eq!(r.requested().last().unwrap().at, CADENCE_MS);
        assert_ne!(sends(&r)[0].key, sends(&r)[1].key);
    }

    #[test_id(todgxf6)]
    #[test]
    fn a_failed_send_is_not_retried_before_the_next_hour() {
        let mut r = rig(Ok(config()), Err("probe FAILED: bd down".into()));
        r.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(sends(&r).len(), 1);
    }

    #[test_id(trot1rf)]
    #[test]
    fn an_observe_that_times_out_sends_nothing_that_hour() {
        let mut r = TaskRig::new(3, IncidentProbe::new(config()).registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = IncidentProbe::boot();
        r.tick(stream, kind).unwrap();
        r.advance(CADENCE_MS - 1).unwrap();
        assert!(sends(&r).is_empty());
    }

    #[test_id(t1u9f9z)]
    #[test]
    fn an_unresolved_config_refuses_the_send_and_says_why_on_the_wide_event() {
        let r = rig(Err("SPIRA_RUN unset".into()), Ok("ok".into()));
        assert!(sends(&r).is_empty());
        assert!(r.wide_set("config.refused"));
    }

    #[test_id(tflhr6z)]
    #[test]
    fn a_resolved_config_sets_no_refusal() {
        let r = rig(Ok(config()), Ok("ok".into()));
        assert!(!r.wide_set("config.refused"));
    }

    #[test_id(tcjaqfq)]
    #[test]
    fn an_answer_that_is_not_a_snapshot_sends_nothing() {
        let mut r = TaskRig::new(3, IncidentProbe::new(config()).registration())
            .unwrap()
            .double(OBSERVE, |_| Ok("not json".into()))
            .double(SEND, |_| Ok("ok".into()));
        let (_, stream, kind) = IncidentProbe::boot();
        r.tick(stream, kind).unwrap();
        assert!(sends(&r).is_empty());
    }
}
