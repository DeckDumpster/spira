//! The unpublished-backlog alarm for queue.local repos. Each tick asks the world, per repo, how
//! many commits the forge has not seen and when the first of them arrived; the decision
//! over that and the last state each repo was in is `decide`, which does no IO. Only a crossing
//! is announced, in either direction, and a tick that cannot measure says so once.
//! Topic: a condition, retained on `watch/publish-backlog/<repo>` while the repo is over or blind.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn publish_backlog_snapshot(&self) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs;

    fn cfg() -> PublishBacklog {
        PublishBacklog {
            interval_ms: 60_000,
            recheck_ms: 5_000,
            max_count: 3,
            max_age_secs: 1_000,
        }
    }

    fn measured(count: u64, arrival: Option<u64>) -> Read {
        Read::Measured {
            count,
            arrival,
            forge_tip_age_secs: None,
        }
    }

    fn snap(name: &str, read: Read) -> Snapshot {
        Snapshot {
            repos: vec![(name.into(), read)],
        }
    }

    fn blind(why: &str) -> Read {
        Read::Blind(why.into())
    }

    #[test_id(t6r8ubz)]
    #[test]
    fn a_backlog_older_than_the_age_limit_is_over_and_said_once() {
        let s = snap("r", measured(1, Some(0)));
        let (c, say) = cfg().decide(&Carry::default(), &s, 1_001);
        assert_eq!(c.standing["r"], Standing::Over);
        assert_eq!(say.len(), 1);
        assert!(say[0].starts_with("OVER r: 1 unpublished"));
        let (c, say) = cfg().decide(&c, &s, 1_100);
        assert_eq!((c.standing["r"], say.len()), (Standing::Over, 0));
    }

    #[test_id(ta6c1cl)]
    #[test]
    fn a_long_queue_is_over_only_once_older_than_a_publish_cycle() {
        let s = snap("r", measured(9, Some(0)));
        let cfg = PublishBacklog {
            max_age_secs: PUBLISH_CYCLE_SECS * 10,
            ..cfg()
        };
        let (c, _) = cfg.decide(&Carry::default(), &s, PUBLISH_CYCLE_SECS);
        assert_eq!(c.standing["r"], Standing::Ok);
        let (c, _) = cfg.decide(&Carry::default(), &s, PUBLISH_CYCLE_SECS + 1);
        assert_eq!(c.standing["r"], Standing::Over);
    }

    #[test_id(tshrjaw)]
    #[test]
    fn a_young_short_backlog_stays_ok_and_says_nothing() {
        let (c, say) = cfg().decide(&Carry::default(), &snap("r", measured(2, Some(90))), 100);
        assert_eq!((c.standing["r"], say.len()), (Standing::Ok, 0));
    }

    #[test_id(tx3b5b2)]
    #[test]
    fn nothing_unpublished_clears_an_over_repo() {
        let mut carry = Carry::default();
        carry.standing.insert("r".into(), Standing::Over);
        let (c, say) = cfg().decide(&carry, &snap("r", measured(0, None)), 5);
        assert_eq!((c.standing["r"], say.len()), (Standing::Ok, 0));
    }

    #[test_id(tfxk817)]
    #[test]
    fn a_stale_forge_tip_is_named_in_the_line() {
        let read = Read::Measured {
            count: 1,
            arrival: Some(0),
            forge_tip_age_secs: Some(77),
        };
        let (_, say) = cfg().decide(&Carry::default(), &snap("r", read), 2_000);
        assert!(say[0].ends_with("measured against a forge tip 77s old"));
    }

    #[test_id(tbtxrwn)]
    #[test]
    fn one_blind_read_is_only_doubted_and_a_second_makes_it_blind() {
        let s = snap("r", blind("git failed"));
        let (c, say) = cfg().decide(&Carry::default(), &s, 10);
        assert_eq!((c.doubt.get("r"), say.len()), (Some(&10), 0));
        assert!(!c.standing.contains_key("r"));
        let (c, say) = cfg().decide(&c, &s, 20);
        assert_eq!(c.standing["r"], Standing::Blind);
        assert!(c.doubt.is_empty());
        assert!(say[0].starts_with("BLIND r:") && say[0].ends_with("git failed"));
        let (_, say) = cfg().decide(&c, &s, 30);
        assert!(say.is_empty());
    }

    #[test_id(t6mhlph)]
    #[test]
    fn a_measurement_after_doubt_forgets_the_doubt() {
        let (c, _) = cfg().decide(&Carry::default(), &snap("r", blind("x")), 1);
        let (c, _) = cfg().decide(&c, &snap("r", measured(0, None)), 2);
        assert!(c.doubt.is_empty());
    }

    #[test_id(tbfgd16)]
    #[test]
    fn a_blind_repo_that_is_measured_again_leaves_blind() {
        let mut carry = Carry::default();
        carry.standing.insert("r".into(), Standing::Blind);
        let (c, _) = cfg().decide(&carry, &snap("r", measured(0, None)), 2);
        assert_eq!(c.standing["r"], Standing::Ok);
    }

    #[test_id(tp9duq4)]
    #[test]
    fn a_repo_missing_from_the_snapshot_loses_its_doubt() {
        let mut carry = Carry::default();
        carry.doubt.insert("gone".into(), 1);
        let (c, _) = cfg().decide(&carry, &snap("r", measured(0, None)), 2);
        assert!(c.doubt.is_empty());
    }

    #[test_id(thn9vdv)]
    #[test]
    fn the_crossing_is_the_earliest_future_threshold_of_a_repo_not_yet_over() {
        let c = PublishBacklog {
            max_age_secs: PUBLISH_CYCLE_SECS * 10,
            ..cfg()
        };
        let s = snap("r", measured(9, Some(100)));
        let at = c.crossing(&Carry::default(), &s, 150).unwrap();
        assert_eq!(at, (100 + PUBLISH_CYCLE_SECS + 1) * 1000);
        let s = snap("r", measured(1, Some(100)));
        assert_eq!(
            c.crossing(&Carry::default(), &s, 150),
            Some((100 + PUBLISH_CYCLE_SECS * 10 + 1) * 1000)
        );
    }

    #[test_id(tkl9r5n)]
    #[test]
    fn no_crossing_for_a_repo_already_over_or_with_no_arrival() {
        let c = cfg();
        let mut carry = Carry::default();
        carry.standing.insert("r".into(), Standing::Over);
        assert_eq!(
            c.crossing(&carry, &snap("r", measured(9, Some(0))), 5),
            None
        );
        assert_eq!(
            c.crossing(&Carry::default(), &snap("r", measured(0, None)), 5),
            None
        );
    }

    #[test_id(tb6en04)]
    #[test]
    fn a_crossing_already_past_is_not_asked_for() {
        let c = cfg();
        let s = snap("r", measured(1, Some(0)));
        assert_eq!(c.crossing(&Carry::default(), &s, 5_000), None);
    }

    #[test_id(tpmssjp)]
    #[test]
    fn the_unreadable_repo_map_keeps_the_conditions_of_repos_it_could_not_measure() {
        let mut watch = Watched::default();
        watch.held.push(watch_topics::Standing {
            id: "OVER/a".into(),
            subject: "a".into(),
            line: "OVER a: x".into(),
        });
        let mut next = Carry::default();
        next.standing.insert(REPO_MAP_KEY.into(), Standing::Blind);
        let s = snap(REPO_MAP_KEY, blind("no map"));
        let held = standing(&next, &watch, &s, &[]);
        let ids: Vec<_> = held.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec![format!("BLIND/{REPO_MAP_KEY}"), "OVER/a".into()]);
        assert_eq!(held[0].subject, "all");
    }

    fn rig(world: Snapshot) -> runtime::taskrig::TaskRig {
        rigs::watching(cfg().registration(), OBSERVE, move || {
            serde_json::to_string(&world).unwrap()
        })
    }

    #[test_id(t5gf8fb)]
    #[test]
    fn a_tick_publishes_an_over_repo_and_asks_for_a_wake_at_no_crossing_once_over() {
        let mut rig = rig(snap("r", measured(1, Some(0))));
        rig.advance(2_000_000).unwrap();
        rigs::tick(&mut rig, STREAM, TICK);
        assert_eq!(rigs::set_subjects(&rig), vec!["r".to_string()]);
        assert!(rigs::publishes(&rig)[0].to_string().contains("OVER r"));
    }

    #[test_id(tnmas3o)]
    #[test]
    fn a_blind_repo_is_rechecked_after_the_recheck_delay_then_published_blind() {
        let mut rig = rig(snap("r", blind("nope")));
        rigs::tick(&mut rig, STREAM, TICK);
        assert!(rigs::publishes(&rig).is_empty());
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        rig.advance(5_000).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 2);
        assert!(rigs::publishes(&rig)[0].to_string().contains("BLIND r"));
    }

    #[test_id(t3vj1e5)]
    #[test]
    fn an_observe_that_failed_or_timed_out_changes_nothing() {
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .timing_out();
        rigs::tick(&mut rig, STREAM, TICK);
        assert!(rigs::publishes(&rig).is_empty());
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(tdsw8xt)]
    #[test]
    fn a_tick_asks_again_a_period_later() {
        let mut rig = rig(Snapshot::default());
        rigs::tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 2);
    }

    #[test_id(tg8u942)]
    #[test]
    fn an_observe_body_that_is_not_a_snapshot_is_ignored() {
        let mut rig = rigs::watching(cfg().registration(), OBSERVE, || "{".into());
        rigs::tick(&mut rig, STREAM, TICK);
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }
}
