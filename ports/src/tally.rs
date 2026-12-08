//! The programs this process starts, counted by whichever spawn path starts them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static STARTED: AtomicU64 = AtomicU64::new(0);

/// Children this process has started through [`SysProc`](crate::SysProc) or `spira_config::bounded`.
pub fn started() -> u64 {
    STARTED.load(Ordering::Relaxed)
}

/// Programs started per file name, shared by the thread that opened it and any thread it was carried to.
#[derive(Clone, Default)]
pub struct Tally {
    held: Arc<Mutex<Held>>,
    /// The task and effect a start stays with once the tally is closed.
    owner: Option<Arc<(String, String)>>,
}

/// `None` once closed.
struct Held(Option<BTreeMap<String, u64>>);

impl Default for Held {
    fn default() -> Held {
        Held(Some(BTreeMap::new()))
    }
}

impl Tally {
    /// The tally of one effect run.
    pub fn for_effect(task: &str, effect: &str) -> Tally {
        Tally {
            owner: Some(Arc::new((task.to_string(), effect.to_string()))),
            ..Tally::default()
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Option<BTreeMap<String, u64>>) -> T) -> T {
        f(&mut self.held.lock().unwrap_or_else(|e| e.into_inner()).0)
    }

    /// The counts, once: what a straggling thread starts afterwards is held as untallied.
    pub fn close(&self) -> BTreeMap<String, u64> {
        self.with(|c| c.take()).unwrap_or_default()
    }

    /// The counts so far; the tally stays open.
    pub fn drain(&self) -> BTreeMap<String, u64> {
        self.with(|c| c.as_mut().map(std::mem::take))
            .unwrap_or_default()
    }

    /// Counts `n` starts of `program`, as untallied when the tally is closed.
    pub fn add(&self, program: &str, n: u64) {
        let taken = self.with(|c| {
            c.as_mut()
                .map(|held| *held.entry(program.to_string()).or_insert(0) += n)
                .is_some()
        });
        if !taken {
            hold_untallied(self.owner.as_deref(), program, n);
        }
    }
}

/// Starts no tally took, per (task, effect, program). With no effect to name, the task is the
/// starting thread's name and the effect is empty.
pub type Untallied = BTreeMap<(String, String, String), u64>;

static UNTALLIED: Mutex<Untallied> = Mutex::new(BTreeMap::new());

fn hold_untallied(owner: Option<&(String, String)>, program: &str, n: u64) {
    let (task, effect) = owner.cloned().unwrap_or_else(|| {
        (
            std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string(),
            String::new(),
        )
    });
    *UNTALLIED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry((task, effect, program.to_string()))
        .or_insert(0) += n;
}

/// Takes the starts no tally has taken since the last call.
pub fn take_untallied() -> Untallied {
    std::mem::take(&mut *UNTALLIED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// For a spawn path of its own: a start made through [`Counting`] counts the command's program.
pub trait Counted {
    fn counted(&mut self) -> Counting<'_>;
}

impl Counted for Command {
    fn counted(&mut self) -> Counting<'_> {
        Counting(self)
    }
}

/// A command whose start is counted: each attempt once, before it is made.
#[must_use = "nothing is started or counted until output, status or spawn is called"]
pub struct Counting<'a>(&'a mut Command);

impl Counting<'_> {
    fn count(&mut self) -> &mut Command {
        count_start(self.0.get_program());
        self.0
    }

    #[allow(clippy::disallowed_methods, reason = "this is the counted start")]
    pub fn output(&mut self) -> io::Result<Output> {
        self.count().output()
    }

    #[allow(clippy::disallowed_methods, reason = "this is the counted start")]
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.count().status()
    }

    #[allow(clippy::disallowed_methods, reason = "this is the counted start")]
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.count().spawn()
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
    let name = Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy()
        .into_owned();
    match tally() {
        Some(t) => t.add(&name, 1),
        None => hold_untallied(None, &name, 1),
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
    std::str::from_utf8(&buf[..n])
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("syscr: "))?
        .parse()
        .ok()
}

/// Read calls this thread has made since `before`, a [`thread_read_calls`] sample, whose own read is left out.
pub fn read_calls_since(before: u64) -> Option<u64> {
    Some(thread_read_calls()?.saturating_sub(before + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlsqh4o)]
    #[test]
    fn a_counted_start_that_fails_is_counted_once_under_its_program_name() {
        let (out, starts) = counting(|| Command::new("nonexistent/prog").counted().status());
        assert!(out.is_err(), "{out:?}");
        assert_eq!(starts, BTreeMap::from([("prog".to_string(), 1)]));
    }

    #[test_id(t6inefr)]
    #[test]
    fn a_counted_output_that_fails_is_counted_once() {
        let (out, starts) = counting(|| Command::new("nonexistent/prog").counted().output());
        assert!(out.is_err(), "{out:?}");
        assert_eq!(starts, BTreeMap::from([("prog".to_string(), 1)]));
    }

    #[test_id(tih4701)]
    #[test]
    fn a_counted_spawn_that_fails_is_counted_once() {
        let (out, starts) = counting(|| {
            Command::new("nonexistent/prog")
                .counted()
                .spawn()
                .map(|_| ())
        });
        assert!(out.is_err(), "{out:?}");
        assert_eq!(starts, BTreeMap::from([("prog".to_string(), 1)]));
    }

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
