//! PR STALL CHECK: a certified bead in a repository that lands by pull request, older than the stall
//! window, with no pull request opened. The rows are the store's; which repository holds each branch
//! and how it lands is the source's reading of the old rows it is asked about.

use crate::sentinel_wire::{
    certified, heard, read, Alarm, BranchesAsk, BranchesSeen, Certified, Heard, EVERY_MS,
    REPO_BRANCHES,
};
use decider::{Arg, Ask, Decider, Decision, Effect, Facts, Input, Values};

pub const NAME: &str = "pr-stall-check";
const STALL_MINS: &str = "SPIRA_PR_STALL_MINS";
const CERTIFIED: &str = "certified";
const PREFIX: &str = "incident:pr-stall-unopened:";
/// The most the window may be, whatever the key says: half an hour.
const WINDOW_CAP_SECS: i64 = 30 * 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub stall_secs: i64,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                CERTIFIED,
                ["list", "--state", "CERTIFIED"]
                    .iter()
                    .map(|w| Arg::text(w))
                    .collect(),
            )],
        }
    }
}

/// The certified rows older than the window, with their ages.
fn old(rows: &[Certified], now_s: i64, cfg: &Config) -> Vec<(String, i64)> {
    let window = WINDOW_CAP_SECS.min(cfg.stall_secs);
    rows.iter()
        .filter_map(|b| Some((b.id.clone(), now_s - b.since?)))
        .filter(|(_, age)| *age >= window)
        .collect()
}

/// When the next certified row passes the window.
fn next_old_ms(rows: &[Certified], now_s: i64, cfg: &Config) -> Option<u64> {
    let window = WINDOW_CAP_SECS.min(cfg.stall_secs);
    rows.iter()
        .filter_map(|b| Some(b.since? + window))
        .filter(|at| *at > now_s)
        .min()
        .and_then(|at| u64::try_from(at.saturating_mul(1000)).ok())
}

fn rows_of(facts: &Facts) -> Result<Vec<Certified>, String> {
    certified(facts.read(CERTIFIED)?)
}

