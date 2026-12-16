//! The drain loop: every [`INTERVAL_MS`] take what the kernel counted, fold it, push the totals,
//! and leave for the supervisor to restart when the active release is no longer the one running.

use std::time::{Duration, SystemTime};

use ports::Clock;
use spira_otel::metrics::Series;

use crate::totals::{work_series, Drain, Totals};
use crate::work::{self, Procs};

pub const INTERVAL: Duration = Duration::from_secs(20);

/// Everything the loop touches outside itself.
pub trait Host: Procs {
    fn sleep(&mut self, d: Duration);
    /// `readlink` of the release root; `None` when it cannot be read.
    fn release(&mut self) -> Option<String>;
    fn drain(&mut self) -> Result<Drain, String>;
    fn resolve(&mut self, cgroup: u64) -> Option<String>;
    fn self_cpu_seconds(&mut self) -> f64;
    fn push(&mut self, series: &[Series]) -> Result<(), String>;
    /// Leaves the marked pids for the process that replaces this one, which did not see them exec.
    fn hand_over(&mut self, pids: &[u32]);
}

/// Runs until the release link names a different release than `started_on`, after one last push.
pub fn run(host: &mut dyn Host, clock: &dyn Clock, started_on: Option<String>) {
    let mut totals = Totals::default();
    loop {
        host.sleep(INTERVAL);
        match host.drain() {
            Ok(d) => {
                let mut resolve = |id| host.resolve(id);
                totals.fold(d, &mut resolve);
            }
            Err(e) => eprintln!("proc-starts: drain failed: {e}"),
        }
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(clock.now_ms());
        let cpu = host.self_cpu_seconds();
        let mut series = totals.series(cpu, at);
        if let Some(running) = work::running(host) {
            series.extend(work_series(running, at));
        }
        if let Err(e) = host.push(&series) {
            eprintln!("proc-starts: push failed: {e}");
        }
        if let Some(now) = host
            .release()
            .filter(|now| started_on.as_ref() != Some(now))
        {
            eprintln!("proc-starts: release is now {now}; exiting for the supervisor to restart");
            let marked = host.marked().unwrap_or_default();
            host.hand_over(&marked);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::totals::StartCount;
    use ports::VirtualClock;

    struct Fake {
        clock: VirtualClock,
        releases: Vec<Option<String>>,
        pushes: Vec<Vec<Series>>,
        push_fails: bool,
        drains: u32,
        /// The marked pids and the argv each still answers with.
        work: Option<Vec<(u32, Option<&'static str>)>>,
        handed: Vec<u32>,
    }

    impl Procs for Fake {
        fn marked(&mut self) -> Option<Vec<u32>> {
            Some(self.work.as_ref()?.iter().map(|w| w.0).collect())
        }
        fn argv(&mut self, pid: u32) -> Option<Vec<String>> {
            let line = self.work.as_ref()?.iter().find(|w| w.0 == pid)?.1?;
            Some(line.split(' ').map(String::from).collect())
        }
        fn unmark(&mut self, pid: u32) {
            if let Some(w) = self.work.as_mut() {
                w.retain(|w| w.0 != pid);
            }
        }
    }

    impl Host for Fake {
        fn sleep(&mut self, d: Duration) {
            self.clock.advance(d.as_millis() as u64);
        }
        fn hand_over(&mut self, pids: &[u32]) {
            self.handed = pids.to_vec();
        }
        fn release(&mut self) -> Option<String> {
            self.releases.remove(0)
        }
        fn drain(&mut self) -> Result<Drain, String> {
            self.drains += 1;
            Ok(Drain {
                starts: vec![StartCount {
                    cgroup: 1,
                    program: "git".into(),
                    starter: "bash".into(),
                    n: 2,
                }],
                ..Drain::default()
            })
        }
        fn resolve(&mut self, _: u64) -> Option<String> {
            Some("/system.slice/a.service".into()) // not a path: a cgroup path
        }
        fn self_cpu_seconds(&mut self) -> f64 {
            0.5
        }
        fn push(&mut self, series: &[Series]) -> Result<(), String> {
            self.pushes.push(series.to_vec());
            if self.push_fails {
                Err("down".into())
            } else {
                Ok(())
            }
        }
    }

    fn fake(releases: &[Option<&str>], push_fails: bool) -> Fake {
        Fake {
            clock: VirtualClock::new(0),
            releases: releases.iter().map(|r| r.map(String::from)).collect(),
            pushes: vec![],
            push_fails,
            drains: 0,
            work: None,
            handed: vec![],
        }
    }

    fn total(f: &Fake, at: usize) -> f64 {
        f.pushes[at]
            .iter()
            .find(|s| s.name == crate::totals::STARTS)
            .unwrap()
            .value
    }

    #[test_id(t7i0ghr)]
    #[test]
    fn a_changed_release_link_pushes_once_more_and_returns() {
        let mut f = fake(&[Some("r1"), Some("r1"), Some("r2")], false);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!(f.pushes.len(), 3);
        assert_eq!(clock.now_ms(), 60_000);
    }

    #[test_id(tx6kys5)]
    #[test]
    fn an_unreadable_release_link_is_not_a_change() {
        let mut f = fake(&[None, Some("r1"), Some("r2")], false);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!(f.drains, 3);
    }

    #[test_id(ts9flyd)]
    #[test]
    fn a_release_link_unreadable_at_start_still_restarts_once_it_reads() {
        let mut f = fake(&[None, Some("r2")], false);
        let clock = f.clock.clone();
        run(&mut f, &clock, None);
        assert_eq!(f.drains, 2);
    }

    #[test_id(tfgw9z2)]
    #[test]
    fn a_failed_push_keeps_the_totals_for_the_next_one() {
        let mut f = fake(&[Some("r1"), Some("r2")], true);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!((total(&f, 0), total(&f, 1)), (2.0, 4.0));
    }

    fn work(f: &Fake, at: usize) -> Vec<(String, f64)> {
        f.pushes[at]
            .iter()
            .filter(|s| s.name == crate::totals::WORK_RUNNING)
            .map(|s| (s.labels[0].1.clone(), s.value))
            .collect()
    }

    fn said(build: f64, round: f64) -> Vec<(String, f64)> {
        [
            ("build", build),
            ("test", 0.0),
            ("gate", 0.0),
            ("round", round),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .to_vec()
    }

    #[test_id(t5ksvzk)]
    #[test]
    fn work_killed_unreported_stops_counting_on_the_next_push() {
        let mut f = fake(&[Some("r1"), Some("r2")], false);
        f.work = Some(vec![(1, Some("cargo build")), (2, None)]);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!(work(&f, 0), said(1.0, 0.0));
        assert!(clock.now_ms() <= 300_000);
        assert_eq!(f.handed, [1]);
    }

    #[test_id(tci8lsy)]
    #[test]
    fn every_push_says_each_kind_even_when_none_is_running() {
        let mut f = fake(&[Some("r2")], false);
        f.work = Some(vec![]);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!(work(&f, 0), said(0.0, 0.0));
    }

    #[test_id(te3dr2i)]
    #[test]
    fn untracked_work_is_not_reported_as_none_running() {
        let mut f = fake(&[Some("r2")], false);
        let clock = f.clock.clone();
        run(&mut f, &clock, Some("r1".into()));
        assert_eq!(work(&f, 0), []);
    }
}
