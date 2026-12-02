//! One process-table read for every periodic walker of `/proc` in a process.
//!
//! The table holds each pid's `stat` row, read once per window; `cmdline`, `environ` and
//! `cgroup` are read when a walker asks about a pid, and held for the table's life.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The shortest cadence among the walkers that share the table.
pub const WINDOW: Duration = Duration::from_secs(15);

const STAT_BUF: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub nice: i64,
    pub start_ticks: u64,
}

type Lazy = Mutex<HashMap<u32, Option<Arc<Vec<u8>>>>>;

pub struct Table {
    root: PathBuf,
    read_at: Instant,
    uptime_at_read: f64,
    pids: Vec<u32>,
    rows: HashMap<u32, Row>,
    cmdline: Lazy,
    environ: Lazy,
    cgroup: Lazy,
}

fn read_all(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

fn parse_stat(pid: u32, raw: &[u8]) -> Option<Row> {
    let s = String::from_utf8_lossy(raw);
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let f: Vec<&str> = s.get(close + 1..)?.split_whitespace().collect();
    Some(Row {
        pid,
        comm: s[open + 1..close].to_string(),
        state: f.first()?.chars().next()?,
        ppid: f.get(1)?.parse().ok()?,
        nice: f.get(16).and_then(|v| v.parse().ok()).unwrap_or(0),
        start_ticks: f.get(19).and_then(|v| v.parse().ok()).unwrap_or(0),
    })
}

fn read_stat(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; STAT_BUF];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    if n == STAT_BUF {
        f.read_to_end(&mut buf).ok()?;
    }
    Some(buf)
}

impl Table {
    /// Reads every pid's `stat` under `root` once.
    pub fn read(root: &Path) -> Table {
        let mut pids: Vec<u32> = std::fs::read_dir(root).map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()).unwrap_or_default();
        pids.sort_unstable();
        let rows = pids.iter().filter_map(|&pid| read_stat(&root.join(pid.to_string()).join("stat")).and_then(|raw| parse_stat(pid, &raw))).map(|r| (r.pid, r)).collect();
        let uptime_at_read = std::fs::read_to_string(root.join("uptime")).ok().and_then(|s| s.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
        Table { root: root.to_path_buf(), read_at: Instant::now(), uptime_at_read, pids, rows, cmdline: Default::default(), environ: Default::default(), cgroup: Default::default() }
    }

    /// Every numeric entry of the root, whether or not its `stat` could be read.
    pub fn pids(&self) -> &[u32] {
        &self.pids
    }

    /// The pids whose `stat` was readable, in pid order.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.pids.iter().filter_map(|p| self.rows.get(p))
    }

    pub fn row(&self, pid: u32) -> Option<&Row> {
        self.rows.get(&pid)
    }

    /// Seconds since boot as of now: `uptime` at the read plus the time the table has been held.
    pub fn uptime_secs(&self) -> f64 {
        self.uptime_at_read + self.read_at.elapsed().as_secs_f64()
    }

    fn lazy(&self, held: &Lazy, pid: u32, file: &str) -> Option<Arc<Vec<u8>>> {
        let mut m = held.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(pid).or_insert_with(|| read_all(&self.root.join(pid.to_string()).join(file)).map(Arc::new)).clone()
    }

    pub fn cmdline(&self, pid: u32) -> Option<Arc<Vec<u8>>> {
        self.lazy(&self.cmdline, pid, "cmdline")
    }

    pub fn environ(&self, pid: u32) -> Option<Arc<Vec<u8>>> {
        self.lazy(&self.environ, pid, "environ")
    }

    pub fn cgroup(&self, pid: u32) -> Option<String> {
        self.lazy(&self.cgroup, pid, "cgroup").map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

fn held() -> &'static Mutex<Option<Arc<Table>>> {
    static HELD: OnceLock<Mutex<Option<Arc<Table>>>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

fn fresh(slot: &mut Option<Arc<Table>>, root: &Path, max_age: Duration) -> Arc<Table> {
    if let Some(t) = slot.as_ref().filter(|t| t.read_at.elapsed() < max_age) {
        return t.clone();
    }
    let t = Arc::new(Table::read(root));
    *slot = Some(t.clone());
    t
}

/// The process-wide table of the real `/proc`, read again only when the one held is `max_age` old.
pub fn table(max_age: Duration) -> Arc<Table> {
    fresh(&mut held().lock().unwrap_or_else(|e| e.into_inner()), Path::new(system_paths::PROC), max_age)
}

/// [`table`] when `root` is the real `/proc`; any other root is read afresh, so a fixture is never held.
pub fn table_at(root: &Path, max_age: Duration) -> Arc<Table> {
    if root == Path::new(system_paths::PROC) {
        table(max_age)
    } else {
        Arc::new(Table::read(root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path, pid: u32, comm: &str) {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("stat"), format!("{pid} ({comm}) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 20 5 1 0 777 0\n")).unwrap();
        std::fs::write(d.join("cmdline"), format!("bin/{comm}\0--x\0")).unwrap();
    }

    fn reads_in(f: impl FnOnce()) -> u64 {
        let before = ports::thread_read_calls().expect("syscr readable");
        f();
        ports::read_calls_since(before).expect("syscr readable")
    }

    #[test_id(t7vxvi3)]
    #[test]
    fn a_table_read_inside_the_window_reads_nothing_and_one_past_it_reads_each_stat_once() {
        let d = testkit::TempDir::new("procs-window");
        for (pid, comm) in [(11, "a b"), (12, "c)d"), (13, "e")] {
            fake(d.path(), pid, comm);
        }
        let mut slot = None;
        assert_eq!(reads_in(|| drop(fresh(&mut slot, d.path(), WINDOW))), 3);
        assert_eq!(reads_in(|| drop(fresh(&mut slot, d.path(), WINDOW))), 0);
        assert_eq!(reads_in(|| drop(fresh(&mut slot, d.path(), Duration::ZERO))), 3);
        let t = fresh(&mut slot, d.path(), WINDOW);
        let r: Vec<_> = t.rows().map(|r| (r.pid, r.comm.as_str(), r.ppid, r.nice, r.start_ticks)).collect();
        assert_eq!(r, [(11, "a b", 1, 5, 777), (12, "c)d", 1, 5, 777), (13, "e", 1, 5, 777)]);
    }

    #[test_id(t6jh7zu)]
    #[test]
    fn a_pids_cmdline_asked_twice_is_read_once() {
        let d = testkit::TempDir::new("procs-lazy");
        fake(d.path(), 21, "x");
        fake(d.path(), 22, "y");
        let t = Table::read(d.path());
        let mut got = None;
        assert!(reads_in(|| got = t.cmdline(21)) > 0);
        assert_eq!(reads_in(|| assert_eq!(t.cmdline(21), got)), 0);
        assert_eq!(got.unwrap().as_slice(), b"bin/x\0--x\0");
        assert_eq!(t.environ(22), None);
    }

    #[test_id(tv3kuzf)]
    #[test]
    fn a_stat_longer_than_the_read_buffer_still_parses() {
        let d = testkit::TempDir::new("procs-long");
        fake(d.path(), 31, &"x".repeat(STAT_BUF));
        let t = Table::read(d.path());
        assert_eq!(t.row(31).map(|r| (r.comm.len(), r.ppid, r.start_ticks)), Some((STAT_BUF, 1, 777)));
    }
}