fn pass(
    cfg: &Config,
    rows: &[Certified],
    seen: &BranchesSeen,
    now_s: i64,
    now_ms: u64,
) -> Vec<Effect> {
    let mut standing = vec![];
    let mut effects = vec![];
    for (id, age) in old(rows, now_s, cfg) {
        let Some((repo, true)) = seen
            .found
            .iter()
            .find(|f| f.id == id)
            .map(|f| (f.repo.clone().unwrap_or_default(), f.pr))
            .filter(|(repo, _)| !repo.is_empty())
        else {
            continue;
        };
        let body = format!(
            "PR stall: bead {id} in pr-mode repo {repo} has been CERTIFIED for {} minutes and no pull request is open.\n\nThe landing pass opens it; check that its walk is not held (SPIRA_BATCHER_FORGE_ENABLE) and that the branch exists in the repository checkout.\n",
            age / 60
        );
        let reference = format!("{PREFIX}{repo}:{id}");
        effects.push(
            Alarm::raise(
                &format!("PR STALL: {id} in {repo} is certified with no pull request"),
                &body,
                1,
                &reference,
                "pr-stall-unopened",
            )
            .effect(now_ms),
        );
        standing.push(reference);
    }
    let ended: Vec<String> = seen
        .noted
        .iter()
        .filter(|r| r.starts_with(PREFIX) && !standing.contains(r))
        .cloned()
        .collect();
    if !ended.is_empty() {
        effects.push(Alarm::Clear { references: ended }.effect(now_ms));
    }
    effects
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            stall_secs: values.positive::<i64>(STALL_MINS)? * 60,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let now_s = (input.now_ms / 1000) as i64;
        let mut decision = Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        match heard(input.event, REPO_BRANCHES) {
            Heard::Wake => {
                if let Some(rows) = input.facts.ok().and_then(|f| rows_of(f).ok()) {
                    decision.next_wake_ms = next_old_ms(&rows, now_s, input.config);
                    let ids = old(&rows, now_s, input.config)
                        .into_iter()
                        .map(|(id, _)| id)
                        .collect();
                    decision.effects = vec![read(REPO_BRANCHES, &BranchesAsk { ids })];
                }
            }
            Heard::Read { body: Ok(body), .. } => {
                if let (Some(rows), Ok(seen)) = (
                    input.facts.ok().and_then(|f| rows_of(f).ok()),
                    serde_json::from_str::<BranchesSeen>(body),
                ) {
                    decision.effects = pass(input.config, &rows, &seen, now_s, input.now_ms);
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::{Found, ALARM};
    use decider::{Asked, Event, Outcome};

    const NOW_S: i64 = 1_000_000;

    fn cfg(mins: i64) -> Config {
        Config {
            stall_secs: mins * 60,
        }
    }

    fn facts(rows: &[(&str, i64)]) -> Facts {
        let rows: Vec<String> = rows
            .iter()
            .map(|(id, mins)| {
                format!(
                    r#"{{"bead_id":"{id}","tip":"t","since":{}}}"#,
                    NOW_S - mins * 60
                )
            })
            .collect();
        let mut f = Facts::default();
        f.reads
            .insert(CERTIFIED.into(), format!("[{}]", rows.join(",")));
        f
    }

    fn found(id: &str, repo: Option<&str>, pr: bool) -> Found {
        Found {
            id: id.into(),
            repo: repo.map(String::from),
            pr,
        }
    }

    fn answered(found: Vec<Found>, noted: &[&str]) -> Event {
        Event::Answered {
            asked: Asked {
                name: REPO_BRANCHES.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(
                serde_json::to_string(&BranchesSeen {
                    found,
                    noted: noted.iter().map(|s| s.to_string()).collect(),
                })
                .unwrap(),
            ),
        }
    }

    fn turn(config: &Config, facts: &Facts, event: &Event) -> Decision<()> {
        Decide::default().decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(facts),
            delivered: &[],
            carried: &(),
            config,
        })
    }

    fn alarms(d: &Decision<()>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(tsf9d5y)]
    #[test]
    fn a_wake_asks_the_source_about_the_rows_older_than_the_window_only() {
        let d = turn(
            &cfg(60),
            &facts(&[("sp-old", 30), ("sp-new", 29)]),
            &Event::Woke,
        );
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let asked: BranchesAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(
            (p.name.as_str(), asked.ids),
            (REPO_BRANCHES, vec!["sp-old".to_string()])
        );
    }

    #[test_id(tu189qs)]
    #[test]
    fn a_window_over_half_an_hour_is_cut_to_it_and_a_shorter_one_stands() {
        assert_eq!(
            old(&rows(&[("a", 30), ("b", 29)]), NOW_S, &cfg(600)).len(),
            1
        );
        assert_eq!(old(&rows(&[("a", 10), ("b", 9)]), NOW_S, &cfg(10)).len(), 1);
    }

    fn rows(rows: &[(&str, i64)]) -> Vec<Certified> {
        certified(&facts(rows).reads[CERTIFIED]).unwrap()
    }

    #[test_id(tcw4wj5)]
    #[test]
    fn a_bead_certified_at_the_window_in_a_pr_repo_files_one_incident_and_one_just_under_it_none() {
        let seen = answered(vec![found("sp-a", Some("spira"), true)], &[]);
        let at = turn(&cfg(60), &facts(&[("sp-a", 30)]), &seen);
        let [raised] = &alarms(&at)[..] else {
            panic!("{:?}", at.effects)
        };
        assert_eq!(
            raised["raise"]["reference"],
            "incident:pr-stall-unopened:spira:sp-a"
        );
        assert_eq!(raised["raise"]["priority"], 1);
        assert!(raised["raise"]["body"]
            .as_str()
            .unwrap()
            .contains("CERTIFIED for 30 minutes"));
        let under = turn(&cfg(60), &facts(&[("sp-a", 29)]), &seen);
        assert!(under.effects.is_empty(), "{:?}", under.effects);
    }

    #[test_id(tg0h2gc)]
    #[test]
    fn a_bead_in_a_push_repo_or_with_no_branch_anywhere_files_nothing() {
        let seen = answered(
            vec![
                found("sp-a", Some("plain"), false),
                found("sp-b", None, false),
            ],
            &[],
        );
        let d = turn(&cfg(60), &facts(&[("sp-a", 90), ("sp-b", 90)]), &seen);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tcwxtre)]
    #[test]
    fn the_incident_of_a_bead_that_opened_its_request_or_left_the_queue_is_cleared_and_a_standing_one_is_not(
    ) {
        let noted = [
            "incident:pr-stall-unopened:spira:sp-a",
            "incident:pr-stall-unopened:spira:sp-gone",
            "incident:other",
        ];
        let seen = answered(vec![found("sp-a", Some("spira"), true)], &noted);
        let d = turn(&cfg(60), &facts(&[("sp-a", 40)]), &seen);
        let all = alarms(&d);
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[1],
            serde_json::json!({"clear": {"references": ["incident:pr-stall-unopened:spira:sp-gone"]}})
        );
    }

    #[test_id(tgqpze2)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing() {
        let down = Event::Answered {
            asked: Asked {
                name: REPO_BRANCHES.into(),
                input: String::new(),
            },
            outcome: Outcome::TimedOut {
                lost_at_restart: false,
            },
        };
        let d = turn(&cfg(60), &facts(&[("sp-a", 90)]), &down);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tupq139)]
    #[test]
    fn rows_the_store_could_not_give_ask_nothing_and_raise_nothing() {
        let blind = |event: &Event| {
            Decide::default().decide(&Input {
                event,
                now_ms: 0,
                facts: Err("the store is down"),
                delivered: &[],
                carried: &(),
                config: &cfg(60),
            })
        };
        assert!(blind(&Event::Woke).effects.is_empty());
        assert!(
            blind(&answered(vec![], &["incident:pr-stall-unopened:r:x"]))
                .effects
                .is_empty()
        );
    }

    #[test_id(t9hhaa3)]
    #[test]
    fn the_declared_key_is_read_in_minutes_and_a_zero_is_refused_by_name() {
        assert_eq!(
            Decide::configure(&Values::of([(STALL_MINS, "60")])).unwrap(),
            cfg(60)
        );
        assert!(Decide::configure(&Values::of([(STALL_MINS, "0")]))
            .unwrap_err()
            .contains(STALL_MINS));
    }
}
