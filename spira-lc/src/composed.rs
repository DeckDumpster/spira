//! The composed verbs: each one a composition of the primitives with its planning-store (bd)
//! half — the closes, reopens and drops, the ask settle, the holds and the other caller verbs,
//! and the bead-content door. lc-serve answers them over its socket; the CLI is a client of
//! that answer, and runs this same function itself only in declared direct mode (a fixture
//! with no service). One implementation, so the socket and the CLI cannot drift apart.
//!
//! Two caller verbs stay with the caller: `deliver` and `content-on-base` prove a landing from
//! git in the caller's own checkout, which the service user never reads. The socket refuses
//! them like any verb it does not serve.

use crate::callers::{self, Answer, Bd, Machine};
use crate::control::served::Host;
use spira_config::git_refs::Stamp;
use spira_config::repos::Registry;
use state_store::phases::{self, Phase};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The caller verbs proved from the caller's git checkout: never served.
pub const CALLER_SIDE: &[&str] = &["deliver", "content-on-base"];

/// The composed verbs other than the caller verbs.
const OWN: &[&str] = &[
    crate::claim_sync::VERB,
    crate::ask_note::VERB,
    "unclaim",
    "reconcile-closed",
    "close-ask",
    "reconcile-asks",
    "reconcile-epics",
    "reconcile-content",
    "backfill-repo",
    "backfill-claim-inputs",
    "drop-orphans",
    "close",
    "drop-bead",
    "drop-row",
    "reopen",
    "unland",
    "bd-supersede",
    "bd-note",
    "content",
    "close-epic",
    "create-bead",
    crate::retire_ops::VERB,
];

/// Sweeps over every row: batch jobs, bounded at the query deadline rather than a call's 3 s.
pub const SWEEPS: &[&str] = &[
    "reconcile-asks",
    "reconcile-epics",
    "reconcile-content",
    "backfill-repo",
    "backfill-claim-inputs",
    "drop-orphans",
    crate::retire_ops::VERB,
];

/// Every verb this module or the caller verbs answer.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    OWN.iter().chain(callers::VERBS).copied()
}

/// Whether `verb` is answered by [`run`].
pub fn is_served(verb: &str) -> bool {
    OWN.contains(&verb) || (callers::is_verb(verb) && !CALLER_SIDE.contains(&verb))
}

/// The bead-content store: reads (`content_sql`), the narrow writes `bd-note`/`bd-supersede` and the
/// `content` door make, and the alert purge's delete.
pub trait Content {
    fn read(&self, args: &[String]) -> Result<String, ReadError>;
    fn write(&self, args: &[&str]) -> Result<String, String>;
    /// A `content` write: bd's argv, and the request body when there is one.
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure>;
    /// A door write lc-serve applies itself in one SQL transaction. The default refuses, so a
    /// double that cannot apply it says so rather than forking bd.
    fn mutate(
        &self,
        _: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        Err(crate::content_sql::Failure::Store(
            "this content store cannot apply a mutation".into(),
        ))
    }
    fn delete(&self, ids: &[String]) -> Result<(), String>;
    /// The prefix `bd-note`/`bd-supersede` judge their ids by; a double that names none is refused.
    fn row_prefix(&self) -> Result<String, String> {
        Err("this content store names no bead id prefix".into())
    }
    /// The ask label (`SPIRA_ASK_LABEL`) a content write is judged against.
    fn ask_label(&self) -> Result<String, String>;
    /// The repo map a create's `repo:` label is judged against.
    fn registry(&self) -> spira_config::repos::Registry;
    /// The incident label (`SPIRA_INCIDENT_LABEL`) a `blocks` edge is refused onto; a double
    /// that sets none holds no incident bead.
    fn incident_label(&self) -> Result<String, String> {
        Ok(String::new())
    }
    /// Every label some shipped persona claims by, the scope label aside.
    fn persona_labels(&self) -> Result<Vec<String>, String> {
        Err("this content store names no persona labels".into())
    }
    /// How long one guard step may take before the request answers "cannot tell: <step>"; none
    /// bounds it by the request deadline alone.
    fn guard_step_deadline(&self) -> Option<std::time::Duration> {
        None
    }
    /// The clock the guard steps are timed on.
    fn guard_clock(&self) -> std::sync::Arc<dyn ports::Clock> {
        std::sync::Arc::new(MonotonicClock::start())
    }
    /// The filing contract's policy; a double that holds no personas files nothing under it.
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        Ok(bead::filing::Policy::none())
    }
    /// What text written onto an existing bead is judged by, read with no persona.
    fn text_policy(&self) -> Result<bead::filing::TextPolicy, String> {
        self.policy().map(|p| bead::filing::TextPolicy {
            identity: p.identity,
            statutes: p.statutes,
        })
    }
}

