use super::*;
use std::io::{BufRead, Write};
use std::os::unix::net::{UnixListener, UnixStream};

/// What outlives a server process: the memory file systemd holds for it, and the run directory.
pub(super) struct Service {
    pub(super) memory: std::os::fd::OwnedFd,
    pub(super) run: std::path::PathBuf,
}

impl Service {
    pub(super) fn new(run: std::path::PathBuf) -> Service {
        Service {
            memory: super::super::record::memory_file().unwrap(),
            run,
        }
    }

    pub(super) fn store(&self) -> super::super::record::FdStore {
        super::super::record::FdStore {
            stored: Some(self.memory.try_clone().unwrap()),
            deposit: Box::new(|_| Err("the store already holds the record".to_string())),
        }
    }

    /// The next server process, handed the record as the descriptor store would.
    fn process(&self, r: &Rig) -> Arc<super::Door> {
        self.process_within(r, three_seconds())
    }

    fn process_within(&self, r: &Rig, deadlines: super::Deadlines) -> Arc<super::Door> {
        self.started(r, Some(self.store()), deadlines).0
    }

    pub(super) fn started(
        &self,
        r: &Rig,
        store: Option<super::super::record::FdStore>,
        deadlines: super::Deadlines,
    ) -> (Arc<super::Door>, super::super::record::LedgerStart) {
        let (kept, start) =
            super::super::record::open(Duration::from_secs(60), &self.run, store).unwrap();
        let door = Arc::new(super::Door {
            ledger: super::Ledger::keeping(Duration::from_secs(60), kept),
            work: Arc::clone(&r.door.work),
            deadlines,
            task_reads: None,
            host: crate::control::served::process(),
        });
        (door, start)
    }
}

/// Serves the first connection on `listener` with `door` and cuts it before its reply goes out:
/// the process applied the write and died.
fn serve_and_cut(listener: &UnixListener, door: &Arc<super::Door>) {
    let (cut, _) = listener.accept().unwrap();
    let mut head = String::new();
    std::io::BufReader::new(cut.try_clone().unwrap())
        .read_line(&mut head)
        .unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    client.write_all(head.as_bytes()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| super::serve_one(server, None, Instant::now(), door));
    });
    let _ = cut.shutdown(std::net::Shutdown::Both);
}

fn serve_next(listener: &UnixListener, door: &Arc<super::Door>) {
    let (stream, _) = listener.accept().unwrap();
    super::serve_one(stream, None, Instant::now(), door);
}

#[test_id(tmjw6xq)]
#[test]
fn a_write_cut_by_a_restart_is_answered_by_the_restarted_server_and_applied_once() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-restart");
    let path = dir.join("sock");
    let service = Service::new(dir.join("run"));
    let listener = UnixListener::bind(&path).unwrap();
    let before = service.process(&r);
    let argv: Vec<String> = ["content", "note", "sp-a", "x", "--writer", "bead.sh"]
        .map(String::from)
        .to_vec();
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            serve_next(&listener, &service.process(&r));
        });
        crate::client::configured(&[], || {
            crate::client::forward_within(
                path.to_str().unwrap(),
                &argv,
                None,
                Duration::from_secs(5),
                Duration::from_secs(2),
            )
        })
    });
    assert_eq!(answer.0, 0, "{answer:?}");
    assert_eq!(
        r.notes.mutations(),
        ["note sp-a x --writer bead.sh"],
        "the store holds the write once"
    );
}

#[test_id(t8hvn0a)]
#[test]
fn a_store_event_cut_by_a_restart_is_answered_and_advances_the_bead_once() {
    let r = rig(false, three_seconds());
    filed(&r.world.lock().unwrap(), "sp-a");
    let dir = testkit::TempDir::new("lc-restart-event");
    let path = dir.join("sock");
    let service = Service::new(dir.join("run"));
    let listener = UnixListener::bind(&path).unwrap();
    let before = service.process(&r);
    let argv = drop_argv(&r, "sp-a");
    let rows = history_rows(&r, "sp-a");
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            serve_next(&listener, &service.process(&r));
        });
        crate::client::configured(&[], || {
            crate::client::forward_within(
                path.to_str().unwrap(),
                &argv,
                None,
                Duration::from_secs(5),
                Duration::from_secs(2),
            )
        })
    });
    assert_eq!(answer.0, 0, "{answer:?}");
    assert_eq!(history_rows(&r, "sp-a"), rows + 1);
}

