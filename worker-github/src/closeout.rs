//! `intake.gh_closeout`'s requests: whether the world is halted, and one drain of the close-outs.

use std::collections::BTreeMap;
use std::path::Path;

use deciders::intake_gh_closeout::Halt;
use gh_intake::closeout::{self, Deps};

/// `intake.gh_closeout.observe`: whether the world is halted.
pub fn observe(run_dir: &Path) -> Result<String, String> {
    serde_json::to_string(&Halt {
        halted: run_dir.join("world.halted").exists(),
    })
    .map_err(|e| e.to_string())
}

/// `intake.gh_closeout.drain`: one drain over `d`, its log as the answer. `input` is the pinned
/// config the task asked with.
pub fn drain(d: &Deps, run: &Path, input: &str) -> Result<String, String> {
    let config: BTreeMap<String, String> =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let skuld_label = config
        .get("SPIRA_SKULD_LABEL")
        .cloned()
        .ok_or("SPIRA_SKULD_LABEL is not in the pinned config — refusing")?;
    Ok(closeout::drain(
        d,
        &closeout::Ctx {
            run: run.to_path_buf(),
            skuld_label,
        },
    )
    .join("\n"))
}

/// The mail program a drain's input pins, if it names one.
pub fn mail_bin(input: &str) -> Option<String> {
    serde_json::from_str::<BTreeMap<String, String>>(input)
        .ok()?
        .remove("SPIRA_MAIL_BIN")
        .filter(|m| !m.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tx4b9ma)]
    #[test]
    fn the_halt_look_reads_the_marker_in_the_run_directory() {
        let run = testkit::TempDir::new("closeout-halt");
        assert_eq!(observe(run.path()), Ok(r#"{"halted":false}"#.into()));
        std::fs::write(run.path().join("world.halted"), "").unwrap();
        assert_eq!(observe(run.path()), Ok(r#"{"halted":true}"#.into()));
    }

    #[test_id(ty7r2ne)]
    #[test]
    fn the_mail_program_a_drain_pins_is_the_one_it_names_and_an_empty_one_is_none() {
        assert_eq!(
            mail_bin(r#"{"SPIRA_MAIL_BIN":"mailer-x"}"#),
            Some("mailer-x".into())
        );
        assert_eq!(mail_bin(r#"{"SPIRA_MAIL_BIN":""}"#), None);
        assert_eq!(mail_bin("not json"), None);
    }
}
