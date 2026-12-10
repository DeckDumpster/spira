//! The watchers that used to poll as scripts, now handlers that subscribe to events. A handler
//! here is pure: what the world looks like arrives as the outcome of an observe effect, and
//! what it has to say, and the conditions it holds, leave as `watch.publish`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod api_budget;
pub mod checks;
pub mod config;
pub mod duty_rows;
pub mod effects;
pub mod forge;
pub mod reconcile_host;
pub mod reconciler_config;
pub mod row_host;
pub mod rows;
pub mod standing;
pub mod wiki_git;
pub mod world;

pub use rows::{Config, Host, RuntimeWatchers};

include!(concat!(env!("OUT_DIR"), "/tasks.rs"));

/// Every part's classes in one array, so the group's table is one constant.
const fn concat_classes<const N: usize>(
    parts: &[&[(&'static str, runtime::pools::EffectClass)]],
) -> [(&'static str, runtime::pools::EffectClass); N] {
    let mut out = [("", runtime::pools::EffectClass::Store); N];
    let (mut part, mut n) = (0, 0);
    while part < parts.len() {
        let mut i = 0;
        while i < parts[part].len() {
            out[n] = parts[part][i];
            n += 1;
            i += 1;
        }
        part += 1;
    }
    out
}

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

    #[test_id(tgdju2f)]
    #[test]
    fn every_task_directory_holding_a_task_rs_is_compiled_into_the_group_beside_its_declaration() {
        let tasks = testkit::manifest_dir().join("tasks");
        let mut found: Vec<String> = std::fs::read_dir(&tasks)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|d| d.join("task.rs").is_file())
            .map(|d| d.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert!(
            !found.is_empty(),
            "no task directory under {}",
            tasks.display()
        );
        assert_eq!(TASK_DIRECTORIES, found);
        for dir in TASK_DIRECTORIES {
            assert!(
                tasks.join(dir).join("task.toml").is_file(),
                "{dir} declares no task"
            );
        }
    }

    #[test_id(tvk6shz)]
    #[test]
    fn every_class_a_task_declares_is_in_the_group_table_once() {
        use runtime::pools::EffectClass::{Forge, Git, Store};
        let planted: [_; 3] =
            concat_classes(&[&[("a.x", Store)], &[], &[("b.y", Git), ("b.z", Forge)]]);
        assert_eq!(planted, [("a.x", Store), ("b.y", Git), ("b.z", Forge)]);

        let declared: Vec<_> = CLASS_PARTS.iter().flat_map(|p| p.iter()).collect();
        assert!(!declared.is_empty(), "no task declares a class");
        assert_eq!(declared.len(), CLASSES.len());
        for (name, class) in declared {
            let held: Vec<_> = CLASSES.iter().filter(|(n, _)| n == name).collect();
            assert_eq!(held, [&(*name, *class)], "{name}");
        }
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
