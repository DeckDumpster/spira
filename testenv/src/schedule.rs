//! Pure scheduling: how many suites at once (maxpar) and in what order (exclusive first,
//! then as given). DESIGN.md §4.3.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Binding {
    Cpu,
    Memory,
    Override,
    /// No `requested` value at all: a quarter of the CPU ceiling, clamped to [2, 16] —
    /// never the hardware bound (sp-tj8k3).
    Default,
}

impl Binding {
    pub fn as_str(self) -> &'static str {
        match self {
            Binding::Cpu => "cpu",
            Binding::Memory => "memory",
            Binding::Override => "override",
            Binding::Default => "default",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaxparInputs {
    pub nproc: u32,
    /// SPIRA_BATCH_MAXPAR_CEILING, used only when positive.
    pub ceiling: Option<u32>,
    pub mem_avail_mib: i64,
    pub mem_reserve_mib: i64,
    pub mem_per_suite_mib: i64,
    /// SPIRA_BATCH_MAXPAR as a positive request, already refused by the settings layer when
    /// it was given as zero or something unparsable (sp-tj8k3: "unlimited" is no longer a
    /// value this ever carries) — larger than the hardware bound is clamped; `None` (the key
    /// was absent) gets the scheduler's own small default, below.
    pub requested: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maxpar {
    pub value: u32,
    pub binding: Binding,
    pub hardware: u32,
    pub hardware_binding: Binding,
    pub cpu_ceiling: u32,
}

pub fn maxpar(i: &MaxparInputs) -> Maxpar {
    let cpu_ceiling = i.ceiling.filter(|c| *c > 0).unwrap_or(i.nproc).max(1);
    let per = i.mem_per_suite_mib.max(1);
    let budget = (i.mem_avail_mib - i.mem_reserve_mib).max(per);
    let mem_bound = (budget / per).max(1) as u32;
    let (hardware, hardware_binding) = if cpu_ceiling <= mem_bound {
        (cpu_ceiling, Binding::Cpu)
    } else {
        (mem_bound, Binding::Memory)
    };
    // sp-tj8k3: on 2026-10-01, an unset SPIRA_BATCH_MAXPAR resolved to `hardware` — the full
    // core count on a plentiful-memory host — and every concurrent gate and testenv
    // invocation independently claimed that whole box, putting 61 containers and load 90 on
    // one 32-core host. The unset default is now a quarter of the CPU ceiling, clamped to a
    // small fixed range, and still never above what the box can actually support.
    let default_cap = (cpu_ceiling / 4).clamp(2, 16);
    let (value, binding) = match i.requested {
        Some(n) if n > 0 && n <= hardware as i64 => (n as u32, Binding::Override),
        Some(n) if n > 0 => (hardware, hardware_binding),
        _ if default_cap < hardware => (default_cap, Binding::Default),
        _ => (hardware, hardware_binding),
    };
    Maxpar {
        value,
        binding,
        hardware,
        hardware_binding,
        cpu_ceiling,
    }
}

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

    fn inp(nproc: u32, avail: i64, requested: Option<i64>) -> MaxparInputs {
        MaxparInputs {
            nproc,
            ceiling: None,
            mem_avail_mib: avail,
            mem_reserve_mib: 1024,
            mem_per_suite_mib: 192,
            requested,
        }
    }

    #[test_id(t2xipdj)]
    #[test]
    fn unset_defaults_to_a_quarter_of_cores_clamped() {
        let m = maxpar(&inp(8, 64_000, None));
        assert_eq!((m.value, m.binding), (2, Binding::Default));
        // The hardware term is still correctly cpu-bound when memory is plentiful — the
        // default just no longer uses it as the *value*.
        assert_eq!((m.hardware, m.hardware_binding), (8, Binding::Cpu));
    }

    /// sp-tj8k3: on 2026-10-01, batch_maxpar removed from production config left `requested`
    /// None on a 32-core host; the scheduler's own "unset" value resolved to the full
    /// hardware bound (32), and with two gates plus one testenv run concurrent, each
    /// claiming the whole box, that put 61 containers and load 90 on one host. Unset must
    /// resolve to a small, host-derived default — never the hardware ceiling.
    #[test_id(tg8locc)]
    #[test]
    fn unset_never_resolves_to_the_hardware_ceiling() {
        let m = maxpar(&inp(32, 64_000, None));
        assert_ne!(m.value, 0, "unset must never mean unlimited");
        assert!(
            m.value <= 16,
            "unset must stay a small, host-derived default, got {} on a 32-core host",
            m.value
        );
    }

    #[test_id(tk7g8tf)]
    #[test]
    fn memory_bound_when_memory_is_short() {
        // (2048 - 1024) / 192 = 5
        let m = maxpar(&inp(32, 2048, None));
        assert_eq!((m.value, m.binding), (5, Binding::Memory));
    }

    #[test_id(tqd5oxv)]
    #[test]
    fn budget_never_drops_below_one_suite() {
        let m = maxpar(&inp(32, 100, None));
        assert_eq!(m.value, 1);
    }

    #[test_id(tn9cw1w)]
    #[test]
    fn ceiling_raises_the_cpu_term() {
        // The ceiling raises `hardware` (the term an explicit override clamps against) —
        // it is not itself the unset default, which stays a small fraction of it.
        let mut i = inp(8, 64_000, None);
        i.ceiling = Some(24);
        assert_eq!(maxpar(&i).hardware, 24);
        i.ceiling = Some(0);
        assert_eq!(maxpar(&i).hardware, 8);
    }

    #[test_id(td2u22n)]
    #[test]
    fn override_is_a_ceiling_and_a_non_positive_request_falls_back_to_the_default() {
        assert_eq!(
            maxpar(&inp(32, 64_000, Some(16))).binding,
            Binding::Override
        );
        assert_eq!(maxpar(&inp(32, 64_000, Some(16))).value, 16);
        let m = maxpar(&inp(8, 64_000, Some(16)));
        assert_eq!((m.value, m.binding), (8, Binding::Cpu));
        // sp-tj8k3: zero and anything unparsable are refused by the settings layer before
        // `requested` is ever built, never read down here as "unlimited" — but the pure
        // scheduler still treats a non-positive value the same as absent, defensively.
        let m = maxpar(&inp(8, 64_000, Some(0)));
        assert_eq!((m.value, m.binding), (2, Binding::Default));
    }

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
