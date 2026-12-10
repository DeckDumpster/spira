//! The source program for the reconciler's git, forge and broker rows: it reads what they decide on
//! and runs the steps they take outside the store. The scheduler sends one message per line on the
//! socket it started this program with; each is answered with one line, and the program exits when
//! the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod read;
mod steps;

use std::io::{BufRead, Write};

use deciders::reconciler_wire as wire;
use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use read::{Host, Real};

pub const NAME: &str = "source-reconciler";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

fn input<T: serde::de::DeserializeOwned + Default>(fact: &str, text: &str) -> Result<T, String> {
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(text).map_err(|e| format!("{NAME}: {fact} input: {e}"))
}

fn said(seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{NAME}: {e}"))
}

/// The fact a message asks for under the name the scheduler sent: a fact without the program's
/// prefix, a run by its own name.
fn answer(clock: &dyn Clock, host: &dyn Host, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    let fact = request.fact.as_str();
    let text = request.input.as_str();
    match fact {
        "ancestry.read" => said(&read::ancestry(host, input(fact, text)?)),
        "merges.read" => said(&read::merges(host, &input(fact, text)?)),
        "stranded.read" => said(&read::stranded(host, &input(fact, text)?)),
        "states.read" => said(&read::states(host)?),
        wire::MAIN_HEALTH_READ => said(&read::health(host)?),
        wire::QUEUE_EJECT | wire::FORGE_RERUN => steps::run(host, fact, text),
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
                },
                Err(err) => Response {
                    id: request.id,
                    ok: None,
                    err: Some(err),
                },
            },
            Err(e) => Response {
                id: 0,
                ok: None,
                err: Some(format!("{NAME}: unreadable message: {e}")),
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
pub(crate) mod fake;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn ask(host: &Fake, fact: &str, input: &str, now_ms: u64) -> Response {
        let request = Request {
            id: 9,
            fact: fact.into(),
            input: input.into(),
            now_ms,
            deadline_ms: 5_000,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            &At(1_000),
            host,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    fn ours() -> runtime::programs::Declaration {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        found.into_iter().find(|d| d.program == NAME).unwrap()
    }

    #[test_id(t4i03jc)]
    #[test]
    fn each_fact_the_declaration_names_is_answered_under_its_message_id_and_another_is_an_error() {
        let host = Fake::default();
        let declared = ours();
        for fact in declared
            .facts
            .iter()
            .chain(&[wire::MAIN_HEALTH_READ.to_string()])
        {
            let r = ask(&host, fact, "", 1_000);
            assert_eq!((r.id, r.err.as_deref()), (9, None), "{fact}");
        }
        let unknown = ask(&host, "git.read", "", 1_000);
        assert!(unknown.err.unwrap().contains("publishes no fact"));
    }

    #[test_id(tx6ww32)]
    #[test]
    fn the_declaration_names_what_the_rows_ask_and_a_default_that_reads_as_no_gap() {
        let declared = ours();
        let mut effects = declared.effects.clone();
        effects.sort();
        assert_eq!(
            effects,
            [wire::FORGE_RERUN, wire::MAIN_HEALTH_READ, wire::QUEUE_EJECT]
        );
        let facts: Vec<String> = [
            wire::ANCESTRY_READ,
            wire::MERGES_READ,
            wire::STRANDED_READ,
            wire::STATES_READ,
        ]
        .iter()
        .map(|f| f.strip_prefix(&format!("{NAME}.")).unwrap().to_string())
        .collect();
        assert_eq!(declared.facts, facts);
        let read = |fact: &str| declared.default_answers[fact].as_str();
        let a: wire::AncestrySeen = serde_json::from_str(read("ancestry.read")).unwrap();
        assert!(a.batches.is_empty() && a.unread.is_none());
        let m: wire::MergesSeen = serde_json::from_str(read("merges.read")).unwrap();
        assert!(m.branches.is_empty());
        let s: wire::StrandedSeen = serde_json::from_str(read("stranded.read")).unwrap();
        assert!(s.repos.is_empty());
        let t: wire::StatesSeen = serde_json::from_str(read("states.read")).unwrap();
        assert!(t.states.is_empty());
        let h: wire::HealthSeen = serde_json::from_str(read(wire::MAIN_HEALTH_READ)).unwrap();
        assert!(h.fences.is_empty());
    }

    #[test_id(t14taob)]
    #[test]
    fn a_message_read_past_its_deadline_by_the_programs_clock_is_refused_unanswered() {
        let request = Request {
            id: 2,
            fact: "states.read".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms: 10,
        };
        let mut out = vec![];
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        serve(line.as_bytes(), &mut out, &At(1_000), &Fake::default()).unwrap();
        let r: Response = serde_json::from_slice(&out).unwrap();
        assert!(r.ok.is_none() && r.err.unwrap().contains("deadline"));
    }
}
