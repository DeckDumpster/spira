//! `intake.filings`: filings product hosts drop in their outbox become builder beads. Replaces
//! `spira-filings-collect-prod` (`bin/filings-collect pass --state run/filings-collect.state`).
//! Pattern P1, with a three-step act per filing. Contract:
//! `wiki/projects/spira/designs/tasks/intake-filings.md`.
//!
//! # Tick
//!
//! Every 10 min (`SPIRA_RUNTIME_INTAKE_FILINGS_SECS`), single-flight, no `world guard`. When
//! `SPIRA_FILINGS_HOSTS` names no host every tick is a no-op.
//!
//! # Observe
//!
//! `intake.filings.observe` returns a [`Snapshot`]: `outbox` (each host's `<home>/filings/outbox`
//! listed over `ssh -o BatchMode=yes -o ConnectTimeout=10`, each unapplied `*.json` parsed by
//! `parse_filing`; ssh stays a class D child) and `open` (for each carried bead, whether its
//! lifecycle row is outside LANDED, SUPERSEDED, DROPPED and DONE, an `LcClient` show).
//!
//! # Decide
//!
//! The pure core is `filings_collect::pass` with `apply`, `new_bead_body` and `append_body`, split
//! into a decision over the snapshot plus a per-filing machine `seen → applied → acked`
//! ([`TRANSITIONS`]). A filing is `applied` only once its file or append succeeds; until that
//! answers it is `inflight` and not asked for again. A filing already `applied` in the carry skips
//! the apply and is only acknowledged, so an unacknowledged filing is never applied twice. An
//! apply that fails or times out alarms and is asked for again on the next tick. `apply` appends
//! when the carried bead for the host and class is open and files a new bead otherwise. Carried
//! state is `intake.filings.state { beads, applied, inflight }`. Fixtures port `filings-collect/src/tests.rs`
//! (5 cases) and `spira/test-filings-collect-units.sh`.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `intake.filings.observe` (probe) | host (ssh) | 60 s per host | tick id | an unparsable `SPIRA_FILINGS_HOSTS` |
//! | `intake.filings.file` | store | 120 s | `<host>/<name>` | a filing already in `applied` |
//! | `intake.filings.append` | store | 120 s | `<host>/<name>` | the same, or a bead no longer open |
//! | `intake.filings.ack` | host (ssh) | 60 s | `<host>/<name>` | a filing not in `applied`; runs only after the Emit that records the apply |
//!
//! file: `bead.sh file "<title>" --for builder --repo <repo>`, the body plus a `## Build` section
//! when it lacks one, then `Collected from <host>: <name>`. append: `bead.sh amend <id>
//! --append-body` with `## Filing <name> from <host>`. ack: move the file from `outbox/` to
//! `acked/`.
//! The order is Emit (`inflight += name`) → file or append → on success Emit (`applied += name`)
//! → ack → Emit (`applied -= name`).
//!
//! # Topics
//!
//! `filings-collect: ALARM <host>[/<name>]: <reason>` is a condition, retained on `watch/intake.filings/<host>` while the filing
//! it names is still in that host's outbox unapplied.
//!
//! # Silence
//!
//! An idle tick (empty outboxes) emits the probe only, and no Emit when the carry is unchanged. A
//! filing that keeps failing to parse alarms once per `<host>/<name>`, not once per tick.
//!
//! # Replaces
//!
//! `spira-filings-collect-prod.service` and `.timer`; children `ssh` ×(1 + filings) per host,
//! `bead.sh file/amend`, `spira-lc show`. Pinned config: [`KEYS`]; the persona `builder` is a
//! constant.
//!
//! # Reverse
//!
//! Release rollback restores the unit; the carry renders back to the old state file with
//! `State::render`, so the old unit resumes without a double apply. Observe mode shadows `file`,
//! `append` and `ack`, leaving filings in the outbox.

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::*;
use serde::{Deserialize, Serialize};

use filings_collect::World;

use super::trigger_groom::walk;
use super::{commands, Cycle, Transition};
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{answered_spec, carried, WATCH_PUBLISH};

pub const NAME: &str = "intake.filings";
pub const STREAM: &str = "task.intake.filings";
pub const TICK: EventKindTag = "intake.filings.tick";
pub const STATE: EventKindTag = "intake.filings.state";

