//! The programs this process starts, counted by whichever spawn path starts them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static STARTED: AtomicU64 = AtomicU64::new(0);

/// Children this process has started through [`SysProc`](crate::SysProc) or `spira_config::bounded`.
pub fn started() -> u64 {
    STARTED.load(Ordering::Relaxed)
}

/// Programs started per file name, shared by the thread that opened it and any thread it was carried to.
pub type Tally = Arc<Mutex<BTreeMap<String, u64>>>;

thread_local! {
    static TALLY: RefCell<Option<Tally>> = const { RefCell::new(None) };
}

/// Runs `f` and returns the programs started on this thread, and on threads carried with
/// [`in_tally`], while it ran.
pub fn counting<T>(f: impl FnOnce() -> T) -> (T, BTreeMap<String, u64>) {
    let mine = Tally::default();
    let out = in_tally(Some(mine.clone()), f);
    let counted = std::mem::take(&mut *mine.lock().unwrap_or_else(|e| e.into_inner()));
    (out, counted)
}

/// The tally this thread adds to, to hand to a thread it spawns.
pub fn tally() -> Option<Tally> {
    TALLY.with(|t| t.borrow().clone())
}

/// `f` adding to `t` when one is given, else as it stands.
pub fn in_tally<T>(t: Option<Tally>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Tally>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TALLY.with(|t| *t.borrow_mut() = self.0.take());
        }
    }
    let Some(t) = t else { return f() };
    let _restore = Restore(TALLY.with(|c| c.replace(Some(t))));
    f()
}

/// Every spawn path calls this once per program it starts.
pub fn count_start(program: &OsStr) {
    STARTED.fetch_add(1, Ordering::Relaxed);
    if let Some(t) = tally() {
        let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy().into_owned();
        *t.lock().unwrap_or_else(|e| e.into_inner()).entry(name).or_insert(0) += 1;
    }
}

/// User plus system CPU this thread has spent, in microseconds; `None` where it cannot be read.
pub fn thread_cpu_us() -> Option<u64> {
    // SAFETY: `rusage` is plain data, valid zeroed, and `getrusage` writes only into it.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) } != 0 {
        return None;
    }
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    Some(us(usage.ru_utime) + us(usage.ru_stime))
}

/// Read calls this thread has made; `None` where they cannot be read.
pub fn thread_read_calls() -> Option<u64> {
    // One read takes the whole file, so a sample adds exactly one call to the next.
    let mut buf = [0u8; 512];
    let io = Path::new(system_paths::PROC).join("thread-self/io");
    let n = std::fs::File::open(io).ok()?.read(&mut buf).ok()?;
    std::str::from_utf8(&buf[..n]).ok()?.lines().find_map(|l| l.strip_prefix("syscr: "))?.parse().ok()
}

/// Read calls this thread has made since `before`, a [`thread_read_calls`] sample, whose own read is left out.
pub fn read_calls_since(before: u64) -> Option<u64> {
    Some(thread_read_calls()?.saturating_sub(before + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tfhbfyn)]
    #[test]
    fn the_threads_read_calls_rise_with_each_read_and_a_sample_does_not_count_itself() {
        const READS: u64 = 50;
        let d = testkit::TempDir::new("read-calls");
        let file = d.path().join("small");
        std::fs::write(&file, "x").unwrap();
        let idle = thread_read_calls().unwrap();
        assert_eq!(read_calls_since(idle), Some(0));
        let before = thread_read_calls().unwrap();
        for _ in 0..READS {
            std::fs::read(&file).unwrap();
        }
        assert!(thread_read_calls().unwrap() - before >= READS);
        let before = thread_read_calls().unwrap();
        for _ in 0..READS {
            std::fs::read(&file).unwrap();
        }
        assert!(read_calls_since(before).unwrap() >= READS);
    }
}
