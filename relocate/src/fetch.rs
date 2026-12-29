//! What a restore needs of the backup and no more: the newest carried manifest and its files, the
//! newest control snapshot with its sum and the runs after it, each planning database's newest
//! manifest and the files it names, and the newest test registry.

use std::fs;
use std::path::Path;

use state_store_sqlite::durability::dolt;
use state_store_sqlite::durability::revlog::{
    parse_run_name, parse_snapshot_name, DAILY, DAILY_CHAIN, HOURLY, HOURLY_CHAIN, LATEST, REVLOG,
    SNAPSHOT, SUM,
};

use crate::bucket::Bucket;
use crate::host::Host;
use crate::ship::{Manifest, FILES, MANIFESTS};

pub const MANIFEST_FILE: &str = "carried.json";
pub const REGISTRY_FILE: &str = "test-registry.sqlite";
const REGISTRY_KEYS: &str = "test-registry-";

/// The kinds that come ahead of a destination's prefix.
pub const KINDS: [&str; 5] = [HOURLY, HOURLY_CHAIN, DAILY, DAILY_CHAIN, LATEST];

pub struct Fetch<'a> {
    pub bucket: &'a Bucket,
    pub host: &'a dyn Host,
    pub into: &'a Path,
}

impl Fetch<'_> {
    fn list(&self, kind: &str, dir: &str) -> Result<Vec<String>, String> {
        self.bucket.list(self.host, kind, dir)
    }

    fn get(&self, kind: &str, name: &str, to: &str) -> Result<(), String> {
        self.bucket.get(self.host, kind, name, &self.into.join(to))
    }

    /// The newest manifest of the five things; `None` for a backup that has none.
    pub fn carried(&self) -> Result<Option<Manifest>, String> {
        let Some(newest) = self.list("", MANIFESTS)?.pop() else {
            return Ok(None);
        };
        // A manifest downloaded by an interrupted run is not the newest one any more.
        let _ = fs::remove_file(self.into.join(MANIFEST_FILE));
        self.get("", &format!("{MANIFESTS}/{newest}"), MANIFEST_FILE)?;
        let manifest = read_manifest(self.into)?;
        for entry in manifest.iter().flat_map(|m| m.things.values()) {
            for sum in entry.files.values() {
                if sum.is_empty() || !sum.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!("the carried manifest names {sum:?}, not a hash"));
                }
                let name = format!("{FILES}/{sum}");
                self.get("", &name, &name)?;
            }
        }
        Ok(manifest)
    }

    /// The newest snapshot by revision, wherever its kind keeps it.
    pub fn control(&self) -> Result<(), String> {
        // Where a snapshot is, and where its sum and runs are.
        let places = [(HOURLY, HOURLY_CHAIN), ("", ""), (DAILY, DAILY_CHAIN)];
        let mut newest: Option<(u64, String, &str, &str)> = None;
        for (kind, chain) in places {
            for name in self.list(kind, SNAPSHOT)? {
                let Some(rev) = parse_snapshot_name(&name) else {
                    continue;
                };
                if newest.as_ref().is_none_or(|n| rev > n.0) {
                    newest = Some((rev, name, kind, chain));
                }
            }
        }
        let Some((rev, name, kind, chain)) = newest else {
            if self.list(LATEST, "")?.iter().any(|n| n == SNAPSHOT) {
                return self.get(LATEST, SNAPSHOT, LATEST);
            }
            return Err("the backup holds no snapshot of the control store".into());
        };
        let snapshot = format!("{SNAPSHOT}/{name}");
        self.get(kind, &snapshot, &snapshot)?;
        let sum = format!("{SUM}/{name}");
        self.get(chain, &sum, &sum)?;
        for chain in [HOURLY_CHAIN, ""] {
            for run in self.list(chain, REVLOG)? {
                if parse_run_name(&run).is_some_and(|(_, to)| to > rev) {
                    let key = format!("{REVLOG}/{run}");
                    self.get(chain, &key, &key)?;
                }
            }
        }
        fs::create_dir_all(self.into.join(REVLOG)).map_err(|e| e.to_string())
    }

    pub fn planning(&self, db: &str) -> Result<(), String> {
        let dir = format!("{db}/{}", dolt::MANIFESTS);
        let newest = self
            .list("", &dir)?
            .pop()
            .ok_or_else(|| format!("the backup holds no manifest of the database {db}"))?;
        let manifest = format!("{dir}/{newest}");
        self.get("", &manifest, &manifest)?;
        let text = fs::read_to_string(self.into.join(&manifest)).map_err(|e| e.to_string())?;
        let held = self.list("", &format!("{db}/{}", dolt::FILES))?;
        for wanted in dolt::table_files(&text)? {
            let file = held
                .iter()
                .find(|f| f.split('.').next() == Some(wanted.as_str()))
                .ok_or_else(|| {
                    format!("{db}: the manifest names {wanted} and the backup holds no file of it")
                })?;
            let key = format!("{db}/{}/{file}", dolt::FILES);
            self.get("", &key, &key)?;
        }
        Ok(())
    }

    /// Whether there was one to fetch.
    pub fn registry(&self) -> Result<bool, String> {
        let newest = self
            .list("", "archive")?
            .into_iter()
            .filter(|n| n.starts_with(REGISTRY_KEYS))
            .next_back();
        match newest {
            Some(n) => self
                .get("", &format!("archive/{n}"), REGISTRY_FILE)
                .map(|()| true),
            None => Ok(false),
        }
    }
}

pub fn read_manifest(from: &Path) -> Result<Option<Manifest>, String> {
    let path = from.join(MANIFEST_FILE);
    match fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}
