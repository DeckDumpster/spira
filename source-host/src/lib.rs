//! The source program for the host: it reads what the reconciler's host rows decide on and runs
//! the steps they take. The scheduler sends one message per line on the socket it started this
//! program with; each is answered with one line, and the program exits when the scheduler closes
//! its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod read;
mod steps;

use std::io::{BufRead, Write};

use deciders::host_wire as wire;
use ports::{Clock, WallClock};
use runtime::programs::{Request, Response};

pub use read::{Host, Real};

pub const NAME: &str = "source-host";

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
/// prefix, a step by its own name.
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
        "units.read" => said(&read::units(host)),
        "disk.read" => said(&read::disk(host, &input(fact, text)?)),
        "cockpit.read" => said(&read::cockpit(host, &input(fact, text)?)),
        "release.read" => said(&read::release(host)),
        "images.read" => said(&read::images(host)?),
        "queue-locks.read" => said(&read::locks(host)),
        wire::UNIT_START
        | wire::UNIT_ENABLE
        | wire::DISK_PRUNE
        | wire::STORE_GC
        | wire::COCKPIT_REBUILD
        | wire::COCKPIT_ENSURE => steps::run(host, fact, text),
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

    #[test_id(t42y07y)]
    #[test]
    fn each_fact_the_declaration_names_is_answered_under_its_message_id_and_another_is_an_error() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        for fact in &ours.facts {
            let r = ask(&host, fact, "", 1_000);
            assert_eq!((r.id, r.err.as_deref()), (9, None), "{fact}");
        }
        let unknown = ask(&host, "disk.free", "", 1_000);
        assert!(unknown.err.unwrap().contains("publishes no fact"));
    }

    #[test_id(tldhr55)]
    #[test]
    fn the_declaration_names_every_step_the_rows_request_and_a_default_that_reads_as_no_gap() {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        let mut effects = ours.effects.clone();
        effects.sort();
        assert_eq!(
            effects,
            [
                wire::COCKPIT_ENSURE,
                wire::COCKPIT_REBUILD,
                wire::DISK_PRUNE,
                wire::STORE_GC,
                wire::UNIT_ENABLE,
                wire::UNIT_START
            ]
        );
        let read = |fact: &str| ours.default_answers[fact].as_str();
        let units: wire::UnitsSeen = serde_json::from_str(read("units.read")).unwrap();
        assert!(units.units.is_empty() && units.unlisted.is_none());
        let disk: wire::DiskSeen = serde_json::from_str(read("disk.read")).unwrap();
        assert!(disk.paths.is_empty());
        let cockpit: wire::CockpitSeen = serde_json::from_str(read("cockpit.read")).unwrap();
        assert!(cockpit.stood_down);
        let release: wire::ReleaseSeen = serde_json::from_str(read("release.read")).unwrap();
        assert_eq!(release.on_main, Some(true));
        let images: wire::ImagesSeen = serde_json::from_str(read("images.read")).unwrap();
        assert_eq!(images.root, None);
        let locks: wire::LocksSeen = serde_json::from_str(read("queue-locks.read")).unwrap();
        assert!(locks.locks.is_empty());
    }

    #[test_id(tlh8887)]
    #[test]
    fn a_message_read_past_its_deadline_by_the_programs_clock_is_refused_unanswered() {
        let late = ask(&Fake::default(), "units.read", "", 1_000);
        assert!(late.err.is_none());
        let request = Request {
            id: 2,
            fact: "units.read".into(),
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

    #[test_id(t9jdbr0)]
    #[test]
    fn the_programs_clock_is_spira_now_when_it_is_set() {
        let now = spira_config::vtime::with_now_for_test(1_700_000_000, || ProgramClock.now_ms());
        assert_eq!(now, 1_700_000_000_000);
    }
}
