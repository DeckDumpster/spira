use super::*;
use std::io::{BufRead, Write};
use std::os::unix::net::{UnixListener, UnixStream};

/// A server process whose answers outlive it: its own memory, the shared kept-answers directory.
fn process(r: &Rig, kept: &std::path::Path) -> Arc<super::Door> {
    process_within(r, kept, three_seconds())
}

fn process_within(
    r: &Rig,
    kept: &std::path::Path,
    deadlines: super::Deadlines,
) -> Arc<super::Door> {
    let ledger = super::Ledger::keeping(Duration::from_secs(60), kept.to_path_buf()).unwrap();
    Arc::new(super::Door {
        ledger,
        work: Arc::clone(&r.door.work),
        deadlines,
        task_reads: None,
    })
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
    let (path, kept) = (dir.join("sock"), dir.join("kept"));
    let listener = UnixListener::bind(&path).unwrap();
    let (before, after) = (process(&r, &kept), process(&r, &kept));
    let argv: Vec<String> = ["content", "note", "sp-a", "x"].map(String::from).to_vec();
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            serve_next(&listener, &after);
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
        ["note sp-a x"],
        "the store holds the write once"
    );
}

#[test_id(t8hvn0a)]
#[test]
fn a_store_event_cut_by_a_restart_is_answered_and_advances_the_bead_once() {
    let r = rig(false, three_seconds());
    filed(&r.world.lock().unwrap(), "sp-a");
    let dir = testkit::TempDir::new("lc-restart-event");
    let (path, kept) = (dir.join("sock"), dir.join("kept"));
    let listener = UnixListener::bind(&path).unwrap();
    let (before, after) = (process(&r, &kept), process(&r, &kept));
    let argv = drop_argv(&r, "sp-a");
    let rows = history_rows(&r, "sp-a");
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            serve_and_cut(&listener, &before);
            serve_next(&listener, &after);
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
    let (path, kept) = (dir.join("sock"), dir.join("kept"));
    let listener = UnixListener::bind(&path).unwrap();
    let before = process(&r, &kept);
    let argv: Vec<String> = ["content", "note", "sp-a", "x"].map(String::from).to_vec();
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
        ["note sp-a x"],
        "applied once, by the process that died"
    );
}

#[test_id(tem3zia)]
#[test]
fn a_write_the_dead_server_began_and_never_answered_is_not_applied_again_and_says_it_is_unknown() {
    let r = rig(true, fifty_ms());
    let kept = testkit::TempDir::new("lc-restart-begun").join("kept");
    let argv = ["content", "note", "sp-a", "x"];
    let (before, after) = (process_within(&r, &kept, fifty_ms()), process(&r, &kept));
    let cut = send(&before, &argv, Some("req-1"));
    assert_eq!(
        cut.0, 2,
        "{cut:?}: the write is parked, so the first process answers its deadline"
    );
    let again = send(&after, &argv, Some("req-1"));
    assert_eq!(again.0, 2, "{again:?}");
    assert!(again.1.contains("whether the write landed"), "{again:?}");
    assert!(
        r.notes.mutations().is_empty(),
        "the restarted server did not apply the write"
    );
    r.notes.release();
}