pub const OBSERVE: &str = "intake.filings.observe";
pub const FILE: &str = "intake.filings.file";
pub const APPEND: &str = "intake.filings.append";
pub const ACK: &str = "intake.filings.ack";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE, APPEND, ACK, WATCH_PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INTAKE_FILINGS_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_FILINGS_HOSTS", "SPIRA_METRICS_ENDPOINT"];

/// The persona every filed bead is for.
pub const PERSONA: &str = "builder";

const DEADLINE_MS: u64 = 60_000;
const APPLY_DEADLINE_MS: u64 = 120_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub name: String,
    pub ssh: String,
    pub home: String,
}

/// `filings_collect::Filing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub class: String,
    pub action: String,
    pub repo: String,
    pub title: String,
    pub body: String,
}

/// One outbox file: its name and its parse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outboxed {
    pub name: String,
    pub filing: Result<Filing, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub hosts: Vec<Host>,
    pub outbox: BTreeMap<String, Result<Vec<Outboxed>, String>>,
    pub open: BTreeMap<String, Result<bool, String>>,
}

/// `intake.filings.state`: the bead per `host/class`, the filings applied and not yet gone from
/// the outbox (`host/name`), the filings whose apply has not answered (`host/name` to the
/// `host/class` a file is making a bead for, empty for an append), and the alarms already raised
/// (`host` or `host/name`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub beads: BTreeMap<String, String>,
    pub applied: BTreeSet<String>,
    pub inflight: BTreeMap<String, String>,
    pub alarmed: BTreeSet<String>,
    pub watch: Watched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilingState {
    Seen,
    Applied,
    Acked,
}

pub const TRANSITIONS: &[Transition<FilingState>] = &[
    Transition {
        from: FilingState::Seen,
        on: "file",
        to: FilingState::Applied,
        effects: &[FILE],
    },
    Transition {
        from: FilingState::Seen,
        on: "append",
        to: FilingState::Applied,
        effects: &[APPEND],
    },
    Transition {
        from: FilingState::Applied,
        on: "ack",
        to: FilingState::Acked,
        effects: &[ACK],
    },
];

/// The filing's next state on `on`, or a refusal naming the state it is in.
pub fn step(from: FilingState, on: &str) -> Result<FilingState, String> {
    walk(TRANSITIONS, from, on)
}

/// What `intake.filings.file` and `intake.filings.append` are handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Apply {
    pub host: Host,
    pub name: String,
    /// `host/class`: the carry key the filed bead is recorded under.
    pub key: String,
    pub filing: Filing,
    /// The bead an append goes to.
    pub bead: Option<String>,
    pub body: String,
}

/// What `intake.filings.file` answers, so the handler records the new bead under its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    pub key: String,
    pub id: String,
}

/// What `intake.filings.ack` is handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub host: Host,
    pub name: String,
}

fn lib_host(h: &Host) -> filings_collect::Host {
    filings_collect::Host {
        name: h.name.clone(),
        ssh: h.ssh.clone(),
        home: h.home.clone(),
    }
}

fn lib_filing(f: &Filing) -> filings_collect::Filing {
    let action = if f.action == "append" {
        filings_collect::Action::Append
    } else {
        filings_collect::Action::Open
    };
    filings_collect::Filing {
        class: f.class.clone(),
        action,
        repo: f.repo.clone(),
        title: f.title.clone(),
        body: f.body.clone(),
    }
}

fn effect(name: &str, key: String, input: String, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(name, key, input, deadline_ms)
}

/// A filing newly alarmed, as `(host/name, line)`.
type Raised = Vec<(String, String)>;

fn alarm(carry: &mut Carry, raised: &mut Raised, at: &str, reason: &str) {
    if carry.alarmed.insert(at.to_string()) {
        raised.push((
            at.to_string(),
            format!("filings-collect: ALARM {at}: {reason}"),
        ));
    }
}

