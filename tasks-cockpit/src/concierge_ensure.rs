//! `concierge.ensure`'s row: its decision is the `concierge-ensure` decider's, called on the
//! decider contract; here is the observe that reads the session record, the unit manager's answer
//! for the service and the session scope, the client settings, the release `current` link and
//! the session's reading from `spira-sub run`'s socket, with no program started and nothing read
//! under `/proc`.
//!
//! The row runs when the session record, the launcher's [`CLAUDE_EXITED`] marker, the client
//! settings, the release directory or either unit changes, never because time passed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use decider::Decider;
pub use deciders::concierge_ensure::*;
use runtime::event::{
    Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration, RowCodec,
};
use runtime::units::UnitHandle;
use spira_config::process::cfg;
use spira_sub::protocol::{Reply, Request as SubRequest};
use spira_sub::transcript::read_record;
use task_kernel::decide::{Decides, Wiring};

pub const EFFECTS: &[&str] = &[OBSERVE, START, ALERT];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_CLIENT_SETTINGS",
    "SPIRA_RELEASES",
    spira_config::sub::CONTROL_DIR_KEY,
];
/// The `comm` of the process the launcher starts in [`SCOPE`].
pub const CLAUDE_COMM: &str = "claude";

/// Where the observe looks, from the pinned config.
pub fn pinned() -> Result<Look, String> {
    let path = |k: &str| cfg(k);
    let control = spira_config::sub::control_dir(&cfg("SPIRA_RUN")?, &cfg)?;
    let sub_socket = spira_sub::run::socket_path(Path::new(&control), spira_sub::cli::DEFAULT_NAME);
    Ok(Look {
        run: path("SPIRA_RUN")?,
        settings: path("SPIRA_CLIENT_SETTINGS")?,
        releases: path("SPIRA_RELEASES")?,
        sub_socket: sub_socket.display().to_string(),
    })
}

/// What [`observe_at`] reads: the session record, the settings file and the release directory `current` is renamed over in.
pub fn watched(look: &Look) -> Vec<PathBuf> {
    let run = Path::new(&look.run);
    vec![
        run.join(spira_sub::transcript::RECORD),
        run.join(CLAUDE_EXITED),
        PathBuf::from(&look.settings),
        PathBuf::from(&look.releases),
    ]
}

/// What stands in for the decider when the paths it looks at do not resolve: it hears its wake
/// and does nothing, and the registration shows why.
struct Refused(String);

impl Handler for Refused {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK]
    }

    fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM {
            ctx.event().set("config.refused", self.0.as_str());
        }
        vec![]
    }
}

/// The decider on its own stream, refused when the paths it looks at do not resolve.
pub fn registration(look: Result<Look, String>) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    let rows = RowCodec {
        stream: STREAM,
        also: &[],
        tag: STATE,
        split: runtime::rows::split_whole,
        join: runtime::rows::join_whole,
    };
    match look {
        Ok(look) => Registration::new(NAME, Decides::new(Decide, Config { look }, wiring)),
        Err(why) => Registration::new(NAME, Refused(why.clone())).with_refused(Some(why)),
    }
    .with_rows(rows)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("concierge.ensure/boot", STREAM, EventKind::new(TICK, ""))
}

