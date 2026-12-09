//! The unpublished-backlog alarm for queue.local repos. Each tick asks the world, per repo, how
//! many commits the forge has not seen and when the first of them arrived; the decision
//! over that and the last state each repo was in is `decide`, which does no IO. Only a crossing
//! is announced, in either direction, and a tick that cannot measure says so once.
//! Topic: a condition, retained on `watch/publish-backlog/<repo>` while the repo is over or blind.

use std::collections::BTreeMap;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::carried;
use task_kernel::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.publish-backlog";
pub const TICK: EventKindTag = "publish-backlog.tick";
pub const RECHECK: EventKindTag = "publish-backlog.recheck";
pub const STATE: EventKindTag = "publish-backlog.state";
pub const OBSERVE: &str = "publish-backlog.observe";
pub const NAME: &str = "publish-backlog";

const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "standing",
        drop: &[],
    },
    Part::Map {
        name: "doubt",
        drop: &[],
    },
    Part::Field("watch"),
];

const DEADLINE_MS: u64 = 60_000;
const PUBLISH_CYCLE_SECS: u64 = task_kernel::shape::PUBLISH_CADENCE_MS / 1000;
pub const REPO_MAP_KEY: &str = "_repo_map";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishBacklog {
    pub interval_ms: u64,
    pub recheck_ms: u64,
    pub max_count: u64,
    pub max_age_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Read {
    Blind(String),
    /// `arrival` is when the oldest unpublished commit reached the landing ref; absent when nothing is unpublished.
    /// `forge_tip_age_secs` is set only when `spira-lc unpublished` marked its forge tip stale; the count was taken against that older tip.
    Measured {
        count: u64,
        arrival: Option<u64>,
        #[serde(default)]
        forge_tip_age_secs: Option<u64>,
    },
}

/// One entry per queue.local repo, or per reason the map itself could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: Vec<(String, Read)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Standing {
    Ok,
    Over,
    Blind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub standing: BTreeMap<String, Standing>,
    #[serde(default)]
    pub doubt: BTreeMap<String, u64>,
    #[serde(default)]
    pub watch: Watched,
}

/// What the topics hold after the pass that left `next`: each repo standing over or blind, with
/// the line of the crossing that put it there (`say`).
fn standing(
    next: &Carry,
    watch: &Watched,
    snap: &Snapshot,
    say: &[String],
) -> Vec<watch_topics::Standing> {
    let held = snap.repos.iter().filter_map(|(name, _)| {
        let (word, fallback) = match next.standing.get(name)? {
            Standing::Over => ("OVER", "the publish queue is falling behind"),
            Standing::Blind => ("BLIND", "the backlog watcher cannot measure"),
            Standing::Ok => return None,
        };
        let head = format!("{word} {name}: ");
        let subject = if name == REPO_MAP_KEY { "all" } else { name };
        Some(watch.kept(&format!("{word}/{name}"), subject, || {
            say.iter()
                .find(|l| l.starts_with(&head))
                .cloned()
                .unwrap_or_else(|| format!("{head}{fallback}"))
        }))
    });
    let mut held: Vec<_> = held.collect();
    if snap.repos.iter().any(|(n, _)| n == REPO_MAP_KEY) {
        // The map could not be read, so no repo was measured and none of their conditions ended.
        held.extend(
            watch
                .held
                .iter()
                .filter(|h| h.subject != "all" && !snap.repos.iter().any(|(n, _)| *n == h.subject))
                .cloned(),
        );
    }
    held
}

impl PublishBacklog {
    pub fn decide(&self, carry: &Carry, snap: &Snapshot, now: u64) -> (Carry, Vec<String>) {
        let mut c = carry.clone();
        let mut say = vec![];
        for (name, read) in &snap.repos {
            let prev = c.standing.get(name).copied().unwrap_or(Standing::Ok);
            let (count, arrival, stale) = match read {
                Read::Blind(why) => {
                    if prev != Standing::Blind {
                        if c.doubt.remove(name).is_none() {
                            c.doubt.insert(name.clone(), now);
                        } else {
                            say.push(format!(
                                "BLIND {name}: the backlog watcher cannot measure — {why}"
                            ));
                            c.standing.insert(name.clone(), Standing::Blind);
                        }
                    }
                    continue;
                }
                Read::Measured {
                    count,
                    arrival,
                    forge_tip_age_secs,
                } => (*count, *arrival, *forge_tip_age_secs),
            };
            c.doubt.remove(name);
            if prev == Standing::Blind {
                c.standing.remove(name);
            }
            let tip = stale.map_or(String::new(), |a| {
                format!("; measured against a forge tip {a}s old")
            });
            let age = arrival.map_or(0, |t| now.saturating_sub(t));
            let over =
                age > self.max_age_secs || (count > self.max_count && age > PUBLISH_CYCLE_SECS);
            let was_over = prev == Standing::Over;
            if over && !was_over {
                say.push(format!("OVER {name}: {count} unpublished commit(s), oldest {age}s old (threshold {} commits older than {}s / {}s) — the publish queue is falling behind{tip}", self.max_count, PUBLISH_CYCLE_SECS, self.max_age_secs));
            }
            c.standing.insert(
                name.clone(),
                if over { Standing::Over } else { Standing::Ok },
            );
        }
        c.doubt
            .retain(|name, _| snap.repos.iter().any(|(n, _)| n == name));
        (c, say)
    }

    /// When the first repo not yet over a threshold crosses one, epoch milliseconds.
    fn crossing(&self, next: &Carry, snap: &Snapshot, now: u64) -> Option<u64> {
        snap.repos
            .iter()
            .filter(|(name, _)| next.standing.get(name) != Some(&Standing::Over))
            .filter_map(|(_, read)| match read {
                Read::Measured {
                    count,
                    arrival: Some(at),
                    ..
                } => Some((*at, *count)),
                _ => None,
            })
            .flat_map(|(at, count)| {
                [
                    Some(at + self.max_age_secs + 1),
                    (count > self.max_count).then_some(at + PUBLISH_CYCLE_SECS + 1),
                ]
                .into_iter()
                .flatten()
            })
            .filter(|t| *t > now)
            .min()
            .map(|t| t * 1000)
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("publish-backlog/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn carry(view: &Projection, stream: &StreamKey) -> Carry {
        carried(view, stream, STATE)
    }
}

impl Handler for PublishBacklog {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, RECHECK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    Self::carry(view, &ev.stream).watch.input(NAME),
                    DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == RECHECK {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                Self::carry(view, &ev.stream).watch.input(NAME),
                DEADLINE_MS,
            ))];
        }
        if let Some(again) =
            watch_topics::again(view, ev, &Self::carry(view, &ev.stream).watch.published)
        {
            return vec![Command::Effect(again)];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !super::answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let now = ev.at / 1000;
        let carry = Self::carry(view, &ev.stream);
        let (mut next, say) = self.decide(&carry, &snap, now);
        let held = standing(&next, &carry.watch, &snap, &say);
        let change = next.watch.pass(NAME, held, ev.at);
        ctx.event().set("publish_backlog.said", say.len() as u64);
        let mut cmds = vec![Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(&next).unwrap_or_default(),
        ))];
        if next.doubt.keys().any(|r| !carry.doubt.contains_key(r)) {
            cmds.push(Command::Timer {
                at: ev.at + self.recheck_ms,
                kind: EventKind::new(RECHECK, ""),
            });
        }
        cmds.extend(change.map(Command::Effect));
        cmds.extend(
            self.crossing(&next, &snap, now)
                .map(|at| Command::Due { at }),
        );
        cmds
    }
}
