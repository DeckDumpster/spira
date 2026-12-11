//! `watch.mend`'s requests: the scoped stops that carry a bead condition, the line appended to the
//! mend-watch log, and the lift of a stop whose bead reached its state.

use std::io::Write;
use std::path::Path;

use deciders::watch_mend::{Lift, Standing, Standings, LIFT_STOP};
use spira_config::scoped_stop;

/// A stop with a `bead:ID=STATE` condition is listed with that condition; a stop whose condition
/// cannot be read is listed with why, and the stops with another kind of condition are not listed.
pub fn observe(run: &Path) -> Result<String, String> {
    let stops = scoped_stop::repo_stops(run)
        .into_iter()
        .filter_map(|s| {
            let cond = scoped_stop::bead_condition(&s.until)?;
            Some(match cond {
                Ok((bead, state)) => Standing {
                    repo: s.repo,
                    bead,
                    state,
                    since: s.since,
                    unreadable: None,
                },
                Err(why) => Standing {
                    repo: s.repo,
                    bead: String::new(),
                    state: String::new(),
                    since: s.since,
                    unreadable: Some(why),
                },
            })
        })
        .collect();
    serde_json::to_string(&Standings { stops }).map_err(|e| e.to_string())
}

/// `run/mend-watch.log`, the `mend-watch|log` read contract: the line as is, no prefix.
pub fn log_append(run: &Path, line: &str) -> Result<String, String> {
    if line.is_empty() {
        return Err("watch.mend: an empty log line is refused".into());
    }
    let path = run.join("mend-watch.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

/// `scoped_stop::unpause_repo` for the stop the decider found reached, said on its topic; a stop
/// already gone or re-set since (a different `since`) is left alone.
pub fn lift_stop(
    run: &Path,
    say_stop: &dyn Fn((String, Option<serde_json::Value>)),
    input: &str,
) -> Result<String, String> {
    let lift: Lift = serde_json::from_str(input).map_err(|e| format!("{LIFT_STOP}: {e}"))?;
    if !scoped_stop::repo_stops(run)
        .iter()
        .any(|s| s.repo == lift.repo && s.since == lift.since)
    {
        return Ok(format!("no stop on {} since {}", lift.repo, lift.since));
    }
    let lifted = scoped_stop::unpause_repo(run, &lift.repo, &[]);
    say_stop(spira_pub::standing::repo_stop_now(run, &lift.repo));
    lifted.map(|_| format!("lifted {}", lift.repo))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test_id(t9uq4zj)]
    #[test]
    fn an_empty_log_line_is_refused_before_any_file_is_named() {
        let err = log_append(Path::new("nowhere/run-x"), "").unwrap_err();
        assert!(err.contains("empty log line"), "{err}");
    }

    #[test_id(t8t984i)]
    #[test]
    fn a_log_line_is_appended_as_is_and_the_next_one_follows() {
        let run = testkit::TempDir::new("mend-log");
        let path = log_append(run.path(), "MEND-WATCH one").unwrap();
        log_append(run.path(), "MEND-WATCH two").unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "MEND-WATCH one\nMEND-WATCH two\n"
        );
    }

    #[test_id(ti2z5yk)]
    #[test]
    fn a_lift_with_unreadable_input_is_refused_and_says_no_stop() {
        let said = RefCell::new(false);
        let err = lift_stop(
            Path::new("nowhere/run-x"),
            &|_| *said.borrow_mut() = true,
            "{",
        )
        .unwrap_err();
        assert!(err.starts_with(LIFT_STOP), "{err}");
        assert!(!*said.borrow());
    }

    #[test_id(ts1o2fz)]
    #[test]
    fn a_lift_of_a_stop_that_is_gone_leaves_everything_and_says_nothing() {
        let run = testkit::TempDir::new("mend-lift");
        let said = RefCell::new(false);
        let got = lift_stop(
            run.path(),
            &|_| *said.borrow_mut() = true,
            r#"{"repo":"spira","since":5}"#,
        )
        .unwrap();
        assert_eq!(got, "no stop on spira since 5");
        assert!(!*said.borrow());
    }

    #[test_id(tbv2qve)]
    #[test]
    fn the_observe_of_a_run_with_no_stops_lists_none() {
        let run = testkit::TempDir::new("mend-observe");
        let listed: Standings = serde_json::from_str(&observe(run.path()).unwrap()).unwrap();
        assert_eq!(listed, Standings::default());
    }
}
