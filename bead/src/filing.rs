//! The filing contract `bead.sh` enforces, as one library both it and the content door call, so a
//! filing refused through one is refused through the other with the same text: the identity and
//! statute guards on a decision's text, a persona's build-spec and lane requirements, and the
//! refusal of a hand-set partition label.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use spira_config::RepoSection;

use crate::guard::Refusal;
use crate::verdicts::{Asked, ContractState, Verdicts};
use crate::{bdq, identity, lane_check, repos_by_name, statute, LaneCheck};

pub type Vars<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// The caller variables the contract reads, which a content request must carry. The lane
/// override is `bead.sh`'s alone: the door has none, so a lane the repo does not admit stays refused.
pub const VARS: &[&str] = &[
    identity::OVERRIDE_ENV,
    statute::OVERRIDE_ENV,
    CONTRACT_OVERRIDE_ENV,
];

/// Admits a filing for a repo that breaks the landing contract, and records why on the bead.
pub const CONTRACT_OVERRIDE_ENV: &str = "BEAD_CONTRACT_CONSIDERED";

/// The code of a refusal that is not one: the contract check for the filing's repo has not finished.
pub const STILL_RUNNING: i32 = 4;

/// The code of a refusal that says nothing about the filing: the contract check gave no verdict.
pub const UNCHECKED: i32 = 5;

/// Exit code `bead.sh` refuses a filing with.
const REFUSED: i32 = 2;

fn refuse(code: i32, text: impl Into<String>) -> Refusal {
    Refusal {
        code,
        text: format!("{}\n", text.into()),
    }
}

/// The `blocks` edges a new bead is filed with: the stack base, then each `--depends-on`, once each.
pub fn blockers(stack_after: Option<&str>, depends_on: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for b in stack_after
        .into_iter()
        .map(str::to_string)
        .chain(depends_on.iter().cloned())
    {
        if !out.contains(&b) {
            out.push(b);
        }
    }
    out
}

/// Writes `new_id`'s `blocks` edges through `dep_add(from, to)` (its exit code), then `promote`:
/// a row promoted from OPEN is claimable, so every edge is on it first. A failed edge is
/// reported with its repair and leaves the row unpromoted. Returns the edges' exit codes OR-ed.
pub fn edges_then_promote(
    new_id: &str,
    blockers: &[String],
    dep_add: &mut dyn FnMut(&str, &str) -> i32,
    promote: Option<&mut dyn FnMut()>,
) -> i32 {
    let mut rc = 0;
    for base in blockers {
        let r = dep_add(new_id, base);
        if r != 0 {
            eprintln!("bead: file: {new_id} filed but the blocks edge {new_id} -> {base} failed; add it: bead.sh dep add {new_id} {base}");
        }
        rc |= r;
    }
    if let (0, Some(promote)) = (rc, promote) {
        promote();
    }
    rc
}

/// The branch a `--submitted` filing owes the round, which finds members only by
/// `refs/heads/spira/<id>`. `git` takes the arguments after `git` and answers the exit code with
/// stdout on success, stderr otherwise.
pub struct SubmittedBranch<'a> {
    git: &'a mut dyn FnMut(&[&str]) -> (i32, String),
}

impl<'a> SubmittedBranch<'a> {
    pub fn new(git: &'a mut dyn FnMut(&[&str]) -> (i32, String)) -> Self {
        SubmittedBranch { git }
    }

    pub fn check(&mut self, root: &str, tip: &str) -> Result<(), String> {
        match (self.git)(&["-C", root, "cat-file", "-e", &format!("{tip}^{{commit}}")]).0 {
            0 => Ok(()),
            _ => Err(format!("{tip} is not a commit in {root}")),
        }
    }

    /// The full sha `raw` names: the lifecycle compares tips byte for byte.
    pub fn resolve(&mut self, root: &str, raw: &str) -> Result<String, String> {
        let (code, out) = (self.git)(&[
            "-C",
            root,
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{raw}^{{commit}}"),
        ]);
        let full = out.trim();
        if code != 0 || full.len() != 40 || !full.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("not an unambiguous commit in {root}"));
        }
        Ok(full.to_string())
    }

    /// Creates `refs/heads/spira/<id>` at `tip`. The empty old value makes git refuse a ref that
    /// exists, so an existing branch is never moved; one already at `tip` is success.
    pub fn create(&mut self, root: &str, id: &str, tip: &str) -> Result<(), String> {
        let name = format!("refs/heads/spira/{id}");
        let (code, refusal) = (self.git)(&["-C", root, "update-ref", &name, tip, ""]);
        if code == 0 {
            return Ok(());
        }
        let (found, held) = (self.git)(&["-C", root, "rev-parse", "--verify", "--quiet", &name]);
        match held.trim() {
            held if found == 0 && held == tip => Ok(()),
            held if found == 0 => Err(format!("{name} already points at {held}, not {tip}")),
            _ => Err(refusal.trim().to_string()),
        }
    }
}

/// The request id a content create is sent under: the same actor, argv and body give the same id,
/// so a resend or a second filing of the same bead is answered with the first one's result.
pub fn create_request_id(actor: &str, argv: &[String], body: Option<&str>) -> String {
    format!(
        "file:{}",
        digest(&[actor, &argv.join("\0"), body.unwrap_or_default()])
    )
}

/// The hex SHA-256 of `parts`, NUL-separated.
pub fn digest(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(parts.join("\0").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The exit a store answers when it cannot tell whether a write committed.
pub const CANNOT_TELL: i32 = 2;

/// The exit of [`create_or_find`] for a filing refused because the item holding its title is not
/// it. A caller prints no id and exits 2; it is apart from 2 itself, which says the store could not
/// tell.
pub const NOT_THIS_FILING: i32 = -1;

/// The exit of a filing that could not read what it needs: a retry may pass.
const UNREAD: i32 = 75;

/// What the store already holds for a filing, read before it creates.
#[derive(Debug, PartialEq)]
pub enum Prior {
    Absent,
    /// An earlier send of this filing made `id`.
    Retry {
        id: String,
        state: String,
    },
    /// The lines saying why nothing is filed, and the way on.
    Refused(String),
    /// The line saying what could not be read.
    Unread(String),
}

/// What a filing says of itself, for [`judge_prior`].
pub struct Filing<'a> {
    pub title: &'a str,
    /// The body the create would send.
    pub body: Option<&'a str>,
    /// The filing is an issue-match pass, whose way on is the item's own verb.
    pub issue_match_pass: bool,
}

/// Whether an item holding `held` was created with the body `sent`. The content door's create
/// guard records the same lines as the filing did, so the stored text may repeat `sent`'s head.
fn holds_body(held: &str, sent: &str) -> bool {
    held.trim_end()
        .strip_suffix(sent.trim_end())
        .is_some_and(|head| sent.starts_with(head))
}

/// Judges the items that hold `f`'s title, newest first. A live one holding its body is the retried
/// filing; a finished one, or one holding another body, refuses it. An item with no lifecycle row
/// has no state and counts as live.
pub fn judge_prior(
    f: &Filing,
    found: &[crate::Earlier],
    state_of: &mut dyn FnMut(&str) -> Result<Option<spira_store::lc_state::Row>, String>,
) -> Prior {
    let title = f.title;
    let mut holder = None;
    for item in found {
        let row = match state_of(&item.id) {
            Ok(row) => row,
            Err(why) => {
                return Prior::Unread(format!(
                    "bead: file: cannot tell what state {} is in, which already holds the title {title:?}: {why}; nothing was created; retry",
                    item.id
                ))
            }
        };
        let finished = row.as_ref().is_some_and(|r| r.terminal());
        if !finished && f.body.is_none_or(|b| holds_body(&item.body, b)) {
            return Prior::Retry {
                id: item.id.clone(),
                state: row.map_or("no lifecycle state".into(), |r| {
                    format!("state {}", r.state)
                }),
            };
        }
        holder.get_or_insert((item, row));
    }
    let Some((item, row)) = holder else {
        return Prior::Absent;
    };
    let id = &item.id;
    let finished = row.as_ref().is_some_and(|r| r.terminal());
    let working = row.as_ref().is_some_and(|r| r.working());
    let state = row.map_or("with no lifecycle state".into(), |r| {
        format!("in state {}", r.state)
    });
    let why = if finished {
        "is finished"
    } else {
        "holds another body"
    };
    let way = if f.issue_match_pass {
        let item = item
            .body
            .lines()
            .find_map(|l| l.strip_prefix("Item:"))
            .map_or("<item>", str::trim);
        format!("for a new pass: spira-lc work {item} issue-match file --again --actor <who>")
    } else if finished {
        "to file new work, file again under a title that says what is new".to_string()
    } else {
        let live = if working { " --live" } else { "" };
        format!("to add this text to it: bead.sh amend {id}{live} --append-body <file>")
    };
    let lost = match f.body {
        Some(_) => " and the body given was not recorded anywhere",
        None => "",
    };
    Prior::Refused(format!(
        "bead: file: refusing: {id}, {state}, already holds the title {title:?} and {why}; nothing was created{lost}\nbead: file: {way}"
    ))
}

/// What [`create_or_find`] asks of the store and the clock.
pub struct CreateDoor<'a> {
    pub prior: &'a mut dyn FnMut() -> Prior,
    pub create: &'a mut dyn FnMut() -> (i32, String),
    pub read: &'a mut dyn FnMut() -> crate::Readback,
    /// Blocks until the store files a bead, the door's write deadline passes, or filings cannot be heard.
    pub hear: &'a mut dyn FnMut() -> Heard,
    pub utc: &'a dyn Fn() -> String,
    pub say: &'a mut dyn FnMut(&str),
    /// The filing was asked for `--json`: a found id prints as the object a fresh create prints.
    pub json: bool,
}

