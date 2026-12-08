//! `steward look`: a branch tip's named screens, captured through testenv's capture path.

use crate::brief;
use crate::rule::{CANNOT_TELL, REFUSED};
use crate::{BRANCH_PREFIX, BRIEF_PATH};
use std::path::Path;
use testenv::runtime::ContainerRuntime;
use testenv::shots;

pub const CAPTURE_FAILED: i32 = 1;

pub struct Outcome {
    pub code: i32,
    pub text: String,
}

fn done(code: i32, text: String) -> Outcome {
    Outcome { code, text }
}

pub fn look(
    repo: &Path,
    run: &Path,
    branch: &str,
    named: &[String],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> Outcome {
    // `<branch>@<commit>` names the commit itself, so a landed tip is captured with its branch gone.
    let (branch, at) = match branch.split_once('@') {
        Some((branch, at)) => (branch, at),
        None => (branch, branch),
    };
    let Some(bead) = branch.strip_prefix(BRANCH_PREFIX).filter(|b| !b.is_empty()) else {
        return done(
            REFUSED,
            format!("steward look: {branch} is not an item's branch ({BRANCH_PREFIX}<id>)"),
        );
    };
    let Some(tip) = shots::git(
        repo,
        &["rev-parse", "--verify", &format!("{at}^{{commit}}")],
    )
    .map(|t| t.trim().to_string()) else {
        return done(
            CANNOT_TELL,
            format!("steward look: cannot read the tip of {at}"),
        );
    };
    let Some(brief_text) = shots::git(repo, &["show", &format!("{tip}:{BRIEF_PATH}")]) else {
        return done(
            REFUSED,
            format!("steward look: {branch} holds no {BRIEF_PATH}"),
        );
    };
    let decl = match shots::decl_at(repo, &tip) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return done(
                REFUSED,
                format!("steward look: {branch} holds no {}", testenv::foreign::DECL),
            )
        }
        Err(e) => return done(CANNOT_TELL, format!("steward look: {e}")),
    };
    let Some(declared) = decl.shots.as_ref() else {
        return done(
            REFUSED,
            format!(
                "steward look: {} declares no [shots]",
                testenv::foreign::DECL
            ),
        );
    };
    let screens = brief::screens(&brief_text);
    let known = || {
        screens
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut pages: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for want in named {
        let Some(screen) = screens.iter().find(|s| s.name.eq_ignore_ascii_case(want)) else {
            return done(
                REFUSED,
                format!(
                    "steward look: the brief names no screen {want:?}; it names: {}",
                    known()
                ),
            );
        };
        let Some(page) = &screen.page else {
            return done(
                REFUSED,
                format!(
                    "steward look: the brief's entry for {want:?} gives no URL path to capture"
                ),
            );
        };
        seen.push(&screen.name);
        if !pages.contains(page) {
            pages.push(page.clone());
        }
    }
    if pages.is_empty() {
        return done(
            REFUSED,
            format!("steward look: name a screen; the brief names: {}", known()),
        );
    }
    let (rc, msg) = shots::capture_commit(
        repo,
        run,
        bead,
        &tip,
        &decl,
        declared,
        &pages,
        &declared.widths,
        rt,
        harness,
    );
    match rc {
        0 => match std::fs::write(
            shots::shot_dir(run, bead, &tip).join(spira_config::change_pass::LOOK_FILE),
            seen.join("\n"),
        ) {
            Ok(()) => done(0, msg),
            Err(e) => done(
                CANNOT_TELL,
                format!("steward look: the capture was not recorded: {e}"),
            ),
        },
        2 => done(CANNOT_TELL, msg),
        _ => done(CAPTURE_FAILED, msg),
    }
}
