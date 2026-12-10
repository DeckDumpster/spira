//! Direct publication: the one path that moves a `push`-mode repository's remote branch, for
//! `queue publish` and for the `publish` task's `publish.push_forge` request.
//!
//! A publication is a [`Plan`]. It is applied under the repository's queue lock, which the caller
//! holds, and the remote is written only if the plan is still the authorized one at that moment.

use std::path::{Path, PathBuf};

use crate::model::RangeCommit;
use crate::records::{self, Kv};
use spira_config::local_pass::{self, Kind};

/// The repository, the remote branch, the remote revision the publication was decided from and
/// the landed head it moves the branch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub repo: String,
    pub remote: String,
    pub branch: String,
    pub expect: String,
    pub head: String,
}

/// Where a repository publishes, as it is registered now.
#[derive(Clone, Debug)]
pub struct Target {
    pub dir: PathBuf,
    pub remote: String,
    pub branch: String,
    pub push_mode: bool,
    pub unpublished: bool,
    pub landref: Option<String>,
}

/// Everything the engine reads or writes outside the queue's own files.
pub trait Ground {
    fn run_dir(&self) -> &Path;
    fn queue_dir(&self) -> &Path;
    fn verdicts_dir(&self) -> PathBuf;
    fn now(&self) -> u64;
    fn target(&self, repo: &str) -> Result<Target, String>;
    /// `rev-parse --verify -q`: `None` when the revision does not exist.
    fn rev(&self, dir: &Path, rev: &str) -> Result<Option<String>, String>;
    /// Whether `a` is an ancestor of `b`; Err when git cannot say.
    fn ancestor(&self, dir: &Path, a: &str, b: &str) -> Result<bool, String>;
    fn log_range(&self, dir: &Path, range: &str) -> Result<Vec<RangeCommit>, String>;
    /// The tip of `branch` on the remote itself, `None` when it has no such branch.
    fn remote_tip(&self, dir: &Path, remote: &str, branch: &str) -> Result<Option<String>, String>;
    fn fetch(&self, dir: &Path, remote: &str, branch: &str) -> Result<(), String>;
    /// `head` to `branch`, taking effect only if the branch is at `expect` at the remote.
    fn push_leased(&self, dir: &Path, plan: &Plan) -> Result<(), String>;
    /// How many beads the range from `expect` to `head` landed, the store consulted.
    fn members(&self, dir: &Path, expect: &str, head: &str) -> Result<usize, String>;
    fn fix_forward_live(&self, bead: &str) -> bool;
    /// `grep -l -F` for `needle` at `rev`, limited to the files matching the glob pathspec.
    fn grep_files(
        &self,
        dir: &Path,
        rev: &str,
        needle: &str,
        glob: &str,
    ) -> Result<Vec<String>, String>;
    /// `path` as it is at `rev`; `None` when absent.
    fn read_at(&self, dir: &Path, rev: &str, path: &str) -> Result<Option<String>, String>;
    /// The deny list as of `at`.
    fn deny_snapshot(&self, at: u64) -> Result<String, String>;
    /// The repository variable `name` set to `value` on the forge.
    fn variable_set(&self, dir: &Path, name: &str, value: &str) -> Result<(), String>;
    /// A line for whoever is watching the command, if anyone is.
    fn note(&self, _line: &str) {}
}

