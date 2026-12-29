//! The five things, uploaded when they change. A file is stored once under its SHA-256 and each
//! change adds a manifest under a new name, so nothing is ever overwritten.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use state_store_sqlite::durability::put::{PutNew, Uploader};

use crate::carry::{Source, Thing, THINGS};

/// Under the destination's prefix, and outside every kind the bucket expires.
pub const FILES: &str = "carried/files";
pub const MANIFESTS: &str = "carried/manifests";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Relative path to SHA-256.
    pub files: BTreeMap<String, String>,
    pub dirs: Vec<String>,
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    /// The sending machine's home directory, which its paths are written under.
    pub home: String,
    pub things: BTreeMap<Thing, Entry>,
    /// What could not be read, and why.
    pub lacking: BTreeMap<Thing, String>,
}

/// What the destination holds: a hash per line, appended as each file goes up.
const SENT: &str = "sent";
/// The digest of the last manifest it was given.
const LAST: &str = "last";

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn put_once(up: &Uploader, staged: &Path, bytes: &[u8], name: &str) -> Result<(), String> {
    fs::write(staged, bytes).map_err(|e| format!("{}: {e}", staged.display()))?;
    match up.put_new(staged, name) {
        Ok(()) | Err(PutNew::Exists) => Ok(()),
        Err(PutNew::Failed(e)) => Err(format!("{name}: {e}")),
    }
}

/// `state` remembers what this destination holds; `now` names the manifest. Returns what was said.
pub fn ship(
    source: &Source,
    home: &str,
    up: &Uploader,
    state: &Path,
    now: u64,
) -> Result<String, String> {
    fs::create_dir_all(state).map_err(|e| format!("{}: {e}", state.display()))?;
    let held = |name: &str| match fs::read_to_string(state.join(name)) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", state.join(name).display())),
    };
    let mut sent: BTreeSet<String> = held(SENT)?.lines().map(String::from).collect();
    let last = held(LAST)?;
    let mut ledger = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join(SENT))
        .map_err(|e| format!("{}: {e}", state.join(SENT).display()))?;
    let staged = state.join("staged");
    let mut manifest = Manifest {
        home: home.to_string(),
        ..Manifest::default()
    };
    let mut uploaded = 0;
    for thing in THINGS {
        let got = match source.collect(thing) {
            Ok(got) => got,
            Err(e) => {
                manifest.lacking.insert(thing, e);
                continue;
            }
        };
        let mut entry = Entry {
            dirs: got.dirs,
            left_out: got.left_out,
            ..Entry::default()
        };
        for (rel, content) in got.files {
            let bytes = match content.bytes() {
                Ok(b) => b,
                // Mail moves while it is read: a file gone by now is in the next run.
                Err(_) if thing == Thing::Mail => continue,
                Err(e) => return Err(e),
            };
            let sum = sha256(&bytes);
            if !sent.contains(&sum) {
                put_once(up, &staged, &bytes, &format!("{FILES}/{sum}"))?;
                writeln!(ledger, "{sum}").map_err(|e| format!("{SENT}: {e}"))?;
                sent.insert(sum.clone());
                uploaded += 1;
            }
            entry.files.insert(rel, sum);
        }
        manifest.things.insert(thing, entry);
    }
    let text = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    let digest = sha256(&text);
    let mut said = if digest == last {
        "unchanged since the last upload".to_string()
    } else {
        let name = format!("{MANIFESTS}/{now:012}-{}", &digest[..12]);
        put_once(up, &staged, &text, &name)?;
        spira_config::write_atomic(&state.join(LAST), &digest)
            .map_err(|e| format!("{LAST}: {e}"))?;
        format!("uploaded {uploaded} file(s) and manifest {name}")
    };
    let _ = fs::remove_file(&staged);
    // A backup that lacks one of the five is a failed backup.
    if let Some((thing, why)) = manifest.lacking.iter().next() {
        said = format!("{said}, but {} could not be read: {why}", thing.what());
        return Err(said);
    }
    Ok(said)
}
