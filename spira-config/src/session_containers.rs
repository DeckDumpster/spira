//! Which containers a builder session started. `testenv` records each one here as it starts it,
//! naming the session's bead and unit, so the end of the session finds them by the record and
//! never by walking processes.

use std::io;
use std::path::{Path, PathBuf};

pub const DIR: &str = "session-containers";
pub const BEAD_ENV: &str = "SPIRA_WORK_BEAD_ID";
pub const UNIT_ENV: &str = "SPIRA_SESSION_UNIT";

/// The session a container is started for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub bead: String,
    pub unit: String,
}

impl Owner {
    /// `None` outside a builder session: no bead is bound.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Option<Owner> {
        let bead = get(BEAD_ENV).filter(|b| !b.trim().is_empty())?;
        Some(Owner { bead, unit: get(UNIT_ENV).unwrap_or_default() })
    }
}

/// Which session's containers a reap takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who<'a> {
    Bead(&'a str),
    Unit(&'a str),
}

fn dir(run: &Path) -> PathBuf {
    run.join(DIR)
}

pub fn register(run: &Path, owner: &Owner, container: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir(run))?;
    std::fs::write(dir(run).join(container), format!("bead={}\nunit={}\n", owner.bead, owner.unit))
}

pub fn release(run: &Path, container: &str) {
    let _ = std::fs::remove_file(dir(run).join(container));
}

/// The containers recorded for `who`, by name.
pub fn owned(run: &Path, who: Who) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir(run)) else { return Vec::new() };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path()).ok()?;
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('='))).unwrap_or("");
            let theirs = match who {
                Who::Bead(b) => field("bead") == b,
                Who::Unit(u) => !u.is_empty() && field("unit") == u,
            };
            theirs.then(|| e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    names
}

/// One container's end, as `testenv session-reap` prints it and its callers read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaped {
    Removed(String),
    Failed(String),
}

impl Reaped {
    pub fn render(&self) -> String {
        match self {
            Reaped::Removed(n) => format!("removed {n}"),
            Reaped::Failed(n) => format!("failed {n}"),
        }
    }

    pub fn parse(line: &str) -> Option<Reaped> {
        let (word, name) = line.trim().split_once(' ')?;
        match word {
            "removed" => Some(Reaped::Removed(name.to_string())),
            "failed" => Some(Reaped::Failed(name.to_string())),
            _ => None,
        }
    }
}

/// What `testenv session-reap` printed. A run that printed no container and did not exit cleanly
/// is an `Err`: nothing says what it removed.
pub fn read_output(stdout: &str, exit_ok: bool, stderr: &str) -> Result<Vec<Reaped>, String> {
    let reaped: Vec<Reaped> = stdout.lines().filter_map(Reaped::parse).collect();
    if reaped.is_empty() && !exit_ok {
        return Err(stderr.trim().to_string());
    }
    Ok(reaped)
}

/// What a caller says of a reap: one line per container, and whether any could not be removed.
pub fn say(reaped: &[Reaped]) -> (Vec<String>, bool) {
    let lines = reaped
        .iter()
        .map(|r| match r {
            Reaped::Removed(n) => format!("containers: removed {n}"),
            Reaped::Failed(n) => format!("containers: could not remove {n} — remove it by hand"),
        })
        .collect();
    (lines, reaped.iter().any(|r| matches!(r, Reaped::Failed(_))))
}

/// The `ExecStopPost` argv that reaps a session's containers when its unit ends, however it ends.
pub fn stop_post_for_process() -> Result<Vec<String>, String> {
    stop_post(std::env::var(crate::RELEASE_ENV).ok().as_deref())
}

pub fn stop_post(release: Option<&str>) -> Result<Vec<String>, String> {
    let testenv = crate::release_env::resolve_tool("testenv", release)?;
    Ok(vec![testenv, "session-reap".into(), "--unit".into(), "%n".into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(tag)
    }

    fn owner(bead: &str, unit: &str) -> Owner {
        Owner { bead: bead.into(), unit: unit.into() }
    }

    #[test_id(ti0galy)]
    #[test]
    fn a_container_is_found_by_its_beads_session_and_by_its_unit_and_by_no_other() {
        let dir = scratch("find");
        let run = dir.path();
        register(run, &owner("sp-a", "u-a"), "testenv-foreign-1").unwrap();
        register(run, &owner("sp-a", "u-a"), "spira-batch-2").unwrap();
        register(run, &owner("sp-b", "u-b"), "spira-batch-3").unwrap();
        assert_eq!(owned(run, Who::Bead("sp-a")), ["spira-batch-2", "testenv-foreign-1"]);
        assert_eq!(owned(run, Who::Unit("u-b")), ["spira-batch-3"]);
        assert!(owned(run, Who::Bead("sp-c")).is_empty());
        release(run, "spira-batch-2");
        assert_eq!(owned(run, Who::Bead("sp-a")), ["testenv-foreign-1"]);
    }

    #[test_id(tsiy6bd)]
    #[test]
    fn an_empty_unit_names_no_session() {
        let dir = scratch("nounit");
        let run = dir.path();
        register(run, &owner("sp-a", ""), "spira-batch-1").unwrap();
        assert!(owned(run, Who::Unit("")).is_empty());
    }

    #[test_id(tmjiqd1)]
    #[test]
    fn a_run_outside_a_builder_session_has_no_owner() {
        let none = |_: &str| None;
        assert_eq!(Owner::from_env(&none), None);
        let blank = |k: &str| (k == BEAD_ENV).then(|| " ".to_string());
        assert_eq!(Owner::from_env(&blank), None);
        let bound = |k: &str| match k {
            BEAD_ENV => Some("sp-a".to_string()),
            UNIT_ENV => Some("u".to_string()),
            _ => None,
        };
        assert_eq!(Owner::from_env(&bound), Some(owner("sp-a", "u")));
    }

    #[test_id(tyjechx)]
    #[test]
    fn a_reap_that_printed_nothing_and_failed_is_an_error_not_a_clean_reap() {
        assert_eq!(read_output("", true, ""), Ok(vec![]));
        assert_eq!(read_output("removed a\nfailed b\n", false, ""), Ok(vec![Reaped::Removed("a".into()), Reaped::Failed("b".into())]));
        assert_eq!(read_output("", false, "no podman\n"), Err("no podman".into()));
    }

    #[test_id(tyk4y9k)]
    #[test]
    fn a_reap_line_reads_back_as_written_and_a_failure_is_said() {
        for r in [Reaped::Removed("a".into()), Reaped::Failed("b".into())] {
            assert_eq!(Reaped::parse(&r.render()), Some(r));
        }
        assert_eq!(Reaped::parse("noise"), None);
        let (lines, failed) = say(&[Reaped::Removed("a".into()), Reaped::Failed("b".into())]);
        assert!(failed && lines[0].contains("removed a") && lines[1].contains("could not remove b"), "{lines:?}");
    }
}