/// The logged override `queue publish` alone accepts in place of a full-suite pass.
#[derive(Clone, Debug)]
pub struct Override {
    pub reason: Option<String>,
    pub who: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    Landing { expected: String, actual: String },
    Destination { expected: String, actual: String },
    Remote { expected: String, actual: String },
    Diverged { expected: String, head: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    Unpublished,
    Stopped(String),
    Record(String),
    Red { fix_forward: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    NoBead { range: String },
    Evidence { why: String, command: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Settled {
        /// Whether this call recorded the publication, rather than finding it recorded.
        fresh: bool,
        overridden: Option<String>,
    },
    Dropped(Moved),
    Held(Hold),
    Missing(Missing),
}

impl std::fmt::Display for Moved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Moved::Landing { expected, actual } => write!(
                f,
                "the landing ref moved: planned from {expected}, now at {actual}"
            ),
            Moved::Destination { expected, actual } => write!(
                f,
                "the destination changed: planned {expected}, now {actual}"
            ),
            Moved::Remote { expected, actual } => {
                write!(f, "the remote moved: expected {expected}, found {actual}")
            }
            Moved::Diverged { expected, head } => write!(
                f,
                "the remote revision {expected} is not an ancestor of {head}"
            ),
        }
    }
}

impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Hold::Unpublished => write!(f, "declared unpublished"),
            Hold::Stopped(why) => write!(f, "publish lane stopped: {why}"),
            Hold::Record(pr) => write!(f, "a publish PR is open (pr={pr})"),
            Hold::Red { fix_forward } => {
                write!(f, "waiting on fix-forward {fix_forward} of the red head")
            }
        }
    }
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Missing::NoBead { range } => write!(f, "no bead landed in {range}"),
            Missing::Evidence { why, .. } => write!(f, "{why}"),
        }
    }
}

/// A publication recorded as settled: the remote branch is known to hold `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub repo: String,
    pub remote: String,
    pub branch: String,
    pub from: String,
    pub to: String,
}

impl Settled {
    fn of(plan: &Plan) -> Settled {
        Settled {
            repo: plan.repo.clone(),
            remote: plan.remote.clone(),
            branch: plan.branch.clone(),
            from: plan.expect.clone(),
            to: plan.head.clone(),
        }
    }

    fn file(&self) -> String {
        let safe = |s: &str| {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        };
        format!(
            "{}-{}-{}-{}",
            safe(&self.remote),
            safe(&self.branch),
            self.from,
            self.to
        )
    }

    fn render(&self, at: u64, logged: bool) -> String {
        let mut kv = Kv::default();
        for (k, v) in [
            ("repo", self.repo.as_str()),
            ("remote", &self.remote),
            ("branch", &self.branch),
            ("from", &self.from),
            ("to", &self.to),
            ("at", &at.to_string()),
            ("logged", if logged { "1" } else { "0" }),
        ] {
            kv.push(k, v);
        }
        kv.render()
    }

    fn parse(kv: &Kv) -> Option<(Settled, bool)> {
        let f = |k: &str| kv.get(k).map(str::to_string);
        Some((
            Settled {
                repo: f("repo")?,
                remote: f("remote")?,
                branch: f("branch")?,
                from: f("from")?,
                to: f("to")?,
            },
            kv.get("logged") == Some("1"),
        ))
    }
}

/// Where a repository's settled publications are recorded, one file each.
pub fn settled_dir(queue_dir: &Path, repo: &str) -> PathBuf {
    queue_dir.join(repo).join("published")
}

/// Every settled publication of `repo`, read from the typed records.
pub fn settled_of(queue_dir: &Path, repo: &str) -> Vec<Settled> {
    let mut found: Vec<Settled> = std::fs::read_dir(settled_dir(queue_dir, repo))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| records::read_kv(&e.path()).ok().flatten())
        .filter_map(|kv| Settled::parse(&kv).map(|(s, _)| s))
        .collect();
    found.sort_by(|a, b| (&a.to, &a.from).cmp(&(&b.to, &b.from)));
    found
}

