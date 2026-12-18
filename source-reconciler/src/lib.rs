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

use read::announce;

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
        wire::MAIN_HEALTH_READ => said(&read::health(host, clock.now_ms() / 1000)?),
        wire::QUEUE_EJECT | wire::FORGE_RERUN => steps::run(host, fact, text),
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

/// The program as the scheduler starts it: it says what a new scheduler life has not yet asked,
/// then serves.
pub fn run(
    from: impl BufRead,
    to: impl Write,
    clock: &dyn Clock,
    host: &dyn Host,
) -> std::io::Result<()> {
    announce(host, clock.now_ms() / 1000);
    serve(from, to, clock, host)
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
pub(crate) mod fake;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;
    use decider::{Decider, Effect, Event, Facts, Input};
    use reconciler_engine::core::RawStatus;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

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
            because: None,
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
            because: None,
        };
        let mut out = vec![];
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        serve(line.as_bytes(), &mut out, &At(1_000), &Fake::default()).unwrap();
        let r: Response = serde_json::from_slice(&out).unwrap();
        assert!(r.ok.is_none() && r.err.unwrap().contains("deadline"));
    }

    /// Serves one main-health read at `now_ms` and returns what the program pushed.
    fn health_pushes(
        host: impl FnOnce(String) -> Fake,
        now_ms: u64,
    ) -> Vec<spira_otel::metrics::fixture::Sample> {
        let sink = spira_otel::metrics::fixture::Capture::start();
        let host = host(sink.addr.clone());
        let request = Request {
            id: 1,
            fact: wire::MAIN_HEALTH_READ.into(),
            input: String::new(),
            now_ms,
            deadline_ms: 5_000,
            because: None,
        };
        let mut out = vec![];
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        serve(line.as_bytes(), &mut out, &At(now_ms), &host).unwrap();
        let r: Response = serde_json::from_slice(&out).unwrap();
        assert_eq!(r.err, None);
        sink.samples(0)
    }

    fn red() -> RawStatus {
        RawStatus::Gap {
            desired: String::new(),
            observed: "red".into(),
            since_hint: None,
        }
    }

    fn unjudged() -> RawStatus {
        RawStatus::Unobservable {
            reason: "lint exit 2".into(),
        }
    }

    #[test_id(tj4q9v3)]
    #[test]
    fn a_row_that_judged_pushes_when_it_answered_and_one_that_did_not_judge_pushes_nothing() {
        let now_ms = 1_700_000_123_000;
        let pushed = health_pushes(
            |endpoint| Fake {
                metrics_endpoint: Some(endpoint),
                fences: vec![
                    ("main-health:lint".to_string(), red()),
                    (
                        "main-health:lifecycle-guard".to_string(),
                        RawStatus::Satisfied,
                    ),
                    ("main-health:test".to_string(), unjudged()),
                ]
                .into(),
                ..Fake::default()
            },
            now_ms,
        );
        let answered: BTreeMap<_, _> = pushed
            .iter()
            .filter(|s| s.name == read::ANSWERED_AT)
            .map(|s| (s.label("row").unwrap().to_string(), s.value))
            .collect();
        let at = 1_700_000_123.0;
        assert_eq!(
            answered,
            BTreeMap::from([("lifecycle-guard".into(), at), ("lint".into(), at)])
        );
    }

    #[test_id(tbn5r2x)]
    #[test]
    fn the_time_main_has_led_the_release_is_pushed_and_0_when_the_heads_are_equal() {
        for (ahead_since, pushed) in [
            (Some(1_699_999_000), Some(1_699_999_000.0)),
            (Some(0), Some(0.0)),
            (None, None),
        ] {
            let samples = health_pushes(
                |endpoint| Fake {
                    metrics_endpoint: Some(endpoint),
                    ahead_since: Mutex::new(ahead_since),
                    ..Fake::default()
                },
                1_700_000_123_000,
            );
            let got = samples
                .iter()
                .find(|s| s.name == read::AHEAD_SINCE)
                .map(|s| s.value);
            assert_eq!(got, pushed, "{ahead_since:?}");
        }
    }

    fn answered_rows(host: impl FnOnce(String) -> Fake) -> Vec<String> {
        health_pushes(host, 1_700_000_123_000)
            .iter()
            .filter(|s| s.name == read::ANSWERED_AT)
            .map(|s| s.label("row").unwrap().to_string())
            .collect()
    }

    #[test_id(tr8k3dz)]
    #[test]
    fn a_lint_row_standing_in_for_lint_while_main_leads_the_release_is_not_a_judged_answer() {
        let pending = RawStatus::Deliberate {
            reason: "pending activation".into(),
        };
        let rows = answered_rows(|endpoint| Fake {
            metrics_endpoint: Some(endpoint),
            fences: vec![
                ("main-health:lint".to_string(), pending.clone()),
                ("main-health:test".to_string(), RawStatus::Satisfied),
            ]
            .into(),
            ahead_since: Mutex::new(Some(1_699_999_000)),
            ..Fake::default()
        });
        assert_eq!(rows, ["test"]);
    }

    /// Guards `judged` in read.rs, not the setting: a passed lint row is a judged answer when
    /// `ahead_since` is `Some(0)`; only a positive lead means lint did not run.
    #[test_id(tjrwh02)]
    #[test]
    fn a_lint_row_that_passed_is_a_judged_answer_when_main_is_read_as_not_ahead_of_the_release() {
        let rows = answered_rows(|endpoint| Fake {
            metrics_endpoint: Some(endpoint),
            fences: vec![("main-health:lint".to_string(), RawStatus::Satisfied)].into(),
            ahead_since: Mutex::new(Some(0)),
            ..Fake::default()
        });
        assert_eq!(rows, ["lint"]);
    }

    #[test_id(t2w9hqe)]
    #[test]
    fn a_read_taken_while_the_world_is_held_pushes_no_answer() {
        let rows = answered_rows(|endpoint| Fake {
            metrics_endpoint: Some(endpoint),
            held: Some("halted".into()),
            fences: vec![("main-health:lint".to_string(), RawStatus::Satisfied)].into(),
            ..Fake::default()
        });
        assert_eq!(rows, Vec::<String>::new());
    }

    /// The `main-health` task's carry, which a scheduler restart hands back to it.
    type TaskCarry = deciders::host_wire::Carry;

    struct Asks {
        sink: std::sync::Arc<spira_otel::metrics::fixture::Capture>,
        run: testkit::TempDir,
    }

    impl Asks {
        fn new() -> Asks {
            Asks {
                sink: std::sync::Arc::new(spira_otel::metrics::fixture::Capture::start()),
                run: testkit::TempDir::new("main-health-asks"),
            }
        }

        /// A program instance that holds nothing but what the run directory holds.
        fn instance(&self, life: &str) -> Fake {
            Fake {
                metrics_endpoint: Some(self.sink.addr.clone()),
                run_dir: Some(self.run.path().to_path_buf()),
                life: life.into(),
                ..Fake::default()
            }
        }

        /// One wake of the `main-health` task at `secs`, its ask served by `host`.
        fn wake(&self, carry: &mut TaskCarry, host: &Fake, secs: u64) {
            let limits = deciders::row_hysteresis::Limits {
                backstop_ms: 300_000,
                handoff: 3,
                grace_ms: 600_000,
                priority: "2".into(),
                labels: "spira".into(),
            };
            let turn = deciders::main_health::Decide.decide(&Input {
                event: &Event::Woke,
                now_ms: secs * 1000,
                facts: Ok(&Facts::default()),
                delivered: &[],
                carried: carry,
                config: &limits,
            });
            let [Effect::Probe(probe)] = &turn.effects[..] else {
                panic!("{:?}", turn.effects)
            };
            let request = Request {
                id: 1,
                fact: probe.name.clone(),
                input: probe.input.clone(),
                now_ms: secs * 1000,
                deadline_ms: probe.deadline_ms,
                because: None,
            };
            *carry = turn.carry;
            let line = format!("{}\n", serde_json::to_string(&request).unwrap());
            let mut out = vec![];
            serve(line.as_bytes(), &mut out, &At(secs * 1000), host).unwrap();
            let r: Response = serde_json::from_slice(&out).unwrap();
            assert_eq!(r.err, None);
        }

        /// Every `(row, value)` of `series` pushed so far, in order.
        fn pushed(&self, series: &str) -> Vec<(String, u64)> {
            pushed(&self.sink, series)
        }
    }

    fn pushed(sink: &spira_otel::metrics::fixture::Capture, series: &str) -> Vec<(String, u64)> {
        sink.samples(0)
            .iter()
            .filter(|s| s.name == series)
            .map(|s| (s.label("row").unwrap().to_string(), s.value as u64))
            .collect()
    }

    fn both(secs: u64) -> Vec<(String, u64)> {
        vec![("lint".into(), secs), ("lifecycle-guard".into(), secs)]
    }

    #[test_id(tu3y2k6)]
    #[test]
    fn a_first_ask_pushes_when_each_row_was_asked_before_the_fences_run() {
        let asks = Asks::new();
        let at_fences = std::sync::Arc::new(Mutex::new(vec![]));
        let (sink, seen) = (asks.sink.clone(), at_fences.clone());
        let mut host = asks.instance("a");
        host.on_fences = Some(Box::new(move || {
            *seen.lock().unwrap() = pushed(&sink, read::ASKED_SINCE);
        }));
        asks.wake(&mut TaskCarry::default(), &host, 1_000);
        assert_eq!(*at_fences.lock().unwrap(), both(1_000));
    }

    #[test_id(tgbo3tu)]
    #[test]
    fn asking_again_without_a_judged_answer_keeps_the_first_asks_time() {
        let asks = Asks::new();
        let host = asks.instance("a");
        let mut carry = TaskCarry::default();
        asks.wake(&mut carry, &host, 1_000);
        asks.wake(&mut carry, &host, 1_300);
        assert_eq!(
            asks.pushed(read::ASKED_SINCE),
            [both(1_000), both(1_000)].concat()
        );
    }

    #[test_id(tdwrxg7)]
    #[test]
    fn a_program_started_again_while_the_scheduler_stays_up_keeps_the_first_asks_time() {
        let asks = Asks::new();
        let mut carry = TaskCarry::default();
        asks.wake(&mut carry, &asks.instance("a"), 1_000);
        asks.wake(&mut carry, &asks.instance("a"), 1_300);
        assert_eq!(
            asks.pushed(read::ASKED_SINCE),
            [both(1_000), both(1_000)].concat()
        );
    }

    #[test_id(tuvn28x)]
    #[test]
    fn a_scheduler_restart_starts_the_count_again_whatever_the_task_carried() {
        let asks = Asks::new();
        let mut carry = TaskCarry::default();
        asks.wake(&mut carry, &asks.instance("a"), 1_000);
        let mut handed_back = carry.clone();
        asks.wake(&mut handed_back, &asks.instance("b"), 1_300);
        assert_eq!(
            asks.pushed(read::ASKED_SINCE),
            [both(1_000), both(1_300)].concat()
        );
    }

    #[test_id(tbuy3kd)]
    #[test]
    fn a_judged_answer_is_pushed_and_the_next_unanswered_ask_is_a_first_one() {
        let asks = Asks::new();
        let host = asks.instance("a");
        let mut carry = TaskCarry::default();
        asks.wake(&mut carry, &host, 1_000);
        *host.fences.lock().unwrap() = vec![("main-health:lint".into(), RawStatus::Satisfied)];
        asks.wake(&mut carry, &host, 1_300);
        host.fences.lock().unwrap().clear();
        asks.wake(&mut carry, &host, 1_600);
        assert_eq!(asks.pushed(read::ANSWERED_AT), [("lint".into(), 1_300)]);
        assert_eq!(
            asks.pushed(read::ASKED_SINCE)[4..],
            [("lint".into(), 1_600), ("lifecycle-guard".into(), 1_000)]
        );
    }

    #[test_id(tlkkr5w)]
    #[test]
    fn a_held_world_pushes_that_no_row_owes_an_answer_and_runs_no_fence() {
        let asks = Asks::new();
        let mut carry = TaskCarry::default();
        asks.wake(&mut carry, &asks.instance("a"), 1_000);
        let mut host = asks.instance("a");
        host.held = Some("halted".into());
        host.on_fences = Some(Box::new(|| panic!("a fence ran while held")));
        asks.wake(&mut carry, &host, 1_300);
        assert_eq!(
            asks.pushed(read::WAIVED_AT),
            [("lint".into(), 1_300), ("lifecycle-guard".into(), 1_300)]
        );
        asks.wake(&mut carry, &asks.instance("a"), 1_600);
        assert_eq!(asks.pushed(read::ASKED_SINCE)[2..], both(1_600));
    }

    #[test_id(t1ddyuo)]
    #[test]
    fn lint_owes_no_answer_while_main_leads_the_release() {
        let asks = Asks::new();
        let host = asks.instance("a");
        *host.fences.lock().unwrap() = vec![(
            "main-health:lint".into(),
            RawStatus::Deliberate {
                reason: "pending activation".into(),
            },
        )];
        *host.ahead_since.lock().unwrap() = Some(900);
        asks.wake(&mut TaskCarry::default(), &host, 1_000);
        assert_eq!(asks.pushed(read::WAIVED_AT), [("lint".into(), 1_000)]);
    }

    #[test_id(tzwpm64)]
    #[test]
    fn a_new_scheduler_life_says_once_that_no_row_has_been_asked_yet() {
        let asks = Asks::new();
        let start = |life: &str, secs: u64| {
            let host = asks.instance(life);
            run(&b""[..], &mut vec![], &At(secs * 1000), &host).unwrap();
        };
        start("a", 1_000);
        start("a", 1_100);
        start("b", 1_200);
        let waived = |secs| [("lint".into(), secs), ("lifecycle-guard".into(), secs)];
        assert_eq!(
            asks.pushed(read::WAIVED_AT),
            [waived(1_000), waived(1_200)].concat()
        );
    }
}
