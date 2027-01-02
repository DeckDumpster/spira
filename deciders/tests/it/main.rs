//! The engine-path tests of the deciders: each decider's `tests/it.rs` is a module here, and
//! builds its row from its own `task.toml` as the scheduler does.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

include!(concat!(env!("OUT_DIR"), "/it_modules.rs"));
declared_tests!();

/// `reg` with the wake the service composes for `D`'s row, which a delivery of `forge` wakes.
pub fn woken_by_forge<D: decider::Decider>(
    declared: &task_declaration::Declaration,
    reg: runtime::event::Registration,
    forge: &'static [runtime::ForgeKind],
) -> runtime::event::Registration {
    let keys: Vec<(&str, &str)> = declared.keys.iter().map(|k| (k.as_str(), "1")).collect();
    let pins = Pins::of(&keys, std::path::Path::new("run"));
    let wake = task_kernel::decide::wake_of::<D, _>(&pins, declared_wake::<D>(declared, &pins));
    reg.with_wake(runtime::Wake {
        forge: forge.to_vec(),
        ..wake
    })
}

/// A delivery of `kind` as the forge hook submits it.
pub fn deliver_forge(
    rig: &mut runtime::taskrig::TaskRig,
    repository: &str,
    kind: runtime::ForgeKind,
    number: u64,
) {
    let change = runtime::ForgeChanged {
        repository: repository.into(),
        kind,
        number: Some(number),
        action: None,
        made_ms: None,
    };
    rig.deliver(runtime::FORGE_STREAM, change.kind())
        .expect("the delivery is heard");
}

/// How often `rig`'s task has asked for `effect`.
pub fn times_asked(rig: &runtime::taskrig::TaskRig, effect: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == effect).count()
}

/// The registration the scheduler composes for the decider `D` declared by `declaration`, its
/// config keys taking the values `config` gives.
pub fn registration<D: decider::Decider + Default + 'static>(
    declaration: &str,
    config: &[(&str, &str)],
) -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<D>(declaration, "", config)
}

