//! The Claude Code adapter: the one place Claude Code's own output is read. It turns that output
//! into a saga as the session runs, and hands the sign-in's usage lines on.

mod chat;
mod hook;
mod translate;
mod usage;

pub mod lines;

pub use chat::{hook_stop, last_turn, Stopping, Turn};
pub use hook::{hook_agent, hook_call, hook_session};
pub use translate::{translate, translate_file, Translator, TOOL};
pub use usage::{Pump, UsageTail};

/// The flags that make Claude Code report what [`Translator`] reads. `partial` also streams the
/// reply as it is written, which is the sign of life a long answer gives.
pub fn launch_flags(partial: bool) -> Vec<String> {
    let mut a = vec!["--output-format", "stream-json", "--verbose"];
    if partial {
        a.extend(["--include-partial-messages", "--include-hook-events"]);
    }
    a.into_iter().map(String::from).collect()
}
