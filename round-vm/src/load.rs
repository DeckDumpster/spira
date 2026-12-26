//! What else the host was running while a round ran. A round capped on wall clock can be
//! slow because the box was busy with work it does not own; this samples the host's cgroups for
//! the length of a run and says so, so the red is read as the box's and not the beads'.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Competing CPU, as a percent of the host's capacity over the run, at which the run says it
/// was contended.
pub const CONTENDED_PCT: u64 = 25;
pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);
pub const REPORT_EVERY: Duration = Duration::from_secs(60);
const TOP: usize = 5;

/// Total jiffies on the first line of `/proc/stat`.
pub fn parse_total(stat: &str) -> Option<u64> {
    let line = stat.lines().next()?;
    let mut it = line.split_whitespace();
    (it.next()? == "cpu").then_some(())?;
    Some(it.take(8).filter_map(|v| v.parse::<u64>().ok()).sum())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub total: u64,
    pub round: u64,
    pub vm_found: bool,
    pub others: Vec<(String, u64)>,
}

impl Report {
    fn pct(&self, t: u64) -> u64 {
        (t * 100).checked_div(self.total).unwrap_or(0)
    }

    pub fn competing(&self) -> u64 {
        self.others.iter().map(|(_, t)| t).sum()
    }

    pub fn contended(&self) -> bool {
        self.vm_found && self.pct(self.competing()) >= CONTENDED_PCT
    }

    pub fn render(&self) -> String {
        let top: Vec<String> = self
            .others
            .iter()
            .take(TOP)
            .map(|(c, t)| format!("{c}={}%", self.pct(*t)))
            .collect();
        let share = if self.vm_found {
            format!("{}%", self.pct(self.round))
        } else {
            "unknown (round VM scope not seen)".into()
        };
        format!(
            "{}round held {share} of the host CPU; other work on the host {}%{}",
            if self.contended() { "CONTENDED: " } else { "" },
            self.pct(self.competing()),
            if top.is_empty() {
                String::new()
            } else {
                format!(" — {}", top.join(" "))
            }
        )
    }
}

const UNIT_SLICES: [&str; 2] = ["system.slice", "qemu.slice"];

fn clk_tck() -> u64 {
    u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|h| *h > 0)
        .unwrap_or(100)
}

fn usage_usec(dir: &Path) -> Option<u64> {
    spira_otel::cgroup::cpu_usage_usec(&std::fs::read_to_string(dir.join("cpu.stat")).ok()?)
}

fn leaf_units(slice: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(slice) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".slice") {
            leaf_units(&e.path(), out);
        } else if name.ends_with(".service") || name.ends_with(".scope") {
            out.push((name, e.path()));
        }
    }
}

/// The cgroup scope of the round's VM under `qemu.slice`.
pub fn vm_scope(handle: &str) -> String {
    format!("qemu.slice/{handle}.scope")
}

/// Accumulates CPU use per cgroup unit across samples, so a build that started and finished
/// between two looks is still counted.
pub struct Sampler {
    cgroup_root: PathBuf,
    proc_stat: PathBuf,
    vm_scope: String,
    hz: u64,
    first_total: Option<u64>,
    last_total: u64,
    vm: Option<(u64, u64)>,
    units: BTreeMap<PathBuf, (String, u64, u64)>,
}

impl Sampler {
    pub fn new(cgroup_root: &Path, proc_stat: &Path, vm_scope: &str) -> Sampler {
        Sampler {
            cgroup_root: cgroup_root.to_path_buf(),
            proc_stat: proc_stat.to_path_buf(),
            vm_scope: vm_scope.to_string(),
            hz: clk_tck(),
            first_total: None,
            last_total: 0,
            vm: None,
            units: BTreeMap::new(),
        }
    }

