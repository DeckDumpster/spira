//! cockpit-ops — the ops dashboard pane, the tmux layout it lives in, and the bead-answer
//! plumbing beside it.
//!
//! Replaces `cockpit/health.sh`, `cockpit/layout.sh`, `cockpit/rebuild.sh`,
//! `cockpit/resolve.sh` and `cockpit/reply.sh` (sp-llbmi). See `DESIGN.md`.
//!
//! One crate, five binaries (`health`, `layout`, `rebuild`, `resolve`, `reply`), because the
//! five scripts already shared one concern — the cockpit that is on screen right now — and a
//! crate per script would give one idea five copies.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod biasview;
pub mod blockers;
pub mod classify;
pub mod conf;
pub mod db;
pub mod ensure;
pub mod health;
pub mod layout;
pub mod lcgather;
pub mod lcio;
pub mod lcpane;
pub mod lctui;
pub mod lcview;
pub mod narrow;
pub mod procfs;
pub mod rebuild;
pub mod remote;
pub mod reply;
pub mod resolve;
pub mod sections;
pub mod snapshot;
pub mod tmux;
pub mod tmux_env;
