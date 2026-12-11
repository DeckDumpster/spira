//! The checks the engine runs for itself: `heartbeat`, `topic-feed` and the engine half of
//! `wake-audit`. No task row lives here.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod checks;
pub mod effects;

pub use task_kernel::answers::*;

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
