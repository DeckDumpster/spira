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

/// What a phase's output says about its compiling, read line by line as it arrives.
#[derive(Default)]
pub struct Compiles {
    carry: String,
    pub compiling: bool,
    pub finished_secs: f64,
}

impl Compiles {
    pub fn feed(&mut self, chunk: &str) {
        self.carry.push_str(chunk);
        while let Some(at) = self.carry.find('\n') {
            let line: String = self.carry.drain(..=at).collect();
            let line = line.trim();
            if let Some(secs) = crate::parse::finished_secs(line) {
                self.compiling = false;
                self.finished_secs += secs;
            } else if line.starts_with("Compiling ") {
                self.compiling = true;
            }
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
        c.feed("   Compiling a v0.1\n  Fini");
        assert!(c.compiling);
        c.feed("shed `test` profile [unoptimized + debuginfo] target(s) in 3m 27s\n");
        assert!(!c.compiling);
        c.feed("    Finished `test` profile [unoptimized] target(s) in 1.50s\n");
        assert_eq!(c.finished_secs, 208.5);
    }
}
