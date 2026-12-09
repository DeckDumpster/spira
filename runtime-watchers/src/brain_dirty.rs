//! BRAIN DIRTY: a path under the wiki checkout left uncommitted past the
//! age limit. Each tick asks the world for the wiki's dirty paths with their mtimes; the decision
//! over that and the keys already said is `decide`, which does no IO.
//! Topic: a condition, retained on `watch/brain-dirty/all` while any path is over the limit.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.brain-dirty";
pub const TICK: EventKindTag = "brain-dirty.tick";
pub const STATE: EventKindTag = "brain-dirty.state";
pub const OBSERVE: &str = "brain-dirty.observe";
pub const NAME: &str = "brain-dirty";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 10_000;
const NOT_REPO: &str = "notrepo";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrainDirty {
    pub interval_ms: u64,
    pub age_secs: u64,
}

/// `not_repo` is the wiki setting naming a directory git does not own; `dirty` is (path, mtime
/// seconds) of every changed path that still exists. An unset wiki is an empty snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub wiki: String,
    pub not_repo: bool,
    pub dirty: Vec<(String, u64)>,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

/// The paths of `git status --porcelain -z`: `XY path\0`, with a rename or copy followed by its
/// origin record, which is not a path of its own.
pub fn porcelain_paths(raw: &[u8]) -> Vec<Vec<u8>> {
    let mut recs = raw.split(|b| *b == 0).filter(|r| !r.is_empty());
    let mut paths = vec![];
    while let Some(rec) = recs.next() {
        if rec.len() < 4 {
            continue;
        }
        if matches!(rec[0], b'R' | b'C') {
            recs.next();
        }
        paths.push(rec[3..].to_vec());
    }
    paths
}

/// Everything wrong in a snapshot, each by the key its condition is held under.
fn found(cfg: &BrainDirty, snap: &Snapshot, now: u64) -> Vec<(String, String)> {
    let mut out = vec![];
    if snap.not_repo {
        out.push((NOT_REPO.into(), format!("BRAIN DIRTY: SPIRA_WIKI ({}) is not a git repository; nothing it holds can be committed", snap.wiki)));
    }
    for (path, mtime) in &snap.dirty {
        let age = now.saturating_sub(*mtime);
        if age > cfg.age_secs {
            out.push((format!("{path}@{mtime}"), format!("BRAIN DIRTY: {path} has been uncommitted for {} min; commit it by explicit path (git -C {} add -- {path})", age / 60, snap.wiki)));
        }
    }
    out
}

/// When the first dirty path not yet over the limit crosses it, epoch milliseconds.
fn crossing(cfg: &BrainDirty, snap: &Snapshot, now: u64) -> Option<u64> {
    snap.dirty
        .iter()
        .filter(|(_, mtime)| now.saturating_sub(*mtime) <= cfg.age_secs)
        .map(|(_, mtime)| (mtime + cfg.age_secs + 1) * 1000)
        .min()
}

/// What the topic holds: every finding of the snapshot, each keeping the line it was first held
/// with, so its age does not republish it.
fn standing(cfg: &BrainDirty, watch: &Watched, snap: &Snapshot, now: u64) -> Vec<Standing> {
    found(cfg, snap, now)
        .into_iter()
        .map(|(key, msg)| watch.kept(&key, "all", || msg))
        .collect()
}

impl BrainDirty {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("brain-dirty/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for BrainDirty {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    carried::<Carry>(view, &ev.stream, STATE).watch.input(NAME),
                    DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body)
            .map_err(drop)
            .and_then(|s| {
                if ev.kind.tag == EFFECT_SUCCEEDED {
                    Ok(s)
                } else {
                    Err(())
                }
            })
        else {
            ctx.event().set("brain_dirty.skipped", ev.kind.tag.as_str());
            return vec![];
        };
        let now = ev.at / 1000;
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let mut next = carry.clone();
        let change = next
            .watch
            .pass(NAME, standing(self, &carry.watch, &snap, now), ev.at);
        ctx.event()
            .set("brain_dirty.held", next.watch.held.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds.extend(crossing(self, &snap, now).map(|at| Command::Due { at }));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;

    fn row() -> Registration {
        BrainDirty {
            interval_ms: 60_000,
            age_secs: 600,
        }
        .registration()
    }

    fn world(snap: Snapshot) -> impl Fn() -> String + Send + Sync + 'static {
        move || serde_json::to_string(&snap).unwrap()
    }

    #[test_id(tnf9j45)]
    #[test]
    fn a_path_older_than_the_limit_is_held_and_a_younger_one_is_not() {
        let snap = Snapshot {
            wiki: "wiki".into(),
            not_repo: false,
            dirty: vec![("old.md".into(), 0), ("new.md".into(), 1190)],
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        rig.advance(1_200_000).unwrap();
        tick(&mut rig, STREAM, TICK);
        let subjects = set_subjects(&rig);
        assert_eq!(subjects.len(), 1, "{:?}", publishes(&rig));
        assert!(publishes(&rig)[0].to_string().contains("old.md"));
        assert!(!publishes(&rig)[0].to_string().contains("new.md"));
    }

    #[test_id(tjnbkst)]
    #[test]
    fn a_wiki_git_does_not_own_is_held_as_not_a_repository() {
        let snap = Snapshot {
            wiki: "wiki".into(),
            not_repo: true,
            dirty: vec![],
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0]
            .to_string()
            .contains("not a git repository"));
    }

    #[test_id(twrjpwo)]
    #[test]
    fn a_clean_wiki_publishes_nothing() {
        let mut rig = watching(row(), OBSERVE, world(Snapshot::default()));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tvoosg7)]
    #[test]
    fn the_first_path_still_under_the_limit_wakes_the_row_when_it_crosses() {
        let cfg = BrainDirty {
            interval_ms: 60_000,
            age_secs: 600,
        };
        let snap = Snapshot {
            wiki: "wiki".into(),
            not_repo: false,
            dirty: vec![("a".into(), 100), ("b".into(), 50)],
        };
        assert_eq!(crossing(&cfg, &snap, 120), Some((50 + 600 + 1) * 1000));
        assert_eq!(crossing(&cfg, &snap, 10_000), None);
    }

    #[test_id(tf8t3h2)]
    #[test]
    fn porcelain_rename_records_name_the_new_path_only() {
        let raw = b"R  new\0old\0 M kept\0";
        assert_eq!(
            porcelain_paths(raw),
            vec![b"new".to_vec(), b"kept".to_vec()]
        );
    }
}
