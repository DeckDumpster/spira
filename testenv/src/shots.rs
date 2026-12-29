//! `testenv shots <repo> <path>... [--widths 390,1440x813] [--themes light,dark]` captures viewport PNGs of a tree's pages;
//! `testenv shots --batch <repo> <base> <head>` captures the pages a batch changed, before and after.
//!
//! The images are evidence for a reviewer, never a gate: nothing here opens or compares one.
//! The only failure is a capture that produced no file.

use spira_config::bounded::Counted as _;
use spira_config::scratch_tree;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::foreign::{self, read_declaration, Decl, Declaration, Shots};
use crate::runtime::{ContainerRuntime, RunRequest};
use crate::util::git_bounded;

pub const USAGE: &str =
    "usage: testenv shots <repo> <path>... [--widths 390,1440x813] [--themes light,dark]
       testenv shots --batch <repo> <base> <head>
  --widths  viewports, each W (900 high, <slug>-W.png) or WxH (<slug>-WxH.png)
  --themes  capture every page and viewport once per theme (<name>-<theme>.png); needs theme_key
            under [shots], the localStorage key the repository's pages keep their theme in";
pub const BEFORE: &str = "batch-before";
pub const AFTER: &str = "batch-after";
const RC_RED: i32 = 1;
const RC_FAULT: i32 = 2;
const DEFAULT_HEIGHT: u32 = 900;
const FRONTEND: &str = "frontend/";
const SHOTS_MOUNT: &str = system_paths::guest::SHOTS;
const SCRIPTS_MOUNT: &str = system_paths::guest::SPIRA_SHOTS;
const SOURCE_MOUNT: &str = system_paths::guest::SOURCE_PAGE;

/// Where the captures of `item` at `tip` are kept.
pub fn shot_dir(run: &Path, item: &str, tip: &str) -> PathBuf {
    run.join("shots").join(item).join(tip)
}

/// A page's filename stem: `/` is `index`, `/a/b?x=1` is `a_b_x_1`.
pub fn slug(path: &str) -> String {
    let s: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        "index".into()
    } else {
        s
    }
}

pub fn touches_frontend(changed: &str) -> bool {
    changed.lines().any(|l| l.starts_with(FRONTEND))
}

/// The pages a change under `frontend/` can alter: each changed `.html` file's own URL, or `/`
/// when only assets (styles, scripts) changed.
pub fn pages_for(changed: &str) -> Vec<String> {
    let mut pages: Vec<String> = changed
        .lines()
        .filter_map(|l| l.strip_prefix(FRONTEND))
        .filter(|p| p.ends_with(".html"))
        .map(|p| match p.strip_suffix("index.html") {
            Some(dir) => format!("/{dir}"),
            None => format!("/{p}"),
        })
        .collect();
    pages.sort();
    pages.dedup();
    if pages.is_empty() {
        pages.push("/".into());
    }
    pages
}

/// A capture at one image's shape: the viewport that fills it, scaled to its pixel size.
pub struct Fit {
    pub css_width: u32,
    pub width: u32,
    pub height: u32,
}

impl Fit {
    /// The capture script's `WxH` viewport entry: the image's height over its scale, rounded up.
    pub fn viewport(&self) -> String {
        let tall = (u64::from(self.height) * u64::from(self.css_width))
            .div_ceil(u64::from(self.width.max(1)));
        format!("{}x{tall}", self.css_width)
    }

    fn env(&self) -> Vec<(String, String)> {
        let scale = f64::from(self.width) / f64::from(self.css_width);
        vec![
            ("SHOTS_SCALE".into(), scale.to_string()),
            (
                "SHOTS_SIZE".into(),
                format!("{}x{}", self.width, self.height),
            ),
        ]
    }
}

/// [`capture_themed`] with no theme.
pub fn capture<W: std::fmt::Display>(
    run: &Path,
    bead: &str,
    tip: &str,
    pages: &[String],
    widths: &[W],
    capture: &dyn Fn(&Path) -> (i32, String),
) -> (i32, String) {
    capture_themed(run, bead, tip, pages, widths, &[], capture)
}

