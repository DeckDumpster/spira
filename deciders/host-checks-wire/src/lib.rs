//! What the sentinel's host checks and the worker-host runners that act for them share: the
//! requests that restart a unit, note the sccache ledger, retry a deploy and publish the host
//! section. It declares no decider.

use decider::{Effect, Request};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::ACT_DEADLINE_MS;

/// The request that restarts one unit.
pub const UNIT_RESTART: &str = "sentinel-pass.unit_restart";
/// The request that notes the sccache server's health in the gate-death ledger.
pub const SCCACHE_NOTE: &str = "sentinel-pass.sccache_note";
/// The request that retries a failed landing deploy, or clears a marker the release in force carries.
pub const DEPLOY: &str = "sentinel-pass.deploy";
/// The request that publishes the pressure band and the host section.
pub const HOST_SECTION: &str = "sentinel-pass.host_section";

/// The longest a deploy retry may run: a release build or activation is bounded at thirty minutes
/// by the runner, and this leaves it a minute over that to report.
pub const DEPLOY_DEADLINE_MS: u64 = 1_860_000;

/// A request to `name`, keyed by what it names and when it was asked.
pub fn request(name: &str, what: &str, body: &impl Serialize, now_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key: format!("{name}:{what}:{now_ms}"),
        input: serde_json::to_string(body).unwrap_or_default(),
        deadline_ms: ACT_DEADLINE_MS,
    })
}

/// A unit to restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restart {
    pub unit: String,
}

impl Restart {
    pub fn effect(&self, now_ms: u64) -> Effect {
        request(UNIT_RESTART, &self.unit, self, now_ms)
    }
}

/// The sccache server's health as one pass saw it, for the gate-death ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SccacheNote {
    /// Epoch seconds.
    pub at: u64,
    pub wedged: bool,
    /// The flat build units, as the ledger names them.
    pub named: String,
}

impl SccacheNote {
    pub fn effect(&self, now_ms: u64) -> Effect {
        request(
            SCCACHE_NOTE,
            if self.wedged { "wedged" } else { "healthy" },
            self,
            now_ms,
        )
    }
}
