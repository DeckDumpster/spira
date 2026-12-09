//! BRAIN DIRTY: a path under the wiki checkout left uncommitted past the age limit, held on
//! `watch/brain-dirty/all`. The checkout's paths and their ages arrive as the `wiki.dirty` fact.

use conditions::{resend, settle, Change, Published};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Root, Row, Values, Watch, Wiki, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "brain-dirty";
const INTERVAL_SECS: &str = "SPIRA_RUNTIME_BRAIN_DIRTY_SECS";
const AGE_SECS: &str = "SPIRA_BRAIN_DIRTY_AGE";
const NOT_REPO: &str = "notrepo";
const SUBJECT: &str = "all";
const LINE_BYTES: usize = 1024;
/// What a row's conditions may weigh: the carry holds each line twice, in `held` and joined in
/// `published`, and is one row of the store's 65,535-byte column.
const HELD_BYTES: usize = 16 * 1024;

/// The declared keys' values, read once: how often to look and how long a path may stay dirty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub age_secs: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// One condition held, with the line it was first said with: a line rebuilt each pass would move
/// with its age, and the published value with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub subject: String,
    pub line: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Held {
    pub held: Vec<Standing>,
    pub published: Published,
}

/// Carried between turns: what is held, and what is on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Held,
}

/// Every finding of the snapshot, by the id its condition is held under.
fn found(cfg: &Config, wiki: &Wiki, now: u64) -> Vec<(String, String)> {
    let mut out = vec![];
    if wiki.not_repo {
        out.push((NOT_REPO.into(), format!("BRAIN DIRTY: SPIRA_WIKI ({}) is not a git repository; nothing it holds can be committed", wiki.wiki)));
    }
    for (path, mtime) in &wiki.dirty {
        let age = now.saturating_sub(*mtime);
        if age > cfg.age_secs {
            out.push((format!("{path}@{mtime}"), format!("BRAIN DIRTY: {path} has been uncommitted for {} min; commit it by explicit path (git -C {} add -- {path})", age / 60, wiki.wiki)));
        }
    }
    out
}

/// When the first dirty path not yet over the limit crosses it, epoch milliseconds.
fn crossing(cfg: &Config, wiki: &Wiki, now: u64) -> Option<u64> {
    wiki.dirty
        .iter()
        .filter(|(_, mtime)| now.saturating_sub(*mtime) <= cfg.age_secs)
        .map(|(_, mtime)| (mtime + cfg.age_secs + 1) * 1000)
        .min()
}

fn cut(line: &mut String) {
    if line.len() > LINE_BYTES {
        let end = (0..=LINE_BYTES)
            .rev()
            .find(|i| line.is_char_boundary(*i))
            .unwrap_or(0);
        line.truncate(end);
        line.push('…');
    }
}

/// `held` inside [`HELD_BYTES`]: long lines are cut, and the conditions past the bound become a
/// last one counting them.
fn bounded(held: Vec<Standing>) -> Vec<Standing> {
    let (mut kept, mut over, mut spent) = (vec![], 0usize, 0usize);
    for mut c in held {
        cut(&mut c.line);
        let cost = c.id.len() + 2 * (c.subject.len() + c.line.len()) + 128;
        if over == 0 && spent + cost <= HELD_BYTES {
            spent += cost;
            kept.push(c);
        } else {
            over += 1;
        }
    }
    if over > 0 {
        kept.push(Standing {
            id: format!("more/{over}"),
            subject: SUBJECT.into(),
            line: format!("and {over} more"),
        });
    }
    kept
}

impl Decide {
    fn pass(
        &self,
        config: &Config,
        carry: &Carry,
        wiki: &Wiki,
        now_ms: u64,
    ) -> (Carry, Option<Change>) {
        let held = bounded(
            found(config, wiki, now_ms / 1000)
                .into_iter()
                .map(|(id, line)| {
                    carry
                        .watch
                        .held
                        .iter()
                        .find(|h| h.id == id)
                        .cloned()
                        .unwrap_or(Standing {
                            id,
                            subject: SUBJECT.into(),
                            line,
                        })
                })
                .collect(),
        );
        let joined = held
            .iter()
            .map(|c| c.line.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let lines = (!held.is_empty())
            .then(|| (SUBJECT.to_string(), joined))
            .into_iter()
            .collect();
        let (published, change) = settle(NAME, &carry.watch.published, lines, now_ms);
        (
            Carry {
                watch: Held { held, published },
            },
            change,
        )
    }

    fn lost_publish(&self, asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("watch")];

    const WATCHES: &'static [Watch] = &[
        Watch::Tree(Root::Wiki),
        Watch::File(Root::Wiki, ".git/HEAD"),
        Watch::File(Root::Wiki, ".git/index"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_SECS)? * 1000,
            age_secs: values.positive(AGE_SECS)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::WikiDirty]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let next_wake = input.now_ms + input.config.interval_ms;
        let read = |asked: &Asked| asked.name != PUBLISH;
        let (carry, change, next_wake_ms) = match (input.event, input.facts) {
            (
                Event::Woke,
                Ok(Facts {
                    wiki: Some(wiki), ..
                }),
            ) => {
                let (carry, change) = self.pass(input.config, input.carried, wiki, input.now_ms);
                let wake = crossing(input.config, wiki, input.now_ms / 1000)
                    .map_or(next_wake, |at| at.min(next_wake));
                (carry, change, Some(wake))
            }
            (
                Event::Answered {
                    asked,
                    outcome:
                        Outcome::TimedOut {
                            lost_at_restart: true,
                        },
                },
                _,
            ) if asked.name == PUBLISH => (
                input.carried.clone(),
                self.lost_publish(asked, input.carried),
                None,
            ),
            (Event::Answered { asked, .. }, _) if read(asked) => {
                (input.carried.clone(), None, Some(next_wake))
            }
            (Event::Answered { .. } | Event::Heard { .. }, _) => (input.carried.clone(), None, None),
            (Event::Woke, _) => (input.carried.clone(), None, Some(next_wake)),
        };
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL_MS: u64 = 60_000;