/// Clears the tip's directory, runs `capture` into it, and requires one non-empty file per page,
/// viewport and theme. A failure leaves no directory behind, so a partial capture can never satisfy the guard.
pub fn capture_themed<W: std::fmt::Display>(
    run: &Path,
    bead: &str,
    tip: &str,
    pages: &[String],
    viewports: &[W],
    themes: &[String],
    capture: &dyn Fn(&Path) -> (i32, String),
) -> (i32, String) {
    let dir = shot_dir(run, bead, tip);
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return (
            RC_FAULT,
            format!("shots: cannot create {}: {e}", dir.display()),
        );
    }
    let (rc, out) = capture(&dir);
    let themes: Vec<Option<&str>> = match themes {
        [] => vec![None],
        named => named.iter().map(|t| Some(t.as_str())).collect(),
    };
    let mut failed: Vec<String> = Vec::new();
    for p in pages {
        for v in viewports {
            let v = v.to_string();
            let px = if v.contains('x') { "" } else { "px" };
            for theme in &themes {
                let (file, within) = match theme {
                    Some(t) => (format!("{}-{v}-{t}.png", slug(p)), format!(" in {t}")),
                    None => (format!("{}-{v}.png", slug(p)), String::new()),
                };
                if !std::fs::metadata(dir.join(file))
                    .map(|m| m.is_file() && m.len() > 0)
                    .unwrap_or(false)
                {
                    failed.push(format!("{p} at {v}{px}{within}"));
                }
            }
        }
    }
    if rc != 0 || !failed.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
        let named = if failed.is_empty() {
            format!("capture exited {rc}")
        } else {
            format!("no image for {}", failed.join(", "))
        };
        return (RC_RED, format!("shots: {named}\n{out}"));
    }
    (
        0,
        format!(
            "shots: {} images in {}",
            pages.len() * viewports.len() * themes.len(),
            dir.display()
        ),
    )
}

pub fn git(repo: &Path, args: &[&str]) -> Option<String> {
    git_bounded(repo, args).ok()
}

pub(crate) fn changed_paths(repo: &Path, tip: &str, bases: &[&str]) -> Option<String> {
    let base = bases.iter().find(|b| {
        !b.is_empty()
            && git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{b}^{{commit}}"),
                ],
            )
            .is_some()
    })?;
    git(repo, &["diff", "--name-only", &format!("{base}...{tip}")])
}

/// [`parse_viewports`] for a caller that takes widths alone: an entry naming a height is refused.
pub fn parse_widths(v: &str) -> Option<Vec<u32>> {
    parse_viewports(v)?
        .into_iter()
        .map(|v| v.named_height.is_none().then_some(v.width))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    pub width: u32,
    named_height: Option<u32>,
}

impl Viewport {
    pub fn height(&self) -> u32 {
        self.named_height.unwrap_or(DEFAULT_HEIGHT)
    }
}

/// The capture script's viewport entry and the image's filename part: `W` or `WxH`, as named.
impl std::fmt::Display for Viewport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.named_height {
            Some(h) => write!(f, "{}x{h}", self.width),
            None => write!(f, "{}", self.width),
        }
    }
}

pub fn parse_viewports(v: &str) -> Option<Vec<Viewport>> {
    let positive = |x: &str| x.parse::<u32>().ok().filter(|n| *n > 0);
    v.split(',')
        .map(|x| {
            let (width, named_height) = match x.split_once('x') {
                Some((w, h)) => (w, Some(positive(h)?)),
                None => (x, None),
            };
            Some(Viewport {
                width: positive(width)?,
                named_height,
            })
        })
        .collect()
}

fn parse_themes(v: &str) -> Result<Vec<String>, String> {
    if v.is_empty() || v.starts_with("--") {
        return Err("shots: --themes needs at least one theme name".into());
    }
    let mut themes: Vec<String> = Vec::new();
    for name in v.split(',') {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || !name.chars().all(plain) {
            return Err(format!(
                "shots: theme name {name:?} must be lowercase ASCII letters, digits and -"
            ));
        }
        if !themes.iter().any(|t| t == name) {
            themes.push(name.to_string());
        }
    }
    Ok(themes)
}

/// A `testenv shots <repo> <path>...` call.
#[derive(Debug)]
pub struct Call {
    repo: String,
    pages: Vec<String>,
    viewports: Option<Vec<Viewport>>,
    themes: Vec<String>,
}

