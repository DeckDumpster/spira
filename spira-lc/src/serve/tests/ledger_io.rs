use super::*;
use std::sync::mpsc;

/// A keeping ledger whose record already holds an answer to `id`.
fn ledger_keeping(id: &str) -> super::Ledger {
    let kept = super::super::record::Record::in_process(Duration::from_secs(60), None);
    kept.answer(id, &crate::callers::Answer::out(0, "kept".to_string()));
    super::Ledger::keeping(Duration::from_secs(60), kept)
}

/// A send whose thread stops in its look at the kept record until `release` is dropped; the
/// returned channel says it has arrived.
fn sending_held_in_lookup(
    ledger: &super::Ledger,
    id: &'static str,
    work: impl FnOnce() -> crate::callers::Answer + Send + 'static,
) -> (Sent, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let ledger = ledger.clone();
    let (tx, rx) = mpsc::channel();
    let (arrived, arrival) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        super::super::LOOKUP_HOLD.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                arrived.send(()).unwrap();
                let _ = released.recv();
            }));
        });
        let _ = tx.send(ledger.answer_in_time(id, HUNG, &mut false, work));
    });
    (rx, arrival, release)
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
    let ledger = ledger_keeping("a");
    let (first, arrival, release) = sending_held_in_lookup(&ledger, "a", || {
        crate::callers::Answer::out(0, "a".to_string())
    });
    arrival.recv_timeout(HUNG).expect("a is in its lookup");
    let other = sending(&ledger, "b", HUNG, || {
        crate::callers::Answer::out(0, "b".to_string())
    })
    .recv_timeout(HUNG);
    drop(release);
    let other = other.expect("b waited on a's ledger I/O");
    assert_eq!(other.unwrap().stdout, "b");
    assert_eq!(first.recv_timeout(HUNG).unwrap().unwrap().stdout, "kept");
}

#[test_id(tk0rz3b)]
#[test]
fn a_second_send_waits_on_the_first_ones_ledger_read_and_gets_the_kept_answer() {
    let ledger = ledger_keeping("a");
    let never = || -> crate::callers::Answer { panic!("a kept answer is replayed, not run") };
    let (first, arrival, release) = sending_held_in_lookup(&ledger, "a", never);
    arrival.recv_timeout(HUNG).expect("a is in its lookup");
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
    drop(release);
    assert!(matches!(
        short.expect("the second send is bounded by its own deadline"),
        Err(super::super::NoAnswer::Timeout)
    ));
    assert_eq!(first.recv_timeout(HUNG).unwrap().unwrap().stdout, "kept");
    assert_eq!(waiter.recv_timeout(HUNG).unwrap().unwrap().stdout, "kept");
}