/// [`registration`] for a decider whose `row.toml` is `row`: it journals on the stream the row
/// names and is woken by the tick the row names, as the scheduler composes it.
pub fn registration_with_boot<D: decider::Decider + Default + 'static>(
    declaration: &str,
    row: &str,
    config: &[(&str, &str)],
) -> (
    task_declaration::Declaration,
    runtime::event::Registration,
    (&'static str, runtime::event::EventKind),
) {
    let mut declared = task_declaration::parse(declaration).expect("the declaration parses");
    task_declaration::parse_row(&mut declared, row).expect("the row parses");
    let keys: Vec<&str> = declared.keys.iter().map(String::as_str).collect();
    let config: BTreeMap<String, String> = config
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let effects: Vec<&str> = declared.effects.iter().map(String::as_str).collect();
    let signal: Vec<&'static str> = declared
        .signal
        .iter()
        .map(|s| &*Box::leak(s.clone().into_boxed_str()))
        .collect();
    let reg = task_kernel::decide::registration_on::<D>(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
        declared.period.is_some(),
        &keys,
        &effects,
        &config,
    )
    .with_signal_effects(&signal);
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (declared, reg, (stream, tick))
}

/// The prefixes the store recorded `declared`'s task reading, and those of them that start with
/// no prefix its declaration names as a wake or a read, by the wake audit's own rule.
pub fn reads_and_undeclared(
    store: &testkit::lc_store::LcStore,
    declared: &task_declaration::Declaration,
) -> (Vec<String>, Vec<String>) {
    let mut read: BTreeMap<String, Vec<String>> =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    read.retain(|task, _| *task == declared.name);
    let named: Vec<&'static str> = declared
        .wakes
        .iter()
        .chain(&declared.reads)
        .map(|p| &*Box::leak(p.clone().into_boxed_str()))
        .collect();
    let undeclared =
        runtime_watchers::checks::wake_audit::undeclared(&read, |_| Some(named.clone()))
            .into_iter()
            .map(|u| u.prefix)
            .collect();
    (read.remove(&declared.name).unwrap_or_default(), undeclared)
}

/// The facts a served store of real rows gives, except what only a content store can answer: the
/// test store has none, so the content rows and the claim view's content come from the fixtures.
/// The claim view is still asked of the store, so the prefixes it touches are recorded.
pub struct ContentFacts {
    pub store: runtime_host::facts::StoreFacts,
    pub beads: String,
    pub claimable: String,
    /// The rows `list --ids` answers, where the test has no terminal row to ask the store for: the
    /// store reaches a terminal state only through the content store as well.
    pub by_id: Option<String>,
    /// The rows `content list --parent` answers: children the open list omits.
    pub by_parent: Option<String>,
    /// The rows `list --live` answers where the test needs rows the lifecycle machine never
    /// produces; the store is still asked, so its prefixes are recorded.
    pub live: Option<String>,
}

impl runtime::facts::FactSource for ContentFacts {
    fn fetch(&self, task: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let mut facts = decider::Facts::default();
        for ask in asks {
            let first = match ask {
                decider::Ask::Read { argv, .. } => argv.first().cloned(),
                _ => None,
            };
            let word = match &first {
                Some(decider::Arg::Text(t)) => t.as_str(),
                _ => "",
            };
            let by_id = matches!(
                &ask,
                decider::Ask::Read { argv, .. } if argv.get(1) == Some(&decider::Arg::text("--ids"))
            );
            let by_parent = matches!(
                &ask,
                decider::Ask::Read { argv, .. } if argv.contains(&decider::Arg::text("--parent"))
            );
            let fixture = match word {
                "content" if by_parent => self.by_parent.as_ref().or(Some(&self.beads)),
                "content" => Some(&self.beads),
                "claimable" => Some(&self.claimable),
                "list" if by_id => self.by_id.as_ref(),
                "list" => self.live.as_ref(),
                _ => None,
            };
            if word != "content" {
                facts
                    .reads
                    .extend(self.store.fetch(task, std::slice::from_ref(ask))?.reads);
            }
            if let (decider::Ask::Read { fact, .. }, Some(text)) = (ask, fixture) {
                facts.reads.insert(fact.clone(), text.clone());
            }
        }
        Ok(facts)
    }
}

/// The prefixes the store recorded `declared`'s task reading, and the ones its declaration names
/// as its reads.
pub fn reads_against_declared(
    store: &testkit::lc_store::LcStore,
    declared: &task_declaration::Declaration,
) -> (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<String>,
) {
    let (read, _) = reads_and_undeclared(store, declared);
    assert!(!read.is_empty(), "no read recorded under {}", declared.name);
    (
        read.into_iter().collect(),
        declared.reads.iter().cloned().collect(),
    )
}

/// [`registration`] for a decider whose `row.toml` is `row`: it journals and wakes on the stream
/// and the tick the file names, and a period it declares makes a zero-length one refuse it.
pub fn registration_with_row<D: decider::Decider + Default + 'static>(
    declaration: &str,
    row: &str,
    config: &[(&str, &str)],
) -> (task_declaration::Declaration, runtime::event::Registration) {
    let mut declared = task_declaration::parse(declaration).expect("the declaration parses");
    task_declaration::parse_row(&mut declared, row).expect("the row parses");
    let keys: Vec<&str> = declared.keys.iter().map(String::as_str).collect();
    let effects: Vec<&str> = declared.effects.iter().map(String::as_str).collect();
    let config: BTreeMap<String, String> = config
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let reg = task_kernel::decide::registration_on::<D>(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
        declared.period.is_some(),
        &keys,
        &effects,
        &config,
    );
    let signal: Vec<&'static str> = declared
        .signal
        .iter()
        .map(|s| &*Box::leak(s.clone().into_boxed_str()))
        .collect();
    (declared.clone(), reg.with_signal_effects(&signal))
}

