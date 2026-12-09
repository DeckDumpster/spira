//! Task `concierge.ensure`: starts the installed `concierge.service` (`concierge.sh start`) only
//! when the Concierge session is gone or changed. Replaces `concierge.timer`, whose every run
//! started 27 processes to find nothing to do.
//!
//! Observe, with no program started and nothing read under `/proc`: the session record, the
//! unit manager's answer for the scope the launcher starts `claude` in (active, and its
//! invocation), the settings file `release session-hook install` writes, and the target of the
//! release `current` link. Decide: any difference from the last look, or no holder, asks
//! for a start; whether to start, resume or refuse stays `concierge.sh start`'s. A start that
//! went red is not repeated under an unchanged observation (`law-a-retry-must-change-an-input`).
//!
//! Whether the session reads its deliveries is `spira-sub run`'s verdict, asked on each observe
//! and mailed once per episode, which ends when it is `reading` again. Nothing announces that
//! verdict, so a look that finds it unconfirmed asks for the next one [`CADENCE_MS`] on.
//!
//! The holder is the scope with a `claude` among its members, and the launcher's tmux touches
//! [`CLAUDE_EXITED`] when the pane dies: the cause for a `claude` that exits from a scope kept active.
//!
//! The row runs when the session record, that marker, the client settings, the release directory or its unit
//! changes, and [`FIRST_TICK_MS`] after boot; never because time passed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runtime::event::*;
use runtime::units::UnitHandle;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;
use spira_sub::protocol::{Reading, ReadingState, Reply, Request};
use spira_sub::transcript::read_record;
pub use spira_sub::transcript::Record;

use task_kernel::alert::Alert;
use task_kernel::{Reads, Settings, Task};

use crate::Host;
use task_kernel::answers::{answered_effect, carried};

pub const NAME: &str = "concierge.ensure";
pub const STREAM: &str = "concierge.ensure";
pub const TICK: EventKindTag = "concierge.ensure.tick";
pub const STATE: EventKindTag = "concierge.ensure.state";
pub const OBSERVE: &str = "concierge.ensure.observe";
pub const START: &str = runtime::units::UNIT_START_INSTALLED;
pub const ALERT: &str = "concierge.ensure.alert";
pub const EFFECTS: &[&str] = &[OBSERVE, START, ALERT];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_CLIENT_SETTINGS",
    "SPIRA_RELEASES",
    spira_config::sub::CONTROL_DIR_KEY,
];
pub const SERVICE: &str = "concierge.service";
pub const SCOPE: &str = "spira-concierge-session.scope";
/// The `comm` of the process the launcher starts in [`SCOPE`].
pub const CLAUDE_COMM: &str = "claude";
/// Touched in the run directory when the session's pane dies: the `claude` having exited, which
/// leaves a scope that leftovers keep active unchanged.
pub const CLAUDE_EXITED: &str = "concierge-claude-exited";
pub const CADENCE_MS: u64 = 600_000;
pub const FIRST_TICK_MS: u64 = 60_000;
/// The body of the boot tick; the ticks a wake delivers carry none.
const BOOT: &str = "boot";
const OBSERVE_DEADLINE_MS: u64 = 5_000;
const START_DEADLINE_MS: u64 = 30_000;
const ALERT_DEADLINE_MS: u64 = 10_000;
const MAILBOX: &str = "operator";
const FROM: &str = "Concierge Ensure <concierge-ensure@spira>";