pub fn parse_call(args: &[String]) -> Result<Call, String> {
    let mut viewports = None;
    let mut themes = Vec::new();
    let mut pos: Vec<String> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().map_or("", String::as_str);
        match arg.as_str() {
            "--widths" => viewports = Some(parse_viewports(value()).ok_or(
                "shots: --widths needs a comma list of viewports, each W or WxH in positive pixels",
            )?),
            "--themes" => themes = parse_themes(value())?,
            _ => pos.push(arg.clone()),
        }
    }
    if pos.len() < 2 {
        return Err(USAGE.into());
    }
    let repo = pos.remove(0);
    if let Some(p) = pos
        .iter()
        .find(|p| !p.starts_with('/') || p.chars().any(char::is_whitespace))
    {
        return Err(format!(
            "shots: page {p:?} must be a path starting with / and holding no whitespace"
        ));
    }
    Ok(Call {
        repo,
        pages: pos,
        viewports,
        themes,
    })
}

/// Captures what `call` asks of `tree` at `tip`, as `decl` declares.
#[allow(clippy::too_many_arguments)]
pub fn shoot(
    call: &Call,
    decl: &Decl,
    tree: &Path,
    run: &Path,
    bead: &str,
    tip: &str,
    rt: Option<&dyn ContainerRuntime>,
    harness: Option<&Path>,
) -> (i32, String) {
    let Some(shots) = decl.shots.as_ref() else {
        return (
            RC_FAULT,
            format!("shots: {} declares no [shots]", foreign::DECL),
        );
    };
    let mut env = Vec::new();
    if !call.themes.is_empty() {
        let Some(key) = &shots.theme_key else {
            return (
                RC_FAULT,
                format!(
                    "shots: --themes needs theme_key under [shots] in {}",
                    foreign::DECL
                ),
            );
        };
        env.push(("SHOTS_THEME_KEY".to_string(), key.clone()));
        env.push(("SHOTS_THEMES".to_string(), call.themes.join(",")));
    }
    let (Some(rt), Some(harness)) = (rt, harness) else {
        return (
            RC_FAULT,
            "shots: cannot find the harness (SPIRA_TESTENV_HARNESS)".into(),
        );
    };
    let viewports: Vec<String> = match &call.viewports {
        Some(v) => v.iter().map(Viewport::to_string).collect(),
        None => as_viewports(&shots.widths),
    };
    let log = run.join("shots").join(bead).join(format!("{tip}.log"));
    let pages = &call.pages;
    capture_themed(run, bead, tip, pages, &viewports, &call.themes, &|out| {
        run_container(
            rt,
            decl,
            shots,
            tree,
            out,
            harness,
            pages,
            &viewports,
            &env,
            &[],
            &log,
        )
    })
}

/// `resolve` maps a repository name to its checkout and landing base.
pub fn main(
    args: &[String],
    run: &Path,
    resolve: &dyn Fn(&str) -> Option<(PathBuf, String)>,
    rt: Option<&dyn ContainerRuntime>,
    harness: Option<&Path>,
) -> i32 {
    let fault = |m: String| {
        eprintln!("{m}");
        RC_FAULT
    };
    if args.first().map(String::as_str) == Some("--batch") {
        let (Some(repo_arg), Some(base), Some(head)) = (args.get(1), args.get(2), args.get(3))
        else {
            return fault(USAGE.into());
        };
        let Some((repo, _)) = resolve(repo_arg) else {
            return fault(format!("shots: unknown repository {repo_arg}"));
        };
        let (rc, msg) = batch(&repo, run, base, head, rt, harness);
        if rc == 0 {
            println!("{msg}");
        } else {
            eprintln!("{msg}");
        }
        return rc;
    }

    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    let call = match parse_call(args) {
        Ok(c) => c,
        Err(e) => return fault(e),
    };
    let Ok(bead) = std::env::var("SPIRA_WORK_BEAD_ID") else {
        return fault("shots: SPIRA_WORK_BEAD_ID is not set; run from the bead's worktree".into());
    };
    let Some(_) = resolve(&call.repo) else {
        return fault(format!("shots: unknown repository {}", call.repo));
    };
    let tree = PathBuf::from(
        git(Path::new("."), &["rev-parse", "--show-toplevel"])
            .unwrap_or_default()
            .trim(),
    );
    if tree.as_os_str().is_empty() {
        return fault("shots: not inside a git worktree".into());
    }
    let Some(tip) = git(&tree, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()) else {
        return fault("shots: cannot read HEAD".into());
    };
    if git(&tree, &["status", "--porcelain"]).is_none_or(|s| !s.trim().is_empty()) {
        return fault("shots: the worktree has uncommitted changes; commit first so the images are of the tip you submit".into());
    }
    let decl_text = match std::fs::read_to_string(tree.join(foreign::DECL)) {
        Ok(t) => t,
        Err(e) => return fault(format!("shots: {}: {e}", foreign::DECL)),
    };
    let decl = match Decl::parse(&decl_text) {
        Ok(d) => d,
        Err(e) => return fault(format!("shots: {e}")),
    };
    let (rc, msg) = shoot(&call, &decl, &tree, run, &bead, &tip, rt, harness);
    if rc == 0 {
        println!("{msg}");
    } else {
        eprintln!("{msg}");
    }
    rc
}