fn settle<G: Ground + ?Sized>(g: &G, plan: &Plan) -> Result<bool, String> {
    let done = Settled::of(plan);
    let path = settled_dir(g.queue_dir(), &plan.repo).join(done.file());
    let known = records::read_kv(&path)?.and_then(|kv| Settled::parse(&kv));
    if known.as_ref().is_some_and(|(_, logged)| *logged) {
        return Ok(false);
    }
    let at = g.now();
    if known.is_none() {
        records::write_atomic(&path, &done.render(at, false))?;
    }
    crate::ops::landing_log(
        g.run_dir(),
        &format!(
            "QUEUE PUBLISH_PUSH {at} repo={} remote={} branch={} from={} to={}",
            plan.repo, plan.remote, plan.branch, plan.expect, plan.head
        ),
    );
    records::write_atomic(&path, &done.render(at, true))?;
    Ok(known.is_none())
}

fn is_settled<G: Ground + ?Sized>(g: &G, plan: &Plan) -> Result<bool, String> {
    let path = settled_dir(g.queue_dir(), &plan.repo).join(Settled::of(plan).file());
    Ok(records::read_kv(&path)?
        .and_then(|kv| Settled::parse(&kv))
        .is_some_and(|(_, logged)| logged))
}

/// The first hold on `head`, if any. A red marker whose fix-forward has closed is removed, so
/// the head is published again.
pub fn hold<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    target: &Target,
) -> Result<Option<Hold>, String> {
    if target.unpublished {
        return Ok(Some(Hold::Unpublished));
    }
    if let Some(stop) = spira_config::scoped_stop::stop_for(g.run_dir(), &plan.repo, "publish") {
        return Ok(Some(Hold::Stopped(format!(
            "{} ({})",
            stop.owner, stop.reason
        ))));
    }
    let queue = g.queue_dir().join(&plan.repo);
    if let Some(kv) = records::read_kv(&queue.join("publish"))? {
        return Ok(Some(Hold::Record(kv.get("pr").unwrap_or("").to_string())));
    }
    let red = queue.join("publish-red");
    let Some(kv) = records::read_kv(&red)? else {
        return Ok(None);
    };
    if kv.get("head") != Some(plan.head.as_str()) {
        let _ = std::fs::remove_file(&red);
        return Ok(None);
    }
    let fix = kv.get("fix_forward").unwrap_or("<unknown>").to_string();
    let tracked = fix.starts_with(|c: char| c.is_ascii_alphanumeric());
    if tracked && !g.fix_forward_live(&fix) {
        g.note(&format!(
            "fix-forward {fix} for {} is closed and {} has not moved past the red head — no fix is in flight; republishing",
            plan.repo,
            target.landref.as_deref().unwrap_or("the landing ref")
        ));
        crate::ops::landing_log(
            g.run_dir(),
            &format!(
                "QUEUE PUBLISH_FIX_FORWARD_DEAD {} repo={} fix_forward={fix} head={}",
                g.now(),
                plan.repo,
                plan.head
            ),
        );
        let _ = std::fs::remove_file(&red);
        return Ok(None);
    }
    crate::ops::landing_log(
        g.run_dir(),
        &format!(
            "QUEUE PUBLISH_WAIT {} repo={} fix_forward={fix} head={}",
            g.now(),
            plan.repo,
            plan.head
        ),
    );
    Ok(Some(Hold::Red { fix_forward: fix }))
}

const DENY_LIST_READ: &str = "vars.SPIRA_TEST_DENY_LIST";

