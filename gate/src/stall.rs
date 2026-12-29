//! A build phase is ended for making no progress, never for taking long: progress is a
//! compiler output line or CPU time in the gate's cgroup.

/// The status a watched phase returns when it was ended for a stall.
pub const RC: i32 = 122;

/// What a stalled phase's output ends with: `RC` alone is an ordinary exit status.
pub const MARK: &str = "gate: build-stall —";

pub fn is_stall(rc: i32, out: &str) -> bool {
    rc == RC && out.contains(MARK)
}

pub struct Watch {
    bound: u64,
    since: u64,
    cpu: u64,
    last: String,
}

impl Watch {
    pub fn new(bound: u64, now: u64) -> Self {
        Watch {
            bound,
            since: now,
            cpu: 0,
            last: String::new(),
        }
    }

    pub fn line(&mut self, now: u64, line: &str) {
        self.since = now;
        if !line.trim().is_empty() {
            self.last = line.trim().to_string();
        }
    }

    /// `ticks` is the cgroup's cumulative CPU time; only growth is progress.
    pub fn cpu(&mut self, now: u64, ticks: u64) {
        if ticks > self.cpu {
            self.cpu = ticks;
            self.since = now;
        }
    }

    pub fn stalled(&self, now: u64) -> bool {
        now.saturating_sub(self.since) >= self.bound
    }

    pub fn last(&self) -> &str {
        &self.last
    }

    pub fn message(&self, secs: u64) -> String {
        format!(
            "{MARK} no compiler output and no CPU time in the gate's cgroup for {secs}s; last compiler output: {}",
            if self.last.is_empty() { "(none)" } else { &self.last }
        )
    }
}

/// Begins the line a clocked phase's output carries for the seconds it spent compiling.
pub const COMPILE_MARK: &str = "gate-compile secs=";

/// A step prints these around the part that runs under a limit of its own.
pub const OWN_BEGIN: &str = "gate-own-clock begin";
pub const OWN_END: &str = "gate-own-clock end";

/// Begins the line a clocked phase's output carries for the seconds steps spent under their own limits.
pub const OWN_MARK: &str = "gate-own-clock secs=";

/// Cargo's own status line for a unit, `<verb> <name> v<version>`: a check that merely says
/// "Checking" must not stop the clock.
fn starts_compile(line: &str) -> bool {
    let mut w = line.split_whitespace();
    matches!(w.next(), Some("Compiling" | "Checking"))
        && w.nth(1)
            .and_then(|v| v.strip_prefix('v'))
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
}

/// What a phase's output says about its compiling, read line by line as it arrives.
#[derive(Default)]
pub struct Compiles {
    carry: String,
    since: Option<f64>,
    pub finished_secs: f64,
    own_since: Option<f64>,
    pub own_secs: f64,
}

impl Compiles {
    pub fn compiling(&self) -> bool {
        self.since.is_some()
    }

    /// Whether a step is running under its own limit: no clock or stall watch of the gate's runs.
    pub fn own_clock(&self) -> bool {
        self.own_since.is_some()
    }

    /// `now` is the phase's age in seconds.
    pub fn feed(&mut self, now: f64, chunk: &str) {
        self.carry.push_str(chunk);
        while let Some(at) = self.carry.find('\n') {
            let line: String = self.carry.drain(..=at).collect();
            let line = line.trim();
            if line.starts_with("gate-step ") {
                self.close(now);
                self.close_own(now);
            } else if line == OWN_BEGIN {
                self.close(now);
                self.own_since.get_or_insert(now);
            } else if line == OWN_END {
                self.close_own(now);
            } else if self.own_clock() {
                continue;
            } else if let Some(secs) = crate::parse::finished_secs(line) {
                self.since = None;
                self.finished_secs += secs;
            } else if line.starts_with("error: could not compile") {
                self.close(now);
            } else if starts_compile(line) {
                self.since.get_or_insert(now);
            }
        }
    }

    /// Ends a compile cargo gave no `Finished` line for: it took as long as it was seen to.
    pub fn close(&mut self, now: f64) {
        if let Some(since) = self.since.take() {
            self.finished_secs += (now - since).max(0.0);
        }
    }

    /// Ends a step's own clock, at its end line, its step's end or the phase's.
    pub fn close_own(&mut self, now: f64) {
        if let Some(since) = self.own_since.take() {
            self.own_secs += (now - since).max(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tv5upgt)]
    #[test]
    fn a_line_every_interval_under_the_bound_never_stalls() {
        let mut w = Watch::new(300, 0);
        for t in (60..=900).step_by(60) {
            w.line(t, "Compiling x");
            assert!(!w.stalled(t));
        }
    }

    #[test_id(tot67b5)]
    #[test]
    fn cpu_growth_is_progress_and_a_flat_counter_is_not() {
        let mut w = Watch::new(300, 0);
        w.cpu(200, 50);
        assert!(!w.stalled(450));
        w.cpu(400, 50);
        assert!(w.stalled(500));
    }

    #[test_id(tc13l31)]
    #[test]
    fn the_stall_message_names_the_last_line_seen_or_none() {
        let mut w = Watch::new(300, 0);
        assert!(w.message(5).contains("last compiler output: (none)"));
        w.line(10, "Compiling last-crate");
        assert!(w
            .message(5)
            .contains("last compiler output: Compiling last-crate"));
    }

    #[test_id(tqa7c01)]
    #[test]
    fn a_finished_line_ends_a_compile_and_its_seconds_are_summed_across_chunks() {
        let mut c = Compiles::default();
        c.feed(1.0, "   Compiling a v0.1\n  Fini");
        assert!(c.compiling());
        c.feed(
            2.0,
            "shed `test` profile [unoptimized + debuginfo] target(s) in 3m 27s\n",
        );
        assert!(!c.compiling());
        c.feed(
            3.0,
            "    Finished `test` profile [unoptimized] target(s) in 1.50s\n",
        );
        assert_eq!(c.finished_secs, 208.5);
    }

    #[test_id(tbx2k7q)]
    #[test]
    fn a_compile_cargo_never_finished_counts_the_time_it_was_seen_to_run() {
        for end in ["error: could not compile `a`", "gate-step RED rc=1 :: a"] {
            let mut c = Compiles::default();
            c.feed(1.0, "    Checking a v0.1.0 (/x)\n");
            c.feed(31.0, &format!("{end}\n"));
            assert!(!c.compiling(), "{end}");
            assert_eq!(c.finished_secs, 30.0, "{end}");
        }
    }

    #[test_id(tm4c9wd)]
    #[test]
    fn a_check_that_says_it_is_checking_is_not_a_compile() {
        let mut c = Compiles::default();
        c.feed(1.0, "Checking the tree\nCompiling rules of 3 files\n");
        assert!(!c.compiling());
    }
}
