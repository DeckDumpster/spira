//! A config change reaching the running scheduler. `spira-config set` names the key; the scheduler
//! reads it again and rebuilds the tasks that pin it, between turns and never while a group's hold
//! names the key, or one of those tasks has an effect in flight. Keys stay pinned in between: a
//! task sees one value for the whole of a tick.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtime::{Engine, EventKind, Executor};

use crate::composition::Composition;
use crate::settings::Pinned;

pub const STREAM: &str = "scheduler.config";
pub const WANTED: &str = "config.repin.wanted";
pub const REPINNED: &str = "config.repinned";

type Fresh = Arc<dyn Fn(&[String]) -> Result<BTreeMap<String, String>, String> + Send + Sync>;
type Lookup = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
struct State {
    /// Re-pinned keys over the values the process started with.
    pinned: BTreeMap<String, String>,
    /// Keys changed in the file and not yet taken, with the value they will take.
    wanted: BTreeMap<String, String>,
    /// Keys told again with the value already held, not yet acted on: such a value may name
    /// a file whose content changed.
    told: BTreeSet<String>,
    waits: String,
}

/// Settings read again over the keys a re-pin took, in the process's own environment.
pub type Reload<S> =
    Arc<dyn Fn(&dyn Fn(&str) -> Result<String, String>) -> Result<S, String> + Send + Sync>;

pub struct Repin<S: 'static, E: 'static> {
    composition: &'static Composition<S, E>,
    base: S,
    fresh: Fresh,
    lookup: Lookup,
    reload: Reload<S>,
    state: Mutex<State>,
}

impl<S: Pinned, E: 'static> Repin<S, E> {
    /// `fresh` reads named keys from the files again; `lookup` is the pin the process started
    /// with; `reload` builds the settings over a lookup.
    pub fn new(
        composition: &'static Composition<S, E>,
        base: S,
        fresh: Fresh,
        lookup: Lookup,
        reload: Reload<S>,
    ) -> Self {
        Repin {
            composition,
            base,
            fresh,
            lookup,
            reload,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The value the scheduler holds for `key`; `None` for a key it does not pin per task.
    pub fn held(&self, key: &str) -> Option<String> {
        let base = self.base.host().task_config.get(key)?;
        Some(self.state().pinned.get(key).unwrap_or(base).clone())
    }

    /// Records that `key` changed in the file. The answer says what the scheduler holds and takes.
    pub fn request(&self, key: &str) -> Result<serde_json::Value, String> {
        let Some(held) = self.held(key) else {
            let held = (self.lookup)(key)?;
            let wanted = (self.fresh)(&[key.to_string()])?
                .remove(key)
                .unwrap_or_default();
            let state = if wanted == held {
                "unchanged"
            } else {
                "restart"
            };
            return Ok(serde_json::json!({ "state": state, "held": held, "wanted": wanted }));
        };
        let wanted = (self.fresh)(&[key.to_string()])?
            .remove(key)
            .unwrap_or_default();
        let mut st = self.state();
        if wanted == held {
            st.wanted.remove(key);
            st.told.insert(key.to_string());
            return Ok(serde_json::json!({ "state": "unchanged", "held": held, "wanted": wanted }));
        }
        st.wanted.insert(key.to_string(), wanted.clone());
        Ok(serde_json::json!({ "state": "pending", "held": held, "wanted": wanted }))
    }

    /// The `repin` section of `scheduler status`: what waits, and what for.
    pub fn document(&self) -> serde_json::Value {
        let (wanted, waits) = {
            let st = self.state();
            (st.wanted.clone(), st.waits.clone())
        };
        let pending: BTreeMap<&String, serde_json::Value> = wanted
            .iter()
            .map(|(k, w)| (k, serde_json::json!({ "held": self.held(k), "wanted": w })))
            .collect();
        serde_json::json!({ "pending": pending, "waits": waits })
    }

    /// Takes what can be taken now. Runs at the start of a turn, with the engine between ticks.
    pub fn apply(&self, engine: &mut Engine) {
        let told = std::mem::take(&mut self.state().told);
        for t in self.composition.all().filter(|t| {
            t.keys
                .iter()
                .flat_map(|ks| ks.iter())
                .any(|k| told.contains(*k))
        }) {
            engine.wake(t.name);
        }
        let wanted = self.state().wanted.clone();
        if wanted.is_empty() {
            return;
        }
        let status = engine.status();
        let busy: BTreeSet<&str> = status
            .tasks
            .iter()
            .filter(|t| !t.in_flight.is_empty())
            .map(|t| t.name.as_str())
            .collect();
        let mut take = BTreeMap::new();
        let mut held = vec![];
        for (key, value) in &wanted {
            let blocked = self.composition.all().find(|t| {
                busy.contains(t.name) && t.keys.iter().flat_map(|ks| ks.iter()).any(|k| k == key)
            });
            if let Some(why) = (self.composition.repin_hold)(engine, key) {
                held.push(format!("{key}: {why}"));
            } else if let Some(t) = blocked {
                held.push(format!(
                    "{key}: {} to finish the effect it has in flight",
                    t.name
                ));
            } else {
                take.insert(key.clone(), value.clone());
            }
        }
        let waits = held.join("; ");
        if take.is_empty() {
            self.state().waits = waits;
            return;
        }
        let mut pinned = self.state().pinned.clone();
        pinned.extend(take.clone());
        let lookup = self.lookup.clone();
        let next = (self.reload)(&|k| pinned.get(k).cloned().map_or_else(|| lookup(k), Ok));
        let next = match next {
            Ok(s) => s,
            Err(e) => {
                self.state().waits = format!("re-pin refused: {e}");
                return;
            }
        };
        let mut lines = vec![];
        for t in self.composition.all().filter(|t| {
            t.keys
                .iter()
                .flat_map(|ks| ks.iter())
                .any(|k| take.contains_key(*k))
        }) {
            engine.rebind(t.name, (t.build)(&next).handler);
            engine.wake(t.name);
        }
        for (key, value) in &take {
            let old = self.held(key).unwrap_or_default();
            lines.push(format!("re-pinned {key} {old} -> {value}"));
        }
        {
            let mut st = self.state();
            for k in take.keys() {
                st.wanted.remove(k);
            }
            st.pinned = pinned;
            st.waits = waits;
        }
        for line in lines {
            eprintln!("spira-runtime: {line}");
            let id = format!("{REPINNED}/{}/{}", engine.now_ms(), line.replace(' ', "_"));
            if let Err(e) = engine.submit(&id, STREAM, EventKind::new(REPINNED, &line)) {
                eprintln!("spira-runtime: the re-pin was not journaled: {e}");
            }
        }
    }
}

impl<S: Pinned, E: 'static> crate::status::Repinning for Repin<S, E> {
    fn document(&self) -> serde_json::Value {
        Repin::document(self)
    }

    fn request(&self, key: &str) -> Result<serde_json::Value, String> {
        Repin::request(self, key)
    }

    fn held(&self, key: &str) -> Option<String> {
        Repin::held(self, key)
    }
}
