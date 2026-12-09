//! The watchers that used to poll as scripts, now handlers that subscribe to events. A handler
//! here is pure: what the world looks like arrives as the outcome of an observe effect, and
//! what it has to say, and the conditions it holds, leave as `watch.publish`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod api_budget;
pub mod asks;
pub mod bead_sweep;
pub mod brain_dirty;
pub mod claim_count;
pub mod config;
pub mod cr_cadence;
pub mod deploy_verdict;
pub mod design_asks;
pub mod duty_rows;
pub mod effects;
pub mod forge;
pub mod forge_hook;
pub mod margin_comments;
pub mod overrides;
pub mod publish_backlog;
pub mod readiness_dependents;
pub mod reconcile_host;
pub mod reconciler;
pub mod reconciler_flow;
pub mod reconciler_rows;
pub mod review_topics;
pub mod row_host;
pub mod rows;
pub mod skuld_drafts;
pub mod standing;
pub mod steward_change;
pub mod supersede_duty;
pub mod topic_feed;
pub mod wake_audit;
pub mod wiki_git;
pub mod world;
pub mod writer_grants;

pub use rows::{Config, Host, RuntimeWatchers};

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("asks.observe", Store),
        ("bead-sweep.observe", Store),
        ("bead-sweep.repair", Store),
        ("brain-dirty.observe", Git),
        ("design-asks.observe", Host),
        ("forge-hook.funnel-returned", Host),
        ("cr-cadence.observe", Host),
        ("cr-cadence.open", Host),
        ("deploy.verdict.observe", Forge),
        ("margin.deliver", Host),
        ("margin.publish", Host),
        ("operator.note", Store),
        ("overrides.apply", Host),
        ("readiness-dependents.look", Store),
        ("readiness-dependents.run", Store),
        ("publish-backlog.observe", Git),
        ("flow.watch.mail", Store),
        ("flow.watch.observe", Store),
        ("flow.watch.status", Store),
        ("reconciler.pass", Store),
        ("hold-sweep.observe", Host),
        ("hold-sweep.record", Host),
        ("suspension-reminders.mail", Store),
        ("suspension-reminders.observe", Host),
        ("claim-count.observe", Store),
        ("topic-feed.activating", Host),
        ("wake-audit.reads", Store),
        ("skuld-drafts.observe", Store),
        ("steward-change.act", Store),
        ("steward-change.observe", Store),
        ("supersede-duty.act", Store),
        ("supersede-duty.observe", Store),
        ("writer-grants.observe", Store),
    ]
};
pub use task_kernel::answers::*;

/// What the sentinel call's carried state says of the task room, read without linking the call.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Called {
    pub room_since_ms: Option<u64>,
    pub room_at_ms: Option<u64>,
    pub task_limit: Option<sentinel::plan::TaskLimit>,
    pub slot_refusal: Option<String>,
}

pub fn called(view: &runtime::event::Projection) -> Called {
    carried(
        view,
        &runtime::event::StreamKey(task_kernel::shape::SENTINEL_CALL_STREAM.into()),
        task_kernel::shape::SENTINEL_CALL_STATE,
    )
}

pub use task_kernel::civil::civil;

pub use task_kernel::time::iso8601;

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbmylcb)]
    #[test]
    fn epoch_seconds_render_as_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test_id(tr6w5g1)]
    #[test]
    fn the_sentinel_call_carry_is_read_without_the_call_linked() {
        let called: Called = serde_json::from_str(
            r#"{"state":"x","room_at_ms":9,"slot_refusal":"full","unknown":[1]}"#,
        )
        .unwrap();
        assert_eq!(
            (called.room_at_ms, called.slot_refusal.as_deref()),
            (Some(9), Some("full"))
        );
    }
}

#[cfg(test)]
pub(crate) mod rigs {
    use runtime::event::{EventKind, Registration};
    use runtime::taskrig::TaskRig;

    /// A row booted alone on virtual time; `observe` names its probe and `world` is what it answers.
    pub fn watching(
        reg: Registration,
        observe: &'static str,
        world: impl Fn() -> String + Send + Sync + 'static,
    ) -> TaskRig {
        TaskRig::new(1, reg)
            .expect("rig boots")
            .double(observe, move |_| Ok(world()))
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()))
    }

    pub fn tick(rig: &mut TaskRig, stream: &str, tag: &'static str) {
        rig.tick(stream, EventKind::new(tag, "")).expect("tick");
    }

    /// The inputs of every `watch.publish` the row asked for, in order.
    pub fn publishes(rig: &TaskRig) -> Vec<serde_json::Value> {
        rig.requested()
            .iter()
            .filter(|q| q.name == task_kernel::answers::WATCH_PUBLISH)
            .map(|q| serde_json::from_str(&q.input).expect("publish input is json"))
            .collect()
    }

    /// Every subject set by a publish, in order.
    pub fn set_subjects(rig: &TaskRig) -> Vec<String> {
        publishes(rig)
            .iter()
            .flat_map(|p| {
                p["set"]
                    .as_object()
                    .map(|o| o.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default()
            })
            .collect()
    }

    pub fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == name).count()
    }
}

#[cfg(test)]
pub(crate) mod scene {
    use runtime::event::*;

    /// A projection built by hand: the carried state, the effects a row asked for and how they ended.
    pub struct Scene {
        pub view: Projection,
        pub stream: StreamKey,
        n: u64,
    }

    impl Scene {
        pub fn on(stream: &str) -> Scene {
            Scene {
                view: Projection::default(),
                stream: StreamKey(stream.into()),
                n: 0,
            }
        }

        fn event(&mut self, kind: EventKind, at: u64, cause: Option<EventId>) -> Event {
            self.n += 1;
            let ev = Event {
                id: EventId(format!("s{}", self.n)),
                stream: self.stream.clone(),
                kind,
                at,
                cause,
                correlation: CorrelationId(format!("c{}", self.n)),
            };
            self.view.push(&ev);
            ev
        }

        pub fn carrying(mut self, tag: &str, body: &str) -> Scene {
            self.event(EventKind::new(tag, body), 0, None);
            self
        }

        pub fn hear(&mut self, tag: &str, body: &str, at: u64) -> Event {
            self.event(EventKind::new(tag, body), at, None)
        }

        /// The outcome `tag` of an effect that was asked as `spec`, heard at `at`.
        pub fn outcome(&mut self, spec: &EffectSpec, tag: &str, body: &str, at: u64) -> Event {
            let req = serde_json::json!({ "spec": spec }).to_string();
            let asked = self.event(EventKind::new(EFFECT_REQUESTED, &req), at, None);
            self.event(EventKind::new(tag, body), at, Some(asked.id))
        }

        pub fn handle(&self, h: &impl Handler, ev: &Event) -> Vec<Command> {
            h.handle(&Ctx::new(ev.at, 1), &self.view, ev)
        }
    }

    pub fn dues(cmds: &[Command]) -> Vec<u64> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Due { at } => Some(*at),
                _ => None,
            })
            .collect()
    }

    pub fn timers(cmds: &[Command]) -> Vec<(u64, String)> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Timer { at, kind } => Some((*at, kind.tag.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn emits(cmds: &[Command]) -> Vec<EventKind> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Emit(k) => Some(k.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn notes(cmds: &[Command]) -> Vec<EventKind> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Note(k) => Some(k.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn emits_to(cmds: &[Command]) -> Vec<(String, EventKind)> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::EmitTo { stream, kind } => Some((stream.0.clone(), kind.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn effects(cmds: &[Command]) -> Vec<EffectSpec> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Effect(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn probes(cmds: &[Command]) -> Vec<EffectSpec> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Probe(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }
}
