//! The sweep: gather (`collect`), render, and the threshold escalations over what was
//! gathered. The scheduler's `watch.tower` task decides what to write and raise.
//! Field-by-field source map lives on `SweepData` and in `render::render`'s doc comment.

pub mod cfg;
pub mod collect;
pub use watchtower_dues as dues;
pub mod escalate;
pub mod render;

pub use cfg::Cfg;
pub use collect::{collect, SweepData};