#[test_id(tvq4c2d)]
#[test]
fn a_write_cut_by_a_restart_that_never_ends_fails_naming_whether_it_landed() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-restart-gone");
    let path = dir.join("sock");
    let service = Service::new(dir.join("run"));
    let listener = UnixListener::bind(&path).unwrap();
    let before = service.process(&r);
    let argv: Vec<String> = ["content", "note", "sp-a", "x", "--writer", "bead.sh"]
        .map(String::from)
        .to_vec();
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            drop(listener);
            std::fs::remove_file(&path).unwrap();
        });
        crate::client::configured(&[], || {
            crate::client::forward_within(
                path.to_str().unwrap(),
                &argv,
                None,
                Duration::from_millis(400),
                Duration::from_millis(400),
            )
        })
    });
    assert_eq!(answer.0, 2, "{answer:?}");
    assert!(answer.2.contains("whether the write landed"), "{answer:?}");
    assert_eq!(
        r.notes.mutations(),
        ["note sp-a x --writer bead.sh"],
        "applied once, by the process that died"
    );
}

#[test_id(tem3zia)]
#[test]
fn a_write_the_dead_server_began_and_never_answered_is_not_applied_again_and_says_it_is_unknown() {
    let r = rig(true, fifty_ms());
    let service = Service::new(testkit::TempDir::new("lc-restart-begun").join("run"));
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    let before = service.process_within(&r, fifty_ms());
    let cut = send(&before, &argv, Some("req-1"));
    assert_eq!(
        cut.0, 2,
        "{cut:?}: the write is parked, so the first process answers its deadline"
    );
    let again = send(&service.process(&r), &argv, Some("req-1"));
    assert_eq!(again.0, 2, "{again:?}");
    assert!(again.1.contains("whether the write landed"), "{again:?}");
    assert!(
        r.notes.mutations().is_empty(),
        "the restarted server did not apply the write"
    );
    r.notes.release();
}

fn kept_answer(out: &str) -> crate::callers::Answer {
    crate::callers::Answer::out(0, out.to_string())
}

#[test_id(td9j0c4)]
#[test]
fn a_write_cut_with_the_run_directory_gone_is_answered_by_the_next_server_and_applied_once() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-restart-gone-run");
    let path = dir.join("sock");
    let service = Service::new(dir.join("run"));
    std::fs::create_dir_all(&service.run).unwrap();
    let listener = UnixListener::bind(&path).unwrap();
    let before = service.process(&r);
    std::fs::remove_dir_all(&service.run).unwrap();
    let argv: Vec<String> = ["content", "note", "sp-a", "x", "--writer", "bead.sh"]
        .map(String::from)
        .to_vec();
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            serve_next(&listener, &service.process(&r));
        });
        crate::client::configured(&[], || {
            crate::client::forward_within(
                path.to_str().unwrap(),
                &argv,
                None,
                Duration::from_secs(5),
                Duration::from_secs(2),
            )
        })
    });
    assert_eq!(answer.0, 0, "{answer:?}");
    assert_eq!(r.notes.mutations(), ["note sp-a x --writer bead.sh"]);
}

#[test_id(tm9n2r6)]
#[test]
fn a_write_begun_with_the_run_directory_gone_is_not_applied_again_and_says_it_is_unknown() {
    let r = rig(true, fifty_ms());
    let service = Service::new(testkit::TempDir::new("lc-restart-no-run").join("run"));
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    let before = service.process_within(&r, fifty_ms());
    assert_eq!(send(&before, &argv, Some("X")).0, 2);
    let again = send(&service.process(&r), &argv, Some("X"));
    assert_eq!(again.0, 2, "{again:?}");
    assert!(again.1.contains("whether the write landed"), "{again:?}");
    assert!(r.notes.mutations().is_empty());
    r.notes.release();
}