/// A read that was not answered; `cannot_tell` is the store being unreadable, not the request
/// being wrong.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadError {
    pub text: String,
    pub cannot_tell: bool,
}

impl From<String> for ReadError {
    fn from(text: String) -> Self {
        ReadError {
            text,
            cannot_tell: false,
        }
    }
}

impl From<crate::content_sql::Failure> for ReadError {
    fn from(f: crate::content_sql::Failure) -> Self {
        ReadError {
            cannot_tell: matches!(f, crate::content_sql::Failure::Store(_)),
            text: f.text().to_string(),
        }
    }
}

/// The repo registry a long-lived process holds: resolved again only when the config or the
/// repo map it was built from has changed, so a request costs a `stat` of each.
#[derive(Default)]
pub struct HeldRegistry {
    held: std::sync::Mutex<Option<Held>>,
    #[cfg(test)]
    resolves: std::sync::atomic::AtomicUsize,
}

struct Held {
    files: Vec<(PathBuf, Option<Stamp>)>,
    registry: Registry,
}

fn stamped(path: PathBuf) -> (PathBuf, Option<Stamp>) {
    let stamp = std::fs::metadata(&path).ok().map(|m| Stamp::of(&m).0);
    (path, stamp)
}

impl HeldRegistry {
    /// A failed resolve or read is answered but not held, so the next request tries again.
    pub fn get(&self, env: &BTreeMap<String, String>, home: &Path) -> Registry {
        let mut slot = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = slot.as_ref() {
            if held.files.iter().all(|f| stamped(f.0.clone()).1 == f.1) {
                return held.registry.clone();
            }
        }
        // Each file is stamped before it is read, so a change made during the read is seen next time.
        let spec = env.get(spira_config::process::TOML_ENV);
        let mut files: Vec<_> = spec
            .into_iter()
            .flat_map(|s| s.split(':'))
            .filter(|p| !p.is_empty())
            .map(|p| stamped(p.into()))
            .collect();
        #[cfg(test)]
        self.resolves
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let resolved = spira_config::repos::registry_env(env.clone(), home);
        let set = |k: &str| resolved.get(k).filter(|v| !v.is_empty());
        let resolved_ok = set("SPIRA_HOME_REPO").is_some();
        files.extend(set("SPIRA_REPO_MAP").map(|p| stamped(p.into())));
        let (registry, read_ok) = Registry::from_registry_env(resolved, home);
        *slot = (resolved_ok && read_ok).then(|| Held {
            files,
            registry: registry.clone(),
        });
        registry
    }

