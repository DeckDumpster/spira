//! The observe's four gate-records reads, run off its path: a slow one costs the placements it
//! would have given, never the observe.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use landing_pass::gateq::{GateQueue, Job, Where};
use spira_config::admission::{gate_occupancy, Occupancy};
use task_kernel::world::ObserveTime;

/// How long an observe waits for the reads: the longest deadline any call may carry.
pub const WAIT: Duration = Duration::from_secs(5);

/// One of the reads, in the order they are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Queue,
    Admission,
    HostSlot,
    Backoffs,
}

impl Read {
    /// The observe phase the read is, as the marker, the BLIND line and `open_phase` name it.
    pub fn phase(self) -> &'static str {
        match self {
            Read::Queue => "mark_gated.queue",
            Read::Admission => "mark_gated.admission",
            Read::HostSlot => "mark_gated.host_slot",
            Read::Backoffs => "mark_gated.backoffs",
        }
    }

    pub fn gauge(self) -> &'static str {
        match self {
            Read::Queue => "spira_observe_phase_seconds_mark_gated_queue",
            Read::Admission => "spira_observe_phase_seconds_mark_gated_admission",
            Read::HostSlot => "spira_observe_phase_seconds_mark_gated_host_slot",
            Read::Backoffs => "spira_observe_phase_seconds_mark_gated_backoffs",
        }
    }
}

/// What the reads found; `None` is a read that did not finish, and so is every one after it.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub jobs: Option<Vec<(Where, Job)>>,
    pub admission: Option<Occupancy>,
    pub host_round: Option<bool>,
    pub backoffs: Option<Vec<(String, u64)>>,
}

#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub found: Found,
    /// How long each finished read took, seconds.
    pub took: Vec<(Read, f64)>,
    /// The read the observe gave up on, and how long it had been open.
    pub open: Option<(Read, f64)>,
}

/// Where the reads look.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub run: PathBuf,
    pub host_slot: Option<PathBuf>,
    pub certify_par: u64,
}

type Before = Arc<dyn Fn(Read) + Send + Sync + std::panic::RefUnwindSafe>;
type Opened = Box<dyn Fn(Read) + Send>;

#[derive(Default)]
struct Reading {
    alive: Weak<()>,
    found: Found,
    took: Vec<(Read, f64)>,
    open: Option<(Read, Instant)>,
    opened: Option<Opened>,
}

#[derive(Clone, Default)]
pub struct GateRecords {
    pub time: ObserveTime,
    /// Called on the reading thread before each read.
    pub before: Option<Before>,
    reading: Arc<Mutex<Reading>>,
}

impl std::fmt::Debug for GateRecords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GateRecords")
    }
}

impl PartialEq for GateRecords {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for GateRecords {}

fn lock(reading: &Mutex<Reading>) -> MutexGuard<'_, Reading> {
    reading.lock().unwrap_or_else(|e| e.into_inner())
}

impl GateRecords {
    /// What the reads found within `span`, telling `opened` each read as it begins. One run of the
    /// reads is in flight at a time, so a stuck read holds one thread; while one is, nothing is
    /// waited for.
    pub fn read(&self, dirs: Dirs, span: Duration, opened: Opened) -> Answer {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        {
            let mut held = lock(&self.reading);
            if held.alive.upgrade().is_some() {
                return Answer {
                    open: held
                        .open
                        .map(|(r, at)| (r, self.time.since(at).as_secs_f64())),
                    ..Default::default()
                };
            }
            let alive = Arc::new(());
            *held = Reading {
                alive: Arc::downgrade(&alive),
                opened: Some(opened),
                open: Some((Read::Queue, self.time.now())),
                ..Default::default()
            };
            let records = self.clone();
            std::thread::spawn(move || {
                records.run(&dirs);
                drop(alive);
                let _ = tx.send(());
            });
        }
        let done = self.time.wait(&rx, span).is_some();
        let mut held = lock(&self.reading);
        held.opened = None;
        Answer {
            found: held.found.clone(),
            took: held.took.clone(),
            open: held
                .open
                .filter(|_| !done)
                .map(|(r, at)| (r, self.time.since(at).as_secs_f64())),
        }
    }

    fn run(&self, dirs: &Dirs) {
        self.step(
            Read::Queue,
            || GateQueue::new(&dirs.run).pending(),
            |f, v| f.jobs = Some(v),
        );
        self.step(
            Read::Admission,
            || gate_occupancy(&dirs.run, dirs.certify_par),
            |f, v| f.admission = Some(v),
        );
        self.step(
            Read::HostSlot,
            || {
                dirs.host_slot
                    .as_deref()
                    .is_some_and(round_vm::host::HostSlot::is_held)
            },
            |f, v| f.host_round = Some(v),
        );
        self.step(
            Read::Backoffs,
            || landing_pass::records::gate_backoffs(&dirs.run),
            |f, v| f.backoffs = Some(v),
        );
    }

    fn step<T>(&self, read: Read, make: impl FnOnce() -> T, keep: impl FnOnce(&mut Found, T)) {
        let began = self.time.now();
        {
            let mut held = lock(&self.reading);
            held.open = Some((read, began));
            if let Some(opened) = &held.opened {
                opened(read);
            }
        }
        if let Some(before) = &self.before {
            before(read);
        }
        let value = make();
        let mut held = lock(&self.reading);
        keep(&mut held.found, value);
        held.took.push((read, self.time.since(began).as_secs_f64()));
        held.open = None;
    }
}
