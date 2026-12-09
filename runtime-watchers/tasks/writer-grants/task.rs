//! WRITER GRANTS: lc-serve's content writer lacks a write grant the code
//! needs, or the grants cannot be read. Each tick asks lc-serve for the verdict it holds.
//! Topic: a condition, retained on `watch/writer-grants/all` while a grant is lacking, or unreadable
//! with no activation under way.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.writer-grants";
pub const TICK: EventKindTag = "writer-grants.tick";
pub const STATE: EventKindTag = "writer-grants.state";
pub const OBSERVE: &str = "writer-grants.observe";
pub const NAME: &str = "writer-grants";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 10_000;
const CANNOT: &str = "cannot";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterGrants {
    pub interval_ms: u64,
}

/// The `writer-grants` verb's answer. `checked_at` is null before the server's startup check ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub checked_at: Option<u64>,
    pub writer: bool,
    pub missing: Vec<String>,
    pub error: Option<String>,
    /// The release component records an activation under way; asked only beside an `error`.
    #[serde(default)]
    pub activating: bool,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

/// Every failure mode a verdict shows, by the key its condition is held under.
fn found(snap: &Snapshot) -> Vec<(String, String)> {
    let mut lines: Vec<(String, String)> = snap.missing.iter().map(|t| (format!("missing:{t}"), format!("WRITER GRANTS: the content writer lacks write grants on {t}: run spira-lc admin-provision-writer"))).collect();
    if let Some(e) = &snap.error {
        lines.push((
            CANNOT.into(),
            format!("WRITER GRANTS: lc-serve cannot check the content writer's grants: {e}"),
        ));
    }
    lines
}

/// What the topic holds; unchanged while the startup check has not run, and while an activation,
/// which restarts the content store, explains why it cannot be read.
fn standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    if snap.checked_at.is_none() || (snap.activating && snap.error.is_some()) {
        return watch.held.clone();
    }
    found(snap)
        .into_iter()
        .map(|(key, msg)| watch.kept(&key, "all", || msg))
        .collect()
}

impl WriterGrants {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("writer-grants/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for WriterGrants {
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
            ctx.event()
                .set("writer_grants.skipped", ev.kind.tag.as_str());
            return vec![];
        };
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let mut next = carry.clone();
        let change = next.watch.pass(NAME, standing(&carry.watch, &snap), ev.at);
        ctx.event()
            .set("writer_grants.held", next.watch.held.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use std::sync::{Arc, Mutex};

    fn row() -> Registration {
        WriterGrants {
            interval_ms: 60_000,
        }
        .registration()
    }

    fn snap(f: impl FnOnce(&mut Snapshot)) -> Snapshot {
        let mut s = Snapshot {
            checked_at: Some(1),
            writer: true,
            ..Default::default()
        };
        f(&mut s);
        s
    }

    fn rig_of(s: Snapshot) -> runtime::taskrig::TaskRig {
        watching(row(), OBSERVE, move || serde_json::to_string(&s).unwrap())
    }

    #[test_id(tdlb59a)]
    #[test]
    fn a_missing_grant_is_held_naming_the_table() {
        let mut rig = rig_of(snap(|s| s.missing = vec!["beads".into()]));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(set_subjects(&rig), vec!["all"]);
        assert!(publishes(&rig)[0]
            .to_string()
            .contains("lacks write grants on beads"));
    }

    #[test_id(t3qswy7)]
    #[test]
    fn an_unreadable_grant_list_is_held_as_cannot_check() {
        let mut rig = rig_of(snap(|s| s.error = Some("boom".into())));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0].to_string().contains("cannot check"));
    }

    #[test_id(tfjwdmf)]
    #[test]
    fn an_unreadable_list_during_an_activation_holds_nothing() {
        let mut rig = rig_of(snap(|s| {
            s.error = Some("restarting".into());
            s.activating = true;
        }));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(th3vb87)]
    #[test]
    fn a_verdict_before_the_startup_check_changes_nothing() {
        let mut rig = rig_of(Snapshot::default());
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(trcbmyl)]
    #[test]
    fn a_clean_verdict_after_a_missing_grant_clears_the_condition() {
        let world = Arc::new(Mutex::new(snap(|s| s.missing = vec!["t".into()])));
        let w = world.clone();
        let mut rig = watching(row(), OBSERVE, move || {
            serde_json::to_string(&*w.lock().unwrap()).unwrap()
        });
        tick(&mut rig, STREAM, TICK);
        *world.lock().unwrap() = snap(|_| {});
        rig.advance(60_000).unwrap();
        let all = publishes(&rig);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[1]["clear"].to_string().contains("all"));
    }

    #[test_id(tyu0j4x)]
    #[test]
    fn a_failed_observe_changes_nothing() {
        let mut rig = runtime::taskrig::TaskRig::new(1, row())
            .unwrap()
            .double(OBSERVE, |_| Err("down".into()));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tn3hycb)]
    #[test]
    fn the_tick_asks_again_a_period_later() {
        let mut rig = rig_of(snap(|_| {}));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(60_000).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 2);
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn writer_grants_snapshot(&self) -> Result<String, String>;
}