pub const fn row<S: Settings + 'static, E: Host>() -> Task<S, E> {
    Task {
    name: NAME,
    reads: Reads::None,
    plane: runtime::Plane::Work,
    signal: &[ALERT],
    boot: ConciergeEnsure::boot,
    cadence_ms: |_| 0,
    files: |_| Config::pinned().map(|c| watched(&c)).unwrap_or_default(),
    units: |_| vec![SERVICE.to_string(), SCOPE.to_string()],
    forge: &[],
    topics: &[],
    period: None,
    wake: task_kernel::wake::keep,
    effects: EFFECTS,
    runners: &[
        (OBSERVE, |e, _, s| observe(e, &s.input)),
        (ALERT, |e, _, s| e.send_alert(&s.input)),
    ],
    keys: &[KEYS],
    build: |_| ConciergeEnsure::pinned().registration(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: PathBuf,
    pub settings: PathBuf,
    pub releases: PathBuf,
    /// The Concierge's `spira-sub run` control socket.
    pub sub_socket: PathBuf,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        let path = |k: &str| cfg(k).map(PathBuf::from);
        let control = spira_config::sub::control_dir(&cfg("SPIRA_RUN")?, &cfg)?;
        let sub_socket =
            spira_sub::run::socket_path(Path::new(&control), spira_sub::cli::DEFAULT_NAME);
        Ok(Config {
            run: path("SPIRA_RUN")?,
            settings: path("SPIRA_CLIENT_SETTINGS")?,
            releases: path("SPIRA_RELEASES")?,
            sub_socket,
        })
    }
}

/// What [`observe_at`] reads: the session record, the settings file and the release directory `current` is renamed over in.
pub fn watched(config: &Config) -> Vec<PathBuf> {
    vec![
        config.run.join(spira_sub::transcript::RECORD),
        config.run.join(CLAUDE_EXITED),
        config.settings.clone(),
        config.releases.clone(),
    ]
}

/// Whether the look leaves the session's reading unconfirmed and a fault if it stays so: no
/// acking reader before one ever acked is a channel not armed.
fn unconfirmed(next: &Carry, snap: &Snapshot) -> bool {
    snap.reading.as_ref().is_some_and(|r| {
        r.state != ReadingState::Reading
            && !(r.state == ReadingState::Gone && next.reading_acked_ms.is_none())
    })
}

/// The session is the same holder only in the same invocation of its scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub invocation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub record: Option<Record>,
    pub holder: Option<Holder>,
    pub settings_mtime_ms: Option<u64>,
    pub release_target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub obs: Observation,
    /// The service's `Result` as the manager reports it; `success` for a unit that never ran.
    pub unit_result: Option<String>,
    pub reading: Option<Reading>,
    /// `run` did not answer, so `reading` is this probe's `gone` and knows of no ack.
    pub run_down: bool,
}

/// The probe's input: where to look.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub run: PathBuf,
    pub settings: PathBuf,
    pub releases: PathBuf,
    pub sub_socket: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub obs: Observation,
    pub start_failed: bool,
    pub alerted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub held: Option<Observation>,
    pub started: Option<Started>,
    /// The reading states already mailed in this episode.
    pub reading_alerted: BTreeSet<String>,
    /// The latest ack of the `run` that last answered: what outlives its going down.
    pub reading_acked_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub start: bool,
    pub alert: Option<String>,
    /// The whole line to mail about a session that is not reading.
    pub reading_alert: Option<String>,
}

/// The line to mail about the snapshot's reading, if any; keeps the episode in `carry`.
fn judge_reading(carry: &mut Carry, reading: &Reading, run_down: bool) -> Option<String> {
    if !run_down {
        carry.reading_acked_ms = reading.last_ack_ms;
    }
    if reading.state == ReadingState::Reading {
        carry.reading_alerted.clear();
        return None;
    }
    let last_ack = carry.reading_acked_ms;
    // No acking reader before one ever acked is a channel not armed, which is not a fault.
    let deliberate = reading.state == ReadingState::Gone && last_ack.is_none();
    let state = reading.state.name();
    if deliberate || !carry.reading_alerted.insert(state.to_string()) {
        return None;
    }
    let unacked = if run_down {
        "unknown (run does not answer)".to_string()
    } else {
        reading.unacked.to_string()
    };
    let last_ack = last_ack.map_or("none".to_string(), |ms| ms.to_string());
    Some(format!("the Concierge is not reading its deliveries: {state}, unacked {unacked}, last_ack_ms {last_ack}; see the topic subscriber/{}/reading", spira_sub::cli::DEFAULT_NAME))
}

pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Decision) {
    let obs = &snap.obs;
    let unit_red = snap.unit_result.as_deref().is_some_and(|r| r != "success");
    let mut started = carry.started.clone().filter(|s| s.obs == *obs);
    let red = started.as_ref().is_some_and(|s| s.start_failed || unit_red);
    let start =
        !red && (obs.holder.is_none() || carry.held.as_ref().is_none_or(|held| moved(held, obs)));
    let mut alert = None;
    if let Some(s) = started.as_mut().filter(|s| red && !s.alerted) {
        s.alerted = true;
        alert = Some(if s.start_failed {
            "the start was refused".to_string()
        } else {
            format!(
                "the unit's Result is {}",
                snap.unit_result.as_deref().unwrap_or_default()
            )
        });
    }
    if start {
        started = Some(Started {
            obs: obs.clone(),
            start_failed: false,
            alerted: false,
        });
    }
    let mut next = Carry {
        held: Some(obs.clone()),
        started,
        ..carry.clone()
    };
    let reading_alert = snap
        .reading
        .as_ref()
        .and_then(|reading| judge_reading(&mut next, reading, snap.run_down));
    (
        next,
        Decision {
            start,
            alert,
            reading_alert,
        },
    )
}

/// Whether `obs` differs from `held` in anything a start could answer: a holder that appears where
/// there was none is the Concierge a start brought back, not a change.
fn moved(held: &Observation, obs: &Observation) -> bool {
    held.record != obs.record
        || held.settings_mtime_ms != obs.settings_mtime_ms
        || held.release_target != obs.release_target
        || (held.holder.is_some() && held.holder != obs.holder)
}

pub struct ConciergeEnsure {
    pub config: Result<Config, String>,
}

impl ConciergeEnsure {
    pub fn new(config: Config) -> Self {
        ConciergeEnsure { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        ConciergeEnsure {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("concierge.ensure/boot", STREAM, EventKind::new(TICK, BOOT))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(RowCodec {
                stream: STREAM,
                also: &[],
                tag: STATE,
                split: runtime::rows::split_whole,
                join: runtime::rows::join_whole,
            })
    }
}

/// What of a carry is a row: whether the session ever acked, not when it last did, which moves
/// with every delivery.
fn persisted(carry: &Carry) -> Carry {
    Carry {
        reading_acked_ms: carry.reading_acked_ms.map(|_| 0),
        ..carry.clone()
    }
}

fn carry_commands(before: &Carry, after: &Carry, acts: Vec<EffectSpec>) -> Vec<Command> {
    let mut out = task_kernel::flow::commands(before, after, STATE, acts);
    if persisted(before) == persisted(after) {
        for c in &mut out {
            if let Command::Emit(kind) = c {
                *c = Command::Note(kind.clone());
            }
        }
    }
    out
}

impl Handler for ConciergeEnsure {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let config = match &self.config {
            Ok(c) => c,
            Err(e) => {
                ctx.event().set("config.refused", e.as_str());
                return vec![];
            }
        };
        let carry: Carry = carried(view, &ev.stream, STATE);
        match ev.kind.tag.as_str() {
            TICK if ev.kind.body == BOOT => {
                let first = ev.at + FIRST_TICK_MS;
                vec![
                    Command::Timer {
                        at: first,
                        kind: EventKind::new(TICK, ""),
                    },
                    Command::Due { at: first },
                ]
            }
            TICK => {
                let look = Look {
                    run: config.run.clone(),
                    settings: config.settings.clone(),
                    releases: config.releases.clone(),
                    sub_socket: config.sub_socket.clone(),
                };
                vec![Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    serde_json::to_string(&look).unwrap_or_default(),
                    OBSERVE_DEADLINE_MS,
                ))]
            }
            _ => match answered_effect(view, ev).as_deref() {
                Some(OBSERVE) => {
                    let Some(snap) = task_kernel::flow::answer::<Snapshot>(view, ev, OBSERVE) else {
                        return vec![];
                    };
                    let (next, d) = decide(&carry, &snap);
                    let mut acts = vec![];
                    if d.start {
                        acts.push(EffectSpec::keyed(
                            START,
                            format!("{NAME}:{}", ev.at),
                            serde_json::to_string(&UnitHandle::named(SERVICE)).unwrap_or_default(),
                            START_DEADLINE_MS,
                        ));
                    }
                    if let Some(why) = d.alert {
                        let line = format!(
                            "{SERVICE} did not bring the Concierge back ({why}); see {}",
                            config.run.join("concierge.log").display()
                        );
                        acts.push(
                            Alert::of(MAILBOX, FROM, "concierge", "alert", &line).effect(
                                ALERT,
                                format!("{NAME}:alert:{}", ev.at),
                                ALERT_DEADLINE_MS,
                            ),
                        );
                    }
                    if let Some(line) = d.reading_alert {
                        acts.push(
                            Alert::of(MAILBOX, FROM, "concierge", "alert", &line).effect(
                                ALERT,
                                format!("{NAME}:reading:{}", ev.at),
                                ALERT_DEADLINE_MS,
                            ),
                        );
                    }
                    let mut out = carry_commands(&carry, &next, acts);
                    out.extend(unconfirmed(&next, &snap).then_some(Command::Due {
                        at: ev.at + CADENCE_MS,
                    }));
                    out
                }
                // A start lost at a restart was not refused: the next observe decides.
                Some(START) if !task_kernel::answers::lost_at_restart(ev) => {
                    let mut next = carry.clone();
                    if let Some(s) = next.started.as_mut() {
                        s.start_failed = ev.kind.tag != EFFECT_SUCCEEDED;
                    }
                    carry_commands(&carry, &next, vec![])
                }
                _ => vec![],
            },
        }
    }
}