    /// How many times this holder has resolved the config.
    #[cfg(test)]
    pub(crate) fn resolves(&self) -> usize {
        self.resolves.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The bead store, as this process's configuration declares it.
pub(crate) struct LiveContent {
    guard_steps_bounded: bool,
    host: Host,
}

impl LiveContent {
    /// Answering a caller's content request, whose deadline its guard steps share.
    pub fn request(host: Host) -> LiveContent {
        LiveContent {
            guard_steps_bounded: true,
            host,
        }
    }
    /// A write another verb makes on its own way, under that verb's deadline and not a content
    /// request's.
    pub fn nested(host: Host) -> LiveContent {
        LiveContent {
            guard_steps_bounded: false,
            host,
        }
    }

    pub(crate) fn held_registry() -> &'static HeldRegistry {
        static HELD: std::sync::OnceLock<HeldRegistry> = std::sync::OnceLock::new();
        HELD.get_or_init(Default::default)
    }
}

impl Content for LiveContent {
    fn read(&self, args: &[String]) -> Result<String, ReadError> {
        crate::content_sql::served()
            .map_err(crate::content_sql::Failure::Store)?
            .read(args)
            .map_err(ReadError::from)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        crate::bd::write(&self.host, args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        crate::bd::write_stdin(&self.host, args, stdin)
    }
    fn mutate(
        &self,
        m: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        crate::bd::write_stdin(&self.host, &m.argv, m.body.as_deref())
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        crate::content_write::delete(ids).unwrap_or_else(|| Err(crate::bd::no_writer("delete")))
    }
    fn row_prefix(&self) -> Result<String, String> {
        crate::cutover::row_prefix()
    }
    fn ask_label(&self) -> Result<String, String> {
        spira_config::process::cfg("SPIRA_ASK_LABEL")
    }
    fn incident_label(&self) -> Result<String, String> {
        spira_config::process::cfg("SPIRA_INCIDENT_LABEL")
    }
    fn persona_labels(&self) -> Result<Vec<String>, String> {
        let home = spira_config::process::spira_home();
        let shared = [
            spira_config::process::cfg("SPIRA_SCOPE_LABEL")?,
            self.incident_label()?,
        ];
        crate::retire_ops::claim_labels(&home, &shared)
    }
    /// This installation's map, resolved the way bdq resolves it for a bare process, from this
    /// process's own environment and configuration, and held.
    fn registry(&self) -> Registry {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::held_registry().get(&env, &spira_config::process::spira_home())
    }
    fn guard_step_deadline(&self) -> Option<std::time::Duration> {
        crate::serve::pinned_deadlines()
            .ok()
            .filter(|_| self.guard_steps_bounded)
            .map(|d| step_deadline(d.default))
    }
    fn text_policy(&self) -> Result<bead::filing::TextPolicy, String> {
        bead::filing::TextPolicy::load(&spira_config::process::cfg)
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        let contract = door_contract(
            spira_config::process::cfg("SPIRA_HOME_REPO")?,
            &crate::serve::pinned_deadlines()?,
        );
        static CACHE: std::sync::OnceLock<bead::filing::PolicyCache> = std::sync::OnceLock::new();
        bead::filing::Policy::load_cached(
            CACHE.get_or_init(Default::default),
            &spira_config::process::spira_home(),
            &spira_config::process::cfg,
            contract,
        )
    }
}

// batch-job: the whole contract check, a dev shell realised included, on its own thread; no
// request is held open for it.
const DOOR_CHECK_BOUND: std::time::Duration = std::time::Duration::from_secs(300);

/// The landing-contract check a filing through the door is judged by: the last verdict at the
/// repo's current state, else the one check for it, waited on for half a guard step before the
/// filing is recorded to be made when it settles.
fn door_contract(home_repo: String, deadlines: &crate::serve::Deadlines) -> bead::filing::Contract {
    static VERDICTS: std::sync::OnceLock<std::sync::Arc<bead::verdicts::Verdicts>> =
        std::sync::OnceLock::new();
    bead::filing::Contract::door(home_repo, DOOR_CHECK_BOUND).remembering(
        VERDICTS.get_or_init(Default::default).clone(),
        step_deadline(deadlines.default) / 2,
        bead::filing::door_state,
    )
}

/// `contract-verdict <repo>`: the verdict filings for `repo` are judged on. While its check is
/// unsettled the answer is no verdict, and the caller of this waits for it as a filing does.
pub(crate) fn contract_verdict(content: &dyn Content, repo: &str) -> Answer {
    let policy = match content.policy() {
        Ok(p) => p,
        Err(e) => {
            return Answer {
                code: callers::CANNOT_TELL,
                stderr: format!(
                    "spira-lc: the filing policy cannot be read: {}\n",
                    e.trim_end()
                ),
                ..Default::default()
            }
        }
    };
    // No wait: this request is answered at once and its caller waits on `filing-await`.
    match policy
        .contract
        .judge_within(repo, std::time::Duration::ZERO)
    {
        Some(settled) => Answer::out(0, bead::door::verdict_text(&settled)),
        None => Answer {
            code: callers::CANNOT_TELL,
            stderr: format!("spira-lc: the contract check for {repo} is still running\n"),
            ..Default::default()
        },
    }
}

/// Everything a composed verb reaches: the primitives, bd's bead half, the content store, the
/// request's stdin (`close --reason-file -`), and the run directory (`content purge-alerts`).
pub struct Ports<'a> {
    pub m: &'a mut dyn Machine,
    pub bd: &'a mut dyn Bd,
    pub content: &'a dyn Content,
    pub stdin: &'a mut dyn FnMut() -> Result<String, String>,
    pub run_dir: &'a dyn Fn() -> Result<std::path::PathBuf, String>,
    pub now: i64,
    /// The caller's guard variables: what bdq's write guards would have read from the
    /// caller's environment (`bead::guard`).
    pub caller: &'a std::collections::BTreeMap<String, String>,
}

/// The pause before a lifecycle row write is retried (bdq's `ensure_row_retrying` backoff).
const ROW_BACKOFF_MS: u64 = 250;

/// Answer one composed verb (`argv[0]` is the verb).
pub fn run(argv: &[String], p: Ports<'_>) -> Answer {
    let verb = argv.first().map(String::as_str).unwrap_or("");
    let rest = argv.get(1..).unwrap_or(&[]);
    let Ports {
        m,
        bd,
        content,
        stdin,
        run_dir,
        now,
        caller,
    } = p;
    match verb {
        "unclaim" => callers::unclaim(rest, m),
        crate::claim_sync::VERB => crate::claim_sync::run(rest, m, bd),
        "reconcile-closed" => callers::reconcile_closed(rest, m, bd),
        // The ask's state is written first; its decision bead then follows through reconcile-content.
        // `--account` is said on the decision bead's close, never on the ask record.
        "close-ask" => {
            let (code, out) = m.call(argv);
            let mut ans = if spira_store::lc_call::is_refusal(code) {
                Answer {
                    code,
                    stderr: line(&out),
                    ..Default::default()
                }
            } else {
                Answer::out(code, out)
            };
            if code == 0 {
                if let Some(id) = rest.first() {
                    if let Err(e) = crate::reconcile_content::settle_ask(
                        m,
                        bd,
                        id,
                        crate::flag(rest, "--account").as_deref(),
                    ) {
                        ans.stderr.push_str(&format!("spira-lc close-ask: {id} is closed; its decision bead waits for reconcile-content: {}\n", e.trim()));
                    }
                    if let Err(e) = crate::ask_note::note(id, m, content) {
                        ans.stderr.push_str(&format!(
                            "spira-lc close-ask: {id} is closed; its note is still owed: {}\n",
                            e.trim()
                        ));
                    }
                }
            }
            ans
        }
        crate::ask_note::VERB => crate::ask_note::run(rest, m, content),
        "create-bead" => {
            let (code, out) = m.call(argv);
            let mut ans = if spira_store::lc_call::is_refusal(code) {
                Answer {
                    code,
                    stderr: line(&out),
                    ..Default::default()
                }
            } else {
                Answer::out(code, out)
            };
            if code == 0 {
                if let Some(id) = rest.first() {
                    let sync = crate::settle::sync_claims(std::slice::from_ref(id), true, m, bd);
                    if sync.code != 0 {
                        ans.stderr.push_str(&format!("spira-lc create-bead: LIFECYCLE: {}; claim inputs not written; repair: spira-lc sync-claim-inputs {id}\n", sync.stderr.trim()));
                    }
                }
            }
            ans
        }
        "reconcile-asks" => crate::reconcile_content::reconcile_asks(rest, m, bd),
        "reconcile-epics" => callers::reconcile_epics(rest, m, bd),
        "reconcile-content" => callers::reconcile_content(rest, m, bd),
        "backfill-repo" => crate::backfill_repo::backfill_repo(rest, m),
        "backfill-claim-inputs" => crate::backfill_claim::backfill_claim_inputs(rest, m, bd),
        "drop-orphans" => callers::drop_orphans(rest, m, bd),
        "close" => {
            let mut read = |f: &str| -> Result<String, String> {
                if f == "-" {
                    stdin().map_err(|e| format!("stdin: {e}"))
                } else {
                    std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))
                }
            };
            callers::close(rest, m, bd, &mut read)
        }
        "drop-bead" => callers::drop_bead(rest, m, bd),
        crate::retire_ops::VERB => crate::retire_ops::run(rest, m, bd, content),
        "drop-row" => callers::drop_row(rest, m, bd),
        "reopen" => callers::reopen_cmd(rest, m, bd),
        "unland" => callers::unland(rest, m, bd),
        "bd-supersede" | "bd-note" => match content.row_prefix() {
            Ok(prefix) if verb == "bd-note" => {
                crate::store_write::note(&prefix, rest, &|a| content.write(a))
            }
            Ok(prefix) => crate::store_write::supersede(&prefix, rest, &|a| content.write(a)),
            Err(e) => Answer {
                code: callers::CANNOT_TELL,
                stderr: format!("spira-lc {verb}: cannot tell: {e}\n"),
                ..Default::default()
            },
        },
        "content" if rest.first().map(String::as_str) == Some("purge-alerts") => match run_dir() {
            Ok(dir) => crate::content::purge_alerts(
                &rest[1..],
                &|a| content.read(a).map_err(|e| e.text),
                &|ids| content.delete(ids),
                &dir,
                now,
            ),
            Err(e) => Answer {
                code: callers::CANNOT_TELL,
                stderr: format!("spira-lc content purge-alerts: {e}\n"),
                ..Default::default()
            },
        },
        "content" => {
            if let Some(refused) =
                crate::content::refuse_whole_history(rest, &crate::slow::current_caller())
            {
                return refused;
            }
            let steps = GuardSteps::new(content.guard_step_deadline(), content.guard_clock());
            let ask_label_once = std::cell::OnceCell::new();
            let ask_label = || {
                steps.step("ask_label", Err("skipped".into()), || {
                    ask_label_once.get_or_init(|| content.ask_label()).clone()
                })
            };
            let registry_once = std::cell::OnceCell::new();
            let registry = || {
                steps.step("registry", Default::default(), || {
                    registry_once.get_or_init(|| content.registry()).clone()
                })
            };
            let policy_once = std::cell::OnceCell::new();
            let policy = || {
                steps.step("policy", Err("skipped".into()), || {
                    policy_once
                        .get_or_init(|| phases::time(Phase::PolicyLoad, || content.policy()))
                        .clone()
                })
            };
            let text_policy = || {
                steps.step("policy", Err("skipped".into()), || {
                    phases::time(Phase::PolicyLoad, || content.text_policy())
                })
            };
            let shown = std::cell::RefCell::new(std::collections::HashMap::<
                String,
                Option<bead::ShowRow>,
            >::new());
            let target_of = |id: &str| {
                if let Some(row) = shown.borrow().get(id) {
                    return row.clone();
                }
                let row = steps.step("show", None, || {
                    bead::parse_show_row(
                        &content
                            .read(&["show".to_string(), id.to_string(), "--json".to_string()])
                            .ok()?,
                    )
                });
                shown.borrow_mut().insert(id.to_string(), row.clone());
                row
            };
            let repo_of = |id: &str| {
                target_of(id)?
                    .labels
                    .iter()
                    .find_map(|l| l.strip_prefix("repo:").map(str::to_string))
            };
            let incident_label = || {
                steps.step("incident_label", Err("skipped".into()), || {
                    content.incident_label()
                })
            };
            let guards = crate::content::Guards {
                caller,
                ask_label: &ask_label,
                registry: &registry,
                policy: &policy,
                text_policy: &text_policy,
                repo_of: &repo_of,
                target_of: &target_of,
                incident_label: &incident_label,
                now,
                forced: Default::default(),
            };
            let mut m = TimedMachine(m);
            let m: &mut dyn Machine = &mut m;
            let (m, bd) = (std::cell::RefCell::new(m), std::cell::RefCell::new(bd));
            let mut guard = |a: &mut Vec<String>, body: &mut Option<String>| {
                let _step = phases::begin(Phase::ContentGuard);
                let mut timed = StepMachine {
                    inner: &mut **m.borrow_mut(),
                    steps: &steps,
                };
                let answer = crate::content::guard(a, body, &guards, &mut timed);
                match steps.tripped() {
                    Some((name, trip)) => Err(Answer {
                        code: callers::CANNOT_TELL,
                        stderr: format!(
                            "spira-lc content: cannot tell: {name}: {trip} ({})\n",
                            crate::serve::DEADLINE_KEY
                        ),
                        ..Default::default()
                    }),
                    None => answer,
                }
            };
            let mut after = |a: &[String], out: &str| {
                let _step = phases::begin(Phase::ContentAfter);
                let report = crate::content::after(
                    a,
                    out,
                    &mut **m.borrow_mut(),
                    &mut **bd.borrow_mut(),
                    ROW_BACKOFF_MS,
                );
                if let Some(forced) = guards.forced.take() {
                    let run = spira_config::process::cfg("SPIRA_RUN").unwrap_or_default();
                    let mail = spira_config::process::cfg("SPIRA_MAIL").unwrap_or_default();
                    crate::content::acknowledge(
                        forced,
                        &|a| content.read(a),
                        &|a, body| content.write_stdin(a, body),
                        &run,
                        &mail,
                    );
                }
                report
            };
            crate::content::run(
                rest,
                stdin,
                &mut guard,
                &mut after,
                &|a| content.read(a),
                &|a, body| {
                    phases::time(
                        Phase::ContentMutate,
                        || match crate::content_write::Mutation::of(a, body) {
                            Some(m) => content.mutate(&m),
                            None => content.write_stdin(a, body),
                        },
                    )
                },
            )
        }
        "close-epic" => callers::close_epic(rest, m, bd),
        "drop" => callers::drop_cmd(rest, m, bd),
        v if is_served(v) => callers::run(v, rest, m),
        v => Answer {
            code: callers::CANNOT_TELL,
            stderr: format!("cannot tell: {v} is not a composed verb\n"),
            ..Default::default()
        },
    }
}

