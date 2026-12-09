//! Declared operator overrides: `overrides.sh apply` holds every unlanded override in place and
//! retires the ones whose bead reached the landing ref. It runs at boot, when the land leg ends
//! (the only thing that moves the landing ref), and on a backstop tick. The tick's pass is a probe,
//! so an idle tick writes no store row; the land leg's is journaled.
//! Topic: a condition, retained on `watch/overrides/all` while the apply pass fails.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answered_effect, carried, lost_at_restart, requested_name};
use task_kernel::shape::LANDING_RUN_UNIT;
use task_kernel::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.overrides";
pub const TICK: EventKindTag = "overrides.tick";
pub const STATE: EventKindTag = "overrides.state";
pub const APPLY: &str = "overrides.apply";
pub const NAME: &str = "overrides";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overrides {
    pub interval_ms: u64,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

impl Overrides {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("overrides/boot", STREAM, EventKind::new(TICK, ""))
    }
}

fn land_leg_ended(delivered: &[String]) -> bool {
    let landing = spira_pub::units::topic(LANDING_RUN_UNIT);
    delivered
        .iter()
        .filter_map(|d| TopicChanged::from_delivery(d))
        .any(|c| c.topic == landing)
}

/// A probe is outside single flight, so the tick looks for itself.
/// Bounded by the deadline: a request in a turn the store refused stays in the view, never answered.
fn apply_in_flight(view: &Projection, now: u64) -> bool {
    let events = view.events(&StreamKey(STREAM.into()));
    events.iter().any(|req| {
        req.kind.tag == EFFECT_REQUESTED
            && requested_name(req).as_deref() == Some(APPLY)
            && now < req.at.saturating_add(DEADLINE_MS)
            && !events.iter().any(|e| {
                e.cause.as_ref() == Some(&req.id) && runtime::journal::is_outcome(&e.kind.tag)
            })
    })
}

fn failed_line(why: &str) -> String {
    format!("overrides: apply pass failed: {why}")
}

impl Handler for Overrides {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let published = || carried::<Carry>(view, &ev.stream, STATE).watch.published;
        if ev.kind.tag == TICK {
            let mut cmds = vec![Command::Timer {
                at: ev.at + self.interval_ms,
                kind: EventKind::new(TICK, ""),
            }];
            if land_leg_ended(ctx.delivered()) {
                cmds.push(Command::Effect(EffectSpec::keyed(
                    APPLY,
                    format!("{NAME}:land:{}", ev.at),
                    String::new(),
                    DEADLINE_MS,
                )));
            } else if !apply_in_flight(view, ev.at) {
                cmds.push(Command::Probe(EffectSpec::keyed(
                    APPLY,
                    format!("{NAME}:apply:{}", ev.at),
                    String::new(),
                    DEADLINE_MS,
                )));
            }
            cmds.extend(watch_topics::say_again(NAME, &published(), ev.at).map(Command::Effect));
            return cmds;
        }
        if let Some(again) = watch_topics::again(view, ev, &published()) {
            return vec![Command::Effect(again)];
        }
        // A tick pass an earlier release journaled: its result is unknown, and the boot tick asks again.
        if lost_at_restart(ev) || answered_effect(view, ev).as_deref() != Some(APPLY) {
            return vec![];
        }
        let failure = if ev.kind.tag == EFFECT_SUCCEEDED {
            None
        } else if ev.kind.tag == EFFECT_FAILED {
            Some(ev.kind.body.trim().to_string())
        } else {
            Some("timed out".to_string())
        };
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let mut next = carry.clone();
        let failing = failure.as_deref().map(|why| {
            carry
                .watch
                .kept(&watch_topics::digest_id("failed/", why), "all", || {
                    failed_line(why)
                })
        });
        let change = next.watch.pass(NAME, failing.into_iter().collect(), ev.at);
        ctx.event()
            .set("overrides.failed", u64::from(failure.is_some()));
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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn overrides_apply(&self) -> Result<String, String>;
}

/// What this task reads of the host's settings.
pub trait SettingsBinding: crate::Config {
    fn overrides_dir(&self) -> &std::path::Path;
    /// The config layers an override pass depends on.
    fn config_layers(&self) -> Vec<std::path::PathBuf>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    fn rig(apply: Result<&'static str, &'static str>) -> TaskRig {
        TaskRig::new(
            1,
            Overrides {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .double(APPLY, move |_| {
            apply.map(String::from).map_err(String::from)
        })
        .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()))
    }

    #[test_id(tx0fkyw)]
    #[test]
    fn a_tick_probes_the_apply_pass_and_asks_again_a_period_later() {
        let mut rig = rig(Ok(""));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, APPLY), 1);
        assert!(!rig.requested()[0].journaled);
        rig.advance(60_000).unwrap();
        assert_eq!(asked(&rig, APPLY), 2);
    }

    #[test_id(t23564e)]
    #[test]
    fn a_pass_that_succeeds_publishes_nothing() {
        let mut rig = rig(Ok(""));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tvcs4ie)]
    #[test]
    fn a_failed_pass_holds_a_condition_naming_why() {
        let mut rig = rig(Err("override x dirty"));
        tick(&mut rig, STREAM, TICK);
        let pubs = publishes(&rig);
        assert_eq!(pubs.len(), 1);
        assert!(pubs[0]
            .to_string()
            .contains("apply pass failed: override x dirty"));
    }

    #[test_id(txx51vw)]
    #[test]
    fn a_pass_that_succeeds_after_failing_clears_the_condition() {
        let n = std::sync::atomic::AtomicUsize::new(0);
        let mut rig = TaskRig::new(
            1,
            Overrides {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .double(APPLY, move |_| {
            match n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Err("bad".into()),
                _ => Ok(String::new()),
            }
        })
        .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        let pubs = publishes(&rig);
        let last = pubs.last().unwrap();
        assert!(last["set"].as_object().unwrap().is_empty(), "{pubs:?}");
        assert_eq!(last["clear"].as_array().unwrap().len(), 1);
    }

    #[test_id(tbmt4os)]
    #[test]
    fn a_timed_out_pass_holds_a_timed_out_condition() {
        let mut rig = TaskRig::new(
            1,
            Overrides {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .timing_out();
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0].to_string().contains("timed out"));
    }

    #[test_id(tm5f1f6)]
    #[test]
    fn the_land_leg_topic_is_what_ends_a_land_leg() {
        let landing = TopicChanged {
            topic: spira_pub::units::topic(LANDING_RUN_UNIT),
            payload: String::new(),
        };
        let other = TopicChanged {
            topic: "unit/other/ran".into(),
            payload: String::new(),
        };
        assert!(land_leg_ended(&[other.delivery(), landing.delivery()]));
        assert!(!land_leg_ended(&[other.delivery(), "junk".into()]));
        assert!(!land_leg_ended(&[]));
    }

    #[test_id(tc49mkn)]
    #[test]
    fn a_request_inside_its_deadline_with_no_outcome_is_in_flight() {
        let mut rig = TaskRig::new(
            1,
            Overrides {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .hanging(APPLY);
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, APPLY), 1);
        rig.advance(60_000).unwrap();
        assert_eq!(asked(&rig, APPLY), 1, "second tick must not probe again");
    }
}
