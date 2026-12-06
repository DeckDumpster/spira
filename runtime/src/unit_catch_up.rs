//! What a `unit.ran` source owes its tasks at start: the ends and state changes that happened
//! while no source was attached. The comparison runs once, at start, against the marks the last
//! source left; nothing here polls.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::units::{glob_match, Exit, UnitCompletions, UnitDetail, UnitHandle, UnitRan, UnitState, Units};
use crate::{Result, RuntimeError};

/// The words of a unit's state that a task would run for if they moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub state: UnitState,
    pub exit: Option<Exit>,
    pub since_ms: Option<u64>,
    pub invocation_id: Option<String>,
}

impl Mark {
    pub fn of(d: &UnitDetail) -> Self {
        Mark { state: d.state, exit: d.exit, since_ms: d.since_ms, invocation_id: d.invocation_id.clone() }
    }
}

/// What the last source left: the state each declared unit last had delivered, and the runs it
/// was following.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitMarks {
    pub states: BTreeMap<String, Mark>,
    pub following: BTreeSet<String>,
}

/// Where marks survive a restart.
pub trait UnitMemory: Send + Sync {
    fn load(&self) -> Result<UnitMarks>;
    fn save(&self, marks: &UnitMarks) -> Result<()>;
}

/// Marks held in memory, for a simulation or a test that restarts a source in one process.
#[derive(Default)]
pub struct MemMemory(Mutex<UnitMarks>);

impl UnitMemory for MemMemory {
    fn load(&self) -> Result<UnitMarks> {
        Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    fn save(&self, marks: &UnitMarks) -> Result<()> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = marks.clone();
        Ok(())
    }
}

/// Marks in a JSON file, replaced whole by a rename so a crash leaves the old marks or the new.
pub struct FileMemory(pub PathBuf);

impl UnitMemory for FileMemory {
    fn load(&self) -> Result<UnitMarks> {
        match std::fs::read_to_string(&self.0) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| RuntimeError::new(format!("{}: {e}", self.0.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UnitMarks::default()),
            Err(e) => Err(RuntimeError::new(format!("{}: {e}", self.0.display()))),
        }
    }

    fn save(&self, marks: &UnitMarks) -> Result<()> {
        let tmp = self.0.with_extension("tmp");
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.0.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&tmp, serde_json::to_string(marks).unwrap_or_default())?;
            std::fs::rename(&tmp, &self.0)
        };
        write().map_err(|e| RuntimeError::new(format!("{}: {e}", self.0.display())))
    }
}

/// The units a source compares at start, and where it keeps what it delivered.
#[derive(Clone)]
pub struct CatchUp {
    units: Arc<dyn Units>,
    declared: Vec<String>,
    memory: Arc<dyn UnitMemory>,
}

/// What the comparison found: the runs to deliver, and the lines to stamp.
#[derive(Debug, Default)]
pub struct Found {
    pub ran: Vec<UnitRan>,
    pub notes: Vec<String>,
}

