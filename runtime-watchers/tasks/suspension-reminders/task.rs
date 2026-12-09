mod row;
pub use row::{TaskRow, CLASSES};
pub use crate::standing::suspension_reminders::*;

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String>;
    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String>;
}
