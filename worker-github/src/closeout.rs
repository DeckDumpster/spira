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