/// The pure decision over one snapshot: the next carry and the acts. Per host, in name order, as
/// `filings_collect::pass` walks it: a filing already applied is only acknowledged; any other is
/// parsed and applied, appended to the carried bead for its host and class when that bead is
/// open, filed as a new bead otherwise. A requested apply is `inflight` until it answers; a
/// filing stays in `applied` until it leaves the outbox,
/// so it is never applied twice; the handler asks for its acknowledgement once (see
/// [`already_acked`]). A second filing of a class whose bead is being filed waits, so one class
/// never gets two beads. An unparsable filing alarms once per
/// `host/name`. An unreadable outbox is retried on the next tick and named in the tick's wide
/// event (`filings.unreadable`), not an alarm: a flapping ssh link would cost one per outage, and
/// the old per-pass alarm was the noise this task stops.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<EffectSpec>, Raised) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let mut raised = vec![];
    for h in &snap.hosts {
        let listed = match snap.outbox.get(&h.name) {
            Some(Ok(l)) => l,
            Some(Err(_)) | None => continue,
        };
        let prefix = format!("{}/", h.name);
        let present: BTreeSet<String> = listed
            .iter()
            .map(|o| format!("{prefix}{}", o.name))
            .collect();
        next.applied
            .retain(|k| !k.starts_with(&prefix) || present.contains(k));
        next.alarmed
            .retain(|k| !k.starts_with(&prefix) || present.contains(k));
        let mut filing_now: BTreeSet<String> = next
            .inflight
            .iter()
            .filter(|(at, _)| at.starts_with(&prefix))
            .map(|(_, key)| key.clone())
            .collect();
        let mut sorted: Vec<&Outboxed> = listed.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for o in sorted {
            let at = format!("{prefix}{}", o.name);
            if next.applied.contains(&at) {
                acts.push(effect(
                    ACK,
                    at.clone(),
                    serde_json::to_string(&Ack {
                        host: h.clone(),
                        name: o.name.clone(),
                    })
                    .unwrap_or_default(),
                    DEADLINE_MS,
                ));
                continue;
            }
            if next.inflight.contains_key(&at) {
                continue;
            }
            let f = match &o.filing {
                Ok(f) => f,
                Err(e) => {
                    alarm(
                        &mut next,
                        &mut raised,
                        &at,
                        &format!("cannot parse the filing: {e}"),
                    );
                    continue;
                }
            };
            let key = format!("{}/{}", h.name, f.class);
            if filing_now.contains(&key) {
                continue;
            }
            let lib = lib_filing(f);
            let bead = next.beads.get(&key).cloned();
            let (name, body, bead) = match bead.as_ref().map(|id| snap.open.get(id)) {
                Some(Some(Ok(true))) => (
                    APPEND,
                    filings_collect::append_body(&lib_host(h), &o.name, &lib),
                    bead,
                ),
                Some(Some(Err(e))) => {
                    alarm(
                        &mut next,
                        &mut raised,
                        &at,
                        &format!("cannot tell whether its bead is open: {e}"),
                    );
                    continue;
                }
                _ => {
                    filing_now.insert(key.clone());
                    (
                        FILE,
                        filings_collect::new_bead_body(&lib_host(h), &o.name, &lib),
                        None,
                    )
                }
            };
            next.inflight.insert(
                at.clone(),
                if name == FILE {
                    key.clone()
                } else {
                    String::new()
                },
            );
            let input = Apply {
                host: h.clone(),
                name: o.name.clone(),
                key,
                filing: f.clone(),
                bead,
                body,
            };
            acts.push(effect(
                name,
                at,
                serde_json::to_string(&input).unwrap_or_default(),
                APPLY_DEADLINE_MS,
            ));
        }
    }
    (next, acts, raised)
}

/// What the topics hold: each filing still alarmed and unapplied, under its host, with the
/// line that raised it.
fn standing(watch: &Watched, next: &Carry, raised: &Raised) -> Vec<Standing> {
    let held = next.alarmed.difference(&next.applied).map(|at| {
        let host = at.split('/').next().unwrap_or(at);
        // An alarm raised before the topics were carried has no line to take.
        watch.kept(at, host, || {
            raised.iter().find(|(r, _)| r == at).map_or_else(
                || format!("filings-collect: ALARM {at}"),
                |(_, line)| line.clone(),
            )
        })
    });
    held.collect()
}

/// Whether `spec` was already asked for on `stream` and has succeeded or is still in flight: an
/// acknowledgement is asked for once, and again only after it failed.
pub fn already_acked(view: &Projection, stream: &StreamKey, spec: &EffectSpec) -> bool {
    #[derive(Deserialize)]
    struct Body {
        spec: EffectSpec,
    }
    let events = view.events(stream);
    events
        .iter()
        .filter(|e| {
            e.kind.tag == EFFECT_REQUESTED
                && serde_json::from_str::<Body>(&e.kind.body)
                    .is_ok_and(|b| b.spec.name == spec.name && b.spec.input == spec.input)
        })
        .any(|req| {
            !events
                .iter()
                .any(|o| o.kind.tag == EFFECT_FAILED && o.cause.as_ref() == Some(&req.id))
        })
}

