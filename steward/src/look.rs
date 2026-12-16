//! `steward look`: named screens of an item's tip, or of any commit, captured through testenv's
//! capture path.

use crate::brief;
use crate::rule::{CANNOT_TELL, REFUSED};
use crate::{BRANCH_PREFIX, BRIEF_PATH};
use bead::issue::source::{self as linked, Link, Record};
use bead::shape::shape;
use std::path::{Path, PathBuf};
use testenv::foreign::{Decl, Shots};
use testenv::runtime::ContainerRuntime;
use testenv::shots::{self, Action, Step};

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

pub const RENDER_USAGE: &str =
    "usage: steward render <repo> spira/<item>@<tip> <url-path> --width <css-px> [--image <file>] [<step>]...\n<step>: --click <locator> | --hover <locator> | --scroll <locator> | --type <locator> <text>";

pub const SOURCE_USAGE: &str = "usage: steward render <repo> spira/<item>@<tip> --source <page-url> [--file <attached-html>] --width <css-px> --image <file> [<step>]...";

/// `args` without its step flags, and the steps they name in order; `None` when one lacks a value.
fn take_steps(args: &[String]) -> Option<(Vec<String>, Vec<Step>)> {
    let (mut rest, mut steps) = (Vec::new(), Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().filter(|v| !v.is_empty()).cloned();
        let (locator, action) = match arg.as_str() {
            "--click" => (value()?, Action::Click),
            "--hover" => (value()?, Action::Hover),
            "--scroll" => (value()?, Action::Scroll),
            "--type" => (value()?, Action::Type(value()?)),
            _ => {
                rest.push(arg.clone());
                continue;
            }
        };
        steps.push(Step { action, locator });
    }
    Some((rest, steps))
}

/// `name`, told apart from the same page's render after other steps or none.
fn stepped(name: String, steps: &[Step]) -> String {
    if steps.is_empty() {
        return name;
    }
    let listed: Vec<String> = steps.iter().map(Step::to_string).collect();
    let mut hasher = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&listed, &mut hasher);
    format!("{name}-s{:x}", std::hash::Hasher::finish(&hasher))
}

/// The capture that reproduces the image at `file` from a viewport `css_width` wide.
fn fit_of(file: &str, css_width: u32) -> Result<shots::Fit, Outcome> {
    let refuse = |why: String| done(REFUSED, format!("steward render: --image {file}: {why}"));
    let bytes = std::fs::read(file).map_err(|e| refuse(e.to_string()))?;
    match shape(&bytes) {
        Some(s) if s.width > 0 && s.height > 0 => Ok(shots::Fit {
            css_width,
            width: s.width,
            height: s.height,
        }),
        _ => Err(refuse("its pixel size cannot be read".into())),
    }
}

/// Removes a render that is not the image's size, so no verdict can cite it.
fn held_to_size(file: &Path, fit: &shots::Fit) -> Outcome {
    let taken = std::fs::read(file).ok().and_then(|b| shape(&b));
    if taken
        .as_ref()
        .is_some_and(|s| (s.width, s.height) == (fit.width, fit.height))
    {
        return done(0, file.display().to_string());
    }
    let taken = taken.map_or("unreadable".into(), |s| format!("{}x{}", s.width, s.height));
    let why = format!(
        "steward render: render is {taken}, the image is {}x{}",
        fit.width, fit.height
    );
    match std::fs::remove_file(file) {
        Ok(()) => done(CAPTURE_FAILED, why),
        Err(e) => done(
            CANNOT_TELL,
            format!("{why}; {} could not be removed: {e}", file.display()),
        ),
    }
}