    fn cfg() -> Config {
        Config {
            interval_ms: INTERVAL_MS,
            age_secs: 600,
        }
    }

    fn wiki(not_repo: bool, dirty: &[(&str, u64)]) -> Wiki {
        Wiki {
            wiki: "wiki".into(),
            not_repo,
            dirty: dirty.iter().map(|(p, m)| (p.to_string(), *m)).collect(),
        }
    }

    fn turn(wiki: Wiki, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&Facts {
                wiki: Some(wiki),
                ..Default::default()
            }),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn published(d: &Decision<Carry>) -> Vec<String> {
        d.effects
            .iter()
            .flat_map(|e| match e {
                Effect::Publish(c) => c.set.values().map(|v| v.text.clone()).collect(),
                _ => vec![],
            })
            .collect()
    }

    #[test_id(tnf9j45)]
    #[test]
    fn a_path_older_than_the_limit_is_held_and_a_younger_one_is_not() {
        let d = turn(
            wiki(false, &[("old.md", 0), ("new.md", 1190)]),
            &Carry::default(),
            1_200_000,
        );
        let said = published(&d);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("old.md") && !said[0].contains("new.md"));
        assert!(d
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Publish(c) if c.prefix == "watch/brain-dirty" && c.set.contains_key("all"))));
    }

    #[test_id(tjnbkst)]
    #[test]
    fn a_wiki_git_does_not_own_is_held_as_not_a_repository() {
        let d = turn(wiki(true, &[]), &Carry::default(), 1_000);
        assert!(published(&d)[0].contains("not a git repository"));
    }

    #[test_id(twrjpwo)]
    #[test]
    fn a_clean_wiki_publishes_nothing() {
        let d = turn(Wiki::default(), &Carry::default(), 1_000);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(1_000 + INTERVAL_MS));
    }

    #[test_id(tvoosg7)]
    #[test]
    fn the_first_path_still_under_the_limit_wakes_the_row_when_it_crosses() {
        let w = wiki(false, &[("a", 100), ("b", 50)]);
        assert_eq!(crossing(&cfg(), &w, 120), Some((50 + 600 + 1) * 1000));
        assert_eq!(crossing(&cfg(), &w, 10_000), None);
        let d = turn(w, &Carry::default(), 120_000);
        assert_eq!(d.next_wake_ms, Some(120_000 + INTERVAL_MS));
        let d = turn(wiki(false, &[("b", 50)]), &Carry::default(), 600_000);
        assert_eq!(d.next_wake_ms, Some(651_000));
    }

    #[test_id(ts0crj3)]
    #[test]
    fn a_held_path_keeps_the_line_it_was_first_held_with_and_is_cleared_when_committed() {
        let w = wiki(false, &[("old.md", 0)]);
        let first = turn(w.clone(), &Carry::default(), 1_200_000);
        let again = turn(w, &first.carry, 1_800_000);
        assert!(again.effects.is_empty(), "its age does not republish it");
        let clean = turn(Wiki::default(), &again.carry, 1_860_000);
        assert!(matches!(&clean.effects[..], [Effect::Publish(c)] if c.clear == ["all"]));
    }

    #[test_id(thgc3hi)]
    #[test]
    fn a_read_that_failed_changes_nothing_and_is_asked_again_at_the_next_interval() {
        let read = Asked {
            name: "source-disk.wiki.dirty".into(),
            input: String::new(),
        };
        for outcome in [
            Outcome::Failed("source-disk exited with status 1".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            let d = Decide.decide(&Input {
                event: &Event::Answered {
                    asked: read.clone(),
                    outcome,
                },
                now_ms: 5_000,
                facts: Err("source-disk exited with status 1"),
                delivered: &[],
                carried: &Carry::default(),
                config: &cfg(),
            });
            assert!(d.effects.is_empty());
            assert_eq!(d.next_wake_ms, Some(5_000 + INTERVAL_MS));
        }
    }

    #[test_id(t2hfrdb)]
    #[test]
    fn a_publish_lost_at_restart_is_said_again() {
        let first = turn(wiki(false, &[("old.md", 0)]), &Carry::default(), 1_200_000);
        let [Effect::Publish(lost)] = &first.effects[..] else {
            panic!("one publish");
        };
        let d = Decide.decide(&Input {
            event: &Event::Answered {
                asked: Asked {
                    name: PUBLISH.into(),
                    input: serde_json::to_string(lost).unwrap(),
                },
                outcome: Outcome::TimedOut {
                    lost_at_restart: true,
                },
            },
            now_ms: 1_300_000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &first.carry,
            config: &cfg(),
        });
        assert_eq!(d.effects.len(), 1);
    }
}
