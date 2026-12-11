//! What every scheduler task group shares: the task row and its declarations, the settings a
//! task pins at boot, the runner it is handed, and the task kit its acceptance tests run on.
//! It holds no task.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::{EffectSpec, EventKind, Registration};

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod activation;
pub mod akit;
pub mod alert;
pub mod answers;
pub mod civil;
pub mod cycle;
pub mod decide;
pub mod dirs;
#[cfg(test)]
mod fixture;
pub mod flow;
pub mod git;
pub mod git_read;
pub mod hosted;
pub mod kit;
pub mod mail_arrived;
pub mod pattern;
pub mod pr_told;
pub mod rig;
pub mod shape;
pub mod submission;
pub mod time;
pub mod topics;
pub mod unit_env;
pub mod unit_ran;
pub mod wake;
pub mod watch_topics;
pub mod world;

/// The most bytes a record journaled as one carry may serialize to: three quarters of the store's
/// 65,535-byte column, the rest left for an entry that grows once carried.
pub const CARRY_BYTES: usize = 48 * 1024;
/// Whether a queued job may start now: a host round holds back every job but an express one.
pub fn startable_now(express: bool, host_round_open: bool) -> bool {
    express || !host_round_open
}

/// What a task reads of the settings its host was started with. A host's own `Settings` implements it.
pub trait Settings {
    /// Every key a row declares, with the value the host read for it: what a row's `build` pins.
    fn task_config(&self) -> &BTreeMap<String, String>;
    fn run_dir(&self) -> &Path;
    fn queue_dir(&self) -> &Path;
    fn repo_map(&self) -> &Path;
    fn wiki(&self) -> &Path;
    /// Whether the host runs `task` in observe mode: it asks, and does nothing.
    fn observing(&self, task: &str) -> bool;
}

/// An effect's runner: the host's environment, the effect's name and its request.
pub type Runner<E> = fn(&E, &str, &EffectSpec) -> Result<String, String>;
/// What a task reads from the store, so the engine can wake it on a change rather than poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// No store read.
    None,
    /// The store keys under these prefixes: a change under one wakes the task, which then runs
    /// only at a due time it arms, on a file it declares, on its period if it has one, or when
    /// the in-process sweep finds the store moved.
    Only(&'static [&'static str]),
    /// It reads the store in a way no key prefix states; the reason is in the words.
    Undeclarable(&'static str),
    /// `wakes` as in `Only`; `looks` are side lookups that wake nothing but count as declared.
    Looks {
        wakes: &'static [&'static str],
        looks: &'static [&'static str],
    },
}

impl Reads {
    pub fn prefixes(&self) -> &'static [&'static str] {
        match self {
            Reads::Only(p) => p,
            Reads::Looks { wakes, .. } => wakes,
            Reads::None | Reads::Undeclarable(_) => &[],
        }
    }

    pub fn looks(&self) -> &'static [&'static str] {
        match self {
            Reads::Looks { looks, .. } => looks,
            _ => &[],
        }
    }

    pub fn declared(&self) -> Vec<&'static str> {
        self.prefixes()
            .iter()
            .chain(self.looks())
            .copied()
            .collect()
    }
}

/// Why a row keeps a period (`law-a-task-runs-on-a-cause-never-an-interval`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duty {
    Heartbeat,
    Sampler,
    Probe,
    Poll,
    /// A pass when no pass of any cause has run for one period; the row keeps every event wake.
    Backstop,
}

/// A row's period and the duty that earns it.
pub struct Period<S> {
    pub duty: Duty,
    pub why: &'static str,
    pub every: fn(&S) -> u64,
}

impl<S> Clone for Period<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Period<S> {}

impl<S> Period<S> {
    pub const fn new(duty: Duty, why: &'static str, every: fn(&S) -> u64) -> Self {
        Period { duty, why, every }
    }
}

/// One row of a task table: what the task is, what wakes it, and how it runs. `S` is the host's settings and `E` its effects.
pub struct Task<S: 'static, E: 'static> {
    pub name: &'static str,
    pub reads: Reads,
    /// `Signal` is shorthand for every effect of the task on the signal plane; `Work` leaves
    /// each effect on the plane `signal` gives it. A row says which, explicitly.
    pub plane: runtime::Plane,
    /// The task's effects on the signal plane: those whose only act is to page, send mail or
    /// publish a signal, run through a halt; every other effect is held. No signal effect
    /// may write the lifecycle store, start a unit or touch git.
    pub signal: &'static [&'static str],
    /// The tick a cause wakes it with, until the handler arms another body: (id, stream, kind). Starting the process runs none.
    pub boot: fn() -> (&'static str, &'static str, EventKind),
    /// The shortest time between two of its ticks, wake or not.
    pub cadence_ms: fn(&S) -> u64,
    /// The files and directories it reads, resolved from settings: a change to one wakes it.
    pub files: fn(&S) -> Vec<std::path::PathBuf>,
    /// The installed units whose end wakes it, heard on `unit/<name>/ran`, resolved from settings.
    pub units: fn(&S) -> Vec<String>,
    /// The forge kinds whose `forge.changed` wakes it.
    pub forge: &'static [runtime::ForgeKind],
    /// The MQTT filters whose messages wake it, each run carrying them in `Ctx::delivered`: the newest
    /// payload of each topic heard since its last run, so a topic it declares states what stands, never one-shot events.
    pub topics: &'static [&'static str],
    /// Its period, for a task whose duty is a period; `None` runs no tick because time passed.
    pub period: Option<Period<S>>,
    /// What the row's wake adds to the one its other declarations make: [`wake::keep`] adds none.
    pub wake: fn(&S, runtime::Wake) -> runtime::Wake,
    /// Every effect or probe name the handler can ask for.
    pub effects: &'static [&'static str],
    /// The runners of the effects this task alone emits; an effect several tasks emit is in `SHARED`.
    pub runners: &'static [(&'static str, Runner<E>)],
    /// Every config key building the task reads, as slices so a wrapped crate's own list joins whole.
    pub keys: &'static [&'static [&'static str]],
    pub build: fn(&S) -> Registration,
}

