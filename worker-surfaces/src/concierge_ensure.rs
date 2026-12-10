//! `concierge.ensure`'s observe: the session record, the unit manager's answer for the service and
//! the session scope, the client settings, the release `current` link and the session's reading
//! from `spira-sub run`'s socket. No program is started and nothing is read under `/proc`.

use std::path::Path;
use std::time::Duration;

use deciders::concierge_ensure::{
    Holder, Look, Observation, Reading, ReadingState, Record, Snapshot, OBSERVE,
    OBSERVE_DEADLINE_MS, SCOPE, SERVICE,
};
use runtime::units::{UnitHandle, Units};
use spira_sub::protocol::{Reply, Request as SubRequest};
use spira_sub::transcript::read_record;

/// The `comm` of the process the launcher starts in [`SCOPE`].
pub const CLAUDE_COMM: &str = "claude";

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
pub fn observe(units: Option<&dyn Units>, input: &str) -> Result<String, String> {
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
    let release_target =
        std::fs::read_link(Path::new(&look.releases).join(release::activate::CURRENT))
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
pub fn holder_in(units: &dyn Units) -> Option<Holder> {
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

    fn look(root: &Path) -> Look {
        Look {
            run: root.join("run").display().to_string(),
            settings: root.join("settings.json").display().to_string(),
            releases: root.join("releases").display().to_string(),
            sub_socket: root.join("none.sock").display().to_string(),
        }
    }

    #[test_id(tu2k7ps)]
    #[test]
    fn the_session_record_the_settings_mtime_and_the_release_target_are_read_and_absent_ones_are_none(
    ) {
        let root = testkit::TempDir::new("surfaces-concierge");
        let look = look(root.path());
        assert_eq!(observe_at(&look), Observation::default());
        std::fs::create_dir_all(root.path().join("run")).unwrap();
        std::fs::create_dir_all(root.path().join("releases")).unwrap();
        std::fs::write(
            root.path().join("run").join(spira_sub::transcript::RECORD),
            "sess-1\n/work\n",
        )
        .unwrap();
        std::fs::write(&look.settings, "{}").unwrap();
        std::os::unix::fs::symlink(
            "r-7",
            root.path()
                .join("releases")
                .join(release::activate::CURRENT),
        )
        .unwrap();
        let seen = observe_at(&look);
        assert!(seen.settings_mtime_ms.is_some());
        assert_eq!(seen.release_target.as_deref(), Some("r-7"));
        assert_eq!(seen.record.map(|r| r.id), Some("sess-1".to_string()));
    }

    #[test_id(tb8x4ln)]
    #[test]
    fn a_control_socket_that_does_not_answer_reads_the_session_gone_and_the_run_down() {
        let root = testkit::TempDir::new("surfaces-concierge-reading");
        let (reading, down) = reading_at(&root.path().join("none.sock"));
        assert!(down);
        assert_eq!(
            (reading.state, reading.last_ack_ms, reading.unacked),
            (ReadingState::Gone, None, 0)
        );
    }

    #[test_id(tr5e2vq)]
    #[test]
    fn the_names_the_decider_carries_are_the_ones_the_programs_it_asks_use() {
        assert_eq!(
            deciders::concierge_ensure::START,
            runtime::units::UNIT_START_INSTALLED
        );
        assert_eq!(
            deciders::cockpit_ensure::UNIT_START_INSTALLED,
            runtime::units::UNIT_START_INSTALLED
        );
        assert_eq!(
            deciders::concierge_ensure::RECORD_FILE,
            spira_sub::transcript::RECORD
        );
        assert_eq!(
            deciders::concierge_ensure::SUB_SOCKET,
            spira_sub::run::socket_path(Path::new(""), spira_sub::cli::DEFAULT_NAME)
                .to_str()
                .unwrap()
        );
        assert_eq!(
            deciders::concierge_ensure::CONTROL_DIR_KEY,
            spira_config::sub::CONTROL_DIR_KEY
        );
        assert_eq!(
            Path::new(deciders::cockpit_ensure::MOVED_STAMP),
            spira_config::cockpit_hooks::stamp(Path::new("")).as_path()
        );
        let theirs = spira_sub::protocol::Reading {
            state: spira_sub::protocol::ReadingState::Unconfirmed,
            since_ms: 3,
            last_ack_ms: Some(4),
            unacked: 5,
        };
        let mine: Reading = serde_json::from_str(&serde_json::to_string(&theirs).unwrap()).unwrap();
        assert_eq!(mine.state.name(), theirs.state.name());
        assert_eq!(
            (mine.since_ms, mine.last_ack_ms, mine.unacked),
            (3, Some(4), 5)
        );
    }
}
