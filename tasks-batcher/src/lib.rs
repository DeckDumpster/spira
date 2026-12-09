//! The batcher task group: `batcher.local` and `batcher.forge`, each declared by its `task.toml`
//! and holding its own row, its effect classes and what it needs of the host.

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// Why a re-pin of `key` waits: the batcher is driving a round on a key it pins.
pub fn repin_hold(engine: &runtime::Engine, key: &str) -> Option<&'static str> {
    let driving = engine
        .carry_body(batcher_local::NAME, batcher_local::STATE)
        .is_some_and(|b| batcher_local::driving(&b));
    (driving && batcher_local::KEYS.contains(&key))
        .then_some("the batcher to finish the round it is driving")
}

/// What every batcher asks of the host's effects.
pub trait Host: 'static {
    fn refs(&self) -> &spira_pub::refs::RefBus;
}

#[cfg(test)]
mod rows {
    use crate::tests::{Nowhere, Pins};
    include!(concat!(env!("OUT_DIR"), "/task_rows.rs"));
}

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use std::path::Path;

    pub(crate) struct Pins(BTreeMap<String, String>);

    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue")
        }
        fn repo_map(&self) -> &Path {
            Path::new("repos.json")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    pub(crate) struct Nowhere;

    impl Host for Nowhere {
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!()
        }
    }

    #[test_id(t6i4ame)]
    #[test]
    fn each_row_runs_every_effect_it_declares_except_the_unit_ones_the_host_serves() {
        for t in crate::rows::ALL {
            let run: Vec<&str> = t.runners.iter().map(|(n, _)| *n).collect();
            let unrun: Vec<&&str> = t
                .effects
                .iter()
                .filter(|e| !run.contains(e) && !e.starts_with("unit."))
                .collect();
            assert!(unrun.is_empty(), "{}: no runner for {unrun:?}", t.name);
        }
    }

    #[test_id(tf8csch)]
    #[test]
    fn the_rows_pin_each_key_they_declare_and_a_missing_key_refuses_the_build() {
        let all: BTreeMap<String, String> = crate::rows::ALL
            .iter()
            .flat_map(|t| t.keys.iter().flat_map(|k| k.iter()))
            .map(|k| (k.to_string(), "1".to_string()))
            .collect();
        for t in crate::rows::ALL {
            assert!((t.build)(&Pins(all.clone())).name == t.name);
        }
        let refused =
            std::panic::catch_unwind(|| (crate::rows::ALL[0].build)(&Pins(BTreeMap::new())));
        assert!(refused.is_err());
    }

    #[test_id(tk4i5cv)]
    #[test]
    fn the_hand_offs_a_batcher_hears_wake_both_batcher_streams() {
        let all: BTreeMap<String, String> = crate::rows::ALL
            .iter()
            .flat_map(|t| t.keys.iter().flat_map(|k| k.iter()))
            .map(|k| (k.to_string(), "1".to_string()))
            .collect();
        let streams: Vec<&str> = crate::rows::ALL.iter().map(|t| (t.boot)().1).collect();
        for t in crate::rows::ALL {
            let heard = (t.build)(&Pins(all.clone())).handler.interests().to_vec();
            let wakes: Vec<_> = heard
                .iter()
                .filter(|tag| !task_kernel::shape::targets(tag).is_empty())
                .collect();
            assert!(!wakes.is_empty(), "{}: hears no hand-off", t.name);
            for tag in wakes {
                let to = task_kernel::shape::targets(tag);
                assert!(streams.iter().all(|s| to.contains(s)), "{}: {tag}", t.name);
            }
        }
    }
}
