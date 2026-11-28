//! Declared operator overrides: `overrides.sh apply` holds every unlanded override in place and
//! retires the ones whose bead reached the landing ref. It runs at boot, when the land leg ends
//! (the only thing that moves the landing ref), and on a backstop tick. A pass that fails is
//! said to the Concierge once per distinct failure, not once per pass.
//! Topic: a condition, retained on `watch/overrides/all` while the apply pass fails.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answered_effect, carried, iso8601, lost_at_restart, INBOX_APPEND};
use crate::tasks::a::sentinel_pass::LANDING_UNIT;
use crate::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.overrides";
pub const TICK: EventKindTag = "overrides.tick";
pub const STATE: EventKindTag = "overrides.state";
pub const APPLY: &str = "overrides.apply";
pub const NAME: &str = "overrides";

const ROW_PARTS: &[Part] = &[Part::Field("said"), Part::Field("watch")];

const DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overrides {
    pub interval_ms: u64,
}

/// The failure already said; empty while passes succeed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub said: String,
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

pub fn decide(carry: &Carry, failure: Option<&str>) -> (Carry, Option<String>) {
    match failure {
        None => (Carry { said: String::new(), watch: carry.watch.clone() }, None),
        Some(f) if f == carry.said => (carry.clone(), None),
        Some(f) => (Carry { said: f.to_string(), watch: carry.watch.clone() }, Some(failed_line(f))),
    }
}

fn failed_line(why: &str) -> String {
    format!("overrides: apply pass failed: {why}")
}