/// What `spira-sub run` on `socket` says of the session reading, and whether `run` is down: a
/// socket that is absent or does not answer is, so nothing is reading.
pub fn reading_at(socket: &Path) -> (Reading, bool) {
    // Half the probe's deadline, so a hung `run` reads gone instead of losing the observation.
    let answered = match spira_sub::client::call_within(
        socket,
        &SubRequest::Reading,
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
pub fn observe(units: Option<&dyn runtime::units::Units>, input: &str) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let unit_result = units
        .and_then(|u| u.detail(&UnitHandle::named(SERVICE)).ok())
        .and_then(|d| d.result);
    let (reading, run_down) = reading_at(Path::new(&look.sub_socket));
    let holder = units.and_then(holder_in);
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
    let record = read_record(Path::new(&look.run)).map(|r| Record {
        id: r.id,
        cwd: r.cwd,
    });
    let settings_mtime_ms = std::fs::metadata(&look.settings)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let release_target = std::fs::read_link(Path::new(&look.releases).join(release::activate::CURRENT))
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

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[ALERT],
        boot,
        cadence_ms: |_| Decide::min_gap_ms(&Config::default()),
        files: |_| pinned().map(|l| watched(&l)).unwrap_or_default(),
        units: |_| vec![SERVICE.to_string(), SCOPE.to_string()],
        forge: &[],
        topics: &[],
        period: None,
        wake: task_kernel::wake::keep,
        effects: EFFECTS,
        runners: &[],
        keys: &[KEYS],
        build: |_| registration(pinned()),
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

    fn look() -> Look {
        Look {
            run: "r/run".into(),
            settings: "r/settings".into(),
            releases: "r/releases".into(),
            sub_socket: "r/sock".into(),
        }
    }

    fn snap(holder: Option<&str>) -> Snapshot {
        Snapshot {
            obs: Observation {
                holder: holder.map(|i| Holder {
                    invocation: i.into(),
                }),
                ..Observation::default()
            },
            ..Snapshot::default()
        }
    }

    fn rig(answer: Snapshot, start: Result<String, String>) -> TaskRig {
        let body = serde_json::to_string(&answer).expect("json");
        let mut r = TaskRig::new(1, registration(Ok(look())))
            .expect("rig")
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(START, move |_| start.clone())
            .double(ALERT, |_| Ok(String::new()));
        let (_, stream, kind) = boot();
        r.tick(stream, kind).expect("boot");
        r
    }

    fn named<'a>(r: &'a TaskRig, name: &str) -> Vec<&'a Requested> {
        r.requested().iter().filter(|q| q.name == name).collect()
    }

    #[test_id(thglw44)]
    #[test]
    fn the_decider_names_the_runtimes_unit_start_and_the_reading_wire_matches_spira_subs() {
        assert_eq!(START, runtime::units::UNIT_START_INSTALLED);
        let theirs = spira_sub::protocol::Reading {
            state: spira_sub::protocol::ReadingState::Unconfirmed,
            since_ms: 3,
            last_ack_ms: Some(4),
            unacked: 5,
        };
        let mine: Reading = serde_json::from_str(&serde_json::to_string(&theirs).unwrap()).unwrap();
        assert_eq!(mine.state.name(), theirs.state.name());
        assert_eq!((mine.since_ms, mine.last_ack_ms, mine.unacked), (3, Some(4), 5));
        let record = spira_sub::transcript::Record {
            id: "i".into(),
            cwd: "c".into(),
        };
        let mine: Record = serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!((mine.id.as_str(), mine.cwd.as_str()), ("i", "c"));
        assert!(
            judge(&Carry::default(), &Snapshot {
                reading: Some(mine_reading()),
                ..snap(Some("a"))
            })
            .1
            .reading_alert
            .expect("mailed")
            .contains(&format!("subscriber/{}/reading", spira_sub::cli::DEFAULT_NAME))
        );
    }

    fn mine_reading() -> Reading {
        Reading {
            state: ReadingState::Unconfirmed,
            since_ms: 0,
            last_ack_ms: Some(1),
            unacked: 1,
        }
    }

    #[test_id(to5rjna)]
    #[test]
    fn the_first_look_comes_a_minute_after_boot_names_the_configured_paths_and_starts_the_service() {
        let mut r = rig(snap(None), Ok(String::new()));
        r.advance(FIRST_LOOK_MS - 1).expect("advance");
        assert!(r.requested().is_empty());
        r.advance(1).expect("advance");
        let asked: Look = serde_json::from_str(&named(&r, OBSERVE)[0].input).expect("look");
        assert_eq!(asked, look());
        let start = named(&r, START);
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].key, format!("{NAME}:{FIRST_LOOK_MS}"));
        assert!(start[0].input.contains(SERVICE));
    }

    #[test_id(tq7nilg)]
    #[test]
    fn a_holder_seen_twice_unchanged_is_started_for_only_the_first_look() {
        let mut r = rig(snap(Some("a")), Ok(String::new()));
        r.advance(FIRST_LOOK_MS).expect("advance");
        assert_eq!(named(&r, START).len(), 1, "nothing is held yet at the first look");
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(named(&r, START).len(), 1);
    }

    #[test_id(tttvoij)]
    #[test]
    fn a_start_that_failed_is_mailed_at_the_next_look_with_the_log_path_and_not_started_again() {
        let mut r = rig(snap(None), Err("refused".into()));
        r.advance(FIRST_LOOK_MS).expect("advance");
        assert!(named(&r, ALERT).is_empty(), "the alert waits for the next look");
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(named(&r, START).len(), 1, "no second start against a refused one");
        let alert = named(&r, ALERT);
        assert_eq!(alert.len(), 1);
        assert!(alert[0].input.contains("the start was refused"), "{}", alert[0].input);
        assert!(alert[0].input.contains("r/run/concierge.log"), "{}", alert[0].input);
    }

    #[test_id(tb4pkpu)]
    #[test]
    fn a_service_whose_paths_did_not_resolve_asks_nothing_and_the_service_is_watched_through_its_four_inputs() {
        let mut r = TaskRig::new(1, registration(Err("SPIRA_RUN is unset".into()))).expect("rig");
        let (_, stream, kind) = boot();
        r.tick(stream, kind).expect("boot");
        r.advance(FIRST_LOOK_MS).expect("advance");
        assert!(r.requested().is_empty());
        let w = watched(&look());
        assert_eq!(w.len(), 4);
        assert!(w.contains(&Path::new("r/run").join(CLAUDE_EXITED)));
        assert!(w.contains(&PathBuf::from("r/settings")));
        assert!(w.contains(&PathBuf::from("r/releases")));
    }
}
