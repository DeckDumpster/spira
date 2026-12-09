//! Family G, the cockpit and Concierge: the rows and code live in `tasks_cockpit`; this is the
//! service's instance of them, with the I/O of the `mail.arrived` and `submission` sources.

pub use tasks_cockpit::*;

pub use crate::sources;

use super::Task;
use crate::{Effects, Settings};

pub mod mail_arrived;
pub mod submission;

pub static TASKS: &[Task] = Cockpit::<Settings, Effects>::TASKS;

impl Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn cockpit_view_dir(&self) -> &std::path::Path {
        &self.world.cockpit_view_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn snapshot_broker(&self) -> Option<std::path::PathBuf> {
        self.snapshot_broker.clone()
    }

    fn units(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }

    fn vm_pool(&self) -> Option<std::sync::Arc<round_vm::pool::Pool>> {
        self.vm_pool.clone()
    }

    fn cockpit_send(&self, topic: &str, payload: &serde_json::Value) -> Result<(), String> {
        Effects::cockpit_send(self, topic, payload)
    }

    fn send_alert(&self, input: &str) -> Result<String, String> {
        super::e::alert::send(self, input)
    }
}

/// What the composition requires of the snapshot's publisher.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Topic {
            family: spira_pub::topics::COCKPIT_SNAPSHOT,
            sample: spira_pub::topics::COCKPIT_SNAPSHOT,
        },
        drive: |h, _| h.run(cockpit_tier_60s::PUBLISH, "SP_PROBE=1\n").map(|_| ()),
    }]
}
