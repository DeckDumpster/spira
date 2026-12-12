// The transitions observe answers a readable snapshot whichever gate-records read stalls, naming
// that read in its answer and its phase metric.

use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use spira_otel::fixture::{Seen, Sink};
use task_kernel::world::{ObserveTime, World};
use worker_git::alerted::Alerted;
use worker_git::gate_records::{self, Read};
use worker_git::transitions::{Gating, RunFacts, Snapshot, PHASE_MARKER, STORE_BOUND};

/// A cap on a wait for a signal.
const CAP: Duration = Duration::from_secs(30);

/// A run directory whose gate queue holds `sp-queued`'s job, observed with one activated release.
fn observer(root: &std::path::Path, sink: &Sink) -> Alerted {
    let run = root.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let job = landing_pass::gateq::Job::new("r", "spira/sp-queued", "sp-queued", "t1", false);
    assert!(landing_pass::gateq::GateQueue::new(&run)
        .enqueue(&job)
        .unwrap());
    let mut alerted = Alerted::new(World {
        run_dir: run,
        metrics_endpoint: Some(sink.addr().to_string()),
        ..Default::default()
    });
    alerted.run_volume.read = Some(Arc::new(|_, _| RunFacts {
        releases: Some(Ok(vec![release::machine::Release {
            sha: "cur".into(),
            events: vec![],
        }])),
        ..Default::default()
    }));
    alerted
}

fn observe(alerted: &Alerted, root: &std::path::Path) -> Snapshot {
    let bead = |id: &str, state: &str| serde_json::json!({"id": id, "repo": "r", "state": state, "since": 5});
    let input = serde_json::json!({
        "window_s": 2100,
        "certify_par": 1,
        "releases": root.join("releases"),
        "release_repo": "r",
        "dwell": {
            "beads": [bead("sp-queued", "SUBMITTED"), bead("sp-other", "SUBMITTED"), bead("sp-busy", "WORKING")],
            "horizon": 1,
            "last": {},
        },
    });
    serde_json::from_str(&alerted.transitions_snapshot(&input.to_string()).unwrap()).unwrap()
}

/// The points pushed by an observe that ran to its end, the open read's among them; the test's
/// own deadline ends a push that never comes.
fn pushed(sink: &Sink) -> Vec<Seen> {
    loop {
        let seen = sink.received(CAP);
        if seen.iter().any(|p| p.label("open_phase") == Some("done")) {
            return seen;
        }
        std::thread::yield_now();
    }
}

/// Holds `stalled` open until the returned sender drops. The observe's wait on it ends once the
/// read has been entered; its wait on any other lasts until that read answers.
fn stall(alerted: &mut Alerted, stalled: Read) -> Sender<()> {
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let entered_rx = Mutex::new(Some(entered_rx));
    let release_rx = Mutex::new(release_rx);
    alerted.gate_records.before = Some(Arc::new(move |read| {
        if read == stalled {
            entered_tx.lock().unwrap().send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv();
        }
    }));
    alerted.gate_records.waiting = Some(Arc::new(move |read, answered, span| {
        assert!(span <= gate_records::WAIT && span < STORE_BOUND, "{span:?}");
        if read != stalled {
            answered.recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's answer
        } else if let Some(entered) = entered_rx.lock().unwrap().take() {
            entered.recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's signal
        }
    }));
    release_tx
}

fn gate_of(snap: &Snapshot, id: &str) -> Option<Gating> {
    snap.beads.iter().find(|b| b.id == id).unwrap().gate.clone()
}

#[test_id(tq419m1)]
#[test]
fn a_stalled_gate_read_leaves_a_readable_snapshot_naming_it_and_every_bead_still_watched() {
    let cases = [
        (Read::Queue, "the gate queue"),
        (Read::Admission, "the gate slot leases"),
        (Read::HostSlot, "the host round slot"),
        (Read::Backoffs, "the gate back-off records"),
    ];
    for (read, name) in cases {
        let root = testkit::TempDir::new("gate-stall");
        let sink = Sink::start();
        let mut alerted = observer(root.path(), &sink);
        let _held = stall(&mut alerted, read);

        let snap = observe(&alerted, root.path());

        assert!(snap.readable, "{name}: {}", snap.why);
        assert_eq!(snap.gate_unread.as_deref(), Some(name));
        // A job still in the inbox turns on the queue and the host slot alone.
        let queued = matches!(read, Read::Admission | Read::Backoffs).then_some(Gating::Queued);
        assert_eq!(gate_of(&snap, "sp-queued"), queued, "{name}");
        assert_eq!(gate_of(&snap, "sp-other"), None, "{name}");
        let busy = snap.beads.iter().find(|b| b.id == "sp-busy").unwrap();
        assert_eq!((busy.state.as_str(), busy.since), ("WORKING", 5));

        let seen = pushed(&sink);
        let open = |phase: &str| {
            seen.iter().any(|p| {
                p.name == "spira_observe_phase_seconds_open" && p.label("open_phase") == Some(phase)
            })
        };
        assert!(open(read.phase()), "{name}: {seen:?}");
        let took = |gauge: &str| seen.iter().any(|p| p.name == gauge);
        assert!(!took(read.gauge()), "{name}: {seen:?}");
        assert!(took("spira_observe_phase_seconds_mark_gated"), "{seen:?}");
        for other in Read::ALL.into_iter().filter(|other| *other != read) {
            assert!(took(other.gauge()), "{name}: {seen:?}");
        }

        // The stuck read is still in flight: the next observe reads the other three afresh.
        let again = observe(&alerted, root.path());
        assert!(again.readable, "{name}: {}", again.why);
        assert_eq!(again.gate_unread.as_deref(), Some(name));
        assert_eq!(gate_of(&again, "sp-queued"), queued, "{name}");
    }
}

