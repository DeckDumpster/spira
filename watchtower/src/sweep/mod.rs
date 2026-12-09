//! The sweep's configuration and the times its readings next change; the readings themselves are
//! taken by the source program, and the deciders judge them.

pub mod cfg;
pub use watchtower_dues as dues;

pub use cfg::Cfg;
