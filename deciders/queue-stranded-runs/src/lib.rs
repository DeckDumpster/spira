//! QUEUE STRANDED RUNS: no queued workflow job waits on a runner label no online runner carries.
//! A queued job's forge delivery arms a deadline `SPIRA_STRANDED_RUNNER_MIN_AGE` later and its
//! leaving the queue disarms it; only a repository whose deadline has fallen due is read, by
//! `source-reconciler` from the forge. A stranded run is rerun, one a turn, and a read that finds
//! none left forgets the deadlines it covered.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Ask, Decider, Decision, Effect, Event, ForgeKind, Input, Outcome, Request, Row, Values,
};
use serde::{Deserialize, Serialize};

use crate::host_wire::read;
use crate::reconciler_wire::{self as wire, RerunStep, StrandedAsk, StrandedSeen};
use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

pub const NAME: &str = "queue-stranded-runs";
const FORGE_CHANGED: &str = "forge.changed";
const MIN_AGE_KEY: &str = "SPIRA_STRANDED_RUNNER_MIN_AGE";
const CANCEL_WAIT_KEY: &str = "SPIRA_RECONCILER_CANCEL_WAIT_SECS";
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "ci-jobs",
    verb: "rerun-job",
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub min_age_ms: u64,
    pub cancel_wait_secs: u64,
}

/// Carried between turns: the gap's history, when the reading awaited was asked for, and the
/// deadline of each queued job, `<owner/name>#<job id>` to the epoch millisecond it falls due.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub asked_ms: u64,
    pub stranded: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn slug_of(key: &str) -> &str {
    key.rsplit_once('#').map_or(key, |(repo, _)| repo)
}

/// The repositories with a deadline fallen due by `at`.
fn due(stranded: &BTreeMap<String, u64>, at: u64) -> BTreeSet<String> {
    stranded
        .iter()
        .filter(|(_, due)| **due <= at)
        .map(|(key, _)| slug_of(key).to_string())
        .collect()
}

/// A job's forge delivery: a queued one arms its deadline once, one that left the queue disarms it.
fn heard(carry: &mut Carry, body: &str, now: u64, min_age_ms: u64) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    let (Some(repo), Some(kind), Some(job)) = (
        v["repository"].as_str(),
        v["kind"].as_str(),
        v["number"].as_u64(),
    ) else {
        return;
    };
    let key = format!("{repo}#{job}");
    match kind {
        "job_queued" => {
            carry.stranded.entry(key).or_insert(now + min_age_ms);
        }
        "job_left_queue" => {
            carry.stranded.remove(&key);
        }
        _ => {}
    }
}

/// The reading the source's answer is, and the rerun of the first stranded run.
fn judge(outcome: &Outcome, now: u64, cancel_wait_secs: u64) -> (Reading, Option<Effect>) {
    let body = match outcome {
        Outcome::Succeeded(body) => body,
        Outcome::Failed(why) => {
            return (
                Reading::Unreadable(format!("{} failed: {why}", wire::STRANDED_READ)),
                None,
            )
        }
        Outcome::TimedOut { .. } | Outcome::Shadowed => {
            return (
                Reading::Unreadable(format!("{} gave no answer", wire::STRANDED_READ)),
                None,
            )
        }
    };
    let seen: StrandedSeen = match serde_json::from_str(body) {
        Ok(s) => s,
        Err(e) => {
            let why = format!("{}: unreadable: {e}", wire::STRANDED_READ);
            return (Reading::Unreadable(why), None);
        }
    };
    if seen.held.is_some() {
        return (Reading::Unknown, None);
    }
    let (mut gap, mut unreadable, mut first) = (0.0, None, None);
    for repo in &seen.repos {
        match &repo.runs {
            Ok(runs) => {
                gap += runs.len() as f64;
                if let Some(r) = runs.first() {
                    first.get_or_insert((repo, r));
                }
            }
            Err(why) => {
                unreadable.get_or_insert(format!(
                    "cannot tell whether {} has stranded runs: {why}",
                    repo.repo
                ));
            }
        }
    }
    let rerun = first.map(|(repo, r)| {
        let step = RerunStep {
            path: repo.path.clone(),
            run: r.run.clone(),
            wait_cancel_secs: cancel_wait_secs,
        };
        Effect::Request(Request {
            name: wire::FORGE_RERUN.into(),
            key: format!("{NAME}:{now}:0"),
            input: serde_json::to_string(&step).unwrap_or_default(),
            deadline_ms: cancel_wait_secs * 1000 + wire::RERUN_MARGIN_MS,
        })
    });
    let reading = match unreadable {
        Some(why) if gap == 0.0 => Reading::Unreadable(why),
        _ => Reading::Gap(gap),
    };
    (reading, rerun)
}

