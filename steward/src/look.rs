//! `steward look`: named screens of an item's tip, or of any commit, captured through testenv's
//! capture path.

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

/// The screen names in `args`, and the widths `--widths` gives in place of the declared ones.
fn parse_args(args: &[String]) -> Result<(Vec<&str>, Option<Vec<u32>>), String> {
    let (mut named, mut widths) = (Vec::new(), None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg != "--widths" {
            named.push(arg.as_str());
            continue;
        }
        let value = args.next().map_or("", String::as_str);
        widths = Some(shots::parse_widths(value).ok_or_else(|| {
            format!("steward look: --widths {value:?} is not a comma list of positive pixel widths; pass it as --widths 390,1440")
        })?);
    }
    Ok((named, widths))
}

/// `reference` is an item's `spira/<id>[@<commit>]`, filed under the item, or any other ref or
/// commit of `repo`, filed under `commit.<repo_name>`, which no item id can be.
pub fn look(
    repo_name: &str,
    repo: &Path,
    run: &Path,
    reference: &str,
    args: &[String],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> Outcome {
    let (named, widths) = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return done(REFUSED, e),
    };
    // `<branch>@<commit>` names the commit itself, so a landed tip is captured with its branch gone.
    let (branch, at) = match reference.split_once('@') {
        Some((branch, at)) if branch.starts_with(BRANCH_PREFIX) => (branch, at),
        _ => (reference, reference),
    };
    let item = branch.strip_prefix(BRANCH_PREFIX).filter(|b| !b.is_empty());
    let key = item.map_or_else(|| format!("commit.{repo_name}"), str::to_string);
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
        if screen.pages.is_empty() {
            return done(
                REFUSED,
                format!(
                    "steward look: the brief's entry for {want:?} gives no URL path to capture"
                ),
            );
        };
        seen.push(&screen.name);
        for page in &screen.pages {
            if !pages.contains(page) {
                pages.push(page.clone());
            }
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
        &key,
        &tip,
        &decl,
        declared,
        &pages,
        widths.as_deref().unwrap_or(&declared.widths),
        rt,
        harness,
    );
    match rc {
        0 if item.is_none() => done(0, msg),
        0 => match std::fs::write(
            shots::shot_dir(run, &key, &tip).join(spira_config::change_pass::LOOK_FILE),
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
