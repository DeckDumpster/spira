//! BRAIN DIRTY: a path under the wiki checkout left uncommitted past the
//! age limit. Each tick asks the world for the wiki's dirty paths with their mtimes; the decision
//! over that and the keys already said is `decide`, which does no IO.
//! Topic: a condition, retained on `watch/brain-dirty/all` while any path is over the limit.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Standing, Watched};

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

    fn cfg() -> BrainDirty {
        BrainDirty {
            interval_ms: 1000,
            age_secs: 1800,
        }
    }

    fn snap(dirty: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            wiki: "w".into(),
            not_repo: false,
            dirty: dirty.iter().map(|(p, m)| (p.to_string(), *m)).collect(),
        }
    }

    #[test_id(t142j5c)]
    #[test]
    fn porcelain_records_yield_paths_and_a_rename_origin_is_not_one() {
        let raw = b" M a b.md\0?? new.md\0R  to.md\0from.md\0C  cp.md\0orig.md\0A  last.md\0";
        let got: Vec<String> = porcelain_paths(raw)
            .into_iter()
            .map(|p| String::from_utf8(p).unwrap())
            .collect();
        assert_eq!(got, ["a b.md", "new.md", "to.md", "cp.md", "last.md"]);
        assert!(porcelain_paths(b"").is_empty());
    }

    fn lines(watch: &Watched, snap: &Snapshot, now: u64) -> Vec<String> {
        standing(&cfg(), watch, snap, now)
            .into_iter()
            .map(|s| s.line)
            .collect()
    }

    #[test_id(t1g2e5g)]
    #[test]
    fn a_stale_path_keeps_its_first_line_until_it_is_edited() {
        let s = snap(&[("old.md", 1000), ("fresh.md", 9000)]);
        let mut watch = Watched::default();
        watch.pass(NAME, standing(&cfg(), &watch, &s, 10_000), 10_000_000);
        let said = "BRAIN DIRTY: old.md has been uncommitted for 150 min; commit it by explicit path (git -C w add -- old.md)";
        assert_eq!(lines(&watch, &s, 10_000), [said]);
        assert_eq!(
            lines(&watch, &snap(&[("old.md", 1000)]), 11_000),
            [said],
            "its age does not republish it"
        );
        let edited = lines(&watch, &snap(&[("old.md", 2000)]), 10_100);
        assert!(
            edited.len() == 1 && edited[0] != said,
            "an edit is a new offence: {edited:?}"
        );
    }

    #[test_id(tejyito)]
    #[test]
    fn a_path_exactly_at_the_limit_is_not_yet_stale() {
        assert!(lines(&Watched::default(), &snap(&[("p.md", 8200)]), 10_000).is_empty());
        assert_eq!(
            lines(&Watched::default(), &snap(&[("p.md", 8199)]), 10_000).len(),
            1
        );
    }

    #[test_id(tag4b8x)]
    #[test]
    fn a_failed_or_timed_out_observe_says_nothing_and_marks_nothing() {
        use runtime::ports::VirtualClock;
        use runtime::{Engine, Executor, MemJournal, Outcome};
        for out in [
            Outcome::Failed("git status exited Some(128)".into()),
            Outcome::TimedOut,
        ] {
            let mut e = Engine::open(
                MemJournal::new(),
                std::sync::Arc::new(VirtualClock::new(1_800_000_000_000)),
                vec![cfg().registration()],
                0,
            )
            .unwrap();
            let (id, stream, kind) = BrainDirty::boot();
            e.submit(id, stream, kind).unwrap();
            e.run_until_idle().unwrap();
            let observe = e.pending_effects().remove(0);
            e.complete(&observe.key, out).unwrap();
            e.run_until_idle().unwrap();
            assert!(
                e.pending_effects()
                    .iter()
                    .all(|p| p.spec.name != crate::watchers::WATCH_PUBLISH),
                "an observe that read nothing must not speak"
            );
        }
    }

    #[test_id(tga000e)]
    #[test]
    fn a_wiki_that_is_not_a_repository_is_held() {
        let s = Snapshot {
            not_repo: true,
            ..snap(&[])
        };
        assert_eq!(lines(&Watched::default(), &s, 10_000), ["BRAIN DIRTY: SPIRA_WIKI (w) is not a git repository; nothing it holds can be committed"]);
    }

    #[test_id(tqs384h)]
    #[test]
    fn a_stale_path_publishes_the_condition_on_its_topic() {
        let world = serde_json::to_string(&Snapshot {
            not_repo: true,
            ..snap(&[])
        })
        .unwrap();
        let mut rig = watch_topics::fired(cfg().registration(), BrainDirty::boot(), OBSERVE, world);
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["all"])
        );
        assert!(
            change.set["all"]
                .text
                .starts_with("BRAIN DIRTY: SPIRA_WIKI (w) is not a git repository"),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(t6as7av)]
    #[test]
    fn a_path_dirty_under_the_age_is_looked_at_again_when_it_crosses_and_not_before() {
        let world = serde_json::to_string(&Snapshot {
            wiki: "w".into(),
            not_repo: false,
            dirty: vec![("p.md".into(), 0)],
        })
        .unwrap();
        let mut rig = crate::watchers::due_rig(cfg().registration(), 1000)
            .double(OBSERVE, move |_| Ok(world.clone()));
        let (_, stream, kind) = BrainDirty::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(1_800_000).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 1);
        assert!(watch_topics::asked(&rig).is_empty());
        rig.advance(1000).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 2);
        assert_eq!(
            watch_topics::asked(&rig).len(),
            1,
            "the path is over the age and said"
        );
    }
}
