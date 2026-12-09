//! The cockpit and Concierge tasks: `cockpit.ensure`, `concierge.ensure` and `mail.wake`, with
//! the event shapes of the `mail.arrived`, `submission` and `unit.ran` sources. Each task's
//! module holds its own row; the sources' I/O stays with the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

pub use task_kernel::flow::{cadence_ms, pinned, Transition};

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));
pub use task_kernel::mail_arrived;
pub use task_kernel::submission;
pub use task_kernel::unit_ran;

/// What the Concierge's tasks ask of the host's effects.
pub trait Host: 'static {
    fn units(&self) -> Option<Arc<dyn runtime::units::Units>>;
}
