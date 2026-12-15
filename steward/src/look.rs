//! `steward look`: named screens of an item's tip, or of any commit, captured through testenv's
//! capture path.

use crate::brief;
use crate::rule::{CANNOT_TELL, REFUSED};
use crate::{BRANCH_PREFIX, BRIEF_PATH};
use std::path::Path;
use testenv::foreign::{Decl, Shots};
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

fn tip_of(repo: &Path, at: &str, verb: &str) -> Result<String, Outcome> {
    shots::git(
        repo,
        &["rev-parse", "--verify", &format!("{at}^{{commit}}")],
    )
    .map(|t| t.trim().to_string())
    .ok_or_else(|| {
        done(
            CANNOT_TELL,
            format!("steward {verb}: cannot read the tip of {at}"),
        )
    })
}

/// What `tip` declares for its own capture.
fn capture_path(
    repo: &Path,
    tip: &str,
    branch: &str,
    verb: &str,
) -> Result<(Decl, Shots), Outcome> {
    let decl = match shots::decl_at(repo, tip) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return Err(done(
                REFUSED,
                format!(
                    "steward {verb}: {branch} holds no {}",
                    testenv::foreign::DECL
                ),
            ))
        }
        Err(e) => return Err(done(CANNOT_TELL, format!("steward {verb}: {e}"))),
    };
    let Some(declared) = decl.shots.clone() else {
        return Err(done(
            REFUSED,
            format!(
                "steward {verb}: {} declares no [shots]",
                testenv::foreign::DECL
            ),
        ));
    };
    Ok((decl, declared))
}

const RENDER_USAGE: &str =
    "usage: steward render <repo> spira/<item>@<tip> <url-path> --width <css-px>";

/// One URL path of an item's tip at one width, filed where `work issue-match` reads its renders:
/// `match.<item>.<page>-<width>`, a key no screen capture shares.
pub fn render(
    repo: &Path,
    run: &Path,
    reference: &str,
    args: &[String],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> Outcome {
    let (page, width) = match args {
        [page, flag, width] if flag == "--width" && page.starts_with('/') => {
            (page, width.parse::<u32>().ok().filter(|w| *w > 0))
        }
        _ => return done(REFUSED, RENDER_USAGE.to_string()),
    };
    let target = reference
        .split_once('@')
        .and_then(|(branch, at)| Some((branch.strip_prefix(BRANCH_PREFIX)?, branch, at)));
    let (Some((item, branch, at)), Some(width)) = (target, width) else {
        return done(REFUSED, RENDER_USAGE.to_string());
    };
    let tip = match tip_of(repo, at, "render") {
        Ok(t) => t,
        Err(out) => return out,
    };
    let (decl, declared) = match capture_path(repo, &tip, branch, "render") {
        Ok(d) => d,
        Err(out) => return out,
    };
    let key = format!("match.{item}.{}-{width}", shots::slug(page));
    let (rc, msg) = shots::capture_commit(
        repo,
        run,
        &key,
        &tip,
        &decl,
        &declared,
        std::slice::from_ref(page),
        &[width],
        rt,
        harness,
    );
    let file = shots::shot_dir(run, &key, &tip).join(format!("{}-{width}.png", shots::slug(page)));
    match rc {
        0 => done(0, file.display().to_string()),
        2 => done(CANNOT_TELL, msg),
        _ => done(CAPTURE_FAILED, msg),
    }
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
    let tip = match tip_of(repo, at, "look") {
        Ok(t) => t,
        Err(out) => return out,
    };
    let Some(brief_text) = shots::git(repo, &["show", &format!("{tip}:{BRIEF_PATH}")]) else {
        return done(
            REFUSED,
            format!("steward look: {branch} holds no {BRIEF_PATH}"),
        );
    };
    let (decl, declared) = match capture_path(repo, &tip, branch, "look") {
        Ok(d) => d,
        Err(out) => return out,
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
        &declared,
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