/// What waiting for the store's next filing came to.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// A bead was filed: what every filing heard so far says of this filing's bead.
    Filing(crate::Readback),
    Deadline,
    /// Filings are not heard (no broker), so waiting on one would never end.
    Deaf,
}

/// What a read after a filing was heard says, given what the filings heard say: a listing that
/// answers with the bead or with several settles it, and one that does not leaves the filings heard.
fn settled(read: crate::Readback, heard: crate::Readback) -> crate::Readback {
    use crate::Readback::{Absent, Unreadable};
    match read {
        Absent | Unreadable => match heard {
            crate::Readback::Found(_) | crate::Readback::Ambiguous => heard,
            _ => read,
        },
        settled => settled,
    }
}

fn found_output(id: &str, json: bool) -> String {
    if json {
        format!("{{\"id\":\"{id}\"}}\n")
    } else {
        format!("{id}\n")
    }
}

/// A create whose reply may be lost. A bead `prior` finds to be this filing's own is reported, not
/// created again; a create the store could not answer is read back until it is found or the
/// deadline passes, because a write can commit after the client gave up. Returns exit and stdout.
pub fn create_or_find(title: Option<&str>, d: &mut CreateDoor) -> (i32, String) {
    let Some(title) = title else {
        return (d.create)();
    };
    match (d.prior)() {
        Prior::Absent => {}
        Prior::Retry { id, state } => {
            (d.say)(&format!("bead: file: nothing new was created: {id}, {state}, is an earlier send of this filing of {title:?}, reporting it as filed"));
            return (0, found_output(&id, d.json));
        }
        Prior::Refused(why) => {
            (d.say)(&why);
            return (NOT_THIS_FILING, String::new());
        }
        Prior::Unread(why) => {
            (d.say)(&why);
            return (UNREAD, String::new());
        }
    }
    let (code, out) = (d.create)();
    if crate::parse_created_id(&out).is_some() || !(code == 0 || code == CANNOT_TELL) {
        return (code, out);
    }
    let mut last = (d.read)();
    let mut deaf = false;
    while code == CANNOT_TELL && !matches!(last, crate::Readback::Found(_)) {
        match (d.hear)() {
            Heard::Filing(heard) => last = settled((d.read)(), heard),
            Heard::Deadline => break,
            Heard::Deaf => {
                deaf = true;
                break;
            }
        }
    }
    let deaf = if deaf {
        "; filings of the store could not be heard, so it was read once and not waited on"
    } else {
        ""
    };
    match last {
        crate::Readback::Found(found) => {
            (d.say)(&format!("bead: file: bd create exited {code} without an id; read back from the store: {found} exists, reporting it as filed"));
            (0, found_output(&found, d.json))
        }
        crate::Readback::Absent if code == CANNOT_TELL => {
            (d.say)(&format!("bead: file: bd create exited {CANNOT_TELL}; no bead titled {title:?} found by {}; it may still be written — bead-sweep gives it its row and edges if it is; look it up by title before filing again{deaf}", (d.utc)()));
            (code, out)
        }
        crate::Readback::Ambiguous if code == CANNOT_TELL => {
            (d.say)(&format!("bead: file: bd create exited {CANNOT_TELL}; the store holds several beads titled {title:?}, so whether this one was written is unknown; look them up before filing again{deaf}"));
            (code, out)
        }
        _ if code == CANNOT_TELL => {
            (d.say)(&format!("bead: file: bd create exited {CANNOT_TELL} and the store could not be read back; the bead may exist, so look it up by title {title:?} before filing again{deaf}"));
            (code, out)
        }
        _ => (code, out),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Persona {
    pub name: String,
    pub labels: Vec<String>,
    pub requires_build_spec: bool,
    /// Why the persona's predicate cannot be trusted; a filing for it is refused with this.
    pub unresolved: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statutes {
    Off,
    Registry { path: String, text: String },
    Unreadable(String),
}

impl Statutes {
    /// The registry at `path`; an empty path declares none, and an unreadable one refuses.
    pub fn at(path: &str) -> Statutes {
        if path.is_empty() {
            return Statutes::Off;
        }
        match std::fs::read_to_string(path) {
            Ok(text) => Statutes::Registry {
                path: path.to_string(),
                text,
            },
            Err(e) => Statutes::Unreadable(format!(
                "bead: refusing: cannot read the statute registry {path}: {e}"
            )),
        }
    }
}

/// What `repo-contract check <repo>` answered: its exit (`None` when it was killed) and output.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CheckRun {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

type Checker = Arc<dyn Fn(&str) -> Result<CheckRun, String> + Send + Sync>;

/// How the release's `repo-contract` is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub cached_shell: bool,
    pub bound: Duration,
}

/// The arguments that check `repo`; with `cached_shell` the check realises no dev shell.
pub fn checker_argv(repo: &str, cached_shell: bool) -> Vec<String> {
    std::iter::once("check")
        .chain(cached_shell.then_some("--cached-shell"))
        .chain([repo])
        .map(str::to_string)
        .collect()
}

/// The home repo, which is never checked, and the check run on any other.
#[derive(Clone)]
pub struct Contract {
    pub home_repo: String,
    /// `None` when the check is not the release's `repo-contract`.
    pub invocation: Option<Invocation>,
    check: Checker,
    memory: Option<Memory>,
}

type StateOf = Arc<dyn Fn(&str) -> Option<ContractState> + Send + Sync>;

#[derive(Clone)]
struct Memory {
    verdicts: Arc<Verdicts>,
    wait: Duration,
    state: StateOf,
}

/// The state a filing for `repo` is judged at when the process runs from a release: the
/// registered landing-ref commit, read from the ref files, and the registration and release.
/// `None` when either cannot be read without asking git, so nothing is remembered.
pub fn door_state(repo: &str) -> Option<ContractState> {
    use spira_config::repos::Column;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env(env, &spira_config::process::spira_home());
    let (root, base) = (reg.root(repo)?, reg.base(repo).filter(|b| !b.is_empty())?);
    let commit = spira_config::git_refs::sha_of(Path::new(&root), &base)?;
    let columns = [
        Column::Path,
        Column::Land,
        Column::Base,
        Column::Format,
        Column::Gate,
        Column::Lanes,
    ];
    let mut registration: Vec<String> = columns
        .into_iter()
        .map(|c| reg.field(repo, c).unwrap_or_default())
        .collect();
    registration.push(
        spira_config::release_env::release_root_for_process()
            .ok()?
            .display()
            .to_string(),
    );
    Some(ContractState {
        commit,
        registration: registration.join("\u{1f}"),
    })
}

impl std::fmt::Debug for Contract {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contract")
            .field("home_repo", &self.home_repo)
            .finish_non_exhaustive()
    }
}

impl Contract {
    pub fn new(
        home_repo: impl Into<String>,
        check: impl Fn(&str) -> Result<CheckRun, String> + Send + Sync + 'static,
    ) -> Contract {
        Contract {
            home_repo: home_repo.into(),
            invocation: None,
            check: Arc::new(check),
            memory: None,
        }
    }

    /// The installation's: the release's `repo-contract`, every clause, bounded.
    pub fn real(home_repo: impl Into<String>) -> Contract {
        // batch-job: a full check may realise a dev shell through nix; no request waits on it.
        Contract::installed(
            home_repo,
            Invocation {
                cached_shell: false,
                bound: Duration::from_secs(300),
            },
        )
    }

    /// The content door's: the check runs inside a request, so it realises no dev shell and is
    /// killed at `deadline`.
    pub fn door(home_repo: impl Into<String>, deadline: Duration) -> Contract {
        Contract::installed(
            home_repo,
            Invocation {
                cached_shell: true,
                bound: deadline,
            },
        )
    }

    /// How long a request waits on a check, when verdicts are remembered.
    pub fn remembers_for(&self) -> Option<Duration> {
        self.memory.as_ref().map(|m| m.wait)
    }

    /// Judges a filing on the last verdict recorded for its repo at `state`, and runs the check
    /// at most once per state, on a thread that outlives a request waiting `wait` for it.
    pub fn remembering(
        self,
        verdicts: Arc<Verdicts>,
        wait: Duration,
        state: impl Fn(&str) -> Option<ContractState> + Send + Sync + 'static,
    ) -> Contract {
        Contract {
            memory: Some(Memory {
                verdicts,
                wait,
                state: Arc::new(state),
            }),
            ..self
        }
    }

    fn installed(home_repo: impl Into<String>, invocation: Invocation) -> Contract {
        let Invocation {
            cached_shell,
            bound,
        } = invocation;
        let contract = Contract::new(home_repo, move |repo| {
            let exe = spira_config::release_env::tool("repo-contract")?;
            let mut check =
                spira_config::bounded::bounded_for(exe, &bound.as_secs_f64().to_string());
            if cached_shell {
                // Its git calls lead process groups of their own, with watchdogs that die with it.
                check.kill_tree();
            }
            let out = check
                .args(checker_argv(repo, cached_shell))
                .output()
                .map_err(|e| format!("cannot run repo-contract: {e}"))?;
            Ok(CheckRun {
                code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        });
        Contract {
            invocation: Some(invocation),
            ..contract
        }
    }

    /// Admits everything.
    pub fn none() -> Contract {
        Contract::new("", |_| {
            Ok(CheckRun {
                code: Some(0),
                ..Default::default()
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub personas: Vec<Persona>,
    pub repos: BTreeMap<String, RepoSection>,
    pub identity: BTreeMap<String, Vec<String>>,
    pub statutes: Statutes,
    pub contract: Contract,
}

/// What text written onto an existing bead is judged by. No persona or rune is read for it.
#[derive(Debug, Clone)]
pub struct TextPolicy {
    pub identity: BTreeMap<String, Vec<String>>,
    pub statutes: Statutes,
}

impl TextPolicy {
    pub fn none() -> TextPolicy {
        TextPolicy {
            identity: BTreeMap::new(),
            statutes: Statutes::Off,
        }
    }

    /// The files the registered keys `SPIRA_REPO_IDENTITY` and `SPIRA_STATUTE_GUARDS` name.
    pub fn load(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<TextPolicy, String> {
        let identity = Some(cfg("SPIRA_REPO_IDENTITY")?)
            .filter(|p| !p.is_empty())
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| identity::parse(&t))
            .unwrap_or_default();
        Ok(TextPolicy {
            identity,
            statutes: Statutes::at(&cfg("SPIRA_STATUTE_GUARDS")?),
        })
    }
}

impl Policy {
    /// No persona, so nothing is a filing.
    pub fn none() -> Policy {
        Policy {
            personas: vec![],
            repos: BTreeMap::new(),
            identity: BTreeMap::new(),
            statutes: Statutes::Off,
            contract: Contract::none(),
        }
    }

    /// The installation's policy: the personas under `home`'s runes, and the files the
    /// registered keys `SPIRA_REPO_MAP`, `SPIRA_REPO_IDENTITY` and `SPIRA_STATUTE_GUARDS` name.
    pub fn load(
        home: &Path,
        cfg: &dyn Fn(&str) -> Result<String, String>,
        contract: Contract,
    ) -> Result<Policy, String> {
        let repos = Some(cfg("SPIRA_REPO_MAP")?)
            .filter(|p| !p.is_empty())
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| repos_by_name(&t))
            .unwrap_or_default();
        let TextPolicy { identity, statutes } = TextPolicy::load(cfg)?;
        Ok(Policy {
            personas: personas(home),
            repos,
            identity,
            statutes,
            contract,
        })
    }

    /// [`Policy::load`], read again only when a file it reads changed: the runes dir and each
    /// rune, `SPIRA_REPO_MAP`, `SPIRA_REPO_IDENTITY` and `SPIRA_STATUTE_GUARDS`. The contract
    /// is the caller's, so a hit carries the one passed in.
    pub fn load_cached(
        cache: &PolicyCache,
        home: &Path,
        cfg: &dyn Fn(&str) -> Result<String, String>,
        contract: Contract,
    ) -> Result<Policy, String> {
        let stamp = PolicyStamp::of(home, cfg)?;
        let mut slot = cache.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, policy)) = slot.as_ref() {
            if *seen == stamp {
                return Ok(Policy {
                    contract,
                    ..policy.clone()
                });
            }
        }
        let policy = Policy::load(home, cfg, contract)?;
        *slot = Some((stamp, policy.clone()));
        Ok(policy)
    }

    /// The persona a create is filed for: the most specific one whose whole predicate the
    /// labels carry. `None` when the labels name no persona's partition.
    pub fn persona_of(&self, labels: &[String]) -> Option<&Persona> {
        self.personas
            .iter()
            .filter(|p| !p.labels.is_empty() && p.labels.iter().all(|l| labels.contains(l)))
            .max_by_key(|p| p.labels.len())
    }

    /// Every partition label some persona's predicate carries.
    pub fn partitions(&self) -> Vec<String> {
        let rows: Vec<(String, String)> = self
            .personas
            .iter()
            .map(|p| (p.name.clone(), p.labels.join(",")))
            .collect();
        crate::runes_partitions(&rows, "")
    }
}

/// What [`Policy::load_cached`] last loaded, and the stamp of the files it read.
#[derive(Default)]
pub struct PolicyCache(std::sync::Mutex<Option<(PolicyStamp, Policy)>>);

type FileStamp = (
    std::path::PathBuf,
    Option<std::time::SystemTime>,
    Option<u64>,
);

#[derive(PartialEq)]
struct PolicyStamp {
    home: std::path::PathBuf,
    files: Vec<FileStamp>,
}

impl PolicyStamp {
    fn of(
        home: &Path,
        cfg: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<PolicyStamp, String> {
        let stat = |p: std::path::PathBuf| {
            let m = std::fs::metadata(&p).ok();
            (
                p,
                m.as_ref().and_then(|m| m.modified().ok()),
                m.map(|m| m.len()),
            )
        };
        let dir = spira_config::runes::runes_dir(home);
        let mut files = vec![stat(dir.clone())];
        let mut runes: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("rune"))
            .collect();
        runes.sort();
        files.extend(runes.into_iter().map(stat));
        for key in [
            "SPIRA_REPO_MAP",
            "SPIRA_REPO_IDENTITY",
            "SPIRA_STATUTE_GUARDS",
        ] {
            let v = cfg(key)?;
            files.push(stat(std::path::PathBuf::from(v)));
        }
        Ok(PolicyStamp {
            home: home.to_path_buf(),
            files,
        })
    }
}

fn personas(home: &Path) -> Vec<Persona> {
    let dir = spira_config::runes::runes_dir(home);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().and_then(|x| x.to_str()) == Some("rune"))
                .then(|| p.file_stem().and_then(|s| s.to_str()).map(str::to_string))
                .flatten()
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let requires_build_spec =
                spira_config::runes::rune_get(home, &name, "RUNE_REQUIRES_BUILD_SPEC", "") == "1";
            let (labels, unresolved) = match spira_config::runes::rune_predicate(home, &name) {
                Ok(p) => (p.labels, None),
                Err(e) => (
                    spira_config::runes::rune_get(home, &name, "RUNE_LABELS", ""),
                    Some(e.to_string()),
                ),
            };
            Persona {
                labels: labels
                    .split(',')
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect(),
                name,
                requires_build_spec,
                unresolved,
            }
        })
        .collect()
}

/// The labels `bead.sh file --for <persona> --repo <repo>` files a work bead under: the
/// persona's predicate and the repo. A persona that does not resolve is refused as `bead.sh` refuses it.
pub fn work_labels(home: &Path, persona: &str, repo: &str) -> Result<String, String> {
    if !spira_config::runes::runes_dir(home)
        .join(format!("{persona}.rune"))
        .is_file()
    {
        return Err(format!("bead: no such persona: {persona}"));
    }
    let predicate =
        spira_config::runes::rune_predicate(home, persona).map_err(|e| format!("bead: {e}"))?;
    if predicate.labels.is_empty() {
        return Err(format!("bead: persona {persona} has no partition labels"));
    }
    Ok(crate::work_labels(&predicate.labels, repo))
}

/// The identity guard on `text` filed for `repo`: `Ok(Some(line))` is the line to record on
/// the bead when the named override admitted another repo's terms.
pub fn identity_guard(
    registry: &BTreeMap<String, Vec<String>>,
    repo: &str,
    text: &str,
    vars: &Vars,
) -> Result<Option<String>, Refusal> {
    let hits = identity::foreign_terms(registry, repo, text);
    if hits.is_empty() {
        return Ok(None);
    }
    match identity::override_reason(vars(identity::OVERRIDE_ENV)) {
        Some(why) => Ok(Some(identity::recorded_line(&why))),
        None => Err(refuse(REFUSED, identity::refusal(repo, &hits))),
    }
}

/// The contract guard on a filing for `repo` carrying `labels`: `Ok(Some(line))` is the line to
/// record on the bead when the named override admitted a repo that breaks the contract.
pub fn contract_guard(
    repo: &str,
    labels: &[String],
    contract: &Contract,
    vars: &Vars,
) -> Result<Option<String>, Refusal> {
    if repo == contract.home_repo
        || labels
            .iter()
            .any(|l| l == spira_config::scoped_stop::CONTRACT_FIX_LABEL)
    {
        return Ok(None);
    }
    let exits = format!(
        "bring it in line with `repo-contract scaffold {repo}` filed as `bead.sh file ... --contract-fix`, or set {CONTRACT_OVERRIDE_ENV}=\"<why>\" to file anyway"
    );
    let settled = match &contract.memory {
        None => (contract.check)(repo),
        Some(m) => {
            let state = (m.state)(repo);
            let (check, name) = (contract.check.clone(), repo.to_string());
            match m
                .verdicts
                .ask(repo, state.as_ref(), m.wait, move || check(&name))
            {
                Asked::Settled(settled) => settled,
                Asked::StillRunning => {
                    let at = state
                        .map(|s| format!(" at {}", s.commit.chars().take(12).collect::<String>()))
                        .unwrap_or_default();
                    let headline = format!("cannot tell whether {repo} meets the landing contract: the contract check for {repo}{at} is still running; file again once it finishes");
                    return match identity::override_reason(vars(CONTRACT_OVERRIDE_ENV)) {
                        Some(why) => Ok(Some(format!("Contract considered: {why}\n{headline}"))),
                        None => Err(refuse(STILL_RUNNING, format!("bead: refusing: {headline}"))),
                    };
                }
            }
        }
    };
    let mut code = REFUSED;
    let (headline, detail) = match settled {
        Err(e) => {
            code = UNCHECKED;
            (
                format!("cannot tell whether {repo} meets the landing contract: {e}"),
                String::new(),
            )
        }
        Ok(run) => {
            let not_met: Vec<&str> = run
                .stdout
                .lines()
                .filter(|l| l.starts_with("not met "))
                .collect();
            match run.code {
                Some(0) => return Ok(None),
                Some(1) if !not_met.is_empty() => (
                    format!("{repo} does not meet the landing contract"),
                    format!("{}\n", not_met.join("\n")),
                ),
                other => {
                    code = UNCHECKED;
                    let gave = match other {
                        None => "no exit code".to_string(),
                        Some(1) => "exit 1 naming no clause".to_string(),
                        Some(c) => format!("exit {c}"),
                    };
                    (format!("cannot tell whether {repo} meets the landing contract: repo-contract check gave {gave}"), format!("{}{}", run.stdout, run.stderr))
                }
            }
        }
    };
    match identity::override_reason(vars(CONTRACT_OVERRIDE_ENV)) {
        Some(why) => Ok(Some(
            format!("Contract considered: {why}\n{headline}\n{detail}")
                .trim_end()
                .to_string(),
        )),
        None => Err(refuse(
            code,
            format!("bead: refusing: {headline}\n{detail}bead: {exits}"),
        )),
    }
}

/// What the statute guard made of a text it admitted: the line to record, and what to show.
#[derive(Debug, PartialEq, Default)]
pub struct StatuteNote {
    pub line: Option<String>,
    pub shown: String,
}

pub fn statute_guard(statutes: &Statutes, text: &str, vars: &Vars) -> Result<StatuteNote, Refusal> {
    let (path, registry) = match statutes {
        Statutes::Off => return Ok(StatuteNote::default()),
        Statutes::Unreadable(why) => return Err(refuse(1, why)),
        Statutes::Registry { path, text } => (path, text),
    };
    let hits = statute::check(registry, text)
        .map_err(|e| refuse(1, format!("bead: refusing: statute registry {path}: {e}")))?;
    if hits.is_empty() {
        return Ok(StatuteNote::default());
    }
    if !hits.iter().any(|h| h.refuses) {
        return Ok(StatuteNote {
            line: Some(statute::recorded_line(&hits, None)),
            shown: statute::shown(&hits),
        });
    }
    match statute::override_reason(vars(statute::OVERRIDE_ENV)) {
        Some(why) => Ok(StatuteNote {
            line: Some(statute::recorded_line(&hits, Some(&why))),
            shown: statute::shown(&hits),
        }),
        None => Err(refuse(REFUSED, statute::refusal(&hits))),
    }
}

/// A persona that requires a build spec is refused a body that names none.
pub fn build_spec_guard(persona: &str, body: &str) -> Result<(), Refusal> {
    if crate::has_build_spec(body) {
        return Ok(());
    }
    Err(refuse(
        REFUSED,
        format!(
            "bead: refusing: a bead for {persona} must name what to build under a `{}` heading: the deliverable, the component it lives in and the behaviour that changes. A bead that states only a problem or an outcome is design work: file it --for spike, which returns a proposed build spec for approval.",
            crate::BUILD_HEADING
        ),
    ))
}

/// A persona that requires a build spec is refused a body that deletes a detector, alarm, alert
/// or sender without naming the item that builds its replacement (`crate::retires`). `item` is the
/// bead a body is stored on, with the ids it already waits on, `None` for a create. The ids the
/// body names are returned.
pub fn retires_guard(
    persona: &Persona,
    title: Option<&str>,
    body: &str,
    item: Option<(&str, &[String])>,
    lookup: &dyn Fn(&str) -> Option<crate::ShowRow>,
) -> Result<Vec<String>, Refusal> {
    if !persona.requires_build_spec {
        return Ok(Vec::new());
    }
    let retired = crate::retires::judge(title, body)
        .map_err(|why| refuse(REFUSED, format!("bead: {why}")))?;
    let exists = |id: &str| lookup(id).is_some();
    let waits = item.map(|(_, w)| w);
    if let Some(why) =
        crate::retires::replacement_refusal(item.map(|(i, _)| i), &retired, &exists, waits)
    {
        return Err(refuse(REFUSED, format!("bead: {why}")));
    }
    Ok(crate::retires::ids(&retired))
}

fn awaiting(ids: &[String]) -> Vec<String> {
    ids.iter()
        .map(|i| format!("{}{i}", crate::retires::AWAITS_LANDED_PREFIX))
        .collect()
}

/// Refuses a hand-written `awaits-landed:` label on any write: only the body-judging path sets it.
pub fn awaiting_label_refusal(args: &[String]) -> Option<Refusal> {
    let prefix = crate::retires::AWAITS_LANDED_PREFIX;
    let named = value(
        args,
        &["--labels", "--label", "-l", "--add-label", "--remove-label"],
    )
    .iter()
    .flat_map(|v| v.split(','))
    .any(|l| l.trim().starts_with(prefix))
        || matches!(args, [l, verb, _, label, ..]
            if l == "label" && matches!(verb.as_str(), "add" | "remove" | "rm") && label.starts_with(prefix));
    named.then(|| {
        refuse(
            REFUSED,
            format!("bead: refusing: an `{prefix}<id>` label holds an item for the replacement its `Retires:` line names, and only a body that names one sets it; amend the body (and `bead.sh dep add` the edge) to change what the item waits on"),
        )
    })
}

/// A create's `-l` list with `add` joined to it.
fn with_labels(args: &mut Vec<String>, add: &[String]) {
    if add.is_empty() {
        return;
    }
    let joined = add.join(",");
    for i in 0..args.len() {
        if matches!(args[i].as_str(), "--labels" | "--label" | "-l") && i + 1 < args.len() {
            args[i + 1] = format!("{},{joined}", args[i + 1]);
            return;
        }
        if let Some(v) = ["--labels=", "--label="]
            .iter()
            .find_map(|p| args[i].strip_prefix(p))
        {
            args[i] = format!("--labels={v},{joined}");
            return;
        }
    }
    args.push("-l".into());
    args.push(joined);
}

/// The labels of a body stored on `item` that hold it for its replacements, as flags on the
/// update that stores it: those it names that it does not carry, and those it carries no more.
fn retire_labels(args: &mut Vec<String>, named: &[String], carried: &[String]) {
    let wanted = awaiting(named);
    let held: Vec<String> = carried
        .iter()
        .filter(|l| l.starts_with(crate::retires::AWAITS_LANDED_PREFIX))
        .cloned()
        .collect();
    for l in wanted.iter().filter(|l| !held.contains(l)) {
        args.extend(["--add-label".to_string(), l.clone()]);
    }
    for l in held.iter().filter(|l| !wanted.contains(l)) {
        args.extend(["--remove-label".to_string(), l.clone()]);
    }
}

pub fn lane_guard(
    persona: &Persona,
    repo: &str,
    repos: &BTreeMap<String, RepoSection>,
    override_set: bool,
) -> Result<(), Refusal> {
    match lane_check(&persona.labels.join(","), repo, repos, override_set) {
        LaneCheck::Admitted => Ok(()),
        LaneCheck::Refused(msg) => Err(refuse(REFUSED, msg)),
    }
}

/// `bead.sh label`'s refusal of a hand-set partition label: it derives those from the
/// persona's own predicate, so a hand-set one can disagree with it.
pub fn partition_label(verb: &str, label: &str, partitions: &[String]) -> Result<(), Refusal> {
    if partitions.iter().any(|p| p == label) || label.starts_with("rune:") {
        return Err(refuse(1, format!("bead: label {verb}: refusing — {label} is a partition label; `bead.sh file --for <persona>` derives those from the persona's own predicate, so a hand-set one can disagree with it")));
    }
    Ok(())
}

/// `label add|remove <id> <label>` on the door.
pub fn label_write(args: &[String], policy: &Policy) -> Result<(), Refusal> {
    match args {
        [l, verb, _, label, ..] if l == "label" && (verb == "add" || verb == "remove") => {
            partition_label(verb, label, &policy.partitions())
        }
        _ => Ok(()),
    }
}

fn value<'a>(args: &'a [String], long: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if long.contains(&a.as_str()) {
            out.extend(it.next().map(String::as_str));
        } else if let Some(v) = long.iter().find_map(|l| a.strip_prefix(&format!("{l}="))) {
            out.push(v);
        }
    }
    out
}

