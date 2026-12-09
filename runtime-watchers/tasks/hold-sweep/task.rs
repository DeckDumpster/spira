mod row;
pub use row::{TaskRow, CLASSES};
pub use crate::standing::hold_sweep::*;

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn hold_sweep_observe(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_record(&self, input: &str) -> Result<String, String>;
}