    fn unit_dirs(&self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        for slice in UNIT_SLICES {
            leaf_units(&self.cgroup_root.join(slice), &mut out);
        }
        if let Ok(rd) = std::fs::read_dir(self.cgroup_root.join("user.slice")) {
            for user in rd
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("user-"))
            {
                let Ok(inner) = std::fs::read_dir(user.path()) else {
                    continue;
                };
                for manager in inner
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with("user@"))
                {
                    leaf_units(&manager.path().join("app.slice"), &mut out);
                }
            }
        }
        out
    }

    pub fn sample(&mut self) {
        let Some(jiffies) = std::fs::read_to_string(&self.proc_stat)
            .ok()
            .and_then(|s| parse_total(&s))
        else {
            return;
        };
        let total = jiffies.saturating_mul(1_000_000) / self.hz;
        let first = self.first_total.is_none();
        self.first_total.get_or_insert(total);
        self.last_total = total;
        if let Some(now) = usage_usec(&self.cgroup_root.join(&self.vm_scope)) {
            let base = self.vm.map_or(if first { now } else { 0 }, |(b, _)| b);
            self.vm = Some((base, now));
        }
        let vm_dir = self.cgroup_root.join(&self.vm_scope);
        for (name, dir) in self.unit_dirs().into_iter().filter(|(_, d)| *d != vm_dir) {
            let Some(now) = usage_usec(&dir) else {
                continue;
            };
            let seen = self
                .units
                .entry(dir)
                .or_insert((name, if first { now } else { 0 }, now));
            seen.2 = now;
        }
    }

    pub fn report(&self) -> Report {
        let mut r = Report {
            total: self
                .last_total
                .saturating_sub(self.first_total.unwrap_or(0)),
            ..Report::default()
        };
        if let Some((base, now)) = self.vm {
            r.vm_found = true;
            r.round = now.saturating_sub(base);
        }
        let mut by_name: BTreeMap<&str, u64> = BTreeMap::new();
        for (name, base, last) in self.units.values() {
            *by_name.entry(name).or_default() += last.saturating_sub(*base);
        }
        r.others = by_name
            .into_iter()
            .filter(|(_, u)| *u > 0)
            .map(|(n, u)| (n.to_string(), u))
            .collect();
        r.others.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        r
    }
}

/// Samples the host from a thread for as long as it lives, printing a LOAD line every
/// `REPORT_EVERY` (a run killed at its cap never reaches an end-of-run line) and a last one
/// on `finish`.
pub struct Watch {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Report>>,
}

