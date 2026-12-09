//! The real event sources that read no task row; `spira-runtime`'s `sources` re-exports them
//! beside the ones that do.

pub mod files;
pub mod funnel;
pub mod margin_changed;
pub mod topic;
pub mod watch;
