//! The one seam every check and the sweep use to hand a finding to the intake: the `incident`
//! library, in the calling process. A condition held across passes starts no program.

use ::incident::intake::Env;
use spira_pub::report::Reporter;

/// A `$PATH` search for `name`, first match wins — the bash's `command -v <name>`, but done
/// directly rather than shelled out. Scar: `sh -c 'command -v lib.sh'` resolves to `dash` on
/// this host, and dash's PATH search for `command -v` skips a regular file with no
/// executable bit — lib.sh ships `-r--r--r--` in a release, so every caller that only needs
/// to *find* it (never to run it directly — it is always `. sourced` or invoked via `bash
/// <path>`) silently got `None` and every seam built on it failed closed with no error.
/// bash's own `command -v` tolerates this; dash's does not. Searching `$PATH` ourselves
/// needs no shell and is the same answer regardless of which `/bin/sh` a host points at.
pub fn which(name: &str) -> Option<String> {
    which_in(name, &std::env::var("PATH").ok()?)
}

fn which_in(name: &str, path: &str) -> Option<String> {
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = std::path::Path::new(dir).join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// The held alarms that have ended with no detector to say so, and when the standing ones are
/// next judged.
pub fn ended(
    run_dir: &std::path::Path,
    now: i64,
    units: &dyn runtime::units::Units,
) -> ::incident::recovery::Ended {
    let state =
        std::fs::read_to_string(run_dir.join(::incident::alarm::STATE_FILE)).unwrap_or_default();
    ::incident::recovery::ended(&state, now, units)
}

/// The references the intake holds an alarm for, read from its state file.
pub fn noted(run_dir: &std::path::Path) -> Vec<String> {
    ::incident::alarm::references(
        &std::fs::read_to_string(run_dir.join(::incident::alarm::STATE_FILE)).unwrap_or_default(),
    )
}

/// Tells the intake (`incident alarm --clear`) that each held reference `ended` picks has
/// ended. A detector calls it only on a positive reading: a probe that could not read ends
/// nothing. Nothing is asked when none is held, and a clear that fails leaves the reference
/// held, for the next pass. False when one failed.
pub fn clear_ended(run_dir: &std::path::Path, ended: impl Fn(&str) -> bool) -> bool {
    clear_ended_with(run_dir, ended, clear)
}

fn clear_ended_with(
    run_dir: &std::path::Path,
    ended: impl Fn(&str) -> bool,
    mut call: impl FnMut(&str) -> Result<(), String>,
) -> bool {
    let mut all = true;
    for reference in noted(run_dir).iter().filter(|r| ended(r)) {
        if let Err(e) = call(reference) {
            crate::log::log(&format!(
                "watchtower: {reference} ended but was not cleared: {e}"
            ));
            all = false;
        }
    }
    all
}

/// `incident alarm --clear <reference>`, held by the intake or not.
pub fn clear(reference: &str) -> Result<(), String> {
    ::incident::alarm::clear_held(&Env::load()?, &Reporter::new("incident"), reference)
}

/// `incident alarm --clear`: the condition `reference` ended.
pub fn clear_said(reference: &str) -> Result<String, String> {
    clear(reference).map(|()| format!("cleared {reference}"))
}
