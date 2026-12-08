use super::*;
use std::io::Write;
use std::sync::mpsc;

/// A keeping ledger whose kept answer to `id` is a FIFO: reading it blocks until the returned
/// writer is dropped.
fn ledger_blocked_on(id: &str) -> (testkit::TempDir, super::Ledger, Fifo) {
    let dir = testkit::TempDir::new("lc-ledger-io");
    let ledger = super::Ledger::keeping(Duration::from_secs(60), dir.join("kept")).unwrap();
    let path = ledger.0.kept.as_ref().unwrap().file(id);
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    (dir, ledger, Fifo(path))
}

struct Fifo(std::path::PathBuf);

impl Fifo {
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
    let waiter = sending(&ledger, "a", HUNG, never);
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
