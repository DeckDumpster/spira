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
use task_kernel::Settings;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use filings_collect::World;

use super::trigger_groom::walk;
use super::{commands, Cycle, Transition};
use task_kernel::answers::{answered_spec, carried, WATCH_PUBLISH};
use task_kernel::watch_topics::{self, Standing, Watched};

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

fn real<E: crate::Host>(e: &E) -> filings_collect::real::Real {
    filings_collect::real::Real::over(spira_store::lc_call::LcClient::socket(e.lc_socket()))
}

/// `intake.filings.observe`: each host's outbox over ssh, the unapplied filings parsed, and
/// whether each carried bead is still open.
pub fn run_observe<E: crate::Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_file<E: crate::Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Apply = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let id = real(e).file(&lib_filing(&a.filing), &a.body)?;
    serde_json::to_string(&Filed { key: a.key, id }).map_err(|e| e.to_string())
}

/// `intake.filings.append`: the filing appended to its open bead.
pub fn run_append<E: crate::Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_ack<E: crate::Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        let observing = settings.observing(NAME);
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IntakeFilings::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Poll,
            "the outboxes are on other hosts, read over ssh",
            |s| crate::cadence(s, CADENCE_KEY),
        )),
        effects: EFFECTS,
        runners: &[
            (OBSERVE, run_observe),
            (FILE, run_file),
            (APPEND, run_append),
            (ACK, run_ack),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, IntakeFilings::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("intake.filings.ack", runtime::pools::EffectClass::Host),
    ("intake.filings.append", runtime::pools::EffectClass::Store),
    ("intake.filings.file", runtime::pools::EffectClass::Store),
    ("intake.filings.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Host {
        Host {
            name: "h".into(),
            ssh: "ssh-h".into(),
            home: "home-h".into(),
        }
    }

    fn filing(class: &str) -> Filing {
        Filing {
            class: class.into(),
            action: "open".into(),
            repo: "r".into(),
            title: "t".into(),
            body: "b".into(),
        }
    }

    fn outboxed(name: &str, class: &str) -> Outboxed {
        Outboxed {
            name: name.into(),
            filing: Ok(filing(class)),
        }
    }

    fn snap(files: Vec<Outboxed>) -> Snapshot {
        Snapshot {
            hosts: vec![host()],
            outbox: [("h".to_string(), Ok(files))].into(),
            open: BTreeMap::new(),
        }
    }

    fn input_of<T: serde::de::DeserializeOwned>(spec: &EffectSpec) -> T {
        serde_json::from_str(&spec.input).unwrap()
    }

    fn event(tag: &str, body: &str, at: u64, id: &str, cause: Option<&str>) -> Event {
        Event {
            id: EventId(id.into()),
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: cause.map(|c| EventId(c.into())),
            correlation: CorrelationId("c".into()),
        }
    }

    fn requested(id: &str, spec: &EffectSpec) -> Event {
        let body = serde_json::json!({ "stream": STREAM, "spec": spec }).to_string();
        event(EFFECT_REQUESTED, &body, 1, id, None)
    }

    fn carry_event(c: &Carry) -> Event {
        event(STATE, &serde_json::to_string(c).unwrap(), 2, "st", None)
    }

    fn task(observing: bool) -> IntakeFilings {
        IntakeFilings {
            interval_ms: 60_000,
            config: [("SPIRA_FILINGS_HOSTS".to_string(), "h".to_string())].into(),
            observing,
        }
    }

    fn handled(task: &IntakeFilings, events: &[Event], ev: &Event) -> Vec<Command> {
        let mut view = Projection::default();
        events.iter().for_each(|e| view.push(e));
        view.push(ev);
        task.handle(&Ctx::new(ev.at, 1), &view, ev)
    }

    fn effects(out: &[Command]) -> Vec<&EffectSpec> {
        out.iter()
            .filter_map(|c| match c {
                Command::Effect(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    fn emitted(out: &[Command]) -> Carry {
        out.iter()
            .find_map(|c| match c {
                Command::Emit(k) if k.tag == STATE => Some(serde_json::from_str(&k.body).unwrap()),
                _ => None,
            })
            .expect("a carry was emitted")
    }

    #[test_id(tdt1u0c)]
    #[test]
    fn a_filing_is_applied_then_acknowledged_and_never_the_other_way_round() {
        assert_eq!(step(FilingState::Seen, "file"), Ok(FilingState::Applied));
        assert_eq!(step(FilingState::Seen, "append"), Ok(FilingState::Applied));
        assert_eq!(step(FilingState::Applied, "ack"), Ok(FilingState::Acked));
        assert!(step(FilingState::Seen, "ack")
            .unwrap_err()
            .contains("no step on ack from Seen"));
        assert!(step(FilingState::Acked, "file").is_err());
    }

    #[test_id(t9xwhsi)]
    #[test]
    fn a_new_filing_asks_for_a_bead_keyed_by_host_and_file_and_is_carried_in_flight() {
        let (next, acts, raised) = decide(&Carry::default(), &snap(vec![outboxed("f1", "c")]));
        assert!(raised.is_empty());
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (FILE, "h/f1")
        );
        assert_eq!(acts[0].deadline_ms, APPLY_DEADLINE_MS);
        let apply: Apply = input_of(&acts[0]);
        assert_eq!((apply.key.as_str(), apply.bead), ("h/c", None));
        assert_eq!(next.inflight["h/f1"], "h/c");
    }

    #[test_id(tcfnggj)]
    #[test]
    fn a_second_filing_of_a_class_whose_bead_is_being_filed_waits() {
        let s = snap(vec![
            outboxed("f1", "c"),
            outboxed("f2", "c"),
            outboxed("f3", "d"),
        ]);
        let (next, acts, _) = decide(&Carry::default(), &s);
        let keys: Vec<_> = acts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["h/f1", "h/f3"]);
        assert!(!next.inflight.contains_key("h/f2"));
    }

    #[test_id(tu9xekx)]
    #[test]
    fn a_class_whose_carried_bead_is_open_is_appended_to_and_one_whose_bead_closed_is_filed_anew() {
        let carry = Carry {
            beads: [("h/c".to_string(), "bd-1".to_string())].into(),
            ..Carry::default()
        };
        let mut s = snap(vec![outboxed("f1", "c")]);
        s.open.insert("bd-1".into(), Ok(true));
        let (next, acts, _) = decide(&carry, &s);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (APPEND, "h/f1")
        );
        assert_eq!(input_of::<Apply>(&acts[0]).bead.as_deref(), Some("bd-1"));
        assert_eq!(next.inflight["h/f1"], "");

        s.open.insert("bd-1".into(), Ok(false));
        assert_eq!(decide(&carry, &s).1[0].name, FILE);
    }

    #[test_id(tx0731w)]
    #[test]
    fn a_bead_whose_openness_cannot_be_read_holds_the_filing_and_alarms_once() {
        let carry = Carry {
            beads: [("h/c".to_string(), "bd-1".to_string())].into(),
            ..Carry::default()
        };
        let mut s = snap(vec![outboxed("f1", "c")]);
        s.open.insert("bd-1".into(), Err("store down".into()));
        let (next, acts, raised) = decide(&carry, &s);
        assert!(acts.is_empty());
        assert_eq!(raised.len(), 1);
        assert!(raised[0]
            .1
            .contains("cannot tell whether its bead is open: store down"));
        assert!(next.alarmed.contains("h/f1"));
        let (_, _, again) = decide(&next, &s);
        assert!(again.is_empty());
    }

    #[test_id(t7rps8b)]
    #[test]
    fn a_filing_that_does_not_parse_alarms_once_and_is_not_applied() {
        let bad = Outboxed {
            name: "f1".into(),
            filing: Err("no class".into()),
        };
        let (next, acts, raised) = decide(&Carry::default(), &snap(vec![bad.clone()]));
        assert!(acts.is_empty());
        assert!(raised[0].1.contains("cannot parse the filing: no class"));
        assert!(decide(&next, &snap(vec![bad])).2.is_empty());
    }

    #[test_id(t7n4s9a)]
    #[test]
    fn an_applied_filing_still_in_the_outbox_is_only_acknowledged_and_one_gone_is_forgotten() {
        let carry = Carry {
            applied: ["h/f1".to_string(), "h/gone".to_string()].into(),
            alarmed: ["h/gone".to_string()].into(),
            ..Carry::default()
        };
        let (next, acts, _) = decide(&carry, &snap(vec![outboxed("f1", "c")]));
        assert_eq!(acts.len(), 1);
        assert_eq!((acts[0].name.as_str(), acts[0].key.as_str()), (ACK, "h/f1"));
        assert_eq!(input_of::<Ack>(&acts[0]).name, "f1");
        assert_eq!(next.applied, ["h/f1".to_string()].into());
        assert!(next.alarmed.is_empty());
    }

    #[test_id(tevh6jb)]
    #[test]
    fn a_filing_whose_apply_has_not_answered_is_not_asked_for_again() {
        let carry = Carry {
            inflight: [("h/f1".to_string(), "h/c".to_string())].into(),
            ..Carry::default()
        };
        assert!(decide(&carry, &snap(vec![outboxed("f1", "c")]))
            .1
            .is_empty());
    }

    #[test_id(t5oxst7)]
    #[test]
    fn a_host_whose_outbox_could_not_be_read_or_was_not_listed_leaves_the_carry_alone() {
        let carry = Carry {
            applied: ["h/f1".to_string()].into(),
            ..Carry::default()
        };
        let mut s = snap(vec![]);
        s.outbox.insert("h".into(), Err("ssh".into()));
        assert_eq!(decide(&carry, &s), (carry.clone(), vec![], vec![]));
        s.outbox.clear();
        assert_eq!(decide(&carry, &s), (carry, vec![], vec![]));
    }

    #[test_id(tbw432j)]
    #[test]
    fn an_apply_that_succeeded_is_applied_and_a_filed_bead_is_recorded_under_its_key() {
        let spec = EffectSpec::keyed(FILE, "h/f1", "{}", 1);
        let carry = Carry {
            inflight: [("h/f1".to_string(), "h/c".to_string())].into(),
            ..Carry::default()
        };
        let body = serde_json::to_string(&Filed {
            key: "h/c".into(),
            id: "bd-5".into(),
        })
        .unwrap();
        let ok = event(EFFECT_SUCCEEDED, &body, 9, "a", Some("req"));
        let out = apply_answered(&carry, &spec, &ok, 60_000);
        let next = emitted(&out);
        assert!(next.inflight.is_empty());
        assert!(next.applied.contains("h/f1"));
        assert_eq!(next.beads["h/c"], "bd-5");
        assert!(!out.iter().any(|c| matches!(c, Command::Due { .. })));
    }

    #[test_id(tpudzdm)]
    #[test]
    fn an_apply_that_failed_or_timed_out_alarms_names_why_and_is_retried_a_period_on() {
        let spec = EffectSpec::keyed(APPEND, "h/f1", "{}", 1);
        let carry = Carry {
            inflight: [("h/f1".to_string(), String::new())].into(),
            ..Carry::default()
        };
        let failed = event(EFFECT_FAILED, "ssh refused", 1_000, "a", Some("req"));
        let out = apply_answered(&carry, &spec, &failed, 60_000);
        let next = emitted(&out);
        assert!(next.inflight.is_empty() && next.applied.is_empty());
        assert!(next.alarmed.contains("h/f1"));
        assert!(next
            .watch
            .held
            .iter()
            .any(|s| s.line.contains("the append failed: ssh refused")));
        assert!(matches!(out.last(), Some(Command::Due { at: 61_000 })));

        let timed = event(EFFECT_TIMED_OUT, "", 2_000, "b", Some("req"));
        let next = emitted(&apply_answered(&carry, &spec, &timed, 60_000));
        assert!(next
            .watch
            .held
            .iter()
            .any(|s| s.line.contains("the append failed: timed out")));
    }

    #[test_id(tdcr3pb)]
    #[test]
    fn an_acknowledgement_is_asked_once_and_again_only_after_it_failed() {
        let ack = EffectSpec::keyed(ACK, "h/f1", "in", 1);
        let stream = StreamKey(STREAM.into());
        let mut view = Projection::default();
        assert!(!already_acked(&view, &stream, &ack));
        view.push(&requested("r1", &ack));
        assert!(already_acked(&view, &stream, &ack));
        view.push(&event(EFFECT_FAILED, "x", 3, "o", Some("r1")));
        assert!(!already_acked(&view, &stream, &ack));
        let other = EffectSpec::keyed(ACK, "h/f2", "other", 1);
        view.push(&requested("r2", &other));
        assert!(!already_acked(&view, &stream, &ack));
    }

    #[test_id(t5wyslt)]
    #[test]
    fn a_tick_probes_with_the_config_the_applied_filings_and_the_carried_beads_and_rearms() {
        let carry = Carry {
            applied: ["h/f1".to_string()].into(),
            beads: [("h/c".to_string(), "bd-1".to_string())].into(),
            ..Carry::default()
        };
        let out = handled(
            &task(false),
            &[carry_event(&carry)],
            &event(TICK, "", 1_000, "t", None),
        );
        let Command::Probe(p) = &out[0] else {
            panic!("expected a probe first")
        };
        assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, DEADLINE_MS));
        let asked: serde_json::Value = serde_json::from_str(&p.input).unwrap();
        assert_eq!(asked["skip"], serde_json::json!(["h/f1"]));
        assert_eq!(asked["beads"], serde_json::json!(["bd-1"]));
        assert!(matches!(&out[1], Command::Timer { at: 61_000, .. }));
    }

    #[test_id(t2p5ivr)]
    #[test]
    fn an_observe_answer_applies_the_filing_and_carries_it_in_flight_unless_the_task_only_observes()
    {
        let probe = requested("req", &EffectSpec::probe(OBSERVE, "", DEADLINE_MS));
        let body = serde_json::to_string(&snap(vec![outboxed("f1", "c")])).unwrap();
        let answer = event(EFFECT_SUCCEEDED, &body, 9, "a", Some("req"));
        let out = handled(&task(false), std::slice::from_ref(&probe), &answer);
        assert_eq!(effects(&out)[0].name, FILE);
        assert!(emitted(&out).inflight.contains_key("h/f1"));

        let out = handled(&task(true), &[probe], &answer);
        assert_eq!(effects(&out)[0].name, FILE);
        assert!(!out
            .iter()
            .any(|c| matches!(c, Command::Emit(k) if k.tag == STATE)));
    }

    #[test_id(tqqk724)]
    #[test]
    fn an_acknowledgement_already_asked_for_is_not_asked_for_again_by_the_next_look() {
        let carry = Carry {
            applied: ["h/f1".to_string()].into(),
            ..Carry::default()
        };
        let ack = EffectSpec::keyed(
            ACK,
            "h/f1",
            serde_json::to_string(&Ack {
                host: host(),
                name: "f1".into(),
            })
            .unwrap(),
            DEADLINE_MS,
        );
        let probe = requested("req", &EffectSpec::probe(OBSERVE, "", DEADLINE_MS));
        let body = serde_json::to_string(&snap(vec![outboxed("f1", "c")])).unwrap();
        let answer = event(EFFECT_SUCCEEDED, &body, 9, "a", Some("req"));
        let first = handled(&task(false), &[carry_event(&carry), probe.clone()], &answer);
        assert_eq!(effects(&first)[0].name, ACK);
        let again = handled(
            &task(false),
            &[carry_event(&carry), probe, requested("ack", &ack)],
            &answer,
        );
        assert!(effects(&again).iter().all(|e| e.name != ACK));
    }

    #[test_id(tv3qmst)]
    #[test]
    fn a_failed_acknowledgement_wakes_the_task_a_period_on_and_a_failed_apply_alarms() {
        let ack = EffectSpec::keyed(ACK, "h/f1", "in", 1);
        let out = handled(
            &task(false),
            &[requested("ack", &ack)],
            &event(EFFECT_FAILED, "x", 5_000, "o", Some("ack")),
        );
        assert!(matches!(&out[..], [Command::Due { at: 65_000 }]));

        let apply = EffectSpec::keyed(FILE, "h/f1", "{}", 1);
        let out = handled(
            &task(false),
            &[requested("ap", &apply)],
            &event(EFFECT_FAILED, "boom", 5_000, "o", Some("ap")),
        );
        assert!(emitted(&out).alarmed.contains("h/f1"));
        assert!(matches!(out.last(), Some(Command::Due { at: 65_000 })));
    }

    #[test_id(tecc4ut)]
    #[test]
    fn an_answer_that_is_not_a_snapshot_asks_for_nothing() {
        let probe = requested("req", &EffectSpec::probe(OBSERVE, "", DEADLINE_MS));
        let junk = event(EFFECT_SUCCEEDED, "nope", 9, "a", Some("req"));
        assert!(handled(&task(false), &[probe], &junk).is_empty());
    }
}
