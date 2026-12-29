//! The test code reviewer beside a gate: starting its session and ending it, over `gate::test_review`.

use gate::test_review::record::{self, EndedBy, Record};
use gate::test_review::{session, ARMED_KEY, CUTOFF_KEY};
use spira_config::bounded::bounded_for;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

/// Starts the detached program that begins and runs the review of `bead`'s `tip`, when review is armed.
pub fn start(repo: &str, bead: &str, tip: &str) -> Result<(), String> {
    if !spira_config::process::cfg_bool(ARMED_KEY)? {
        return Ok(());
    }
    let gate = spira_config::release_env::tool("gate")?;
    let cutoff = spira_config::process::cfg(CUTOFF_KEY)?;
    let mut child = bounded_for(&gate, &process_bound(&cutoff)?)
        .kill_tree()
        .args(["test-review-run", repo, bead, tip])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {gate}: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The review process's own bound, in `bounded_for`'s grammar, from the configured cutoff.
fn process_bound(cutoff: &str) -> Result<String, String> {
    let secs: u64 = cutoff
        .trim()
        .parse()
        .map_err(|e| format!("{CUTOFF_KEY} is not a number of seconds: {e}"))?;
    Ok(record::process_bound_secs(secs).to_string())
}

/// Counts `test_review_sendbacks_landed` when `bead` landed with its newest review still standing as a send-back.
pub fn count_landed_send_backs(bead: &str) {
    let Ok(run) = spira_config::process::cfg("SPIRA_RUN") else {
        return;
    };
    let n = landed_send_backs(Path::new(&run), bead);
    if n > 0 {
        crate::telemetry::landed_send_backs(&crate::telemetry::sink(), n as u64);
    }
}

/// The send-backs standing on `bead`'s newest review: the tip that landed is the last one reviewed.
fn landed_send_backs(run: &Path, bead: &str) -> usize {
    let prefix = format!("{bead}-");
    std::fs::read_dir(run.join("test-review"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            f.starts_with(&prefix) && f.ends_with(".state.json")
        })
        .filter_map(|e| {
            serde_json::from_str::<Record>(&std::fs::read_to_string(e.path()).ok()?).ok()
        })
        .filter(|r| r.bead == bead)
        .max_by_key(|r| r.started)
        .map_or(0, |r| r.send_backs.len())
}

pub fn look(bead: &str, tip: &str) -> Option<Record> {
    let run = spira_config::process::cfg("SPIRA_RUN").ok()?;
    record::read(Path::new(&run), bead, tip)
}

/// What a wait for a review reads and is woken by.
pub trait Watch {
    fn look(&self) -> Option<Record>;
    fn now(&self) -> u64;
    /// Returns when an end of the review after `since` is announced, or after `within`.
    fn until_ended(&self, since: u64, within: Duration);
}

/// The review once it has ended, or at `until`.
pub fn wait(bead: &str, tip: &str, until: u64) -> Option<Record> {
    wait_on(&Broker { bead, tip }, until)
}

pub fn wait_on(w: &dyn Watch, until: u64) -> Option<Record> {
    let rec = w.look()?;
    let now = w.now();
    if rec.state == record::State::Ended || now >= until {
        return Some(rec);
    }
    w.until_ended(rec.started, Duration::from_secs(until - now));
    w.look()
}

struct Broker<'a> {
    bead: &'a str,
    tip: &'a str,
}

fn mirror() -> &'static Result<spira_pub::Retained, String> {
    static MIRROR: OnceLock<Result<spira_pub::Retained, String>> = OnceLock::new();
    MIRROR.get_or_init(|| {
        spira_pub::Retained::configured(
            spira_pub::topics::TEST_REVIEW_ENDS,
            "landing-pass-review",
            &|k| spira_config::process::cfg(k),
        )
    })
}

impl Watch for Broker<'_> {
    fn look(&self) -> Option<Record> {
        look(self.bead, self.tip)
    }
    fn now(&self) -> u64 {
        gate::test_review::now_secs()
    }
    fn until_ended(&self, since: u64, within: Duration) {
        let topic = spira_pub::topics::test_review_end(self.bead, self.tip);
        match mirror() {
            // The retained end of an earlier session of this tip must not wake it.
            Ok(m) => drop(m.wait_for(within, |v| {
                v.get(&topic).is_some_and(|end| ended_after(end, since))
            })),
            Err(e) => {
                eprintln!("landing-pass: the review's end is not heard: {e}");
                std::thread::sleep(within);
            }
        }
    }
}

fn ended_after(announced: &[u8], since: u64) -> bool {
    serde_json::from_slice::<serde_json::Value>(announced)
        .ok()
        .and_then(|v| v["at"].as_u64())
        .is_some_and(|at| at > since)
}

pub fn end(bead: &str, tip: &str, by: EndedBy) {
    let Ok(run) = spira_config::process::cfg("SPIRA_RUN") else {
        return;
    };
    let verdict = gate::test_review::verdict::Verdict::None(match by {
        EndedBy::Pass => "the gate passed before the review ended".into(),
        EndedBy::Died => "its review ran past its limit".into(),
        _ => "the review was cut at its cutoff".into(),
    });
    record::finish(
        Path::new(&run),
        &session::Real,
        bead,
        tip,
        &record::Ending {
            verdict: &verdict,
            by,
            now: gate::test_review::now_secs(),
        },
        &|_, _| None,
    );
}