/// A request's guard steps share the request deadline: each gets a quarter of it, and the guard
/// as a whole three quarters, so a step is not begun once the answer could no longer return in time.
const GUARD_STEPS_PER_REQUEST: u32 = 4;

fn step_deadline(request: std::time::Duration) -> std::time::Duration {
    request / GUARD_STEPS_PER_REQUEST
}

/// Milliseconds since it started, on the monotonic clock.
struct MonotonicClock(std::time::Instant);

impl MonotonicClock {
    fn start() -> Self {
        MonotonicClock(std::time::Instant::now())
    }
}

impl ports::Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

/// The bound a guard step was cut by, with what was measured against it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trip {
    Overran { took_ms: u64, bound_ms: u64 },
    BudgetSpent { spent_ms: u64, budget_ms: u64 },
}

impl std::fmt::Display for Trip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trip::Overran { took_ms, bound_ms } => {
                write!(
                    f,
                    "the step took {took_ms} ms against its bound of {bound_ms} ms"
                )
            }
            Trip::BudgetSpent {
                spent_ms,
                budget_ms,
            } => write!(
                f,
                "the step did not start, {spent_ms} ms already spent against the request's guard \
                 budget of {budget_ms} ms"
            ),
        }
    }
}

/// Times each guard step against its own deadline. A step that overran is remembered by name, and
/// every step after it is skipped, so the request answers "cannot tell: <step>" before its deadline.
struct GuardSteps {
    limit: Option<std::time::Duration>,
    clock: std::sync::Arc<dyn ports::Clock>,
    began_ms: u64,
    tripped: std::cell::Cell<Option<(&'static str, Trip)>>,
}

impl GuardSteps {
    fn new(limit: Option<std::time::Duration>, clock: std::sync::Arc<dyn ports::Clock>) -> Self {
        GuardSteps {
            limit,
            began_ms: clock.now_ms(),
            clock,
            tripped: Default::default(),
        }
    }