fn worktree_add(repo: &Path, tree: &Path, sha: &str) -> Result<(), String> {
    let mut git = |args: &[&OsStr]| {
        // batch-job: a checkout takes as long as the tree is large
        let mut c = Command::new("git");
        c.arg("-C").arg(repo).args(args);
        scratch_tree::answer(c.counted().output())
    };
    scratch_tree::add(&mut git, &["-q", "--detach"], tree, sha)
}

fn worktree_remove(repo: &Path, tree: &Path) {
    // batch-job: removal takes as long as the tree is large
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(repo)
        .args(["worktree", "remove", "-f"])
        .arg(tree);
    let _ = c.counted().status();
}

fn batch(
    repo: &Path,
    run: &Path,
    base: &str,
    head: &str,
    rt: Option<&dyn ContainerRuntime>,
    harness: Option<&Path>,
) -> (i32, String) {
    let decl_text = match read_declaration(repo, head) {
        Declaration::Text(t) => t,
        Declaration::Absent => {
            return (0, "shots: its repository declares no shots capture".into())
        }
        Declaration::Unreadable { repo, why } => {
            let said = foreign::unreadable(head, &repo, &why);
            return (RC_FAULT, format!("shots: {said}"));
        }
    };
    let decl = match Decl::parse(&decl_text) {
        Ok(d) => d,
        Err(e) => return (RC_FAULT, format!("shots: {e}")),
    };
    let Some(shots) = decl.shots.as_ref() else {
        return (0, "shots: its repository declares no shots capture".into());
    };
    let Some(changed) = git(repo, &["diff", "--name-only", &format!("{base}...{head}")]) else {
        return (RC_FAULT, "shots: cannot tell what the batch changes".into());
    };
    if !touches_frontend(&changed) {
        return (
            0,
            format!("shots: the batch changes nothing under {FRONTEND}"),
        );
    }
    let (Some(rt), Some(harness)) = (rt, harness) else {
        return (
            RC_FAULT,
            "shots: cannot find the harness (SPIRA_TESTENV_HARNESS)".into(),
        );
    };
    let pages = pages_for(&changed);
    let mut lines = Vec::new();
    for (label, sha) in [(BEFORE, base), (AFTER, head)] {
        let (rc, msg) = capture_commit(
            repo,
            run,
            label,
            sha,
            &decl,
            shots,
            &pages,
            &shots.widths,
            rt,
            harness,
        );
        if rc != 0 {
            return (rc, format!("{label}: {msg}"));
        }
        lines.push(msg);
    }
    (0, lines.join("\n"))
}

/// `.spira/testenv.toml` as committed at `sha`: `Ok(None)` when the commit has none.
pub fn decl_at(repo: &Path, sha: &str) -> Result<Option<Decl>, String> {
    match read_declaration(repo, sha) {
        Declaration::Text(text) => Decl::parse(&text).map(Some),
        Declaration::Absent => Ok(None),
        Declaration::Unreadable { repo, why } => Err(foreign::unreadable(sha, &repo, &why)),
    }
}