impl Watch {
    pub fn start(handle: &str) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let mut s = Sampler::new(
            Path::new(system_paths::SYS_FS_CGROUP),
            &Path::new(system_paths::PROC).join("stat"),
            &vm_scope(handle),
        );
        let thread = std::thread::spawn(move || {
            let (mut next_sample, mut next_report) =
                (Instant::now(), Instant::now() + REPORT_EVERY);
            while !flag.load(Ordering::Relaxed) {
                if Instant::now() >= next_sample {
                    s.sample();
                    next_sample = Instant::now() + SAMPLE_EVERY;
                }
                if Instant::now() >= next_report {
                    eprintln!("round-vm run: LOAD: {}", s.report().render());
                    next_report = Instant::now() + REPORT_EVERY;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            s.sample();
            s.report()
        });
        Watch {
            stop,
            thread: Some(thread),
        }
    }

    pub fn finish(mut self) -> Option<Report> {
        self.stop.store(true, Ordering::Relaxed);
        let r = self.thread.take()?.join().ok()?;
        eprintln!("round-vm run: LOAD: {}", r.render());
        Some(r)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use testkit::TempDir;

    struct Host {
        cgroup: PathBuf,
        stat: PathBuf,
    }

    impl Host {
        fn new(d: &TempDir) -> Host {
            let cgroup = d.join("cgroup");
            fs::create_dir_all(&cgroup).unwrap();
            Host {
                stat: d.join("stat"),
                cgroup,
            }
        }

        fn total_usec(&self, usec: u64) {
            let jiffies = usec * clk_tck() / 1_000_000;
            fs::write(&self.stat, format!("cpu  {jiffies} 0 0 0 0 0 0 0 0 0\n")).unwrap();
        }

        fn unit(&self, rel: &str, usec: u64) {
            let d = self.cgroup.join(rel);
            fs::create_dir_all(&d).unwrap();
            fs::write(
                d.join("cpu.stat"),
                format!("usage_usec {usec}\nuser_usec 1\n"),
            )
            .unwrap();
        }

        fn sampler(&self, scope: &str) -> Sampler {
            Sampler::new(&self.cgroup, &self.stat, scope)
        }
    }

    const VM: &str = "qemu.slice/120.scope";
    const SECOND: u64 = 1_000_000;

    #[test_id(t9yhy4p)]
    #[test]
    fn parsers_read_the_proc_formats() {
        assert_eq!(parse_total("cpu  1 2 3 4 5 6 7 8 9 10\ncpu0 1\n"), Some(36));
        assert_eq!(parse_total("intr 1\n"), None);
        assert_eq!(vm_scope("120"), VM);
    }

    #[test_id(tnsdzyc)]
    #[test]
    fn a_quiet_host_is_not_contended_and_a_missing_vm_is_not_judged() {
        let d = TempDir::new("load-quiet");
        let h = Host::new(&d);
        h.total_usec(0);
        h.unit(VM, 0);
        h.unit("system.slice/hunk.service", 0);
        let mut s = h.sampler(VM);
        s.sample();
        h.total_usec(1000 * SECOND);
        h.unit(VM, 700 * SECOND);
        h.unit("system.slice/hunk.service", 50 * SECOND);
        s.sample();
        assert!(!s.report().contended());
        let mut other = h.sampler("qemu.slice/999.scope");
        other.sample();
        h.total_usec(2000 * SECOND);
        h.unit("system.slice/hunk.service", 900 * SECOND);
        other.sample();
        let r = other.report();
        assert!(
            !r.vm_found && !r.contended(),
            "no VM scope, no verdict: {}",
            r.render()
        );
        assert!(r.render().contains("unknown"));
    }

    #[test_id(t7q2mlc)]
    #[test]
    fn a_unit_taking_forty_percent_of_the_host_is_named_as_contention() {
        let d = TempDir::new("load-contended");
        let h = Host::new(&d);
        h.total_usec(100 * SECOND);
        h.unit(VM, 5 * SECOND);
        h.unit("system.slice/x.service", 10 * SECOND);
        h.unit("qemu.slice/other.scope", 10 * SECOND);
        let mut s = h.sampler(VM);
        s.sample();
        h.total_usec(200 * SECOND);
        h.unit(VM, 35 * SECOND);
        h.unit("system.slice/x.service", 50 * SECOND);
        s.sample();
        let r = s.report();
        assert_eq!(r.round, 30 * SECOND);
        assert!(r.contended(), "{}", r.render());
        assert!(r.render().starts_with("CONTENDED: "), "{}", r.render());
        assert!(r.render().contains("x.service=40%"), "{}", r.render());
    }

    #[test_id(t4k8vde)]
    #[test]
    fn a_user_manager_app_unit_and_a_unit_born_between_samples_are_counted() {
        let d = TempDir::new("load-app");
        let h = Host::new(&d);
        h.total_usec(0);
        h.unit(VM, 0);
        let mut s = h.sampler(VM);
        s.sample();
        h.total_usec(100 * SECOND);
        h.unit(
            "user.slice/user-1000.slice/user@1000.service/app.slice/app-build.scope",
            30 * SECOND,
        );
        s.sample();
        let r = s.report();
        assert_eq!(r.others, vec![("app-build.scope".to_string(), 30 * SECOND)]);
    }

    #[test_id(tm3d9zr)]
    #[test]
    fn same_named_units_under_two_users_are_added_not_overwritten() {
        let d = TempDir::new("load-twins");
        let h = Host::new(&d);
        let app = |uid: u32| {
            format!("user.slice/user-{uid}.slice/user@{uid}.service/app.slice/dbus.service")
        };
        h.total_usec(0);
        h.unit(&app(1000), 10 * SECOND);
        h.unit(&app(1001), 500 * SECOND);
        let mut s = h.sampler(VM);
        s.sample();
        h.total_usec(100 * SECOND);
        h.unit(&app(1000), 20 * SECOND);
        h.unit(&app(1001), 505 * SECOND);
        s.sample();
        assert_eq!(
            s.report().others,
            vec![("dbus.service".to_string(), 15 * SECOND)]
        );
    }

    #[test_id(tr6w1ph)]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "counts read calls, which only Linux reports for a thread"
    )]
    #[test]
    fn a_sample_reads_only_the_fixtures_files() {
        let d = TempDir::new("load-reads");
        let h = Host::new(&d);
        h.total_usec(0);
        h.unit(VM, 0);
        h.unit("system.slice/a.service", 0);
        h.unit("system.slice/b.service", 0);
        let mut s = h.sampler(VM);
        s.sample();
        let before = runtime::ports::thread_read_calls().expect("syscr is readable");
        s.sample();
        let reads = runtime::ports::read_calls_since(before).unwrap();
        let (files, reads_per_file) = (4, 2);
        assert_eq!(
            reads,
            files * reads_per_file,
            "proc_stat, the VM scope and two units, each read and then read to EOF"
        );
    }
}