/// What the settings of a row built under test say: the config values it is pinned to and the
/// directories its wakes are rooted at.
pub struct Pins {
    pub config: BTreeMap<String, String>,
    pub run: std::path::PathBuf,
    pub queue: std::path::PathBuf,
    pub repo_map: std::path::PathBuf,
}

impl Pins {
    pub fn of(config: &[(&str, &str)], run: &std::path::Path) -> Pins {
        Pins {
            config: config
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            run: run.to_path_buf(),
            queue: run.join("queue"),
            repo_map: run.join("map"),
        }
    }
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &std::path::Path {
        &self.run
    }
    fn queue_dir(&self) -> &std::path::Path {
        &self.queue
    }
    fn repo_map(&self) -> &std::path::Path {
        &self.repo_map
    }
    fn wiki(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

/// The wake the declaration and the decider `D` make together under `pins`: the store prefixes the
/// declaration says wake it, the files, units and topics the decider watches, and its least gap.
pub fn declared_wake<D: decider::Decider>(
    declared: &task_declaration::Declaration,
    pins: &Pins,
) -> runtime::Wake {
    let keys: Vec<&str> = declared.keys.iter().map(String::as_str).collect();
    let units = task_kernel::decide::units::<D, _>(pins);
    runtime::Wake {
        reads: declared
            .wakes
            .iter()
            .map(|p| &*Box::leak(p.clone().into_boxed_str()))
            .collect(),
        files: task_kernel::decide::watched::<D, _>(pins),
        topics: D::TOPICS
            .iter()
            .map(|t| t.to_string())
            .chain(units.iter().map(|u| spira_pub::units::filter(u)))
            .collect(),
        units,
        min_gap_ms: task_kernel::decide::min_gap_ms::<D>(&keys, &pins.config),
        ..Default::default()
    }
}

/// Declared facts handed over as given: each ask whose fact is named gets its text, and every ask
/// is kept so a test reads what the decider asked for.
#[derive(Default)]
pub struct Given {
    pub reads: Vec<(&'static str, String)>,
    pub asked: std::sync::Mutex<Vec<decider::Ask>>,
}

impl Given {
    pub fn of(reads: &[(&'static str, &str)]) -> Given {
        Given {
            reads: reads.iter().map(|(f, t)| (*f, t.to_string())).collect(),
            ..Given::default()
        }
    }
}

impl runtime::facts::FactSource for Given {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        self.asked.lock().unwrap().extend(asks.iter().cloned());
        let mut facts = decider::Facts::default();
        for ask in asks {
            if let decider::Ask::Read { fact, .. } = ask {
                if let Some((_, text)) = self.reads.iter().find(|(f, _)| f == fact) {
                    facts.reads.insert(fact.clone(), text.clone());
                }
            }
        }
        Ok(facts)
    }
}

/// [`registration_with_row`] with every key the declaration names pinned to `1` but those `set`.
pub fn registered<D: decider::Decider + Default + 'static>(
    declaration: &str,
    row: &str,
    set: &[(&str, &str)],
) -> (task_declaration::Declaration, runtime::event::Registration) {
    let keys = task_declaration::parse(declaration)
        .expect("the declaration parses")
        .keys;
    let config: Vec<(&str, &str)> = keys
        .iter()
        .map(|k| {
            let v = set.iter().find(|(s, _)| s == k).map_or("1", |(_, v)| *v);
            (k.as_str(), v)
        })
        .collect();
    registration_with_row::<D>(declaration, row, &config)
}

/// A rig over `reg` with its facts given, and the stream and tick the declaration journals on.
pub fn rig_of(
    declared: &task_declaration::Declaration,
    reg: runtime::event::Registration,
    given: std::sync::Arc<Given>,
) -> (runtime::taskrig::TaskRig, String, runtime::event::EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    let rig = runtime::taskrig::TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(given);
    (rig, stream.to_string(), tick)
}

/// What the rig was asked for, by name.
pub fn names(rig: &runtime::taskrig::TaskRig) -> Vec<String> {
    rig.requested().iter().map(|r| r.name.clone()).collect()
}
