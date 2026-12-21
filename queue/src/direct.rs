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
    /// The registered policy whose round checks govern `repo`'s rounds, `None` when none does;
    /// Err when it cannot be read, never an absent one.
    fn round_policy(
        &self,
        repo: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String>;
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

    fn render(&self, at: u64) -> String {
        let mut kv = Kv::default();
        for (k, v) in [
            ("repo", self.repo.as_str()),
            ("remote", &self.remote),
            ("branch", &self.branch),
            ("from", &self.from),
            ("to", &self.to),
            ("at", &at.to_string()),
        ] {
            kv.push(k, v);
        }
        kv.render()
    }

    fn parse(kv: &Kv) -> Option<Settled> {
        let f = |k: &str| kv.get(k).map(str::to_string);
        Some(Settled {
            repo: f("repo")?,
            remote: f("remote")?,
            branch: f("branch")?,
            from: f("from")?,
            to: f("to")?,
        })
    }
}

/// The directory the tree certificates are in, `$SPIRA_VERDICTS` or `<run>/verdicts`, for a
/// process that is not handed an environment of its own.
pub fn process_verdicts_dir(run: &Path) -> PathBuf {
    gate::cert::verdicts_dir(std::env::var("SPIRA_VERDICTS").ok().as_deref(), run)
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
        .filter_map(|kv| Settled::parse(&kv))
        .collect();
    found.sort_by(|a, b| (&a.to, &a.from).cmp(&(&b.to, &b.from)));
    found
}

/// Records the publication as settled and logs it; false when it was already recorded.
fn settle<G: Ground + ?Sized>(g: &G, plan: &Plan) -> Result<bool, String> {
    let done = Settled::of(plan);
    let path = settled_dir(g.queue_dir(), &plan.repo).join(done.file());
    if records::read_kv(&path)?.is_some() {
        return Ok(false);
    }
    let at = g.now();
    records::write_atomic(&path, &done.render(at))?;
    crate::ops::landing_log(
        g.run_dir(),
        &format!(
            "QUEUE PUBLISH_PUSH {at} repo={} remote={} branch={} from={} to={}",
            plan.repo, plan.remote, plan.branch, plan.expect, plan.head
        ),
    );
    Ok(true)
}

fn is_settled<G: Ground + ?Sized>(g: &G, plan: &Plan) -> Result<bool, String> {
    let path = settled_dir(g.queue_dir(), &plan.repo).join(Settled::of(plan).file());
    Ok(records::read_kv(&path)?
        .and_then(|kv| Settled::parse(&kv))
        .is_some())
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

const ROUND_COMMAND: &str = "queue round certify <batch>";

enum Standing {
    Ends,
    Continues,
    Lacks(String),
}

fn full_suite(g: &(impl Ground + ?Sized), sha: &str) -> bool {
    local_pass::check(g.run_dir(), Kind::FullSuite, sha, None, "", "").is_ok()
}

fn certificate<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    dir: &Path,
    sha: &str,
) -> Option<(String, gate::cert::Cert)> {
    let Ok(Some(tree)) = g.rev(dir, &format!("{sha}^{{tree}}")) else {
        return None;
    };
    let cert = gate::cert::path(&g.verdicts_dir(), &plan.repo, &tree)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| gate::cert::certifies(&text, &plan.repo, &tree))?;
    Some((tree, cert))
}

fn standing<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    dir: &Path,
    sha: &str,
    round: Option<&spira_config::check_policy::CheckPolicy>,
) -> Standing {
    if spira_config::seed_landing::is(g.queue_dir(), &plan.repo, sha) {
        return Standing::Continues;
    }
    let found = certificate(g, plan, dir, sha);
    let lint = found
        .as_ref()
        .is_some_and(|(_, c)| c.source == gate::cert::Source::LintOnly);
    let Some(policy) = round else {
        return if full_suite(g, sha) {
            Standing::Ends
        } else if lint {
            Standing::Continues
        } else {
            Standing::Lacks(String::new())
        };
    };
    match found {
        Some((tree, c)) if c.source == gate::cert::Source::LintOnly => {
            if policy.text_lands_by_lint() {
                Standing::Continues
            } else {
                Standing::Lacks(format!(
                    "no round GREEN for {sha}'s tree {tree}: its lint-only certificate is no evidence under text_lands_by_lint = false"
                ))
            }
        }
        Some((tree, c)) if c.source == gate::cert::Source::Round => {
            match gate::cert::round_evidence_gap(policy, &c) {
                None => Standing::Ends,
                Some(gap) => Standing::Lacks(format!("{sha}'s tree {tree}: {gap}")),
            }
        }
        _ => Standing::Lacks(format!("no round GREEN for {sha}'s tree")),
    }
}