/// The labels a create's argv sends, as the store keeps them.
pub fn labels_of(args: &[String]) -> Vec<String> {
    value(args, &["--labels", "--label", "-l"])
        .iter()
        .flat_map(|v| v.split(','))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// The text ahead of a write's body: the lines the guards record, blank-line separated.
fn prefixed(lines: &[String], body: &str) -> String {
    lines.iter().map(|l| format!("{l}\n\n")).collect::<String>() + body
}

/// The text `args` writes: the request body, else the `--description` argument.
fn text_of(args: &[String], body: &Option<String>) -> String {
    body.clone().unwrap_or_else(|| {
        value(args, &["--description", "-d"])
            .last()
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

fn put_text(args: &mut [String], body: &mut Option<String>, text: String) {
    if body.is_some() {
        *body = Some(text);
    } else if let Some(i) = args.iter().position(|a| a == "--description" || a == "-d") {
        if let Some(v) = args.get_mut(i + 1) {
            *v = text;
        }
    }
}

/// What a persona's filing must satisfy once its text is admitted: the build spec, then the lane.
pub fn persona_guards(
    persona: &Persona,
    repo: &str,
    body: &str,
    repos: &BTreeMap<String, RepoSection>,
    lane_override: bool,
) -> Result<(), Refusal> {
    if persona.requires_build_spec {
        build_spec_guard(&persona.name, body)?;
    }
    lane_guard(persona, repo, repos, lane_override)
}

/// The contract on a create that files a persona's work, in `bead.sh file`'s order: identity,
/// statute, a repo, the build spec, the lane. Lines the guards record are put ahead of the
/// description; the returned text is what to log. A create that names no persona's partition is
/// not a filing and is let through.
pub fn create(
    args: &mut Vec<String>,
    body: &mut Option<String>,
    policy: &Policy,
    vars: &Vars,
    lookup: &dyn Fn(&str) -> Option<crate::ShowRow>,
) -> Result<String, Refusal> {
    if !bdq::is_create(args) {
        return Ok(String::new());
    }
    let labels = labels_of(args);
    let Some(persona) = policy.persona_of(&labels) else {
        return Ok(String::new());
    };
    let repo = labels
        .iter()
        .find_map(|l| l.strip_prefix("repo:"))
        .map(str::to_string);
    let (title, _, _) = bdq::create_fields(args);
    let text = text_of(args, body);
    let mut recorded = Vec::new();

    if let Some(repo) = &repo {
        if let Some(line) =
            identity_guard(&policy.identity, repo, &format!("{title}\n{text}"), vars)?
        {
            recorded.insert(0, line);
        }
    }
    let judged = prefixed(&recorded, &text);
    let note = statute_guard(&policy.statutes, &format!("{title}\n{judged}"), vars)?;
    if let Some(line) = note.line {
        recorded.insert(0, line);
    }
    if let Some(why) = &persona.unresolved {
        return Err(refuse(REFUSED, format!("bead: {why}")));
    }
    let Some(repo) = repo else {
        return Err(refuse(REFUSED, "bead: --repo <name> required"));
    };
    persona_guards(persona, &repo, &text, &policy.repos, false)?;
    let retired = retires_guard(persona, Some(&title), &text, None, lookup)?;
    with_labels(args, &awaiting(&retired));
    if let Some(line) = contract_guard(&repo, &labels, &policy.contract, vars)? {
        recorded.insert(0, line);
    }
    if !recorded.is_empty() {
        put_text(args, body, prefixed(&recorded, &text));
    }
    Ok(note.shown)
}

/// What a description written onto an existing bead owes the `Retires:` rule: the body is judged
/// whole and the update carries the labels that hold the item for the replacements it names. A
/// bead no persona that requires a build spec files is let through.
pub fn retires_on_update(
    args: &mut Vec<String>,
    body: &Option<String>,
    policy: &dyn Fn() -> Result<Policy, Refusal>,
    lookup: &dyn Fn(&str) -> Option<crate::ShowRow>,
) -> Result<(), Refusal> {
    let writes =
        args.first().is_some_and(|v| v == "update") && args.iter().any(|a| a == "--body-file");
    let (Some(id), Some(body)) = (args.get(1).cloned(), body.as_deref().filter(|_| writes)) else {
        return Ok(());
    };
    let Some(row) = lookup(&id) else {
        return Ok(());
    };
    let held = row
        .labels
        .iter()
        .any(|l| l.starts_with(crate::retires::AWAITS_LANDED_PREFIX));
    if !held && matches!(crate::retires::judge(None, body), Ok(r) if r.is_empty()) {
        return Ok(());
    }
    let policy = policy()?;
    let Some(persona) = policy.persona_of(&row.labels) else {
        return Ok(());
    };
    let named = retires_guard(persona, None, body, Some((&id, &row.blocks)), lookup)?;
    if persona.requires_build_spec {
        retire_labels(args, &named, &row.labels);
    }
    Ok(())
}

/// The guards on text written to an existing bead, `bead.sh amend`'s: a `note` or a
/// description replacement. `repo` is the bead's own repo label.
pub fn amend_text(
    args: &mut [String],
    body: &mut Option<String>,
    repo: &dyn Fn(&str) -> Option<String>,
    policy: &TextPolicy,
    vars: &Vars,
) -> Result<String, Refusal> {
    let writes_description =
        args.first().is_some_and(|v| v == "update") && args.iter().any(|a| a == "--body-file");
    let (id, text, in_arg) = match args {
        [v, id, text, ..] if v == "note" && body.is_none() => (id.clone(), text.clone(), true),
        [v, id, ..] if v == "note" || writes_description => {
            (id.clone(), body.clone().unwrap_or_default(), false)
        }
        _ => return Ok(String::new()),
    };
    let mut recorded = Vec::new();
    if let Some(repo) = repo(&id) {
        if let Some(line) = identity_guard(&policy.identity, &repo, &text, vars)? {
            recorded.push(line);
        }
    }
    let note = statute_guard(&policy.statutes, &prefixed(&recorded, &text), vars)?;
    if let Some(line) = note.line {
        recorded.insert(0, line);
    }
    if !recorded.is_empty() {
        let text = prefixed(&recorded, &text);
        if in_arg {
            args[2] = text;
        } else {
            *body = Some(text);
        }
    }
    Ok(note.shown)
}

#[cfg(test)]
mod tests {
    #[test_id(tlg04fv)]
    #[test]
    fn the_build_spec_refusal_asks_for_the_deliverable_the_component_and_the_behaviour() {
        let Err(refusal) = super::build_spec_guard("builder", "Only an outcome.\n") else {
            panic!("accepted")
        };
        let said = format!("{refusal:?}");
        for want in ["the deliverable", "the component", "the behaviour"] {
            assert!(said.contains(want), "no {want:?} in {said}");
        }
    }

    #[test_id(tt0t8hc)]
    #[test]
    fn a_body_with_outcome_context_build_and_acceptance_passes_the_build_spec_guard() {
        let body = "## Outcome\n\nX.\n\n## Context\n\nY.\n\n## Build\n\nA proxy in the gateway component that retries on timeout.\n\nConstraint: no new config key.\n\n## Acceptance\n\nZ.\n";
        assert_eq!(super::build_spec_guard("builder", body), Ok(()));
    }

    #[test_id(td1v8rf)]
    #[test]
    fn depends_on_edges_are_written_before_the_row_is_promoted() {
        let calls = std::cell::RefCell::new(Vec::<String>::new());
        let blockers = blockers(None, &["sp-a".to_string(), "sp-b".to_string()]);
        let rc = edges_then_promote(
            "sp-new",
            &blockers,
            &mut |from, to| {
                calls
                    .borrow_mut()
                    .push(format!("dep add {from} {to} --type blocks"));
                0
            },
            Some(&mut || calls.borrow_mut().push("promote-filed sp-new".to_string())),
        );
        assert_eq!(rc, 0);
        assert_eq!(
            *calls.borrow(),
            [
                "dep add sp-new sp-a --type blocks",
                "dep add sp-new sp-b --type blocks",
                "promote-filed sp-new"
            ]
        );
    }

    #[test_id(tjmbsr7)]
    #[test]
    fn a_failed_edge_leaves_the_row_unpromoted_and_stack_and_depends_share_one_edge() {
        let promoted = std::cell::Cell::new(false);
        let rc = edges_then_promote(
            "sp-new",
            &["sp-a".to_string()],
            &mut |_, _| 1,
            Some(&mut || promoted.set(true)),
        );
        assert_eq!(rc, 1);
        assert!(!promoted.get());
        assert_eq!(
            blockers(Some("sp-a"), &["sp-a".to_string(), "sp-b".to_string()]),
            ["sp-a", "sp-b"]
        );
    }

    use super::*;

    /// A git that records each call and answers from a script of (subcommand, exit, output).
    fn fake_git<'a>(
        calls: &'a mut Vec<String>,
        script: &'a [(&'a str, i32, &'a str)],
    ) -> impl FnMut(&[&str]) -> (i32, String) + 'a {
        move |args| {
            calls.push(args.join("\u{1f}"));
            script
                .iter()
                .find(|(verb, _, _)| args.get(2) == Some(verb))
                .map_or((0, String::new()), |(_, code, out)| {
                    (*code, out.to_string())
                })
        }
    }

    const TIP: &str = "1111111111111111111111111111111111111111";
    const OTHER: &str = "2222222222222222222222222222222222222222";

    #[test_id(tb2uhaq)]
    #[test]
    fn the_tip_check_passes_a_commit_and_refuses_anything_else_naming_the_tip() {
        let mut calls = Vec::new();
        assert_eq!(
            SubmittedBranch::new(&mut fake_git(&mut calls, &[])).check("co", TIP),
            Ok(())
        );
        assert_eq!(
            calls,
            [["-C", "co", "cat-file", "-e", &format!("{TIP}^{{commit}}")].join("\u{1f}")]
        );
        let mut calls = Vec::new();
        let e = SubmittedBranch::new(&mut fake_git(&mut calls, &[("cat-file", 128, "fatal")]))
            .check("co", TIP)
            .unwrap_err();
        assert!(e.contains(TIP) && e.contains(" co"), "{e}");
    }

    #[test_id(tbw8ywc)]
    #[test]
    fn the_branch_is_created_only_where_no_ref_exists() {
        let mut calls = Vec::new();
        assert_eq!(
            SubmittedBranch::new(&mut fake_git(&mut calls, &[])).create("co", "sp-x", TIP),
            Ok(())
        );
        assert_eq!(
            calls,
            [["-C", "co", "update-ref", "refs/heads/spira/sp-x", TIP, ""].join("\u{1f}")]
        );
    }

    #[test_id(tnep02i)]
    #[test]
    fn a_tip_resolves_to_the_one_full_sha_it_names_or_is_refused() {
        let full = format!("{TIP}\n");
        let mut calls = Vec::new();
        assert_eq!(
            SubmittedBranch::new(&mut fake_git(
                &mut calls,
                &[("rev-parse", 0, full.as_str())]
            ))
            .resolve("co", "1111111"),
            Ok(TIP.into())
        );
        assert_eq!(
            calls,
            [[
                "-C",
                "co",
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                "1111111^{commit}"
            ]
            .join("\u{1f}")]
        );
        for (code, out) in [(1, TIP), (0, "1111111"), (0, "")] {
            let mut calls = Vec::new();
            assert!(
                SubmittedBranch::new(&mut fake_git(&mut calls, &[("rev-parse", code, out)]))
                    .resolve("co", "x")
                    .is_err(),
                "{code} {out:?}"
            );
        }
    }

    #[test_id(tr6ld2y)]
    #[test]
    fn an_existing_branch_at_the_tip_is_success_and_one_elsewhere_is_never_moved() {
        let at = format!("{TIP}\n");
        let mut calls = Vec::new();
        let script = [("update-ref", 128, "exists"), ("rev-parse", 0, at.as_str())];
        assert_eq!(
            SubmittedBranch::new(&mut fake_git(&mut calls, &script)).create("co", "sp-x", TIP),
            Ok(())
        );

        let mut calls = Vec::new();
        let script = [("update-ref", 128, "exists"), ("rev-parse", 0, OTHER)];
        let e = SubmittedBranch::new(&mut fake_git(&mut calls, &script))
            .create("co", "sp-x", TIP)
            .unwrap_err();
        assert!(e.contains(TIP) && e.contains(OTHER), "{e}");
        assert_eq!(
            calls.iter().filter(|c| c.contains("update-ref")).count(),
            1,
            "{calls:?}"
        );
    }

    #[test_id(tbgsby6)]
    #[test]
    fn a_refused_branch_that_does_not_exist_reports_what_git_said() {
        let mut calls = Vec::new();
        let script = [
            ("update-ref", 128, "fatal: cannot lock\n"),
            ("rev-parse", 1, ""),
        ];
        assert_eq!(
            SubmittedBranch::new(&mut fake_git(&mut calls, &script)).create("co", "sp-x", TIP),
            Err("fatal: cannot lock".into())
        );
    }

    #[test_id(tcj6x76)]
    #[test]
    fn a_lane_written_to_a_repo_table_is_admitted_by_the_lane_check() {
        let dir = testkit::TempDir::new("bead-lane-mirror");
        let map = dir.path().join("mirrored.rows");
        std::fs::write(&map, "home | /srv/home | push | origin/main |  |  | plan\n").unwrap();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_REPO_MAP", &map.to_string_lossy())],
        );
        spira_config::set_paths_in_file(
            &toml,
            &[(
                "repo.home",
                r#"{"path":"/srv/home","mode":"push","base":"origin/main","lanes":["plan"]}"#,
            )],
            spira_config::writers::Writer::Program,
        )
        .unwrap();
        spira_config::set_paths_in_file(
            &toml,
            &[("repo.home.lanes", r#"["plan","incident"]"#)],
            spira_config::writers::Writer::Program,
        )
        .unwrap();
        let cfg = |key: &str| {
            Ok(if key == "SPIRA_REPO_MAP" {
                map.display().to_string()
            } else {
                String::new()
            })
        };
        let policy = Policy::load(dir.path(), &cfg, Contract::none()).unwrap();
        match crate::lane_check("incident", "home", &policy.repos, false) {
            crate::LaneCheck::Admitted => {}
            crate::LaneCheck::Refused(why) => panic!("{why}"),
        }
    }

    #[test_id(tuhkcg9)]
    #[test]
    fn a_second_load_reads_nothing_until_a_policy_file_changes() {
        let dir = testkit::TempDir::new("bead-policy-cache");
        let map = dir.path().join("map.rows");
        let write = |text: &str| std::fs::write(&map, text).unwrap();
        write("aaaa | /srv/a | push | origin/main |  |  | plan\n");
        let pinned = std::fs::metadata(&map).unwrap().modified().unwrap();
        let cfg = |key: &str| {
            Ok(if key == "SPIRA_REPO_MAP" {
                map.display().to_string()
            } else {
                String::new()
            })
        };
        let cache = PolicyCache::default();
        let load = || Policy::load_cached(&cache, dir.path(), &cfg, Contract::none()).unwrap();
        assert!(load().repos.contains_key("aaaa"));

        write("bbbb | /srv/a | push | origin/main |  |  | plan\n");
        std::fs::File::options()
            .write(true)
            .open(&map)
            .unwrap()
            .set_modified(pinned)
            .unwrap();
        assert!(
            load().repos.contains_key("aaaa"),
            "same stamp must be served from the cache, not re-read"
        );

        write("cccccc | /srv/a | push | origin/main |  |  | plan\n");
        assert!(
            load().repos.contains_key("cccccc"),
            "a changed file is read again"
        );
    }

    #[test_id(t3h41vd)]
    #[test]
    fn a_rune_appearing_or_edited_is_seen_by_the_next_load() {
        let dir = testkit::TempDir::new("bead-policy-cache-runes");
        let runes = spira_config::runes::runes_dir(dir.path());
        std::fs::create_dir_all(&runes).unwrap();
        let cfg = |_: &str| Ok(String::new());
        let cache = PolicyCache::default();
        let load = || Policy::load_cached(&cache, dir.path(), &cfg, Contract::none()).unwrap();
        assert!(load().personas.is_empty());
        std::fs::write(runes.join("smith.rune"), "RUNE_LABELS=\"role:smith\"\n").unwrap();
        assert_eq!(
            load()
                .personas
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["smith"]
        );
        std::fs::write(
            runes.join("smith.rune"),
            "RUNE_LABELS=\"role:smith,lane:x\"\n",
        )
        .unwrap();
        assert_eq!(load().personas[0].labels, ["role:smith", "lane:x"]);
    }

    #[test_id(tludhaf)]
    #[test]
    fn a_still_running_check_is_cannot_tell_unless_the_contract_override_is_set() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let contract = Contract::new("home", move |_| {
            held.lock().unwrap().recv().ok();
            Ok(CheckRun {
                code: Some(0),
                ..Default::default()
            })
        })
        .remembering(Default::default(), Duration::from_millis(10), |_| {
            Some(ContractState {
                commit: "abc123".into(),
                registration: "r".into(),
            })
        });
        let refusal = contract_guard("deck", &[], &contract, &|_| None).expect_err("admitted");
        assert_eq!(refusal.code, STILL_RUNNING);
        assert!(
            refusal
                .text
                .contains("the contract check for deck at abc123 is still running"),
            "{}",
            refusal.text
        );
        let admitted = contract_guard("deck", &[], &contract, &|k| {
            (k == CONTRACT_OVERRIDE_ENV).then(|| "urgent".to_string())
        })
        .unwrap()
        .expect("a recorded line");
        assert!(
            admitted.starts_with("Contract considered: urgent"),
            "{admitted}"
        );
        release.send(()).unwrap();
    }

    fn persona(name: &str, labels: &[&str], spec: bool) -> Persona {
        Persona {
            name: name.into(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            requires_build_spec: spec,
            unresolved: None,
        }
    }

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test_id(tp150q9)]
    #[test]
    fn the_most_specific_persona_whose_whole_predicate_the_labels_carry_is_the_one_filed_for() {
        let p = Policy {
            personas: vec![persona("a", &["x"], false), persona("b", &["x", "y"], true)],
            ..Policy::none()
        };
        assert_eq!(
            p.persona_of(&a(&["x", "y", "repo:r"]))
                .map(|p| p.name.as_str()),
            Some("b")
        );
        assert_eq!(p.persona_of(&a(&["x"])).map(|p| p.name.as_str()), Some("a"));
        assert!(p.persona_of(&a(&["z"])).is_none());
    }

    #[test_id(tpbl656)]
    #[test]
    fn an_empty_predicate_names_no_filing() {
        let p = Policy {
            personas: vec![persona("a", &[], false)],
            ..Policy::none()
        };
        assert!(p.persona_of(&a(&["x"])).is_none());
    }

    #[test_id(tmdmvb9)]
    #[test]
    fn a_partition_label_is_refused_and_an_ordinary_one_is_not() {
        let parts = vec!["builder-lane".to_string()];
        assert!(partition_label("add", "builder-lane", &parts)
            .unwrap_err()
            .text
            .starts_with("bead: label add: refusing — builder-lane is a partition label"));
        assert!(partition_label("remove", "rune:x", &parts).is_err());
        assert_eq!(partition_label("add", "docs", &parts), Ok(()));
    }

    #[test_id(tg066rh)]
    #[test]
    fn only_a_cached_shell_check_asks_repo_contract_to_realise_nothing() {
        assert_eq!(
            checker_argv("r", true),
            a(&["check", "--cached-shell", "r"])
        );
        assert_eq!(checker_argv("r", false), a(&["check", "r"]));
    }

    const NOT_MET: &str =
        "met environment: ok\nnot met submit-checks: .spira/checks.toml does not exist\n";

    fn checker(code: Option<i32>, stdout: &str, stderr: &str) -> Contract {
        let run = CheckRun {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        Contract::new("spira", move |_| Ok(run.clone()))
    }

    fn deck_policy(contract: Contract) -> Policy {
        Policy {
            personas: vec![persona("builder", &["builder-lane"], false)],
            contract,
            ..Policy::none()
        }
    }

    fn file(policy: &Policy, labels: &str, env: &[(&str, &str)]) -> Result<String, Refusal> {
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut args = a(&["create", "T", "--labels", labels]);
        create(
            &mut args,
            &mut Some("body".into()),
            policy,
            &|k| env.get(k).cloned(),
            &|_| None,
        )
    }

    #[test_id(tkj2u08)]
    #[test]
    fn a_work_filing_for_a_repo_missing_a_contract_file_is_refused_naming_the_clause() {
        let r = file(
            &deck_policy(checker(Some(1), NOT_MET, "")),
            "builder-lane,repo:deck",
            &[],
        )
        .expect_err("filing admitted");
        assert_eq!(r.code, 2);
        assert!(
            r.text
                .contains("not met submit-checks: .spira/checks.toml does not exist"),
            "{}",
            r.text
        );
        assert!(!r.text.contains("met environment"), "{}", r.text);
        assert!(
            r.text.contains("--contract-fix") && r.text.contains(CONTRACT_OVERRIDE_ENV),
            "{}",
            r.text
        );
    }

    #[test_id(t3eulz0)]
    #[test]
    fn a_contract_fix_filing_for_that_repo_is_admitted() {
        let p = deck_policy(checker(Some(1), NOT_MET, ""));
        assert!(file(&p, "builder-lane,repo:deck,repo-contract-fix", &[]).is_ok());
    }

    #[test_id(tqpu03i)]
    #[test]
    fn the_home_repo_is_admitted_without_running_the_check() {
        let p = deck_policy(Contract::new("spira", |_| {
            panic!("the home repo is not checked")
        }));
        assert!(file(&p, "builder-lane,repo:spira", &[]).is_ok());
    }

    #[test_id(tbcic7o)]
    #[test]
    fn a_check_that_cannot_tell_refuses_with_what_it_said() {
        for run in [
            checker(Some(2), "out-text", "err-text"),
            checker(None, "out-text", "err-text"),
        ] {
            let r = file(&deck_policy(run), "builder-lane,repo:deck", &[])
                .expect_err("filing admitted");
            assert!(
                r.text.contains("cannot tell")
                    && r.text.contains("out-text")
                    && r.text.contains("err-text")
                    && r.text.contains("--contract-fix"),
                "{}",
                r.text
            );
        }
        let spawn = Contract::new("spira", |_| Err("no such tool".into()));
        let r =
            file(&deck_policy(spawn), "builder-lane,repo:deck", &[]).expect_err("filing admitted");
        assert!(
            r.text.contains("cannot tell") && r.text.contains("no such tool"),
            "{}",
            r.text
        );
    }

    #[test_id(t0sewfl)]
    #[test]
    fn a_checker_fault_is_refused_as_cannot_tell_never_as_a_failed_contract() {
        let fault = checker(
            Some(2),
            "cannot tell environment: cannot cut a worktree from local/main: boom\n",
            "",
        );
        let r =
            file(&deck_policy(fault), "builder-lane,repo:deck", &[]).expect_err("filing admitted");
        assert!(
            r.text
                .contains("cannot tell whether deck meets the landing contract")
                && !r.text.contains("does not meet"),
            "{}",
            r.text
        );
    }

    #[test_id(trt3s60)]
    #[test]
    fn a_met_contract_admits_and_records_nothing() {
        let p = deck_policy(checker(Some(0), "met environment: ok\n", ""));
        let mut args = a(&[
            "create",
            "T",
            "--labels",
            "builder-lane,repo:deck",
            "--description",
            "d",
        ]);
        create(&mut args, &mut None, &p, &|_| None, &|_| None).unwrap();
        assert_eq!(args.last().unwrap(), "d");
    }

    #[test_id(t02t5y2)]
    #[test]
    fn a_named_override_admits_a_broken_repo_and_records_why_and_what_was_not_met() {
        let p = deck_policy(checker(Some(1), NOT_MET, ""));
        let mut args = a(&[
            "create",
            "T",
            "--labels",
            "builder-lane,repo:deck",
            "--description",
            "d",
        ]);
        create(
            &mut args,
            &mut None,
            &p,
            &|k| (k == CONTRACT_OVERRIDE_ENV).then(|| "bootstrapping".to_string()),
            &|_| None,
        )
        .unwrap();
        let text = args.last().unwrap();
        assert!(
            text.starts_with("Contract considered: bootstrapping")
                && text.contains("not met submit-checks")
                && text.ends_with("\n\nd"),
            "{text}"
        );
        assert!(file(
            &p,
            "builder-lane,repo:deck",
            &[(CONTRACT_OVERRIDE_ENV, "  ")]
        )
        .is_err());
    }

    #[test_id(tk0dos0)]
    #[test]
    fn a_named_override_admits_a_check_that_cannot_tell_and_records_that_it_could_not() {
        let p = deck_policy(checker(Some(2), "out-text", "err-text"));
        let mut args = a(&[
            "create",
            "T",
            "--labels",
            "builder-lane,repo:deck",
            "--description",
            "d",
        ]);
        create(
            &mut args,
            &mut None,
            &p,
            &|k| (k == CONTRACT_OVERRIDE_ENV).then(|| "bootstrapping".to_string()),
            &|_| None,
        )
        .unwrap();
        let text = args.last().unwrap();
        assert!(
            text.starts_with("Contract considered: bootstrapping")
                && text.contains("cannot tell")
                && text.ends_with("\n\nd"),
            "{text}"
        );
    }

    use crate::Readback;

    /// What `create_or_find` did over a scripted store: exit, stdout, what it said, creates sent,
    /// reads made, and the filings it was left waiting on.
    struct Ran {
        code: i32,
        out: String,
        said: Vec<String>,
        sent: usize,
        reads: usize,
        unheard: usize,
    }

    /// Runs `create_or_find` over scripted listings; each wait for a filing is answered by the next of `heard`,
    /// and the deadline once they are spent.
    fn run(creates: Vec<(i32, &str)>, listings: Vec<Readback>, heard: Vec<Heard>) -> Ran {
        run_as(creates, listings, heard, false)
    }

    fn run_as(
        creates: Vec<(i32, &str)>,
        mut listings: Vec<Readback>,
        heard: Vec<Heard>,
        json: bool,
    ) -> Ran {
        let (mut sent, reads) = (0, std::cell::Cell::new(0));
        let listings = std::cell::RefCell::new(std::mem::take(&mut listings));
        let mut said = Vec::<String>::new();
        let mut creates = creates.into_iter();
        let mut heard = heard.into_iter();
        let (code, out) = {
            let mut create = || {
                sent += 1;
                let (c, o) = creates.next().expect("a create was scripted");
                (c, o.to_string())
            };
            let next = || {
                let mut listings = listings.borrow_mut();
                if listings.len() > 1 {
                    listings.remove(0)
                } else {
                    std::mem::replace(&mut listings[0], Readback::Absent)
                }
            };
            let mut prior = || {
                reads.set(reads.get() + 1);
                match next() {
                    Readback::Found(id) => Prior::Retry {
                        id,
                        state: "state READY".into(),
                    },
                    _ => Prior::Absent,
                }
            };
            let mut read = || {
                reads.set(reads.get() + 1);
                next()
            };
            let mut hear = || heard.next().unwrap_or(Heard::Deadline);
            let mut say = |t: &str| said.push(t.to_string());
            create_or_find(
                Some("T"),
                &mut CreateDoor {
                    prior: &mut prior,
                    create: &mut create,
                    read: &mut read,
                    hear: &mut hear,
                    utc: &|| "2026-11-19T20:12:30Z".into(),
                    say: &mut say,
                    json,
                },
            )
        };
        Ran {
            code,
            out,
            said,
            sent,
            reads: reads.get(),
            unheard: heard.len(),
        }
    }

    fn filed(id: &str) -> Heard {
        Heard::Filing(Readback::Found(id.into()))
    }

    #[test_id(ton57xl)]
    #[test]
    fn a_create_that_commits_after_the_first_read_is_found_when_the_store_files_it_and_read_once_more(
    ) {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![
                Readback::Absent,
                Readback::Absent,
                Readback::Found("sp-late".into()),
            ],
            vec![Heard::Filing(Readback::Absent), Heard::Deadline],
        );
        assert_eq!((r.code, r.out.as_str(), r.reads), (0, "sp-late\n", 3));
        assert!(
            r.said.iter().all(|t| !t.contains("nothing was recorded")),
            "{:?}",
            r.said
        );
    }

    #[test_id(tb1jztu)]
    #[test]
    fn a_filing_heard_after_an_unreadable_read_ends_the_search_with_its_bead() {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![Readback::Absent, Readback::Unreadable],
            vec![filed("sp-late"), Heard::Deadline],
        );
        assert_eq!((r.code, r.out.as_str(), r.reads), (0, "sp-late\n", 3));
        assert_eq!(r.unheard, 1);
    }

    #[test_id(tqk92e7)]
    #[test]
    fn a_filing_made_while_the_create_was_in_flight_is_found_though_every_read_fails() {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![Readback::Absent, Readback::Unreadable],
            vec![filed("sp-inflight")],
        );
        assert_eq!((r.code, r.out.as_str()), (0, "sp-inflight\n"));
    }

    #[test_id(tt19cqi)]
    #[test]
    fn a_create_that_never_lands_is_read_once_and_ends_at_the_deadline_with_its_line() {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![Readback::Absent],
            vec![Heard::Deadline],
        );
        assert_eq!((r.code, r.reads, r.sent), (CANNOT_TELL, 2, 1));
        assert!(
            r.said[0].contains("no bead titled \"T\" found by 2026-11-19T20:12:30Z"),
            "{:?}",
            r.said
        );
    }

    #[test_id(t5wz0va)]
    #[test]
    fn a_filing_that_is_not_this_ones_wakes_the_search_and_does_not_end_it() {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![Readback::Absent],
            vec![
                Heard::Filing(Readback::Absent),
                Heard::Filing(Readback::Absent),
                Heard::Deadline,
            ],
        );
        assert_eq!((r.code, r.reads, r.unheard), (CANNOT_TELL, 4, 0));
        assert_eq!(r.out, "");
    }

    #[test_id(tw5medx)]
    #[test]
    fn filings_that_cannot_be_heard_end_the_search_after_its_one_read_and_say_so() {
        let r = run(
            vec![(CANNOT_TELL, "")],
            vec![Readback::Absent],
            vec![Heard::Deaf, filed("sp-never")],
        );
        assert_eq!((r.code, r.reads, r.unheard), (CANNOT_TELL, 2, 1));
        assert!(
            r.said[0].contains("no bead titled") && r.said[0].contains("could not be heard"),
            "{:?}",
            r.said
        );
    }

    #[test_id(tqs8rm2)]
    #[test]
    fn a_stored_body_is_the_sent_one_alone_or_under_its_own_recorded_lines_again() {
        let sent = "Override: why\nsaid\n\nthe body\n";
        assert!(holds_body(sent, sent));
        assert!(holds_body(&format!("Override: why\nsaid\n\n{sent}"), sent));
        for other in [
            "the body\n",
            "Override: why\nsaid\n\nanother body\n",
            "a new line\n\nOverride: why\nsaid\n\nthe body\n",
            "Override: why\nsaid\n\nthe body\n\nmore\n",
        ] {
            assert!(!holds_body(other, sent), "{other:?}");
        }
    }

    #[test_id(tb3p8gp)]
    #[test]
    fn a_create_never_found_says_it_may_still_be_written_and_exits_non_zero() {
        let r = run(vec![(CANNOT_TELL, "")], vec![Readback::Absent], vec![]);
        assert_eq!(r.code, CANNOT_TELL);
        let text = r.said.join("\n");
        assert!(
            text.contains("may still be written")
                && text.contains("2026-11-19T20:12:30Z")
                && !text.contains("nothing was recorded"),
            "{text}"
        );
    }

    #[test_id(tk5xraq)]
    #[test]
    fn found_paths_print_an_object_with_the_id_when_json_was_asked_for() {
        for (creates, listings, heard, want) in [
            (
                vec![],
                vec![Readback::Found("sp-old".into())],
                vec![],
                "sp-old",
            ),
            (
                vec![(CANNOT_TELL, "")],
                vec![Readback::Absent],
                vec![filed("sp-late")],
                "sp-late",
            ),
        ] {
            let r = run_as(creates, listings, heard, true);
            assert_eq!(r.code, 0);
            assert_eq!(
                crate::parse_created_id(&r.out).as_deref(),
                Some(want),
                "{}",
                r.out
            );
            let v: serde_json::Value = serde_json::from_str(&r.out).expect("json");
            assert_eq!(v["id"], want);
        }
    }

    #[test_id(ttpe8iy)]
    #[test]
    fn a_retry_of_a_title_the_store_holds_sends_no_second_create_and_prints_the_existing_id() {
        let r = run(vec![], vec![Readback::Found("sp-old".into())], vec![]);
        assert_eq!((r.code, r.out.as_str(), r.sent), (0, "sp-old\n", 0));
    }

    #[test_id(tnc3krc)]
    #[test]
    fn a_create_that_answers_normally_is_not_read_back() {
        let r = run(vec![(0, "sp-new\n")], vec![Readback::Absent], vec![]);
        assert_eq!((r.code, r.out.as_str(), r.sent), (0, "sp-new\n", 1));
        assert!(r.said.is_empty());
    }

    #[test_id(t4snjvy)]
    #[test]
    fn the_request_id_follows_the_actor_argv_and_body() {
        let a = |t: &str| vec!["create".to_string(), t.to_string()];
        let id = create_request_id("skuld", &a("T"), Some("b"));
        assert!(id.starts_with("file:"));
        assert_eq!(id, create_request_id("skuld", &a("T"), Some("b")));
        assert_ne!(id, create_request_id("skuld", &a("T"), Some("c")));
        assert_ne!(id, create_request_id("skuld", &a("U"), Some("b")));
        assert_ne!(id, create_request_id("other", &a("T"), Some("b")));
    }

    #[test_id(tkgcvkh)]
    #[test]
    fn each_blocker_is_an_edge_from_the_new_bead_to_it_and_all_precede_the_promotion() {
        let log = std::cell::RefCell::new(Vec::new());
        let mut dep_add = |from: &str, to: &str| {
            log.borrow_mut().push(format!("{from}->{to}"));
            0
        };
        let mut promote = || log.borrow_mut().push("promote".to_string());
        let rc = edges_then_promote(
            "sp-new",
            &["sp-a".into(), "sp-b".into()],
            &mut dep_add,
            Some(&mut promote),
        );
        assert_eq!(
            (rc, log.into_inner()),
            (
                0,
                ["sp-new->sp-a", "sp-new->sp-b", "promote"]
                    .map(String::from)
                    .to_vec()
            )
        );
    }

    #[test_id(t3bzhca)]
    #[test]
    fn a_read_that_answers_settles_the_search_and_one_that_does_not_leaves_the_filings_heard() {
        use Readback::{Absent, Ambiguous, Found, Unreadable};
        let id = || Found("sp-a".into());
        for (read, heard, want) in [
            (id(), Absent, id()),
            (Ambiguous, id(), Ambiguous),
            (Absent, Ambiguous, Ambiguous),
            (Unreadable, Ambiguous, Ambiguous),
            (Absent, id(), id()),
            (Unreadable, id(), id()),
            (Unreadable, Absent, Unreadable),
            (Absent, Unreadable, Absent),
        ] {
            assert_eq!(settled(read, heard), want);
        }
    }
}
