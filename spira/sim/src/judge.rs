//! A simulated session under the live session's own judges: the dwarf's heartbeat, outcome,
//! disposition and capacity reading, on the world's clock, saga and command.

use dwarf::decide::{self, Disposition, DispositionIn};
use dwarf::session::{Beat, Heartbeat, Proc, Stop, Watch};
use saga::{Body, Declares, Entry, Told};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How often the world beats a session's watch, in virtual milliseconds.
pub const BEAT_MS: u64 = 30_000;
/// The lease a simulated builder holds.
pub const LEASE_S: i64 = 600;

static DIRS: AtomicU64 = AtomicU64::new(0);

/// What the judges said of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    /// The silence watch ended it.
    pub lapsed: bool,
    /// The account refused it, until this epoch second (0: untold).
    pub refused_until: Option<i64>,
    pub outcome: &'static str,
    pub disposition: Disposition,
}

#[derive(Default)]
struct State {
    now_ms: u64,
    written_ms: u64,
    /// The command running, and when it started.
    command: Option<(String, u64)>,
    disposition: Option<String>,
}

/// What the heartbeat reads of the simulated session.
struct Activity {
    saga: PathBuf,
    state: Mutex<State>,
}

impl Activity {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn secs(ms: u64) -> i64 {
    (ms / 1000) as i64
}

impl Beat for Activity {
    fn now(&self) -> i64 {
        secs(self.state().now_ms)
    }
    fn trace_mtime(&self) -> i64 {
        secs(self.state().written_ms)
    }
    fn trace_progress(&self) -> u64 {
        dwarf::checkpoint::trace_progress(&self.saga)
    }
    fn trace_last(&self, n: usize) -> String {
        dwarf::trace::trace_last(&self.saga, dwarf::conf::DEFAULT_TRACE_MARK)
            .chars()
            .take(n)
            .collect()
    }
    fn fuse(&self) -> String {
        "?".into()
    }
    fn agent(&self, _: &Stop) -> i32 {
        i32::from(self.state().command.is_some())
    }
    fn descendants(&self, _: i32) -> Vec<Proc> {
        let command = self.state().command.clone();
        command
            .map(|(argv, since)| Proc {
                pid: 1,
                start: since / 1000,
                wchar: None,
                argv,
            })
            .into_iter()
            .collect()
    }
    fn age_secs(&self, p: &Proc, now: i64) -> Option<i64> {
        Some(now - p.start as i64)
    }
    fn renew(&self, _: i64) -> bool {
        true
    }
    fn sent_back(&self) -> Option<String> {
        None
    }
    fn disposition(&self, status: &str, _: &str) {
        self.state().disposition = Some(status.to_string());
    }
    fn log(&self, _: &str) {}
}

pub struct Session {
    pub bead: String,
    pub submitted: bool,
    /// The session asked the operator and waits on the answer.
    pub asked: bool,
    /// The saga and the heartbeat's own files; removed with the session.
    dir: PathBuf,
    heartbeat: Heartbeat,
    stop: Stop,
    watch: Watch,
    ended: bool,
    activity: Activity,
}

impl Session {
    pub fn open(bead: &str, now_ms: u64, lease_s: i64) -> Result<Session, String> {
        let dir = std::env::temp_dir().join(format!(
            "sim-session-{}-{}",
            std::process::id(),
            DIRS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let activity = Activity {
            saga: dir.join("session.saga"),
            state: Mutex::new(State {
                now_ms,
                ..State::default()
            }),
        };
        append(
            &activity,
            now_ms,
            Body::SessionOpened {
                version: saga::VERSION,
                tool: "sim".into(),
                model: Told::Not,
                session: Told::Not,
                declares: Declares::default(),
            },
        )?;
        let heartbeat = Heartbeat {
            bead: bead.to_string(),
            rune: crate::loopworld::RUNE.into(),
            run: dir.clone(),
            lease_s,
            every: Duration::from_millis(BEAT_MS),
            wall_min: i64::MAX,
        };
        let watch = heartbeat.watch(&activity);
        Ok(Session {
            bead: bead.to_string(),
            submitted: false,
            asked: false,
            dir,
            heartbeat,
            stop: Stop::default(),
            watch,
            ended: false,
            activity,
        })
    }

    /// The agent's next saga entry.
    pub fn write(&self, now_ms: u64, body: Body) -> Result<(), String> {
        append(&self.activity, now_ms, body)
    }

    /// A line that is not an entry, as a broken agent would write it.
    pub fn write_raw(&self, now_ms: u64, line: &str) -> Result<(), String> {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&self.activity.saga)
            .and_then(|mut f| writeln!(f, "{line}"))
            .map_err(|e| format!("{}: {e}", self.activity.saga.display()))?;
        self.activity.state().written_ms = now_ms;
        Ok(())
    }

    pub fn saga(&self) -> &std::path::Path {
        &self.activity.saga
    }

    /// The silence watch has ended the session.
    pub fn lapsed(&self) -> bool {
        self.ended
    }

    /// The command running from `now_ms`; `None` when it ends.
    pub fn running(&self, now_ms: u64, command: Option<&str>) {
        self.activity.state().command = command.map(|c| (c.to_string(), now_ms));
    }

    /// One beat of the silence watch; nothing once the watch has ended.
    pub fn beat(&mut self, now_ms: u64) {
        if self.ended {
            return;
        }
        self.activity.state().now_ms = now_ms;
        self.ended = self
            .heartbeat
            .beat(&self.activity, &self.stop, &mut self.watch)
            .is_break();
    }

    /// The session's ending, as the teardown would judge it from these facts.
    pub fn judge(&self) -> Result<Judgement, String> {
        let entries =
            dwarf::ledger::session(Some(&self.activity.saga), dwarf::conf::DEFAULT_TRACE_MARK)
                .map_err(|e| e.to_string())?;
        let lapsed = self.activity.state().disposition.as_deref() == Some("lapsed");
        let refused_until = entries.as_deref().and_then(dwarf::capacity::refused_until);
        let outcome = decide::session_outcome(entries.as_deref());
        let disposition = decide::disposition(&DispositionIn {
            session_started: true,
            capacity: refused_until.is_some(),
            lapsed,
            operator_wait: self.asked,
            submitted: self.submitted,
            committed: self.submitted,
            tip_moved: self.submitted,
            outcome: Some(outcome.to_string()),
            ..DispositionIn::default()
        });
        Ok(Judgement {
            lapsed,
            refused_until,
            outcome,
            disposition,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn append(activity: &Activity, now_ms: u64, body: Body) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&activity.saga)
        .and_then(|mut f| f.write_all(Entry::new(now_ms as i64, body).line().as_bytes()))
        .map_err(|e| format!("{}: {e}", activity.saga.display()))?;
    activity.state().written_ms = now_ms;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dwarf::decide::NoteKey;
    use saga::{Kind, Outcome, Speaker, Spent, Why};

    const LEASE: i64 = 120;
    const PAST_LEASE_MS: u64 = 150_000;

    fn turn_ended(outcome: Outcome, why: Why, spent: Option<Spent>) -> Body {
        Body::TurnEnded {
            outcome,
            why,
            label: Told::Not,
            detail: Told::Not,
            spent,
        }
    }

    // covers: UC-dwarf-execution-08
    #[test_id(tq4v7ka)]
    #[test]
    fn a_session_silent_past_its_lease_lapses_on_simulated_time_with_its_command_seen_still() {
        let mut s = Session::open("sp-a", 0, LEASE).unwrap();
        s.running(0, Some("cargo test"));
        s.beat(BEAT_MS);
        s.beat(2 * BEAT_MS);
        let still = std::fs::read_to_string(s.dir.join("dwarf/sp-a.still")).unwrap();
        assert!(still.contains("cargo test"), "{still}");
        assert!(!s.judge().unwrap().lapsed, "the lease still runs");
        s.beat(PAST_LEASE_MS);
        let j = s.judge().unwrap();
        assert!(j.lapsed);
        assert_eq!(j.disposition.note, NoteKey::Lapsed);
    }

    // covers: UC-dwarf-execution-11
    #[test_id(tm2h9xe)]
    #[test]
    fn a_saga_ending_in_the_accounts_refusal_is_the_account_running_out() {
        let mut s = Session::open("sp-a", 0, LEASE).unwrap();
        let refused = Why::AccountRefused {
            resets_at: Told::Full(7200),
        };
        s.write(1000, turn_ended(Outcome::Refused, refused, None))
            .unwrap();
        s.beat(BEAT_MS);
        let j = s.judge().unwrap();
        assert_eq!(j.refused_until, Some(7200));
        assert_eq!(j.disposition.note, NoteKey::Capacity);
    }

    // covers: UC-dwarf-execution-11
    #[test_id(tw8c3pn)]
    #[test]
    fn a_finished_sessions_ending_is_judged_done() {
        let mut s = Session::open("sp-a", 0, LEASE).unwrap();
        s.write(
            1000,
            Body::CallStarted {
                id: "1".into(),
                kind: Kind::Execute,
                name: "Bash".into(),
                input: serde_json::json!({"command": "work submit"}),
                background: Told::Full(false),
                speaker: Speaker::Agent,
            },
        )
        .unwrap();
        let done = turn_ended(Outcome::Done, Why::Finished, Some(Spent::default()));
        s.write(2000, done).unwrap();
        s.submitted = true;
        s.beat(BEAT_MS);
        let j = s.judge().unwrap();
        assert_eq!((j.lapsed, j.refused_until), (false, None));
        assert_eq!(j.disposition.note, NoteKey::Submitted);
        assert!(!j.disposition.charge);
    }
}