/// The head's evidence: a pass (under a round-governing policy, a round GREEN in force), or,
/// unless that policy lets nothing land by lint, every landing it adds since a commit with one
/// (or since the expected remote revision) certified by lint, or `over`ride.
fn evidence<G: Ground + ?Sized>(
    g: &G,
    plan: &Plan,
    dir: &Path,
    range: &[RangeCommit],
    over: Option<&Override>,
) -> Result<Result<Evidence, Missing>, String> {
    let round = g.round_policy(&plan.repo)?;
    let first_parent: std::collections::BTreeMap<_, _> = range
        .iter()
        .map(|c| (c.sha.as_str(), c.parents.first().map(String::as_str)))
        .collect();
    let mut sha = plan.head.as_str();
    let mut lacks = None;
    let found = loop {
        match standing(g, plan, dir, sha, round.as_ref()) {
            Standing::Ends => break true,
            Standing::Lacks(why) => {
                lacks = Some(why);
                break false;
            }
            Standing::Continues => {}
        }
        match first_parent.get(sha) {
            Some(Some(parent)) if first_parent.contains_key(parent) => sha = parent,
            Some(_) => break true,
            None => break false,
        }
    };
    if found {
        return Ok(Ok(Evidence::Recorded));
    }
    let who = over.map_or("", |o| o.who.as_str());
    let reason = over.and_then(|o| o.reason.as_deref());
    let missing = |why| {
        Ok(Err(Missing::Evidence {
            why,
            command: match round {
                Some(_) => ROUND_COMMAND.to_string(),
                None => Kind::FullSuite.producer().to_string(),
            },
        }))
    };
    let verdict = local_pass::check(
        g.run_dir(),
        Kind::FullSuite,
        &plan.head,
        reason,
        who,
        &g.now().to_string(),
    );
    match verdict {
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
        Ok(local_pass::Verdict::Passed) if round.is_none() => Ok(Ok(Evidence::Recorded)),
        Ok(local_pass::Verdict::Passed) => missing(round_why(plan, lacks)),
        Err(why) if round.is_none() => missing(why),
        Err(_) => missing(round_why(plan, lacks)),
    }
}