impl Handler for Overrides {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, runtime::units::UNIT_RAN, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == runtime::units::UNIT_RAN {
            let landed = runtime::units::UnitRan::from_event_kind(&ev.kind).is_some_and(|r| r.handle.name == LANDING_UNIT);
            return if landed { vec![Command::Effect(EffectSpec::keyed(APPLY, format!("{NAME}:land:{}", ev.at), ev.at.to_string(), DEADLINE_MS))] } else { vec![] };
        }
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let published = || carried::<Carry>(view, &ev.stream, STATE).watch.published;
        if ev.kind.tag == TICK {
            let mut cmds = vec![
                Command::Effect(EffectSpec::keyed(APPLY, format!("{NAME}:apply:{}", ev.at), ev.at.to_string(), DEADLINE_MS)),
                Command::Timer { at: ev.at + self.interval_ms, kind: EventKind::new(TICK, "") },
            ];
            cmds.extend(watch_topics::say_again(NAME, &published(), ev.at).map(Command::Effect));
            return cmds;
        }
        if let Some(again) = watch_topics::again(view, ev, &published()) {
            return vec![Command::Effect(again)];
        }
        // The boot tick has already asked for a new pass; this one's result is unknown.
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
        let (mut next, say) = decide(&carry, failure.as_deref());
        let failing = (!next.said.is_empty()).then(|| carry.watch.kept(&watch_topics::digest_id("failed/", &next.said), "all", || failed_line(&next.said)));
        let change = next.watch.pass(NAME, failing.into_iter().collect(), ev.at);
        ctx.event().set("overrides.failed", u64::from(failure.is_some()));
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default())));
        }
        if let Some(m) = say {
            cmds.push(Command::Effect(EffectSpec::keyed(INBOX_APPEND, format!("{NAME}:inbox:{}:{:016x}", ev.at / 1000, runtime::event::fnv1a(&m)), format!("{} [watch:{NAME}] {m}", iso8601(ev.at / 1000)), 10_000)));
        }
        cmds.extend(change.map(Command::Effect));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::Executor;

    #[test_id(tepmef1)]
    #[test]
    fn a_failure_is_said_once_until_it_changes_or_clears() {
        let (c, say) = decide(&Carry::default(), Some("bead sp-x is not in the store"));
        assert!(say.is_some_and(|m| m.contains("sp-x")));
        assert!(decide(&c, Some("bead sp-x is not in the store")).1.is_none());
        assert!(decide(&c, Some("another")).1.is_some());
        let (cleared, none) = decide(&c, None);
        assert_eq!((cleared.clone(), none), (Carry::default(), None));
        assert!(decide(&cleared, Some("bead sp-x is not in the store")).1.is_some(), "a failure that returns after success is said again");
    }

    #[test_id(tdxxe8w)]
    #[test]
    fn every_tick_asks_for_a_pass_and_schedules_the_next() {
        use runtime::ports::VirtualClock;
        use runtime::{Engine, Executor, MemJournal};
        let mut e = Engine::open(MemJournal::new(), std::sync::Arc::new(VirtualClock::new(1_800_000_000_000)), vec![Overrides { interval_ms: 1000 }.registration()], 0).unwrap();
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(e.pending_effects().iter().filter(|p| p.spec.name == APPLY).count(), 1);
    }

    #[test_id(t472fvw)]
    #[test]
    fn a_failed_pass_reaches_the_inbox_once_across_ticks() {
        use runtime::ports::VirtualClock;
        use runtime::{Engine, Executor, MemJournal, Outcome};
        let clock = VirtualClock::new(1_800_000_000_000);
        let mut e = Engine::open(MemJournal::new(), std::sync::Arc::new(clock.clone()), vec![Overrides { interval_ms: 1000 }.registration()], 0).unwrap();
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        for _ in 0..2 {
            clock.advance(1000);
            e.run_until_idle().unwrap();
            let apply = e.pending_effects().into_iter().find(|p| p.spec.name == APPLY).unwrap();
            e.complete(&apply.key, Outcome::Failed("overrides: ghost: bead sp-x is not in the store".into())).unwrap();
            e.run_until_idle().unwrap();
        }
        let said: Vec<_> = e.pending_effects().into_iter().filter(|p| p.spec.name == INBOX_APPEND).collect();
        assert_eq!(said.len(), 1, "the same failure on the next pass is not said again");
        assert!(said[0].spec.input.contains("bead sp-x is not in the store"));
    }

    fn ran(unit: &str) -> EventKind {
        use runtime::units::{Exit, UnitHandle, UnitRan};
        UnitRan { handle: UnitHandle::named(unit), exit: Exit::Code(0), duration_ms: 1 }.event_kind()
    }

    fn engine(interval_ms: u64) -> (runtime::ports::VirtualClock, runtime::Engine) {
        use runtime::ports::VirtualClock;
        let clock = VirtualClock::new(1_800_000_000_000);
        let e = runtime::Engine::open(runtime::MemJournal::new(), std::sync::Arc::new(clock.clone()), vec![Overrides { interval_ms }.registration()], 0).unwrap();
        (clock, e)
    }

    fn applies(e: &runtime::Engine) -> usize {
        use runtime::Executor;
        e.pending_effects().iter().filter(|p| p.spec.name == APPLY).count()
    }

    #[test_id(tdgq78j)]
    #[test]
    fn the_land_leg_ending_asks_for_one_pass_and_another_unit_asks_for_none() {
        let (_c, mut e) = engine(3_600_000);
        e.submit("t/ran-other", runtime::sources::UNITS_STREAM, ran("spira-batch-x")).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 0);
        e.submit("t/ran", runtime::sources::UNITS_STREAM, ran(LANDING_UNIT)).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1);
    }

    #[test_id(tqqviae)]
    #[test]
    fn an_idle_hour_interval_asks_for_the_boot_pass_only() {
        let (clock, mut e) = engine(3_600_000);
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1, "no second pass within a minute");
        let first = e.pending_effects().into_iter().find(|p| p.spec.name == APPLY).unwrap();
        e.complete(&first.key, runtime::Outcome::Succeeded(String::new())).unwrap();
        clock.advance(3_600_000);
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1, "the backstop tick asks for a pass once the hour has elapsed");
    }

    #[test_id(t00ffjb)]
    #[test]
    fn a_failed_pass_publishes_the_condition_on_its_topic() {
        let mut rig = runtime::taskrig::TaskRig::new(1, Overrides { interval_ms: 3_600_000 }.registration()).unwrap().double(APPLY, |_| Err("bead sp-x is not in the store".into()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else { panic!("one publish") };
        assert_eq!((change.prefix.as_str(), change.set.keys().map(String::as_str).collect::<Vec<_>>()), (&*format!("watch/{NAME}"), vec!["all"]));
        assert_eq!(change.set["all"].text, "overrides: apply pass failed: bead sp-x is not in the store");
    }

    #[test_id(th1vacl)]
    #[test]
    fn the_next_tick_says_a_held_failure_again_however_long_its_error() {
        let why = "e".repeat(40_000);
        let failing = why.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, Overrides { interval_ms: 3_600_000 }.registration()).unwrap().double(APPLY, move |_| Err(failing.clone()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
        let [first] = &watch_topics::asked(&rig)[..] else { panic!("one publish") };
        let text = first.set["all"].text.clone();
        assert!(text.starts_with("overrides: apply pass failed: eee"), "{}", &text[..40]);
        rig.advance(3_600_000).unwrap();
        let again: Vec<String> = rig.requested().iter().filter(|q| q.name == crate::watchers::WATCH_PUBLISH && watch_topics::carries(&q.input)).map(|q| q.input.clone()).collect();
        assert_eq!(again, [watch_topics::carried(NAME, &[("all".to_string(), first.set["all"].clone())].into())]);
    }
}