    fn tripped(&self) -> Option<(&'static str, Trip)> {
        self.tripped.get()
    }

    fn step<T>(&self, name: &'static str, skipped: T, f: impl FnOnce() -> T) -> T {
        if self.tripped.get().is_some() {
            return skipped;
        }
        let Some(limit) = self.limit else {
            return f();
        };
        let began = self.clock.now_ms();
        let spent_ms = began.saturating_sub(self.began_ms);
        let budget_ms = (limit * (GUARD_STEPS_PER_REQUEST - 1)).as_millis() as u64;
        if spent_ms > budget_ms {
            let trip = Trip::BudgetSpent {
                spent_ms,
                budget_ms,
            };
            self.tripped.set(Some((name, trip)));
            return skipped;
        }
        let out = f();
        let took_ms = self.clock.now_ms().saturating_sub(began);
        let bound_ms = limit.as_millis() as u64;
        if took_ms > bound_ms {
            let trip = Trip::Overran { took_ms, bound_ms };
            self.tripped.set(Some((name, trip)));
        }
        out
    }
}

/// The guard's lifecycle row reads, as the `lifecycle_row` step.
struct StepMachine<'a> {
    inner: &'a mut dyn Machine,
    steps: &'a GuardSteps,
}

impl Machine for StepMachine<'_> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        let inner = &mut *self.inner;
        self.steps.step(
            "lifecycle_row",
            (crate::callers::CANNOT_TELL, "skipped".to_string()),
            || inner.call(args),
        )
    }
}

