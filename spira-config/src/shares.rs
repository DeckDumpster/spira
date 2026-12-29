//! What a session may use: stated by the host service that reads the machine (`sweep.pool`,
//! `worker-housekeeping`) and handed to a session when it starts. A missing hand-over is an
//! error naming it: nothing here, or in a reader, works a number out from the machine.

use std::path::{Path, PathBuf};

pub const JOBS_ENV: &str = "CARGO_BUILD_JOBS";
pub const TESTS_ENV: &str = "TESTENV_SUITES_AT_ONCE";
/// [`JOBS_ENV`]'s number as a gate hands it to a trial, outside the `CARGO_*` sccache keys on.
pub const STEP_JOBS_ENV: &str = "GATE_STEP_JOBS";
/// Under the first build base.
pub const FILE: &str = ".shares.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Shares {
    /// Cargo jobs of one session.
    pub jobs: u32,
    /// Test suites one session runs at once.
    pub tests: u32,
}

impl Shares {
    /// The environment a session is started with.
    pub fn env(&self) -> [(String, String); 4] {
        [
            (JOBS_ENV.into(), self.jobs.to_string()),
            (
                "RUST_TEST_THREADS".into(),
                crate::admission::RUN_TEST_THREADS.to_string(),
            ),
            // nextest counts the cores itself unless told.
            (
                "NEXTEST_TEST_THREADS".into(),
                crate::admission::RUN_TEST_THREADS.to_string(),
            ),
            (TESTS_ENV.into(), self.tests.to_string()),
        ]
    }
}

/// What the service measured and what the configuration asks for.
#[derive(Debug, Clone, Copy)]
pub struct Inputs {
    pub cores: u32,
    pub mem_avail_mib: u64,
    pub mem_reserve_mib: u64,
    pub mem_per_suite_mib: u64,
    /// `SPIRA_BATCH_MAXPAR_CEILING`, when set.
    pub ceiling: Option<u32>,
    /// `SPIRA_BATCH_MAXPAR`, when set.
    pub requested: Option<u32>,
}

/// The shares of a machine. Unrequested, suites at once are a quarter of the CPU ceiling in
/// [2, 16]: the whole machine, claimed by every run at once, is what that bound exists to stop.
pub fn of(i: &Inputs) -> Shares {
    let ceiling = i.ceiling.filter(|c| *c > 0).unwrap_or(i.cores).max(1);
    let per = i.mem_per_suite_mib.max(1);
    let by_memory = (i.mem_avail_mib.saturating_sub(i.mem_reserve_mib).max(per) / per) as u32;
    let most = ceiling.min(by_memory.max(1));
    let tests = i
        .requested
        .filter(|n| *n > 0)
        .unwrap_or_else(|| (ceiling / 4).clamp(2, 16))
        .min(most);
    Shares {
        jobs: (crate::admission::RUN_CARGO_JOBS as u32).min(i.cores.max(1)),
        tests,
    }
}

pub fn path(base: &Path) -> PathBuf {
    base.join(FILE)
}

pub fn publish(base: &Path, shares: &Shares) -> std::io::Result<()> {
    std::fs::create_dir_all(base)?;
    crate::write_atomic(&path(base), &serde_json::to_string(shares)?)
}

/// The service's statement for the first of `bases`.
pub fn published(bases: &[PathBuf]) -> Result<Shares, String> {
    let base = bases
        .first()
        .ok_or_else(|| format!("{} is not set", crate::build_dir::BASE_ENV))?;
    let at = path(base);
    let text = std::fs::read_to_string(&at).map_err(|e| {
        format!(
            "no hand-over at {} ({e}): the host's sweep.pool task states it; is the scheduler running?",
            at.display()
        )
    })?;
    serde_json::from_str(&text).map_err(|e| format!("bad hand-over at {}: {e}", at.display()))
}

/// The hand-over for a host caller starting work outside a builder, from the configured bases.
pub fn configured() -> Result<[(String, String); 4], String> {
    let bases = crate::process::cfg(crate::build_dir::BASE_ENV)?;
    Ok(published(&crate::build_dir::parse_bases(&bases))?.env())
}

/// Give `cmd` the hand-over. With none published the child is started without one and refuses
/// by name where it needs a number.
pub fn hand_to(cmd: &mut std::process::Command) {
    match configured() {
        Ok(env) => {
            cmd.envs(env);
        }
        Err(why) => eprintln!("shares: {why}"),
    }
}

/// The number handed over as `name`, from the value the caller's environment holds for it.
pub fn handed(name: &str, value: Option<&str>) -> Result<u32, String> {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            format!("{name} was not handed over (got {value:?}): the caller states it, nothing here measures the machine")
        })
}

/// [`handed`], for a tree the release in force runs while handing it nothing: absent is `until`,
/// which is never measured. Removed with its callers once a release that hands over is in force.
pub fn handed_or(name: &str, value: Option<&str>, until: u32) -> Result<u32, String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(until),
        given => handed(name, given),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(cores: u32, mem_avail_mib: u64, requested: Option<u32>) -> Inputs {
        Inputs {
            cores,
            mem_avail_mib,
            mem_reserve_mib: 1000,
            mem_per_suite_mib: 1000,
            ceiling: None,
            requested,
        }
    }

    #[test_id(tq7m2ka)]
    #[test]
    fn suites_at_once_are_the_request_or_a_quarter_of_the_cores_never_more_than_fit() {
        assert_eq!(of(&inputs(32, 64_000, None)).tests, 8);
        assert_eq!(of(&inputs(32, 64_000, Some(20))).tests, 20);
        assert_eq!(of(&inputs(32, 4_000, Some(20))).tests, 3);
        assert_eq!(of(&inputs(2, 64_000, None)), Shares { jobs: 2, tests: 2 });
    }

    #[test_id(tq7m2kb)]
    #[test]
    fn what_was_published_is_read_back_and_a_missing_statement_names_its_file() {
        let t = testkit::TempDir::new("shares");
        let bases = vec![t.path().to_path_buf()];
        let why = published(&bases).unwrap_err();
        assert!(why.contains(FILE), "{why}");
        publish(t.path(), &Shares { jobs: 3, tests: 5 }).unwrap();
        assert_eq!(published(&bases), Ok(Shares { jobs: 3, tests: 5 }));
    }

    #[test_id(tq7m2kc)]
    #[test]
    fn a_missing_or_zero_hand_over_is_refused_by_name() {
        for v in [None, Some(""), Some("0"), Some("many")] {
            let why = handed(TESTS_ENV, v).unwrap_err();
            assert!(why.contains(TESTS_ENV), "{why}");
        }
        assert_eq!(handed(JOBS_ENV, Some("6")), Ok(6));
    }

    #[test_id(tq7m2kd)]
    #[test]
    fn until_every_caller_hands_over_only_an_absent_number_is_stood_in_for() {
        assert_eq!(handed_or(TESTS_ENV, None, 7), Ok(7));
        assert_eq!(handed_or(TESTS_ENV, Some(""), 7), Ok(7));
        assert_eq!(handed_or(TESTS_ENV, Some("3"), 7), Ok(3));
        assert!(handed_or(TESTS_ENV, Some("many"), 7).is_err());
    }
}
