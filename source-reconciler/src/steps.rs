//! The steps the rows take outside the store, run as the reconciler ran them: each program bounded,
//! a rerun given the cancel it waits on. A step asked for while the world is halted or the remedies
//! lane is stopped is refused, as the reconciler refused it.

use deciders::reconciler_wire::{self as wire, EjectStep, RerunStep};

use crate::read::Host;

const EJECT_REASON: &str =
    "reconciler: certified branch no longer merges onto its base — needs rebase";

/// What a step's input names, refused when it reads as an option.
fn word<'a>(step: &str, what: &str, value: &'a str) -> Result<&'a str, String> {
    if value.is_empty() || value.starts_with('-') {
        return Err(format!("{step}: {value:?} is not a {what}"));
    }
    Ok(value)
}

/// The program and arguments `step` runs.
pub fn argv(
    seams: &reconciler::Seams,
    step: &str,
    input: &str,
) -> Result<(String, Vec<String>), String> {
    let said = |e: serde_json::Error| format!("{step} input: {e}");
    Ok(match step {
        wire::QUEUE_EJECT => {
            let s: EjectStep = serde_json::from_str(input).map_err(said)?;
            let words = [
                "eject",
                word(step, "bead", &s.id)?,
                "--conflict",
                "--reason",
                EJECT_REASON,
                word(step, "repository", &s.repo)?,
            ];
            (seams.queue.clone(), words.map(String::from).to_vec())
        }
        wire::FORGE_RERUN => {
            let s: RerunStep = serde_json::from_str(input).map_err(said)?;
            let wait = s.wait_cancel_secs.to_string();
            let words = [
                "workflow-rerun",
                word(step, "repository", &s.path)?,
                word(step, "run", &s.run)?,
                "--wait-cancel",
                &wait,
            ];
            (seams.forge.clone(), words.map(String::from).to_vec())
        }
        other => return Err(format!("no step {other:?}")),
    })
}

/// Runs `step`; the answer names what ran.
pub fn run(host: &dyn Host, step: &str, input: &str) -> Result<String, String> {
    if let Some(why) = host.held() {
        return Err(why);
    }
    let (program, args) = argv(&host.seams()?, step, input)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    host.run(&program, &args)?;
    Ok(format!("{program} {}", args.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;

    #[test_id(tmpzdvo)]
    #[test]
    fn an_unmergeable_branch_is_ejected_naming_why() {
        let host = Fake::default();
        run(&host, wire::QUEUE_EJECT, r#"{"repo":"r","id":"sp-a"}"#).unwrap();
        assert_eq!(
            host.ran(),
            [format!(
                "queue eject sp-a --conflict --reason {EJECT_REASON} r"
            )]
        );
    }

    #[test_id(t0mzkwx)]
    #[test]
    fn a_stranded_run_is_rerun_waiting_on_its_cancel() {
        let host = Fake::default();
        run(
            &host,
            wire::FORGE_RERUN,
            r#"{"path":"repos/r","run":"11","wait_cancel_secs":45}"#,
        )
        .unwrap();
        assert_eq!(
            host.ran(),
            ["forge workflow-rerun repos/r 11 --wait-cancel 45"]
        );
    }

    #[test_id(t80aqv5)]
    #[test]
    fn a_name_that_reads_as_an_option_is_refused_and_nothing_runs() {
        let host = Fake::default();
        assert!(run(&host, wire::QUEUE_EJECT, r#"{"repo":"r","id":"--all"}"#).is_err());
        assert!(run(&host, wire::FORGE_RERUN, r#"{"path":"","run":"1"}"#).is_err());
        assert!(host.ran().is_empty());
    }

    #[test_id(t4h8nyi)]
    #[test]
    fn a_step_asked_while_the_world_is_halted_is_refused_and_nothing_runs() {
        let host = Fake {
            held: Some("reconciler: skipped — world is halted".into()),
            ..Fake::default()
        };
        let why = run(&host, wire::QUEUE_EJECT, r#"{"repo":"r","id":"sp-a"}"#).unwrap_err();
        assert!(why.contains("halted"), "{why}");
        assert!(host.ran().is_empty());
    }

    #[test_id(tbi0m09)]
    #[test]
    fn a_step_whose_program_failed_is_an_error_naming_it() {
        let host = Fake {
            failing: Some("forge".into()),
            ..Fake::default()
        };
        let why = run(&host, wire::FORGE_RERUN, r#"{"path":"r","run":"1"}"#).unwrap_err();
        assert!(why.contains("forge"), "{why}");
    }
}
