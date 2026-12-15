//! The record of a testenv fixture container an ordinary pass may have to remove: written by
//! testenv before the container starts, read by `round-vm reap-checks` and a host pass's stop.

use crate::container_backend::Backend;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// Set by the ordinary round script to the pass's home; testenv records only when it is set.
pub const PASS_HOME_ENV: &str = "ROUND_PASS_HOME";

/// Asks `testenv container up` to record what it starts: the round script's own fixture. A
/// warm spare is booted without it, and outlives the pass.
pub const RECORD_UP_ENV: &str = "ROUND_PASS_RECORD_UP";

/// Under a pass's home. A directory of its own: the check records beside it are shell files.
pub const RECORDS: &str = "round-containers/fixtures";

/// Under a pass's home: the home its attribution reruns record under. They run beside the pass
/// script and nothing that ends it ends them.
pub const RERUN_HOME: &str = "round-reruns";

const CID: &str = "cid";

pub fn dir(home: &Path) -> PathBuf {
    home.join(RECORDS)
}

/// Records that `owner` is about to run `container` on `backend`.
pub fn create(home: &Path, container: &str, owner: u32, backend: &Backend) -> io::Result<PathBuf> {
    let dir = dir(home);
    std::fs::create_dir_all(&dir)?;
    let record = dir.join(format!("{container}.{owner}"));
    let endpoint = match backend {
        Backend::Podman => "",
        Backend::Docker { endpoint } => endpoint,
    };
    std::fs::write(&record, format!("{}\n{endpoint}\n", backend.name()))?;
    // Left by an earlier run of the same name and pid; a client refuses to overwrite it.
    remove_if_there(&cid_file(&record))?;
    Ok(record)
}

/// Where the client writes the container's ID.
pub fn cid_file(record: &Path) -> PathBuf {
    let mut name = record.as_os_str().to_owned();
    name.push(".");
    name.push(CID);
    PathBuf::from(name)
}

/// The records under `home`, sorted.
pub fn all(home: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir(home)) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension() != Some(OsStr::new(CID)) {
            records.push(path);
        }
    }
    records.sort();
    Ok(records)
}

/// The name the container was recorded under.
pub fn container(record: &Path) -> String {
    record
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The pid of the testenv that made the record.
pub fn owner(record: &Path) -> Option<u32> {
    record.extension()?.to_str()?.parse().ok()
}

/// The recorded ID; `None` while no client has written one.
pub fn id(record: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(cid_file(record)) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|id| !id.is_empty())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn set_id(record: &Path, id: &str) -> io::Result<()> {
    std::fs::write(cid_file(record), id)
}

/// The recorded daemon: never the one declared now.
pub fn daemon(record: &Path) -> Result<Backend, String> {
    let text = std::fs::read_to_string(record).map_err(|e| format!("{}: {e}", record.display()))?;
    let mut lines = text.lines();
    let mut line = || lines.next().unwrap_or_default();
    Backend::parse(line(), line()).map_err(|e| format!("{}: {e}", record.display()))
}

/// Drops the record. Only for a container the daemon has said it no longer holds.
pub fn remove(record: &Path) -> io::Result<()> {
    remove_if_there(&cid_file(record))?;
    remove_if_there(record)
}

fn remove_if_there(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether a failed `container inspect` is the daemon saying it holds no such container; any
/// other failure says nothing about it.
pub fn says_no_such(said: &str) -> bool {
    let said = said.to_lowercase();
    said.contains("no such container") || said.contains("no such object")
}