#[test_id(thtcavu)]
#[test]
fn a_stop_writes_the_record_so_a_restart_of_the_manager_that_empties_the_store_keeps_it() {
    let r = rig(true, fifty_ms());
    let dir = testkit::TempDir::new("lc-restart-manager");
    let service = Service::new(dir.join("run"));
    std::fs::create_dir_all(&service.run).unwrap();
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    let before = service.process_within(&r, fifty_ms());
    assert_eq!(
        send(&before, &argv, Some("X")).0,
        2,
        "X is begun and unanswered"
    );
    before
        .ledger
        .answer_in_time("Y", Duration::from_secs(1), &mut false, || {
            kept_answer("y-kept")
        })
        .unwrap();
    super::super::keep_record_for_next_start(Some(&before.ledger));
    assert!(service.run.join("kept-answers-at-stop").exists());

    let empty = super::super::record::FdStore {
        stored: None,
        deposit: Box::new(|_| Ok(())),
    };
    let (after, start) = service.started(&r, Some(empty), three_seconds());
    assert_eq!((start.kept, start.at_stop), ("fdstore", 2));
    assert!(!service.run.join("kept-answers-at-stop").exists());
    let x = send(&after, &argv, Some("X"));
    assert!(x.1.contains("whether the write landed"), "{x:?}");
    let y = send(&after, &argv, Some("Y"));
    assert_eq!((y.0, y.1.as_str()), (0, "y-kept"));
    assert!(r.notes.mutations().is_empty(), "nothing is applied again");
    r.notes.release();
}

#[test_id(tsezg34)]
#[test]
fn the_start_takes_the_union_of_the_stored_record_and_the_one_written_at_stop() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-restart-union");
    let service = Service::new(dir.join("run"));
    std::fs::create_dir_all(&service.run).unwrap();
    let ttl = Duration::from_secs(60);
    let stored = super::super::record::Record::in_file(
        ttl,
        std::fs::File::from(service.memory.try_clone().unwrap()),
        None,
    )
    .unwrap();
    stored.answer("X", &kept_answer("x-answer"));
    let stopped = super::super::record::Record::in_process(
        ttl,
        Some(service.run.join("kept-answers-at-stop")),
    );
    stopped.begin("X");
    stopped.answer("Z", &kept_answer("z-answer"));
    stopped.write_at_stop().unwrap();

    let (door, start) = service.started(&r, Some(service.store()), three_seconds());
    assert_eq!(start.at_stop, 2);
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    assert_eq!(send(&door, &argv, Some("X")).1, "x-answer");
    assert_eq!(send(&door, &argv, Some("Z")).1, "z-answer");
    assert!(r.notes.mutations().is_empty());
}

#[test_id(ths6q5f)]
#[test]
fn the_start_record_says_fdstore_with_a_stored_record_and_process_without_a_store() {
    let r = rig(false, three_seconds());
    let service = Service::new(testkit::TempDir::new("lc-restart-kept").join("run"));
    let (_, with) = service.started(&r, Some(service.store()), three_seconds());
    let (_, without) = service.started(&r, None, three_seconds());
    assert_eq!((with.kept, with.at_stop), ("fdstore", 0));
    assert_eq!((without.kept, without.at_stop), ("process", 0));
    assert_eq!(
        with.line(),
        "spira-lc serve: ledger.kept=fdstore ledger.at_stop=0"
    );
}

#[test_id(t3jckf5)]
#[test]
fn a_record_in_the_run_directory_outlives_a_process_that_never_stopped() {
    use super::super::record::{open, FdStore, Kept, Record};
    let dir = testkit::TempDir::new("lc-restart-file");
    let started = || -> Record {
        let store = FdStore::in_dir(dir.path()).unwrap();
        open(Duration::from_secs(60), dir.path(), Some(store))
            .unwrap()
            .0
    };
    started().begin("r-1");
    assert_eq!(started().lookup("r-1"), Some(Kept::Begun));
    assert_eq!(started().lookup("r-2"), None);
}