#[test_id(tjssipv)]
#[test]
fn reads_that_answer_place_the_bead_and_each_push_its_own_duration() {
    let root = testkit::TempDir::new("gate-read");
    let sink = Sink::start();
    let snap = observe(&observer(root.path(), &sink), root.path());

    assert_eq!(snap.gate_unread, None);
    assert_eq!(gate_of(&snap, "sp-queued"), Some(Gating::Queued));
    let seen = pushed(&sink);
    for read in Read::ALL {
        assert!(seen.iter().any(|p| p.name == read.gauge()), "{seen:?}");
    }
}

#[test_id(t9deriy)]
#[test]
fn an_observe_that_finds_a_healthy_read_in_flight_waits_for_it_and_starts_no_other() {
    let root = testkit::TempDir::new("gate-join");
    let sink = Sink::start();
    let mut alerted = observer(root.path(), &sink);
    let release = Mutex::new(Some(stall(&mut alerted, Read::Queue)));
    observe(&alerted, root.path());

    alerted.gate_records.before = Some(Arc::new(|read| assert_ne!(read, Read::Queue)));
    alerted.gate_records.waiting = Some(Arc::new(move |_, answered, _| {
        drop(release.lock().unwrap().take());
        answered.recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's answer
    }));
    let snap = observe(&alerted, root.path());

    assert_eq!(snap.gate_unread, None);
    assert_eq!(gate_of(&snap, "sp-queued"), Some(Gating::Queued));
}

#[test_id(tlkr0xx)]
#[test]
fn a_claimed_job_is_placed_by_its_lease_though_the_host_slot_stalls() {
    let root = testkit::TempDir::new("gate-claimed");
    let sink = Sink::start();
    let mut alerted = observer(root.path(), &sink);
    landing_pass::gateq::GateQueue::new(&root.path().join("run"))
        .claim(1)
        .unwrap();
    let _held = stall(&mut alerted, Read::HostSlot);

    let snap = observe(&alerted, root.path());

    assert_eq!(gate_of(&snap, "sp-queued"), Some(Gating::Queued));
}

/// A clock the test moves.
fn moved_clock() -> (Arc<Mutex<Instant>>, ObserveTime) {
    let now = Arc::new(Mutex::new(Instant::now()));
    let read = Arc::clone(&now);
    let time = ObserveTime {
        now: Some(Arc::new(move || *read.lock().unwrap())),
        lapse: None,
    };
    (now, time)
}

#[test_id(tbcqbmn)]
#[test]
fn the_wait_for_the_reads_shrinks_with_what_is_left_of_the_bound_and_of_a_stuck_read() {
    let root = testkit::TempDir::new("gate-span");
    let sink = Sink::start();
    let mut alerted = observer(root.path(), &sink);
    let _held = stall(&mut alerted, Read::Queue);
    let (observe_now, observe_time) = moved_clock();
    let (reads_now, reads_time) = moved_clock();
    alerted.world.time = observe_time;
    alerted.gate_records.time = reads_time;
    let facts = alerted.run_volume.read.take().unwrap();
    // All but a second of the bound goes before the gate records are reached.
    alerted.run_volume.read = Some(Arc::new(move |run, releases| {
        *observe_now.lock().unwrap() += STORE_BOUND - Duration::from_secs(1);
        facts(run, releases)
    }));
    let spans = Arc::new(Mutex::new(vec![]));
    let (seen, stalled) = (
        Arc::clone(&spans),
        alerted.gate_records.waiting.take().unwrap(),
    );
    alerted.gate_records.waiting = Some(Arc::new(move |read, answered, span| {
        if read == Read::Queue {
            seen.lock().unwrap().push(span);
        }
        stalled(read, answered, span);
    }));

    let first = observe(&alerted, root.path());
    *reads_now.lock().unwrap() += gate_records::WAIT;
    let second = observe(&alerted, root.path());

    assert!(
        first.readable && second.readable,
        "{} {}",
        first.why,
        second.why
    );
    let spans = spans.lock().unwrap();
    assert!(
        spans[0] > Duration::ZERO && spans[0] < Duration::from_secs(1),
        "{spans:?}"
    );
    assert_eq!(spans[1], Duration::ZERO, "{spans:?}");
}

#[test_id(thrm3gq)]
#[test]
fn an_observe_that_goes_blind_on_a_gate_read_names_it_in_its_line_and_its_marker() {
    let root = testkit::TempDir::new("gate-blind");
    let sink = Sink::start();
    let mut alerted = observer(root.path(), &sink);
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    alerted.gate_records.waiting = Some(Arc::new(move |read, answered, _| {
        if read == Read::Backoffs {
            entered_tx.lock().unwrap().send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv();
        } else {
            answered.recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's answer
        }
    }));
    alerted.gate_records.before = Some(Arc::new(|read| {
        if read == Read::Backoffs {
            std::thread::park();
        }
    }));
    let entered_rx = Mutex::new(entered_rx);
    // The observe's bound lapses once the wait on the back-offs has begun.
    alerted.world.time.lapse = Some(Arc::new(move |_| {
        entered_rx.lock().unwrap().recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's signal
    }));

    let snap = observe(&alerted, root.path());

    assert!(!snap.readable);
    assert!(
        snap.why
            .starts_with("the gate back-off records had not answered")
            && snap.why.contains("the mark_gated.backoffs phase"),
        "{}",
        snap.why
    );
    let marker = root.path().join("run").join(PHASE_MARKER);
    // The marker is written off the observe's path; the test's own deadline ends a wait for it.
    while !std::fs::read_to_string(&marker)
        .unwrap_or_default()
        .contains(Read::Backoffs.phase())
    {
        std::thread::yield_now();
    }
    drop(release_tx);
}
