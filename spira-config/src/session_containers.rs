//! Which containers a builder session started. `testenv` records each one here as it starts it,
//! naming the session's bead and unit, so the end of the session finds them by the record and
//! never by walking processes.

use std::io;
use std::path::{Path, PathBuf};

pub const DIR: &str = "session-containers";

/// The session a container is started for: its bead, and the unit it runs in (empty when it runs in none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub bead: String,
    pub unit: String,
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
    std::fs::write(
        dir(run).join(container),
        format!("bead={}\nunit={}\n", owner.bead, owner.unit),
    )
}

pub fn release(run: &Path, container: &str) {
    let _ = std::fs::remove_file(dir(run).join(container));
}

/// Every record under `run`, by container name.
pub fn all(run: &Path) -> std::collections::BTreeMap<String, Owner> {
    let Ok(rd) = std::fs::read_dir(dir(run)) else {
        return Default::default();
    };
    rd.flatten()
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path()).ok()?;
            let field = |k: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
                    .unwrap_or("")
                    .to_string()
            };
            let owner = Owner {
                bead: field("bead"),
                unit: field("unit"),
            };
            Some((e.file_name().to_string_lossy().into_owned(), owner))
        })
        .collect()
}

fn unit_dir(run: &Path, unit: &str) -> PathBuf {
    run.join("session-units").join(unit)
}

/// Kept apart from the dwarf's identity files, which its teardown deletes before the unit ends.
pub fn note_unit(run: &Path, unit: &str, bead: &str) -> io::Result<()> {
    std::fs::create_dir_all(unit_dir(run, unit))?;
    std::fs::write(unit_dir(run, unit).join(bead), "")
}

/// The beads the dwarf unit `unit` was started on.
pub fn unit_beads(run: &Path, unit: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(unit_dir(run, unit)) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

pub fn forget_unit(run: &Path, unit: &str) {
    let _ = std::fs::remove_dir_all(unit_dir(run, unit));
}

/// The containers recorded for `who`, by name.
pub fn owned(run: &Path, who: Who) -> Vec<String> {
    all(run)
        .into_iter()
        .filter(|(_, o)| match who {
            Who::Bead(b) => o.bead == b,
            Who::Unit(u) => !u.is_empty() && o.unit == u,
        })
        .map(|(name, _)| name)
        .collect()
}

/// One container's end, as `testenv session-reap` prints it and its callers read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaped {
    Removed(String),
    Failed(String),
    /// Names the session's bead and was spared, for a reason that was read.
    Left {
        name: String,
        reason: String,
    },
    /// Left because whose it is could not be told.
    Unknown {
        name: String,
        reason: String,
    },
    /// The backend's container listing failed, so what was not recorded was not looked for.
    Unlisted(String),
}

const UNTOLD: &str = "cannot tell: ";

impl Reaped {
    pub fn render(&self) -> String {
        match self {
            Reaped::Removed(n) => format!("removed {n}"),
            Reaped::Failed(n) => format!("failed {n}"),
            Reaped::Left { name, reason } => format!("left {name}: {}", one_line(reason)),
            Reaped::Unknown { name, reason } => {
                format!("left {name}: {UNTOLD}{}", one_line(reason))
            }
            Reaped::Unlisted(e) => format!("unlisted {}", one_line(e)),
        }
    }

    pub fn parse(line: &str) -> Option<Reaped> {
        let (word, rest) = line.trim().split_once(' ')?;
        match word {
            "removed" => Some(Reaped::Removed(rest.to_string())),
            "failed" => Some(Reaped::Failed(rest.to_string())),
            "unlisted" => Some(Reaped::Unlisted(rest.to_string())),
            "left" => {
                let (name, reason) = rest.split_once(": ")?;
                let name = name.to_string();
                Some(match reason.strip_prefix(UNTOLD) {
                    Some(why) => Reaped::Unknown {
                        name,
                        reason: why.to_string(),
                    },
                    None => Reaped::Left {
                        name,
                        reason: reason.to_string(),
                    },
                })
            }
            _ => None,
        }
    }

