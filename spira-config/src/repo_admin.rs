//! `repo add` and `repo check`: registering a repository with the harness, and proving every
//! piece of plumbing a bead for it needs. `add` is idempotent and writes only through the
//! config writers; `check` stops at the first missing piece and names it.

use crate::convert::{repo_sections, ConvertWarnings};
use crate::repos::{self, Registry};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub const DEPLOY_WORKFLOW: &str = ".github/workflows/deploy.yml";
const TESTENV_DECL: &str = ".spira/testenv.toml";
const HARNESS_IMAGE: &str = "spira/testenv/Containerfile";
const UNITS_DECL: &str = ".spira/units";
const TESTENV_TEMPLATE: &str = "# Placeholder entry point: replace argv with the repository's own checks.\nimage = \"docker.io/library/debian:stable-slim\"\ndefault = [\"unit\"]\n\n[tier.unit]\nargv = [\"true\"]\n";
const UNITS_TEMPLATE: &str =
    "# Globs of the systemd units this repository's own deploy installs, one per line.\n";
const SEED_SUBJECT: &str = "spira: seed .spira plumbing";
/// The bound on a fetch of a forge tip, here.
pub const FORGE_FETCH_SECS: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Local,
    Forge,
}

impl Queue {
    pub fn parse(s: &str) -> Option<Queue> {
        match s {
            "local" | "queue.local" => Some(Queue::Local),
            "forge" | "queue.forge" => Some(Queue::Forge),
            _ => None,
        }
    }

    fn mode(self) -> &'static str {
        match self {
            Queue::Local => "queue.local",
            Queue::Forge => "queue.forge",
        }
    }

    fn fallback_land_ref(self) -> &'static str {
        match self {
            Queue::Local => "local/main",
            Queue::Forge => "origin/main",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AddArgs {
    pub name: String,
    pub path: PathBuf,
    pub queue: Queue,
    pub remote: Option<String>,
    pub land_ref: Option<String>,
    pub format: String,
    pub gate: String,
    pub publish: Option<String>,
    pub publish_branch: Option<String>,
    pub publish_mode: Option<String>,
    pub existing_issues: Option<crate::ExistingIssues>,
}

/// The toml every verb writes (`[repo.<name>]`, `[publish.<name>]`), and the repo-map in force:
/// the toml writers regenerate it, so here it is only read.
#[derive(Debug, Clone)]
pub struct Targets {
    pub map: Option<PathBuf>,
    pub toml: Option<PathBuf>,
}

/// The layers a `:`-separated spec names, base first.
pub fn layers(spec: &Path) -> Vec<PathBuf> {
    spec.to_string_lossy()
        .split(':')
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

pub(crate) fn declares(file: &Path, table: &str, name: &str) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| t.parse::<toml::Value>().ok())
        .is_some_and(|v| v.get(table).and_then(|t| t.get(name)).is_some())
}

/// The one file of a `base:override` spec a write of `[<table>.<name>]` goes to: the last layer
/// declaring it, else the last layer, the one this installation owns.
pub(crate) fn write_layer(spec: &Path, table: &str, name: &str) -> PathBuf {
    let all = layers(spec);
    let declaring = all.iter().rev().find(|f| declares(f, table, name));
    declaring
        .or(all.last())
        .cloned()
        .unwrap_or_else(|| spec.to_path_buf())
}

/// A layer other than `target` sets `repo.<name>.<key>`, so unsetting it in `target` would
/// leave that value in force: an empty one has to be written out.
fn set_in_another_layer(spec: &Path, target: &Path, name: &str, key: &str) -> bool {
    layers(spec).iter().filter(|f| *f != target).any(|f| {
        std::fs::read_to_string(f)
            .ok()
            .and_then(|t| t.parse::<toml::Value>().ok())
            .is_some_and(|v| {
                v.get("repo")
                    .and_then(|t| t.get(name))
                    .and_then(|t| t.get(key))
                    .is_some()
            })
    })
}

fn git_command(secs: &str, repo: &Path, args: &[&str]) -> crate::bounded::Bounded {
    #[cfg(test)]
    tests::record_deadline(args, secs);
    let mut cmd = crate::bounded::bounded_for("git", secs);
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "user.name=spira", "-c", "user.email=spira@localhost"])
        .args(args);
    cmd
}

/// A failed git call. `unanswered` when it was killed or did not run: git then said nothing
/// about the repository, and whatever rests on it cannot be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError {
    why: String,
    unanswered: bool,
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl From<GitError> for String {
    fn from(e: GitError) -> String {
        e.why
    }
}

/// `secs` is the deadline the call ran under.
fn git_result(
    args: &[&str],
    secs: &str,
    out: std::io::Result<std::process::Output>,
) -> Result<String, GitError> {
    let out = out.map_err(|e| GitError {
        why: format!("git {}: {e}", args.join(" ")),
        unanswered: true,
    })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let code = out.status.code();
    let said = crate::bounded::failure_words(code, &out.stderr, secs);
    Err(GitError {
        why: format!("git {}: {said}", args.join(" ")),
        unanswered: !crate::bounded::answered(code),
    })
}

fn git(repo: &Path, args: &[&str]) -> Result<String, GitError> {
    let secs = crate::bounded::CALL_TIMEOUT_SECS;
    git_result(args, secs, git_command(secs, repo, args).output())
}

fn git_stdin(repo: &Path, args: &[&str], input: &str) -> Result<String, GitError> {
    let mut cmd = git_command(crate::bounded::CALL_TIMEOUT_SECS, repo, args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.spawn().and_then(|mut child| {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input.as_bytes())?;
        }
        child.wait_with_output()
    });
    git_result(args, crate::bounded::CALL_TIMEOUT_SECS, out)
}

fn git_indexed(repo: &Path, index: &Path, args: &[&str]) -> Result<String, GitError> {
    let mut cmd = git_command(crate::bounded::CALL_TIMEOUT_SECS, repo, args);
    cmd.env("GIT_INDEX_FILE", index);
    git_result(args, crate::bounded::CALL_TIMEOUT_SECS, cmd.output())
}

fn git_ok(repo: &Path, args: &[&str]) -> bool {
    git(repo, args).is_ok()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

const GATE_RETIRED: &str =
    "[repo.*] retired the gate key; the gate lives in the tree under test (gate.steps)";

const PUBLISH_FLAGS: &str =
    "--publish <remote>|none [--publish-branch <b>] [--publish-mode pr|push]";

/// Refuses every publish mistake before the checkout or the toml is touched, and
/// returns the `[publish.<name>]` keys that differ from what is stored.
fn preflight_publish(a: &AddArgs, t: &Targets) -> Result<Vec<(String, String)>, String> {
    let given = a.publish.is_some() || a.publish_branch.is_some() || a.publish_mode.is_some();
    if a.queue == Queue::Forge {
        return if given {
            Err("repo add: --publish, --publish-branch and --publish-mode go with --queue local; queue.forge deploys from the forge".to_string())
        } else {
            Ok(Vec::new())
        };
    }
    let Some(remote) = a.publish.as_deref().filter(|r| !r.is_empty()) else {
        return Err(format!(
            "repo add: --queue local needs the publish target: {PUBLISH_FLAGS}; `--publish none` registers a repository that publishes nowhere"
        ));
    };
    if remote == repos::NO_PUBLISH && (a.publish_branch.is_some() || a.publish_mode.is_some()) {
        return Err(
            "repo add: --publish-branch and --publish-mode need a remote, not --publish none"
                .to_string(),
        );
    }
    if let Some(m) = a.publish_mode.as_deref() {
        if !matches!(m, "pr" | "push") {
            return Err(format!("repo add: --publish-mode is pr or push, not {m:?}"));
        }
    }
    if a.publish_branch.as_deref() == Some("") {
        return Err("repo add: --publish-branch may not be empty".to_string());
    }
    if remote != repos::NO_PUBLISH {
        let exists =
            a.path.join(".git").exists() && git_ok(&a.path, &["remote", "get-url", remote]);
        if !exists && !(remote == "origin" && a.remote.is_some()) {
            return Err(format!(
                "repo add: --publish {remote}: the checkout at {} has no remote {remote}",
                a.path.display()
            ));
        }
    }
    if let Some(url) = &a.remote {
        if a.path.join(".git").exists() {
            if let Ok(have) = git(&a.path, &["remote", "get-url", "origin"]) {
                if &have != url {
                    return Err(format!("repo add: origin is already {have}, not {url}"));
                }
            }
        }
    }
    let toml = t
        .toml
        .as_ref()
        .ok_or("repo add: no spira.toml located to carry [publish.<name>]")?;
    let have = crate::load(toml)
        .ok()
        .and_then(|d| d.publish.get(&a.name).cloned());
    let mut want: Vec<(&str, String, Option<String>)> = vec![(
        "remote",
        remote.to_string(),
        have.as_ref().and_then(|p| p.remote.clone()),
    )];
    if let Some(b) = &a.publish_branch {
        want.push((
            "branch",
            b.clone(),
            have.as_ref().and_then(|p| p.branch.clone()),
        ));
    }
    if let Some(m) = &a.publish_mode {
        want.push((
            "mode",
            m.clone(),
            have.as_ref().and_then(|p| p.mode).map(|m| match m {
                crate::PublishMode::Pr => "pr".to_string(),
                crate::PublishMode::Push => "push".to_string(),
            }),
        ));
    }
    let mut pairs = Vec::new();
    for (key, value, stored) in want {
        match stored {
            Some(s) if s == value => {}
            Some(s) => {
                return Err(format!(
                    "repo add: {} is already registered differently in {}: [publish.{}] {key} = {s:?}, not {value:?}",
                    a.name,
                    toml.display(),
                    a.name
                ))
            }
            None => pairs.push((format!("publish.{}.{key}", a.name), value)),
        }
    }
    Ok(pairs)
}

pub fn add(a: &AddArgs, t: &Targets) -> Result<Vec<String>, String> {
    add_landing(a, t, &|_| Ok(Vec::new()))
}

/// [`add`], handing `land` the seed commit a queue.local registration made.
pub fn add_landing(
    a: &AddArgs,
    t: &Targets,
    land: &dyn Fn(&str) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    let mut did = Vec::new();
    if !valid_name(&a.name) {
        return Err(format!(
            "repo add: {:?} is not a repository name (letters, digits, - and _)",
            a.name
        ));
    }
    if !a.path.is_absolute() {
        return Err(format!(
            "repo add: --path {} must be absolute",
            a.path.display()
        ));
    }
    if !a.gate.is_empty() {
        return Err(format!("repo add: --gate: {GATE_RETIRED}"));
    }
    if a.format.contains('|') || a.format.contains('\n') {
        return Err("repo add: --format may not contain a pipe or newline".to_string());
    }
    if map_only(&a.name, t) {
        return Err(not_imported("add", &a.name, t));
    }
    let land_ref = a.land_ref.clone().unwrap_or_else(|| default_land_ref(a, t));
    if a.queue == Queue::Forge && repos::ref_remote(&land_ref, None).is_none() {
        return Err(format!(
            "repo add: queue.forge lands on a remote ref such as origin/main, not {land_ref}"
        ));
    }
    let branch = repos::ref_branch(&land_ref);
    let publish_pairs = preflight_publish(a, t)?;
    preflight_existing_issues(a, t)?;

    if !a.path.join(".git").exists() {
        std::fs::create_dir_all(&a.path).map_err(|e| format!("{}: {e}", a.path.display()))?;
        git(&a.path, &["init", "-q"])?;
        let head = if a.queue == Queue::Local {
            land_ref.as_str()
        } else {
            branch.as_str()
        };
        git(
            &a.path,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{head}")],
        )?;
        did.push(format!(
            "initialised git repository at {}",
            a.path.display()
        ));
    } else if !git_ok(&a.path, &["rev-parse", "--git-dir"]) {
        return Err(format!(
            "repo add: {} has a .git that git cannot read",
            a.path.display()
        ));
    }
    if !git_ok(&a.path, &["rev-parse", "--verify", "-q", "HEAD"]) {
        git(
            &a.path,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                &format!("spira: register {}", a.name),
            ],
        )?;
        did.push("made the first commit".to_string());
    }
    if let Some(url) = &a.remote {
        match git(&a.path, &["remote", "get-url", "origin"]) {
            Ok(have) if &have == url => {}
            Ok(have) => return Err(format!("repo add: origin is already {have}, not {url}")),
            Err(_) => {
                git(&a.path, &["remote", "add", "origin", url])?;
                did.push(format!("added remote origin {url}"));
            }
        }
    }
    if a.queue == Queue::Local && !git_ok(&a.path, &["rev-parse", "--verify", "-q", &land_ref]) {
        git(&a.path, &["branch", &land_ref, "HEAD"])?;
        did.push(format!("created landing ref {land_ref}"));
    }

    register(a, &land_ref, t, &mut did)?;

    if !publish_pairs.is_empty() {
        let toml = t.toml.as_ref().expect("preflight_publish required it");
        let pairs: Vec<(&str, &str)> = publish_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        crate::set_paths_in_file(
            &write_layer(toml, "publish", &a.name),
            &pairs,
            crate::writers::Writer::Operator,
        )?;
        for (k, v) in &publish_pairs {
            did.push(format!("wrote {k} = {v:?}"));
        }
        fetch_publish_target(a, t, &mut did)?;
    }

    if let Some(sha) = seed(a, &land_ref, &mut did)? {
        if a.queue == Queue::Local {
            match land(&sha) {
                Ok(more) => did.extend(more),
                Err(why) => did.push(format!("did not publish the seed commit {sha}: {why}")),
            }
        }
    }
    Ok(did)
}