fn reads_deny_list<G: Ground + ?Sized>(g: &G, dir: &Path, head: &str) -> Result<bool, String> {
    for file in g.grep_files(dir, head, DENY_LIST_READ, ".github/**/*.y*ml")? {
        let text = g.read_at(dir, head, &file)?.unwrap_or_default();
        if text
            .lines()
            .any(|l| !l.trim_start().starts_with('#') && l.contains(DENY_LIST_READ))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Run before any push of `head`: when its workflows read the deny list, the repository variable
/// they read is set to the snapshot as of now. Whether it was written; Err: nothing may be pushed.
pub fn write_deny_list_variable<G: Ground + ?Sized>(
    g: &G,
    repo: &str,
    dir: &Path,
    head: &str,
) -> Result<bool, String> {
    let name = spira_config::unit_tier::DENY_LIST_ENV;
    let failed = |e: String| format!("could not write repository variable {name} for {repo}: {e}");
    if !reads_deny_list(g, dir, head).map_err(failed)? {
        return Ok(false);
    }
    let at = g.now();
    let list = g.deny_snapshot(at).map_err(failed)?;
    g.variable_set(dir, name, &list).map_err(failed)?;
    g.note(&format!(
        "wrote repository variable {name} for {repo} (deny-list --at {at})"
    ));
    Ok(true)
}

enum Evidence {
    Recorded,
    Overridden(String),
}

fn full_suite(g: &(impl Ground + ?Sized), sha: &str) -> bool {
    local_pass::check(g.run_dir(), Kind::FullSuite, sha, None, "", "").is_ok()
}

fn lint_certified<G: Ground + ?Sized>(g: &G, plan: &Plan, dir: &Path, sha: &str) -> bool {
    let Ok(Some(tree)) = g.rev(dir, &format!("{sha}^{{tree}}")) else {
        return false;
    };
    gate::cert::path(&g.verdicts_dir(), &plan.repo, &tree)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| gate::cert::certifies(&text, &plan.repo, &tree))
        .is_some_and(|cert| cert.source == gate::cert::Source::LintOnly)
}

/// The head's evidence: a full-suite pass, or every landing it adds since a commit with one (or
/// since the expected remote revision) certified by lint, or `over`ride.
fn evidence<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    dir: &Path,
    range: &[RangeCommit],
    over: Option<&Override>,
) -> Result<Result<Evidence, Missing>, String> {
    if full_suite(g, &plan.head) {
        return Ok(Ok(Evidence::Recorded));
    }
    let first_parent: std::collections::BTreeMap<_, _> = range
        .iter()
        .map(|c| (c.sha.as_str(), c.parents.first().map(String::as_str)))
        .collect();
    let mut at = Some(plan.head.as_str());
    let mut by_lint = !range.is_empty();
    while let Some(sha) = at.filter(|s| first_parent.contains_key(s)) {
        if full_suite(g, sha) {
            break;
        }
        if !lint_certified(g, plan, dir, sha) {
            by_lint = false;
            break;
        }
        at = first_parent[sha];
    }
    if by_lint {
        return Ok(Ok(Evidence::Recorded));
    }
    let who = over.map_or("", |o| o.who.as_str());
    let reason = over.and_then(|o| o.reason.as_deref());
    match local_pass::check(
        g.run_dir(),
        Kind::FullSuite,
        &plan.head,
        reason,
        who,
        &g.now().to_string(),
    ) {
        Ok(local_pass::Verdict::Overridden(why)) => {
            crate::ops::landing_log(
                g.run_dir(),
                &format!(
                    "QUEUE PUBLISH_OVERRIDE {} repo={} head={} by={who}",
                    g.now(),
                    plan.repo,
                    plan.head
                ),
            );
            Ok(Ok(Evidence::Overridden(why)))
        }
        Ok(local_pass::Verdict::Passed) => Ok(Ok(Evidence::Recorded)),
        Err(why) => Ok(Err(Missing::Evidence {
            why,
            command: Kind::FullSuite.producer().to_string(),
        })),
    }
}

/// What the remote holds, against the plan: settled, still at the expected revision, or moved.
enum Remote {
    Holds,
    Expected,
    Moved(String),
}

fn read_remote<G: Ground + ?Sized>(g: &G, plan: &Plan, dir: &Path) -> Result<Remote, String> {
    let tip = g.remote_tip(dir, &plan.remote, &plan.branch)?;
    match tip {
        Some(t) if t == plan.head => Ok(Remote::Holds),
        Some(t) if t == plan.expect => Ok(Remote::Expected),
        Some(t) => {
            g.fetch(dir, &plan.remote, &plan.branch)?;
            if g.ancestor(dir, &plan.head, &t)? {
                Ok(Remote::Holds)
            } else {
                Ok(Remote::Moved(t))
            }
        }
        None => Ok(Remote::Moved("absent".into())),
    }
}