    /// Whether the reap fell short: something of the session's may still stand.
    pub fn failed(&self) -> bool {
        matches!(
            self,
            Reaped::Failed(_) | Reaped::Unknown { .. } | Reaped::Unlisted(_)
        )
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// What a caller says of a reap: one line each, and whether the reap fell short.
pub fn say(reaped: &[Reaped]) -> (Vec<String>, bool) {
    let lines = reaped
        .iter()
        .map(|r| match r {
            Reaped::Removed(n) => format!("containers: removed {n}"),
            Reaped::Failed(n) => format!("containers: could not remove {n} — remove it by hand"),
            Reaped::Left { .. } | Reaped::Unknown { .. } => format!("containers: {}", r.render()),
            Reaped::Unlisted(e) => format!("containers: could not be listed: {e}"),
        })
        .collect();
    (lines, reaped.iter().any(Reaped::failed))
}

/// The `ExecStopPost` argv that reaps a session's containers when its unit ends, however it ends.
pub fn stop_post_for_process() -> Result<Vec<String>, String> {
    stop_post(std::env::var(crate::RELEASE_ENV).ok().as_deref())
}

pub fn stop_post(release: Option<&str>) -> Result<Vec<String>, String> {
    let testenv = crate::release_env::resolve_tool("testenv", release)?;
    Ok(vec![
        testenv,
        "session-reap".into(),
        "--unit".into(),
        "%n".into(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(tag)
    }

    fn owner(bead: &str, unit: &str) -> Owner {
        Owner {
            bead: bead.into(),
            unit: unit.into(),
        }
    }

    #[test_id(ti0galy)]
    #[test]
    fn a_container_is_found_by_its_beads_session_and_by_its_unit_and_by_no_other() {
        let dir = scratch("find");
        let run = dir.path();
        register(run, &owner("sp-a", "u-a"), "testenv-foreign-1").unwrap();
        register(run, &owner("sp-a", "u-a"), "spira-batch-2").unwrap();
        register(run, &owner("sp-b", "u-b"), "spira-batch-3").unwrap();
        assert_eq!(
            owned(run, Who::Bead("sp-a")),
            ["spira-batch-2", "testenv-foreign-1"]
        );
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
    fn a_reap_that_printed_nothing_and_failed_is_an_error_not_a_clean_reap() {
        assert_eq!(read_output("", true, ""), Ok(vec![]));
        assert_eq!(
            read_output("removed a\nfailed b\n", false, ""),
            Ok(vec![
                Reaped::Removed("a".into()),
                Reaped::Failed("b".into())
            ])
        );
        assert_eq!(
            read_output("", false, "no podman\n"),
            Err("no podman".into())
        );
    }

    #[test_id(tyk4y9k)]
    #[test]
    fn a_reap_line_reads_back_as_written_and_a_failure_is_said() {
        for r in [Reaped::Removed("a".into()), Reaped::Failed("b".into())] {
            assert_eq!(Reaped::parse(&r.render()), Some(r));
        }
        assert_eq!(Reaped::parse("noise"), None);
        for r in [
            Reaped::Left {
                name: "c".into(),
                reason: "sp-b has a live session".into(),
            },
            Reaped::Unknown {
                name: "d".into(),
                reason: "no store".into(),
            },
            Reaped::Unlisted("no daemon".into()),
        ] {
            assert_eq!(Reaped::parse(&r.render()), Some(r.clone()));
            assert_eq!(r.failed(), !matches!(r, Reaped::Left { .. }), "{r:?}");
        }
        let (lines, failed) = say(&[Reaped::Removed("a".into()), Reaped::Failed("b".into())]);
        assert!(
            failed && lines[0].contains("removed a") && lines[1].contains("could not remove b"),
            "{lines:?}"
        );
    }
}