/// The earlier of the row's own wake and the next deadline still ahead.
fn wake_at(carry: &Carry, now: u64, limits: &Limits) -> u64 {
    let own = carry.keep.next_wake_ms(now, limits);
    carry
        .stranded
        .values()
        .filter(|d| **d > now)
        .min()
        .map_or(own, |d| own.min(*d))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::JobQueued, ForgeKind::JobLeftQueue];
    const HEARS: &'static [&'static str] = &[FORGE_CHANGED];

    fn configure(values: &Values) -> Result<Config, String> {
        let secs = |key: &str| -> Result<u64, String> {
            let raw = values.get(key)?;
            raw.trim()
                .parse()
                .map_err(|_| format!("{key} is not a valid value: {raw:?}"))
        };
        Ok(Config {
            limits: Limits::configure(values)?,
            min_age_ms: secs(MIN_AGE_KEY)?.saturating_mul(1000),
            cancel_wait_secs: secs(CANCEL_WAIT_KEY)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let cfg = input.config;
        let now = input.now_ms;
        let mut carry = input.carried.clone();
        let mut effects = vec![];
        match input.event {
            Event::Heard { tag, body } if tag == FORGE_CHANGED => {
                heard(&mut carry, body, now, cfg.min_age_ms);
            }
            Event::Heard { .. } => {}
            Event::Woke => {
                let repos = due(&carry.stranded, now);
                if repos.is_empty() {
                    effects.extend(
                        carry
                            .keep
                            .look(now, Reading::Gap(0.0), &ROW, &cfg.limits)
                            .effects,
                    );
                } else {
                    effects.push(read(wire::STRANDED_READ, &StrandedAsk { repos }));
                    carry.asked_ms = now;
                }
            }
            Event::Answered { asked, outcome } if asked.name == wire::STRANDED_READ => {
                let at = carry.asked_ms;
                let (reading, rerun) = judge(outcome, at, cfg.cancel_wait_secs);
                let settled = reading == Reading::Gap(0.0);
                let looked = carry.keep.look(at, reading, &ROW, &cfg.limits);
                effects.extend(looked.effects);
                if let (Some(gap), Some(rerun)) = (looked.step_on, rerun) {
                    carry.keep.stepped(at, gap, &ROW, &cfg.limits);
                    effects.push(rerun);
                }
                if settled {
                    let read = due(&carry.stranded, at);
                    carry
                        .stranded
                        .retain(|key, due| !(read.contains(slug_of(key)) && *due <= at));
                }
            }
            Event::Answered { asked, outcome } => {
                if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
                    carry.keep.handoff_refused();
                }
            }
        }
        let next_wake_ms = Some(wake_at(&carry, now, &cfg.limits));
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::{Asked, Facts};
    use serde_json::json;

    use super::*;
    use crate::reconciler_wire::{RepoRuns, Run};
    use crate::row_hysteresis::fixture::{
        incidents, limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF,
    };

    const MIN_AGE_MS: u64 = 600_000;

    fn config() -> Config {
        Config {
            limits: limits(),
            min_age_ms: MIN_AGE_MS,
            cancel_wait_secs: 45,
        }
    }

    fn at(carried: &Carry, now: u64, event: &Event) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms: now,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn forge(kind: &str, repo: &str, number: Option<u64>) -> Event {
        Event::Heard {
            tag: FORGE_CHANGED.into(),
            body: json!({"repository": repo, "kind": kind, "number": number}).to_string(),
        }
    }

    fn answer(seen: &StrandedSeen) -> Event {
        Event::Answered {
            asked: Asked {
                name: wire::STRANDED_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        }
    }

    fn down() -> Event {
        Event::Answered {
            asked: Asked {
                name: wire::STRANDED_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed("source-reconciler exited".into()),
        }
    }

    fn runs(n: usize) -> StrandedSeen {
        StrandedSeen {
            held: None,
            repos: vec![RepoRuns {
                repo: "r".into(),
                path: "repos/r".into(),
                runs: Ok((0..n)
                    .map(|i| Run {
                        run: format!("{}", 100 + i),
                        ..Run::default()
                    })
                    .collect()),
            }],
        }
    }

    fn armed(due: u64) -> Carry {
        Carry {
            stranded: [("o/r#7".to_string(), due)].into(),
            ..Carry::default()
        }
    }

    fn reruns(d: &Decision<Carry>) -> Vec<RerunStep> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == wire::FORGE_RERUN => {
                    Some(serde_json::from_str(&r.input).unwrap())
                }
                _ => None,
            })
            .collect()
    }

    /// A wake at `now` and the source's `answer` to the read it asked for.
    fn looked(carried: &Carry, now: u64, answer: &Event) -> Decision<Carry> {
        let woke = at(carried, now, &Event::Woke);
        at(&woke.carry, now + 1, answer)
    }

    #[test_id(txxwdbx)]
    #[test]
    fn a_queued_job_arms_its_deadline_and_wakes_for_it() {
        let d = at(
            &Carry::default(),
            1_000,
            &forge("job_queued", "o/r", Some(7)),
        );
        assert_eq!(
            d.carry.stranded,
            [("o/r#7".to_string(), 1_000 + MIN_AGE_MS)].into()
        );
        assert_eq!(d.next_wake_ms, Some(1_000 + BACKSTOP_MS));
        let far = Config {
            limits: Limits {
                backstop_ms: 10 * MIN_AGE_MS,
                ..limits()
            },
            ..config()
        };
        let d = Decide.decide(&Input {
            event: &forge("job_queued", "o/r", Some(7)),
            now_ms: 1_000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &Carry::default(),
            config: &far,
        });
        assert_eq!(d.next_wake_ms, Some(1_000 + MIN_AGE_MS));
        assert!(d.effects.is_empty());
    }

    #[test_id(tt10uzm)]
    #[test]
    fn a_job_already_armed_keeps_its_first_deadline() {
        let d = at(&armed(5_000), 1_000, &forge("job_queued", "o/r", Some(7)));
        assert_eq!(d.carry.stranded["o/r#7"], 5_000);
    }

    #[test_id(tvcabut)]
    #[test]
    fn a_job_leaving_the_queue_forgets_its_deadline() {
        let d = at(
            &armed(5_000),
            1_000,
            &forge("job_left_queue", "o/r", Some(7)),
        );
        assert!(d.carry.stranded.is_empty());
    }

    #[test_id(ttmaw56)]
    #[test]
    fn a_forge_delivery_that_is_no_job_or_names_none_changes_nothing() {
        for event in [
            forge("push", "o/r", None),
            forge("pull_request", "o/r", Some(3)),
            forge("job_queued", "o/r", None),
            Event::Heard {
                tag: FORGE_CHANGED.into(),
                body: "junk".into(),
            },
        ] {
            assert_eq!(at(&Carry::default(), 1, &event).carry, Carry::default());
        }
    }

    #[test_id(t95zgyi)]
    #[test]
    fn a_wake_with_no_deadline_due_reads_nothing() {
        let d = at(&armed(5_000), 1_000, &Event::Woke);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.next_wake_ms, Some(5_000));
    }

    #[test_id(t81k488)]
    #[test]
    fn a_due_deadline_asks_the_source_for_its_repository() {
        let d = at(&armed(5_000), 6_000, &Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, wire::STRANDED_READ);
        let asked: StrandedAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(asked.repos, ["o/r".to_string()].into());
    }

    #[test_id(tafu4id)]
    #[test]
    fn a_stranded_run_found_at_a_due_deadline_is_rerun_waiting_on_its_cancel() {
        let d = looked(&armed(5_000), 6_000, &answer(&runs(2)));
        let [rerun] = &reruns(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(
            (
                rerun.path.as_str(),
                rerun.run.as_str(),
                rerun.wait_cancel_secs
            ),
            ("repos/r", "100", 45)
        );
        let Some(Effect::Request(r)) = d.effects.iter().find(|e| matches!(e, Effect::Request(_)))
        else {
            panic!()
        };
        assert_eq!(r.deadline_ms, 45_000 + wire::RERUN_MARGIN_MS);
        assert_eq!(
            d.carry.stranded.len(),
            1,
            "a read with runs left keeps its deadline"
        );
    }

    #[test_id(ttar2l3)]
    #[test]
    fn a_read_that_finds_none_stranded_forgets_the_deadlines_it_covered_and_reruns_nothing() {
        let mut carried = armed(5_000);
        carried.stranded.insert("o/r#8".into(), 9_000);
        carried.stranded.insert("x/y#1".into(), 9_000);
        let d = looked(&carried, 6_000, &answer(&runs(0)));
        assert!(reruns(&d).is_empty());
        assert_eq!(
            d.carry.stranded,
            [("o/r#8".to_string(), 9_000), ("x/y#1".to_string(), 9_000)].into()
        );
    }

    #[test_id(tboz59o)]
    #[test]
    fn nothing_is_rerun_or_forgotten_while_the_world_is_halted() {
        let mut s = runs(1);
        s.held = Some("reconciler: skipped — world is halted".into());
        let d = looked(&armed(5_000), 6_000, &answer(&s));
        assert!(reruns(&d).is_empty());
        assert_eq!(d.carry.stranded.len(), 1);
    }

    #[test_id(ticjujs)]
    #[test]
    fn a_forge_listing_that_cannot_say_is_unreadable_and_keeps_the_deadline() {
        let s = StrandedSeen {
            held: None,
            repos: vec![RepoRuns {
                repo: "r".into(),
                path: "repos/r".into(),
                runs: Err("cut short".into()),
            }],
        };
        let d = looked(&armed(5_000), 6_000, &answer(&s));
        assert!(reruns(&d).is_empty());
        assert!(d.carry.keep.unreadable.is_some());
        assert_eq!(d.carry.stranded.len(), 1);
    }

    #[test_id(t7xqgzy)]
    #[test]
    fn a_source_reported_down_reruns_nothing_and_is_handed_on_past_the_grace() {
        let (mut carried, mut now, mut raised) = (armed(0), 0, vec![]);
        while now <= GRACE_MS {
            let d = looked(&carried, now, &down());
            assert!(reruns(&d).is_empty());
            raised.extend(incidents(&d.effects));
            carried = d.carry;
            now += BACKSTOP_MS;
        }
        assert_eq!(
            raised,
            [(
                "reconciler:queue-stranded-runs".to_string(),
                "reconciler row queue-stranded-runs: its reading has gone unanswered past grace"
                    .to_string()
            )]
        );
    }

    #[test_id(tk1esyf)]
    #[test]
    fn reruns_that_do_not_close_the_gap_are_handed_on_at_the_handoff_count() {
        let (mut carried, mut now, mut reran, mut raised) = (armed(0), 0, 0, vec![]);
        while now <= 3_600_000 {
            let d = looked(&carried, now, &answer(&runs(1)));
            reran += reruns(&d).len();
            raised.extend(incidents(&d.effects));
            carried = d.carry;
            now += BACKSTOP_MS;
        }
        assert_eq!(reran, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:queue-stranded-runs".to_string(),
                "reconciler row queue-stranded-runs: its steps do not close the gap".to_string()
            )]
        );
    }

    #[test_id(t3asns5)]
    #[test]
    fn the_config_reads_the_minimum_age_and_the_cancel_wait_beside_the_limits() {
        let got = Decide::configure(&values(&[(MIN_AGE_KEY, "600"), (CANCEL_WAIT_KEY, "45")]));
        assert_eq!(got, Ok(config()));
        assert!(
            Decide::configure(&values(&[(MIN_AGE_KEY, "x"), (CANCEL_WAIT_KEY, "45")])).is_err()
        );
    }
}
