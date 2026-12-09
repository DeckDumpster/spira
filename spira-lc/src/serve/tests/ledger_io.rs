use super::*;
use std::io::Write;
use std::sync::mpsc;

/// A keeping ledger whose kept answer to `id` is a FIFO: reading it blocks until the returned
/// writer is dropped.
fn ledger_blocked_on(id: &str) -> (testkit::TempDir, super::Ledger, Fifo) {
    let dir = testkit::TempDir::new("lc-ledger-io");
    let ledger = super::Ledger::keeping(Duration::from_secs(60), dir.join("kept")).unwrap();
    let path = ledger.0.kept.as_ref().unwrap().file(id);
    (dir, ledger, Fifo::at(path))
}

struct Fifo(std::path::PathBuf);

impl Fifo {
    fn at(path: std::path::PathBuf) -> Fifo {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        Fifo(path)
    }

    /// Returns only once the ledger has opened the FIFO to read it, so the I/O is under way.
    fn reader_arrived(&self) -> std::fs::File {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&self.0)
            .unwrap()
    }
}

type Sent = mpsc::Receiver<Result<crate::callers::Answer, super::super::NoAnswer>>;

fn sending(
    ledger: &super::Ledger,
    id: &'static str,
    wait: Duration,
    work: impl FnOnce() -> crate::callers::Answer + Send + 'static,
) -> Sent {
    let ledger = ledger.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ledger.answer_in_time(id, wait, &mut false, work));
    });
    rx
}

/// Bounds only a failing run: a passing one is answered by a signal.
const HUNG: Duration = Duration::from_secs(5);

#[test_id(t6tn6i3)]
#[test]
fn one_ids_blocked_ledger_io_does_not_delay_another_ids_work() {
    let (_dir, ledger, fifo) = ledger_blocked_on("a");
    let first = sending(&ledger, "a", HUNG, || {
        crate::callers::Answer::out(0, "a".to_string())
    });
    let stuck = fifo.reader_arrived();
    let other = sending(&ledger, "b", HUNG, || {
        crate::callers::Answer::out(0, "b".to_string())
    })
    .recv_timeout(HUNG);
    drop(stuck);
    let other = other.expect("b waited on a's ledger I/O");
    assert_eq!(other.unwrap().stdout, "b");
    assert_eq!(first.recv_timeout(HUNG).unwrap().unwrap().stdout, "a");
}

#[test_id(tk0rz3b)]
#[test]
fn a_second_send_waits_on_the_first_ones_ledger_read_and_gets_the_kept_answer() {
    let (_dir, ledger, fifo) = ledger_blocked_on("a");
    let never = || -> crate::callers::Answer { panic!("a kept answer is replayed, not run") };
    let first = sending(&ledger, "a", HUNG, never);
    let mut stuck = fifo.reader_arrived();
    let short = sending(&ledger, "a", Duration::from_millis(30), never).recv_timeout(HUNG);
    let rec = Arc::new(state_store::phases::Recorder::default());
    let (parking, parked) = mpsc::channel();
    let (answered, waiter) = mpsc::channel();
    let (theirs, tracked) = (ledger.clone(), Arc::clone(&rec));
    std::thread::spawn(move || {
        let _tracking = state_store::phases::track_scoped(tracked);
        super::super::PARK_HOLD.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || parking.send(()).unwrap()));
        });
        // Longer than HUNG, so only a wake-up can answer it in time.
        let _ = answered.send(theirs.answer_in_time("a", HUNG * 6, &mut false, never));
    });
    parked.recv_timeout(HUNG).expect("the waiter parked");
    assert_eq!(rec.snapshot().open, Some("ledger_lock_wait"));
    stuck
        .write_all(br#"{"code":0,"stdout":"kept","stderr":""}"#)
        .unwrap();
    drop(stuck);
    assert!(matches!(
        short.expect("the second send is bounded by its own deadline"),
        Err(super::super::NoAnswer::Timeout)
    ));
    assert_eq!(first.recv_timeout(HUNG).unwrap().unwrap().stdout, "kept");
    assert_eq!(waiter.recv_timeout(HUNG).unwrap().unwrap().stdout, "kept");
}

#[test_id(t0ccuk4)]
#[test]
fn an_answer_write_that_is_stuck_is_the_spans_open_ledger_io() {
    let dir = testkit::TempDir::new("lc-ledger-write");
    let ledger = super::Ledger::keeping(Duration::from_secs(60), dir.join("kept")).unwrap();
    let fifo = Fifo::at(
        ledger
            .0
            .kept
            .as_ref()
            .unwrap()
            .file("a")
            .with_extension("tmp"),
    );
    let rec = Arc::new(state_store::phases::Recorder::default());
    let (answered, answer) = mpsc::channel();
    let tracked = Arc::clone(&rec);
    std::thread::spawn(move || {
        let _tracking = state_store::phases::track_scoped(tracked);
        // Larger than a pipe's buffer, so the write stays open until it is drained.
        let _ = answered.send(ledger.answer_in_time("a", HUNG, &mut false, || {
            crate::callers::Answer::out(0, "a".repeat(1 << 21))
        }));
    });
    let mut stuck = std::fs::File::open(&fifo.0).unwrap();
    let open = rec.snapshot().open;
    std::io::copy(&mut stuck, &mut std::io::sink()).unwrap();
    assert_eq!(open, Some("ledger_io"));
    assert_eq!(
        answer.recv_timeout(HUNG).unwrap().unwrap().stdout.len(),
        1 << 21
    );
}

#[test_id(tu1e84s)]
#[test]
fn a_sweep_walking_the_directory_does_not_hold_up_the_next_writes_sweep() {
    let dir = testkit::TempDir::new("lc-ledger-sweep");
    let ttl = Duration::from_secs(60);
    let kept = Arc::new(super::super::KeptAnswers {
        dir: dir.join("kept"),
        swept: std::sync::Mutex::new(Instant::now() - ttl),
    });
    let (walking, walks) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let theirs = Arc::clone(&kept);
    let first = std::thread::spawn(move || {
        super::super::SWEEP_HOLD.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                walking.send(()).unwrap();
                let _ = released.recv();
            }));
        });
        theirs.sweep(ttl);
    });
    walks
        .recv_timeout(HUNG)
        .expect("the first sweep is walking");
    let (swept, second) = mpsc::channel();
    std::thread::spawn(move || {
        kept.sweep(ttl);
        let _ = swept.send(());
    });
    let second = second.recv_timeout(HUNG);
    drop(release);
    first.join().unwrap();
    second.expect("the next sweep waited on the walk");
}
