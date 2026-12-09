//! The facts a decider declared, fetched from the lifecycle store's door for the scheduler.

use std::path::PathBuf;

use decider::{Ask, Facts, LiveItem};
use runtime::facts::FactSource;
use serde_json::Value;

pub struct StoreFacts {
    pub lc_socket: PathBuf,
}

impl StoreFacts {
    /// A read the in-process view holds is answered from it (a stale view refuses, it never
    /// reaches the store); anything else goes to the store's socket.
    fn read(&self, argv: &[&str]) -> Result<String, String> {
        match store_view::held_read(argv) {
            Some(held) => held.map_err(|e| e.to_string()),
            None => task_kernel::world::lc_call(&self.lc_socket, argv).map_err(|e| e.to_string()),
        }
    }

    fn live(&self) -> Result<Vec<LiveItem>, String> {
        let listed = self.read(&["list", "--live"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        live_items(&listed)
    }
}

impl FactSource for StoreFacts {
    fn fetch(&self, _task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = Facts::default();
        for ask in asks {
            match ask {
                Ask::LiveLifecycle => facts.live = self.live()?,
            }
        }
        Ok(facts)
    }
}

/// The live list as the store prints it, as the rows a decider is given.
pub fn live_items(listed: &str) -> Result<Vec<LiveItem>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(listed).map_err(|e| format!("live list unparsed: {e}"))?;
    rows.iter().map(live_item).collect()
}

fn live_item(r: &Value) -> Result<LiveItem, String> {
    let id = r["bead_id"]
        .as_str()
        .ok_or_else(|| format!("live row without a bead_id: {r}"))?;
    let builder_claims: u32 = match &r["builder_claims"] {
        Value::String(s) => s
            .trim()
            .parse()
            .map_err(|e| format!("{id}: builder_claims {s:?} unparsed: {e}"))?,
        Value::Number(n) => n
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("{id}: builder_claims {n} unparsed"))?,
        other => return Err(format!("{id}: builder_claims is {other}, not a number")),
    };
    let session_ends = r["session_ends"]
        .as_array()
        .ok_or_else(|| format!("{id}: session_ends is {}, not a list", r["session_ends"]))?
        .clone();
    Ok(LiveItem {
        id: id.to_string(),
        builder_claims,
        session_ends,
    })
}
