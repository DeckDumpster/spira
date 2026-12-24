use super::*;
use std::time::{Duration, Instant};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("file-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Reads until an event of `mask` and `name` comes, waiting in `poll`; how long it took.
fn await_event(w: &mut Inotify, mask: EventMask, name: Option<&str>) -> Duration {
    let start = Instant::now();
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    while start.elapsed() < Duration::from_secs(10) {
        match w.read_events(&mut buf) {
            Ok(events) => {
                for ev in events {
                    if ev.mask.contains(mask) && ev.name == name.map(OsStr::new) {
                        return start.elapsed();
                    }
                    seen.push(format!("{ev:?}"));
                }
            }
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::WouldBlock),
        }
        let mut p = libc::pollfd {
            fd: w.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut p, 1, 1000) };
    }
    panic!("no {mask:?} of {name:?}; heard {seen:?}");
}

fn all() -> WatchMask {
    WatchMask::MODIFY
        | WatchMask::CLOSE_WRITE
        | WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::MOVED_FROM
        | WatchMask::MOVED_TO
}

#[test]
fn a_directory_reports_each_change_to_its_entries() {
    let d = Dir::new("entries");
    std::fs::write(d.0.join("old"), "1").unwrap();
    let mut w = Inotify::init().unwrap();
    w.watches().add(&d.0, all()).unwrap();
    std::fs::write(d.0.join("new"), "1").unwrap();
    await_event(&mut w, EventMask::CREATE, Some("new"));
    std::fs::write(d.0.join("old"), "rewritten in place").unwrap();
    await_event(&mut w, EventMask::CLOSE_WRITE, Some("old"));
    std::fs::rename(d.0.join("old"), d.0.join("moved")).unwrap();
    await_event(&mut w, EventMask::MOVED_TO, Some("moved"));
    std::fs::remove_file(d.0.join("new")).unwrap();
    await_event(&mut w, EventMask::DELETE, Some("new"));
    std::fs::create_dir(d.0.join("sub")).unwrap();
    await_event(&mut w, EventMask::CREATE | EventMask::ISDIR, Some("sub"));
}

#[test]
fn a_socket_bound_in_a_watched_directory_is_a_created_entry() {
    let d = Dir::new("sock");
    let mut w = Inotify::init().unwrap();
    w.watches()
        .add(&d.0, WatchMask::CREATE | WatchMask::DELETE)
        .unwrap();
    for _ in 0..3 {
        let held = std::os::unix::net::UnixListener::bind(d.0.join("s")).unwrap();
        await_event(&mut w, EventMask::CREATE, Some("s"));
        drop(held);
        std::fs::remove_file(d.0.join("s")).unwrap();
        await_event(&mut w, EventMask::DELETE, Some("s"));
    }
}

#[test]
fn only_the_directorys_own_entries_and_the_masked_events_are_heard() {
    let d = Dir::new("depth");
    std::fs::create_dir(d.0.join("sub")).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let mut w = Inotify::init().unwrap();
    w.watches()
        .add(&d.0, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO)
        .unwrap();
    std::fs::write(d.0.join("sub/deep"), "1").unwrap();
    std::fs::write(d.0.join("last"), "1").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let mut buf = [0u8; 4096];
    let names: Vec<_> = w
        .read_events(&mut buf)
        .unwrap()
        .map(|e| (e.mask, e.name.unwrap().to_owned()))
        .collect();
    assert!(!names.is_empty());
    assert!(
        names
            .iter()
            .all(|(m, n)| *m == EventMask::CLOSE_WRITE && n == "last"),
        "{names:?}"
    );
}

#[test]
fn a_file_held_open_reports_each_append() {
    let d = Dir::new("append");
    let path = d.0.join("log");
    let mut f = std::fs::File::create(&path).unwrap();
    let mut w = Inotify::init().unwrap();
    w.watches().add(&path, WatchMask::MODIFY).unwrap();
    for _ in 0..3 {
        f.write_all(b"line\n").unwrap();
        await_event(&mut w, EventMask::MODIFY, None);
    }
}

#[test]
fn the_descriptor_is_quiet_once_drained_and_wakes_again() {
    let d = Dir::new("quiet");
    let mut w = Inotify::init().unwrap();
    w.watches().add(&d.0, WatchMask::CLOSE_WRITE).unwrap();
    let mut buf = [0u8; 4096];
    for n in 0..20 {
        std::fs::write(d.0.join(format!("f{n}")), "1").unwrap();
        await_event(&mut w, EventMask::CLOSE_WRITE, Some(&format!("f{n}")));
    }
    std::thread::sleep(Duration::from_millis(500));
    while w.read_events(&mut buf).is_ok() {}
    let mut p = libc::pollfd {
        fd: w.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut p, 1, 200) }, 0);
}

#[test]
fn nothing_made_after_the_watch_is_missed() {
    let d = Dir::new("race");
    for n in 0..30 {
        let sub = d.0.join(n.to_string());
        std::fs::create_dir(&sub).unwrap();
        let mut w = Inotify::init().unwrap();
        w.watches().add(&sub, WatchMask::CREATE).unwrap();
        std::fs::write(sub.join("x"), "1").unwrap();
        let took = await_event(&mut w, EventMask::CREATE, Some("x"));
        assert!(took < Duration::from_secs(1), "{took:?}");
    }
}

#[test]
fn a_directory_removed_says_so_and_a_file_is_refused_where_a_directory_is_asked() {
    let d = Dir::new("gone");
    let sub = d.0.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(d.0.join("f"), "").unwrap();
    let mut w = Inotify::init().unwrap();
    assert!(w
        .watches()
        .add(d.0.join("f"), WatchMask::CREATE | WatchMask::ONLYDIR)
        .is_err());
    w.watches()
        .add(&sub, WatchMask::CREATE | WatchMask::DELETE_SELF)
        .unwrap();
    std::fs::remove_dir(&sub).unwrap();
    await_event(&mut w, EventMask::DELETE_SELF, None);
}