fn round_why(plan: &Plan, lacks: Option<String>) -> String {
    format!(
        "{}: no round GREEN under the round checks in force for head {} ({}); a full-suite pass does not stand in for it",
        plan.repo,
        plan.head,
        lacks.unwrap_or_else(|| "no round GREEN".into())
    )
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

/// Whether the range is exactly the commit the repository's registration landed.
pub fn registration_only(queue_dir: &Path, repo: &str, range: &[RangeCommit]) -> bool {
    matches!(range, [c] if spira_config::seed_landing::is(queue_dir, repo, &c.sha))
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
    let landed = registration_only(g.queue_dir(), &plan.repo, &range)
        || range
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const A: &str = "a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0";
    const B: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";
    const C: &str = "c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0";

    fn round_policy(digest: &str) -> spira_config::check_policy::CheckPolicy {
        spira_config::check_policy::CheckPolicy::parse(
            "r",
            &format!(
                "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"img\"\n\
                 [[round_check]]\nname = \"slow\"\nargv = [\"true\"]\nimage = \"img\"\nfixtures = [\"data\"]\n\
                 [[fixture]]\nname = \"data\"\npath = \"/data\"\nsha256 = \"{digest}\"\n"
            ),
        )
        .unwrap()
    }

    fn tree_of(sha: &str) -> String {
        sha.replace('0', "1")
    }

    /// A remote at `remote`, a landing ref at `C` over `B` over `A`, and the calls made on it.
    struct Fake {
        dir: testkit::TempDir,
        remote: RefCell<String>,
        reads_deny_list: bool,
        snapshot: Result<String, String>,
        policy: RefCell<Result<Option<spira_config::check_policy::CheckPolicy>, String>>,
        calls: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                dir: testkit::TempDir::new("direct-engine"),
                remote: RefCell::new(A.into()),
                reads_deny_list: false,
                snapshot: Ok("deny".into()),
                policy: RefCell::new(Ok(None)),
                calls: RefCell::default(),
            }
        }

        fn plan() -> Plan {
            Plan {
                repo: "r".into(),
                remote: "origin".into(),
                branch: "main".into(),
                expect: A.into(),
                head: C.into(),
            }
        }

        fn lint_landed(&self, sha: &str) {
            let cert = gate::cert::Cert::lint_only("r", tree_of(sha), sha, "sp-x", "t".into(), 1);
            gate::cert::write(&self.verdicts_dir(), &cert).unwrap();
        }

        fn pass(&self, sha: &str) {
            local_pass::record(self.run_dir(), Kind::FullSuite, sha, "t", "now").unwrap();
        }

        fn register(&self, digest: &str) -> spira_config::check_policy::CheckPolicy {
            let policy = round_policy(digest);
            *self.policy.borrow_mut() = Ok(Some(policy.clone()));
            policy
        }

        fn round_green(&self, sha: &str, policy: &spira_config::check_policy::CheckPolicy) {
            let mut cert =
                gate::cert::Cert::lint_only("r", tree_of(sha), sha, "sp-x", "t".into(), 1);
            cert.source = gate::cert::Source::Round;
            cert.suites = policy.round_check_record().join(",");
            cert.policy = policy.round_identity();
            cert.fixtures = policy
                .round_named_fixtures()
                .iter()
                .map(|f| (f.name.clone(), f.sha256.clone()))
                .collect();
            gate::cert::write(&self.verdicts_dir(), &cert).unwrap();
        }

        fn said(&self, what: &str) -> usize {
            self.calls
                .borrow()
                .iter()
                .filter(|c| c.starts_with(what))
                .count()
        }
    }

    impl Ground for Fake {
        fn run_dir(&self) -> &Path {
            self.dir.path()
        }
        fn queue_dir(&self) -> &Path {
            self.dir.path()
        }
        fn verdicts_dir(&self) -> PathBuf {
            self.dir.path().join("verdicts")
        }
        fn now(&self) -> u64 {
            7
        }
        fn target(&self, _: &str) -> Result<Target, String> {
            Ok(Target {
                dir: self.dir.path().to_path_buf(),
                remote: "origin".into(),
                branch: "main".into(),
                push_mode: true,
                unpublished: false,
                landref: Some("local/main".into()),
            })
        }
        fn rev(&self, _: &Path, rev: &str) -> Result<Option<String>, String> {
            Ok(match rev {
                "local/main" => Some(C.into()),
                r => r.strip_suffix("^{tree}").map(tree_of),
            })
        }
        fn ancestor(&self, _: &Path, a: &str, b: &str) -> Result<bool, String> {
            let order = [A, B, C];
            let at = |s: &str| order.iter().position(|o| *o == s);
            Ok(at(a) <= at(b))
        }
        fn log_range(&self, _: &Path, _: &str) -> Result<Vec<RangeCommit>, String> {
            Ok(vec![
                RangeCommit {
                    sha: C.into(),
                    parents: vec![B.into()],
                    subject: "spira: land sp-c".into(),
                },
                RangeCommit {
                    sha: B.into(),
                    parents: vec![A.into()],
                    subject: "spira: land sp-b".into(),
                },
            ])
        }
        fn remote_tip(&self, _: &Path, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(Some(self.remote.borrow().clone()))
        }
        fn fetch(&self, _: &Path, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn push_leased(&self, _: &Path, plan: &Plan) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("push {}", plan.head));
            if *self.remote.borrow() != plan.expect {
                return Err("stale info".into());
            }
            *self.remote.borrow_mut() = plan.head.clone();
            Ok(())
        }
        fn members(&self, _: &Path, _: &str, _: &str) -> Result<usize, String> {
            Ok(0)
        }
        fn fix_forward_live(&self, _: &str) -> bool {
            true
        }
        fn round_policy(
            &self,
            _: &str,
        ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
            self.policy.borrow().clone()
        }
        fn grep_files(&self, _: &Path, _: &str, _: &str, _: &str) -> Result<Vec<String>, String> {
            Ok(if self.reads_deny_list {
                vec![".github/workflows/ci.yml".into()]
            } else {
                vec![]
            })
        }
        fn read_at(&self, _: &Path, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(Some("run: echo ${{ vars.SPIRA_TEST_DENY_LIST }}".into()))
        }
        fn deny_snapshot(&self, _: u64) -> Result<String, String> {
            self.snapshot.clone()
        }
        fn variable_set(&self, _: &Path, name: &str, value: &str) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push(format!("variable {name}={value}"));
            Ok(())
        }
    }

    #[test_id(tqgijfu)]
    #[test]
    fn a_head_landed_by_lint_has_its_evidence_only_when_every_landing_since_a_pass_is_certified() {
        let f = Fake::new();
        let plan = Fake::plan();
        let missing = apply(&f, &plan, None).unwrap();
        assert!(
            matches!(missing, Outcome::Missing(Missing::Evidence { .. })),
            "{missing:?}"
        );
        f.lint_landed(C);
        assert!(
            matches!(apply(&f, &plan, None).unwrap(), Outcome::Missing(_)),
            "B is not certified"
        );
        f.lint_landed(B);
        assert!(matches!(
            apply(&f, &plan, None).unwrap(),
            Outcome::Settled { .. }
        ));
        assert_eq!(*f.remote.borrow(), C);
    }

    #[test_id(t6yooqa)]
    #[test]
    fn a_lint_certificate_is_no_evidence_where_the_policy_opts_out_of_lint() {
        for (lands_by_lint, publishes) in [(Some(false), false), (None, true)] {
            let f = Fake::new();
            let mut policy = f.register(&"a".repeat(64));
            policy.text_lands_by_lint = lands_by_lint;
            *f.policy.borrow_mut() = Ok(Some(policy.clone()));
            f.round_green(B, &policy);
            f.lint_landed(C);
            let got = apply(&f, &Fake::plan(), None).unwrap();
            if publishes {
                assert!(matches!(got, Outcome::Settled { .. }), "{got:?}");
            } else {
                let Outcome::Missing(Missing::Evidence { why, .. }) = got else {
                    panic!("{got:?}");
                };
                assert!(why.contains(&tree_of(C)), "{why}");
                assert_eq!(f.said("push"), 0);
            }
        }
    }

    #[test_id(tdd4qwx)]
    #[test]
    fn a_pass_on_an_earlier_commit_ends_the_walk_of_lint_certificates() {
        let f = Fake::new();
        f.lint_landed(C);
        f.pass(B);
        assert!(matches!(
            apply(&f, &Fake::plan(), None).unwrap(),
            Outcome::Settled { .. }
        ));
    }

    #[test_id(trp8xp9)]
    #[test]
    fn a_publication_is_settled_once_whoever_settles_it_and_again_adds_nothing() {
        let f = Fake::new();
        f.pass(C);
        for fresh in [true, false, false] {
            assert_eq!(
                apply(&f, &Fake::plan(), None).unwrap(),
                Outcome::Settled {
                    fresh,
                    overridden: None
                }
            );
        }
        assert_eq!(f.said("push"), 1);
        assert_eq!(settled_of(f.queue_dir(), "r").len(), 1);
        let log = std::fs::read_to_string(f.run_dir().join("landing.log")).unwrap();
        assert_eq!(log.matches("QUEUE PUBLISH_PUSH").count(), 1, "{log}");
    }

    #[test_id(tmytn3z)]
    #[test]
    fn the_deny_list_variable_is_written_before_the_update_and_a_snapshot_that_fails_writes_nothing(
    ) {
        let mut f = Fake::new();
        f.pass(C);
        f.reads_deny_list = true;
        apply(&f, &Fake::plan(), None).unwrap();
        assert_eq!(
            *f.calls.borrow(),
            ["variable SPIRA_TEST_DENY_LIST=deny", &format!("push {C}")]
        );

        let mut f = Fake::new();
        f.pass(C);
        f.reads_deny_list = true;
        f.snapshot = Err("registry busy".into());
        let why = apply(&f, &Fake::plan(), None).unwrap_err();
        assert!(
            why.contains("registry busy") && why.contains("nothing pushed"),
            "{why}"
        );
        assert!(f.calls.borrow().is_empty());
        assert_eq!(*f.remote.borrow(), A);
        assert!(settled_of(f.queue_dir(), "r").is_empty());
    }

    #[test_id(tckvz4a)]
    #[test]
    fn an_override_stands_in_for_a_pass_only_with_a_logged_reason() {
        let f = Fake::new();
        let over = Override {
            reason: Some("the ci is the only runner here".into()),
            who: "me".into(),
        };
        let out = apply(&f, &Fake::plan(), Some(&over)).unwrap();
        assert!(
            matches!(
                out,
                Outcome::Settled {
                    overridden: Some(_),
                    ..
                }
            ),
            "{out:?}"
        );
        let log = std::fs::read_to_string(f.run_dir().join("landing.log")).unwrap();
        assert!(log.contains("QUEUE PUBLISH_OVERRIDE"), "{log}");
    }

    #[test_id(t0kzccq)]
    #[test]
    fn a_remote_that_moved_to_another_ancestor_of_the_head_drops_the_plan_and_pushes_nothing() {
        let f = Fake::new();
        f.pass(C);
        *f.remote.borrow_mut() = B.into();
        assert_eq!(
            apply(&f, &Fake::plan(), None).unwrap(),
            Outcome::Dropped(Moved::Remote {
                expected: A.into(),
                actual: B.into()
            })
        );
        assert_eq!(f.said("push"), 0);
    }

    #[test_id(tdcnn4x)]
    #[test]
    fn a_stopped_publish_lane_holds_the_plan_and_nothing_is_pushed() {
        let f = Fake::new();
        f.pass(C);
        spira_config::scoped_stop::pause_repo(
            f.run_dir(),
            "r",
            &["publish".to_string()],
            "test",
            "held",
            "world stop",
            1,
        )
        .unwrap();
        assert!(matches!(
            apply(&f, &Fake::plan(), None).unwrap(),
            Outcome::Held(Hold::Stopped(_))
        ));
        assert_eq!(f.said("push"), 0);
    }

    #[test_id(tn3q8rx)]
    #[test]
    fn a_round_pass_earned_under_other_round_checks_is_no_evidence_and_the_current_one_publishes_once(
    ) {
        let f = Fake::new();
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let earned = f.register(&a);
        f.round_green(C, &earned);
        f.pass(C);
        f.register(&b);
        let out = apply(&f, &Fake::plan(), None).unwrap();
        let Outcome::Missing(Missing::Evidence { why, command }) = out else {
            panic!("{out:?}");
        };
        assert!(
            why.contains("fixture data") && why.contains(&tree_of(C)),
            "{why}"
        );
        assert!(command.contains("queue round certify"), "{command}");
        assert_eq!(f.said("push"), 0);
        assert!(settled_of(f.queue_dir(), "r").is_empty());

        f.round_green(C, &round_policy(&b));
        for fresh in [true, false] {
            assert_eq!(
                apply(&f, &Fake::plan(), None).unwrap(),
                Outcome::Settled {
                    fresh,
                    overridden: None
                }
            );
        }
        assert_eq!(f.said("push"), 1);
    }

    #[test_id(tfr8ykc)]
    #[test]
    fn a_lint_chain_ends_only_at_a_round_pass_in_force_never_at_a_full_suite_pass() {
        let f = Fake::new();
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        f.round_green(B, &round_policy(&a));
        f.pass(B);
        f.lint_landed(C);
        f.register(&b);
        let out = apply(&f, &Fake::plan(), None).unwrap();
        let Outcome::Missing(Missing::Evidence { why, command }) = out else {
            panic!("{out:?}");
        };
        assert!(
            why.contains(&tree_of(B)) && why.contains("fixture data"),
            "{why}"
        );
        assert!(command.contains("queue round certify"), "{command}");
        assert_eq!(f.said("push"), 0);

        f.round_green(B, &round_policy(&b));
        assert!(matches!(
            apply(&f, &Fake::plan(), None).unwrap(),
            Outcome::Settled { fresh: true, .. }
        ));
        assert_eq!(*f.remote.borrow(), C);
    }

    #[test_id(tj5hcv2)]
    #[test]
    fn a_policy_that_cannot_be_read_is_an_error_and_nothing_is_pushed_or_settled() {
        let f = Fake::new();
        f.pass(C);
        *f.policy.borrow_mut() = Err("unreadable".into());
        let why = apply(&f, &Fake::plan(), None).unwrap_err();
        assert!(why.contains("unreadable"), "{why}");
        assert_eq!(f.said("push"), 0);
        assert!(settled_of(f.queue_dir(), "r").is_empty());
    }

    #[test_id(tz2wpm6)]
    #[test]
    fn the_logged_override_still_stands_in_for_a_missing_round_pass() {
        let f = Fake::new();
        f.register(&"a".repeat(64));
        let over = Override {
            reason: Some("the round vm pool is down for the day".into()),
            who: "me".into(),
        };
        assert!(matches!(
            apply(&f, &Fake::plan(), Some(&over)).unwrap(),
            Outcome::Settled {
                overridden: Some(_),
                ..
            }
        ));
    }
}