/// One URL path of an item's tip at one width, filed where `work issue-match` reads its renders:
/// `match.<item>.<page>-<width>`, a key no screen capture shares. Against an image the viewport
/// takes the image's shape, and the key names it and the image's size.
pub fn render(
    repo: &Path,
    run: &Path,
    reference: &str,
    args: &[String],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> Outcome {
    let Some((args, steps)) = take_steps(args) else {
        return done(REFUSED, RENDER_USAGE.to_string());
    };
    if args.first().is_some_and(|a| a == "--source") {
        return render_source(repo, run, reference, &args[1..], &steps, rt, harness);
    }
    let (page, width, image) = match &args[..] {
        [page, flag, width, rest @ ..] if flag == "--width" && page.starts_with('/') => {
            let image = match rest {
                [] => None,
                [flag, file] if flag == "--image" => Some(file),
                _ => return done(REFUSED, RENDER_USAGE.to_string()),
            };
            (page, width.parse::<u32>().ok().filter(|w| *w > 0), image)
        }
        _ => return done(REFUSED, RENDER_USAGE.to_string()),
    };
    let target = reference
        .split_once('@')
        .and_then(|(branch, at)| Some((branch.strip_prefix(BRANCH_PREFIX)?, branch, at)));
    let (Some((item, branch, at)), Some(width)) = (target, width) else {
        return done(REFUSED, RENDER_USAGE.to_string());
    };
    let fit = match image.map(|file| fit_of(file, width)).transpose() {
        Ok(f) => f,
        Err(out) => return out,
    };
    let tip = match tip_of(repo, at, "render") {
        Ok(t) => t,
        Err(out) => return out,
    };
    let (decl, declared) = match capture_path(repo, &tip, branch, "render") {
        Ok(d) => d,
        Err(out) => return out,
    };
    let slug = shots::slug(page);
    let name = stepped(slug.clone(), &steps);
    let viewport = fit
        .as_ref()
        .map_or_else(|| width.to_string(), shots::Fit::viewport);
    let key = match &fit {
        Some(f) => format!("match.{item}.{name}-{viewport}.{}x{}", f.width, f.height),
        None => format!("match.{item}.{name}-{viewport}"),
    };
    let (rc, msg) = shots::capture_page(
        repo,
        run,
        &key,
        &tip,
        &decl,
        &declared,
        page,
        width,
        fit.as_ref(),
        &steps,
        rt,
        harness,
    );
    let dir = shots::shot_dir(run, &key, &tip);
    let file = dir.join(format!("{name}-{viewport}.png"));
    if rc == 0 && name != slug {
        let taken = dir.join(format!("{slug}-{viewport}.png"));
        if let Err(e) = std::fs::rename(&taken, &file) {
            return done(
                CANNOT_TELL,
                format!("steward render: {} was not kept: {e}", taken.display()),
            );
        }
    }
    match (rc, fit) {
        (0, Some(fit)) => held_to_size(&file, &fit),
        (0, None) => done(0, file.display().to_string()),
        (2, _) => done(CANNOT_TELL, msg),
        _ => done(CAPTURE_FAILED, msg),
    }
}

/// Where the source page is read from.
enum Taken<'a> {
    Commit { commit: String, path: String },
    Attached(&'a Path),
}

/// The commit and path of a linked page, from what the forge was last fetched to.
fn source_commit(repo: &Path, url: &str) -> Result<Taken<'static>, String> {
    let Some(Link::File {
        owner,
        repo: name,
        tail,
    }) = linked::link_of(url)
    else {
        return Err(format!(
            "{url} is no HTML page of a repository; an attached page takes --file"
        ));
    };
    let mut git = |args: &[&str]| testenv::util::git_bounded(repo, args);
    let remote = linked::remote_of(&mut git, &owner, &name)?;
    let at = linked::divide(&mut git, &remote, &tail)?;
    git(&["cat-file", "-e", &format!("{}:{}", at.commit, at.path)])
        .map_err(|_| format!("{} holds no {}", at.commit, at.path))?;
    Ok(Taken::Commit {
        commit: at.commit,
        path: at.path,
    })
}

