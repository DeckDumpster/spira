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
use crate::watch_topics::{self, Watched};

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
const PUBLISH_CYCLE_SECS: u64 = crate::tasks::a::publish::CADENCE_MS / 1000;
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

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn watcher() -> PublishBacklog {
        PublishBacklog {
            interval_ms: 1,
            recheck_ms: 1,
            max_count: 50,
            max_age_secs: 10_800,
        }
    }

    fn snap(r: Read) -> Snapshot {
        Snapshot {
            repos: vec![("r".into(), r)],
        }
    }

    fn measured(count: u64, age: u64) -> Read {
        Read::Measured {
            count,
            arrival: (count > 0).then_some(NOW - age),
            forge_tip_age_secs: None,
        }
    }

    #[test_id(t1rmtv6)]
    #[test]
    fn under_both_thresholds_is_silent_and_a_crossing_is_announced_once_each_way() {
        let w = watcher();
        let (c, say) = w.decide(&Carry::default(), &snap(measured(50, 10_800)), NOW);
        assert!(say.is_empty(), "the thresholds are exclusive: {say:?}");
        let (c, say) = w.decide(&c, &snap(measured(51, 1_801)), NOW);
        assert_eq!(say, ["OVER r: 51 unpublished commit(s), oldest 1801s old (threshold 50 commits older than 1800s / 10800s) — the publish queue is falling behind"]);
        let (c, say) = w.decide(&c, &snap(measured(60, 9_000)), NOW);
        assert!(
            say.is_empty(),
            "a backlog that stays over is not a siren: {say:?}"
        );
        let (c, say) = w.decide(&c, &snap(measured(3, 20)), NOW);
        assert!(say.is_empty(), "{say:?}");
        assert_eq!(c.standing["r"], Standing::Ok);
        assert!(w.decide(&c, &snap(measured(3, 20)), NOW).1.is_empty());
    }

    #[test_id(t0yfpio)]
    #[test]
    fn a_large_burst_younger_than_one_publish_cycle_is_silent() {
        let (_, say) = watcher().decide(&Carry::default(), &snap(measured(54, 49)), NOW);
        assert!(say.is_empty(), "{say:?}");
    }

    #[test_id(tsy55e9)]
    #[test]
    fn the_count_arm_needs_the_oldest_commit_strictly_older_than_one_publish_cycle() {
        let w = watcher();
        assert_eq!(
            w.decide(&Carry::default(), &snap(measured(51, 1_801)), NOW)
                .1
                .len(),
            1
        );
        assert!(w
            .decide(&Carry::default(), &snap(measured(51, 1_800)), NOW)
            .1
            .is_empty());
    }

    #[test_id(tflsg36)]
    #[test]
    fn age_alone_crosses() {
        let (_, say) = watcher().decide(&Carry::default(), &snap(measured(1, 10_801)), NOW);
        assert_eq!(say.len(), 1);
        assert!(
            say[0].starts_with("OVER r: 1 unpublished commit(s), oldest 10801s old"),
            "{say:?}"
        );
    }

    #[test_id(t2u27r9)]
    #[test]
    fn a_repo_that_cannot_be_measured_is_blind_once_and_forgets_it_was_over() {
        let w = watcher();
        let (c, _) = w.decide(&Carry::default(), &snap(measured(99, 1_801)), NOW);
        let (c, say) = w.decide(&c, &snap(Read::Blind("no reflog".into())), NOW);
        assert!(say.is_empty(), "one failed read only doubts: {say:?}");
        let (c, say) = w.decide(&c, &snap(Read::Blind("no reflog".into())), NOW);
        assert_eq!(
            say,
            ["BLIND r: the backlog watcher cannot measure — no reflog"]
        );
        assert!(w
            .decide(&c, &snap(Read::Blind("no reflog".into())), NOW)
            .1
            .is_empty());
        let (_, say) = w.decide(&c, &snap(measured(99, 1_801)), NOW);
        assert_eq!(say.len(), 1, "{say:?}");
        assert!(
            say[0].starts_with("OVER r:"),
            "blindness resets the standing: {say:?}"
        );
    }

    #[test_id(ttu2rf3)]
    #[test]
    fn a_read_that_fails_once_keeps_the_standing_it_had_and_says_nothing() {
        let w = watcher();
        let blind = || snap(Read::Blind("deadline".into()));
        let (c, _) = w.decide(&Carry::default(), &snap(measured(99, 1_801)), NOW);
        let (c, say) = w.decide(&c, &blind(), NOW + 1);
        assert!(say.is_empty(), "{say:?}");
        assert_eq!(c.standing["r"], Standing::Over);
        let (c, say) = w.decide(&c, &snap(measured(99, 1_802)), NOW + 2);
        assert!(say.is_empty(), "no second OVER: {say:?}");
        assert!(c.doubt.is_empty());
    }

    #[test_id(t3c47wu)]
    #[test]
    fn a_doubt_does_not_outlive_the_repo_leaving_the_snapshot() {
        let w = watcher();
        let blind = || snap(Read::Blind("deadline".into()));
        let (c, _) = w.decide(&Carry::default(), &blind(), NOW);
        let (c, _) = w.decide(&c, &Snapshot::default(), NOW + 1);
        assert!(c.doubt.is_empty());
        let (_, say) = w.decide(&c, &blind(), NOW + 2);
        assert!(say.is_empty(), "{say:?}");
    }

    #[test_id(tc28mis)]
    #[test]
    fn a_stale_forge_tip_is_named_with_its_age_in_the_line_it_qualifies() {
        let w = watcher();
        let stale = Read::Measured {
            count: 51,
            arrival: Some(NOW - 1_801),
            forge_tip_age_secs: Some(777),
        };
        let (_, say) = w.decide(&Carry::default(), &snap(stale), NOW);
        assert_eq!(say.len(), 1);
        assert!(
            say[0].ends_with("falling behind; measured against a forge tip 777s old"),
            "{say:?}"
        );
    }

    #[test_id(tc7hjyl)]
    #[test]
    fn a_repo_over_its_backlog_publishes_the_condition_on_its_topic() {
        let w = watcher();
        let arrival = Some(0);
        let world = serde_json::to_string(&snap(Read::Measured {
            count: 99,
            arrival,
            forge_tip_age_secs: None,
        }))
        .unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, w.registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(world.clone()));
        rig.clock.advance_to(NOW * 1000);
        let (_, stream, kind) = PublishBacklog::boot();
        rig.tick(stream, kind).unwrap();
        let first = watch_topics::asked(&rig).remove(0);
        assert_eq!(
            (
                first.prefix.as_str(),
                first.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["r"])
        );
        assert!(
            first.set["r"]
                .text
                .starts_with("OVER r: 99 unpublished commit(s)"),
            "{first:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, &first);
    }

    #[test_id(tmgqg25)]
    #[test]
    fn an_unreadable_repo_map_ends_no_repos_condition() {
        let next = Carry {
            standing: BTreeMap::from([("r".to_string(), Standing::Over)]),
            ..Carry::default()
        };
        let mut watch = Watched::default();
        let held = standing(
            &next,
            &watch,
            &snap(measured(99, 1_801)),
            &["OVER r: first".to_string()],
        );
        watch.pass(NAME, held, 1);
        let unmapped = Snapshot {
            repos: vec![(REPO_MAP_KEY.to_string(), Read::Blind("gone".into()))],
        };
        assert_eq!(standing(&next, &watch, &unmapped, &[]), watch.held);
        assert_eq!(
            standing(&next, &watch, &Snapshot::default(), &[]),
            vec![],
            "a repo that left the map is gone"
        );
    }

    #[test_id(tkjqsg3)]
    #[test]
    fn a_backlog_under_the_age_is_looked_at_again_when_it_crosses_and_not_before() {
        let world = serde_json::to_string(&snap(Read::Measured {
            count: 1,
            arrival: Some(0),
            forge_tip_age_secs: None,
        }))
        .unwrap();
        let mut rig = crate::watchers::due_rig(watcher().registration(), 1)
            .double(OBSERVE, move |_| Ok(world.clone()));
        let (_, stream, kind) = PublishBacklog::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(10_800_000).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 1);
        rig.advance(1000).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 2);
    }
}