impl<S, E> Clone for Task<S, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, E> Copy for Task<S, E> {}

impl<S, E> Task<S, E> {
    pub fn stream(&self) -> &'static str {
        (self.boot)().1
    }

    /// The plane a halt reads for this task's effect `name`; `shared` are the effects every task may run on the signal plane.
    pub fn plane_of(&self, name: &str, shared: &[&str]) -> runtime::Plane {
        if self.plane == runtime::Plane::Signal
            || self.signal.contains(&name)
            || shared.contains(&name)
        {
            runtime::Plane::Signal
        } else {
            runtime::Plane::Work
        }
    }
}

#[cfg(test)]
pub(crate) mod row_fixture {
    use super::*;
    use crate::fixture::Pins;

    pub(crate) fn row(plane: runtime::Plane, signal: &'static [&'static str]) -> Task<Pins, ()> {
        Task {
            name: "t",
            reads: Reads::Only(&["lifecycle/"]),
            plane,
            signal,
            boot: || ("t", "t.stream", EventKind::new("t.tick", "")),
            cadence_ms: |_| 5,
            files: |s| vec![s.run_dir().join("f")],
            units: |_| vec!["u".into()],
            forge: &[],
            topics: &[],
            period: None,
            wake: wake::keep,
            effects: &[],
            runners: &[],
            keys: &[],
            build: |_| panic!("not built"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::row_fixture::row;
    use super::*;

    #[test_id(t9ucnii)]
    #[test]
    fn an_effect_is_on_the_signal_plane_only_when_the_row_or_the_host_says_so() {
        let work = row(runtime::Plane::Work, &["t.page"]);
        assert_eq!(work.plane_of("t.page", &[]), runtime::Plane::Signal);
        assert_eq!(work.plane_of("t.write", &[]), runtime::Plane::Work);
        assert_eq!(
            work.plane_of("t.write", &["t.write"]),
            runtime::Plane::Signal
        );
        let signal = row(runtime::Plane::Signal, &[]);
        assert_eq!(signal.plane_of("t.write", &[]), runtime::Plane::Signal);
    }

    #[test_id(t7qeu9v)]
    #[test]
    fn a_shared_effect_is_on_the_signal_plane_for_a_row_that_declares_no_signal_effect() {
        let work = row(runtime::Plane::Work, &[]);
        assert_eq!(work.plane_of("t.page", &["t.page"]), runtime::Plane::Signal);
        assert_eq!(work.plane_of("t.page", &["other"]), runtime::Plane::Work);
    }

    #[test_id(tjmq4nh)]
    #[test]
    fn reads_name_the_prefixes_that_wake_and_those_that_only_look() {
        let r = Reads::Looks {
            wakes: &["a/"],
            looks: &["b/"],
        };
        assert_eq!(
            (r.prefixes(), r.looks(), r.declared()),
            (&["a/"][..], &["b/"][..], vec!["a/", "b/"])
        );
        assert!(Reads::Undeclarable("why").declared().is_empty());
    }

    #[test_id(t5d9lsv)]
    #[test]
    fn a_read_that_only_wakes_looks_at_nothing_and_one_that_reads_nothing_declares_nothing() {
        let only = Reads::Only(&["a/", "b/"]);
        assert_eq!(
            (only.prefixes(), only.looks()),
            (&["a/", "b/"][..], &[][..])
        );
        assert_eq!(only.declared(), ["a/", "b/"]);
        assert!(Reads::None.declared().is_empty());
    }

    #[test_id(tsd9v8m)]
    #[test]
    fn a_host_round_holds_back_every_job_but_an_express_one() {
        assert!(startable_now(false, false));
        assert!(!startable_now(false, true));
        assert!(startable_now(true, true));
        assert!(startable_now(true, false));
    }

    #[test_id(t3sqy5i)]
    #[test]
    fn a_rows_stream_is_the_stream_its_boot_tick_names() {
        assert_eq!(row(runtime::Plane::Work, &[]).stream(), "t.stream");
    }
}
