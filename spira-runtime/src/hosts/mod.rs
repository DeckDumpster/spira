//! What the service gives each task group: the group's host trait over `Effects`, and what the
//! composition drives of the group's components.

pub mod alert;
pub mod batcher;
pub mod cockpit;
pub mod intake;
pub mod landing;
pub mod reconcile;
pub mod sentinel;
pub mod sweeps;
pub mod watch;
pub mod watchers;

include!(concat!(env!("OUT_DIR"), "/host_bindings.rs"));
