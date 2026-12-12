//! The test code reviewer beside a gate: starting its session and ending it, over `gate::test_review`.

use gate::test_review::record::{self, EndedBy, Record};
use gate::test_review::{session, ARMED_KEY, CUTOFF_KEY};
use spira_config::bounded::bounded_for;
use std::path::Path;
use std::process::Stdio;

/// Starts the detached program that begins and runs the review of `bead`'s `tip`, when review is armed.
pub fn start(repo: &str, bead: &str, tip: &str) -> Result<(), String> {
    if spira_config::process::cfg(ARMED_KEY)?.trim() != "1" {
        return Ok(());
    }
    let gate = spira_config::release_env::tool("gate")?;
    let cutoff = spira_config::process::cfg(CUTOFF_KEY)?;
    let mut child = bounded_for(&gate, &cutoff)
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

pub fn look(bead: &str, tip: &str) -> Option<Record> {
    let run = spira_config::process::cfg("SPIRA_RUN").ok()?;
    record::read(Path::new(&run), bead, tip)
}

/// The review once it has ended, or at `until`.
pub fn wait(bead: &str, tip: &str, until: u64) -> Option<Record> {
    loop {
        let rec = look(bead, tip)?;
        if rec.state == record::State::Ended || gate::test_review::now_secs() >= until {
            return Some(rec);
        }
        // waits-on: the review's state file; cap: the review's cutoff
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

pub fn end(bead: &str, tip: &str, by: EndedBy) {
    let Ok(run) = spira_config::process::cfg("SPIRA_RUN") else {
        return;
    };
    let verdict = gate::test_review::verdict::Verdict::None(match by {
        EndedBy::Pass => "the gate passed before the review ended".into(),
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
