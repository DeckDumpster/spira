//! Pure scheduling: in what order suites run (exclusive first, then as given). DESIGN.md §4.3.

/// A suite as the scheduler sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub exclusive: Option<String>,
    /// Declared `# pids: N`: processes the suite may hold at its peak.
    pub weight: u32,
}

impl Job {
    pub fn new(name: &str, exclusive: Option<String>) -> Job {
        Job {
            name: name.into(),
            exclusive,
            weight: DEFAULT_PIDS_WEIGHT,
        }
    }
}

/// The container's `--pids-limit`; the one number `testenv up` and the admission share.
pub const PIDS_LIMIT: u32 = 8192;
/// Share of [`PIDS_LIMIT`] the running suites' declared weights may fill.
pub const PIDS_HEADROOM_PCT: u32 = 75;
/// Weight of a suite that declares none.
pub const DEFAULT_PIDS_WEIGHT: u32 = 16;
pub fn pids_budget() -> u32 {
    PIDS_LIMIT / 100 * PIDS_HEADROOM_PCT
}

/// What may start next: the pool's slots and the declared process weight of what is running
/// against the pids budget. A suite heavier than the whole budget still runs, alone.
#[derive(Debug, Clone, Default)]
pub struct Admission {
    pub slots: u32,
    pub budget: u32,
    running: u32,
    weight: u32,
}

impl Admission {
    pub fn new(slots: u32, budget: u32) -> Admission {
        Admission {
            slots,
            budget,
            ..Admission::default()
        }
    }

    pub fn running(&self) -> u32 {
        self.running
    }

    pub fn fits(&self, j: &Job) -> bool {
        if self.running == 0 {
            return true;
        }
        if self.slots > 0 && self.running >= self.slots {
            return false;
        }
        self.budget == 0 || self.weight.saturating_add(j.weight) <= self.budget
    }

    pub fn admit(&mut self, j: &Job) {
        self.running += 1;
        self.weight = self.weight.saturating_add(j.weight);
    }

    pub fn release(&mut self, weight: u32) {
        self.running = self.running.saturating_sub(1);
        self.weight = self.weight.saturating_sub(weight);
    }
}

/// The caller's order, exactly: exclusive suites first (they cannot share the box), each group in
/// the order given. Used for an explicit `--suites` list, whose order is the caller's decision.
pub fn given(jobs: &[Job]) -> Vec<Job> {
    let mut out: Vec<Job> = jobs
        .iter()
        .filter(|j| j.exclusive.is_some())
        .cloned()
        .collect();
    out.extend(jobs.iter().filter(|j| j.exclusive.is_none()).cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sp-tj8k3: on 2026-10-01, batch_maxpar removed from production config left `requested`
    /// None on a 32-core host; the scheduler's own "unset" value resolved to the full
    /// hardware bound (32), and with two gates plus one testenv run concurrent, each
    /// claiming the whole box, that put 61 containers and load 90 on one host. Unset must
    /// resolve to a small, host-derived default — never the hardware ceiling.

    fn heavy(n: &str, weight: u32) -> Job {
        Job {
            weight,
            ..Job::new(n, None)
        }
    }

    /// Replays an order of heavy suites through the admission, completing the oldest
    /// running suite whenever the next does not fit, and returns the peak declared weight.
    fn peak_weight(jobs: &[Job], mut adm: Admission) -> u32 {
        let (mut running, mut peak): (Vec<&Job>, u32) = (vec![], 0);
        for j in jobs {
            while !adm.fits(j) {
                let done = running.remove(0);
                adm.release(done.weight);
            }
            adm.admit(j);
            running.push(j);
            peak = peak.max(running.iter().map(|r| r.weight).sum());
        }
        peak
    }

    #[test_id(thskp6q)]
    #[test]
    fn heavy_suites_never_exceed_the_pids_budget() {
        let jobs: Vec<Job> = (0..40).map(|i| heavy(&format!("s{i}"), 1500)).collect();
        let unbounded = peak_weight(&jobs, Admission::new(32, 0));
        assert!(
            unbounded > PIDS_LIMIT,
            "the fixture must exceed the limit without admission, got {unbounded}"
        );
        assert!(peak_weight(&jobs, Admission::new(32, pids_budget())) <= pids_budget());
    }

    #[test_id(tzi008a)]
    #[test]
    fn a_suite_heavier_than_the_budget_runs_alone() {
        let mut adm = Admission::new(4, 100);
        let big = heavy("big", 500);
        assert!(adm.fits(&big));
        adm.admit(&big);
        assert!(!adm.fits(&heavy("small", 1)));
        adm.release(500);
        assert!(adm.fits(&heavy("small", 1)));
    }

    #[test_id(ttv5mc3)]
    #[test]
    fn given_keeps_the_callers_order_with_exclusive_first() {
        let j = |n: &str, x: bool| Job::new(n, x.then(|| "x".into()));
        let jobs = vec![j("c", false), j("a", false), j("x", true), j("b", false)];
        let names: Vec<String> = given(&jobs).into_iter().map(|j| j.name).collect();
        assert_eq!(
            names,
            ["x", "c", "a", "b"],
            "no re-sorting: the caller's order stands"
        );
    }
}
