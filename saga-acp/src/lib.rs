//! The Agent Client Protocol adapter: Spira is the client. It opens the session, puts the tool in
//! the mode that asks before it acts, prompts it, answers each permission request by the fences'
//! verdict, and writes the saga as the session runs. A tool with a hook of its own is judged
//! there too, before every call.

mod fences;
mod hook;
mod inbox;
mod session;
#[cfg(test)]
mod tests;
mod translate;
mod wire;

pub use fences::{Fences, HookFences, Verdict};
pub use hook::{Ask, HookSocket};
pub use inbox::{Inbox, Message, NoInbox, SpiraInbox};
pub use session::{run, End, Setup};
pub use wire::{ProcessWire, Recv, Wire};

/// The adapter's exit when the tool died, fell silent or spoke nonsense: the harness's failure,
/// never the work's.
pub const HARNESS_EXIT: u8 = 69;
