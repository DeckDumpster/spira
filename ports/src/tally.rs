//! The programs this process starts, counted by whichever spawn path starts them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static STARTED: AtomicU64 = AtomicU64::new(0);

/// Children this process has started through [`SysProc`](crate::SysProc) or `spira_config::bounded`.
pub fn started() -> u64 {
    STARTED.load(Ordering::Relaxed)
}

/// Programs started per file name, shared by the thread that opened it and any thread it was carried to.
#[derive(Clone)]
pub struct Tally(Arc<Mutex<Option<BTreeMap<String, u64>>>>);

impl Default for Tally {
    fn default() -> Tally {
        Tally(Arc::new(Mutex::new(Some(BTreeMap::new()))))
    }
}

impl Tally {
    fn with<T>(&self, f: impl FnOnce(&mut Option<BTreeMap<String, u64>>) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The counts, once: a start a straggling thread makes afterwards is untallied, not lost.
    pub fn close(&self) -> BTreeMap<String, u64> {
        self.with(|c| c.take()).unwrap_or_default()
    }

    /// The counts so far; the tally stays open.
    pub fn drain(&self) -> BTreeMap<String, u64> {
        self.with(|c| c.as_mut().map(std::mem::take)).unwrap_or_default()
    }

    /// Adds `counts`; a closed tally takes nothing.
    pub fn add(&self, counts: BTreeMap<String, u64>) {
        self.with(|c| {
            if let Some(held) = c {
                counts.into_iter().for_each(|(program, n)| *held.entry(program).or_insert(0) += n);
            }
        })
    }

    /// False when the tally is closed.
    fn count(&self, program: &str) -> bool {
        self.with(|c| c.as_mut().map(|held| *held.entry(program.to_string()).or_insert(0) += 1).is_some())
    }
}

/// Starts per (thread name, program).
pub type Untallied = BTreeMap<(String, String), u64>;

static UNTALLIED: Mutex<Untallied> = Mutex::new(BTreeMap::new());

/// Takes the starts made so far on threads that held no tally.
pub fn take_untallied() -> Untallied {
    std::mem::take(&mut *UNTALLIED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// For a spawn path of its own: counts the command's program. Call it where the program starts.
pub trait Counted {
    fn counted(&mut self) -> &mut Self;
}

impl Counted for std::process::Command {
    fn counted(&mut self) -> &mut Self {
        count_start(self.get_program());
        self
    }
}

thread_local! {
    static TALLY: RefCell<Option<Tally>> = const { RefCell::new(None) };
}

/// Runs `f` and returns the programs started on this thread, and on threads carried with
/// [`in_tally`], while it ran.
pub fn counting<T>(f: impl FnOnce() -> T) -> (T, BTreeMap<String, u64>) {
    let mine = Tally::default();
    let out = in_tally(Some(mine.clone()), f);
    (out, mine.close())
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
    let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy().into_owned();
    if !tally().is_some_and(|t| t.count(&name)) {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        *UNTALLIED.lock().unwrap_or_else(|e| e.into_inner()).entry((thread, name)).or_insert(0) += 1;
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
