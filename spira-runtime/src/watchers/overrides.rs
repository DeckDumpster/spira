//! Declared operator overrides: `overrides.sh apply` holds every unlanded override in place and
//! retires the ones whose bead reached the landing ref. It runs at boot, when the land leg ends
//! (the only thing that moves the landing ref), and on a backstop tick. The tick's pass is a probe,
//! so an idle tick writes no store row; the land leg's is journaled.
//! Topic: a condition, retained on `watch/overrides/all` while the apply pass fails.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answered_effect, carried, lost_at_restart, requested_name};
use crate::tasks::a::sentinel_pass::LANDING_RUN_UNIT;
use crate::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.overrides";
pub const TICK: EventKindTag = "overrides.tick";
pub const STATE: EventKindTag = "overrides.state";
pub const APPLY: &str = "overrides.apply";
pub const NAME: &str = "overrides";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 120_000;

/// The last line of an apply answer while a pass is held, followed by the virtual ms it was taken at.
pub const HELD_SINCE: &str = "held-since ";

/// When the hold in `answer` runs out and the pass must look again, `None` while nothing is held.
fn hold_ends(answer: &str) -> Option<u64> {
    let since: u64 = answer
        .lines()
        .last()?
        .strip_prefix(HELD_SINCE)?
        .parse()
        .ok()?;
    Some(since + crate::wiki_git::HOLD_MS)
}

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
                    ev.at.to_string(),
                    DEADLINE_MS,
                )));
            } else if !apply_in_flight(view, ev.at) {
                cmds.push(Command::Probe(EffectSpec::keyed(
                    APPLY,
                    format!("{NAME}:apply:{}", ev.at),
                    ev.at.to_string(),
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
        if ev.kind.tag == EFFECT_SUCCEEDED {
            cmds.extend(hold_ends(&ev.kind.body).map(|at| Command::Due { at }));
        }
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::Executor;

    #[test_id(tdxxe8w)]
    #[test]
    fn every_tick_asks_for_a_pass_and_schedules_the_next() {
        use runtime::ports::VirtualClock;
        use runtime::{Engine, Executor, MemJournal};
        let mut e = Engine::open(
            MemJournal::new(),
            std::sync::Arc::new(VirtualClock::new(1_800_000_000_000)),
            vec![Overrides { interval_ms: 1000 }.registration()],
            0,
        )
        .unwrap();
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(
            e.pending_effects()
                .iter()
                .filter(|p| p.spec.name == APPLY)
                .count(),
            1
        );
    }

    #[test_id(t1lwstu)]
    #[test]
    fn a_failed_pass_is_published_once_across_ticks() {
        use runtime::ports::VirtualClock;
        use runtime::{Engine, Executor, MemJournal, Outcome};
        let clock = VirtualClock::new(1_800_000_000_000);
        let mut e = Engine::open(
            MemJournal::new(),
            std::sync::Arc::new(clock.clone()),
            vec![Overrides { interval_ms: 1000 }.registration()],
            0,
        )
        .unwrap();
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        let mut published = vec![];
        for _ in 0..2 {
            clock.advance(1000);
            e.run_until_idle().unwrap();
            let apply = e
                .pending_effects()
                .into_iter()
                .find(|p| p.spec.name == APPLY)
                .unwrap();
            e.complete(
                &apply.key,
                Outcome::Failed("overrides: ghost: bead sp-x is not in the store".into()),
            )
            .unwrap();
            e.run_until_idle().unwrap();
            for p in e.pending_effects().into_iter().filter(|p| {
                p.spec.name == crate::watchers::WATCH_PUBLISH
                    && !watch_topics::carries(&p.spec.input)
            }) {
                published.push(p.spec.input.clone());
                e.complete(&p.key, Outcome::Succeeded(String::new()))
                    .unwrap();
            }
        }
        assert_eq!(
            published.len(),
            1,
            "the same failure on the next pass is not published again: {published:?}"
        );
        assert!(
            published[0].contains("bead sp-x is not in the store"),
            "{published:?}"
        );
    }

    /// The end `unit-run` says of `unit`, as the topic source delivers it.
    fn ran(unit: &str) -> EventKind {
        let payload = serde_json::json!({
            "unit": unit, "result": "success", "ended_at": "", "invocation_id": "i",
            "exit_code": null, "exit_status": null,
        });
        TopicChanged {
            topic: spira_pub::units::topic(unit),
            payload: payload.to_string(),
        }
        .kind()
    }

    /// The row as the scheduler wakes it, over `journal`.
    fn row_engine(
        journal: std::sync::Arc<dyn runtime::journal::Journal>,
        clock: &runtime::ports::VirtualClock,
        interval_ms: u64,
    ) -> runtime::Engine {
        let wake = runtime::Wake {
            units: vec![LANDING_RUN_UNIT.into()],
            units_past_gap: true,
            topics: vec![spira_pub::units::filter(LANDING_RUN_UNIT)],
            min_gap_ms: interval_ms,
            ..Default::default()
        };
        runtime::Engine::open(
            journal,
            std::sync::Arc::new(clock.clone()),
            vec![Overrides { interval_ms }.registration().with_wake(wake)],
            0,
        )
        .unwrap()
        .with_sweep(
            86_400_000,
            std::sync::Arc::new(Default::default())
                as std::sync::Arc<runtime::changes::ScriptedChanges>,
        )
    }

    /// Boots the row and answers its boot pass.
    fn booted(e: &mut runtime::Engine) {
        use runtime::Executor;
        let (_, stream, kind) = Overrides::boot();
        e.start(stream, kind);
        e.run_until_idle().unwrap();
        succeed_apply(e);
    }

    /// The landing leg ends, as the row hears it.
    fn landed(e: &mut runtime::Engine, id: &str) {
        use runtime::Executor;
        e.submit(id, TOPIC_STREAM, ran(LANDING_RUN_UNIT)).unwrap();
        let _ = e.run_until_idle();
    }

    fn applies(e: &runtime::Engine) -> usize {
        use runtime::Executor;
        e.pending_effects()
            .iter()
            .filter(|p| p.spec.name == APPLY)
            .count()
    }

    #[test_id(tdgq78j)]
    #[test]
    fn the_land_leg_ending_asks_for_one_pass_and_another_unit_asks_for_none() {
        use runtime::Executor;
        let (_journal, _clock, mut e) = journaled_engine(3_600_000);
        booted(&mut e);
        e.submit("t/ran-other", TOPIC_STREAM, ran("spira-batch-x.service"))
            .unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 0);
        landed(&mut e, "t/ran");
        assert_eq!(applies(&e), 1);
    }

    #[test_id(tqqviae)]
    #[test]
    fn an_idle_hour_interval_asks_for_the_boot_pass_only() {
        let (_journal, clock, mut e) = journaled_engine(3_600_000);
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1, "no second pass within a minute");
        let first = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == APPLY)
            .unwrap();
        e.complete(&first.key, runtime::Outcome::Succeeded(String::new()))
            .unwrap();
        clock.advance(3_600_000);
        e.run_until_idle().unwrap();
        assert_eq!(
            applies(&e),
            1,
            "the backstop tick asks for a pass once the hour has elapsed"
        );
    }

    #[test_id(t00ffjb)]
    #[test]
    fn a_failed_pass_publishes_the_condition_on_its_topic() {
        let mut rig = runtime::taskrig::TaskRig::new(
            1,
            Overrides {
                interval_ms: 3_600_000,
            }
            .registration(),
        )
        .unwrap()
        .double(APPLY, |_| Err("bead sp-x is not in the store".into()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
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
        assert_eq!(
            change.set["all"].text,
            "overrides: apply pass failed: bead sp-x is not in the store"
        );
    }

    #[test_id(th1vacl)]
    #[test]
    fn the_next_tick_says_a_held_failure_again_however_long_its_error() {
        let why = "e".repeat(40_000);
        let failing = why.clone();
        let mut rig = runtime::taskrig::TaskRig::new(
            1,
            Overrides {
                interval_ms: 3_600_000,
            }
            .registration(),
        )
        .unwrap()
        .double(APPLY, move |_| Err(failing.clone()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
        let [first] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        let text = first.set["all"].text.clone();
        assert!(
            text.starts_with("overrides: apply pass failed: eee"),
            "{}",
            &text[..40]
        );
        rig.advance(3_600_000).unwrap();
        let again: Vec<String> = rig
            .requested()
            .iter()
            .filter(|q| q.name == crate::watchers::WATCH_PUBLISH && watch_topics::carries(&q.input))
            .map(|q| q.input.clone())
            .collect();
        assert_eq!(
            again,
            [watch_topics::carried(
                NAME,
                &[("all".to_string(), first.set["all"].clone())].into()
            )]
        );
    }

    fn journaled_engine(
        interval_ms: u64,
    ) -> (
        std::sync::Arc<runtime::MemJournal>,
        runtime::ports::VirtualClock,
        runtime::Engine,
    ) {
        use runtime::ports::VirtualClock;
        let (journal, clock) = (
            runtime::MemJournal::new(),
            VirtualClock::new(1_800_000_000_000),
        );
        let e = row_engine(journal.clone(), &clock, interval_ms);
        (journal, clock, e)
    }

    fn effect_rows(journal: &runtime::MemJournal) -> Vec<runtime::journal::EffectRow> {
        journal
            .commits()
            .into_iter()
            .flat_map(|t| t.effects)
            .filter(|r| r.task == NAME)
            .collect()
    }

    fn succeed_apply(e: &mut runtime::Engine) {
        use runtime::Executor;
        let apply = e
            .pending_effects()
            .into_iter()
            .find(|p| p.spec.name == APPLY)
            .expect("a pass was asked for");
        e.complete(&apply.key, runtime::Outcome::Succeeded(String::new()))
            .unwrap();
        e.run_until_idle().unwrap();
    }

    #[test_id(t9sg2s5)]
    #[test]
    fn the_backstop_tick_writes_no_effect_row() {
        use runtime::Executor;
        let (journal, clock, mut e) = journaled_engine(60_000);
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        succeed_apply(&mut e);
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        succeed_apply(&mut e);
        let rows = effect_rows(&journal);
        assert!(rows.is_empty(), "{rows:?}");
    }

    #[test_id(tzjlmhn)]
    #[test]
    fn the_land_leg_pass_stays_a_journaled_effect() {
        let (journal, _clock, mut e) = journaled_engine(3_600_000);
        booted(&mut e);
        landed(&mut e, "t/ran");
        let names: Vec<String> = effect_rows(&journal)
            .into_iter()
            .map(|r| r.spec.name)
            .collect();
        assert_eq!(names, [APPLY]);
    }

    #[test_id(tuol6pu)]
    #[test]
    fn a_tick_asks_for_no_second_pass_while_one_is_unanswered_and_keeps_ticking() {
        use runtime::Executor;
        let (_journal, clock, mut e) = journaled_engine(1000);
        let (id, stream, kind) = Overrides::boot();
        e.submit(id, stream, kind).unwrap();
        e.run_until_idle().unwrap();
        for _ in 0..2 {
            clock.advance(1000);
            e.run_until_idle().unwrap();
            assert_eq!(applies(&e), 1);
        }
        succeed_apply(&mut e);
        assert_eq!(applies(&e), 0);
        clock.advance(1000);
        e.run_until_idle().unwrap();
        assert_eq!(
            applies(&e),
            1,
            "the timer was still set while the pass was unanswered"
        );
    }

    #[test_id(tf8vsg9)]
    #[test]
    fn a_tick_asks_for_no_pass_while_the_land_leg_pass_is_unanswered() {
        use runtime::Executor;
        let (_journal, clock, mut e) = journaled_engine(60_000);
        booted(&mut e);
        landed(&mut e, "t/ran");
        clock.advance(60_000);
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1);
        succeed_apply(&mut e);
        assert_eq!(applies(&e), 0);
    }

    #[test_id(tc2fe4n)]
    #[test]
    fn the_boot_tick_asks_for_a_pass_when_a_restart_lost_the_land_leg_pass() {
        use runtime::Executor;
        let (journal, clock, mut e) = journaled_engine(3_600_000);
        booted(&mut e);
        landed(&mut e, "t/ran");
        drop(e);
        let mut e = row_engine(journal, &clock, 3_600_000);
        let (_, stream, kind) = Overrides::boot();
        e.start(stream, kind);
        e.run_until_idle().unwrap();
        assert_eq!(applies(&e), 1);
    }

    /// A journal whose quarantine the operator can lift.
    struct Lifting {
        inner: std::sync::Arc<runtime::journal::FaultyJournal>,
        lifted: std::sync::atomic::AtomicBool,
    }

    impl runtime::journal::Journal for Lifting {
        fn record(&self, ev: &Event) {
            self.inner.record(ev)
        }
        fn boot(&self) -> runtime::Result<runtime::journal::Boot> {
            self.inner.boot()
        }
        fn commit(&self, turn: &runtime::journal::Turn) -> runtime::Result<()> {
            self.inner.commit(turn)
        }
        fn poison(&self, p: &runtime::journal::Poison) -> runtime::Result<()> {
            self.inner.poison(p)
        }
        fn poisoned(
            &self,
            stream: &StreamKey,
        ) -> runtime::Result<Option<runtime::journal::Poison>> {
            let lifted = self.lifted.load(std::sync::atomic::Ordering::SeqCst);
            Ok(self.inner.poisoned(stream)?.filter(|_| !lifted))
        }
        fn poisoned_all(&self) -> runtime::Result<Vec<runtime::journal::Poison>> {
            let lifted = self.lifted.load(std::sync::atomic::Ordering::SeqCst);
            Ok(if lifted {
                vec![]
            } else {
                self.inner.poisoned_all()?
            })
        }
    }

    #[test_id(t8wja6x)]
    #[test]
    fn a_land_leg_request_the_store_refused_does_not_stop_the_next_landings_pass_once_lifted() {
        use runtime::Executor;
        let (inner, clock) = (
            runtime::MemJournal::new(),
            runtime::ports::VirtualClock::new(1_800_000_000_000),
        );
        let journal = std::sync::Arc::new(Lifting {
            inner: runtime::journal::FaultyJournal::new(inner),
            lifted: Default::default(),
        });
        let mut e = row_engine(journal.clone(), &clock, 200_000);
        booted(&mut e);
        journal.inner.refuse_next("commit");
        landed(&mut e, "t/ran");
        assert_eq!(applies(&e), 0, "the refused pass was never asked for");
        journal
            .lifted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // Past the engine's next look at its quarantined streams.
        clock.advance(400_000);
        e.run_until_idle().unwrap();
        landed(&mut e, "t/ran-again");
        assert_eq!(applies(&e), 1);
    }

    #[test_id(t41954b)]
    #[test]
    fn a_held_pass_looks_again_at_the_hold_plus_an_hour_and_not_before() {
        let held = format!("applied\n{HELD_SINCE}0");
        let mut rig =
            crate::watchers::due_rig(Overrides { interval_ms: 1000 }.registration(), 1000)
                .double(APPLY, move |_| Ok(held.clone()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(crate::wiki_git::HOLD_MS - 1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, APPLY), 1);
        rig.advance(1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, APPLY), 2);
    }

    #[test_id(t9lswqg)]
    #[test]
    fn a_pass_with_nothing_held_arms_no_look() {
        let mut rig =
            crate::watchers::due_rig(Overrides { interval_ms: 1000 }.registration(), 1000)
                .double(APPLY, |_| Ok(String::new()));
        let (_, stream, kind) = Overrides::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(crate::wiki_git::HOLD_MS * 2).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, APPLY), 1);
    }

    #[test_id(tz0n775)]
    #[test]
    fn the_declared_landing_run_unit_is_the_one_the_landing_leg_runs_as() {
        use crate::tasks::a::sentinel_pass::{LANDING_KEY, LANDING_RUN_UNIT, NAME};
        assert_eq!(
            Ok(LANDING_RUN_UNIT.to_string()),
            runtime::units::unit_name(NAME, LANDING_KEY).map_err(|e| e.to_string())
        );
    }
}
