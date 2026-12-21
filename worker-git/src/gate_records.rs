//! The observe's four gate-records reads, each run off its path: a slow one costs the placements
//! it would have given, never the observe or what the other reads found.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use landing_pass::gateq::{GateQueue, Job, Where};
use spira_config::admission::{gate_occupancy, Occupancy};
use task_kernel::world::ObserveTime;

/// How long an observe waits for the reads: the longest deadline any call may carry.
pub const WAIT: Duration = Duration::from_secs(5);

/// One of the reads, in the order they are waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Queue,
    Admission,
    HostSlot,
    Backoffs,
}

impl Read {
    pub const ALL: [Read; 4] = [Read::Queue, Read::Admission, Read::HostSlot, Read::Backoffs];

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

/// What the reads found; `None` is a read that has not answered.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub jobs: Option<Vec<(Where, Job)>>,
    pub admission: Option<Occupancy>,
    pub host_round: Option<deciders::gate_worker::HostRound>,
    pub backoffs: Option<Vec<(String, u64)>>,
}

#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub found: Found,
    /// How long each finished read took, seconds.
    pub took: Vec<(Read, f64)>,
    /// The reads the observe gave up on, and how long each had been open.
    pub open: Vec<(Read, f64)>,
}

/// Where the reads look.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub run: PathBuf,
    pub host_slot: Option<PathBuf>,
    pub certify_par: u64,
}

#[derive(Clone)]
enum Value {
    Queue(Vec<(Where, Job)>),
    Admission(Occupancy),
    HostSlot(deciders::gate_worker::HostRound),
    Backoffs(Vec<(String, u64)>),
}

fn value_of(read: Read, dirs: &Dirs) -> Value {
    match read {
        Read::Queue => Value::Queue(GateQueue::new(&dirs.run).pending()),
        Read::Admission => Value::Admission(gate_occupancy(&dirs.run, dirs.certify_par)),
        Read::HostSlot => {
            let (open, repo) = crate::gate_worker::host_round_in(dirs.host_slot.as_deref());
            Value::HostSlot(deciders::gate_worker::HostRound { open, repo })
        }
        Read::Backoffs => Value::Backoffs(landing_pass::records::gate_backoffs(&dirs.run)),
    }
}

#[derive(Default)]
struct Outcome {
    answer: Option<(Value, f64)>,
    waiting: Vec<Sender<()>>,
}

/// One run of one read.
struct Flight {
    began: Instant,
    alive: Weak<()>,
    outcome: Mutex<Outcome>,
}

type Before = Arc<dyn Fn(Read) + Send + Sync + std::panic::RefUnwindSafe>;
type Await = Arc<dyn Fn(Read, &Receiver<()>, Duration) + Send + Sync + std::panic::RefUnwindSafe>;

#[derive(Clone, Default)]
pub struct GateRecords {
    pub time: ObserveTime,
    /// Called on a read's own thread before it reads.
    pub before: Option<Before>,
    /// Stands in for waiting out a span on a read's answer.
    pub waiting: Option<Await>,
    flights: Arc<Mutex<[Option<Arc<Flight>>; 4]>>,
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

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(|e| e.into_inner())
}

impl GateRecords {
    /// What the reads found within `span`, telling `waiting_on` each read as it is waited for. One
    /// run of each read is in flight at a time, so a stuck read holds one thread; an observe that
    /// finds one in flight waits for it only until it is `WAIT` old.
    pub fn read(&self, dirs: Dirs, span: Duration, waiting_on: &dyn Fn(Read)) -> Answer {
        let flights = Read::ALL.map(|read| (read, self.flight(read, &dirs)));
        let began = self.time.now();
        let mut answer = Answer::default();
        for (read, flight) in &flights {
            let (tx, rx) = std::sync::mpsc::channel();
            let answered = {
                let mut outcome = lock(&flight.outcome);
                if outcome.answer.is_none() {
                    outcome.waiting.push(tx);
                }
                outcome.answer.is_some()
            };
            if !answered {
                waiting_on(*read);
                let left = span
                    .saturating_sub(self.time.since(began))
                    .min(WAIT.saturating_sub(self.time.since(flight.began)));
                match &self.waiting {
                    Some(wait) => wait(*read, &rx, left),
                    None => drop(self.time.wait(&rx, left)),
                }
            }
            let Some((value, secs)) = lock(&flight.outcome).answer.clone() else {
                answer
                    .open
                    .push((*read, self.time.since(flight.began).as_secs_f64()));
                continue;
            };
            answer.took.push((*read, secs));
            match value {
                Value::Queue(v) => answer.found.jobs = Some(v),
                Value::Admission(v) => answer.found.admission = Some(v),
                Value::HostSlot(v) => answer.found.host_round = Some(v),
                Value::Backoffs(v) => answer.found.backoffs = Some(v),
            }
        }
        answer
    }

    /// The run of `read` now in flight, else a new one.
    fn flight(&self, read: Read, dirs: &Dirs) -> Arc<Flight> {
        let mut flights = lock(&self.flights);
        let slot = &mut flights[read as usize];
        if let Some(flight) = slot.as_ref().filter(|f| f.alive.upgrade().is_some()) {
            return Arc::clone(flight);
        }
        let alive = Arc::new(());
        let flight = Arc::new(Flight {
            began: self.time.now(),
            alive: Arc::downgrade(&alive),
            outcome: Mutex::default(),
        });
        *slot = Some(Arc::clone(&flight));
        let (run, dirs, time, before) = (
            Arc::clone(&flight),
            dirs.clone(),
            self.time.clone(),
            self.before.clone(),
        );
        std::thread::spawn(move || {
            if let Some(before) = before {
                before(read);
            }
            let value = value_of(read, &dirs);
            let mut outcome = lock(&run.outcome);
            outcome.answer = Some((value, time.since(run.began).as_secs_f64()));
            drop(alive);
            for waiter in outcome.waiting.drain(..) {
                let _ = waiter.send(());
            }
        });
        flight
    }
}
