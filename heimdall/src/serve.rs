//! The resident program: it looks when something it reads changes or a deadline it armed comes
//! due, and for the broker, which announces nothing, on that check's own period.

use std::io::Write;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use crate::pass::{self, Deps};
use crate::wake::{self, Look, Why};
use crate::watch::{Cfg, Snapshot};

/// What woke the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cause {
    /// A gate row or a heimdall condition changed in the store.
    Store,
    /// A still file, or a halt or drain stamp, was written or removed.
    Files,
    /// The runtime's journal moved: the scheduler's status may have.
    Sched,
    /// A source of causes ended: nothing would wake the program for what it watched.
    Lost,
}

/// What a look at the cheap sources settles: whether anything the full look judges has moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    sentinel: (bool, Option<u64>, u64, bool),
    facts: Vec<(String, i64)>,
    stills: Vec<(String, i64)>,
    halted: bool,
    draining: bool,
}

fn fingerprint(snap: &Snapshot) -> Fingerprint {
    Fingerprint {
        sentinel: (
            snap.sentinel.armed,
            snap.sentinel.next_due_ms,
            snap.sentinel.effect_failures,
            snap.sentinel_unread,
        ),
        facts: snap
            .facts_runs
            .iter()
            .map(|r| (r.task.clone(), r.since))
            .chain(snap.facts_unread.then(|| (String::new(), -1)))
            .collect(),
        stills: snap
            .stills
            .iter()
            .map(|s| (s.bead.clone(), s.since))
            .collect(),
        halted: snap.world_halted,
        draining: snap.world_draining,
    }
}

/// The scheduler's status, the still files and the stamps: what a file or runtime cause moves.
fn local(d: &Deps) -> Fingerprint {
    let status = pass::scheduler_status(d);
    let facts = crate::hosted::facts_runs(status.as_ref());
    fingerprint(&Snapshot {
        sentinel: pass::sentinel_status(status.as_ref()),
        sentinel_unread: pass::sentinel_unread(status.as_ref()),
        facts_runs: facts.clone().unwrap_or_default(),
        facts_unread: facts.is_none(),
        stills: pass::stills(d.run_dir),
        world_halted: d.run_dir.join("world.halted").exists(),
        world_draining: d.run_dir.join("world.draining").exists(),
        ..Snapshot::default()
    })
}

fn ms_in(now: u64, at: u64) -> Duration {
    Duration::from_millis(at.saturating_sub(now))
}

/// Looks, then waits for a cause, the earliest deadline it armed or the broker's period, and
/// looks again. Returns when its sources are gone. `out` gets one line per full look.
pub fn serve(
    cfg: &Cfg,
    d: &Deps,
    causes: &Receiver<Cause>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let every = wake::broker_every_ms(cfg)?;
    let sight = wake::sight_ms(cfg)?;
    let mut held: Option<Fingerprint> = None;
    let mut deadline: Option<Look> = None;
    let mut broker_at = d.clock.now_ms() + every;
    let mut full = true;
    loop {
        let now = d.clock.now_ms();
        if full {
            let metered = spira_otel::metrics::Run::begin(d.metrics, "heimdall", "pass");
            let looked = pass::look(cfg, d, None);
            metered.end(if looked.is_ok() { "ok" } else { "error" });
            match looked {
                Ok(l) => {
                    held = Some(fingerprint(&l.snap));
                    deadline = wake::next_look(cfg, &l.snap, &l.carry, d.clock.now_ms())?;
                    broker_at = d.clock.now_ms() + every;
                }
                Err(e) => {
                    eprintln!("spira-heimdall: {e}");
                    held = None;
                    deadline = Some(Look {
                        at_ms: d.clock.now_ms() + sight,
                        why: Why::Retry,
                    });
                }
            }
            let _ = writeln!(out, "{}", settled(deadline.as_ref()));
            let _ = out.flush();
        }
        full = false;
        let now = now.max(d.clock.now_ms());
        let (at, broker_due) = match &deadline {
            Some(l) if l.at_ms <= broker_at => (l.at_ms, false),
            _ => (broker_at, true),
        };
        match causes.recv_timeout(ms_in(now, at)) {
            Ok(Cause::Lost) => return Err("a source of causes ended".into()),
            Ok(Cause::Store) => full = true,
            Ok(Cause::Files | Cause::Sched) => {
                let seen = local(d);
                if held.as_ref() != Some(&seen) {
                    full = true;
                }
            }
            Err(RecvTimeoutError::Timeout) if !broker_due => full = true,
            Err(RecvTimeoutError::Timeout) => {
                let reading = crate::broker::check(d.bus);
                broker_at = d.clock.now_ms() + every;
                if let Some(l) = broker_look(cfg, d, reading, out)? {
                    held = Some(fingerprint(&l.snap));
                    deadline = wake::next_look(cfg, &l.snap, &l.carry, d.clock.now_ms())?;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// The line a full look leaves: when the next one is owed, if any.
pub fn settled(next: Option<&Look>) -> String {
    match next {
        Some(l) => format!("settled next={} why={}", l.at_ms, l.why),
        None => "settled next=none".to_string(),
    }
}

/// Whether a connect that read `reading` changes the outage or owes the store or the operator
/// anything.
fn owes(before: &crate::broker::Outage, reading: &crate::broker::Reading, now: i64) -> bool {
    let (outage, todos) = crate::broker::step(before, reading, false, now);
    outage != *before || !todos.is_empty()
}

/// What one connect owes. A broker that is as it was owes nothing and writes nothing; a change
/// of outage is a full look with this reading, which pages and raises as a pass does.
fn broker_look(
    cfg: &Cfg,
    d: &Deps,
    reading: crate::broker::Reading,
    out: &mut dyn Write,
) -> Result<Option<pass::Looked>, String> {
    let carry = pass::load(&d.run_dir.join(pass::STATE_FILE))?;
    if !owes(&carry.broker, &reading, (d.clock.now_ms() / 1000) as i64) {
        return Ok(None);
    }
    let looked = pass::look(cfg, d, Some(reading))?;
    let next = wake::next_look(cfg, &looked.snap, &looked.carry, d.clock.now_ms())?;
    let _ = writeln!(out, "{}", settled(next.as_ref()));
    let _ = out.flush();
    Ok(Some(looked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Outage, Reading};

    fn down() -> Reading {
        Reading::Down("refused".into())
    }

    #[test_id(tg5y2nl)]
    #[test]
    fn a_connect_that_finds_the_broker_as_it_was_owes_nothing() {
        assert!(!owes(&Outage::default(), &Reading::Up, 100));
        assert!(!owes(&Outage::default(), &Reading::Unchecked, 100));
        let paged = Outage {
            down_since: Some(10),
            paged: true,
            raised: true,
        };
        assert!(!owes(&paged, &down(), 100));
    }

    #[test_id(tr1x6dk)]
    #[test]
    fn a_connect_that_changes_the_outage_owes_a_look() {
        assert!(
            owes(&Outage::default(), &down(), 100),
            "the first failed connect is noted"
        );
        let noted = Outage {
            down_since: Some(10),
            ..Outage::default()
        };
        assert!(owes(&noted, &down(), 100), "the second raises and pages");
        let raised = Outage {
            down_since: Some(10),
            paged: true,
            raised: true,
        };
        assert!(owes(&raised, &Reading::Up, 100), "an answer clears it");
    }
}
