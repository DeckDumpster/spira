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
        let rebuilt: Vec<(&str, runtime::Registration)> = self
            .composition
            .all()
            .filter(|t| {
                t.keys
                    .iter()
                    .flat_map(|ks| ks.iter())
                    .any(|k| take.contains_key(*k))
            })
            .map(|t| (t.name, (t.build)(&next)))
            .collect();
        let refused: Vec<String> = rebuilt
            .iter()
            .filter(|(name, _)| {
                status
                    .tasks
                    .iter()
                    .any(|t| t.name == *name && t.refused.is_none())
            })
            .filter_map(|(name, reg)| Some(format!("{name}: {}", reg.refused.as_ref()?)))
            .collect();
        if !refused.is_empty() {
            self.state().waits = format!("re-pin refused: {}", refused.join("; "));
            return;
        }
        let mut lines = vec![];
        for (name, reg) in rebuilt {
            engine.rebind(name, reg);
            engine.wake(name);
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
        let run_dir = &self.base.host().run_dir;
        if !run_dir.as_os_str().is_empty() {
            let marked = std::fs::write(
                run_dir.join(cockpit_collect::probes::inputs::REPINNED_FILE),
                format!("{}\n", lines.join("\n")),
            );
            if let Err(e) = marked {
                eprintln!("spira-runtime: the re-pin was not marked for the cockpit: {e}");
            }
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use runtime::ports::VirtualClock;
    use runtime::{MemJournal, Registration};
    use task_kernel::{Reads, Task};

    use super::*;
    use crate::settings::HostSettings;

    struct Pins(HostSettings);

    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0.task_config
        }
        fn run_dir(&self) -> &Path {
            Path::new("")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("")
        }
        fn repo_map(&self) -> &Path {
            Path::new("")
        }
        fn wiki(&self) -> &Path {
            Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    impl Pinned for Pins {
        fn host(&self) -> &HostSettings {
            &self.0
        }
        fn hash(&self) -> String {
            String::new()
        }
    }

    fn pins(step: &str) -> Pins {
        pins_in(step, Default::default())
    }

    fn pins_in(step: &str, run_dir: std::path::PathBuf) -> Pins {
        Pins(HostSettings {
            stall_limit: 1,
            sweep_secs: 1,
            metrics_endpoint: None,
            run_dir,
            runtime_dir: Default::default(),
            lc_socket: Default::default(),
            victorialogs_url: String::new(),
            effective_modes: BTreeMap::new(),
            control_socket: Default::default(),
            units: String::new(),
            pool_caps: Default::default(),
            topics: vec![],
            task_config: [("STEP".to_string(), step.to_string())].into(),
        })
    }

    #[derive(Default)]
    struct Stepped;

    impl decider::Decider for Stepped {
        type State = u64;
        type Config = u64;

        fn configure(values: &decider::Values) -> Result<u64, String> {
            values.positive("STEP")
        }

        fn declares(&self) -> &[decider::Ask] {
            &[]
        }

        fn decide(&self, input: &decider::Input<'_, u64, u64>) -> decider::Decision<u64> {
            decider::Decision {
                effects: vec![],
                carry: *input.config,
                next_wake_ms: None,
            }
        }
    }

    fn stepped(s: &Pins) -> Registration {
        task_kernel::decide::registration::<Stepped>("stepped", &["STEP"], &[], &s.0.task_config)
    }

    static TASKS: &[Task<Pins, ()>] = &[Task {
        name: "stepped",
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: || task_kernel::decide::boot("stepped"),
        cadence_ms: |_| 0,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        wake: task_kernel::wake::keep,
        effects: &[],
        runners: &[],
        keys: &[&["STEP"]],
        build: stepped,
    }];

    static COMPOSITION: Composition<Pins, ()> = Composition {
        groups: &[TASKS],
        shared: &[],
        signal_effects: &[],
        classes: &[],
        shared_classes: &[],
        declared: &[],
        extra_forge_kinds: |_| BTreeSet::new(),
        unit_ran: "",
        repin_hold: |_, _| None,
        routes: std::sync::OnceLock::new(),
    };

    fn repin(held: &'static str, wanted: &'static str) -> Repin<Pins, ()> {
        Repin::new(
            &COMPOSITION,
            pins(held),
            Arc::new(move |_: &[String]| Ok([("STEP".to_string(), wanted.to_string())].into())),
            Arc::new(move |_: &str| Ok(held.to_string())),
            Arc::new(|lookup| Ok(pins(&lookup("STEP")?))),
        )
    }

    fn engine_at(step: &str) -> Engine {
        Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            vec![stepped(&pins(step))],
            1,
        )
        .unwrap()
    }

    fn refused(engine: &Engine) -> Option<String> {
        engine.status().tasks[0].refused.clone()
    }

    #[test_id(t293pow)]
    #[test]
    fn a_re_pin_to_a_value_the_task_refuses_is_not_taken_and_waits_naming_the_task_and_the_reason()
    {
        let mut engine = engine_at("1");
        for (wanted, held, waits) in [
            (
                "0",
                "1",
                "re-pin refused: stepped: STEP must be a positive integer, got \"0\"",
            ),
            ("2", "2", ""),
        ] {
            let repin = repin("1", wanted);
            repin.request("STEP").unwrap();
            repin.apply(&mut engine);
            assert_eq!(repin.held("STEP").as_deref(), Some(held), "{wanted}");
            assert_eq!(repin.document()["waits"], waits, "{wanted}");
            assert_eq!(refused(&engine), None, "{wanted}");
        }
    }

    #[test_id(t38nekt)]
    #[test]
    fn a_re_pin_to_a_value_a_task_refused_at_start_accepts_is_taken_and_clears_the_refusal() {
        let mut engine = engine_at("0");
        assert!(refused(&engine).is_some());
        let repin = repin("0", "2");
        repin.request("STEP").unwrap();
        repin.apply(&mut engine);
        assert_eq!(repin.held("STEP").as_deref(), Some("2"));
        assert_eq!(refused(&engine), None);
    }

    #[test_id(tmi87z4)]
    #[test]
    fn a_value_taken_is_marked_for_the_cockpit_under_the_run_dir_and_one_refused_is_not() {
        let run = testkit::TempDir::new("repin-marker");
        let marker = run
            .path()
            .join(cockpit_collect::probes::inputs::REPINNED_FILE);
        let mut engine = engine_at("1");
        for (wanted, marked) in [("0", false), ("2", true)] {
            let repin = Repin::new(
                &COMPOSITION,
                pins_in("1", run.path().to_path_buf()),
                Arc::new(move |_: &[String]| Ok([("STEP".to_string(), wanted.to_string())].into())),
                Arc::new(|_: &str| Ok("1".to_string())),
                {
                    let run = run.path().to_path_buf();
                    Arc::new(move |lookup| Ok(pins_in(&lookup("STEP")?, run.clone())))
                },
            );
            repin.request("STEP").unwrap();
            repin.apply(&mut engine);
            assert_eq!(marker.exists(), marked, "{wanted}");
        }
        assert!(std::fs::read_to_string(&marker)
            .unwrap()
            .contains("re-pinned STEP 1 -> 2"));
    }
}