/// Captures `pages` of the commit `sha`, checked out in a scratch worktree, into `run`'s store
/// under `bead` and `sha`.
#[allow(clippy::too_many_arguments)]
pub fn capture_commit(
    repo: &Path,
    run: &Path,
    bead: &str,
    sha: &str,
    decl: &Decl,
    shots: &Shots,
    pages: &[String],
    widths: &[u32],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> (i32, String) {
    let viewports = as_viewports(widths);
    capture_tree(
        repo,
        run,
        bead,
        sha,
        decl,
        shots,
        pages,
        &viewports,
        &[],
        None,
        rt,
        harness,
    )
}

/// One action on the one element a Playwright locator names, taken before a capture.
pub struct Step {
    pub action: Action,
    pub locator: String,
}

pub enum Action {
    Click,
    Hover,
    Scroll,
    Type(String),
}

impl Step {
    fn name(&self) -> &'static str {
        match self.action {
            Action::Click => "click",
            Action::Hover => "hover",
            Action::Scroll => "scroll",
            Action::Type(_) => "type",
        }
    }

    fn typed(&self) -> Option<&str> {
        match &self.action {
            Action::Type(text) => Some(text),
            _ => None,
        }
    }
}

/// The step on one line, as a render's record names it.
impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let locator = self.locator.replace(['\r', '\n'], " ");
        match self.typed() {
            Some(text) => write!(f, "{} {locator} {text:?}", self.name()),
            None => write!(f, "{} {locator}", self.name()),
        }
    }
}

fn step_env(steps: &[Step]) -> Option<(String, String)> {
    let listed: Vec<_> = steps
        .iter()
        .map(|s| serde_json::json!({"action": s.name(), "locator": s.locator, "text": s.typed()}))
        .collect();
    (!steps.is_empty()).then(|| {
        (
            "SHOTS_STEPS".into(),
            serde_json::Value::Array(listed).to_string(),
        )
    })
}

/// [`capture_commit`] of one page after `steps`, at `width` or, against an image, at `fit`; kept as
/// `<slug>-<viewport>.png`.
#[allow(clippy::too_many_arguments)]
pub fn capture_page(
    repo: &Path,
    run: &Path,
    bead: &str,
    sha: &str,
    decl: &Decl,
    shots: &Shots,
    page: &str,
    width: u32,
    fit: Option<&Fit>,
    steps: &[Step],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> (i32, String) {
    let viewport = fit.map_or_else(|| width.to_string(), Fit::viewport);
    let mut env = fit.map_or_else(Vec::new, Fit::env);
    env.extend(step_env(steps));
    capture_tree(
        repo,
        run,
        bead,
        sha,
        decl,
        shots,
        &[page.to_string()],
        &[viewport],
        &env,
        None,
        rt,
        harness,
    )
}

/// A linked source page to render: the tree holding it, and its path there as a URL writes it.
pub struct SourcePage<'a> {
    pub tree: &'a Path,
    pub path: &'a str,
}

