//! The source program for the strand-check decider. The scheduler sends one message per line on the
//! socket it started this program with; the program answers each with one line, and exits when the
//! scheduler closes its end. The fact is strand's classification of live work; the requests are
//! what the decider asks strand to do about it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod real;

use std::io::{BufRead, Write};

use deciders::strand_check::{
    Alarm, Classified, Disposition, Ended, Episodes, Escalation, Raised, Strand, ALARM, CLASSIFIED,
    ENDED, ESCALATE, PROGRAM, RECORD,
};
use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use real::{record, Real};

pub const NAME: &str = PROGRAM;

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

/// What the program does for a message: the classification it reads and the requests it runs.
pub trait Host {
    fn classified(&self, now_s: i64) -> Result<Classified, String>;
    fn escalate(&self, row: &Escalation) -> Raised;
    fn alarm(&self, act: &Alarm) -> Result<(), String>;
    fn ended(&self, episodes: &Ended) -> Result<(), String>;
    fn record(&self, episodes: &Episodes) -> Result<(), String>;
}

/// The classification as the decider reads it.
pub fn wire(
    c: &strand::check::Classified,
    snooze_end_s: Option<i64>,
    diagnosis_lapse_s: Option<i64>,
) -> Classified {
    Classified {
        strands: c
            .rows
            .iter()
            .map(|r| Strand {
                part: r.part.clone(),
                kind: r.row.kind.clone(),
                id: r.row.id.clone(),
                disp: match r.row.disp {
                    strand::model::Disposition::Act => Disposition::Act,
                    strand::model::Disposition::Escalate => Disposition::Escalate,
                    strand::model::Disposition::Info => Disposition::Info,
                },
                detail: r.row.detail.clone(),
                action: r.row.action.clone(),
            })
            .collect(),
        unrostered_judged: c.unrostered_judged,
        snooze_end_s,
        diagnosis_lapse_s,
        pause_end_s: c.pause_end,
    }
}

fn input<T: serde::de::DeserializeOwned>(request: &Request) -> Result<T, String> {
    serde_json::from_str(&request.input).map_err(|e| {
        format!(
            "{NAME}: {} was asked with an unreadable input: {e}",
            request.fact
        )
    })
}

fn json(v: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn answer(clock: &dyn Clock, host: &dyn Host, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    match request.fact.as_str() {
        CLASSIFIED => json(&host.classified((request.now_ms / 1000) as i64)?),
        ESCALATE => json(&host.escalate(&input(request)?)),
        ALARM => host.alarm(&input(request)?).map(|()| "said".into()),
        ENDED => host.ended(&input(request)?).map(|()| "closed".into()),
        RECORD => host.record(&input(request)?).map(|()| "recorded".into()),
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

/// Answers each line of `from` on `to` until `from` ends.
pub fn serve(
    from: impl BufRead,
    mut to: impl Write,
    clock: &dyn Clock,
    host: &dyn Host,
) -> std::io::Result<()> {
    for line in from.lines() {
        let line = line?;
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => match answer(clock, host, &request) {
                Ok(ok) => Response {
                    id: request.id,
                    ok: Some(ok),
                    err: None,
                    made: None,
                },
                Err(err) => Response {
                    id: request.id,
                    ok: None,
                    err: Some(err),
                    made: None,
                },
            },
            Err(e) => Response {
                id: 0,
                ok: None,
                err: Some(format!("{NAME}: unreadable message: {e}")),
                made: None,
            },
        };
        writeln!(
            to,
            "{}",
            serde_json::to_string(&response).unwrap_or_default()
        )?;
        to.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
