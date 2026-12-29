//! The ledger of failed git steps, shared by both screens. A step that fails the same way twice
//! stops its item until the ledger file is removed; neither time is a red or a send-back.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const TRIES: u64 = 2;

/// One item a failed git step kept from being screened, with git's own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub id: String,
    pub tip: String,
    pub why: String,
}

#[derive(Clone, Default)]
struct Entry {
    repo: String,
    tip: String,
    why: String,
    tries: u64,
    noted: bool,
    told: bool,
}

pub struct Ledger {
    path: PathBuf,
}

impl Ledger {
    pub fn new(run: &Path) -> Ledger {
        Ledger {
            path: run.join("sift").join("faults.json"),
        }
    }

    fn read(&self) -> BTreeMap<String, Entry> {
        let v: Value = fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let text = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_string();
        v.as_object()
            .into_iter()
            .flatten()
            .map(|(id, e)| {
                let entry = Entry {
                    repo: text(e, "repo"),
                    tip: text(e, "tip"),
                    why: text(e, "why"),
                    tries: e["tries"].as_u64().unwrap_or(0),
                    noted: e["noted"].as_bool().unwrap_or(false),
                    told: e["told"].as_bool().unwrap_or(false),
                };
                (id.clone(), entry)
            })
            .collect()
    }

    fn write(&self, entries: &BTreeMap<String, Entry>) -> Result<(), String> {
        let v: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(id, e)| {
                let body = json!({"repo": e.repo, "tip": e.tip, "why": e.why, "tries": e.tries, "noted": e.noted, "told": e.told});
                (id.clone(), body)
            })
            .collect();
        crate::store::write_atomic(&self.path, &Value::Object(v).to_string())
    }

    /// Whether `id` at `tip` is not to be tried again.
    pub fn stopped(&self, id: &str, tip: &str) -> bool {
        self.read()
            .get(id)
            .is_some_and(|e| e.tip == tip && e.tries >= TRIES)
    }

    pub fn has(&self, id: &str) -> bool {
        self.read().contains_key(id)
    }

    /// Whether any item of `repo` has a failure on record.
    pub fn holds(&self, repo: &str) -> bool {
        self.read().values().any(|e| e.repo == repo)
    }

    /// Whether `repo` has a message still to send or a record of an item no longer in `live`.
    pub fn owes(&self, repo: &str, live: &[String]) -> bool {
        self.read()
            .iter()
            .any(|(id, e)| e.repo == repo && (e.tries >= TRIES && !e.told || !live.contains(id)))
    }

    /// Records one pass over `repo`: `faults` failed, `cleared` were screened, and only the items
    /// in `live`, when the caller knows them all, are still waiting. `note` writes on an item, once for each new failure.
    pub fn record(
        &self,
        repo: &str,
        faults: &[Fault],
        cleared: &[String],
        live: Option<&[String]>,
        note: &mut dyn FnMut(&str, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut entries = self.read();
        entries.retain(|id, e| {
            e.repo != repo || (live.is_none_or(|l| l.contains(id)) && !cleared.contains(id))
        });
        let mut errors = Vec::new();
        for f in faults {
            let e = entries.entry(f.id.clone()).or_default();
            if e.tip != f.tip || e.why != f.why {
                *e = Entry {
                    repo: repo.to_string(),
                    tip: f.tip.clone(),
                    why: f.why.clone(),
                    ..Entry::default()
                };
            }
            e.tries += 1;
            if !e.noted {
                let text = format!(
                    "Sift could not screen this item: a git step failed. This is not a red and not a send-back. Sift tries once more; if the same failure comes back it stops and tells the Concierge. git said:\n{}",
                    f.why
                );
                match note(&f.id, &text) {
                    Ok(()) => e.noted = true,
                    Err(err) => errors.push(format!("{}: note not written: {err}", f.id)),
                }
            }
        }
        self.write(&entries)?;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// Sends one message for each failure that has stopped items and has not been told of.
    pub fn tell(
        &self,
        send: &mut dyn FnMut(&str, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut entries = self.read();
        let told: BTreeSet<String> = entries
            .values()
            .filter(|e| e.told)
            .map(|e| e.why.clone())
            .collect();
        let mut owed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, e) in &mut entries {
            if e.tries < TRIES || e.told {
                continue;
            }
            if told.contains(&e.why) {
                e.told = true;
            } else {
                owed.entry(e.why.clone()).or_default().push(id.clone());
            }
        }
        let mut errors = Vec::new();
        for (why, ids) in owed {
            let subject = format!("Sift stopped on a failed git step: {}", ids.join(", "));
            let body = format!(
                "## Note\nSift tried twice and has stopped screening: {}\n\ngit said:\n{why}\n\nAfter fixing the cause, start them again with: rm {}\n",
                ids.join(", "),
                self.path.display()
            );
            match send(&subject, &body) {
                Ok(()) => ids.iter().for_each(|id| {
                    if let Some(e) = entries.get_mut(id) {
                        e.told = true;
                    }
                }),
                Err(err) => errors.push(format!("Concierge not told: {err}")),
            }
        }
        self.write(&entries)?;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}