/// The content write's lifecycle calls, each a `lifecycle_call` phase.
struct TimedMachine<'a>(&'a mut dyn Machine);

impl Machine for TimedMachine<'_> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        phases::time(Phase::LifecycleCall, || self.0.call(args))
    }
}

fn line(s: &str) -> String {
    if s.ends_with('\n') {
        s.to_string()
    } else {
        format!("{s}\n")
    }
}

/// The certification log line an answer carries (certify/resubmit only), appended to
/// `$SPIRA_RUN/lifecycle-cert.log` in lifecycle-cert.sh's shape: `<epoch> <verb> bead=<id> <detail>`.
/// `id` is the verb's first argument.
pub fn write_cert_log(
    id: &str,
    ans: &Answer,
    run_dir: Result<std::path::PathBuf, String>,
    now: i64,
) -> Option<String> {
    let (what, detail) = &**ans.cert_log.as_ref()?;
    match run_dir {
        Ok(dir) => {
            crate::disk::log_line(
                &dir.join("lifecycle-cert.log"),
                format!("{now} {what} bead={id} {detail}\n"),
            );
            None
        }
        Err(e) => Some(format!("spira-lc: {e} — lifecycle-cert.log not written")),
    }
}

/// What the CLI sends for a composed verb: `close --reason-file <file>` reads the caller's file
/// here, as the caller, and sends it as the request body (`--reason-file -`), so the service
/// never reads a path of the caller's; `-` sends this process's stdin. A file that cannot be read
/// is sent as named, so the service's answer is the refusal the verb has always given.
pub fn client_request(
    argv: &[String],
    stdin: &mut dyn FnMut() -> Result<String, String>,
) -> (Vec<String>, Option<String>) {
    let mut argv = argv.to_vec();
    if argv.first().map(String::as_str) == Some("content") && crate::content::takes_body(&argv[1..])
    {
        let body = stdin().ok();
        return (argv, body);
    }
    if argv.first().map(String::as_str) != Some("close") {
        return (argv, None);
    }
    let Some(i) = argv
        .iter()
        .position(|a| a == "--reason-file")
        .map(|i| i + 1)
        .filter(|&i| i < argv.len())
    else {
        return (argv, None);
    };
    let body = if argv[i] == "-" {
        stdin().ok()
    } else {
        std::fs::read_to_string(&argv[i]).ok()
    };
    match body {
        Some(b) => {
            argv[i] = "-".into();
            (argv, Some(b))
        }
        None => (argv, None),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test_id(thop7gm)]
    #[test]
    fn the_doors_contract_check_is_the_full_one_on_a_batch_bound_and_is_waited_on_for_half_a_step()
    {
        let pinned = crate::serve::Deadlines::of(std::time::Duration::from_millis(750));
        let contract = super::door_contract("home".into(), &pinned);
        assert_eq!(contract.home_repo, "home");
        assert_eq!(
            contract.invocation,
            Some(bead::filing::Invocation {
                bound: DOOR_CHECK_BOUND
            })
        );
        assert_eq!(
            contract.remembers_for(),
            Some(step_deadline(pinned.default) / 2)
        );
    }

    use super::*;

    fn held_world(
        tag: &str,
    ) -> (
        testkit::TempDir,
        std::path::PathBuf,
        BTreeMap<String, String>,
    ) {
        let dir = testkit::TempDir::new(tag);
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[("SPIRA_REPO_MAP", ""), ("SPIRA_HOME_REPO", "spira")],
        );
        let env = [("SPIRA_TOML".to_string(), toml.display().to_string())].into();
        (dir, toml, env)
    }

    #[test_id(twt3d9b)]
    #[test]
    fn a_repo_table_added_to_the_config_is_in_the_next_held_registry() {
        let (dir, toml, env) = held_world("lc-held-registry-toml");
        let home = spira_config::process::fixture_home();
        let held = HeldRegistry::default();
        let names = || held.get(&env, &home).names();
        assert!(!names().contains(&"newer".to_string()));
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push_str(&format!(
            "\n[repo.newer]\npath = \"{}\"\nmode = \"push\"\n",
            dir.join("newer").display()
        ));
        std::fs::write(&toml, text).unwrap();
        assert!(names().contains(&"newer".to_string()), "{:?}", names());
    }

    #[test_id(twrsvbp)]
    #[test]
    fn a_registry_whose_config_did_not_resolve_is_not_held() {
        let (dir, _toml, _env) = held_world("lc-held-registry-failed");
        let absent = dir.join("absent.toml").display().to_string();
        let env = [("SPIRA_TOML".to_string(), absent)].into();
        let home = spira_config::process::fixture_home();
        let held = HeldRegistry::default();
        held.get(&env, &home);
        held.get(&env, &home);
        assert_eq!(held.resolves(), 2);
    }

    #[test_id(tjbghvq)]
    #[test]
    fn a_registry_built_while_the_map_could_not_be_read_is_not_held() {
        let dir = testkit::TempDir::new("lc-held-registry-unread");
        let map = dir.join("map-is-a-directory");
        std::fs::create_dir(&map).unwrap();
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_REPO_MAP", &map.display().to_string()),
                ("SPIRA_HOME_REPO", "spira"),
            ],
        );
        let env = [("SPIRA_TOML".to_string(), toml.display().to_string())].into();
        let home = spira_config::process::fixture_home();
        let held = HeldRegistry::default();
        held.get(&env, &home);
        held.get(&env, &home);
        assert_eq!(held.resolves(), 2);
    }

    #[test_id(ty6cksb)]
    #[test]
    fn the_git_proved_caller_verbs_stay_with_the_caller_and_every_other_composed_verb_is_served() {
        for v in [
            "deliver",
            "content-on-base",
            "show",
            "event",
            "close-on-land",
            "serve",
        ] {
            assert!(!is_served(v), "{v}");
        }
        for v in [
            "close",
            "reopen",
            "unland",
            "reconcile-closed",
            "close-ask",
            "hold",
            "unhold",
            "drop",
            "disposition",
            "held",
            "reply",
            "content",
            "certify",
        ] {
            assert!(is_served(v), "{v}");
        }
    }

    #[test_id(tkaog64)]
    #[test]
    fn a_reason_file_is_read_by_the_caller_and_sent_as_the_body() {
        let dir = testkit::TempDir::new("lc-composed-reason");
        let f = dir.join("why");
        std::fs::write(&f, "landed: abc").unwrap();
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut none = || Err::<String, String>("no stdin".into());
        let (argv, body) = client_request(
            &v(&["close", "sp-a", "--reason-file", f.to_str().unwrap()]),
            &mut none,
        );
        assert_eq!(
            (argv, body),
            (
                v(&["close", "sp-a", "--reason-file", "-"]),
                Some("landed: abc".into())
            )
        );
        let mut piped = || Ok::<String, String>("from stdin".into());
        assert_eq!(
            client_request(&v(&["close", "sp-a", "--reason-file", "-"]), &mut piped)
                .1
                .as_deref(),
            Some("from stdin")
        );
        let missing = v(&["close", "sp-a", "--reason-file", "no/such/file"]);
        assert_eq!(
            client_request(&missing, &mut none),
            (missing.clone(), None),
            "an unreadable file is sent as named; the service refuses it"
        );
        assert_eq!(
            client_request(&v(&["hold", "sp-a", "wait"]), &mut piped).1,
            None,
            "only close and a content write that takes one send a body"
        );
    }

    #[test_id(t9ds4w2)]
    #[test]
    fn a_content_write_that_takes_a_body_sends_the_callers_stdin() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut piped = || Ok::<String, String>("the body".into());
        for argv in [
            v(&["content", "note", "sp-a", "--stdin", "--writer", "bead.sh"]),
            v(&[
                "content",
                "create",
                "T",
                "--type",
                "task",
                "--body-file",
                "-",
                "--silent",
            ]),
        ] {
            assert_eq!(
                client_request(&argv, &mut piped),
                (argv.clone(), Some("the body".into())),
                "{argv:?}"
            );
        }
        let mut never = || -> Result<String, String> {
            panic!("stdin is not read for a write that takes no body")
        };
        for argv in [
            v(&["content", "note", "sp-a", "text", "--writer", "bead.sh"]),
            v(&["content", "label", "add", "sp-a", "x"]),
            v(&["content", "show", "sp-a"]),
        ] {
            assert_eq!(client_request(&argv, &mut never).1, None, "{argv:?}");
        }
    }

    #[test_id(tsbgecd)]
    #[test]
    fn the_guard_steps_of_one_request_share_three_quarters_of_its_deadline() {
        assert_eq!(
            super::step_deadline(Duration::from_millis(2000)),
            Duration::from_millis(500)
        );
        let clock = ports::VirtualClock::new(0);
        let steps = super::GuardSteps::new(
            Some(Duration::from_millis(10)),
            std::sync::Arc::new(clock.clone()),
        );
        let mut ran = 0;
        for _ in 0..8 {
            steps.step("show", (), || {
                ran += 1;
                clock.advance(9);
            });
        }
        assert!(ran < 8, "steps kept starting past the guard's budget");
        assert_eq!(steps.tripped().map(|(name, _)| name), Some("show"));
    }
}
