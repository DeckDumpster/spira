//! The cockpit snapshot on [`topics::COCKPIT_SNAPSHOT`]: what its writer publishes, and the one
//! way every reader takes it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::{configured_socket, topics::COCKPIT_SNAPSHOT, Retained};

/// The longest a read waits for the broker to hand over what it retains.
const WAIT: Duration = Duration::from_secs(2);

/// The payload carrying `body`.
pub fn payload(body: &str) -> Value {
    Value::String(body.to_string())
}

/// The snapshot retained on the broker at `socket`, from the one subscription this process keeps
/// there. A broker that cannot be vouched for, or that holds no snapshot, is an error: never an
/// empty snapshot.
pub fn read(socket: &Path) -> Result<String, String> {
    let values = mirror(socket)?.values(if socket.exists() {
        WAIT
    } else {
        Duration::ZERO
    })?;
    let held = values
        .get(COCKPIT_SNAPSHOT)
        .ok_or_else(|| format!("no snapshot is retained on {COCKPIT_SNAPSHOT}"))?;
    serde_json::from_slice(held)
        .map_err(|e| format!("{COCKPIT_SNAPSHOT} does not hold a snapshot: {e}"))
}

/// [`read`] once this process's own subscription holds a snapshot satisfying `until`. A test that
/// has just published one waits here: a second subscription says nothing of what this one heard.
pub fn read_when(
    socket: &Path,
    wait: Duration,
    until: impl Fn(&str) -> bool,
) -> Result<String, String> {
    let of = |values: &crate::Values| {
        let held = values.get(COCKPIT_SNAPSHOT)?;
        serde_json::from_slice::<String>(held).ok()
    };
    let values = mirror(socket)?.wait_for(wait, |v| of(v).is_some_and(|s| until(&s)))?;
    of(&values).ok_or_else(|| format!("no snapshot is retained on {COCKPIT_SNAPSHOT}"))
}

/// [`read`] from the broker `cfg` names.
pub fn read_configured(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<String, String> {
    let socket = configured_socket(cfg).map_err(|e| e.to_string())?;
    read(Path::new(&socket))
}

fn mirror(socket: &Path) -> Result<Arc<Retained>, String> {
    static MIRRORS: Mutex<BTreeMap<PathBuf, Arc<Retained>>> = Mutex::new(BTreeMap::new());
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    let mut mirrors = MIRRORS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(held) = mirrors.get(socket) {
        return Ok(held.clone());
    }
    // The broker drops the older of two clients sharing an id.
    let id = format!(
        "cockpit-read-{}-{}",
        std::process::id(),
        STARTED.fetch_add(1, Ordering::Relaxed)
    );
    let made = Arc::new(Retained::on(socket, COCKPIT_SNAPSHOT, &id)?);
    mirrors.insert(socket.to_path_buf(), made.clone());
    Ok(made)
}