/// [`capture_page`] at `fit` of a page of another tree, served by the capture script itself: the
/// repository's `[shots]` run over its tip supplies the same image, interpreter and browser.
/// Kept as `<name>-<viewport>.png`, where `name` is a slug.
#[allow(clippy::too_many_arguments)]
pub fn capture_source(
    repo: &Path,
    run: &Path,
    bead: &str,
    sha: &str,
    decl: &Decl,
    shots: &Shots,
    name: &str,
    source: &SourcePage,
    fit: &Fit,
    steps: &[Step],
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> (i32, String) {
    let mut env = fit.env();
    env.extend(step_env(steps));
    env.push(("SHOTS_SOURCE_DIR".into(), SOURCE_MOUNT.into()));
    env.push((
        "SHOTS_SOURCE_PAGE".into(),
        format!("{name}={}", source.path),
    ));
    capture_tree(
        repo,
        run,
        bead,
        sha,
        decl,
        shots,
        &[name.to_string()],
        &[fit.viewport()],
        &env,
        Some(source.tree),
        rt,
        harness,
    )
}

/// Runs `with` over a scratch worktree of `repo` at `sha`, removed afterwards whatever it says.
pub fn with_worktree<T>(
    repo: &Path,
    tree: &Path,
    sha: &str,
    with: impl FnOnce(&Path) -> T,
) -> Result<T, String> {
    let added = std::fs::create_dir_all(tree.parent().unwrap_or(tree))
        .map_err(|e| e.to_string())
        .and_then(|()| worktree_add(repo, tree, sha));
    let out = added.map(|()| with(tree));
    worktree_remove(repo, tree);
    let _ = std::fs::remove_dir_all(tree);
    out.map_err(|why| format!("shots: cannot check out {sha}: {why}"))
}

fn as_viewports(widths: &[u32]) -> Vec<String> {
    widths.iter().map(u32::to_string).collect()
}

#[allow(clippy::too_many_arguments)]
fn capture_tree(
    repo: &Path,
    run: &Path,
    bead: &str,
    sha: &str,
    decl: &Decl,
    shots: &Shots,
    pages: &[String],
    viewports: &[String],
    env: &[(String, String)],
    source: Option<&Path>,
    rt: &dyn ContainerRuntime,
    harness: &Path,
) -> (i32, String) {
    let tree = run
        .join("shots-tree")
        .join(format!("{bead}-{}", std::process::id()));
    let log = run.join("shots").join(bead).join(format!("{sha}.log"));
    // The product is asked for no page of its own when the capture is of a source.
    let served: &[String] = match source {
        Some(_) => &[],
        None => pages,
    };
    let mounts: Vec<(PathBuf, String)> = source
        .map(|s| (s.to_path_buf(), SOURCE_MOUNT.into()))
        .into_iter()
        .collect();
    let out = with_worktree(repo, &tree, sha, |tree| {
        let _ = std::fs::create_dir_all(log.parent().unwrap_or(run));
        capture(run, bead, sha, pages, viewports, &|out| {
            run_container(
                rt, decl, shots, tree, out, harness, served, viewports, env, &mounts, &log,
            )
        })
    });
    out.unwrap_or_else(|_| {
        (
            RC_FAULT,
            format!("shots: cannot check out {sha} for the {bead} capture"),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn run_container(
    rt: &dyn ContainerRuntime,
    decl: &Decl,
    shots: &Shots,
    tree: &Path,
    out: &Path,
    harness: &Path,
    pages: &[String],
    viewports: &[String],
    env: &[(String, String)],
    mounts: &[(PathBuf, String)],
    log: &Path,
) -> (i32, String) {
    let pairs: Vec<String> = pages.iter().map(|p| format!("{}={p}", slug(p))).collect();
    let mut req = RunRequest {
        name: format!(
            "testenv-shots-{}-{}",
            std::process::id(),
            slug(&tree.to_string_lossy())
        ),
        image: shots.image.clone().unwrap_or_else(|| decl.image.clone()),
        mount: tree.to_path_buf(),
        workdir: decl.workdir.clone(),
        env: vec![
            ("SHOTS_OUT".into(), SHOTS_MOUNT.into()),
            ("SHOTS_PAGES".into(), pairs.join(" ")),
            ("SHOTS_WIDTHS".into(), viewports.join(",")),
            ("SHOTS_HEIGHT".into(), DEFAULT_HEIGHT.to_string()),
            (
                "SHOTS_CAPTURE".into(),
                format!("{SCRIPTS_MOUNT}/shots-capture.mjs"),
            ),
        ],
        mounts: vec![
            (out.to_path_buf(), SHOTS_MOUNT.into()),
            (harness.join("spira").join("testenv"), SCRIPTS_MOUNT.into()),
        ],
        overlays: Vec::new(),
        argv: shots.argv.clone(),
        timeout: Some(Duration::from_secs(
            shots.timeout.or(decl.timeout).unwrap_or(600),
        )),
        deadline: None,
        output: log.to_path_buf(),
        ..RunRequest::default()
    };
    req.env.extend_from_slice(env);
    req.mounts.extend_from_slice(mounts);
    let o = rt.run_once(&req);
    rt.purge(&req.name);
    let tail: Vec<String> = std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .rev()
        .take(15)
        .map(String::from)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (o.rc, tail.join("\n"))
}

#[cfg(test)]
mod tests;