fn settled<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    overridden: Option<String>,
) -> Result<Outcome, String> {
    Ok(Outcome::Settled {
        fresh: settle(g, plan)?,
        overridden,
    })
}

/// Settles the plan if the remote holds its head, else validates it again and applies it.
/// Err: a check could not be made, or the update failed with the remote still at the expected
/// revision; nothing is recorded.
pub fn apply<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    over: Option<&Override>,
) -> Result<Outcome, String> {
    for (kind, v) in [
        ("repo", &plan.repo),
        ("remote", &plan.remote),
        ("branch", &plan.branch),
        ("expected revision", &plan.expect),
        ("head", &plan.head),
    ] {
        crate::ident::check(kind, v)?;
    }
    if is_settled(g, plan)? {
        return Ok(Outcome::Settled {
            fresh: false,
            overridden: None,
        });
    }
    let target = g.target(&plan.repo)?;
    let dir = target.dir.clone();
    match read_remote(g, plan, &dir)? {
        Remote::Holds => return settled(g, plan, None),
        Remote::Moved(actual) => {
            return Ok(Outcome::Dropped(Moved::Remote {
                expected: plan.expect.clone(),
                actual,
            }))
        }
        Remote::Expected => {}
    }
    let actual = format!(
        "{} {}/{}",
        if target.push_mode { "push" } else { "pr" },
        target.remote,
        target.branch
    );
    if !target.push_mode || target.remote != plan.remote || target.branch != plan.branch {
        return Ok(Outcome::Dropped(Moved::Destination {
            expected: format!("push {}/{}", plan.remote, plan.branch),
            actual,
        }));
    }
    let landed = match &target.landref {
        Some(landref) => g.rev(&dir, landref)?,
        None => None,
    };
    if landed.as_deref() != Some(plan.head.as_str()) {
        return Ok(Outcome::Dropped(Moved::Landing {
            expected: plan.head.clone(),
            actual: landed.unwrap_or_else(|| "unresolved".into()),
        }));
    }
    if let Some(h) = hold(g, plan, &target)? {
        return Ok(Outcome::Held(h));
    }
    if !g.ancestor(&dir, &plan.expect, &plan.head)? {
        return Ok(Outcome::Dropped(Moved::Diverged {
            expected: plan.expect.clone(),
            head: plan.head.clone(),
        }));
    }
    let range = g.log_range(&dir, &format!("{}..{}", plan.expect, plan.head))?;
    let landed = range
        .iter()
        .any(|c| crate::publish_range::land_id(&c.subject).is_some())
        || g.members(&dir, &plan.expect, &plan.head)? > 0;
    if !landed {
        return Ok(Outcome::Missing(Missing::NoBead {
            range: format!("{}..{}", plan.expect, plan.head),
        }));
    }
    let overridden = match evidence(g, plan, &dir, &range, over)? {
        Ok(Evidence::Recorded) => None,
        Ok(Evidence::Overridden(why)) => Some(why),
        Err(missing) => return Ok(Outcome::Missing(missing)),
    };
    write_deny_list_variable(g, &plan.repo, &dir, &plan.head)
        .map_err(|e| format!("{e} — nothing pushed"))?;
    match g.push_leased(&dir, plan) {
        Ok(()) => settled(g, plan, overridden),
        Err(why) => match read_remote(g, plan, &dir) {
            Ok(Remote::Holds) => settled(g, plan, overridden),
            Ok(Remote::Moved(actual)) => Ok(Outcome::Dropped(Moved::Remote {
                expected: plan.expect.clone(),
                actual,
            })),
            Ok(Remote::Expected) => Err(why),
            Err(read) => Err(format!("{why}; the remote could not be read: {read}")),
        },
    }
}
