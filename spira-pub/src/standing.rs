//! What stops work, retained on the broker: `world/state` and `stop/<scope>`. A writer calls here
//! after changing a file in the run directory (or the store's incoming hold), and what is
//! published is what that record then says. It stays authoritative, so a publish that fails is
//! logged and changes nothing.

use std::io::ErrorKind;
use std::path::Path;

use serde_json::{json, Value};
use spira_config::{holds, scoped_stop};

use crate::report::{Bus, Reporter};
use crate::topics;

fn say(to: &Reporter, topic: &str, value: Option<Value>) {
    if to.bus == Bus::Off {
        return;
    }
    if let Err(e) = to.retain(topic, value.as_ref()) {
        eprintln!("{}: {topic} not delivered: {e}", to.name);
    }
}

/// What the stop file holds, or `None` when there is none. One that cannot be read still stands.
fn standing(file: &Path) -> Option<Value> {
    match std::fs::read_to_string(file) {
        Ok(text) => {
            Some(serde_json::from_str(&text).unwrap_or_else(|_| json!({"text": text.trim()})))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => Some(json!({"unreadable": e.to_string()})),
    }
}

/// `world/state` as the stamps under `run` now have it, with who changed them and why.
pub fn world(to: &Reporter, run: &Path, by: &str, why: &str) {
    let stamped = |name: &str| run.join(name).exists();
    let state = if stamped("world.halted") {
        "halted"
    } else if stamped("world.draining") {
        "draining"
    } else {
        "running"
    };
    let mut planes: Vec<String> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_prefix("world.halted.").map(str::to_string))
        .collect();
    if stamped("world.halted") {
        planes.push("work".to_string());
    }
    planes.sort();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let value = json!({"state": state, "by": by, "why": why, "at": at, "halted_planes": planes});
    say(to, topics::WORLD_STATE, Some(value));
}

/// `repo`'s scoped stop as a topic and its value, `None` when no stop stands.
pub fn repo_stop_now(run: &Path, repo: &str) -> (String, Option<Value>) {
    let file = scoped_stop::dir(run).join(format!("repo-{repo}.json"));
    (topics::stop(repo), standing(&file))
}

/// `stop/<repo>`: `repo`'s scoped stop, cleared when none stands.
pub fn repo_stop(to: &Reporter, run: &Path, repo: &str) {
    let (topic, value) = repo_stop_now(run, repo);
    say(to, &topic, value);
}

/// `stop/reserve-<bead>`: `bead`'s reservation.
pub fn reservation(to: &Reporter, run: &Path, bead: &str) {
    let name = format!("reserve-{bead}");
    let file = scoped_stop::dir(run).join(format!("{name}.json"));
    say(to, &topics::stop(&name), standing(&file));
}

/// One overload hold as a topic and its value, `None` when it does not stand.
pub fn hold_now(run: &Path, id: &str) -> (String, Option<Value>) {
    let file = holds::dir(run).join("standing").join(format!("{id}.json"));
    (topics::stop(id), standing(&file))
}

/// `stop/<hold id>`: one overload hold.
pub fn hold(to: &Reporter, run: &Path, id: &str) {
    let (topic, value) = hold_now(run, id);
    say(to, &topic, value);
}

/// `stop/incoming`: the incoming hold, which the lifecycle store keeps; `None` clears it.
pub fn incoming(to: &Reporter, switch: Option<Value>) {
    say(to, &topics::stop("incoming"), switch);
}

/// `stop/<file name>`: the capacity pause kept in `file`, which names its rune and account.
pub fn capacity(to: &Reporter, file: &Path) {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    say(to, &topics::stop(name), standing(file));
}