/// A registered queue.local repository keeps its stored ref, so a rerun does not depend on what
/// is checked out by then.
fn default_land_ref(a: &AddArgs, t: &Targets) -> String {
    let fallback = || a.queue.fallback_land_ref().to_string();
    if a.queue != Queue::Local {
        return fallback();
    }
    let registered = t
        .toml
        .as_ref()
        .and_then(|f| crate::load(f).ok())
        .and_then(|d| row_of(&d, &a.name))
        .filter(|r| r.land == a.queue.mode() && !r.base.is_empty());
    if let Some(row) = registered {
        return row.base;
    }
    if !a.path.join(".git").exists() {
        return fallback();
    }
    match git(&a.path, &["symbolic-ref", "-q", "--short", "HEAD"]) {
        Ok(head) if head.starts_with("local/") => head,
        Ok(head) => format!("local/{head}"),
        Err(_) => fallback(),
    }
}

/// Fetches the publish target once. A failed fetch is reported and never fails the add.
fn fetch_publish_target(a: &AddArgs, t: &Targets, did: &mut Vec<String>) -> Result<(), String> {
    let Some(remote) = a.publish.as_deref().filter(|r| *r != repos::NO_PUBLISH) else {
        return Ok(());
    };
    let toml = t.toml.as_ref().expect("preflight_publish required it");
    let doc = crate::load(toml)?;
    let row =
        row_of(&doc, &a.name).ok_or_else(|| format!("repo add: {} is not registered", a.name))?;
    let reg = Registry::new(Some(&repos::row_line(&row)), &BTreeMap::new(), &a.path)
        .with_publish(doc.publish);
    let Some(branch) = a
        .publish_branch
        .clone()
        .or_else(|| repos::publish_forge(&reg, &a.name, &BTreeMap::new()).map(|(_, b)| b))
    else {
        return Ok(());
    };
    let args = ["fetch", "--quiet", remote, branch.as_str()];
    let why = match git_command(&FORGE_FETCH_SECS.to_string(), &a.path, &args).output() {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) => match String::from_utf8_lossy(&out.stderr).trim() {
            "" => out.status.to_string(),
            stderr => stderr.to_string(),
        },
        Err(e) => e.to_string(),
    };
    did.push(format!(
        "could not fetch {remote} {branch}: {why}; the backlog watcher reads {} BLIND until a fetch succeeds",
        a.name
    ));
    Ok(())
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new() -> Result<ScratchDir, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("spira-seed-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(ScratchDir(dir))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Commits the templates the landing ref lacks onto it through a private index, so what is
/// checked out has no say in where the commit goes.
fn seed(a: &AddArgs, land_ref: &str, did: &mut Vec<String>) -> Result<Option<String>, String> {
    let repo = a.path.as_path();
    let mut missing: Vec<(&str, &str)> = Vec::new();
    // A queue.forge landing ref is remote-tracking: its local branch takes the commit.
    let branch = match a.queue {
        Queue::Local => land_ref.to_string(),
        Queue::Forge => repos::ref_branch(land_ref),
    };
    let tip = format!("refs/heads/{branch}");
    for (rel, body) in [
        (TESTENV_DECL, TESTENV_TEMPLATE),
        (UNITS_DECL, UNITS_TEMPLATE),
    ] {
        if !in_tree(&git, repo, land_ref, rel)? && !in_tree(&git, repo, &tip, rel)? {
            missing.push((rel, body));
        }
    }
    if missing.is_empty() {
        return Ok(None);
    }
    let names = missing
        .iter()
        .map(|(rel, _)| *rel)
        .collect::<Vec<_>>()
        .join(", ");
    let Ok(old) = git(repo, &["rev-parse", "--verify", "-q", &tip]) else {
        did.push(format!(
            "did not seed {names}: there is no local branch {branch}"
        ));
        return Ok(None);
    };
    let scratch = ScratchDir::new()?;
    let index = scratch.0.join("index");
    git_indexed(repo, &index, &["read-tree", &old])?;
    for (rel, body) in &missing {
        let blob = git_stdin(repo, &["hash-object", "-w", "--stdin"], body)?;
        git_indexed(
            repo,
            &index,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{rel}"),
            ],
        )?;
    }
    let tree = git_indexed(repo, &index, &["write-tree"])?;
    let new = git(
        repo,
        &["commit-tree", &tree, "-p", &old, "-m", SEED_SUBJECT],
    )?;
    git(repo, &["update-ref", &tip, &new, &old])?;
    did.push(format!("seeded {names}"));
    did.push(format!("committed the seeded files on {branch}"));
    for tree in checkouts_of(repo, &tip)? {
        for (rel, _) in &missing {
            follow_head(&tree, rel)?;
        }
    }
    Ok(Some(new))
}

/// Every working tree, linked ones included, that has `full_ref` checked out.
fn checkouts_of(repo: &Path, full_ref: &str) -> Result<Vec<PathBuf>, String> {
    let listed = git(repo, &["worktree", "list", "--porcelain"])?;
    let branch = format!("branch {full_ref}");
    Ok(listed
        .split("\n\n")
        .filter(|entry| entry.lines().any(|l| l == branch))
        .filter_map(|entry| entry.lines().find_map(|l| l.strip_prefix("worktree ")))
        .map(PathBuf::from)
        .filter(|tree| tree.is_dir())
        .collect())
}

/// A tree with the seeded branch checked out would read the new file as a staged
/// deletion. A file already in the working tree is the user's and keeps its content.
fn follow_head(repo: &Path, rel: &str) -> Result<(), String> {
    if git_ok(repo, &["ls-files", "--error-unmatch", "--", rel]) {
        return Ok(());
    }
    if repo.join(rel).symlink_metadata().is_ok() {
        git(repo, &["reset", "-q", "HEAD", "--", rel])?;
    } else {
        git(repo, &["checkout", "-q", "HEAD", "--", rel])?;
    }
    Ok(())
}

fn register(a: &AddArgs, land_ref: &str, t: &Targets, did: &mut Vec<String>) -> Result<(), String> {
    let toml = t
        .toml
        .as_ref()
        .ok_or("repo add: no spira.toml located to carry [repo.<name>]")?;
    let choice = a.existing_issues.unwrap_or(crate::ExistingIssues::File);
    let doc = crate::load(toml).ok();
    let path_s = a.path.display().to_string();
    if let Some(have) = doc.as_ref().and_then(|d| row_of(d, &a.name)) {
        let same = have.path == path_s
            && have.land == a.queue.mode()
            && have.base == land_ref
            && have.format == a.format;
        if !same {
            return Err(format!(
                "repo add: {} is already registered differently in {} ({} | {} | {} | {})",
                a.name,
                toml.display(),
                have.path,
                have.land,
                have.base,
                have.format
            ));
        }
        if stored_existing_issues(&a.name, toml).is_none() {
            let key = format!("repo.{}.existing_issues", a.name);
            crate::set_paths_in_file(
                &write_layer(toml, "repo", &a.name),
                &[(&key, choice.as_str())],
                crate::writers::Writer::Operator,
            )?;
            did.push(existing_issues_line(choice));
        }
        return Ok(());
    }
    let n = &a.name;
    let mut table = serde_json::json!({"mode": a.queue.mode(), "path": path_s, "base": land_ref, "lanes": ["plan"], "existing_issues": choice.as_str()});
    if !a.format.is_empty() {
        table["format"] = serde_json::Value::String(a.format.clone());
    }
    crate::set_paths_in_file(
        &write_layer(toml, "repo", n),
        &[(&format!("repo.{n}"), &table.to_string())],
        crate::writers::Writer::Operator,
    )?;
    did.push(format!("wrote [repo.{n}] to {}", toml.display()));
    did.push(existing_issues_line(choice));
    Ok(())
}

fn row_of(doc: &crate::SpiraToml, name: &str) -> Option<repos::Row> {
    repos::rows_from_toml(doc)
        .into_iter()
        .find(|r| r.name == name)
}

fn map_rows(t: &Targets) -> Vec<repos::Row> {
    t.map
        .as_ref()
        .and_then(|m| std::fs::read_to_string(m).ok())
        .map(|text| repos::parse(&text))
        .unwrap_or_default()
}

fn in_toml(name: &str, t: &Targets) -> bool {
    t.toml
        .as_ref()
        .and_then(|f| crate::load(f).ok())
        .is_some_and(|d| d.repo.contains_key(name))
}

/// A row nothing has moved into `[repo.*]` yet: writing its table afresh would replace it.
fn map_only(name: &str, t: &Targets) -> bool {
    !in_toml(name, t) && map_rows(t).iter().any(|r| r.name == name)
}

fn not_imported(verb: &str, name: &str, t: &Targets) -> String {
    let map = t
        .map
        .as_ref()
        .map(|m| m.display().to_string())
        .unwrap_or_default();
    format!("repo {verb}: {name} is only a row in the repo-map {map}; move it into spira.toml with `spira-config repo import`")
}

/// The toml carrying `[repo.<name>]` and the table as a row; refuses an unregistered name.
pub(crate) fn registered_table<'a>(
    verb: &str,
    name: &str,
    t: &'a Targets,
) -> Result<(&'a PathBuf, repos::Row), String> {
    let toml = t
        .toml
        .as_ref()
        .ok_or_else(|| format!("repo {verb}: no spira.toml located to carry [repo.{name}]"))?;
    match row_of(&crate::load(toml)?, name) {
        Some(row) => Ok((toml, row)),
        None if map_only(name, t) => Err(not_imported(verb, name, t)),
        None => Err(format!(
            "repo {verb}: {name} is not registered in {}",
            toml.display()
        )),
    }
}

fn lanes_json(comma_list: &str) -> String {
    serde_json::json!(comma_list
        .split(',')
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>())
    .to_string()
}

/// Changes one field of `[repo.<name>]` and returns `(old, new)`. `queue` is the land mode and
/// `land` the landing ref (`base`).
pub fn set(name: &str, field: &str, value: &str, t: &Targets) -> Result<(String, String), String> {
    if let Some(key) = field.strip_prefix("publish-") {
        return set_publish(name, key, value, t);
    }
    if field == "gate" {
        return Err(format!("repo set: gate: {GATE_RETIRED}"));
    }
    let (toml, row) = registered_table("set", name, t)?;
    if field == "format" && (value.contains('|') || value.contains('\n')) {
        return Err("repo set: format may not contain a pipe or newline".to_string());
    }
    let (mut land, mut base) = (row.land.clone(), row.base.clone());
    let (old, key, stored) = match field {
        "path" => {
            if !Path::new(value).is_absolute() {
                return Err(format!("repo set: path {value} must be absolute"));
            }
            (row.path, "path", value.to_string())
        }
        "queue" => {
            let q = Queue::parse(value)
                .ok_or_else(|| format!("repo set: queue must be local or forge, not {value:?}"))?;
            if let Some(refusal) = crate::check_policy::read_in(toml, name)?
                .and_then(|p| crate::check_policy::refusal(name, q.mode(), &p))
            {
                return Err(format!("repo set: {refusal}"));
            }
            if !crate::gate_owned::read_in(toml, name)?.is_empty() {
                if let Some(refusal) = crate::gate_owned::refusal_for_mode(name, q.mode()) {
                    return Err(format!("repo set: {refusal}"));
                }
            }
            land = q.mode().to_string();
            (row.land, "mode", land.clone())
        }
        "land" => {
            base = value.to_string();
            (row.base, "base", base.clone())
        }
        "format" => (row.format, "format", value.to_string()),
        "existing-issues" => {
            let choice = crate::ExistingIssues::parse(value).ok_or_else(|| {
                format!("repo set: existing-issues is file or from-now, not {value:?}")
            })?;
            let old = stored_existing_issues(name, toml).map_or("", crate::ExistingIssues::as_str);
            (
                old.to_string(),
                "existing_issues",
                choice.as_str().to_string(),
            )
        }
        "lanes" => {
            let word = |l: &str| {
                !l.is_empty()
                    && l.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            };
            if !value.split(',').all(word) {
                return Err(format!(
                    "repo set: lanes must be a comma list of lane names, not {value:?}"
                ));
            }
            let held = std::fs::read_to_string(write_layer(toml, "repo", name))
                .ok()
                .and_then(|t| t.parse::<toml::Value>().ok())
                .and_then(|v| {
                    let lanes = v.get("repo")?.get(name)?.get("lanes")?.as_array()?.clone();
                    Some(
                        lanes
                            .iter()
                            .filter_map(|l| l.as_str())
                            .collect::<Vec<_>>()
                            .join(","),
                    )
                })
                .unwrap_or(row.lanes);
            (held, "lanes", lanes_json(value))
        }
        other => {
            return Err(format!(
            "repo set: unknown field {other:?} (path, queue, land, format, lanes, existing-issues)"
        ))
        }
    };
    if matches!(field, "queue" | "land")
        && land == Queue::Forge.mode()
        && repos::ref_remote(&base, None).is_none()
    {
        return Err(format!(
            "repo set: queue.forge lands on a remote ref such as origin/main, not {base}"
        ));
    }
    let path = format!("repo.{name}.{key}");
    let target = &write_layer(toml, "repo", name);
    if stored.is_empty() && !set_in_another_layer(toml, target, name, key) {
        crate::unset_paths_in_file(target, &[&path])?;
    } else {
        crate::set_paths_in_file(
            target,
            &[(&path, &stored)],
            crate::writers::Writer::Operator,
        )?;
    }
    Ok((old, value.to_string()))
}

