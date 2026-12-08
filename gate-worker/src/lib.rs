//! gate-worker: how the scheduler's `gate.worker` task waits for a gate tree and reads a gate's
//! status. Attribution of the four outcomes stays in `landing_pass::pass::certify_judge`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use landing_pass::model::{GateRun, GATE_NOVERDICT};

/// A gate lock holder may legitimately run two full trials, so a waiter waits for both.
pub fn lock_wait(timeout: Option<&str>, explicit: Option<&str>) -> u64 {
    let t: u64 = timeout
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(2700);
    let floor = 2 * t;
    explicit
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(floor, |e| e.max(floor))
}

/// The one place a status is read as a verdict. Only a status the gate itself chose may
/// reach `Fail`: not finding the gate, being unable to start it, or its being killed says
/// nothing about the branch, so each is NO_VERDICT.
pub fn classify(rc: i32, out: String) -> GateRun {
    let gate_chose = matches!(rc, 0 | 75 | 76) || (1..126).contains(&rc);
    if gate_chose {
        return GateRun::parse(rc, out);
    }
    let why = if rc < 0 {
        "gate-did-not-start"
    } else if rc == 126 || rc == 127 {
        "gate-not-found"
    } else {
        "gate-killed"
    };
    let out = format!("{out}\ngate: VERDICT=NO_VERDICT reason={why}\ngate-worker: gate status {rc} — the harness, not the branch\n");
    GateRun::parse(GATE_NOVERDICT, out)
}

#[cfg(test)]
mod tests;
