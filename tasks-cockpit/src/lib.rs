//! The cockpit and Concierge tasks: `cockpit.ensure`, `concierge.ensure` and `mail.wake`, with
//! the event shapes of the `mail.arrived`, `submission` and `unit.ran` sources. Each task's
//! module holds its own row; the sources' I/O stays with the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub use task_kernel::flow::{cadence_ms, pinned, Transition};

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));
pub use task_kernel::mail_arrived;
pub use task_kernel::submission;
pub use task_kernel::unit_ran;
