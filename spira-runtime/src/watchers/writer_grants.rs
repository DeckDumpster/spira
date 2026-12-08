//! WRITER GRANTS: lc-serve's content writer lacks a write grant the code
//! needs, or the grants cannot be read. Each tick asks lc-serve for the verdict it holds.
//! Topic: a condition, retained on `watch/writer-grants/all` while a grant is lacking, or unreadable
//! with no activation under way.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Standing, Watched};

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

    #[test_id(tpudqhr)]
    #[test]
    fn a_missing_grant_publishes_the_condition_on_its_topic() {
        let snap = Snapshot {
            checked_at: Some(1),
            writer: true,
            missing: vec!["beads".into()],
            error: None,
            activating: false,
        };
        let task = WriterGrants { interval_ms: 1000 };
        let mut rig = watch_topics::fired(
            task.registration(),
            WriterGrants::boot(),
            OBSERVE,
            serde_json::to_string(&snap).unwrap(),
        );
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
                .contains("lacks write grants on beads"),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(tiwfr52)]
    #[test]
    fn cannot_check_is_not_published_during_an_activation_and_is_once_it_ends() {
        let said = |activating: bool| {
            format!(
                r#"{{"checked_at":1,"writer":true,"missing":[],"error":"Connection refused","activating":{activating}}}"#
            )
        };
        let world = std::sync::Arc::new(std::sync::Mutex::new(said(true)));
        let seen = world.clone();
        let mut rig =
            runtime::taskrig::TaskRig::new(1, WriterGrants { interval_ms: 1000 }.registration())
                .unwrap()
                .double(OBSERVE, move |_| Ok(seen.lock().unwrap().clone()))
                .double(crate::watchers::WATCH_PUBLISH, |l| Ok(l.into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(
            watch_topics::asked(&rig),
            vec![],
            "nothing is raised while an activation runs"
        );
        *world.lock().unwrap() = said(false);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert!(
            change.set["all"].text.contains("cannot check")
                && change.set["all"].text.contains("Connection refused"),
            "{change:?}"
        );
    }
}