/// What `spira-sub run` on `socket` says of the session reading, and whether `run` is down: a
/// socket that is absent or does not answer is, so nothing is reading.
pub fn reading_at(socket: &Path) -> (Reading, bool) {
    // Half the probe's deadline, so a hung `run` reads gone instead of losing the observation.
    let answered = match spira_sub::client::call_within(
        socket,
        &Request::Reading,
        Duration::from_millis(OBSERVE_DEADLINE_MS / 2),
    ) {
        Ok(Reply::Done { out, .. }) => serde_json::from_str(&out).ok(),
        _ => None,
    };
    let run_down = answered.is_none();
    (
        answered.unwrap_or(Reading {
            state: ReadingState::Gone,
            since_ms: 0,
            last_ack_ms: None,
            unacked: 0,
        }),
        run_down,
    )
}

/// The probe: [`observe_at`], [`holder_in`], [`reading_at`] and the service's `Result` from the unit manager.
pub fn observe<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let unit_result = e.units()
        .as_deref()
        .and_then(|u| u.detail(&UnitHandle::named(SERVICE)).ok())
        .and_then(|d| d.result);
    let (reading, run_down) = reading_at(&look.sub_socket);
    let holder = e.units().as_deref().and_then(holder_in);
    serde_json::to_string(&Snapshot {
        obs: Observation {
            holder,
            ..observe_at(&look)
        },
        unit_result,
        reading: Some(reading),
        run_down,
    })
    .map_err(|e| e.to_string())
}

pub fn observe_at(look: &Look) -> Observation {
    let record = read_record(&look.run);
    let settings_mtime_ms = std::fs::metadata(&look.settings)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let release_target = std::fs::read_link(look.releases.join(release::activate::CURRENT))
        .ok()
        .map(|t| t.display().to_string());
    Observation {
        record,
        holder: None,
        settings_mtime_ms,
        release_target,
    }
}

/// The session's holder: the scope the launcher starts `claude` in, while it is active and a
/// `claude` runs in it; processes an earlier session left there do not hold it.
pub fn holder_in(units: &dyn runtime::units::Units) -> Option<Holder> {
    let d = units.detail(&UnitHandle::named(SCOPE)).ok()?;
    if d.active_state.as_deref() != Some("active") {
        return None;
    }
    let running = units
        .processes(&UnitHandle::named(SCOPE))
        .ok()?
        .iter()
        .any(|p| p.comm == CLAUDE_COMM);
    running
        .then_some(d.invocation_id)
        .flatten()
        .map(|invocation| Holder { invocation })
}