/// The carry once the apply `spec` answered `ev`: applied on success, and otherwise alarmed with
/// the failure and left to be asked for again.
fn apply_answered(carry: &Carry, spec: &EffectSpec, ev: &Event, retry_ms: u64) -> Vec<Command> {
    let at = &spec.key;
    let mut next = carry.clone();
    next.inflight.remove(at);
    if ev.kind.tag == EFFECT_SUCCEEDED {
        next.applied.insert(at.clone());
        if spec.name == FILE {
            if let Ok(filed) = serde_json::from_str::<Filed>(&ev.kind.body) {
                next.beads.insert(filed.key, filed.id);
            }
        }
        return commands(carry, &next, STATE, vec![]);
    }
    let what = spec.name.rsplit('.').next().unwrap_or(&spec.name);
    let why = match ev.kind.tag.as_str() {
        EFFECT_TIMED_OUT if ev.kind.body.is_empty() => "timed out",
        _ => ev.kind.body.as_str(),
    };
    let mut raised = vec![];
    alarm(
        &mut next,
        &mut raised,
        at,
        &format!("the {what} failed: {why}"),
    );
    let held = standing(&carry.watch, &next, &raised);
    let publish = next.watch.pass(NAME, held, ev.at);
    let mut out = commands(carry, &next, STATE, publish.into_iter().collect());
    out.push(Command::Due {
        at: ev.at + retry_ms,
    });
    out
}

/// What the observe is handed: the pinned config, the filings it need not read (applied), and the carried beads whose openness it reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveInput {
    pub config: BTreeMap<String, String>,
    pub skip: BTreeSet<String>,
    pub beads: BTreeSet<String>,
}

fn real(e: &crate::Effects) -> filings_collect::real::Real {
    filings_collect::real::Real::over(spira_store::lc_call::LcClient::socket(&e.world.lc_socket))
}

/// `intake.filings.observe`: each host's outbox over ssh, the unapplied filings parsed, and
/// whether each carried bead is still open.
pub fn run_observe(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.watch_track(&s.input);
    let input: ObserveInput =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let hosts = filings_collect::parse_hosts(
        input
            .config
            .get("SPIRA_FILINGS_HOSTS")
            .map(String::as_str)
            .unwrap_or(""),
    )?;
    let w = real(e);
    let mut outbox = BTreeMap::new();
    for h in &hosts {
        let listed = w.list(h).map(|names| {
            names
                .into_iter()
                .map(|name| {
                    let at = format!("{}/{name}", h.name);
                    let filing = if !name.ends_with(".json") {
                        Err("not a filing name".to_string())
                    } else if input.skip.contains(&at) {
                        Err("applied; not read again".to_string())
                    } else {
                        w.read(h, &name)
                            .and_then(|t| filings_collect::parse_filing(&t))
                            .map(|f| Filing {
                                class: f.class,
                                action: if f.action == filings_collect::Action::Append {
                                    "append"
                                } else {
                                    "open"
                                }
                                .into(),
                                repo: f.repo,
                                title: f.title,
                                body: f.body,
                            })
                    };
                    Outboxed { name, filing }
                })
                .collect()
        });
        outbox.insert(h.name.clone(), listed);
    }
    let open = input
        .beads
        .iter()
        .map(|id| (id.clone(), w.is_open(id)))
        .collect();
    let hosts = hosts
        .into_iter()
        .map(|h| Host {
            name: h.name,
            ssh: h.ssh,
            home: h.home,
        })
        .collect();
    serde_json::to_string(&Snapshot {
        hosts,
        outbox,
        open,
    })
    .map_err(|e| e.to_string())
}

/// `intake.filings.file`: a new builder bead; answers its id under its key.
pub fn run_file(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Apply = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let id = real(e).file(&lib_filing(&a.filing), &a.body)?;
    serde_json::to_string(&Filed { key: a.key, id }).map_err(|e| e.to_string())
}

/// `intake.filings.append`: the filing appended to its open bead.
pub fn run_append(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Apply = serde_json::from_str(&s.input).map_err(|e| format!("append input: {e}"))?;
    let id = a.bead.ok_or("an append names no bead")?;
    real(e)
        .append(
            &id,
            &a.body,
            &format!("filings-collect: {} from {}", a.name, a.host.name),
        )
        .map(|()| id)
}

