//! `flow.watch`'s row: its decision is the `flow.watch` decider's, called on the decider contract;
//! here are the runners that read the flow series and record each verdict.

pub mod config;
mod reads;
mod row;
pub use deciders::flow_watch::{
    judge, Called, Carry, Decide, FlowSnapshot, Mail, Params, RepoVelocity, Slots, Stage, Statuses,
    HEARD, MAIL, NAME, OBSERVE, STATE, STATUS, STREAM, TICK,
};
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "state",
        drop: &[],
    },
    Part::Map {
        name: "alerted",
        drop: &[],
    },
];

pub fn registration(config: deciders::flow_watch::Config) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    let decide = Decides::new(Decide::default(), config.clone(), wiring);
    Registration::new(
        NAME,
        Annotated {
            inner: decide,
            config,
        },
    )
    .with_facts(decider::Decider::declares(&Decide::default()))
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("flow.watch/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on an answered look's own wide event how many mails it sent and how many a shadowed key held.
struct Annotated<H> {
    inner: H,
    config: deciders::flow_watch::Config,
}

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.inner.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, OBSERVE)
        {
            if let Ok(snap) = serde_json::from_str::<FlowSnapshot>(&ev.kind.body) {
                if !snap.halted {
                    let carry: Carry = carried(view, &ev.stream, STATE);
                    let called: Called = carried(
                        view,
                        &StreamKey(task_kernel::shape::SENTINEL_CALL_STREAM.into()),
                        task_kernel::shape::SENTINEL_CALL_STATE,
                    );
                    let pass = judge(
                        &self.config,
                        snap.now,
                        &carry,
                        &snap,
                        called.task_limit.as_ref(),
                        called.slot_refusal.as_deref(),
                    );
                    ctx.event()
                        .set("reconciler_flow.mails", pass.mails.len() as u64);
                    ctx.event()
                        .set("reconciler_flow.held", pass.held.len() as u64);
                }
            }
        }
        self.inner.handle(ctx, view, ev)
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn flow_snapshot(&self, input: &str) -> Result<String, String>;
    fn flow_status(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs;
    use runtime::taskrig::TaskRig;

    fn config() -> deciders::flow_watch::Config {
        deciders::flow_watch::Config {
            look_gap_ms: 45_000,
            window_hours: 0.25,
            baseline_hours: 12.0,
            grace_secs: 0,
            unobservable_grace_secs: 1_000_000,
            rework_window_hours: 3.0,
            sentinel_timer_secs: 90,
            shadow_kinds: vec![],
        }
    }

    /// A world whose sentinel has overrun its timer ten times over, read at `now`.
    fn overrun(now: u64) -> String {
        let mut snap = FlowSnapshot::halted(now);
        snap.halted = false;
        snap.export = Ok(());
        snap.sentinel = Ok(900);
        serde_json::to_string(&snap).unwrap()
    }

    fn rig() -> TaskRig {
        TaskRig::new(1, registration(config()))
            .unwrap()
            .double(OBSERVE, |_| Ok(overrun(1_000)))
            .double(STATUS, |_| Ok(String::new()))
            .double(MAIL, |_| Ok(String::new()))
    }

    #[test_id(t7jjjpk)]
    #[test]
    fn a_gap_is_mailed_once_and_the_carry_it_journaled_is_resumed_across_a_restart() {
        let mut rig = rig();
        let (_, stream, tick) = boot();
        rig.tick(stream, tick).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        assert_eq!(rigs::asked(&rig, MAIL), 1);
        assert_eq!(rigs::asked(&rig, STATUS), 1);
        assert!(rig.wide_set("reconciler_flow.mails"));
        assert!(rig.wide_set("reconciler_flow.held"));
        let carried: Carry = carried(rig.engine().projection(), &StreamKey(STREAM.into()), STATE);
        assert_eq!(carried.alerted.get("flow:sentinel-overrun"), Some(&1_000));
        rig.reopen(registration(config())).unwrap();
        rig.boot_again().unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 2, "the restart looks again");
        assert_eq!(
            rigs::asked(&rig, MAIL),
            1,
            "the alerted streak came back with the carry"
        );
    }

    #[test_id(tyltqzr)]
    #[test]
    fn the_copied_shadow_test_and_mail_digest_are_the_engines() {
        let kinds = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for (shadow, key) in [
            (kinds(&[]), "flow:backlog"),
            (kinds(&["*"]), "flow:backlog"),
            (kinds(&["flow:backlog"]), "flow:backlog"),
            (kinds(&["flow"]), "flow:backlog"),
            (kinds(&["flow:rework", "disk"]), "flow:backlog"),
        ] {
            assert_eq!(
                deciders::flow_watch::is_shadowed(&shadow, key),
                reconciler_engine::effect::is_shadowed(&shadow, key),
                "{shadow:?} {key}"
            );
        }
        for text in ["", "a", "{\"subject\":\"FLOW: gap — flow:backlog\"}"] {
            assert_eq!(
                deciders::flow_watch::fnv1a(text),
                runtime::event::fnv1a(text)
            );
        }
    }

    #[test_id(tamjpju)]
    #[test]
    fn the_call_the_decider_reads_is_the_sentinel_calls_stream() {
        assert_eq!(
            format!("task.{}", deciders::flow_watch::CALL),
            task_kernel::shape::SENTINEL_CALL_STREAM
        );
        let body = r#"{"task_limit":{"name":"t","limit":4,"held":1},"slot_refusal":"full","room_at_ms":5}"#;
        let decider: Called = serde_json::from_str(body).unwrap();
        let row: crate::Called = serde_json::from_str(body).unwrap();
        assert_eq!(
            (
                decider.task_limit.map(|t| (t.name, t.limit, t.held)),
                decider.slot_refusal
            ),
            (
                row.task_limit.map(|t| (t.name, t.limit, t.held)),
                row.slot_refusal
            )
        );
    }
}
