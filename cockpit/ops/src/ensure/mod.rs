//! `ensure-cockpit up|rotate|status` — the one command for the cockpit and the Concierge
//! session. See `cockpit/ops/DESIGN.md`.

pub mod cli;
pub mod conf;
pub mod follow;
pub mod handoff;
pub mod ports;
pub mod profiles;
pub mod provider;
pub mod real;
pub mod record;
pub mod rotate;
pub mod status;
pub mod transcript;
pub mod up;

#[cfg(test)]
mod tests;
