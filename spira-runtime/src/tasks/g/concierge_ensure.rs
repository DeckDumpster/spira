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

use crate::tasks::d::pattern;
use crate::tasks::e::alert::Alert;
use crate::tasks::{Reads, Task};
use crate::watchers::{answered_effect, carried};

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

pub const ROW: Task = Task {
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
    effects: EFFECTS,
    runners: &[
        (OBSERVE, |e, _, s| observe(e, &s.input)),
        (ALERT, |e, _, s| crate::tasks::e::alert::send(e, &s.input)),
    ],
    keys: &[KEYS],
    build: |_| ConciergeEnsure::pinned().registration(),
};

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
    let mut out = pattern::commands(STATE, before, after, acts);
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
                    let Some(snap) = pattern::answer::<Snapshot>(view, ev, OBSERVE) else {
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
                Some(START) if !crate::watchers::lost_at_restart(ev) => {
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
pub fn observe(e: &crate::Effects, input: &str) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let unit_result = e
        .units
        .as_deref()
        .and_then(|u| u.detail(&UnitHandle::named(SERVICE)).ok())
        .and_then(|d| d.result);
    let (reading, run_down) = reading_at(&look.sub_socket);
    let holder = e.units.as_deref().and_then(holder_in);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    type Change = fn(&mut Observation);

    fn holder(invocation: &str) -> Holder {
        Holder {
            invocation: invocation.into(),
        }
    }

    fn observed() -> Observation {
        Observation {
            record: Some(Record {
                id: "a".into(),
                cwd: "brain".into(),
            }),
            holder: Some(holder("aaa")),
            settings_mtime_ms: Some(7),
            release_target: Some("r1".into()),
        }
    }

    /// The task as its row runs it: no period, no gap between looks, the engine's sweep on.
    fn rig_of(config: Config) -> runtime::taskrig::TaskRig {
        let wake = runtime::Wake {
            files: watched(&config),
            units: vec![SERVICE.into(), SCOPE.into()],
            min_gap_ms: 0,
            period_ms: None,
            ..Default::default()
        };
        runtime::taskrig::TaskRig::new(
            1,
            ConciergeEnsure::new(config).registration().with_wake(wake),
        )
        .unwrap()
        .with_sweep()
    }

    /// A change to the session record, and the minute the row waits before looking at it.
    fn look_again(rig: &mut runtime::taskrig::TaskRig) {
        rig.deliver_files(&["run/concierge-session"]).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
    }

    fn asked(rig: &runtime::taskrig::TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|r| r.name == name).count()
    }

    fn snap(obs: Observation) -> Snapshot {
        Snapshot {
            obs,
            unit_result: Some("success".into()),
            reading: None,
            run_down: false,
        }
    }

    fn after_a_first_look() -> Carry {
        decide(&Carry::default(), &snap(observed())).0
    }

    #[test_id(tlhjd0y)]
    #[test]
    fn the_same_holder_record_and_settings_start_nothing() {
        let (next, d) = decide(&after_a_first_look(), &snap(observed()));
        assert_eq!(d, Decision::default());
        assert_eq!(next.held, Some(observed()));
    }

    #[test_id(tz00zpm)]
    #[test]
    fn each_change_to_what_was_held_starts_once() {
        let cases: [(&str, Change); 4] = [
            ("scope invocation changed", |o| {
                o.holder = Some(holder("bbb"))
            }),
            ("record id changed", |o| {
                o.record.as_mut().unwrap().id = "b".into()
            }),
            ("settings mtime moved", |o| o.settings_mtime_ms = Some(8)),
            ("release target moved", |o| {
                o.release_target = Some("r2".into())
            }),
        ];
        for (why, change) in cases {
            let mut obs = observed();
            change(&mut obs);
            let (next, d) = decide(&after_a_first_look(), &snap(obs.clone()));
            assert!(d.start, "{why}");
            assert_eq!(
                decide(&next, &snap(obs)).1,
                Decision::default(),
                "{why}: the next tick starts nothing"
            );
        }
    }

    #[test_id(tapwyn3)]
    #[test]
    fn a_holder_that_appears_after_a_start_starts_nothing() {
        let gone = Observation {
            holder: None,
            ..observed()
        };
        let (after_start, d) = decide(&after_a_first_look(), &snap(gone));
        assert!(d.start);
        assert!(!decide(&after_start, &snap(observed())).1.start);
    }

    #[test_id(t1ea80x)]
    #[test]
    fn a_start_the_manager_refuses_alerts_once_through_the_task_and_is_not_asked_again() {
        use std::sync::{Arc, Mutex};
        let seen = Arc::new(Mutex::new(Snapshot {
            obs: Observation {
                holder: None,
                ..observed()
            },
            unit_result: Some("success".into()),
            reading: None,
            run_down: false,
        }));
        let (looked, refusing) = (seen.clone(), true);
        let config = Config {
            run: "run".into(),
            settings: "settings".into(),
            releases: "releases".into(),
            sub_socket: "sub.sock".into(),
        };
        let mut rig = rig_of(config)
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*looked.lock().unwrap()).unwrap())
            })
            .double(START, move |_| {
                if refusing {
                    Err("refused".into())
                } else {
                    Ok(String::new())
                }
            })
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = (ConciergeEnsure::boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
        for _ in 0..3 {
            look_again(&mut rig);
        }
        assert_eq!(
            (asked(&rig, OBSERVE), asked(&rig, START), asked(&rig, ALERT)),
            (4, 1, 1),
            "{:?}",
            rig.requested()
        );
        seen.lock().unwrap().obs.settings_mtime_ms = Some(99);
        look_again(&mut rig);
        assert_eq!(
            asked(&rig, START),
            2,
            "a changed observation is asked again"
        );
    }

    #[test_id(t0tbqia)]
    #[test]
    fn a_restart_runs_the_row_once_and_a_scope_still_active_and_unchanged_runs_nothing_more() {
        use runtime::ports::{Clock, VirtualClock};
        use runtime::units::{ScriptedUnits, UnitFacts, UnitState};
        use std::sync::{Arc, Mutex};
        let clock = Arc::new(VirtualClock::new(0));
        let units = Arc::new(ScriptedUnits::new(clock.clone()));
        let seen = Arc::new(Mutex::new(Snapshot {
            obs: observed(),
            unit_result: Some("success".into()),
            reading: None,
            run_down: false,
        }));
        let looked = seen.clone();
        let config = Config {
            run: "run".into(),
            settings: "settings".into(),
            releases: "releases".into(),
            sub_socket: "sub.sock".into(),
        };
        let mut rig = rig_of(config)
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*looked.lock().unwrap()).unwrap())
            })
            .double(START, |_| Ok(String::new()))
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = (ConciergeEnsure::boot)();
        rig.tick(stream, kind).unwrap();
        let scope = |state| {
            units.install(
                SCOPE,
                UnitFacts {
                    state,
                    main_pid: None,
                    exit: None,
                    since_ms: Some(clock.now_ms()),
                },
            )
        };
        let restart = |rig: &mut runtime::taskrig::TaskRig| {
            units.restart_reader();
            rig.advance(FIRST_TICK_MS).unwrap();
        };
        scope(UnitState::Active);
        restart(&mut rig);
        let looks = asked(&rig, OBSERVE);
        assert_eq!(
            asked(&rig, START),
            1,
            "the first look at a Concierge that is not yet held starts it once"
        );

        restart(&mut rig);
        assert_eq!(
            (asked(&rig, OBSERVE), asked(&rig, START)),
            (looks, 1),
            "a scope still active and unchanged runs nothing"
        );
    }

    #[test_id(t43leeu)]
    #[test]
    fn a_first_tick_starts_once() {
        let (next, d) = decide(&Carry::default(), &snap(observed()));
        assert!(d.start);
        assert!(!decide(&next, &snap(observed())).1.start);
    }

    #[test_id(tou29sc)]
    #[test]
    fn a_holder_that_is_gone_starts() {
        let gone = Observation {
            holder: None,
            ..observed()
        };
        assert!(decide(&after_a_first_look(), &snap(gone)).1.start);
    }

    #[test_id(tj185kk)]
    #[test]
    fn a_red_under_the_same_observation_starts_nothing_and_alerts_once() {
        let gone = Observation {
            holder: None,
            ..observed()
        };
        let (started, d) = decide(&after_a_first_look(), &snap(gone.clone()));
        assert!(d.start);
        let red = Snapshot {
            obs: gone.clone(),
            unit_result: Some("exit-code".into()),
            reading: None,
            run_down: false,
        };
        let (next, d) = decide(&started, &red);
        assert!(!d.start && d.alert.is_some(), "{d:?}");
        let (next, d) = decide(&next, &red);
        assert_eq!(
            d,
            Decision::default(),
            "the second tick under the same observation is silent"
        );
        let moved = Observation {
            settings_mtime_ms: Some(9),
            ..gone
        };
        assert!(
            decide(
                &next,
                &Snapshot {
                    obs: moved,
                    unit_result: Some("exit-code".into()),
                    reading: None,
                    run_down: false
                }
            )
            .1
            .start,
            "a changed observation is a changed input"
        );
    }

    #[test_id(twxnuol)]
    #[test]
    fn a_start_the_manager_refused_is_a_red_too() {
        let gone = Observation {
            holder: None,
            ..observed()
        };
        let (mut carry, _) = decide(&Carry::default(), &snap(gone.clone()));
        carry.started.as_mut().unwrap().start_failed = true;
        let (_, d) = decide(&carry, &snap(gone));
        assert!(!d.start && d.alert.is_some());
    }

    #[test_id(tuii4po)]
    #[test]
    fn the_unit_name_is_the_one_the_manifest_ships() {
        let inputs = install::manifest::Inputs {
            instance: "prod".into(),
            dolt_data_set: false,
            dolt_durable_set: false,
            sccache_dav_addr_set: false,
            repo_is_git_checkout: true,
            lc_system_mode: false,
        };
        let m = install::manifest::build(&inputs);
        assert!(
            m.units
                .iter()
                .any(|u| install::manifest::inst_name(&u.name, "prod") == SERVICE),
            "{SERVICE} is not in the manifest"
        );
    }

    struct Tree {
        _dir: testkit::TempDir,
        look: Look,
        proc: PathBuf,
        brain: PathBuf,
    }

    fn tree() -> Tree {
        let dir = testkit::TempDir::new("concierge-ensure");
        let (run, proc, brain) = (dir.join("run"), dir.join("proc"), dir.join("brain"));
        for d in [&run, &proc, &brain] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            run.join("concierge-session"),
            format!("sess-1\n{}\n", brain.display()),
        )
        .unwrap();
        let look = Look {
            run,
            settings: dir.join("settings.json"),
            releases: dir.join("releases"),
            sub_socket: dir.join("sub.sock"),
        };
        Tree {
            _dir: dir,
            look,
            proc,
            brain,
        }
    }

    fn process(t: &Tree, pid: u32, argv0: &str, start: u64, cwd: &Path) {
        let p = t.proc.join(pid.to_string());
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("cmdline"), format!("{argv0}\0--resume\0")).unwrap();
        std::fs::write(
            p.join("stat"),
            format!("{pid} (a b) S {} {start} 0\n", ["0"; 18].join(" ")),
        )
        .unwrap();
        let _ = std::fs::remove_file(p.join("cwd"));
        symlink(cwd, p.join("cwd")).unwrap();
    }

    fn scope(invocation: &str, active_state: &str) -> runtime::units::ScriptedUnits {
        let units = runtime::units::ScriptedUnits::new(std::sync::Arc::new(
            runtime::ports::VirtualClock::new(1_000),
        ));
        units.hold_processes(
            SCOPE,
            vec![runtime::units::UnitProcess {
                pid: 13,
                comm: CLAUDE_COMM.into(),
            }],
        );
        units.install_detail(runtime::units::UnitDetail {
            name: SCOPE.into(),
            active_state: Some(active_state.into()),
            invocation_id: Some(invocation.into()),
            ..Default::default()
        });
        units
    }

    #[test_id(thfv6uh)]
    #[test]
    fn an_idle_tick_reads_the_holder_from_the_scope_and_not_proc() {
        let t = tree();
        process(&t, 13, "opt/bin/claude", 300, &t.brain);
        let input = serde_json::to_string(&t.look).unwrap();
        let holder_observed = |units: Option<runtime::units::ScriptedUnits>| {
            let e = crate::Effects {
                units: units
                    .map(|u| std::sync::Arc::new(u) as std::sync::Arc<dyn runtime::units::Units>),
                ..Default::default()
            };
            serde_json::from_str::<Snapshot>(&observe(&e, &input).unwrap())
                .unwrap()
                .obs
                .holder
        };
        assert_eq!(
            holder_observed(Some(scope("aaa", "active"))),
            Some(holder("aaa"))
        );
        assert_eq!(
            holder_observed(Some(scope("aaa", "inactive"))),
            None,
            "the fixture proc still holds the claude"
        );
        assert_eq!(holder_observed(None), None, "no unit manager, no holder");
    }

    #[test_id(tp3ke9a)]
    #[test]
    fn an_active_scope_holding_no_claude_has_no_holder_and_asks_for_one_start() {
        use runtime::units::UnitProcess;
        let leftovers = scope("aaa", "active");
        leftovers.hold_processes(
            SCOPE,
            vec![
                UnitProcess {
                    pid: 40,
                    comm: "conmon".into(),
                },
                UnitProcess {
                    pid: 41,
                    comm: "pasta".into(),
                },
            ],
        );
        assert_eq!(holder_in(&leftovers), None);
        let with_claude = scope("aaa", "active");
        assert_eq!(holder_in(&with_claude), Some(holder("aaa")));
        let gone = Snapshot {
            obs: Observation {
                holder: holder_in(&leftovers),
                ..observed()
            },
            unit_result: Some("success".into()),
            reading: None,
            run_down: false,
        };
        assert!(decide(&after_a_first_look(), &gone).1.start);
    }

    #[test_id(tc5n0qx)]
    #[test]
    fn a_claude_exiting_from_a_scope_that_stays_active_runs_the_row_and_asks_for_one_start() {
        use std::sync::{Arc, Mutex};
        let t = tree();
        let l = t.look.clone();
        let exited = l.run.join(CLAUDE_EXITED);
        let seen = Arc::new(Mutex::new(Some(holder("aaa"))));
        let looked = seen.clone();
        let config = Config {
            run: l.run,
            settings: l.settings,
            releases: l.releases,
            sub_socket: l.sub_socket,
        };
        let mut rig = rig_of(config)
            .double(OBSERVE, move |input| {
                Ok(serde_json::to_string(&snap(Observation {
                    holder: looked.lock().unwrap().clone(),
                    ..observe_at(&serde_json::from_str(input).unwrap())
                }))
                .unwrap())
            })
            .double(START, |_| Ok(String::new()));
        let (_, stream, kind) = (ConciergeEnsure::boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
        let first = (asked(&rig, OBSERVE), asked(&rig, START));
        *seen.lock().unwrap() = None;
        rig.deliver_files(&[exited.to_str().unwrap()]).unwrap();
        assert_eq!(
            (asked(&rig, OBSERVE), asked(&rig, START)),
            (first.0 + 1, first.1 + 1),
            "{:?}",
            rig.requested()
        );
    }

    #[test_id(tlhw2t5)]
    #[test]
    fn two_looks_with_the_concierge_running_ask_for_one_start() {
        let t = tree();
        let l = t.look.clone();
        let record = l.run.join("concierge-session");
        let config = Config {
            run: l.run,
            settings: l.settings,
            releases: l.releases,
            sub_socket: l.sub_socket,
        };
        let mut rig = rig_of(config)
            .double(OBSERVE, |input| {
                Ok(serde_json::to_string(&snap(Observation {
                    holder: Some(holder("aaa")),
                    ..observe_at(&serde_json::from_str(input).unwrap())
                }))
                .unwrap())
            })
            .double(START, |_| Ok(String::new()));
        let (_, stream, kind) = (ConciergeEnsure::boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
        rig.deliver_files(&[record.to_str().unwrap()]).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
        assert_eq!(
            (asked(&rig, OBSERVE), asked(&rig, START)),
            (2, 1),
            "{:?}",
            rig.requested()
        );
    }

    #[test_id(tg78z6y)]
    #[test]
    fn the_settings_mtime_and_the_current_link_are_observed() {
        let t = tree();
        assert_eq!(
            (
                observe_at(&t.look).settings_mtime_ms,
                observe_at(&t.look).release_target
            ),
            (None, None)
        );
        std::fs::write(&t.look.settings, "{}").unwrap();
        std::fs::create_dir_all(&t.look.releases).unwrap();
        symlink("spira-releases/abc", t.look.releases.join("current")).unwrap();
        let o = observe_at(&t.look);
        assert!(o.settings_mtime_ms.is_some_and(|m| m > 0));
        assert_eq!(o.release_target.as_deref(), Some("spira-releases/abc"));
    }

    #[test_id(t4aak8k)]
    #[test]
    fn a_start_lost_at_a_restart_is_not_alerted_as_refused() {
        use runtime::taskrig::TaskRig;
        let config = Config {
            run: PathBuf::new(),
            settings: PathBuf::new(),
            releases: PathBuf::new(),
            sub_socket: PathBuf::new(),
        };
        let registration = || ConciergeEnsure::new(config.clone()).registration();
        let down = serde_json::to_string(&snap(Observation {
            holder: None,
            ..observed()
        }))
        .unwrap();
        let mut r = TaskRig::new(1, registration())
            .unwrap()
            .hanging(START)
            .double(OBSERVE, move |_| Ok(down.clone()));
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(
            r.requested().iter().any(|q| q.name == START),
            "{:?}",
            r.requested()
        );
        r.reopen(registration()).unwrap();
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(
            !r.requested().iter().any(|q| q.name == ALERT),
            "{:?}",
            r.requested()
        );
        assert_eq!(
            r.requested().iter().filter(|q| q.name == START).count(),
            2,
            "it is started again"
        );
    }

    fn said(state: ReadingState, last_ack_ms: Option<u64>) -> Reading {
        Reading {
            state,
            since_ms: 5,
            last_ack_ms,
            unacked: 2,
        }
    }

    /// The task over an `OBSERVE` that answers a healthy Concierge whose reading is `now`.
    fn watching(now: std::sync::Arc<std::sync::Mutex<Reading>>) -> runtime::taskrig::TaskRig {
        watching_run(now, Default::default())
    }

    /// [`watching`], where `down` says that `run` does not answer.
    fn watching_run(
        now: std::sync::Arc<std::sync::Mutex<Reading>>,
        down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> runtime::taskrig::TaskRig {
        let config = Config {
            run: "run".into(),
            settings: "settings".into(),
            releases: "releases".into(),
            sub_socket: "sub.sock".into(),
        };
        let mut rig = rig_of(config)
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&Snapshot {
                    reading: Some(now.lock().unwrap().clone()),
                    run_down: down.load(std::sync::atomic::Ordering::SeqCst),
                    ..snap(observed())
                })
                .unwrap())
            })
            .double(START, |_| Ok(String::new()))
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = (ConciergeEnsure::boot)();
        rig.tick(stream, kind).unwrap();
        rig.advance(FIRST_TICK_MS).unwrap();
        rig
    }

    fn mailed(rig: &runtime::taskrig::TaskRig) -> Vec<Alert> {
        rig.requested()
            .iter()
            .filter(|r| r.name == ALERT)
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    }

    #[test_id(tqwiz3x)]
    #[test]
    fn a_session_unconfirmed_across_three_cadences_is_mailed_once() {
        let now = std::sync::Arc::new(std::sync::Mutex::new(said(ReadingState::Unconfirmed, None)));
        let mut rig = watching(now);
        rig.advance(3 * CADENCE_MS).unwrap();
        let sent = mailed(&rig);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(
            (
                sent[0].mailbox.as_str(),
                sent[0].from.as_str(),
                sent[0].kind.as_str()
            ),
            (MAILBOX, FROM, "alert")
        );
        for want in [
            "unconfirmed",
            "unacked 2",
            "last_ack_ms none",
            "subscriber/concierge/reading",
        ] {
            assert!(sent[0].body.contains(want), "{want}: {}", sent[0].body);
        }
    }

    #[test_id(toly10i)]
    #[test]
    fn a_new_episode_after_reading_and_a_new_state_are_each_mailed() {
        let now = std::sync::Arc::new(std::sync::Mutex::new(said(
            ReadingState::Unconfirmed,
            Some(77),
        )));
        let mut rig = watching(now.clone());
        // The return to unconfirmed with no `reading` between is the same episode.
        for state in [
            ReadingState::Gone,
            ReadingState::Unconfirmed,
            ReadingState::Reading,
            ReadingState::Gone,
        ] {
            now.lock().unwrap().state = state;
            look_again(&mut rig);
        }
        let sent = mailed(&rig);
        assert_eq!(sent.len(), 3, "{sent:?}");
        for (mail, state) in sent.iter().zip(["unconfirmed", "gone", "gone"]) {
            assert!(
                mail.body.contains(&format!(": {state}, ")) && mail.body.contains("last_ack_ms 77"),
                "{}",
                mail.body
            );
        }
    }

    #[test_id(ty2cyfn)]
    #[test]
    fn an_ack_time_that_only_moves_commits_nothing() {
        let now = std::sync::Arc::new(std::sync::Mutex::new(said(ReadingState::Reading, Some(77))));
        let mut rig = watching(now.clone());
        look_again(&mut rig);
        let warm = rig.journal.commits().len();
        for ack in 78..82 {
            now.lock().unwrap().last_ack_ms = Some(ack);
            look_again(&mut rig);
        }
        assert!(
            rig.requested().iter().filter(|r| r.name == OBSERVE).count() >= 5,
            "positive control: it did look"
        );
        assert_eq!(rig.journal.commits().split_off(warm), vec![]);
    }

    #[test_id(tq2t3q1)]
    #[test]
    fn a_session_reading_throughout_is_never_mailed_nor_is_one_that_never_acked_and_is_gone() {
        for quiet in [
            said(ReadingState::Reading, Some(77)),
            said(ReadingState::Gone, None),
        ] {
            let now = std::sync::Arc::new(std::sync::Mutex::new(quiet));
            let mut rig = watching(now.clone());
            for _ in 0..3 {
                look_again(&mut rig);
            }
            assert!(asked(&rig, OBSERVE) >= 3, "positive control: it did look");
            assert_eq!(mailed(&rig), vec![], "{:?}", now.lock().unwrap());
        }
    }

    #[test_id(t31n1j0)]
    #[test]
    fn a_run_whose_socket_is_absent_reads_gone() {
        let dir = testkit::TempDir::new("concierge-reading");
        assert_eq!(
            reading_at(&dir.join("concierge.sock")),
            (
                Reading {
                    state: ReadingState::Gone,
                    since_ms: 0,
                    last_ack_ms: None,
                    unacked: 0
                },
                true
            )
        );
    }

    #[test_id(t8nfs00)]
    #[test]
    fn the_verdict_run_answers_on_its_socket_is_the_one_observed() {
        use std::io::{BufRead, Write};
        let dir = testkit::TempDir::new("concierge-answer");
        let socket = dir.join("concierge.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let verdict = said(ReadingState::Unconfirmed, Some(77));
        let answer = Reply::Done {
            out: serde_json::to_string(&verdict).unwrap(),
            warning: None,
        };
        let serving = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut asked = String::new();
            std::io::BufReader::new(&stream)
                .read_line(&mut asked)
                .unwrap();
            writeln!(stream, "{}", serde_json::to_string(&answer).unwrap()).unwrap();
            asked
        });

        assert_eq!(reading_at(&socket), (verdict, false));
        assert_eq!(
            serde_json::from_str::<Request>(&serving.join().unwrap()).unwrap(),
            Request::Reading
        );
    }

    #[test_id(tmfbzfk)]
    #[test]
    fn a_run_that_stops_answering_after_a_reader_acked_is_mailed_and_one_never_acked_is_not() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        for (acked, mails) in [(Some(77), 1), (None, 0)] {
            let now = Arc::new(Mutex::new(said(ReadingState::Reading, acked)));
            let down = Arc::new(AtomicBool::new(false));
            let mut rig = watching_run(now.clone(), down.clone());
            *now.lock().unwrap() = Reading {
                state: ReadingState::Gone,
                since_ms: 0,
                last_ack_ms: None,
                unacked: 0,
            };
            down.store(true, Ordering::SeqCst);
            look_again(&mut rig);
            rig.advance(3 * CADENCE_MS).unwrap();
            let sent = mailed(&rig);
            assert_eq!(sent.len(), mails, "{acked:?}: {sent:?}");
            assert!(
                sent.iter().all(|m| m.body.contains("last_ack_ms 77")),
                "{sent:?}"
            );
        }
    }
}
