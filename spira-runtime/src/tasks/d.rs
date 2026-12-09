//! Family D, the watcher and alarm tasks: the rows and code live in `tasks_watch`; this is the
//! service's instance of them, and what the composition drives of them.

pub use tasks_watch::*;

pub mod acceptance;

use super::Task;
use crate::{Effects, Settings};

pub static TASKS: &[Task] = Watchers::<Settings, Effects>::TASKS;

impl Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, spira_pub::PubError> {
        self.dial.publisher(name)
    }

    fn say_stop(&self, stop: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(stop)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        Effects::once(self, key, act)
    }

    fn exec_program(&self, id: &str, bound_ms: u64) -> (i32, String) {
        crate::broker_host::exec_program(id, bound_ms)
    }
}

impl WatchSettings for Settings {
    fn cockpit_view_dir(&self) -> &std::path::Path {
        &self.world.cockpit_view_dir
    }
}

/// What the composition drives of the watchers, and what each delivers outside the process.
pub mod declared {
    use crate::compose::{run_with, Declared, Delivery};
    use tasks_watch::{watch_perf, watch_runtime, watch_tower};

    pub fn watch_perf() -> Vec<Declared> {
        vec![Declared {
            delivers: Delivery::Metric(perf_watch::PROBE_SECONDS),
            drive: |hosted, _| {
                run_with(
                    hosted,
                    watch_perf::METRICS,
                    &[watch_perf::Timing {
                        name: "composition".into(),
                        micros: 1,
                        ..watch_perf::Timing::default()
                    }],
                )
            },
        }]
    }

    pub fn watch_runtime() -> Vec<Declared> {
        vec![Declared {
            delivers: Delivery::Metric("spira_runtime_watch_cannot_check"),
            drive: |hosted, _| {
                run_with(
                    hosted,
                    watch_runtime::METRICS,
                    &watch_runtime::Metrics {
                        cannot_check: 1,
                        filed: 1,
                    },
                )
            },
        }]
    }

    pub fn watch_tower() -> Vec<Declared> {
        vec![Declared {
            delivers: Delivery::Topic {
                family: spira_pub::persona::OPS_TOPIC,
                sample: spira_pub::persona::OPS_TOPIC,
            },
            drive: |hosted, _| {
                let sweep = watch_tower::Prompt {
                    text: "probe".into(),
                    lapsed_now: None,
                };
                run_with(hosted, watch_tower::PROMPT, &sweep)
            },
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0mi3dh)]
    #[test]
    fn the_service_registers_every_family_d_row() {
        let names: Vec<_> = TASKS.iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                broker_exec::NAME,
                watch_skew::NAME,
                watch_perf::NAME,
                watch_sop_lint::NAME,
                watch_mend::NAME,
                watch_refusals::NAME,
                watch_runtime::NAME,
                watch_tower::NAME,
            ]
        );
    }
}