/// `intake.filings.ack`: the filing moved from the host's outbox to its acked directory.
pub fn run_ack(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Ack = serde_json::from_str(&s.input).map_err(|e| format!("ack input: {e}"))?;
    real(e)
        .ack(&lib_host(&a.host), &a.name)
        .map(|()| format!("{}/{}", a.host.name, a.name))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeFilings {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
    /// An observing task's applies are shadowed and never answer, so none is kept in flight. A
    /// halted task's are held, not shadowed: they stay in flight until released and answered.
    pub observing: bool,
}

impl IntakeFilings {
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        let observing = settings.task_modes.get(NAME) == Some(&runtime::Mode::Observe);
        Ok(IntakeFilings {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
            observing,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("intake.filings/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "beads",
        drop: &[],
    },
    runtime::rows::Part::Field("applied"),
    runtime::rows::Part::Field("inflight"),
    runtime::rows::Part::Field("alarmed"),
    runtime::rows::Part::Field("watch"),
];

impl Handler for IntakeFilings {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let outcome =
            [EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT].contains(&ev.kind.tag.as_str());
        if ev.stream.0 == STREAM && outcome {
            if let Some(spec) =
                answered_spec(view, ev).filter(|s| s.name == FILE || s.name == APPEND)
            {
                return apply_answered(
                    &carried::<Carry>(view, &ev.stream, STATE),
                    &spec,
                    ev,
                    self.interval_ms,
                );
            }
        }
        if ev.stream.0 == STREAM
            && matches!(ev.kind.tag.as_str(), EFFECT_FAILED | EFFECT_TIMED_OUT)
            && answered_spec(view, ev).is_some_and(|s| s.name == ACK)
        {
            return vec![Command::Due {
                at: ev.at + self.interval_ms,
            }];
        }
        if ev.stream.0 == STREAM {
            if let Some(again) = watch_topics::again(
                view,
                ev,
                &carried::<Carry>(view, &ev.stream, STATE).watch.published,
            ) {
                return vec![Command::Effect(again)];
            }
        }
        let input = || {
            let c = carried::<Carry>(view, &ev.stream, STATE);
            let asked = ObserveInput {
                config: self.config.clone(),
                skip: c.applied.clone(),
                beads: c.beads.values().cloned().collect(),
            };
            watch_topics::asked_with(
                serde_json::to_value(&asked).unwrap_or_default(),
                NAME,
                &c.watch.published,
            )
        };
        CYCLE.handle(self.interval_ms, view, ev, input, |body| {
            let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                return vec![];
            };
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let unreadable: Vec<String> = snap
                .outbox
                .iter()
                .filter_map(|(h, o)| o.as_ref().err().map(|e| format!("{h}: {e}")))
                .collect();
            if !unreadable.is_empty() {
                ctx.event()
                    .set("filings.unreadable", unreadable.join("; ").as_str());
            }
            let (mut next, mut acts, raised) = decide(&carry, &snap);
            if self.observing {
                next.inflight.clear();
            }
            let held = standing(&carry.watch, &next, &raised);
            acts.extend(next.watch.pass(NAME, held, ev.at));
            acts.retain(|a| a.name != ACK || !already_acked(view, &ev.stream, a));
            commands(&carry, &next, STATE, acts)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch_topics;

    fn unparsable() -> Snapshot {
        let outboxed = Outboxed {
            name: "a.json".into(),
            filing: Err("bad".into()),
        };
        let host = Host {
            name: "h".into(),
            ssh: "h".into(),
            home: "h".into(),
        };
        Snapshot {
            hosts: vec![host],
            outbox: BTreeMap::from([("h".to_string(), Ok(vec![outboxed]))]),
            open: BTreeMap::new(),
        }
    }

    #[test_id(t24x9w4)]
    #[test]
    fn the_row_observes_only_when_its_configured_task_mode_says_so() {
        let mut settings = crate::settings::fixture();
        for (mode, observing) in [(runtime::Mode::Observe, true), (runtime::Mode::Act, false)] {
            settings.task_modes.insert(NAME.into(), mode);
            assert_eq!(
                IntakeFilings::from_settings(&settings).map(|t| t.observing),
                Ok(observing)
            );
        }
    }

    #[test_id(tu27wvi)]
    #[test]
    fn an_alarmed_filing_publishes_the_condition_on_its_hosts_topic() {
        let task = IntakeFilings {
            interval_ms: 1000,
            config: BTreeMap::new(),
            observing: false,
        };
        let mut rig = watch_topics::fired(
            task.registration(),
            IntakeFilings::boot(),
            OBSERVE,
            serde_json::to_string(&unparsable()).unwrap(),
        );
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["h"])
        );
        assert_eq!(
            change.set["h"].text,
            "filings-collect: ALARM h/a.json: cannot parse the filing: bad"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(t174clh)]
    #[test]
    fn an_alarm_raised_before_the_topics_is_still_published() {
        let old = Carry {
            alarmed: BTreeSet::from(["h/a.json".to_string()]),
            ..Carry::default()
        };
        let (next, _, raised) = decide(&old, &unparsable());
        assert_eq!(
            standing(&old.watch, &next, &raised)
                .iter()
                .map(|h| h.line.as_str())
                .collect::<Vec<_>>(),
            ["filings-collect: ALARM h/a.json"]
        );
    }
    fn one_filing() -> Snapshot {
        let host = Host {
            name: "h".into(),
            ssh: "h".into(),
            home: "h".into(),
        };
        let filing = Filing {
            class: "c".into(),
            action: "file".into(),
            repo: "r".into(),
            title: "t".into(),
            body: "b\n\n## Build\nx".into(),
        };
        Snapshot {
            hosts: vec![host],
            outbox: BTreeMap::from([(
                "h".to_string(),
                Ok(vec![Outboxed {
                    name: "a.json".into(),
                    filing: Ok(filing),
                }]),
            )]),
            open: BTreeMap::new(),
        }
    }

    /// The row with its period taken away, so that only a cause or a `Due` runs its observe again.
    fn periodless(
        file: Result<String, String>,
        ack: Result<String, String>,
    ) -> runtime::taskrig::TaskRig {
        let world = serde_json::to_string(&one_filing()).unwrap();
        let wake = runtime::Wake {
            min_gap_ms: 1000,
            reads: vec!["lifecycle/"],
            ..Default::default()
        };
        let task = IntakeFilings {
            interval_ms: 1000,
            config: BTreeMap::new(),
            observing: false,
        };
        let mut rig = runtime::taskrig::TaskRig::new(1, task.registration().with_wake(wake))
            .unwrap()
            .with_sweep()
            .double(OBSERVE, move |_| Ok(world.clone()))
            .double(FILE, move |_| file.clone())
            .double(ACK, move |_| ack.clone())
            .double(crate::watchers::WATCH_PUBLISH, |_| Ok(String::new()));
        let (_, stream, kind) = IntakeFilings::boot();
        rig.tick(stream, kind).unwrap();
        rig
    }

    #[test_id(tlan63d)]
    #[test]
    fn a_failed_apply_is_asked_for_again_a_cadence_after_it_failed_and_no_sooner() {
        let mut rig = periodless(Err("down".into()), Ok(String::new()));
        assert_eq!(crate::tasks::f::asked(&rig, FILE), 1);
        rig.advance(999).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, FILE), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            crate::tasks::f::asked(&rig, FILE),
            2,
            "the apply that failed is asked for at its failure plus the cadence"
        );
    }

    #[test_id(t6nl2do)]
    #[test]
    fn a_failed_ack_is_asked_for_again_a_cadence_after_it_failed_and_no_sooner() {
        let mut rig = periodless(
            Ok(r#"{"key":"h/c","id":"sp-new"}"#.into()),
            Err("ssh down".into()),
        );
        assert_eq!(
            crate::tasks::f::asked(&rig, ACK),
            0,
            "the apply answered, the ack waits for the next look"
        );
        rig.deliver(
            runtime::event::STORE_STREAM,
            runtime::event::StoreChanged {
                rev: 1,
                keys: vec!["lifecycle/sp-x".into()],
                reload: false,
                ..Default::default()
            }
            .kind(),
        )
        .unwrap();
        rig.advance(1000).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, ACK), 1);
        rig.advance(999).unwrap();
        assert_eq!(crate::tasks::f::asked(&rig, ACK), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            crate::tasks::f::asked(&rig, ACK),
            2,
            "the ack that failed is asked for at its failure plus the cadence"
        );
    }
}