/// Moves every repo-map row's path, mode, base, format and lanes into `[repo.<name>]`, keeping
/// the keys only the toml carries, then regenerates the map. Returns what changed.
pub fn import(t: &Targets) -> Result<Vec<String>, String> {
    let map = t
        .map
        .as_ref()
        .filter(|m| m.is_file())
        .ok_or("repo import: no repo-map is in force")?;
    let toml = t
        .toml
        .as_ref()
        .ok_or("repo import: no spira.toml located to import into")?;
    let text = std::fs::read_to_string(map).map_err(|e| format!("{}: {e}", map.display()))?;
    let rows = repos::parse(&text);
    let gated: Vec<&str> = rows
        .iter()
        .filter(|r| !r.gate.is_empty())
        .map(|r| r.name.as_str())
        .collect();
    if !gated.is_empty() {
        return Err(format!(
            "repo import: rows with a gate column in {}: {} — {GATE_RETIRED}; empty the column, then run `spira-config repo import` again",
            map.display(),
            gated.join(", ")
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    if let Some(r) = rows.iter().find(|r| !names.insert(r.name.as_str())) {
        return Err(format!(
            "repo import: {} has two rows for {}; keep one",
            map.display(),
            r.name
        ));
    }
    let mut warnings = ConvertWarnings::default();
    let sections = repo_sections(&text, &mut warnings)
        .map_err(|e| format!("repo import: {}", e.join("; ")))?;
    if let Some(r) = rows.iter().find(|r| !sections.contains_key(&r.name)) {
        return Err(format!(
            "repo import: cannot read the {} row: {}",
            r.name,
            warnings.0.join("; ")
        ));
    }
    let before = crate::load(toml)?;
    let target = layers(toml)
        .pop()
        .ok_or("repo import: no spira.toml located to import into")?;
    let (mut sets, mut unsets, mut did) = (Vec::new(), Vec::new(), Vec::new());
    for row in &rows {
        let n = &row.name;
        // An empty column means every lane to the lane check, as does an empty list rendered
        // back; only a mode word such as `self` has to be spelled out for the typed array.
        let lanes = if row.lanes.is_empty() {
            Vec::new()
        } else {
            sections[n].lanes.clone()
        };
        let have = row_of(&before, n);
        let mut doc = crate::SpiraToml::default();
        doc.repo.insert(
            n.clone(),
            crate::RepoSection {
                lanes,
                ..sections[n].clone()
            },
        );
        let want = row_of(&doc, n).expect("just inserted");
        let fields = [
            ("path", have.as_ref().map(|h| &h.path), &want.path),
            ("mode", have.as_ref().map(|h| &h.land), &want.land),
            ("base", have.as_ref().map(|h| &h.base), &want.base),
            ("format", have.as_ref().map(|h| &h.format), &want.format),
            ("lanes", have.as_ref().map(|h| &h.lanes), &want.lanes),
        ];
        let changed: Vec<&str> = fields
            .iter()
            .filter(|(_, h, w)| *h != Some(*w))
            .map(|f| f.0)
            .collect();
        if changed.is_empty() {
            continue;
        }
        did.push(format!("[repo.{n}]: {}", changed.join(", ")));
        if !declares(&target, "repo", n) {
            let mut table = serde_json::json!({"path": want.path, "mode": want.land, "lanes": serde_json::from_str::<serde_json::Value>(&lanes_json(&want.lanes)).expect("a JSON array")});
            for (key, value) in [("base", &want.base), ("format", &want.format)] {
                if !value.is_empty() || set_in_another_layer(toml, &target, n, key) {
                    table[key] = serde_json::Value::String(value.clone());
                }
            }
            sets.push((format!("repo.{n}"), table.to_string()));
            continue;
        }
        for (key, _, value) in fields.iter().filter(|f| changed.contains(&f.0)) {
            let path = format!("repo.{n}.{key}");
            match *key {
                "lanes" => sets.push((path, lanes_json(value))),
                _ if value.is_empty() && !set_in_another_layer(toml, &target, n, key) => {
                    unsets.push(path)
                }
                _ => sets.push((path, (*value).clone())),
            }
        }
    }
    if !did.is_empty() {
        let sets: Vec<(&str, &str)> = sets.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let unsets: Vec<&str> = unsets.iter().map(String::as_str).collect();
        crate::edit_paths_in_file(&target, &sets, &unsets, crate::writers::Writer::Operator)?;
    }
    repos::sync_map(&crate::load(toml)?, map)?;
    if std::fs::read_to_string(map).map_err(|e| format!("{}: {e}", map.display()))? != text {
        did.push(format!("regenerated {}", map.display()));
    }
    Ok(did)
}

fn registered_anywhere(name: &str, t: &Targets) -> bool {
    in_toml(name, t) || map_rows(t).iter().any(|r| r.name == name)
}

fn stored_publish(name: &str, t: &Targets) -> crate::PublishSection {
    t.toml
        .as_ref()
        .and_then(|f| crate::load(f).ok())
        .and_then(|d| d.publish.get(name).cloned())
        .unwrap_or_default()
}

fn mode_word(m: crate::PublishMode) -> &'static str {
    match m {
        crate::PublishMode::Pr => "pr",
        crate::PublishMode::Push => "push",
    }
}

/// `repo set <name> publish-remote|publish-branch|publish-mode`: `[publish.<name>]`, returning
/// `(old, new)` with an unset key as the empty string.
fn set_publish(
    name: &str,
    key: &str,
    value: &str,
    t: &Targets,
) -> Result<(String, String), String> {
    if !matches!(key, "remote" | "branch" | "mode") {
        return Err(format!(
            "repo set: unknown field \"publish-{key}\" (publish-remote, publish-branch, publish-mode)"
        ));
    }
    if !registered_anywhere(name, t) {
        return Err(format!("repo set: {name} is not registered"));
    }
    let toml = t
        .toml
        .as_ref()
        .ok_or("repo set: no spira.toml located to carry [publish.<name>]")?;
    if key == "remote" && value.is_empty() {
        return Err(format!(
            "repo set: publish-remote may not be empty; use {:?} for a repository that publishes nowhere",
            repos::NO_PUBLISH
        ));
    }
    if key == "mode" && !value.is_empty() && !matches!(value, "pr" | "push") {
        return Err(format!(
            "repo set: publish-mode is pr or push, not {value:?}"
        ));
    }
    let have = stored_publish(name, t);
    let old = match key {
        "remote" => have.remote,
        "branch" => have.branch,
        _ => have.mode.map(|m| mode_word(m).to_string()),
    }
    .unwrap_or_default();
    let path = format!("publish.{name}.{key}");
    let toml = &write_layer(toml, "publish", name);
    if value.is_empty() {
        crate::unset_paths_in_file(toml, &[&path])?;
    } else {
        crate::set_paths_in_file(toml, &[(&path, value)], crate::writers::Writer::Operator)?;
    }
    Ok((old, value.to_string()))
}

/// The line `repo add` prints for a repository intake will read that has no choice recorded.
pub fn existing_issues_notice(name: &str, t: &Targets) -> Option<String> {
    let doc = crate::load(t.toml.as_ref()?).ok()?;
    let section = doc.repo.get(name).filter(|r| r.existing_issues.is_none())?;
    let slug = crate::git_refs::forge_slug_of_checkout(Path::new(&section.path))?;
    Some(format!(
        "no existing-issues choice is recorded for {name} — intake waits on it before reading the open issues of {slug}; set it with `spira-config repo set {name} existing-issues <{}>`",
        crate::ExistingIssues::WORDS
    ))
}

fn existing_issues_line(choice: crate::ExistingIssues) -> String {
    let meaning = match choice {
        crate::ExistingIssues::File => "intake files the open issues it finds on its first read",
        crate::ExistingIssues::FromNow => {
            "intake records the open issues on its first read as seen and files none"
        }
    };
    format!("existing issues: {} — {meaning}", choice.as_str())
}

fn stored_existing_issues(name: &str, toml: &Path) -> Option<crate::ExistingIssues> {
    crate::load(toml).ok()?.repo.get(name)?.existing_issues
}

/// Refuses, before anything is touched, a choice that differs from the stored one.
fn preflight_existing_issues(a: &AddArgs, t: &Targets) -> Result<(), String> {
    let (Some(want), Some(toml)) = (a.existing_issues, t.toml.as_ref()) else {
        return Ok(());
    };
    match stored_existing_issues(&a.name, toml) {
        Some(have) if have != want => Err(format!(
            "repo add: {n} is already registered differently in {}: [repo.{n}] existing_issues = {:?}, not {:?}; change it with `spira-config repo set {n} existing-issues {}`",
            toml.display(),
            have.as_str(),
            want.as_str(),
            want.as_str(),
            n = a.name
        )),
        _ => Ok(()),
    }
}

/// The stored publish target of a registered repository as a JSON object; an unset key is `null`.
pub fn publish_target(name: &str, t: &Targets) -> Result<serde_json::Value, String> {
    if !registered_anywhere(name, t) {
        return Err(format!("repo publish: {name} is not registered"));
    }
    let p = stored_publish(name, t);
    Ok(serde_json::json!({
        "repo": name,
        "remote": p.remote,
        "branch": p.branch,
        "mode": p.mode.map(mode_word),
    }))
}

/// Removes `[repo.<name>]` and `[publish.<name>]` in one write, returning the row it removed.
pub fn rm(name: &str, t: &Targets) -> Result<String, String> {
    let (toml, row) = registered_table("rm", name, t)?;
    let mut holding: Vec<PathBuf> = layers(toml)
        .into_iter()
        .filter(|f| declares(f, "repo", name) || declares(f, "publish", name))
        .collect();
    // The removals the repo-map can refuse go first, so a refusal has written nothing.
    holding.sort_by_key(|f| !declares(f, "repo", name));
    for layer in &holding {
        crate::remove_named_tables_in_file(layer, &["repo", "publish"], name)?;
    }
    Ok(repos::row_line(&row))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub name: &'static str,
    pub detail: String,
    pub ok: bool,
    /// Not ok because git could not be asked, which says nothing of what is missing.
    pub untold: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Fail {
    Missing(String),
    Untold(String),
}

impl From<String> for Fail {
    fn from(why: String) -> Fail {
        Fail::Missing(why)
    }
}

impl From<GitError> for Fail {
    fn from(e: GitError) -> Fail {
        if e.unanswered {
            Fail::Untold(e.why)
        } else {
            Fail::Missing(e.why)
        }
    }
}

type Git<'a> = dyn Fn(&Path, &[&str]) -> Result<String, GitError> + 'a;

fn command_exists(cmd: &str) -> bool {
    let Some(word) = cmd.split_whitespace().next() else {
        return true;
    };
    if word.contains('/') {
        return Path::new(word).exists();
    }
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .any(|d| Path::new(d).join(word).is_file())
}

/// `Ok(None)` only when git itself answered that it has no such object.
fn answer(found: Result<String, GitError>) -> Result<Option<String>, GitError> {
    match found {
        Ok(out) => Ok(Some(out)),
        Err(e) if e.unanswered => Err(e),
        Err(_) => Ok(None),
    }
}

fn in_tree(git: &Git, repo: &Path, land_ref: &str, rel: &str) -> Result<bool, GitError> {
    Ok(answer(git(repo, &["cat-file", "-e", &format!("{land_ref}:{rel}")]))?.is_some())
}

fn publish_piece(
    git: &Git,
    reg: &Registry,
    name: &str,
    path: &Path,
    land: &str,
) -> Result<String, Fail> {
    if !reg.publish_declared(name) {
        return Err(Fail::Missing(format!("no [publish.{name}] block")));
    }
    if !repos::publishes_nowhere(reg, name, &BTreeMap::new()) {
        let p = reg.publish.get(name).cloned().unwrap_or_default();
        let mode = p.mode.map(mode_word).unwrap_or("pr");
        return Ok(format!(
            "[publish.{name}] remote = {:?}, branch = {:?}, mode = {mode}",
            p.remote.unwrap_or_default(),
            p.branch.unwrap_or_default()
        ));
    }
    if in_tree(git, path, land, DEPLOY_WORKFLOW)? {
        return Err(Fail::Missing(format!(
            "deploys from the forge ({DEPLOY_WORKFLOW} on {land}) but publishes nowhere ([publish.{name}] remote = \"none\") — set it with spira-config repo set {name} publish-remote <remote>"
        )));
    }
    Ok(format!(
        "[publish.{name}] remote = \"none\": publishes nowhere"
    ))
}

fn show(git: &Git, repo: &Path, land_ref: &str, rel: &str) -> Result<Option<String>, GitError> {
    answer(git(repo, &["show", &format!("{land_ref}:{rel}")]))
}

fn test_entry_piece(git: &Git, path: &Path, land: &str) -> Result<String, Fail> {
    if in_tree(git, path, land, TESTENV_DECL)? || in_tree(git, path, land, HARNESS_IMAGE)? {
        Ok(format!("test entry point on {land}"))
    } else {
        Err(Fail::Missing(format!(
            "{TESTENV_DECL} is not committed on {land}"
        )))
    }
}

fn units_piece(git: &Git, path: &Path, land: &str) -> Result<String, Fail> {
    Ok(if in_tree(git, path, land, UNITS_DECL)? {
        format!("{UNITS_DECL} on {land}")
    } else {
        "no units declared".to_string()
    })
}

fn landref_piece(found: Result<String, repos::LandrefError>) -> Result<String, Fail> {
    found.map_err(|e| {
        if e.unanswered {
            Fail::Untold(e.why)
        } else {
            Fail::Missing("the landing ref does not resolve".to_string())
        }
    })
}

fn owns_exit() -> String {
    format!(
        "; gate-owned paths are registered, and a change to one waits for a gate pass it cannot get — add a gate.steps file with a `step`, or a `ci_entry` and a tier to {TESTENV_DECL}, or clear them with `spira-config repo own rm <name>`"
    )
}

fn gate_detail(
    git: &Git,
    reg: &Registry,
    name: &str,
    path: &Path,
    land: &str,
) -> Result<String, Fail> {
    use crate::gate_source::{resolve, GateSource};
    match crate::check_policy::read(name) {
        Err(e) => {
            return Err(Fail::Missing(format!(
                "the registered check policy cannot be read: {e}"
            )))
        }
        Ok(Some(p)) => {
            return Ok(format!(
                "the operator's check policy {} ({} checks)",
                p.identity(),
                p.check.len()
            ))
        }
        Ok(None) => {}
    }
    let owned = crate::gate_owned::read(name)
        .map_err(|e| format!("the registered gate-owned paths cannot be read: {e}"))?;
    let declaration = show(git, path, land, TESTENV_DECL)?;
    let mode = reg.land(name);
    let column = reg.gate(name).unwrap_or_default();
    let source = resolve(
        in_tree(git, path, land, "gate.steps")?,
        declaration.as_deref(),
        in_tree(git, path, land, HARNESS_IMAGE)?,
        &mode,
        &column,
    )
    .map_err(|e| format!("{TESTENV_DECL} on {land} does not parse: {e}"))?;
    match source {
        GateSource::Steps => Ok(format!("gate.steps on {land}")),
        GateSource::Testenv { tiers, build_tier }
            if !owned.is_empty() && tiers.is_empty() && !build_tier =>
        {
            Err(Fail::Missing(format!(
                "certifies nothing: {TESTENV_DECL} on {land} declares no tier its gate would run{}",
                owns_exit()
            )))
        }
        GateSource::Testenv { tiers, build_tier } => Ok(format!(
            "testenv default tiers: {}{}",
            tiers.join(", "),
            if build_tier { ", build tier" } else { "" }
        )),
        GateSource::Column(c) if command_exists(&c) => Ok(c),
        GateSource::Column(c) => Err(Fail::Missing(format!("command not found: {c}"))),
        GateSource::Nothing { .. } if matches!(mode.as_str(), "queue" | "queue.forge") => {
            Ok("certifies nothing; the round's pull request CI judges".to_string())
        }
        GateSource::Nothing { .. } if mode == "pr" => {
            Ok("certifies nothing; the pull request's CI judges".to_string())
        }
        GateSource::Nothing { .. } => Err(Fail::Missing(format!(
            "certifies nothing: {land} has no gate.steps and no ci_entry in {TESTENV_DECL}{}",
            if owned.is_empty() {
                String::new()
            } else {
                owns_exit()
            }
        ))),
    }
}

/// Every piece of plumbing, in order, stopping after the first that is missing.
pub fn check(reg: &Registry, name: &str) -> Vec<Piece> {
    check_cutting_in(reg, name, &worktree_root)
}

fn check_cutting_in(
    reg: &Registry,
    name: &str,
    tree_root: &dyn Fn() -> Result<PathBuf, String>,
) -> Vec<Piece> {
    let probe =
        |root: &Path, repo: &Path, land: &str| probe_worktree_in(root, repo, land).map(|_| ());
    let asks = Asks {
        landref: &repos::run_git,
        probe: &probe,
        git: &git,
    };
    check_asking(reg, name, tree_root, &asks)
}

/// The git calls the pieces rest on.
struct Asks<'a> {
    landref: &'a repos::GitRun<'a>,
    probe: &'a dyn Fn(&Path, &Path, &str) -> Result<(), GitError>,
    git: &'a Git<'a>,
}

fn check_asking(
    reg: &Registry,
    name: &str,
    tree_root: &dyn Fn() -> Result<PathBuf, String>,
    asks: &Asks,
) -> Vec<Piece> {
    let git = asks.git;
    let mut out: Vec<Piece> = Vec::new();
    macro_rules! piece {
        ($n:expr, $r:expr) => {{
            let (ok, untold, detail): (bool, bool, String) = match $r.map_err(Fail::from) {
                Ok(d) => (true, false, d),
                Err(Fail::Missing(d)) => (false, false, d),
                Err(Fail::Untold(d)) => (false, true, d),
            };
            out.push(Piece {
                name: $n,
                detail,
                ok,
                untold,
            });
            if !ok {
                return out;
            }
        }};
    }
    piece!(
        "registered",
        if reg.names().iter().any(|n| n == name) {
            Ok("in the repo registry".to_string())
        } else {
            Err(format!("{name} is not in the repo registry"))
        }
    );
    let root = reg.root(name).unwrap_or_default();
    let path = PathBuf::from(&root);
    piece!(
        "path",
        if path.join(".git").exists() {
            Ok(root.clone())
        } else {
            Err(format!("{root:?} is not a git checkout"))
        }
    );
    let land = repos::landref_lookup(reg, name, asks.landref);
    piece!("landref", landref_piece(land.clone()));
    let land = land.expect("checked");
    piece!(
        "worktree",
        tree_root().map_err(Fail::Missing).and_then(|r| {
            (asks.probe)(&r, &path, &land)
                .map(|()| format!("cut from {land}"))
                .map_err(Fail::from)
        })
    );
    {
        let v = reg.format(name).unwrap_or_default();
        piece!(
            "format",
            if v.is_empty() {
                Ok::<_, String>("none declared".to_string())
            } else if command_exists(&v) {
                Ok(v)
            } else {
                Err(format!("command not found: {v}"))
            }
        );
    }
    piece!("gate", gate_detail(git, reg, name, &path, &land));
    piece!("test-entry", test_entry_piece(git, &path, &land));
    piece!("units", units_piece(git, &path, &land));
    let mode = reg.land(name);
    let remote = repos::ref_remote_told(&land, &root).map_err(Fail::Untold);
    match mode.as_str() {
        "queue.local" => {
            piece!(
                "queue-mode",
                remote.and_then(|r| match r {
                    None => Ok(format!("{land} is a local branch")),
                    Some(_) => Err(Fail::Missing(format!(
                        "queue.local needs a local landing ref, {land} is remote-tracking"
                    ))),
                })
            );
            piece!("publish", publish_piece(git, reg, name, &path, &land));
        }
        "queue" | "queue.forge" | "pr" => {
            let needs = if mode == "pr" { "pr" } else { "queue.forge" };
            piece!(
                "queue-mode",
                remote.and_then(|r| match r {
                    Some(_) => Ok(format!("{land} tracks a remote")),
                    None => Err(Fail::Missing(format!(
                        "{needs} needs a remote landing ref, {land} is local"
                    ))),
                })
            );
        }
        other => piece!(
            "queue-mode",
            Err(format!("land mode {other:?} has no queue to open"))
        ),
    }
    out
}

/// A detached worktree of a repository, removed when dropped.
pub struct Worktree {
    repo: PathBuf,
    dir: PathBuf,
}

impl Worktree {
    pub fn path(&self) -> PathBuf {
        self.dir.clone()
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let dir = self.dir.display().to_string();
        let _ = git(&self.repo, &["worktree", "unlock", &dir]);
        let _ = git(&self.repo, &["worktree", "remove", "--force", &dir]);
        let _ = git(&self.repo, &["worktree", "prune"]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const CHECK_PREFIX: &str = "repo-check-";

/// Where repo-check trees are cut: on the run disk, inside `hel reap-terminal`'s reach.
pub fn worktree_root() -> Result<PathBuf, String> {
    Ok(worktree_root_under(&crate::resolve::run_dir_for_process()?))
}

fn worktree_root_under(run: &Path) -> PathBuf {
    run.join("worktree")
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only probes for the pid; nothing is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    let probe = rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    probe && !is_dead_or_zombie(pid)
}

fn is_dead_or_zombie(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("{}/{pid}/stat", system_paths::PROC)) else {
        return false;
    };
    stat_state_is_gone(&stat)
}

fn stat_state_is_gone(stat: &str) -> bool {
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, r)| r.split_whitespace().next());
    matches!(state, Some("Z" | "X"))
}

/// A killed check leaves its registration locked, and `git worktree prune` skips a locked one.
fn unlock_registration(tree: &Path) {
    let Ok(pointer) = std::fs::read_to_string(tree.join(".git")) else {
        return;
    };
    if let Some(admin) = pointer.trim().strip_prefix("gitdir:") {
        let _ = std::fs::remove_file(Path::new(admin.trim()).join("locked"));
    }
}

fn check_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(CHECK_PREFIX)?;
    rest.split('-').next()?.parse().ok()
}

/// A cut killed before git wrote the tree's pointer leaves a locked registration that no tree
/// leads to and prune skips, and it can fail every later `worktree add`.
fn reap_dead_registrations(repo: &Path, pid_alive: &dyn Fn(u32) -> bool) {
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let Ok(common) = git(repo, &args) else {
        return;
    };
    let Ok(rd) = std::fs::read_dir(Path::new(&common).join("worktrees")) else {
        return;
    };
    for e in rd.flatten() {
        let Some(pid) = check_pid(&e.file_name().to_string_lossy()) else {
            continue;
        };
        if pid_alive(pid) {
            continue;
        }
        let path = e.path().display().to_string();
        match std::fs::remove_dir_all(e.path()) {
            Ok(()) => eprintln!("repo-check: unregistered {path} (pid {pid} gone)"),
            Err(err) => eprintln!("repo-check: cannot unregister {path}: {err}"),
        }
    }
}

/// Remove every `repo-check-<pid>-*` entry under `root` whose pid is gone; a name whose pid
/// does not parse is kept. Returns the number removed.
pub fn reap_dead_checks(root: &Path, pid_alive: &dyn Fn(u32) -> bool) -> usize {
    reap_dead_checks_reporting(root, pid_alive, &mut |line| eprintln!("{line}"))
}

fn reap_dead_checks_reporting(
    root: &Path,
    pid_alive: &dyn Fn(u32) -> bool,
    report: &mut dyn FnMut(String),
) -> usize {
    let Ok(rd) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.flatten() {
        let Some(pid) = check_pid(&e.file_name().to_string_lossy()) else {
            continue;
        };
        let path = e.path().display().to_string();
        if pid_alive(pid) {
            report(format!("repo-check: kept {path} (pid {pid} still running)"));
            continue;
        }
        unlock_registration(&e.path());
        match std::fs::remove_dir_all(e.path()) {
            Ok(()) => {
                report(format!("repo-check: reaped {path} (pid {pid} gone)"));
                n += 1;
            }
            Err(err) => report(format!("repo-check: cannot reap {path}: {err}")),
        }
    }
    n
}

/// A full checkout of `land`; `secs` is the deadline of the checkout alone.
pub fn cut_worktree(repo: &Path, land: &str, secs: &str) -> Result<Worktree, String> {
    Ok(cut_worktree_in(&worktree_root()?, repo, land, secs)?)
}

pub fn cut_worktree_in(
    root: &Path,
    repo: &Path,
    land: &str,
    secs: &str,
) -> Result<Worktree, GitError> {
    add_worktree_in(root, repo, land, &[], secs, &pid_alive)
}

/// [`cut_worktree_in`] writing no files: it proves git can add the worktree, at a cost that
/// does not grow with the tree.
pub fn probe_worktree_in(root: &Path, repo: &Path, land: &str) -> Result<Worktree, GitError> {
    let secs = crate::bounded::CALL_TIMEOUT_SECS;
    add_worktree_in(root, repo, land, &["--no-checkout"], secs, &pid_alive)
}

fn cut_failed(land: &str, e: GitError) -> GitError {
    GitError {
        why: format!("cannot cut a worktree from {land}: {e}"),
        ..e
    }
}

fn add_worktree_in(
    root: &Path,
    repo: &Path,
    land: &str,
    flags: &[&str],
    secs: &str,
    pid_alive: &dyn Fn(u32) -> bool,
) -> Result<Worktree, GitError> {
    std::fs::create_dir_all(root).map_err(|e| GitError {
        why: format!("{}: {e}", root.display()),
        unanswered: false,
    })?;
    reap_dead_checks(root, pid_alive);
    reap_dead_registrations(repo, pid_alive);
    let _ = git(repo, &["worktree", "prune"]);
    let dir = root.join(format!(
        "{CHECK_PREFIX}{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let guard = Worktree {
        repo: repo.to_path_buf(),
        dir,
    };
    let dir = guard.dir.display().to_string();
    let add = [&["worktree", "add", "-q", "--detach"], flags, &[&dir, land]].concat();
    git_result(&add, secs, git_command(secs, repo, &add).output())
        .map_err(|e| cut_failed(land, e))?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fx {
        _d: testkit::TempDir,
        map: PathBuf,
        toml: PathBuf,
    }

    fn fx() -> Fx {
        let d = testkit::TempDir::new("repo-admin");
        let map = d.path().join("repo-map");
        let toml = d.path().join("spira.toml");
        std::fs::write(&map, "# rows\n").unwrap();
        std::fs::write(
            &toml,
            format!("[spira]\nrepo_map = \"{}\"\n", map.display()),
        )
        .unwrap();
        Fx { map, toml, _d: d }
    }

    fn reg(f: &Fx) -> Registry {
        let text = std::fs::read_to_string(&f.map).unwrap();
        let publish = crate::load(&f.toml).map(|d| d.publish).unwrap_or_default();
        Registry::new(Some(&text), &BTreeMap::new(), Path::new("nonexistent")).with_publish(publish)
    }

    fn first_failure(f: &Fx) -> Option<&'static str> {
        check_cutting_in(&reg(f), "fixture", &|| Ok(f._d.path().join("wt")))
            .into_iter()
            .find(|p| !p.ok)
            .map(|p| p.name)
    }

    #[test_id(tbxhk5u)]
    #[test]
    fn the_gate_source_of_a_repository_with_a_policy_is_the_policy_and_needs_no_declaration() {
        let f = fx();
        let table = serde_json::json!({"path": fx_checkout(&f), "mode": "push", "base": "local/main", "lanes": ["plan"]});
        crate::set_paths_in_file(
            &f.toml,
            &[("repo.fixture", &table.to_string())],
            crate::writers::Writer::Program,
        )
        .unwrap();
        let policy = "[[check]]\nname = \"lint\"\nargv = [\"x\"]\nimage = \"i\"\n";
        crate::repo_policy::set("fixture", "home", policy, &both(&f)).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(f.toml.to_str().unwrap()))]);
        let detail = gate_detail(&git, &reg(&f), "fixture", f._d.path(), "local/main").unwrap();
        assert!(detail.contains("the operator's check policy"), "{detail}");
    }

    #[test_id(th4p0zk)]
    #[test]
    fn a_repository_with_gate_owned_paths_and_no_gate_of_its_own_fails_the_gate_piece_saying_how_to_give_it_one(
    ) {
        let f = fx();
        let t = registered(&f);
        let _env = testkit::env(&[("SPIRA_TOML", Some(f.toml.to_str().unwrap()))]);
        let nothing =
            |f: &Fx| match gate_detail(&git, &reg(f), "fixture", f._d.path(), "local/main") {
                Err(Fail::Missing(e)) => e,
                other => panic!("{other:?}"),
            };
        let bare = nothing(&f);
        assert!(!bare.contains("gate-owned"), "{bare}");
        crate::repo_own::set("fixture", &["ci/checks.toml".to_string()], &t).unwrap();
        let e = nothing(&f);
        assert!(
            e.contains("gate-owned") && e.contains("gate.steps") && e.contains("ci_entry"),
            "{e}"
        );
        crate::repo_own::rm("fixture", &t).unwrap();
        assert!(!nothing(&f).contains("gate-owned"));
    }

    fn ended(code: i32, stderr: &str) -> std::io::Result<std::process::Output> {
        use std::os::unix::process::ExitStatusExt;
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        })
    }

    fn said(code: i32, stderr: &str) -> String {
        let args = ["worktree", "add", "d", "main"];
        git_result(&args, "7", ended(code, stderr))
            .unwrap_err()
            .to_string()
    }

    #[test_id(tuo5c5p)]
    #[test]
    fn a_silent_git_failure_says_how_it_ended_under_the_deadline_it_ran_with() {
        assert_eq!(
            said(124, ""),
            "git worktree add d main: was killed at its 7s deadline"
        );
        assert_eq!(
            said(137, ""),
            "git worktree add d main: was killed by signal 9"
        );
        assert_eq!(
            said(3, "\n"),
            "git worktree add d main: exited 3 with no message"
        );
    }

    #[test_id(tqnkz3d)]
    #[test]
    fn a_git_failure_with_stderr_reads_as_git_wrote_it() {
        for code in [128, 124] {
            assert_eq!(
                said(code, "fatal: x\n"),
                "git worktree add d main: fatal: x"
            );
        }
    }

    fn lookups(code: i32) -> impl Fn(&Path, &[&str]) -> Result<String, GitError> {
        move |_, args| git_result(args, "5", ended(code, ""))
    }

    #[test_id(t86ak1l)]
    #[test]
    fn a_killed_file_lookup_cannot_tell_any_piece_that_rests_on_it() {
        let (git, repo) = (lookups(124), Path::new("nonexistent"));
        let why = "git cat-file -e main:.spira/testenv.toml: was killed at its 5s deadline";
        assert_eq!(
            test_entry_piece(&git, repo, "main"),
            Err(Fail::Untold(why.into()))
        );
        assert!(matches!(
            units_piece(&git, repo, "main"),
            Err(Fail::Untold(_))
        ));
        assert!(matches!(show(&git, repo, "main", "f"), Err(e) if e.unanswered));
        let f = fx();
        let t = registered(&f);
        set("fixture", "publish-remote", "none", &t).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(f.toml.to_str().unwrap()))]);
        assert!(matches!(
            publish_piece(&git, &reg(&f), "fixture", repo, "main"),
            Err(Fail::Untold(_))
        ));
        assert!(matches!(
            gate_detail(&git, &reg(&f), "fixture", repo, "main"),
            Err(Fail::Untold(_))
        ));
    }

    #[test_id(tlqdp86)]
    #[test]
    fn a_file_git_says_it_lacks_is_still_missing() {
        let (git, repo) = (lookups(128), Path::new("nonexistent"));
        assert_eq!(
            test_entry_piece(&git, repo, "main"),
            Err(Fail::Missing(
                ".spira/testenv.toml is not committed on main".into()
            ))
        );
        assert_eq!(
            units_piece(&git, repo, "main"),
            Ok("no units declared".into())
        );
    }

    #[test_id(tdfmnvo)]
    #[test]
    fn a_killed_call_under_check_marks_its_piece_could_not_tell() {
        let f = fx();
        let checkout = f._d.path().join("fx");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        std::fs::write(
            &f.map,
            format!(
                "fixture | {} | queue.local | local/main | | | plan\n",
                checkout.display()
            ),
        )
        .unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(f.toml.to_str().unwrap()))]);
        let last = |probe: i32, lookup: i32| {
            let probe = move |_: &Path, _: &Path, land: &str| {
                let found = git_result(&["worktree", "add"], "5", ended(probe, ""));
                found.map(|_| ()).map_err(|e| cut_failed(land, e))
            };
            let git = lookups(lookup);
            let asks = Asks {
                landref: &|_, _, _| ended(0, ""),
                probe: &probe,
                git: &git,
            };
            let root = || Ok(f._d.path().join("wt"));
            check_asking(&reg(&f), "fixture", &root, &asks)
                .pop()
                .unwrap()
        };
        let cut = last(124, 0);
        assert_eq!(
            (cut.name, cut.untold, cut.detail.as_str()),
            (
                "worktree",
                true,
                "cannot cut a worktree from local/main: git worktree add: was killed at its 5s deadline"
            )
        );
        let file = last(0, 137);
        assert_eq!((file.name, file.ok, file.untold), ("gate", false, true));
        let refused = last(128, 0);
        assert_eq!(
            (refused.name, refused.ok, refused.untold),
            ("worktree", false, false)
        );
    }

    #[test_id(t0zqcqa)]
    #[test]
    fn a_killed_landing_ref_lookup_cannot_tell_and_a_missing_ref_does_not_resolve() {
        let d = testkit::TempDir::new("landref-killed");
        std::fs::create_dir(d.path().join(".git")).unwrap();
        let row = format!(
            "fixture | {} | queue.local | local/main | | | plan\n",
            d.path().display()
        );
        let reg = Registry::new(Some(&row), &BTreeMap::new(), Path::new("nonexistent"));
        let asked = |code: i32| {
            landref_piece(repos::landref_lookup(&reg, "fixture", &move |_, _, _| {
                ended(code, "")
            }))
        };
        assert_eq!(
            asked(124),
            Err(Fail::Untold(
                "tried local/main: was killed at its 5s deadline".into()
            ))
        );
        assert_eq!(
            asked(1),
            Err(Fail::Missing("the landing ref does not resolve".into()))
        );
        let refused = repos::landref_lookup(&reg, "fixture", &|_, _, _| ended(1, ""));
        assert_eq!(
            refused.unwrap_err().why,
            repos::missing_ref_reason("local/main")
        );
    }

    #[test_id(txwf3lf)]
    #[test]
    fn unregistered_is_named_first() {
        let f = fx();
        assert_eq!(first_failure(&f), Some("registered"));
    }

    fn fx_checkout(f: &Fx) -> String {
        f._d.path().join("fx").display().to_string()
    }

    fn registered(f: &Fx) -> Targets {
        std::fs::write(&f.map, "# rows\n").unwrap();
        let table = serde_json::json!({"path": fx_checkout(f), "mode": "queue.local", "base": "local/main", "format": "fmt", "lanes": ["plan"]});
        crate::set_paths_in_file(
            &f.toml,
            &[("repo.fixture", &table.to_string())],
            crate::writers::Writer::Program,
        )
        .unwrap();
        both(f)
    }

    fn files(f: &Fx) -> (String, String) {
        (
            std::fs::read_to_string(&f.map).unwrap(),
            std::fs::read_to_string(&f.toml).unwrap(),
        )
    }

    #[test_id(t9l3gza)]
    #[test]
    fn repo_set_is_the_operators_write_and_repo_rm_leaves_no_record() {
        use crate::writers::{read, Writer};
        let f = fx();
        let t = registered(&f);
        set("fixture", "lanes", "plan,incident", &t).unwrap();
        set("fixture", "publish-mode", "pr", &t).unwrap();
        let by = read(&f.toml).unwrap();
        assert_eq!(by.get("repo.fixture.lanes"), Some(&Writer::Operator));
        assert_eq!(by.get("publish.fixture.mode"), Some(&Writer::Operator));
        assert_eq!(by.get("repo.fixture.path"), Some(&Writer::Program));

        rm("fixture", &t).unwrap();

        assert_eq!(read(&f.toml).unwrap(), Default::default());
    }

    #[test_id(t3o7xn2)]
    #[test]
    fn set_lanes_reports_what_the_toml_held_and_removes_an_unknown_lane() {
        let f = fx();
        let t = registered(&f);
        let text = std::fs::read_to_string(&f.toml).unwrap();
        std::fs::write(
            &f.toml,
            text.replace("lanes = [\"plan\"]", "lanes = [\"plan\", \"nosuch\"]"),
        )
        .unwrap();
        let (old, new) = set("fixture", "lanes", "plan", &t).unwrap();
        assert_eq!((old.as_str(), new.as_str()), ("plan,nosuch", "plan"));
        assert!(!std::fs::read_to_string(&f.toml).unwrap().contains("nosuch"));
    }

    #[test_id(tjos2d4)]
    #[test]
    fn set_writes_the_table_reports_old_and_new_and_regenerates_the_map() {
        let f = fx();
        let t = registered(&f);
        let (old, new) = set("fixture", "lanes", "plan,incident", &t).unwrap();
        assert_eq!((old.as_str(), new.as_str()), ("plan", "plan,incident"));
        assert_eq!(
            crate::load(&f.toml).unwrap().repo["fixture"].lanes,
            [crate::Lane::Plan, crate::Lane::Incident]
        );
        assert_eq!(
            reg(&f).field("fixture", repos::Column::Lanes).as_deref(),
            Some("plan,incident")
        );
        assert_eq!(set("fixture", "format", "", &t).unwrap().0, "fmt");
        assert_eq!(crate::load(&f.toml).unwrap().repo["fixture"].format, None);
        assert_eq!(reg(&f).format("fixture").as_deref(), Some(""));
        assert_eq!(reg(&f).root("fixture"), Some(fx_checkout(&f)));
    }

    #[test_id(tgrkhb8)]
    #[test]
    fn set_and_add_refuse_the_retired_gate_key() {
        let f = fx();
        let t = registered(&f);
        let before = files(&f);
        let e = set("fixture", "gate", "", &t).unwrap_err();
        assert!(e.contains("[repo.*] retired the gate key"), "{e}");
        let mut a = add_args(f._d.path(), Some("none"));
        a.name = "gated".into();
        a.gate = "bash gate.sh".into();
        let e = add(&a, &t).unwrap_err();
        assert!(e.contains("[repo.*] retired the gate key"), "{e}");
        assert_eq!(files(&f), before);
    }

    #[test_id(t7d1mba)]
    #[test]
    fn set_refuses_an_unknown_field_and_leaves_the_map_alone() {
        let f = fx();
        let t = registered(&f);
        let before = files(&f);
        let e = set("fixture", "colour", "red", &t).unwrap_err();
        assert!(e.contains("unknown field"), "{e}");
        assert_eq!(files(&f), before);
    }

    #[test_id(tvm5znw)]
    #[test]
    fn set_refuses_an_unregistered_name_and_bad_values() {
        let f = fx();
        let t = registered(&f);
        assert!(set("nope", "format", "", &t)
            .unwrap_err()
            .contains("not registered"));
        assert!(set("fixture", "path", "rel", &t).is_err());
        assert!(set("fixture", "format", "a|b", &t).is_err());
        assert!(set("fixture", "queue", "sideways", &t).is_err());
        assert!(set("fixture", "lanes", "plan,b@d", &t).is_err());
        assert!(set("fixture", "lanes", "plan,nosuch", &t).is_err());
        set("fixture", "land", "main", &t).unwrap();
        assert!(set("fixture", "queue", "forge", &t).is_err());
    }

    #[test_id(tjtfv8m)]
    #[test]
    fn a_repository_that_is_only_a_map_row_is_sent_to_import() {
        let f = fx();
        std::fs::write(
            &f.map,
            "fixture | /srv/fx | queue.local | local/main | | | plan\n",
        )
        .unwrap();
        let t = both(&f);
        let before = files(&f);
        let repo = local_checkout(f._d.path(), false);
        for e in [
            set("fixture", "lanes", "plan", &t).unwrap_err(),
            rm("fixture", &t).unwrap_err(),
            add(&add_args(&repo, Some("none")), &t).unwrap_err(),
        ] {
            assert!(e.contains("spira-config repo import"), "{e}");
        }
        assert_eq!(files(&f), before);
    }

    fn gated_fx(land: &str, column: &str, files: &[(&str, &str)]) -> (Fx, PathBuf) {
        let f = fx();
        let repo = f._d.path().join("gated");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "local/main"]).unwrap();
        for (rel, body) in files {
            let p = repo.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "c"]).unwrap();
        std::fs::write(
            &f.map,
            format!(
                "# rows\nfixture | {} | {land} | local/main | | {column} | plan\n",
                repo.display()
            ),
        )
        .unwrap();
        (f, repo)
    }

    fn piece(f: &Fx, name: &str) -> Piece {
        {
            let all = check_cutting_in(&reg(f), "fixture", &|| Ok(f._d.path().join("wt")));
            all.iter()
                .find(|p| p.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{all:?}"))
        }
    }

    const DECL_OK: &str =
        "ci_entry = \"bash gate.sh\"\ndefault = [\"gate\"]\n[tier.gate]\nargv = [\"true\"]\n";
    const DECL_NO_ENTRY: &str = "default = [\"gate\"]\n[tier.gate]\nargv = [\"true\"]\n";

    #[test_id(tpg1a01)]
    #[test]
    fn a_queue_local_declaration_with_a_ci_entry_names_its_default_tiers_as_the_gate() {
        let (f, _) = gated_fx("queue.local", "", &[(".spira/testenv.toml", DECL_OK)]);
        let g = piece(&f, "gate");
        assert!(g.ok, "{g:?}");
        assert_eq!(g.detail, "testenv default tiers: gate");
    }

    #[test_id(tpg1a02)]
    #[test]
    fn a_queue_local_repository_whose_gate_runs_nothing_fails_at_gate() {
        let (f, _) = gated_fx("queue.local", "", &[(".spira/testenv.toml", DECL_NO_ENTRY)]);
        assert_eq!(first_failure(&f), Some("gate"));
        let (f, _) = gated_fx("queue.local", "", &[("README", "x")]);
        assert_eq!(first_failure(&f), Some("gate"));
    }

    #[test_id(tpg1a03)]
    #[test]
    fn a_queue_forge_repository_certifies_nothing_and_says_the_pull_request_judges() {
        let (f, _) = gated_fx("queue.forge", "", &[(".spira/testenv.toml", DECL_OK)]);
        let g = piece(&f, "gate");
        assert!(g.ok && g.detail.contains("certifies nothing"), "{g:?}");
    }

    #[test_id(t1azeev)]
    #[test]
    fn a_pr_repository_certifies_nothing_and_says_the_pull_request_judges_but_push_still_fails() {
        let (f, _) = gated_fx("pr", "", &[(".spira/testenv.toml", DECL_NO_ENTRY)]);
        let g = piece(&f, "gate");
        assert!(g.ok, "{g:?}");
        assert!(g.detail.contains("certifies nothing"), "{g:?}");
        assert!(g.detail.contains("pull request"), "{g:?}");
        let (f, _) = gated_fx("push", "", &[("README", "x")]);
        assert_eq!(first_failure(&f), Some("gate"));
    }

    #[test_id(tgvwkab)]
    #[test]
    fn a_pr_repository_passes_every_piece_only_with_a_remote_landing_ref() {
        let (f, repo) = gated_fx("pr", "", &[(".spira/testenv.toml", DECL_NO_ENTRY)]);
        assert_eq!(first_failure(&f), Some("queue-mode"));
        git(&repo, &["remote", "add", "origin", "unused"]).unwrap();
        git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        let map = std::fs::read_to_string(&f.map)
            .unwrap()
            .replace("| local/main |", "| origin/main |");
        std::fs::write(&f.map, map).unwrap();
        assert_eq!(piece(&f, "landref").detail, "origin/main");
        assert_eq!(first_failure(&f), None);
    }

    #[test_id(tpg1a04)]
    #[test]
    fn gate_steps_on_the_landing_ref_is_named_as_the_gate() {
        let (f, _) = gated_fx("queue.local", "", &[("gate.steps", "step bash x.sh\n")]);
        let g = piece(&f, "gate");
        assert!(g.ok && g.detail.contains("gate.steps"), "{g:?}");
    }

    #[test_id(tpg1a05)]
    #[test]
    fn a_column_naming_a_missing_command_still_fails_the_gate() {
        let (f, _) = gated_fx("queue.local", "no-such-cmd-xyz run", &[("README", "x")]);
        let g = piece(&f, "gate");
        assert!(!g.ok && g.detail.contains("command not found"), "{g:?}");
    }

    #[test_id(tpg1a06)]
    #[test]
    fn a_declaration_that_does_not_parse_fails_the_gate_with_the_parse_error() {
        let (f, _) = gated_fx(
            "queue.local",
            "",
            &[(".spira/testenv.toml", "ci_entry = [")],
        );
        let g = piece(&f, "gate");
        assert!(!g.ok && g.detail.contains("does not parse: "), "{g:?}");
    }

    #[test_id(tpg1a07)]
    #[test]
    fn the_testenv_gate_names_a_build_tier_and_a_plain_queue_certifies_nothing() {
        let with_build = format!("{DECL_OK}[tier.build]\nargv = [\"true\"]\n");
        let (f, _) = gated_fx("queue.local", "", &[(".spira/testenv.toml", &with_build)]);
        assert_eq!(
            piece(&f, "gate").detail,
            "testenv default tiers: gate, build tier"
        );
        let (f, _) = gated_fx("queue", "", &[("README", "x")]);
        let g = piece(&f, "gate");
        assert!(g.ok && g.detail.contains("certifies nothing"), "{g:?}");
    }

    #[test_id(tpg1a08)]
    #[test]
    fn a_harness_containerfile_stops_the_declaration_gating_and_a_present_column_passes() {
        let (f, _) = gated_fx(
            "queue.local",
            "",
            &[
                (".spira/testenv.toml", DECL_OK),
                (HARNESS_IMAGE, "FROM x\n"),
            ],
        );
        assert_eq!(first_failure(&f), Some("gate"));
        let (f, _) = gated_fx("queue.local", "git status", &[("README", "x")]);
        let g = piece(&f, "gate");
        assert!(g.ok && g.detail == "git status", "{g:?}");
    }

    #[test_id(tzam1ri)]
    #[test]
    fn rm_drops_only_the_named_row() {
        let f = fx();
        let t = registered(&f);
        crate::set_paths_in_file(
            &f.toml,
            &[("repo.other", r#"{"path":"/srv/o","mode":"push"}"#)],
            crate::writers::Writer::Program,
        )
        .unwrap();
        rm("fixture", &t).unwrap();
        assert_eq!(reg(&f).names(), vec!["other".to_string()]);
        assert!(rm("fixture", &t).is_err());
    }

    #[test_id(tofcl2v)]
    #[test]
    fn reap_dead_checks_removes_only_the_dead_pids_tree() {
        let d = testkit::TempDir::new("repo-check-reap");
        for n in [
            "repo-check-111-1",
            "repo-check-222-2",
            "repo-check-x-3",
            "other",
        ] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        let n = reap_dead_checks(d.path(), &|p| p == 222);
        assert_eq!(n, 1);
        assert!(!d.path().join("repo-check-111-1").exists());
        for kept in ["repo-check-222-2", "repo-check-x-3", "other"] {
            assert!(d.path().join(kept).exists(), "{kept}");
        }
    }

    fn repo_with_commit(d: &Path) -> PathBuf {
        let repo = d.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "c"]).unwrap();
        repo
    }

    thread_local! {
        static DEADLINES: std::cell::RefCell<Vec<(String, String)>> = Default::default();
    }

    pub(super) fn record_deadline(args: &[&str], secs: &str) {
        DEADLINES.with(|d| d.borrow_mut().push((args.join(" "), secs.to_string())));
    }

    fn deadlines() -> Vec<(String, String)> {
        DEADLINES.with(|d| d.take())
    }

    // Real git: the calls are the ones a cut and a probe really make.
    #[test_id(tb30yhc)]
    #[test]
    fn a_cut_gives_only_the_checkout_the_callers_deadline() {
        let d = testkit::TempDir::new("wt-deadline");
        let repo = repo_with_commit(d.path());
        deadlines();
        drop(cut_worktree_in(&d.path().join("wt"), &repo, "main", "77").unwrap());
        let (cut, others): (Vec<_>, Vec<_>) = deadlines()
            .into_iter()
            .partition(|(args, _)| args.starts_with("worktree add"));
        assert_eq!(cut.len(), 1, "{cut:?}");
        assert_eq!(cut[0].1, "77", "{cut:?}");
        assert!(!others.is_empty());
        for (args, secs) in others {
            assert_eq!(secs, crate::bounded::CALL_TIMEOUT_SECS, "{args}");
        }
    }

    // Real git: the calls are the ones a probe really makes.
    #[test_id(tqoh4fp)]
    #[test]
    fn a_probe_cut_runs_every_git_call_under_the_call_deadline() {
        let d = testkit::TempDir::new("wt-probe-deadline");
        let repo = repo_with_commit(d.path());
        deadlines();
        drop(probe_worktree_in(&d.path().join("wt"), &repo, "main").unwrap());
        let calls = deadlines();
        assert!(calls.iter().any(|(a, _)| a.starts_with("worktree add")));
        for (args, secs) in calls {
            assert_eq!(secs, crate::bounded::CALL_TIMEOUT_SECS, "{args}");
        }
    }

    #[test_id(the9gp9)]
    #[test]
    fn a_locked_check_worktree_is_removed_when_its_guard_drops() {
        let d = testkit::TempDir::new("wt-locked");
        let repo = repo_with_commit(d.path());
        let root = d.path().join("wt");
        let wt = cut_worktree_in(&root, &repo, "main", "5").unwrap();
        git(
            &repo,
            &["worktree", "lock", &wt.path().display().to_string()],
        )
        .unwrap();
        drop(wt);
        let listed = git(&repo, &["worktree", "list"]).unwrap();
        assert!(!listed.contains("repo-check-"), "{listed}");
    }

    #[test_id(tpoeamc)]
    #[test]
    fn a_dead_pids_locked_check_registration_is_pruned_by_the_next_cut() {
        let d = testkit::TempDir::new("wt-dead-locked");
        let repo = repo_with_commit(d.path());
        let root = d.path().join("wt");
        let wt = cut_worktree_in(&root, &repo, "main", "5").unwrap();
        let tree = wt.path();
        git(&repo, &["worktree", "lock", &tree.display().to_string()]).unwrap();
        std::mem::forget(wt);
        let dead = tree
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(&std::process::id().to_string(), "1");
        std::fs::rename(&tree, root.join(&dead)).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "repair",
                &root.join(&dead).display().to_string(),
            ],
        )
        .unwrap();
        assert_eq!(reap_dead_checks(&root, &|_| false), 1);
        git(&repo, &["worktree", "prune"]).unwrap();
        let listed = git(&repo, &["worktree", "list"]).unwrap();
        assert!(!listed.contains("repo-check-"), "{listed}");
    }

    /// What a cut killed before git wrote the tree's pointer leaves behind.
    fn killed_registration(repo: &Path, name: &str, gitdir: &str) -> PathBuf {
        let admin = repo.join(".git/worktrees").join(name);
        std::fs::create_dir_all(&admin).unwrap();
        for (file, body) in [("commondir", ""), ("gitdir", gitdir), ("locked", "")] {
            std::fs::write(admin.join(file), body).unwrap();
        }
        admin
    }

    fn assert_dead_registration_cleared(flags: &[&str], tag: &str) {
        let d = testkit::TempDir::new(tag);
        let repo = repo_with_commit(d.path());
        let root = d.path().join("wt");
        let gone = d.path().join("gone/.git").display().to_string();
        // git reads the empty `commondir`, and refuses the add, only once `gitdir` names a tree.
        for gitdir in [gone.as_str(), ""] {
            let admin = killed_registration(&repo, "repo-check-4242-1", gitdir);
            let wt = add_worktree_in(&root, &repo, "main", flags, "5", &|p| p != 4242).unwrap();
            assert!(!admin.exists(), "gitdir {gitdir:?}");
            let listed = git(&repo, &["worktree", "list"]).unwrap();
            assert!(!listed.contains("repo-check-4242"), "{listed}");
            drop(wt);
        }
    }

    // Real git: the subject is git's worktree registry.
    #[test_id(tfsezs9)]
    #[test]
    fn a_cut_clears_a_dead_pids_registration_that_has_no_tree() {
        assert_dead_registration_cleared(&[], "wt-killed-full");
    }

    // Real git: the subject is git's worktree registry.
    #[test_id(t5l0xk2)]
    #[test]
    fn a_probe_cut_clears_a_dead_pids_registration_that_has_no_tree() {
        assert_dead_registration_cleared(&["--no-checkout"], "wt-killed-probe");
    }

    // Real git: the subject is git's worktree registry.
    #[test_id(tco2ub9)]
    #[test]
    fn a_cut_leaves_live_pids_and_other_registrations_alone() {
        let d = testkit::TempDir::new("wt-killed-kept");
        let repo = repo_with_commit(d.path());
        let other = d.path().join("other-1").display().to_string();
        git(&repo, &["worktree", "add", "-q", "--detach", &other]).unwrap();
        let admins = [
            repo.join(".git/worktrees/other-1"),
            killed_registration(&repo, "repo-check-4242-1", ""),
            killed_registration(&repo, "repo-check-x-1", ""),
        ];
        let snapshot = || {
            admins.each_ref().map(|admin| {
                let mut files: Vec<_> = std::fs::read_dir(admin)
                    .unwrap()
                    .flatten()
                    .filter(|e| e.path().is_file())
                    .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
                    .collect();
                files.sort();
                files
            })
        };
        let before = snapshot();
        let wt = add_worktree_in(&d.path().join("wt"), &repo, "main", &[], "5", &|_| true).unwrap();
        assert_eq!(snapshot(), before);
        drop(wt);
    }

    #[test_id(togag7w)]
    #[test]
    fn a_failed_cut_leaves_no_check_worktree_listed() {
        let d = testkit::TempDir::new("wt-failed");
        let repo = repo_with_commit(d.path());
        let root = d.path().join("wt");
        assert!(cut_worktree_in(&root, &repo, "no-such-ref", "5").is_err());
        let listed = git(&repo, &["worktree", "list"]).unwrap();
        assert!(!listed.contains("repo-check-"), "{listed}");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test_id(ter8gf0)]
    #[test]
    fn the_worktree_piece_passes_a_repository_whose_checkout_fails_and_leaves_none_listed() {
        let (f, repo) = gated_fx(
            "queue.local",
            "",
            &[(".gitattributes", "f filter=x\n"), ("f", "body\n")],
        );
        git(&repo, &["config", "filter.x.smudge", "false"]).unwrap();
        git(&repo, &["config", "filter.x.required", "true"]).unwrap();
        let worktree = piece(&f, "worktree");
        assert!(worktree.ok, "{}", worktree.detail);
        let listed = git(&repo, &["worktree", "list"]).unwrap();
        assert!(!listed.contains("repo-check-"), "{listed}");
        assert!(
            cut_worktree_in(&f._d.path().join("wt"), &repo, "local/main", "5").is_err(),
            "the fixture's checkout does not fail"
        );
    }

    #[test_id(ttf72r7)]
    #[test]
    fn worktree_root_is_under_the_run_dir_not_temp() {
        let d = testkit::TempDir::new("repo-check-root");
        let root = worktree_root_under(d.path());
        assert_eq!(root, d.path().join("worktree"));
        assert!(root.starts_with(d.path()));
    }

    #[test_id(tm4kdy4)]
    #[test]
    fn a_zombie_pid_is_not_alive() {
        // SAFETY: the child calls only async-signal-safe `_exit`.
        let pid = unsafe {
            match libc::fork() {
                0 => libc::_exit(0),
                p => p,
            }
        };
        assert!(pid > 0);
        let stat = format!("{}/{pid}/stat", system_paths::PROC);
        let mut polls = 0u64;
        while !std::fs::read_to_string(&stat).is_ok_and(|s| stat_state_is_gone(&s)) {
            polls += 1;
            assert!(polls < 50_000_000, "child never became a zombie");
            std::thread::yield_now();
        }
        let alive = pid_alive(pid as u32);
        // SAFETY: collects the child forked above.
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        assert!(!alive);
    }

    #[test_id(tjdtfrf)]
    #[test]
    fn a_kept_check_tree_is_reported_with_its_reason() {
        let d = testkit::TempDir::new("repo-check-kept");
        std::fs::create_dir(d.path().join("repo-check-222-2")).unwrap();
        std::fs::write(d.path().join("repo-check-1-1"), "").unwrap();
        let mut lines = Vec::new();
        let n = reap_dead_checks_reporting(d.path(), &|p| p == 222, &mut |l| lines.push(l));
        assert_eq!(n, 0);
        lines.sort();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("repo-check: cannot reap ")
                && lines[0].contains("repo-check-1-1: "),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("repo-check: kept ")
                && lines[1].ends_with("repo-check-222-2 (pid 222 still running)"),
            "{lines:?}"
        );
    }

    #[test_id(tjfqc12)]
    #[test]
    fn a_stat_line_is_gone_only_in_state_z_or_x() {
        assert!(stat_state_is_gone("5 (a) b) Z 1 2"));
        assert!(stat_state_is_gone("5 (sleep) X 1 2"));
        assert!(!stat_state_is_gone("5 (x Z) S 1 2"));
        assert!(!stat_state_is_gone("garbage"));
    }

    fn local_checkout(d: &Path, with_origin: bool) -> PathBuf {
        let repo = repo_with_commit(d);
        git(&repo, &["branch", "local/main"]).unwrap();
        if with_origin {
            let nowhere = d.join("no-such-origin.git").display().to_string();
            git(&repo, &["remote", "add", "origin", &nowhere]).unwrap();
        }
        repo
    }

    fn add_args(repo: &Path, publish: Option<&str>) -> AddArgs {
        AddArgs {
            name: "fixture".into(),
            path: repo.to_path_buf(),
            queue: Queue::Local,
            remote: None,
            land_ref: None,
            format: String::new(),
            gate: String::new(),
            publish: publish.map(str::to_string),
            publish_branch: None,
            publish_mode: None,
            existing_issues: None,
        }
    }

    fn both(f: &Fx) -> Targets {
        Targets {
            map: Some(f.map.clone()),
            toml: Some(f.toml.clone()),
        }
    }

    fn snapshot(f: &Fx, repo: &Path) -> (String, String, String) {
        (
            std::fs::read_to_string(&f.map).unwrap(),
            std::fs::read_to_string(&f.toml).unwrap(),
            git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]).unwrap()
                + &git(repo, &["status", "--porcelain", "-uall"]).unwrap(),
        )
    }

    fn choice(f: &Fx) -> Option<crate::ExistingIssues> {
        crate::load(&f.toml).unwrap().repo["fixture"].existing_issues
    }

    fn remove_choice(f: &Fx) {
        crate::unset_paths_in_file(&f.toml, &["repo.fixture.existing_issues"]).unwrap();
        assert_eq!(choice(f), None);
    }

    #[test_id(te2n99e)]
    #[test]
    fn add_writes_the_existing_issues_choice_and_says_what_it_means() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let a = AddArgs {
            existing_issues: Some(crate::ExistingIssues::File),
            ..add_args(&repo, Some("none"))
        };
        let did = add(&a, &both(&f)).unwrap();
        assert!(
            std::fs::read_to_string(&f.toml)
                .unwrap()
                .contains("existing_issues = \"file\""),
            "{}",
            std::fs::read_to_string(&f.toml).unwrap()
        );
        assert_eq!(choice(&f), Some(crate::ExistingIssues::File));
        assert!(did.iter().any(|d| d == "existing issues: file — intake files the open issues it finds on its first read"), "{did:?}");
        assert!(
            add(&a, &both(&f)).unwrap().is_empty(),
            "a rerun changes nothing"
        );
    }

    #[test_id(t0ef7cg)]
    #[test]
    fn add_without_a_flag_records_file_and_says_what_it_means() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let a = add_args(&repo, Some("none"));
        let did = add(&a, &both(&f)).unwrap();
        assert!(
            std::fs::read_to_string(&f.toml)
                .unwrap()
                .contains("existing_issues = \"file\""),
            "{}",
            std::fs::read_to_string(&f.toml).unwrap()
        );
        assert_eq!(choice(&f), Some(crate::ExistingIssues::File));
        assert!(did.iter().any(|d| d == "existing issues: file — intake files the open issues it finds on its first read"), "{did:?}");
        assert!(
            add(&a, &both(&f)).unwrap().is_empty(),
            "a rerun changes nothing"
        );
    }

    #[test_id(thx7ccu)]
    #[test]
    fn readd_without_a_flag_keeps_a_stored_choice_and_fills_a_missing_one() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let plain = add_args(&repo, Some("none"));
        add(
            &AddArgs {
                existing_issues: Some(crate::ExistingIssues::FromNow),
                ..plain.clone()
            },
            &both(&f),
        )
        .unwrap();
        assert!(add(&plain, &both(&f)).unwrap().is_empty());
        assert_eq!(choice(&f), Some(crate::ExistingIssues::FromNow));

        remove_choice(&f);
        let did = add(&plain, &both(&f)).unwrap();
        assert_eq!(choice(&f), Some(crate::ExistingIssues::File));
        assert!(
            did.iter()
                .any(|d| d.starts_with("existing issues: file — ")),
            "{did:?}"
        );
    }

    #[test_id(t2h3a8w)]
    #[test]
    fn add_gives_a_registered_repository_its_first_choice_and_refuses_a_different_one() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let plain = add_args(&repo, Some("none"));
        add(&plain, &both(&f)).unwrap();
        remove_choice(&f);
        let chosen = AddArgs {
            existing_issues: Some(crate::ExistingIssues::FromNow),
            ..plain.clone()
        };
        let did = add(&chosen, &both(&f)).unwrap();
        assert!(
            did.iter()
                .any(|d| d.starts_with("existing issues: from-now — ")),
            "{did:?}"
        );
        let before = snapshot(&f, &repo);
        let e = add(
            &AddArgs {
                existing_issues: Some(crate::ExistingIssues::File),
                ..plain
            },
            &both(&f),
        )
        .unwrap_err();
        assert!(
            e.contains("existing_issues")
                && e.contains("spira-config repo set fixture existing-issues"),
            "{e}"
        );
        assert_eq!(snapshot(&f, &repo), before);
    }

    #[test_id(tw9kh9f)]
    #[test]
    fn add_without_a_choice_names_the_command_only_for_a_forge_remote() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let a = add_args(&repo, Some("none"));
        add(&a, &both(&f)).unwrap();
        remove_choice(&f);
        assert_eq!(
            existing_issues_notice("fixture", &both(&f)),
            None,
            "no remote, nothing for intake to read"
        );
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/widgets.git",
            ],
        )
        .unwrap();
        let line = existing_issues_notice("fixture", &both(&f)).unwrap();
        assert!(
            line.contains("no existing-issues choice is recorded")
                && line.contains("spira-config repo set fixture existing-issues <file|from-now>"),
            "{line}"
        );
        set("fixture", "existing-issues", "file", &both(&f)).unwrap();
        assert_eq!(existing_issues_notice("fixture", &both(&f)), None);
    }

    #[test_id(tb98lea)]
    #[test]
    fn set_records_the_existing_issues_choice_and_returns_the_old_value() {
        let f = fx();
        let t = registered(&f);
        assert_eq!(
            set("fixture", "existing-issues", "from-now", &t).unwrap(),
            (String::new(), "from-now".to_string())
        );
        assert_eq!(choice(&f), Some(crate::ExistingIssues::FromNow));
        assert_eq!(
            set("fixture", "existing-issues", "file", &t).unwrap().0,
            "from-now"
        );
        let before = files(&f);
        let e = set("fixture", "existing-issues", "later", &t).unwrap_err();
        assert!(
            e.contains("file") && e.contains("from-now") && e.contains("later"),
            "{e}"
        );
        assert_eq!(files(&f), before);
    }

    #[test_id(twa4trr)]
    #[test]
    fn import_keeps_the_existing_issues_choice() {
        let f = fx();
        let t = registered(&f);
        set("fixture", "existing-issues", "file", &t).unwrap();
        std::fs::write(
            &f.map,
            format!(
                "fixture | {} | queue.local | local/main | other-fmt | | plan\n",
                fx_checkout(&f)
            ),
        )
        .unwrap();
        let did = import(&t).unwrap();
        assert!(did.iter().any(|d| d.contains("format")), "{did:?}");
        assert_eq!(choice(&f), Some(crate::ExistingIssues::File));
    }

    #[test_id(tu4gqvf)]
    #[test]
    fn a_choice_this_release_does_not_know_is_an_error_and_an_absent_one_is_no_choice() {
        let f = fx();
        registered(&f);
        assert_eq!(
            crate::repo_existing_issues(&crate::load(&f.toml).unwrap(), "fixture"),
            Ok(None)
        );
        crate::set_paths_in_file(
            &f.toml,
            &[("repo.fixture.existing_issues", "file")],
            crate::writers::Writer::Program,
        )
        .unwrap();
        let text = std::fs::read_to_string(&f.toml)
            .unwrap()
            .replace("\"file\"", "\"later\"");
        std::fs::write(&f.toml, text).unwrap();
        let e = crate::repo_existing_issues(&crate::load(&f.toml).unwrap(), "fixture").unwrap_err();
        assert!(e.contains("later") && e.contains("file|from-now"), "{e}");
    }

    #[test_id(t1p6sip)]
    #[test]
    fn the_registry_reader_answers_from_the_named_document_and_errs_when_it_cannot_read_it() {
        let f = fx();
        registered(&f);
        let read = |toml: &Path, name: &str| {
            let env = BTreeMap::from([(
                crate::process::TOML_ENV.to_string(),
                toml.display().to_string(),
            )]);
            repos::existing_issues_of(env, f._d.path(), name)
        };
        assert_eq!(read(&f.toml, "fixture"), Ok(None));
        crate::set_paths_in_file(
            &f.toml,
            &[("repo.fixture.existing_issues", "from-now")],
            crate::writers::Writer::Program,
        )
        .unwrap();
        assert_eq!(
            read(&f.toml, "fixture"),
            Ok(Some(crate::ExistingIssues::FromNow))
        );
        assert_eq!(read(&f.toml, "unregistered"), Ok(None));
        let e = read(&f._d.path().join("gone.toml"), "fixture").unwrap_err();
        assert!(e.contains("cannot read the repo registry's config"), "{e}");
    }

    fn stored(f: &Fx) -> crate::PublishSection {
        crate::load(&f.toml)
            .unwrap()
            .publish
            .get("fixture")
            .cloned()
            .unwrap_or_default()
    }

    #[test_id(tl3p0aa)]
    #[test]
    fn add_for_a_local_checkout_with_origin_refuses_without_a_publish_flag_and_touches_nothing() {
        let f = fx();
        let repo = local_checkout(f._d.path(), true);
        let before = snapshot(&f, &repo);
        let e = add(&add_args(&repo, None), &both(&f)).unwrap_err();
        assert!(e.contains("--publish") && e.contains("none"), "{e}");
        assert_eq!(snapshot(&f, &repo), before);
    }

    #[test_id(tl3p0ab)]
    #[test]
    fn add_stores_the_three_publish_keys_and_a_rerun_changes_nothing() {
        let f = fx();
        let repo = local_checkout(f._d.path(), true);
        let mut a = add_args(&repo, Some("origin"));
        a.publish_branch = Some("main".into());
        a.publish_mode = Some("push".into());
        add(&a, &both(&f)).unwrap();
        let p = stored(&f);
        assert_eq!(p.remote.as_deref(), Some("origin"));
        assert_eq!(p.branch.as_deref(), Some("main"));
        assert_eq!(p.mode, Some(crate::PublishMode::Push));
        let before = snapshot(&f, &repo);
        assert_eq!(add(&a, &both(&f)).unwrap(), Vec::<String>::new());
        assert_eq!(snapshot(&f, &repo), before);
        git(
            &repo,
            &["remote", "add", "other", "https://example.invalid/o.git"],
        )
        .unwrap();
        let before = snapshot(&f, &repo);
        let mut b = a.clone();
        b.publish = Some("other".into());
        let e = add(&b, &both(&f)).unwrap_err();
        assert!(e.contains("already registered differently"), "{e}");
        assert_eq!(snapshot(&f, &repo), before);
    }

    fn with_bare_origin(d: &Path, repo: &Path, branch: &str) -> PathBuf {
        let origin = d.join("origin.git");
        git(d, &["init", "-q", "--bare", &origin.display().to_string()]).unwrap();
        git(
            repo,
            &["remote", "add", "origin", &origin.display().to_string()],
        )
        .unwrap();
        git(repo, &["push", "-q", "origin", branch]).unwrap();
        origin
    }

    fn sha(repo: &Path, r: &str) -> String {
        git(repo, &["rev-parse", r]).unwrap()
    }

    fn status(repo: &Path) -> String {
        git(repo, &["status", "--porcelain", "-uall"]).unwrap()
    }

    fn assert_seed_commit_on(repo: &Path, land: &str, parent: &str) {
        assert_eq!(
            git(repo, &["log", "--format=%s", &format!("{parent}..{land}")]).unwrap(),
            "spira: seed .spira plumbing"
        );
        assert_eq!(
            git(repo, &["diff", "--name-only", parent, land]).unwrap(),
            format!("{TESTENV_DECL}\n{UNITS_DECL}")
        );
    }

    #[test_id(tis4sj7)]
    #[test]
    fn a_main_checkout_gets_its_seed_on_the_landing_ref_and_head_is_untouched() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        let main = sha(&repo, "main");
        let did = add(&add_args(&repo, Some("none")), &both(&f)).unwrap();
        assert_seed_commit_on(&repo, "local/main", &main);
        assert_eq!(sha(&repo, "main"), main);
        assert_eq!(
            git(&repo, &["symbolic-ref", "--short", "HEAD"]).unwrap(),
            "main"
        );
        assert_eq!(status(&repo), "");
        assert!(
            did.iter()
                .any(|d| d == "committed the seeded files on local/main"),
            "{did:?}"
        );
    }

    #[test_id(t5n8aqz)]
    #[test]
    fn a_master_checkout_gets_local_master_with_the_seed() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        git(&repo, &["branch", "-m", "master"]).unwrap();
        let master = sha(&repo, "master");
        add(&add_args(&repo, Some("none")), &both(&f)).unwrap();
        assert_seed_commit_on(&repo, "local/master", &master);
        assert_eq!(
            crate::load(&f.toml).unwrap().repo["fixture"]
                .base
                .as_deref(),
            Some("local/master")
        );
        assert_eq!(sha(&repo, "master"), master);
        assert_eq!(status(&repo), "");
    }

    #[test_id(tj0wqxo)]
    #[test]
    fn a_checked_out_landing_ref_stays_clean_through_its_seed_and_a_rerun() {
        let f = fx();
        let repo = f._d.path().join("fresh");
        let a = add_args(&repo, Some("none"));
        add(&a, &both(&f)).unwrap();
        assert_eq!(
            git(&repo, &["symbolic-ref", "--short", "HEAD"]).unwrap(),
            "local/main"
        );
        assert_eq!(status(&repo), "");
        assert!(repo.join(TESTENV_DECL).is_file() && repo.join(UNITS_DECL).is_file());
        assert_eq!(add(&a, &both(&f)).unwrap(), Vec::<String>::new());
    }

    #[test_id(t7g92qk)]
    #[test]
    fn a_checked_out_landing_ref_keeps_an_untracked_file_of_the_users() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        git(&repo, &["checkout", "-q", "local/main"]).unwrap();
        std::fs::create_dir_all(repo.join(".spira")).unwrap();
        std::fs::write(repo.join(TESTENV_DECL), "mine\n").unwrap();
        let mut a = add_args(&repo, Some("none"));
        a.land_ref = Some("local/main".into());
        add(&a, &both(&f)).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join(TESTENV_DECL)).unwrap(),
            "mine\n"
        );
        assert_eq!(status(&repo), format!("M {TESTENV_DECL}"));
    }

    #[test_id(tr7biup)]
    #[test]
    fn a_rerun_from_another_branch_keeps_the_registered_landing_ref() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        let a = add_args(&repo, Some("none"));
        add(&a, &both(&f)).unwrap();
        git(&repo, &["checkout", "-q", "-b", "feature"]).unwrap();
        let before = snapshot(&f, &repo);
        assert_eq!(add(&a, &both(&f)).unwrap(), Vec::<String>::new());
        assert_eq!(snapshot(&f, &repo), before);
    }

    #[test_id(tgn8pi7)]
    #[test]
    fn add_fetches_the_publish_remote_once() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        let origin = with_bare_origin(f._d.path(), &repo, "main");
        let fetch_head = repo.join(".git/FETCH_HEAD");
        assert!(!fetch_head.exists());
        let a = add_args(&repo, Some("origin"));
        let did = add(&a, &both(&f)).unwrap();
        assert!(fetch_head.is_file(), "{did:?}");
        assert!(
            !did.iter().any(|d| d.starts_with("could not fetch")),
            "{did:?}"
        );
        std::fs::remove_file(&fetch_head).unwrap();
        assert_eq!(add(&a, &both(&f)).unwrap(), Vec::<String>::new());
        assert!(!fetch_head.exists(), "a rerun fetched again");
        std::fs::remove_dir_all(&origin).unwrap();
        let g = fx();
        let did = add(&a, &both(&g)).unwrap();
        let line = did
            .iter()
            .find(|d| d.starts_with("could not fetch origin main: "))
            .unwrap_or_else(|| panic!("{did:?}"));
        assert!(
            line.ends_with("; the backlog watcher reads fixture BLIND until a fetch succeeds"),
            "{line}"
        );
    }

    #[test_id(tdezoi3)]
    #[test]
    fn a_linked_worktree_on_the_landing_ref_stays_clean_through_the_seed() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        let linked = f._d.path().join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                &linked.display().to_string(),
                "local/main",
            ],
        )
        .unwrap();
        add(&add_args(&repo, Some("none")), &both(&f)).unwrap();
        assert_eq!(status(&linked), "");
        assert!(linked.join(TESTENV_DECL).is_file() && linked.join(UNITS_DECL).is_file());
        assert_eq!(status(&repo), "");
        assert!(!repo.join(TESTENV_DECL).exists());
    }

    #[test_id(tc3bzbz)]
    #[test]
    fn a_checkout_already_on_a_local_branch_registers_that_branch() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        git(&repo, &["checkout", "-q", "local/main"]).unwrap();
        add(&add_args(&repo, Some("none")), &both(&f)).unwrap();
        assert_eq!(
            crate::load(&f.toml).unwrap().repo["fixture"]
                .base
                .as_deref(),
            Some("local/main")
        );
        assert_eq!(status(&repo), "");
    }

    fn forge_args(repo: &Path) -> AddArgs {
        let mut a = add_args(repo, None);
        a.queue = Queue::Forge;
        a
    }

    #[test_id(tm4hjpa)]
    #[test]
    fn a_forge_repository_gets_its_seed_on_the_local_branch_behind_the_landing_ref() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        let main = sha(&repo, "main");
        git(&repo, &["checkout", "-q", "-b", "feature"]).unwrap();
        add(&forge_args(&repo), &both(&f)).unwrap();
        assert_seed_commit_on(&repo, "main", &main);
        assert_eq!(sha(&repo, "feature"), main);
        assert_eq!(status(&repo), "");
        assert!(!git_ok(
            &repo,
            &["rev-parse", "--verify", "-q", "refs/heads/origin/main"]
        ));
    }

    #[test_id(txowid8)]
    #[test]
    fn a_forge_repository_without_that_local_branch_is_told_it_was_not_seeded() {
        let f = fx();
        let repo = repo_with_commit(f._d.path());
        git(&repo, &["branch", "-m", "trunk"]).unwrap();
        let trunk = sha(&repo, "trunk");
        let did = add(&forge_args(&repo), &both(&f)).unwrap();
        assert!(
            did.iter().any(|d| d
                == &format!(
                    "did not seed {TESTENV_DECL}, {UNITS_DECL}: there is no local branch main"
                )),
            "{did:?}"
        );
        assert_eq!(sha(&repo, "trunk"), trunk);
        assert_eq!(status(&repo), "");
    }

    #[test_id(tl3p0ac)]
    #[test]
    fn a_second_add_without_remote_leaves_a_hand_set_publish_remote_alone() {
        let f = fx();
        let repo = local_checkout(f._d.path(), true);
        add(&add_args(&repo, Some("origin")), &both(&f)).unwrap();
        let e = add(&add_args(&repo, Some("none")), &both(&f)).unwrap_err();
        assert!(e.contains("already registered differently"), "{e}");
        assert_eq!(stored(&f).remote.as_deref(), Some("origin"));
    }

    #[test_id(tl3p0ad)]
    #[test]
    fn add_accepts_publish_none_and_refuses_a_missing_remote_and_forge_publish() {
        let f = fx();
        let repo = local_checkout(f._d.path(), false);
        add(&add_args(&repo, Some("none")), &both(&f)).unwrap();
        assert_eq!(stored(&f).remote.as_deref(), Some("none"));
        assert!(!repo.join(".git/FETCH_HEAD").exists());
        let g = fx();
        let repo = local_checkout(g._d.path(), false);
        let e = add(&add_args(&repo, Some("nosuch")), &both(&g)).unwrap_err();
        assert!(e.contains("nosuch"), "{e}");
        let mut a = add_args(&repo, Some("origin"));
        a.queue = Queue::Forge;
        a.land_ref = Some("origin/main".into());
        assert!(add(&a, &both(&g)).is_err());
        let mut n = add_args(&repo, Some("none"));
        n.publish_mode = Some("push".into());
        assert!(add(&n, &both(&g)).is_err());
    }

    fn deploy_repo(d: &Path, with_workflow: bool) -> PathBuf {
        let repo = local_checkout(d, false);
        if with_workflow {
            std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
            std::fs::write(repo.join(DEPLOY_WORKFLOW), "on: push\n").unwrap();
            git(&repo, &["add", "."]).unwrap();
            git(&repo, &["commit", "-q", "-m", "deploy"]).unwrap();
            git(&repo, &["branch", "-f", "local/main", "HEAD"]).unwrap();
        }
        repo
    }

    fn publish_detail(f: &Fx, repo: &Path, remote: &str) -> Result<String, String> {
        crate::set_paths_in_file(
            &f.toml,
            &[("publish.fixture.remote", remote)],
            crate::writers::Writer::Program,
        )
        .unwrap();
        std::fs::write(
            &f.map,
            format!(
                "fixture | {} | queue.local | local/main | | | plan\n",
                repo.display()
            ),
        )
        .unwrap();
        publish_piece(&git, &reg(f), "fixture", repo, "local/main").map_err(|e| match e {
            Fail::Missing(why) => why,
            untold => panic!("{untold:?}"),
        })
    }

    #[test_id(tl3p0ae)]
    #[test]
    fn check_fails_publish_when_the_landing_ref_deploys_from_the_forge_and_remote_is_none() {
        let f = fx();
        let repo = deploy_repo(f._d.path(), true);
        let e = publish_detail(&f, &repo, "none").unwrap_err();
        assert!(
            e.starts_with("deploys from the forge (.github/workflows/deploy.yml on local/main) but publishes nowhere ([publish.fixture] remote = \"none\")")
                && e.ends_with("spira-config repo set fixture publish-remote <remote>"),
            "{e}"
        );
        assert!(publish_detail(&f, &repo, "origin").is_ok());
    }

    #[test_id(tl3p0af)]
    #[test]
    fn check_passes_publish_none_without_a_deploy_workflow() {
        let f = fx();
        let repo = deploy_repo(f._d.path(), false);
        assert!(publish_detail(&f, &repo, "none").is_ok());
    }

    #[test_id(tl3p0ag)]
    #[test]
    fn set_publish_fields_report_old_and_new_clear_and_refuse_bad_values() {
        let f = fx();
        let t = registered(&f);
        assert_eq!(
            set("fixture", "publish-remote", "origin", &t).unwrap(),
            ("".into(), "origin".into())
        );
        assert_eq!(
            set("fixture", "publish-mode", "push", &t).unwrap().1,
            "push"
        );
        assert_eq!(
            set("fixture", "publish-branch", "main", &t).unwrap().1,
            "main"
        );
        assert_eq!(set("fixture", "publish-mode", "", &t).unwrap().0, "push");
        assert_eq!(stored(&f).mode, None);
        assert!(set("fixture", "publish-remote", "", &t)
            .unwrap_err()
            .contains("none"));
        assert!(set("fixture", "publish-mode", "merge", &t).is_err());
        assert!(set("nope", "publish-remote", "origin", &t).is_err());
    }

    #[test_id(tl3p0ah)]
    #[test]
    fn rm_removes_the_publish_table_and_leaves_other_repositories_tables() {
        let f = fx();
        let t = registered(&f);
        crate::set_paths_in_file(
            &f.toml,
            &[
                ("publish.fixture.remote", "origin"),
                ("publish.other.remote", "none"),
            ],
            crate::writers::Writer::Program,
        )
        .unwrap();
        rm("fixture", &t).unwrap();
        let d = crate::load(&f.toml).unwrap();
        assert!(!d.publish.contains_key("fixture"));
        assert_eq!(d.publish["other"].remote.as_deref(), Some("none"));
    }
}
