//! The code-hold step over real read-only file mappings, judged by the kernel's own counts.

#[macro_use]
extern crate spira_test_id;

use ports::code_hold::{hold, Kind, Record, Region};
use testkit::TempDir;

const PAGE: usize = 4096;
const PAGES: usize = 4;
const SIZE: usize = PAGE * PAGES;

struct Map {
    start: usize,
}

impl Map {
    fn new(dir: &TempDir, name: &str) -> Map {
        let path = dir.path().join(name);
        std::fs::write(&path, vec![7u8; SIZE]).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        use std::os::fd::AsRawFd;
        // SAFETY: a fresh private read-only mapping of an open file; nothing else holds the address.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        Map { start: p as usize }
    }

    fn region(&self, kind: Kind) -> Region {
        Region {
            start: self.start,
            len: SIZE,
            kind,
        }
    }

    fn read_every_page(&self) {
        for i in 0..PAGES {
            // SAFETY: inside this mapping.
            let b = unsafe { std::ptr::read_volatile((self.start + i * PAGE) as *const u8) };
            assert_eq!(b, 7);
        }
    }

    #[cfg(target_os = "macos")]
    fn locked(&self) -> usize {
        ports::code_hold::vm_lck_of(self.start, SIZE).unwrap() as usize
    }

    #[cfg(target_os = "linux")]
    fn locked(&self) -> usize {
        self.smaps("Locked")
    }

    fn smaps(&self, key: &str) -> usize {
        let text = std::fs::read_to_string(format!("{}/smaps", system_paths::PROC_SELF)).unwrap();
        let mut inside = false;
        for line in text.lines() {
            if let Some((range, _)) = line.split_once(' ') {
                if let Some((a, _)) = range.split_once('-') {
                    if usize::from_str_radix(a, 16).is_ok() && !line.starts_with(char::is_uppercase)
                    {
                        inside = usize::from_str_radix(a, 16).unwrap() == self.start;
                        continue;
                    }
                }
            }
            if inside {
                if let Some(v) = line.strip_prefix(key).and_then(|v| v.strip_prefix(':')) {
                    return v
                        .trim()
                        .trim_end_matches("kB")
                        .trim()
                        .parse::<usize>()
                        .unwrap()
                        * 1024;
                }
            }
        }
        panic!("no {key} for the mapping");
    }
}

fn limits(soft: usize, hard: usize) {
    let lim = libc::rlimit {
        rlim_cur: soft as u64,
        rlim_max: hard as u64,
    };
    // SAFETY: a valid rlimit; this test's process is its own.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &lim) }, 0);
}

fn vm_lck() -> usize {
    ports::code_hold::vm_lck().unwrap() as usize
}

fn run(a: &Map, b: &Map) -> Record {
    hold(&[a.region(Kind::ProgramText), b.region(Kind::ProgramRodata)])
}

#[test_id(tb1uyjn)]
#[test]
fn code_past_the_hard_limit_is_left_unheld_and_the_record_names_the_limit() {
    let dir = TempDir::new("code-hold-short");
    let (a, b) = (Map::new(&dir, "a"), Map::new(&dir, "b"));
    limits(SIZE, SIZE);
    let rec = run(&a, &b);
    a.read_every_page();
    b.read_every_page();
    assert_eq!((a.locked(), b.locked()), (SIZE, 0));
    assert_eq!(vm_lck(), SIZE);
    assert_eq!(rec.held_bytes as usize, vm_lck());
    assert_eq!(rec.bytes as usize, 2 * SIZE);
    assert_eq!(rec.short_by, Some(format!("RLIMIT_MEMLOCK hard={SIZE}")));
    assert_eq!(rec.held_through, Some(Kind::ProgramText));
    assert!(rec.errors.is_empty(), "{:?}", rec.errors);
}

#[test_id(tysehnv)]
#[test]
fn the_soft_limit_is_raised_to_the_hard_one_before_holding() {
    let dir = TempDir::new("code-hold-soft");
    let (a, b) = (Map::new(&dir, "a"), Map::new(&dir, "b"));
    limits(SIZE, 2 * SIZE);
    let rec = run(&a, &b);
    a.read_every_page();
    b.read_every_page();
    assert_eq!((a.locked(), b.locked()), (SIZE, SIZE));
    assert!(rec.errors.is_empty(), "{:?}", rec.errors);
}

#[test_id(t0kdxzj)]
#[test]
fn code_within_the_limit_is_held_in_full_with_no_short_by() {
    let dir = TempDir::new("code-hold-within");
    let (a, b) = (Map::new(&dir, "a"), Map::new(&dir, "b"));
    limits(2 * SIZE, 2 * SIZE);
    let rec = run(&a, &b);
    a.read_every_page();
    b.read_every_page();
    assert_eq!((a.locked(), b.locked()), (SIZE, SIZE));
    assert_eq!(vm_lck(), 2 * SIZE);
    assert_eq!(rec.held_bytes as usize, 2 * SIZE);
    assert_eq!(rec.short_by, None);
    assert_eq!(rec.held_through, Some(Kind::ProgramRodata));
}

#[test_id(to7q2xn)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "macOS locks no page without reading it in"
)]
#[test]
fn holding_reads_no_page_in_and_a_page_is_held_when_first_used() {
    let dir = TempDir::new("code-hold-lazy");
    let (a, b) = (Map::new(&dir, "a"), Map::new(&dir, "b"));
    limits(2 * SIZE, 2 * SIZE);
    let before = (a.smaps("Rss"), b.smaps("Rss"));
    run(&a, &b);
    assert_eq!((a.smaps("Rss"), b.smaps("Rss")), before);
    assert_eq!(before, (0, 0));
    a.read_every_page();
    assert_eq!((a.smaps("Rss"), a.locked()), (SIZE, SIZE));
}

#[test_id(t4uo41a)]
#[test]
fn a_failed_hold_call_is_recorded_and_the_step_still_returns() {
    let dir = TempDir::new("code-hold-fail");
    let a = Map::new(&dir, "a");
    limits(2 * SIZE, 2 * SIZE);
    let gone = Map::new(&dir, "gone").region(Kind::ProgramText);
    // SAFETY: the whole of a mapping nothing uses any more.
    assert_eq!(unsafe { libc::munmap(gone.start as *mut _, gone.len) }, 0);
    let rec = hold(&[gone, a.region(Kind::ProgramRodata)]);
    assert_eq!(rec.errors.len(), 1, "{:?}", rec.errors);
    assert!(rec.errors[0].starts_with("mlock("), "{:?}", rec.errors);
    assert_eq!(rec.short_by, None);
    assert!(rec.line().contains("code.hold_error="), "{}", rec.line());
}
