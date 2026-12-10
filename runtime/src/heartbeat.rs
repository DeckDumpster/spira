//! The heartbeat workflow: a memory-only timer that asks for one ping effect each time it
//! fires, but only when the engine has seen events past the ones the heartbeat itself wrote.

use crate::event::*;

pub const STREAM: &str = "runtime.heartbeat";
pub const HEARTBEAT: EventKindTag = "heartbeat";
pub const PING: &str = "heartbeat.ping";
pub const CHECK: &str = "heartbeat";

pub struct Heartbeat {
    pub interval_ms: u64,
    pub ping_deadline_ms: u64,
}

impl Heartbeat {
    pub fn registration(self) -> Registration {
        Registration::new(CHECK, self)
    }

    /// The first beat, handed to `Engine::start` each time the process starts.
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("heartbeat/boot", STREAM, EventKind::new(HEARTBEAT, "0"))
    }
}

impl Handler for Heartbeat {
    fn interests(&self) -> &[EventKindTag] {
        &[HEARTBEAT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let own = view.pushed(&ev.stream) as u64;
        let foreign = (view.total() as u64).saturating_sub(own);
        let seen: u64 = ev.kind.body.parse().unwrap_or(0);
        let advanced = foreign > seen;
        ctx.event().set("heartbeat.foreign_events", foreign);
        ctx.event().set("heartbeat.advanced", advanced);
        let mut cmds = vec![];
        if advanced {
            cmds.push(Command::Probe(EffectSpec {
                name: PING.into(),
                input: foreign.to_string(),
                deadline_ms: self.ping_deadline_ms,
                key: PING.into(),
            }));
        }
        cmds.push(Command::Timer {
            at: ev.at + self.interval_ms,
            kind: EventKind::new(HEARTBEAT, &foreign.max(seen).to_string()),
        });
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskrig::TaskRig;

    const PERIOD_MS: u64 = 60_000;

    fn rig() -> TaskRig {
        let (_, stream, kind) = Heartbeat::boot();
        let reg = Heartbeat {
            interval_ms: PERIOD_MS,
            ping_deadline_ms: 5_000,
        }
        .registration()
        .as_check();
        let mut rig = TaskRig::new(1, reg)
            .expect("rig boots")
            .double(PING, |_| Ok("status 200".into()));
        rig.tick(stream, kind).expect("boot beat");
        rig
    }

    fn pings(rig: &TaskRig) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| q.name == PING)
            .map(|q| q.input.clone())
            .collect()
    }

    #[test_id(tihqm28)]
    #[test]
    fn a_beat_with_nothing_heard_since_the_last_pings_nothing_and_arms_the_next() {
        let mut rig = rig();
        let before = pings(&rig).len();
        rig.advance(PERIOD_MS).unwrap();
        assert_eq!(pings(&rig).len(), before);
        assert_eq!(rig.engine().status().checks[0].name, CHECK);
    }

    #[test_id(tnrnk2d)]
    #[test]
    fn a_beat_pings_once_with_the_count_of_events_other_streams_heard() {
        let mut rig = rig();
        for n in 0..3 {
            rig.deliver("other", EventKind::new("x", &n.to_string()))
                .unwrap();
        }
        let before = pings(&rig).len();
        rig.advance(PERIOD_MS).unwrap();
        let got = pings(&rig);
        assert_eq!(got.len(), before + 1, "{got:?}");
        assert!(got.last().unwrap().parse::<u64>().unwrap() >= 3, "{got:?}");
    }

    #[test_id(tbwg21h)]
    #[test]
    fn the_status_lists_the_beat_as_a_check_with_its_last_run_outcome_and_next_due_and_not_as_a_task(
    ) {
        let mut rig = rig();
        rig.deliver("other", EventKind::new("x", "1")).unwrap();
        rig.advance(PERIOD_MS).unwrap();
        let status = rig.engine().status();
        assert!(status.tasks.is_empty(), "{:?}", status.tasks);
        let check = &status.checks[0];
        assert_eq!(check.name, CHECK);
        assert!(check.last_run_at.is_some());
        assert_eq!(check.outcome.as_deref(), Some("ok"));
        assert!(check.next_due_at.is_some());
    }

    #[test_id(t3vvrk1)]
    #[test]
    fn a_registration_not_marked_a_check_is_listed_among_the_tasks_and_not_the_checks() {
        let beat = |name: &str| {
            Registration::new(
                name,
                Heartbeat {
                    interval_ms: PERIOD_MS,
                    ping_deadline_ms: 5_000,
                },
            )
        };
        let rig = TaskRig::among(1, vec![beat("a-task"), beat("a-check").as_check()]).unwrap();
        let status = rig.engine().status();
        let names = |v: Vec<&String>| v.into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(
            names(status.tasks.iter().map(|t| &t.name).collect()),
            ["a-task"]
        );
        assert_eq!(
            names(status.checks.iter().map(|c| &c.name).collect()),
            ["a-check"]
        );
    }
}
