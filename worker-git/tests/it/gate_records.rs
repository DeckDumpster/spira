// The transitions observe answers a readable snapshot whichever gate-records read stalls, naming
// that read in its answer and its phase metric.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spira_otel::fixture::{Seen, Sink};
use task_kernel::world::{ObserveTime, World};
use worker_git::alerted::Alerted;
use worker_git::gate_records::{self, Read};
use worker_git::transitions::{Gating, RunFacts, Snapshot, STORE_BOUND};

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

/// Holds `stalled` open until the returned sender drops; the observe's wait for the reads ends as
/// soon as that read has been entered.
fn stall(alerted: &mut Alerted, stalled: Read) -> std::sync::mpsc::Sender<()> {
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let (entered_tx, entered_rx) = (Mutex::new(entered_tx), Mutex::new(entered_rx));
    let release_rx = Mutex::new(release_rx);
    alerted.gate_records.before = Some(Arc::new(move |read| {
        if read == stalled {
            entered_tx.lock().unwrap().send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv();
        }
    }));
    alerted.gate_records.time = ObserveTime {
        now: None,
        lapse: Some(Arc::new(move |span| {
            assert!(span <= gate_records::WAIT && span < STORE_BOUND, "{span:?}");
            entered_rx.lock().unwrap().recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's signal
        })),
    };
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
        // Placements from reads that finished stand: backoffs is the only read after all three.
        let queued = (read == Read::Backoffs).then_some(Gating::Queued);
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
        if read != Read::Queue {
            assert!(took(Read::Queue.gauge()), "{name}: {seen:?}");
        }

        // The stuck read is still in flight: the next observe does not wait on it, nor start another.
        let again = observe(&alerted, root.path());
        assert!(again.readable, "{name}: {}", again.why);
        assert_eq!(again.gate_unread.as_deref(), Some(name));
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
    for read in [Read::Queue, Read::Admission, Read::HostSlot, Read::Backoffs] {
        assert!(seen.iter().any(|p| p.name == read.gauge()), "{seen:?}");
    }
}
