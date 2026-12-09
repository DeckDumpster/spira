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

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// Sends the mail an [`task_kernel::alert::Alert`] describes.
    fn send_alert(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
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
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("concierge.ensure.alert", runtime::pools::EffectClass::Host),
    ("concierge.ensure.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::{Requested, TaskRig};

    fn held(id: &str) -> Observation {
        Observation {
            holder: Some(Holder {
                invocation: id.into(),
            }),
            ..Observation::default()
        }
    }

    fn snap(obs: Observation) -> Snapshot {
        Snapshot {
            obs,
            ..Snapshot::default()
        }
    }

    fn reading(state: ReadingState, last_ack_ms: Option<u64>) -> Reading {
        Reading {
            state,
            since_ms: 0,
            last_ack_ms,
            unacked: 3,
        }
    }

    fn with_reading(r: Reading, run_down: bool) -> Snapshot {
        Snapshot {
            obs: held("a"),
            reading: Some(r),
            run_down,
            ..Snapshot::default()
        }
    }

    fn after_first(s: &Snapshot) -> Carry {
        decide(&Carry::default(), s).0
    }

    #[test_id(tv63uqo)]
    #[test]
    fn a_session_with_no_holder_is_started_and_remembered_as_started() {
        let (next, d) = decide(&Carry::default(), &snap(Observation::default()));
        assert!(d.start);
        assert_eq!(d.alert, None);
        let started = next.started.expect("started");
        assert!(!started.start_failed && !started.alerted);
        assert_eq!(next.held, Some(Observation::default()));
    }

    #[test_id(tlwygp5)]
    #[test]
    fn a_session_held_the_same_way_as_last_time_is_left_alone() {
        let carry = after_first(&snap(held("a")));
        let (_, d) = decide(&carry, &snap(held("a")));
        assert!(!d.start);
    }

    #[test_id(tu9xzmi)]
    #[test]
    fn a_moved_record_settings_or_release_restarts_the_session() {
        let carry = after_first(&snap(held("a")));
        for moved in [
            Observation {
                record: Some(Record {
                    id: "x".into(),
                    cwd: String::new(),
                }),
                ..held("a")
            },
            Observation {
                settings_mtime_ms: Some(5),
                ..held("a")
            },
            Observation {
                release_target: Some("r2".into()),
                ..held("a")
            },
        ] {
            assert!(decide(&carry, &snap(moved)).1.start);
        }
    }

    #[test_id(thnpvn2)]
    #[test]
    fn a_new_holder_restarts_only_when_a_holder_was_held_before() {
        let carry = after_first(&snap(held("a")));
        assert!(decide(&carry, &snap(held("b"))).1.start);
        let was_empty = Carry {
            held: Some(Observation::default()),
            ..Carry::default()
        };
        assert!(!decide(&was_empty, &snap(held("b"))).1.start);
    }

    #[test_id(tj2rux9)]
    #[test]
    fn a_refused_start_is_mailed_once_and_not_retried_against_the_same_observation() {
        let obs = Observation::default();
        let (mut carry, _) = decide(&Carry::default(), &snap(obs.clone()));
        carry.started.as_mut().expect("started").start_failed = true;
        let (carry, d) = decide(&carry, &snap(obs.clone()));
        assert!(!d.start);
        assert_eq!(d.alert.as_deref(), Some("the start was refused"));
        let (_, again) = decide(&carry, &snap(obs));
        assert!(!again.start);
        assert_eq!(again.alert, None);
    }

    #[test_id(t85230t)]
    #[test]
    fn a_unit_whose_result_is_not_success_is_mailed_with_that_result_and_not_restarted() {
        let obs = Observation::default();
        let (carry, _) = decide(&Carry::default(), &snap(obs.clone()));
        let red = Snapshot {
            obs,
            unit_result: Some("exit-code".into()),
            ..Snapshot::default()
        };
        let (_, d) = decide(&carry, &red);
        assert!(!d.start);
        assert_eq!(d.alert.as_deref(), Some("the unit's Result is exit-code"));
    }

    #[test_id(tprjnqr)]
    #[test]
    fn a_session_reading_is_never_mailed_and_clears_the_states_already_mailed() {
        let s = with_reading(reading(ReadingState::Unconfirmed, Some(1)), false);
        let (carry, d) = decide(&Carry::default(), &s);
        assert!(d.reading_alert.is_some());
        let ok = with_reading(reading(ReadingState::Reading, Some(2)), false);
        let (carry, d) = decide(&carry, &ok);
        assert_eq!(d.reading_alert, None);
        assert!(carry.reading_alerted.is_empty());
        assert!(decide(&carry, &s).1.reading_alert.is_some(), "a new episode is mailed again");
    }

    #[test_id(t59deac)]
    #[test]
    fn a_state_not_reading_is_mailed_once_per_episode_with_its_unacked_count_and_last_ack() {
        let s = with_reading(reading(ReadingState::Unconfirmed, Some(40)), false);
        let (carry, d) = decide(&Carry::default(), &s);
        let line = d.reading_alert.expect("mailed");
        assert!(line.contains("unconfirmed, unacked 3, last_ack_ms 40"), "{line}");
        assert_eq!(decide(&carry, &s).1.reading_alert, None);
        let gone = with_reading(reading(ReadingState::Gone, Some(40)), false);
        assert!(decide(&carry, &gone).1.reading_alert.is_some(), "another state is its own mail");
    }

    #[test_id(tgxzxzq)]
    #[test]
    fn a_reader_that_never_acked_is_gone_by_design_and_not_mailed() {
        let s = with_reading(reading(ReadingState::Gone, None), false);
        assert_eq!(decide(&Carry::default(), &s).1.reading_alert, None);
    }

    #[test_id(tow1cqb)]
    #[test]
    fn a_run_that_is_down_is_mailed_with_unknown_unacked_and_keeps_the_last_ack_it_knew() {
        let up = with_reading(reading(ReadingState::Reading, Some(90)), false);
        let (carry, _) = decide(&Carry::default(), &up);
        assert_eq!(carry.reading_acked_ms, Some(90));
        let down = with_reading(reading(ReadingState::Gone, None), true);
        let (carry, d) = decide(&carry, &down);
        let line = d.reading_alert.expect("mailed");
        assert!(line.contains("unknown (run does not answer)"), "{line}");
        assert!(line.contains("last_ack_ms 90"), "{line}");
        assert_eq!(carry.reading_acked_ms, Some(90));
    }

    #[test_id(txew45j)]
    #[test]
    fn only_a_reading_that_is_unconfirmed_or_gone_after_an_ack_is_looked_at_again() {
        let carry = Carry::default();
        let unconfirmed = with_reading(reading(ReadingState::Unconfirmed, None), false);
        assert!(unconfirmed_of(&carry, &unconfirmed));
        let reading_ok = with_reading(reading(ReadingState::Reading, None), false);
        assert!(!unconfirmed_of(&carry, &reading_ok));
        let gone = with_reading(reading(ReadingState::Gone, None), false);
        assert!(!unconfirmed_of(&carry, &gone));
        let acked = Carry {
            reading_acked_ms: Some(1),
            ..Carry::default()
        };
        assert!(unconfirmed_of(&acked, &gone));
        assert!(!unconfirmed_of(&carry, &snap(held("a"))));
    }

    fn unconfirmed_of(next: &Carry, s: &Snapshot) -> bool {
        unconfirmed(next, s)
    }

    fn config() -> Config {
        Config {
            run: PathBuf::from("r/run"),
            settings: PathBuf::from("r/settings"),
            releases: PathBuf::from("r/releases"),
            sub_socket: PathBuf::from("r/sock"),
        }
    }

    fn rig(answer: Snapshot) -> TaskRig {
        let body = serde_json::to_string(&answer).expect("json");
        let mut r = TaskRig::new(1, ConciergeEnsure::new(config()).registration())
            .expect("rig")
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(START, |_| Ok(String::new()))
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = ConciergeEnsure::boot();
        r.tick(stream, kind).expect("boot");
        r
    }

    fn named<'a>(r: &'a TaskRig, name: &str) -> Vec<&'a Requested> {
        r.requested().iter().filter(|q| q.name == name).collect()
    }

    #[test_id(tjwcal5)]
    #[test]
    fn the_first_look_comes_a_minute_after_boot_and_names_the_configured_paths() {
        let mut r = rig(snap(held("a")));
        r.advance(FIRST_TICK_MS - 1).expect("advance");
        assert!(r.requested().is_empty());
        r.advance(1).expect("advance");
        let look: Look = serde_json::from_str(&named(&r, OBSERVE)[0].input).expect("look");
        assert_eq!(look.run, config().run);
        assert_eq!(look.settings, config().settings);
        assert_eq!(look.releases, config().releases);
        assert_eq!(look.sub_socket, config().sub_socket);
    }

    #[test_id(tax4ws8)]
    #[test]
    fn a_look_that_finds_no_holder_starts_the_service_under_a_key_naming_the_time() {
        let mut r = rig(snap(Observation::default()));
        r.advance(FIRST_TICK_MS).expect("advance");
        let start = named(&r, START);
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].key, format!("{NAME}:{FIRST_TICK_MS}"));
        assert!(start[0].input.contains(SERVICE));
        assert!(named(&r, ALERT).is_empty());
    }

    #[test_id(t9grh2b)]
    #[test]
    fn a_holder_seen_twice_unchanged_is_started_for_only_the_first_look() {
        let mut r = rig(snap(held("a")));
        r.advance(FIRST_TICK_MS).expect("advance");
        assert_eq!(named(&r, START).len(), 1, "nothing is held yet at the first look");
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(named(&r, START).len(), 1);
    }

    #[test_id(txwklj2)]
    #[test]
    fn a_start_that_failed_is_mailed_at_the_next_look_with_the_log_path() {
        let body = serde_json::to_string(&snap(Observation::default())).expect("json");
        let mut r = TaskRig::new(1, ConciergeEnsure::new(config()).registration())
            .expect("rig")
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(START, |_| Err("refused".into()))
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = ConciergeEnsure::boot();
        r.tick(stream, kind).expect("boot");
        r.advance(FIRST_TICK_MS).expect("advance");
        assert!(named(&r, ALERT).is_empty(), "the alert waits for the next look");
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(named(&r, START).len(), 1, "no second start against a refused one");
        let alert = named(&r, ALERT);
        assert_eq!(alert.len(), 1);
        assert!(alert[0].input.contains("the start was refused"), "{}", alert[0].input);
        assert!(alert[0].input.contains("r/run/concierge.log"), "{}", alert[0].input);
    }

    #[test_id(tx0eoga)]
    #[test]
    fn a_session_not_reading_is_mailed_through_the_alert_effect() {
        let mut s = snap(held("a"));
        s.reading = Some(reading(ReadingState::Unconfirmed, Some(5)));
        let mut r = rig(s);
        r.advance(FIRST_TICK_MS).expect("advance");
        let alert = named(&r, ALERT);
        assert_eq!(alert.len(), 1);
        assert!(alert[0].key.starts_with(&format!("{NAME}:reading:")));
        assert!(alert[0].input.contains("not reading its deliveries"));
    }

    #[test_id(txxmi0k)]
    #[test]
    fn a_service_whose_config_was_refused_asks_nothing() {
        let reg = ConciergeEnsure {
            config: Err("SPIRA_RUN is unset".into()),
        }
        .registration();
        let mut r = TaskRig::new(1, reg).expect("rig");
        let (_, stream, kind) = ConciergeEnsure::boot();
        r.tick(stream, kind).expect("boot");
        r.advance(FIRST_TICK_MS).expect("advance");
        assert!(r.requested().is_empty());
    }

    #[test_id(tsyy1qf)]
    #[test]
    fn the_service_is_watched_through_its_record_exit_marker_settings_and_releases() {
        let w = watched(&config());
        assert_eq!(w.len(), 4);
        assert!(w.contains(&config().run.join(CLAUDE_EXITED)));
        assert!(w.contains(&config().settings));
        assert!(w.contains(&config().releases));
    }
}