/// A linked source page at the shape of an image, on the same capture as the tip's render, kept
/// under `source.<item>.…` with a record of what it is of.
fn render_source(
    repo: &Path,
    run: &Path,
    reference: &str,
    args: &[String],
    steps: &[Step],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> Outcome {
    let usage = || done(REFUSED, SOURCE_USAGE.to_string());
    let (url, file, width, image) = match args {
        [url, rest @ ..] => {
            let (file, rest) = match rest {
                [flag, file, rest @ ..] if flag == "--file" => (Some(file), rest),
                _ => (None, rest),
            };
            match rest {
                [w, width, i, image] if w == "--width" && i == "--image" => (
                    url,
                    file,
                    width.parse::<u32>().ok().filter(|w| *w > 0),
                    image,
                ),
                _ => return usage(),
            }
        }
        _ => return usage(),
    };
    let target = reference
        .split_once('@')
        .and_then(|(branch, at)| Some((branch.strip_prefix(BRANCH_PREFIX)?, branch, at)));
    let (Some((item, branch, at)), Some(width)) = (target, width) else {
        return usage();
    };
    let cannot = |why: String| done(CANNOT_TELL, format!("steward render: {url}: {why}"));
    let fit = match fit_of(image, width) {
        Ok(f) => f,
        Err(out) => return out,
    };
    if url.contains(char::is_whitespace) {
        return usage();
    }
    let query = url.find(['?', '#']).map_or("", |at| &url[at..]);
    let from = match (linked::link_of(url), file) {
        (Some(Link::Attached { .. }), Some(file)) => {
            // Only what `work issue-match show` downloaded: the pass must not write its own source.
            let downloads = run.join("issue-match").canonicalize();
            let held = Path::new(file).canonicalize();
            match (downloads, held) {
                (Ok(dir), Ok(held)) if held.starts_with(&dir) => Taken::Attached(Path::new(file)),
                _ => {
                    return done(
                        REFUSED,
                        format!("steward render: --file {file} is not a download of `work issue-match show`"),
                    )
                }
            }
        }
        (Some(Link::File { .. }), None) => match source_commit(repo, url) {
            Ok(from) => from,
            Err(e) => return cannot(e),
        },
        _ => return usage(),
    };
    let tip = match tip_of(repo, at, "render") {
        Ok(t) => t,
        Err(out) => return out,
    };
    let (decl, declared) = match capture_path(repo, &tip, branch, "render") {
        Ok(d) => d,
        Err(out) => return out,
    };
    let mut hasher = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(url, &mut hasher);
    let stem = url.rsplit('/').next().unwrap_or_default();
    let name = shots::slug(&format!(
        "{}-{:x}",
        stem.chars().take(80).collect::<String>(),
        std::hash::Hasher::finish(&hasher)
    ));
    let name = stepped(name, steps);
    let viewport = fit.viewport();
    // One place per image: two images of one size must not overwrite each other's record.
    let against = Path::new(image).file_stem().unwrap_or_default();
    let key = format!(
        "{}{item}.{name}-{viewport}.{}x{}.{}",
        linked::KEY_PREFIX,
        fit.width,
        fit.height,
        shots::slug(&against.to_string_lossy())
    );
    let scratch = run
        .join("shots-tree")
        .join(format!("{key}-page-{}", std::process::id()));
    let capture = |tree: &Path, path: &str| {
        let source = shots::SourcePage {
            tree,
            path: &format!("{}{query}", linked::encoded(path)),
        };
        shots::capture_source(
            repo, run, &key, &tip, &decl, &declared, &name, &source, &fit, steps, rt, harness,
        )
    };
    let (rc, msg, commit) = match &from {
        Taken::Commit { commit, path } => {
            match shots::with_worktree(repo, &scratch, commit, |tree| capture(tree, path)) {
                Ok((rc, msg)) => (rc, msg, commit.clone()),
                Err(e) => return cannot(e),
            }
        }
        Taken::Attached(file) => {
            let alone = std::fs::create_dir_all(&scratch)
                .and_then(|()| std::fs::copy(file, scratch.join("page.html")));
            let out = alone.map(|_| capture(&scratch, "page.html"));
            let _ = std::fs::remove_dir_all(&scratch);
            match out {
                Ok((rc, msg)) => (rc, msg, "attached".to_string()),
                Err(e) => return cannot(e.to_string()),
            }
        }
    };
    match rc {
        0 => {}
        2 => return cannot(msg),
        _ => return done(CAPTURE_FAILED, format!("steward render: {url}: {msg}")),
    }
    let dir = shots::shot_dir(run, &key, &tip);
    let shot = dir.join(format!("{name}-{viewport}.png"));
    let held = held_to_size(&shot, &fit);
    if held.code != 0 {
        return held;
    }
    let record = Record {
        url: url.clone(),
        commit,
        image: image.clone(),
        steps: steps.iter().map(Step::to_string).collect(),
    };
    if let Err(e) = std::fs::write(record_of(&shot), record.text()) {
        return cannot(format!("the render's source was not recorded: {e}"));
    }
    let unserved: String = std::fs::read_to_string(dir.join("unserved"))
        .unwrap_or_default()
        .lines()
        .map(|path| format!("\nnot held at its path by the source's tree: {path}"))
        .collect();
    done(0, format!("{}{unserved}", held.text))
}

/// The file beside a source render that says what it is of.
fn record_of(shot: &Path) -> PathBuf {
    let mut name = shot.as_os_str().to_owned();
    name.push(".");
    name.push(linked::RECORD_EXTENSION);
    name.into()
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