/// Keeps that the gate passed `tip` while its review's send-backs stood.
pub fn gate_passed(bead: &str, tip: &str) {
    if let Ok(run) = spira_config::process::cfg("SPIRA_RUN") {
        record::mark_gate_passed(Path::new(&run), bead, tip);
    }
}

pub fn keep(rec: &Record) {
    if let Ok(run) = spira_config::process::cfg("SPIRA_RUN") {
        let _ = record::write(Path::new(&run), rec);
    }
}

/// The gate judge's ruling on a refutation, under its own model and the pass's deadline.
pub fn judge(ask: &gate::ports::RefuteAsk) -> Result<gate::ports::Refuted, String> {
    let cfg = |k: &str| spira_config::process::cfg(k);
    let (agent, model, run) = (
        cfg("SPIRA_AGENT")?,
        cfg("SPIRA_GATE_JUDGE_MODEL")?,
        cfg("SPIRA_RUN")?,
    );
    gate::judge::ask_refutation(&agent, &model, &Path::new(&run).join("gate-judge"), ask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct Fake {
        record: RefCell<Option<Record>>,
        reads: Cell<u32>,
        now: Cell<u64>,
        waits: RefCell<Vec<Duration>>,
        ends_during_wait: bool,
    }

    impl Fake {
        fn running(ends_during_wait: bool) -> Fake {
            Fake {
                record: RefCell::new(Some(Record::running("sp-a", "abc", 0, 60, vec![]))),
                reads: Cell::new(0),
                now: Cell::new(10),
                waits: RefCell::new(vec![]),
                ends_during_wait,
            }
        }
    }

    impl Watch for Fake {
        fn look(&self) -> Option<Record> {
            self.reads.set(self.reads.get() + 1);
            self.record.borrow().clone()
        }
        fn now(&self) -> u64 {
            self.now.get()
        }
        fn until_ended(&self, _since: u64, within: Duration) {
            self.waits.borrow_mut().push(within);
            if self.ends_during_wait {
                if let Some(r) = self.record.borrow_mut().as_mut() {
                    r.state = record::State::Ended;
                }
            } else {
                self.now.set(self.now.get() + within.as_secs());
            }
        }
    }

    #[test_id(tlnd5bk)]
    #[test]
    fn only_the_newest_review_counts_as_a_send_back_that_landed() {
        let dir = testkit::TempDir::new("landed-sendbacks");
        let mut older = Record::running("sp-a", "aaaaaaaaaaaa", 10, 90, vec![]);
        older.send_backs = vec![record::Back {
            file: "a.rs".into(),
            line: 1,
            test_id: "t1".into(),
            question: 3,
            evidence: "e".into(),
        }];
        let newer = Record::running("sp-a", "bbbbbbbbbbbb", 20, 90, vec![]);
        record::write(dir.path(), &older).unwrap();
        record::write(dir.path(), &newer).unwrap();
        assert_eq!(landed_send_backs(dir.path(), "sp-a"), 0);
        older.started = 30;
        record::write(dir.path(), &older).unwrap();
        assert_eq!(landed_send_backs(dir.path(), "sp-a"), 1);
    }

    #[test_id(trvw2pb)]
    #[test]
    fn the_review_process_outlives_a_slow_preparation_and_both_asks() {
        let bound: u64 = process_bound("90").unwrap().parse().unwrap();
        assert!(bound > (90 + record::GRACE_SECS) + 2 * 90, "{bound}");
        assert!(process_bound("soon").is_err());
    }

    #[test_id(trvw1at)]
    #[test]
    fn the_announced_end_of_an_earlier_session_does_not_wake_the_wait_for_a_later_one() {
        assert!(!ended_after(br#"{"at":100}"#, 100));
        assert!(ended_after(br#"{"at":101}"#, 100));
        assert!(!ended_after(b"{}", 0));
    }

    #[test_id(tpuj9gq)]
    #[test]
    fn a_review_that_ends_during_the_wait_is_read_once_before_and_once_after_it() {
        let w = Fake::running(true);
        let rec = wait_on(&w, 70).expect("a record");
        assert_eq!(rec.state, record::State::Ended);
        assert_eq!(w.reads.get(), 2);
        assert_eq!(*w.waits.borrow(), vec![Duration::from_secs(60)]);
    }

    #[test_id(t4xv8ei)]
    #[test]
    fn a_review_not_ended_by_the_cap_is_returned_at_the_cap_with_no_read_between() {
        let w = Fake::running(false);
        let rec = wait_on(&w, 70).expect("a record");
        assert_eq!(rec.state, record::State::Running);
        assert_eq!(w.reads.get(), 2);
        assert_eq!(w.waits.borrow().len(), 1);
    }

    #[test_id(txa5xk3)]
    #[test]
    fn a_review_with_no_record_returns_none_at_once_and_an_ended_one_without_waiting() {
        let w = Fake::running(false);
        *w.record.borrow_mut() = None;
        assert!(wait_on(&w, 70).is_none());
        assert!(w.waits.borrow().is_empty());
        let w = Fake::running(false);
        w.record.borrow_mut().as_mut().unwrap().state = record::State::Ended;
        assert!(wait_on(&w, 70).is_some());
        assert_eq!((w.reads.get(), w.waits.borrow().len()), (1, 0));
    }
}