fn is_pattern(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

fn exit_of(d: &UnitDetail) -> Exit {
    d.exit.unwrap_or(match d.state {
        UnitState::Failed | UnitState::Absent => Exit::Unknown,
        _ => Exit::Code(0),
    })
}

fn live(state: UnitState) -> bool {
    matches!(state, UnitState::Active | UnitState::Activating | UnitState::Deactivating)
}

impl CatchUp {
    /// `declared`: the unit names and patterns tasks declare. `*` names no unit and is dropped.
    pub fn new(units: Arc<dyn Units>, declared: Vec<String>, memory: Arc<dyn UnitMemory>) -> Self {
        let mut declared: Vec<String> = declared.into_iter().filter(|d| d != "*").collect();
        declared.sort();
        declared.dedup();
        CatchUp { units, declared, memory }
    }

    fn declared_names(&self, remembered: &BTreeMap<String, Mark>, notes: &mut Vec<String>) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = remembered.keys().filter(|n| self.declared.iter().any(|d| glob_match(d, n))).cloned().collect();
        for d in &self.declared {
            if !is_pattern(d) {
                names.insert(d.clone());
            } else {
                match self.units.list(d) {
                    Ok(found) => names.extend(found.into_iter().map(|u| u.name)),
                    Err(e) => notes.push(format!("{d}: cannot list, remembered units delivered as changed: {e}")),
                }
            }
        }
        names
    }

    fn read(&self, name: &str) -> std::result::Result<UnitDetail, String> {
        self.units.detail(&UnitHandle::named(name)).map_err(|e| e.to_string())
    }

    /// The runs that ended while no source was attached and the declared units whose state moved
    /// from the last one delivered, once; every run still going is followed again. Marks are
    /// saved with what was delivered. A unit that cannot be read is delivered as changed.
    pub fn at_start(&self, completions: &dyn UnitCompletions) -> Found {
        let mut found = Found::default();
        let mut marks = match self.memory.load() {
            Ok(m) => m,
            Err(e) => {
                found.notes.push(format!("marks unreadable, every declared unit delivered as changed: {e}"));
                UnitMarks::default()
            }
        };
        let mut still = BTreeSet::new();
        let mut delivered = BTreeSet::new();
        for name in std::mem::take(&mut marks.following) {
            match self.read(&name) {
                Ok(d) if live(d.state) => {
                    still.insert(name);
                }
                Ok(d) => {
                    found.ran.push(UnitRan { handle: UnitHandle::named(&name), exit: exit_of(&d), duration_ms: 0 });
                    delivered.insert(name);
                }
                Err(e) => {
                    found.notes.push(format!("{name}: cannot read, delivered as changed: {e}"));
                    found.ran.push(UnitRan { handle: UnitHandle::named(&name), exit: Exit::Unknown, duration_ms: 0 });
                    delivered.insert(name);
                }
            }
        }
        for name in self.declared_names(&marks.states, &mut found.notes) {
            match self.read(&name) {
                Ok(d) => {
                    let mark = Mark::of(&d);
                    if marks.states.get(&name) != Some(&mark) && !delivered.contains(&name) {
                        found.ran.push(UnitRan { handle: UnitHandle::named(&name), exit: exit_of(&d), duration_ms: 0 });
                    }
                    marks.states.insert(name, mark);
                }
                Err(e) => {
                    found.notes.push(format!("{name}: cannot read, delivered as changed: {e}"));
                    if !delivered.contains(&name) {
                        found.ran.push(UnitRan { handle: UnitHandle::named(&name), exit: Exit::Unknown, duration_ms: 0 });
                    }
                    marks.states.remove(&name);
                }
            }
        }
        let still: Vec<String> = still.into_iter().collect();
        if let Err(e) = completions.follow(&still) {
            found.notes.push(format!("cannot follow {} runs again: {e}", still.len()));
        }
        marks.following = still.into_iter().collect();
        if let Err(e) = self.memory.save(&marks) {
            found.notes.push(format!("marks not saved: {e}"));
        }
        found
    }

    /// Records what a source has now delivered, so the next start compares against it.
    pub fn refresh(&self, completions: &dyn UnitCompletions) -> Vec<String> {
        let mut notes = Vec::new();
        let held = self.memory.load().ok();
        let mut marks = held.clone().unwrap_or_default();
        marks.following = completions.following().unwrap_or_default().into_iter().collect();
        for name in self.declared_names(&marks.states, &mut notes) {
            if let Ok(d) = self.read(&name) {
                marks.states.insert(name, Mark::of(&d));
            }
        }
        if held.as_ref() == Some(&marks) {
            return notes;
        }
        if let Err(e) = self.memory.save(&marks) {
            notes.push(format!("marks not saved: {e}"));
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t8axmil)]
    #[test]
    fn marks_saved_to_a_file_come_back_and_a_missing_file_holds_none() {
        let dir = testkit::TempDir::new("unit-marks");
        let memory = FileMemory(dir.path().join("marks.json"));
        assert_eq!(memory.load().unwrap(), UnitMarks::default());
        let mut marks = UnitMarks::default();
        marks.following.insert("a.service".into());
        marks.states.insert("b.service".into(), Mark { state: UnitState::Failed, exit: Some(Exit::Code(2)), since_ms: Some(9), invocation_id: None });
        memory.save(&marks).unwrap();
        assert_eq!(memory.load().unwrap(), marks);
    }

    struct Unreadable;

    impl Units for Unreadable {
        fn start(&self, _: &crate::units::UnitSpec) -> Result<UnitHandle> {
            Err(RuntimeError::new("no manager"))
        }
        fn stop(&self, _: &UnitHandle) -> Result<()> {
            Err(RuntimeError::new("no manager"))
        }
        fn restart(&self, _: &UnitHandle) -> Result<()> {
            Err(RuntimeError::new("no manager"))
        }
        fn facts(&self, _: &UnitHandle) -> Result<crate::units::UnitFacts> {
            Err(RuntimeError::new("no manager"))
        }
    }

    #[derive(Default)]
    struct Counting {
        inner: MemMemory,
        saves: std::sync::atomic::AtomicUsize,
    }

    impl UnitMemory for Counting {
        fn load(&self) -> Result<UnitMarks> {
            self.inner.load()
        }
        fn save(&self, marks: &UnitMarks) -> Result<()> {
            self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.save(marks)
        }
    }

    #[test_id(t11v2u2)]
    #[test]
    fn a_refresh_that_finds_the_marks_unchanged_saves_nothing() {
        let memory = Arc::new(Counting::default());
        let mut held = UnitMarks::default();
        held.following.insert("gone.service".into());
        memory.inner.save(&held).unwrap();
        let catch_up = CatchUp::new(Arc::new(Unreadable), vec!["x.service".into()], memory.clone());
        let completions = crate::units::ScriptedUnits::new(Arc::new(crate::ports::VirtualClock::new(0)));
        let saves = || memory.saves.load(std::sync::atomic::Ordering::SeqCst);
        catch_up.refresh(&completions);
        assert_eq!(saves(), 1, "a refresh that drops a followed run saves once");
        assert!(memory.load().unwrap().following.is_empty());
        for _ in 0..50 {
            catch_up.refresh(&completions);
        }
        assert_eq!(saves(), 1, "fifty refreshes with nothing changed must not write the marks again");
    }

    #[test_id(tunwgaj)]
    #[test]
    fn a_unit_whose_state_cannot_be_read_is_delivered_as_changed_every_start_and_named() {
        let memory = Arc::new(MemMemory::default());
        let catch_up = CatchUp::new(Arc::new(Unreadable), vec!["x.service".into(), "*".into()], memory);
        let completions = crate::units::ScriptedUnits::new(Arc::new(crate::ports::VirtualClock::new(0)));
        for _ in 0..2 {
            let found = catch_up.at_start(&completions);
            assert_eq!(found.ran.iter().map(|r| r.handle.name.as_str()).collect::<Vec<_>>(), ["x.service"]);
            assert!(found.notes.iter().any(|n| n.contains("x.service")), "{:?}", found.notes);
        }
    }
}
