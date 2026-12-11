//! What the service gives each task group: the group's host trait over `Effects`, and what the
//! composition drives of the group's components.

pub mod cockpit;
pub mod issues;
pub mod landing;
pub mod pressure;
pub mod sentinel;
pub mod sweeps;
pub mod watch;
pub mod watchers;

include!(concat!(env!("OUT_DIR"), "/task_hosts.rs"));
