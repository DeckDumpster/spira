//! The run: decline or claim, build the workspace, render the brief, run the session.
//! verdict.rs judges what the session left; teardown.rs accounts for it.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use spira_config::fact_kind::{self, FactKind};

use crate::acp;
use crate::bd::{self, BeadRow};
use crate::brief::{self, FixtureInfo, Tokens};
use crate::checkpoint;
use crate::claim::{self, Selection, Selector};
use crate::conf::{self, Conf, Rune, SystemPrompt};
use crate::decide::{self, WorldStop};
use crate::direct;
use crate::executor;
use crate::ledger::{self, Ledger};
use crate::pilgrim_site;
use crate::ports::{s, Bd, Env, Exec, Git, Seam};
use crate::restrict;
use crate::seam::Snapshot;
use crate::session::{self, Beat, Heartbeat, Launcher, SessionSpec, Stop};
use crate::session_feed::{Renewal, SessionFeed};
use crate::stack;
use crate::trace;
use crate::util::{self, Out, Sink};
use crate::worktree;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Claim,
    DryRun,
    /// `dwarf direct`: claim this one named bead, past the ready set, the caps and the world's state.
    Directed(crate::direct::Direct),
}

/// The adapter's reason for ending a session its tool had opened; `None` when none was opened.
fn why_the_session_ended(saga: &Path, mark: &str) -> Option<String> {
    let entries = saga::read_attempt(saga, mark).ok()??;
    let opened = entries
        .iter()
        .rposition(|e| matches!(e.body, saga::Body::SessionOpened { .. }))?;
    match &entries[opened].body {
        saga::Body::SessionOpened { session, .. } if session.value().is_some() => {}
        _ => return None,
    }
    entries[opened..].iter().rev().find_map(|e| match &e.body {
        saga::Body::TurnEnded {
            why: saga::Why::Error,
            detail,
            ..
        } => detail.value().cloned(),
        _ => None,
    })
}

/// Ranked ids to try in order, which of them are resumable, and the rank's tier label.
type Candidates = (Vec<String>, Vec<String>, Option<String>);

/// Why the work phase stopped early. Every variant still runs the teardown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abort {
    /// dwarf.sh's `die`: `FATAL <msg>` on stderr, rc 1.
    Die(String),
    /// A plain `exit <n>` inside the armed region, with why when `n` is not 0.
    Exit(i32, String),
    /// TERM/INT, or the heartbeat's own trip: rc 128+sig.
    Signal(i32),
    /// The harness cannot start the session (config it needs is absent): the work is not at
    /// fault, so the teardown records a harness red and charges no attempt.
    Harness(String),
    /// No build folder can be had, at the ceiling or for want of room: nothing is wrong with the
    /// work or the harness, so the teardown releases the bead and parks nothing.
    LeaseRefused(String),
    /// The session finished but its result could not be synced to Home: the attempt holds it
    /// pending, so the teardown leaves the item, its claim and its slot as they are.
    Pending(String),
    /// No launch of the session ever wrote a line: released, nothing charged.
    Silent,
}

pub struct Deps<'a> {
    pub bd: &'a dyn Bd,
    pub seam: &'a dyn Seam,
    pub git: &'a dyn Git,
    pub exec: &'a dyn Exec,
    pub launcher: &'a dyn Launcher,
    pub sink: &'a dyn Sink,
    pub env: &'a Env,
    pub clock: &'a (dyn Fn() -> i64 + Sync),
    /// The call jitter's sleep (sp-f4ig1): one second at a time, the stop flag checked between.
    pub sleep: &'a (dyn Fn(Duration) + Sync),
    /// Starts the box that reads a sign-in's usage when a reading is owed.
    pub readers: &'a dyn restrict::UsageReaders,
}

/// Everything learned along the way — dwarf.sh's globals, now fields.
#[derive(Debug, Default)]
pub struct State {
    /// `persona.<rune>.agent`: the program this rune's sessions run; `None` runs `SPIRA_AGENT`.
    pub own_agent: Option<String>,
    /// `persona.<rune>.launch_policy`, resolved; `None` runs the persona's own launch.
    pub launch_policy: Option<spira_config::launch::Policy>,
    /// The registered executor `persona.<rune>.executor` names, which a persona with no launch
    /// policy launches on; `None` is `local`.
    pub persona_executor: Option<crate::executor::Registered>,
    /// Why this persona's `local` launches cannot run on this machine, for a persona whose other
    /// launches are registered and so are not refused with it.
    pub local_refusal: Option<String>,
    /// The launch profile the claimed bead runs on, recorded on its row.
    pub launch: Option<lifecycle::bead::LaunchAssignment>,
    /// The Claude config directory the session signs in on, once `main` has found a sign-in in it.
    pub claude_config_dir: Option<PathBuf>,
    /// `persona.<rune>.sign_ins`, as listed.
    pub sign_ins: Vec<spira_config::SignInEntry>,
    /// The sign-in of another tool the session runs on; `None` runs it on Claude Code.
    pub tool_sign_in: Option<restrict::SignIn>,
    /// Whether this machine's sign-in and agent are checked for the run: a persona with a `local`
    /// launch.
    pub controller_checked: bool,
    /// Whether a failed controller check passes over the `local` candidates and lets the run go on.
    pub tolerates_local_refusal: bool,
    /// Why each directed claim attempt was turned away, for the refusal the launcher reports.
    pub refused: Vec<String>,
    pub dwarf: String,
    /// The claim holder: `dwarf-<name>@<pid>.<starttime>`, one per process (spira_config::session).
    pub holder: String,
    pub bead: String,
    pub claimed: Option<BeadRow>,
    /// The claimed bead's `show --json`, read once; the hash, the label checks, the branch and the notes read it.
    pub claimed_raw: String,
    pub repo_name: String,
    pub repo: PathBuf,
    pub repo_land: String,
    pub branch: String,
    pub pidfile: Option<PathBuf>,
    pub logf: Option<PathBuf>,
    pub work: Option<PathBuf>,
    pub base: String,
    pub base_branch: String,
    pub base_remote: String,
    pub base_fq: String,
    pub world_was_stopped: bool,
    pub fixture: Option<FixtureInfo>,
    pub fixture_lib: Option<PathBuf>,
    pub session_started: bool,
    /// The box ended before its tool started: the sign-in's usage is used up or unreadable.
    pub usage_refusal: Option<spira_config::tool_usage::Gate>,
    pub harness_red: Option<String>,
    /// The harness red ended a session its tool had opened.
    pub session_broke: bool,
    /// Why the run failed with no session launched.
    pub pre_session_why: Option<String>,
    pub lease_refused: Option<String>,
    pub result_pending: Option<String>,
    /// Every launch was ended for writing no first line.
    pub silent_start: bool,
    /// The claude session id this run launched or resumed (empty before launch).
    pub session_id: String,
    /// The session carries on an earlier one, so its first request holds that conversation.
    pub resumed: bool,
    pub session_rc: i32,
    /// The launcher call's own wall time; `None` when no session launched, where
    /// [`State::claimed_at`] stands in.
    pub session_wall_s: Option<i64>,
    /// The clock when the launcher returned; `None` when no session launched.
    pub session_exited_at: Option<i64>,
    /// The claim was taken before the session began: the row and its charge are not this run's.
    pub claim_lost: bool,
    /// When this run's bead reached SUBMITTED, as the lifecycle row recorded it at teardown.
    pub submitted_at: Option<i64>,
    /// The clock at the claim; the wall time of a run that ended before any launch.
    pub claimed_at: Option<i64>,
    /// The verdict's `committed`; false until the verdict block ran.
    pub committed: bool,
    /// The branch's tip (full hash), read right before the session starts (sp-1zxru-2).
    /// Empty (never read) or `?` (the read failed) both compare unequal to nothing but
    /// themselves — [`decide::tip_moved`] treats either as "cannot tell", not as moved.
    /// Distinct from `committed` (`verdict_committed`'s own job: a commit naming this bead
    /// ANYWHERE in the window, branch or landing refs, for the close/SOP/eviction
    /// checks that must see a prior session's work too): this field answers only "did THIS
    /// session's own turn move the branch" — the Unlanded/NoProgress split needs that
    /// narrower question, or a branch already ahead from an earlier session reads
    /// `committed` forever and never lands in NoProgress no matter how many more sessions
    /// add nothing (sp-iku03, sp-al5ng).
    pub session_start_tip: String,
    /// The registered executor this persona's sessions run on; `None` is `local`.
    pub executor: Option<crate::executor::Registered>,
    pub lc_model_restricted: bool,
    /// The raise time of an ask hold a directed claim found already on the row.
    pub inherited_ask: Option<i64>,
    /// The stronger model this claim runs on, and the rejection history its brief carries.
    pub model_override: Option<String>,
    pub rejection_brief: String,
    pub requeue_cause: Option<String>,
    pub requeue_why: String,
    pub session_epoch: i64,
    /// Kill time the brief promised the model; checked again at launch.
    pub wall_deadline: Option<i64>,
    pub rebase_conflicts: String,
    pub claim_head: String,
    /// The claim's stack proposal (design stacked-dependents-2026-09-28 §1): the certified
    /// tip of every prerequisite this claim was built on, keyed by prerequisite bead id.
    /// Empty for a claim that is not stacked on anything.
    pub stack: std::collections::BTreeMap<String, String>,
    /// The owned build directory this run leased (sp-ke0uk8), held until teardown ends.
    pub build_dir: Option<spira_config::build_dir::Lease>,
    /// What this run publishes about its session; shared with the heartbeat.
    pub feed: Option<Arc<SessionFeed>>,
}

/// `spira-lc phase`'s exit for a move the machine refused (not WORKING, not the holder, not forward).
pub const PHASE_REFUSED: i32 = 3;

/// The launch a candidate would run on, and whether this claim is the one to record it.
struct Launching {
    assignment: lifecycle::bead::LaunchAssignment,
    fresh: bool,
    registered: bool,
}

/// What one claim pass has already learned about a launch, so a launch is judged once a pass.
#[derive(Default)]
struct Judged {
    local_open: std::collections::BTreeMap<String, bool>,
    asked: std::collections::BTreeMap<String, executor::Readiness>,
}

pub struct Run<'a> {
    pub d: Deps<'a>,
    pub conf: Conf,
    pub rune: Rune,
    pub snap: Snapshot,
    pub mode: Mode,
    pub ledger: Ledger,
    pub pid: u32,
    pub own_unit: String,
    pub t0: i64,
    /// `spira-claim`, by name on the launcher's PATH; a field so a test can point it at a fixture.
    pub claim_bin: String,
    /// Where reports are published; a field so a test can keep them off any broker.
    pub bus: spira_pub::report::Bus,
    pub stop: Arc<Stop>,
    pub hb_shutdown: Arc<AtomicBool>,
    pub hb_done: Arc<AtomicBool>,
    pub rune_file: PathBuf,
    pub s: State,
}

impl<'a> Run<'a> {
    pub fn now(&self) -> i64 {
        (self.d.clock)()
    }

    pub fn log(&self, msg: &str) {
        self.d.sink.out(&util::log_line(self.now(), msg));
    }

    pub fn die_line(&self, msg: &str) {
        self.d
            .sink
            .err(&util::log_line(self.now(), &format!("FATAL {msg}")));
    }

    /// A lib.sh function whose stdout is the answer; its stderr is passed through.
    pub fn sv(&self, f: &str, args: &[String]) -> Out {
        let o = self.d.seam.call(f, args);
        for l in o.stderr.lines() {
            self.d.sink.err(l);
        }
        o
    }

    /// A lib.sh function called for its effect; what it prints is passed through.
    pub fn sdo(&self, f: &str, args: &[String]) -> i32 {
        let o = self.d.seam.call(f, args);
        for l in o.stdout.lines() {
            self.d.sink.out(l);
        }
        for l in o.stderr.lines() {
            self.d.sink.err(l);
        }
        o.code
    }

    pub fn note(&self, text: &str) {
        bd::note(self.d.bd, &self.s.bead, text);
    }

    pub fn release(&self) {
        self.sdo("release_own_claim", &s(&[&self.s.bead]));
    }

    /// Hands back a claim no session ran on. The `unjudged-` cause keeps the attempt fold
    /// from charging the `claimed` fact the claim wrote.
    fn release_unjudged(&self, status: &str) {
        self.release();
        self.bump_requeue(&format!("unjudged-{status}"));
    }

    /// Record this run's next phase on the bead's lifecycle row. Best-effort: a refusal (the
    /// row already left WORKING, or the machine is unreachable) never ends the run.
    pub fn phase(&self, name: &str) {
        let o = self.d.exec.exec(
            "spira-lc",
            &s(&["phase", &self.s.bead, &self.s.holder, name]),
            None,
            None,
        );
        if o.code != 0 && o.code != crate::run::PHASE_REFUSED {
            self.log(&format!(
                "{}: lifecycle phase {name} not recorded (rc={}): {}",
                self.s.bead,
                o.code,
                o.first_err_line()
            ));
        }
    }

    pub fn bead_reopen(&self, cause: &str, note: &str) -> i32 {
        self.sdo("bead_reopen", &s(&[&self.s.bead, cause, note]))
    }

    /// The digest of the bead's latest `fast-tier-red` fact; empty when it has none.
    pub fn last_fast_tier_red(&self) -> String {
        let o = self.d.exec.exec(
            "spira-lc",
            &s(&[
                "fact",
                "list",
                "--ids",
                &self.s.bead,
                "--kinds",
                fact_kind::FAST_TIER_RED.as_str(),
            ]),
            None,
            None,
        );
        if !o.success() {
            return String::new();
        }
        checkpoint::parse_facts(&o.stdout)
            .into_iter()
            .rev()
            .find(|f| f.kind == fact_kind::FAST_TIER_RED.as_str())
            .map(|f| f.cause)
            .unwrap_or_default()
    }

    /// Every send-back of the bead, newest first: a gate or round `eject-failure`, or a `send-back`.
    pub fn send_backs(&self) -> Vec<brief::SendBack> {
        let kinds = format!("{},{}", fact_kind::EJECT_FAILURE, fact_kind::SEND_BACK);
        let o = self.d.exec.exec(
            "spira-lc",
            &s(&["fact", "list", "--ids", &self.s.bead, "--kinds", &kinds]),
            None,
            None,
        );
        if !o.success() {
            return Vec::new();
        }
        let mut sends: Vec<brief::SendBack> = checkpoint::parse_facts(&o.stdout)
            .into_iter()
            .filter_map(brief::SendBack::from_fact)
            .collect();
        sends.sort_by_key(|f| f.at_epoch);
        sends.reverse();
        sends
    }

    /// Every bead the lifecycle record's `claim.blocks` names, read now: the ids the readiness rule judges.
    pub(crate) fn walks(&self) -> pilgrimage::Walks {
        let endpoint = self.conf.s("SPIRA_METRICS_ENDPOINT");
        pilgrimage::Walks::new(
            self.run_dir(),
            spira_otel::metrics::MetricsSink::new(
                Some(endpoint.as_str()).filter(|e| !e.is_empty()),
                "spira-pilgrimage",
                std::time::Duration::from_millis(500),
            ),
            u64::try_from(self.now()).unwrap_or_default(),
        )
    }

    /// Records that this session walks: the build landed when the last blocker did.
    fn walk_starts(&self, bead: &str) {
        let landed = self.dependencies().iter().filter_map(|d| d.since).max();
        let landed = u64::try_from(landed.unwrap_or_else(|| self.now())).unwrap_or_default();
        if let Err(e) = self.walks().start(bead, landed) {
            self.log(&format!("{}: {bead}: walk not recorded: {e}", self.f()));
        }
    }

    fn dependencies(&self) -> Vec<brief::Dep> {
        let show = |id: &str| -> Result<serde_json::Value, String> {
            let o = self.d.exec.exec("spira-lc", &s(&["show", id]), None, None); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
            if !o.success() {
                let said = o
                    .stderr
                    .lines()
                    .chain(o.stdout.lines())
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
                    .to_string();
                return Err(format!("rc={}: {said}", o.code));
            }
            let v: serde_json::Value =
                serde_json::from_str(o.stdout.trim()).map_err(|e| format!("not JSON: {e}"))?;
            v.get("bead")
                .filter(|b| b.is_object())
                .cloned()
                .ok_or_else(|| "no bead in the answer".to_string())
        };
        let own = match show(&self.s.bead) {
            Ok(own) => own,
            Err(e) => {
                return vec![brief::Dep {
                    id: self.s.bead.clone(),
                    state: format!("cannot tell (this bead's own blockers could not be read: {e})"),
                    since: None,
                    commit: None,
                }]
            }
        };
        let ids: Vec<String> = own["claim"]["blocks"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|i| i.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        ids.into_iter()
            .map(|id| match show(&id) {
                Err(e) => brief::Dep {
                    id,
                    state: format!("cannot tell ({e})"),
                    since: None,
                    commit: None,
                },
                Ok(b) => {
                    let state = b["state"].as_str().unwrap_or("").to_string();
                    let commit = matches!(state.as_str(), "LANDED" | "DONE")
                        .then(|| {
                            self.d
                                .git
                                .git(
                                    &self.s.repo,
                                    &["log", "--format=%h", "--grep", &id, "-n1", &self.s.base_fq],
                                )
                                .stdout
                                .trim()
                                .to_string()
                        })
                        .filter(|c| !c.is_empty());
                    brief::Dep {
                        since: b["updated_at"].as_i64(),
                        state,
                        commit,
                        id,
                    }
                }
            })
            .collect()
    }

    /// The stack the lifecycle row records now: `work stack-on` can change it after the claim. The
    /// claim's own when the row cannot be read.
    pub(crate) fn current_stack(&self) -> std::collections::BTreeMap<String, String> {
        let o = self
            .d
            .exec
            .exec("spira-lc", &s(&["show", &self.s.bead]), None, None); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        let row: Option<serde_json::Value> = o
            .success()
            .then(|| serde_json::from_str(o.stdout.trim()).ok())
            .flatten();
        let recorded = row
            .as_ref()
            .and_then(|v| v["bead"]["stack"].as_str())
            .and_then(|t| {
                serde_json::from_str::<std::collections::BTreeMap<String, String>>(t).ok()
            });
        recorded.unwrap_or_else(|| {
            self.log(&format!(
                "{}: {} — the row's stack could not be read; reading against the claim's stack",
                self.f(),
                self.s.bead
            ));
            self.s.stack.clone()
        })
    }

    /// The ref this session's "ahead of base" reads count from, for `stack`: the claim's own base
    /// while the stack is the claim's, else the landing ref with `stack`'s tips merged onto it.
    pub(crate) fn base_fq_for(&self, stack: &std::collections::BTreeMap<String, String>) -> String {
        if *stack == self.s.stack {
            return self.s.base_fq.clone();
        }
        let repo = self.s.repo.display().to_string();
        let landing = Some(spira_config::repos::qualify_base_ref(&self.s.base, &repo))
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| self.s.base.clone());
        stack::build_stacked_base(self.d.git, &self.s.repo, &landing, stack).unwrap_or_else(
            |conflict| {
                self.log(&format!(
                    "{}: {} — {}; reading against the claim's base",
                    self.f(),
                    self.s.bead,
                    conflict.note()
                ));
                self.s.base_fq.clone()
            },
        )
    }

    /// The brief's leading sections: why the bead was sent back, then its last closeout failure.
    pub(crate) fn lead_briefs(
        &self,
        work: &Path,
        head: &str,
        amendments: &[spira_config::amendment::Record],
    ) -> String {
        let heads = [self.s.claim_head.as_str(), head];
        let red = self.last_fast_tier_red();
        let stack = self.current_stack();
        let base_fq = self.base_fq_for(&stack);
        format!(
            "{}{}{}{}",
            brief::stacked_brief(&stack),
            brief::dependencies_brief(&self.dependencies()),
            brief::send_back_brief(&self.send_backs(), amendments, &heads),
            brief::fast_tier_red_brief(&crate::fast_tier::current_digest(
                self.d.git,
                &self.s.repo,
                work,
                &base_fq,
                &red
            ))
        )
    }

    pub fn record_fact(&self, kind: FactKind, cause: &str) {
        let o = self.d.exec.exec(
            "spira-lc",
            &s(&[
                "fact",
                "add",
                &self.s.bead,
                "--kind",
                kind.as_str(),
                "--actor",
                &self.s.dwarf,
                "--cause",
                cause,
            ]),
            None,
            None,
        );
        if !o.success() {
            self.log(&format!(
                "{}: {} could not record {kind} fact (rc={})",
                self.f(),
                self.s.bead,
                o.code
            ));
        }
    }

    pub fn bump_requeue(&self, cause: &str) {
        self.sdo("bump_requeue", &s(&[&self.s.bead, cause]));
    }

    pub fn home(&self) -> &Path {
        &self.conf.home
    }

    pub fn run_dir(&self) -> &Path {
        &self.conf.run
    }

    pub fn f(&self) -> &str {
        &self.rune.name
    }

    /// `ledger_done <rc> <status>`: the line, then tsd and the rapid-recur check.
    pub fn ledger_done(&self, rc: i32, status: &str) {
        let saga = self.s.logf.as_deref().map(saga::saga_path);
        let mut fields = ledger::session_result_fields(saga.as_deref(), &self.conf.trace_mark())
            .unwrap_or_else(|refusal| {
                self.log(&format!("{}: {}: {refusal}", self.f(), self.s.bead));
                ledger::SessionFields::default()
            });
        fields.fill_wall(
            self.s
                .session_wall_s
                .or_else(|| self.s.claimed_at.map(|t| (self.now() - t).max(0))),
        );
        if let (Some(l), Ok(model)) = (&self.s.launch, self.session_model()) {
            fields.launch = Some((l.profile.clone(), model));
        }
        self.ledger
            .done(self.now(), self.f(), &self.s.bead, rc, status, &fields);
        self.meter_after_submit(status);
        self.meter_first_request(&fields);
        trace::tsd_dwarf_session(
            self.d.exec,
            &self.run_dir().display().to_string(),
            &self.s.bead,
            self.f(),
            rc,
            status,
            &fields,
        );
        self.rapid_recur_check();
    }

    fn meter_first_request(&self, fields: &ledger::SessionFields) {
        let Some(tokens) = fields.first_request_tok.filter(|_| !self.s.resumed) else {
            return;
        };
        spira_otel::metrics::process::gauge(
            "dwarf_first_request_tokens",
            tokens as f64,
            &[("rune", self.f()), ("repo", &self.s.repo_name)],
        );
    }

    /// A submitted run's two holds on its build slot after `work submit`: the session still
    /// running, then the teardown. A run that never submitted pushes neither.
    fn meter_after_submit(&self, status: &str) {
        let (Some(submitted), Some(exited)) = (self.s.submitted_at, self.s.session_exited_at)
        else {
            return;
        };
        let labels = |part: &'static str| [("part", part), ("rune", self.f()), ("status", status)];
        spira_otel::metrics::process::seconds(
            "dwarf_after_submit_seconds",
            (exited - submitted).max(0) as f64,
            &labels("session"),
        );
        spira_otel::metrics::process::seconds(
            "dwarf_after_submit_seconds",
            (self.now() - exited).max(0) as f64,
            &labels("teardown"),
        );
    }

    /// The last `n` `done` lines this bead has in the ledger, a held worktree, a refused
    /// build folder lease, an unbuildable stack and an activation's stop excluded: none says anything about the bead.
    pub(crate) fn recent_done_lines(&self, id: &str, n: usize) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(self.conf.ledger()) else {
            return vec![];
        };
        let needle = regex::Regex::new(&format!(r" done \S+ {} ", regex::escape(id))).unwrap();
        let matches: Vec<&str> = text
            .lines()
            .filter(|l| {
                needle.is_match(l)
                    && !decide::stopped_by_activation(l)
                    && ![
                        " status=worktree-held ",
                        " status=lease-refused ",
                        " status=stack-conflict ",
                        " status=stack-missing ",
                    ]
                    .iter()
                    .any(|s| l.contains(s))
            })
            .collect();
        matches[matches.len().saturating_sub(n)..]
            .iter()
            .map(|l| l.to_string())
            .collect()
    }

    /// `rapid_recur_check`: three (SPIRA_RAPID_RECUR_THRESHOLD) consecutive sub-10s `done`
    /// lines for this bead are a setup loop that recurs identically on every retry
    /// (law-a-retry-must-change-an-input) — park with the ask label and `overseer` rather
    /// than keep re-calling into the same fault. Reads the ledger the `done` line above
    /// just wrote. A `done` line's wall time is the launcher's, else claim-to-exit; only a
    /// line with neither reads `?`, and that still counts.
    fn rapid_recur_check(&self) {
        let id = self.s.bead.clone();
        if id.is_empty() {
            return;
        }
        let threshold = self.conf.i("SPIRA_RAPID_RECUR_THRESHOLD").max(0) as usize;
        if threshold == 0 {
            return;
        }
        let lines = self.recent_done_lines(&id, threshold);
        let tail: Vec<&str> = lines.iter().map(String::as_str).collect();
        let count = decide::rapid_recur_streak(&tail);
        if count < threshold as i64 {
            return;
        }
        // Already parked is the row's ask hold, never a label (sp-psztcc).
        if self.lc_bead(&id).is_some_and(|r| r.held("ask")) {
            return;
        }
        self.log(&format!("{}: {id} RAPID-RECUR: {count} consecutive sub-10s runs — parking, a setup loop cannot be learned from a retry", self.f()));
        let _ = self.d.bd.bd(&s(&["label", "add", &id, "overseer"]));
        // spira-lc's caller verb, as in verdict.rs's eviction-race escalation.
        let _ = self.hold_unless_terminal(
            &id,
            "ask",
            &format!("rapid-recur: {count} consecutive sub-10s dwarf calls"),
            self.f(),
            &[],
        );
        bd::note(
            self.d.bd,
            &id,
            &format!(
                "RAPID-RECUR: {count} consecutive sub-10s dwarf runs on {id}. Each call dies before meaningful work, suggesting a setup loop — the defect recurs identically on every retry. Parked with an ask hold (and the overseer label) instead of only annotated: a fourth call cannot learn anything the third did not. Check: worktree path, conflicting branches, or box state. Details in dwarf-ledger."
            ),
        );
        self.sdo(
            "spira_event",
            &s(&["dwarf.rapid", &id, &format!("Rapid-recur: {id} — {count} consecutive sub-10s dwarf calls (setup loop) — parked")]),
        );
    }

    /// A persona that requires a build spec stops at once on a bead without one: the bead is
    /// held with an ask for the Concierge, and no session starts to invent a mechanism.
    pub(crate) fn build_spec_gate(&mut self, c: &claim::Claimed) -> Option<i32> {
        if !self.rune.requires_build_spec
            || bead::has_build_spec(c.row.description.as_deref().unwrap_or(""))
        {
            return None;
        }
        let id = &c.id;
        let reason = format!("no build spec: {id} has no `{}` section naming the deliverable, the component it lives in and the behaviour that changes. A bead that states only a problem or an outcome is design work: file it --for spike for a proposed spec, or add the section.", bead::BUILD_HEADING);
        self.release_unjudged("no-build-spec");
        let _ = self.hold_unless_terminal(id, "ask", &reason, self.f(), &[]);
        self.note(&reason);
        self.log(&format!("{}: {id} {reason}", self.f()));
        self.ledger_done(0, "no-build-spec");
        Some(0)
    }

    /// A bead rejected twice claims on the persona's stronger model; at the ceiling it is
    /// released and held for the Concierge, unless the claim was directed.
    pub(crate) fn escalation_gate(&mut self, id: &str) -> Option<i32> {
        use spira_config::escalation::{self, Tier};
        let st = self.standing(id)?;
        match escalation::tier(&st) {
            Tier::Normal => None,
            Tier::Stronger => {
                let model = conf::persona_escalation_model(self.f(), &self.conf.s("SPIRA_TOML"))?;
                self.log(&format!(
                    "{}: {id} rejected {} times — claim runs on {model}",
                    self.f(),
                    st.rejections
                ));
                self.record_fact(
                    fact_kind::ESCALATED,
                    &format!("model={model} rejections={}", st.rejections),
                );
                self.s.rejection_brief = escalation::history_brief(&st.history, &model);
                spira_otel::metrics::process::event(
                    "escalated",
                    &[("rune", self.f()), ("model", &model)],
                );
                self.s.model_override = Some(model);
                None
            }
            Tier::Hold if matches!(self.mode, Mode::Directed(_)) => {
                self.log(&format!(
                    "{}: {id} directed claim proceeds past {}",
                    self.f(),
                    escalation::hold_reason(st.stronger_rejections)
                ));
                None
            }
            Tier::Hold => {
                spira_otel::metrics::process::event("held", &[("rune", self.f())]);
                self.release_unjudged("escalation-hold");
                let reason = escalation::hold_reason(st.stronger_rejections);
                self.record_fact(
                    fact_kind::ESCALATED,
                    &format!("hold rejections={}", st.stronger_rejections),
                );
                let _ = self.hold_unless_terminal(
                    id,
                    "manual",
                    &reason,
                    escalation::HOLD_ACTOR,
                    &["--purpose", "sequence"],
                );
                self.note(&reason);
                self.log(&format!("{}: {id} {reason}", self.f()));
                self.ledger_done(0, "escalation-hold");
                Some(0)
            }
        }
    }

    /// `phase` swallows the machine's refusal, so read the row once at the session boundary:
    /// a claim taken away is not spent on a model session. An unreadable row proceeds.
    pub(crate) fn confirm_claim_held(&mut self) -> Result<(), Abort> {
        let Some(row) = self.lc_bead(&self.s.bead) else {
            return Ok(());
        };
        if row.working() && row.holder.as_deref() == Some(self.s.holder.as_str()) {
            return Ok(());
        }
        self.log(&format!(
            "{}: {} is no longer held by {} (row reads state={} holder={}) — not starting a session",
            self.f(),
            self.s.bead,
            self.s.holder,
            row.state,
            row.holder.as_deref().unwrap_or("null")
        ));
        self.s.claim_lost = true;
        Err(Abort::Exit(0, String::new()))
    }

    fn check_stop(&self) -> Result<(), Abort> {
        match self.stop.signalled() {
            Some(sig) => Err(Abort::Signal(sig)),
            None => Ok(()),
        }
    }

    /// `capacity_paused`, in-process now (wave 4.26 — family K's home is this crate; dwarf
    /// is the probe's one owner).
    pub(crate) fn capacity_check(&self) -> crate::capacity::Verdict {
        let acct = crate::capacity::Account {
            rune: self.f(),
            dir: self.s.claude_config_dir.as_deref(),
            agent: self.s.own_agent.as_deref(),
        };
        let v =
            crate::capacity::check_and_probe(&self.conf, self.d.exec, self.now(), &acct, &self.bus);
        for l in &v.log {
            self.log(l);
        }
        v
    }

    fn take_name(&mut self) {
        // In-process (wave 4.23, sp-0ffox): this crate is dwarf_name_take's own owning
        // crate, so there is no cross-crate reason left to round-trip through lib.sh.
        let name = crate::naming::dwarf_name_take(self.run_dir(), self.f());
        let actor = format!("dwarf-{name}");
        let holder = spira_config::session::own_holder(&actor);
        let env = self.d.env;
        env.set("SPIRA_DWARF", &name);
        env.set("BEADS_ACTOR", &holder);
        env.set("GIT_AUTHOR_NAME", &actor);
        env.set("GIT_AUTHOR_EMAIL", &format!("{actor}@spira.local"));
        env.set("GIT_COMMITTER_NAME", &actor);
        env.set("GIT_COMMITTER_EMAIL", &format!("{actor}@spira.local"));
        self.s.dwarf = name;
        self.s.holder = holder;
    }

    // ==== the whole run ================================================================

    pub(crate) fn resolve_sign_in(&mut self) -> Result<(), String> {
        let spec = self.conf.s(spira_config::process::TOML_ENV);
        self.s.own_agent = spira_config::persona_agent(&spec, self.f())?;
        self.s.launch_policy = conf::persona_launch_policy(self.f(), &spec)?;
        self.s.persona_executor = executor::resolve(self.f(), &spec)?;
        let (any_local, any_registered) = self.launch_kinds();
        self.s.controller_checked = any_local;
        self.s.tolerates_local_refusal = any_registered;
        self.s.sign_ins = conf::persona_sign_ins(self.f(), &spec)?;
        // A registered executor holds its own sign-ins; which tool it runs is still picked here.
        let other_tools = !self
            .s
            .sign_ins
            .iter()
            .all(spira_config::SignInEntry::is_claude);
        if !self.s.controller_checked && !other_tools {
            return Ok(());
        }
        let signed = restrict::sign_in_checked(
            self.f(),
            &spec,
            &self.s.sign_ins,
            self.run_dir(),
            &self.conf.capacity_pause(),
            self.now(),
            Some(self.d.exec),
            self.s.controller_checked,
            self.d.readers,
            &self.account_params()?,
        );
        let signed = match signed {
            Ok(s) => s,
            Err(e) if self.s.tolerates_local_refusal => {
                self.s.local_refusal = Some(e.text);
                return Ok(());
            }
            Err(e) => {
                self.record_refusal(e.refusal.as_ref());
                return Err(e.text);
            }
        };
        if let Some(line) = signed.as_ref().and_then(|s| s.pick_line.as_deref()) {
            self.log(line);
            self.show_pick(line);
        }
        self.adopt_sign_in(signed);
        if !self.s.controller_checked {
            self.s.claude_config_dir = None;
        }
        Ok(())
    }

    pub(crate) fn adopt_sign_in(&mut self, signed: Option<restrict::SignIn>) {
        self.s.claude_config_dir = signed
            .as_ref()
            .and_then(restrict::SignIn::claude_dir)
            .map(Path::to_path_buf);
        self.s.tool_sign_in = signed.filter(|s| s.tool.is_some());
        if let Some(entry) = self.running_sign_in() {
            crate::builder_load::register(
                self.run_dir(),
                &entry.to_string(),
                &self.sign_in_reading(&entry),
                self.conf.i(crate::account_pick::Params::SAMPLES_KEY) as f64,
            );
        }
    }

    /// A session starts: the sign-in it runs on has had its turn.
    fn give_turn(&self) {
        if self.s.sign_ins.len() > 1 {
            crate::account_turns::give(
                self.run_dir(),
                self.f(),
                std::process::id(),
                self.running_sign_in().map(|e| e.to_string()).as_deref(),
            );
        }
    }

    /// The first picks after an activation go to the Concierge, once, for the operator to read.
    fn show_pick(&self, line: &str) {
        let home = std::env::var(spira_config::RELEASE_ENV).unwrap_or_default();
        let release = std::fs::canonicalize(&home).map_or(home, |p| p.display().to_string());
        let Some(ten) = crate::account_pick::record_pick(self.run_dir(), &release, line) else {
            return;
        };
        let body = format!("## Note\nThe first {} account picks since this release was activated, each with every account's score and the figures it came from:\n\n{ten}", crate::account_pick::SHOWN_AFTER_ACTIVATION);
        let _ = self.d.exec.exec(
            "env",
            &s(&[
                "SPIRA_MAIL_ALLOW_BLOCKING=1",
                "mail",
                "send",
                "concierge",
                "--from",
                "Dwarf <dwarf@spira>",
                "--subject",
                "the first ten account picks since activation",
                "--kind",
                "note",
            ]),
            Some(body.into_bytes()),
            None,
        );
    }

    pub(crate) fn account_params(&self) -> Result<crate::account_pick::Params, String> {
        crate::account_pick::Params::read(&|k| Ok(self.conf.s(k)))
    }

    /// The store's record of `id`, raw and as its row.
    fn shown(&self, id: &str) -> (String, Option<bd::BeadRow>) {
        let raw = bd::json(self.d.bd, &["show", id]);
        let row = bd::first_row(&raw).filter(|r| r.id == id);
        (raw, row)
    }

    /// The sign-in a claim of `id` takes instead of the rune's pick, when the item may not run on
    /// every listed one: sent back twice, it runs on Claude Code; in a repository a tool leaves
    /// out, never on that tool. `Ok(None)` leaves the pick standing; `Err` passes the item over.
    pub(crate) fn sign_in_for(
        &self,
        id: &str,
        registered: bool,
    ) -> Result<Option<restrict::SignIn>, String> {
        use spira_config::SignInEntry;
        let listed = &self.s.sign_ins;
        if listed.iter().all(SignInEntry::is_claude) {
            return Ok(None);
        }
        let spec = self.conf.s(spira_config::process::TOML_ENV);
        let (allowed, why) = self.allowed_sign_ins(id)?;
        if allowed.len() == listed.len() {
            return Ok(None);
        }
        if allowed.is_empty() {
            return Err(format!(
                "{id}: passed over — {why}, and persona.{}.sign_ins lists no sign-in it may run on",
                self.f()
            ));
        }
        let signed = restrict::sign_in_checked(
            self.f(),
            &spec,
            &allowed,
            self.run_dir(),
            &self.conf.capacity_pause(),
            self.now(),
            Some(self.d.exec),
            !registered,
            self.d.readers,
            &self.account_params().map_err(|e| format!("{id}: {e}"))?,
        )
        .map_err(|e| format!("{id}: passed over — {}", e.text))?;
        if let Some(signed) = &signed {
            if let Some(dir) = signed.claude_dir().filter(|_| !registered) {
                let entry = SignInEntry {
                    tool: spira_config::CLAUDE_TOOL.to_string(),
                    path: dir.to_path_buf(),
                };
                if !restrict::sign_in_open(
                    self.f(),
                    &entry,
                    &self.conf.capacity_pause(),
                    self.now(),
                ) {
                    return Err(format!(
                        "{id}: passed over — {why}, and that account is out of capacity"
                    ));
                }
            }
            self.log(&format!(
                "{}: {id}: {why}{}",
                self.f(),
                signed
                    .pick_line
                    .as_deref()
                    .map(|l| format!("; {l}"))
                    .unwrap_or_default()
            ));
        }
        Ok(signed)
    }

    /// The listed sign-ins `id` may run on, and why the others are not among them.
    pub(crate) fn allowed_sign_ins(
        &self,
        id: &str,
    ) -> Result<(Vec<spira_config::SignInEntry>, String), String> {
        use spira_config::escalation::{self, Tier};
        use spira_config::SignInEntry;
        let listed = &self.s.sign_ins;
        if listed.iter().all(SignInEntry::is_claude) {
            return Ok((listed.clone(), String::new()));
        }
        let spec = self.conf.s(spira_config::process::TOML_ENV);
        let doc = spira_config::load(Path::new(&spec))?;
        // An item whose send-backs cannot be read is treated as sent back twice.
        let claude_only = self
            .standing(id)
            .is_none_or(|st| escalation::tier(&st) != Tier::Normal);
        let (_, row) = self.shown(id);
        let Some(row) = row else {
            return Err(format!(
                "{id}: its repository cannot be read, so no sign-in can be chosen for it"
            ));
        };
        let repo = row
            .label_value("repo:")
            .unwrap_or_else(|| self.conf.repos.home_repo().to_string());
        let allowed: Vec<SignInEntry> = listed
            .iter()
            .filter(|e| {
                if e.is_claude() {
                    return true;
                }
                let left_out = doc
                    .tool
                    .get(&e.tool)
                    .and_then(|t| t.left_out_repos.as_ref())
                    .map(|l| l.items().to_vec())
                    .unwrap_or_default();
                // A misspelled name leaves nothing out, so it keeps the tool off every item.
                if let Some(unknown) = left_out.iter().find(|r| self.conf.repos.root(r).is_none()) {
                    self.log(&format!(
                        "{}: tool.{}.left_out_repos names {unknown:?}, which is no registered repository — {} takes no item until it does",
                        self.f(),
                        e.tool,
                        e.tool
                    ));
                    return false;
                }
                !claude_only && !left_out.contains(&repo)
            })
            .cloned()
            .collect();
        let why = if claude_only {
            "it was sent back twice, so it runs on Claude Code".to_string()
        } else {
            format!("a tool leaves repo:{repo} out")
        };
        Ok((allowed, why))
    }

    fn standing(&self, id: &str) -> Option<spira_config::escalation::Standing> {
        let o = self
            .d
            .exec
            .exec("spira-claim", &s(&["rejections", id]), None, None);
        o.success()
            .then(|| serde_json::from_str(o.stdout.trim()).ok())
            .flatten()
    }

    /// Whether any launch this persona can be given runs on `local`, and whether any runs on a
    /// registered executor.
    fn launch_kinds(&self) -> (bool, bool) {
        let local = |name: &str| name == spira_config::LOCAL_EXECUTOR;
        match &self.s.launch_policy {
            Some(p) => (
                p.profiles.values().any(|p| local(&p.executor)),
                p.profiles.values().any(|p| !local(&p.executor)),
            ),
            None => (
                self.s.persona_executor.is_none(),
                self.s.persona_executor.is_some(),
            ),
        }
    }

    /// Leaves the typed record of a refusal that stands until its input changes; `true` when no
    /// record of it stood.
    fn record_refusal(&self, r: Option<&spira_config::start_refusal::Refusal>) -> bool {
        r.is_some_and(|r| spira_config::start_refusal::record(self.run_dir(), r).unwrap_or(true))
    }

    /// The agent program must be there before anything is claimed.
    fn agent_refusal(&self) -> Option<spira_config::start_refusal::Refusal> {
        let f = self.f();
        let (input, text) = match &self.s.own_agent {
            Some(own) => (
                own.clone(),
                self.agent_bin().err()?
                    + &format!(". Install it there, or put {f} back on the default agent: spira-config unset persona.{f}.agent \"$SPIRA_TOML\""),
            ),
            None => {
                let agent = self.conf.agent();
                if !agent.contains('/') || spira_config::start_refusal::agent_present(&agent) {
                    return None;
                }
                let text = format!("{f}: SPIRA_AGENT names {agent}, which is not an executable program — not starting a session. Install it there, or set spira.agent to a program that exists: spira-config set spira.agent <path> \"$SPIRA_TOML\"");
                (agent, text)
            }
        };
        Some(spira_config::start_refusal::Refusal {
            kind: spira_config::start_refusal::Kind::Agent,
            rune: f.to_string(),
            input,
            text,
        })
    }

    /// The controller's agent check, for a run that launches on it. A persona that also launches
    /// on registered executors is not refused: its `local` candidates are passed over instead.
    pub(crate) fn check_controller_agent(&mut self) -> Result<(), String> {
        if self.mode == Mode::DryRun || !self.s.controller_checked {
            return Ok(());
        }
        let Some(r) = self.agent_refusal() else {
            return Ok(());
        };
        if self.s.tolerates_local_refusal {
            self.s.local_refusal.get_or_insert(r.text);
            return Ok(());
        }
        self.record_refusal(Some(&r));
        Err(r.text)
    }

    pub fn main(&mut self) -> i32 {
        if let Err(lines) = conf::fenced(
            self.f(),
            &self.rune.labels,
            &self.conf.s("SPIRA_SCOPE_LABEL"),
        ) {
            for l in lines {
                self.log(&l);
            }
            self.die_line(&format!(
                "{}: refusing to claim behind an unfenced predicate",
                self.f()
            ));
            return 1;
        }
        if let Err(why) = self.resolve_sign_in() {
            self.die_line(&why);
            return 1;
        }
        if let Err(text) = self.check_controller_agent() {
            self.die_line(&text);
            return 1;
        }
        self.ledger.trim();
        self.ledger.born(self.now(), self.f(), self.pid);
        let declined = if matches!(self.mode, Mode::Directed(_)) {
            self.capacity_decline()
        } else {
            self.decline()
        };
        if let Some(code) = declined {
            return code;
        }
        if self.mode == Mode::DryRun {
            return self.dry_run();
        }
        if let Err(code) = self.claim() {
            return code;
        }
        spira_otel::metrics::process::event("call", &[("rune", self.f())]);
        // ---- armed: every exit from here runs the teardown ----
        let rc = std::thread::scope(|sc| {
            let done = self.work(sc);
            let rc = self.work_ended(done);
            self.teardown(rc)
        });
        // The heartbeat has joined, so this drops the last handle, which delivers what is queued
        // before the process exits.
        self.s.feed = None;
        rc
    }

    /// How the work phase ended, as the rc and state the teardown reads.
    pub(crate) fn work_ended(&mut self, done: Result<(), Abort>) -> i32 {
        match done {
            Ok(()) => 0,
            Err(Abort::Die(m)) => {
                self.die_line(&m);
                self.explain_pre_session(1, &m);
                1
            }
            Err(Abort::Harness(m)) => {
                self.die_line(&m);
                self.explain_pre_session(1, &m);
                self.s.harness_red = Some(m);
                1
            }
            Err(Abort::LeaseRefused(m)) => {
                self.s.lease_refused = Some(m);
                0
            }
            Err(Abort::Silent) => {
                self.s.silent_start = true;
                0
            }
            Err(Abort::Pending(m)) => {
                self.s.result_pending = Some(m);
                0
            }
            Err(Abort::Exit(n, why)) => {
                self.explain_pre_session(n, &why);
                n
            }
            Err(Abort::Signal(sig)) => 128 + sig,
        }
    }

    /// Writes why a run that launched no session failed under its attempt header, and keeps it
    /// for the teardown's note.
    fn explain_pre_session(&mut self, rc: i32, why: &str) {
        if rc == 0 || self.s.session_exited_at.is_some() {
            return;
        }
        if let Some(logf) = &self.s.logf {
            let line = format!("pre-session exit rc={rc}: {why}");
            append(logf, &format!("{}\n", util::log_line(self.now(), &line)));
        }
        self.s.pre_session_why = Some(why.to_string());
    }

    /// The capacity / halted / draining / paused declines: Some(exit code) to stop.
    pub(crate) fn decline(&mut self) -> Option<i32> {
        let own = self.own_unit.clone();
        let have: i64 = self
            .sv("dwarf_count", &s(&[self.f(), &own]))
            .text()
            .trim()
            .parse()
            .unwrap_or(0);
        let mut limit = 1;
        let mut free = None;
        if self.rune.single_flight {
            free = Some((1 - have).max(0));
        }
        if self.rune.elastic {
            // SPIRA_MAX_DWARVES is registered (a real spira/conf.d default, 4) — reached
            // through `Conf::i`, never `self.conf.v` directly: that raw map read used to
            // let an absent/unparseable value silently skip this whole branch instead of
            // naming the key (per Ryan 2026-10-05, round 2: a missing key is an error).
            let max = self.conf.i("SPIRA_MAX_DWARVES");
            limit = max;
            let pool = (if max > have { max - have } else { 0 }).to_string();
            free = self
                .sv("rune_free", &s(&[self.f(), &pool, &own]))
                .text()
                .trim()
                .parse::<i64>()
                .ok();
        }
        if free == Some(0) {
            self.log(&format!(
                "{}: at capacity ({have}/{limit}), not calling",
                self.f()
            ));
            self.ledger.awake(self.now(), self.f(), "capacity");
            return Some(0);
        }
        if self.run_dir().join("world.halted").is_file() {
            self.log(&format!(
                "{}: halted — claiming nothing (world start to lift)",
                self.f()
            ));
            self.ledger.awake(self.now(), self.f(), "halted");
            return Some(0);
        }
        if let Some(why) = spira_config::scoped_stop::skip_if_stopped(
            self.run_dir(),
            &self.conf.repos.all(),
            self.f(),
            "dwarves",
        ) {
            self.log(&why);
            self.ledger.awake(self.now(), self.f(), "stopped");
            return Some(0);
        }
        if self.run_dir().join("world.draining").is_file() {
            self.log(&format!(
                "{}: draining — claiming nothing (world resume to lift)",
                self.f()
            ));
            self.ledger.awake(self.now(), self.f(), "draining");
            return Some(0);
        }
        self.capacity_decline()
    }

    /// The account out of capacity (or its pause file unreadable): nothing could run, so no claim.
    fn capacity_decline(&mut self) -> Option<i32> {
        // Only a Claude sign-in is ever out of capacity.
        if self.s.launch_policy.is_some()
            || self.s.persona_executor.is_some()
            || self.s.tool_sign_in.is_some()
        {
            return None;
        }
        match self.capacity_check().state {
            crate::capacity::Paused::Open => {}
            crate::capacity::Paused::Paused(left) => {
                self.log(&format!(
                    "{}: the account is out of capacity for another {left}s — claiming nothing",
                    self.f()
                ));
                self.ledger.awake(self.now(), self.f(), "paused");
                return Some(0);
            }
            crate::capacity::Paused::Unknown => {
                self.log(&format!("{}: the account's capacity pause file could not be read — claiming nothing (failing closed)", self.f()));
                self.ledger.awake(self.now(), self.f(), "paused");
                return Some(0);
            }
        }
        None
    }

    /// The ready set, as JSON: spira-claim's `rune-ready --json`, the lifecycle machine's
    /// claimable rows in this rune's partition — the rows CHECK 7 counted when it called
    /// this dwarf; bd supplies only their content.
    pub(crate) fn ready_set(
        &self,
        tries: u32,
        delay: Duration,
    ) -> Result<(String, Vec<String>), String> {
        let tries = tries.max(1);
        let mut last = Out::default();
        let express = self
            .d
            .env
            .seam_var("SPIRA_REQUIRE_EXPRESS")
            .is_some_and(|v| !v.is_empty());
        let argv = crate::seam::ready_set_argv(self.f(), express);
        for i in 1..=tries {
            last = self.d.seam.call("_dwarf_ready_set", &argv);
            if last.success() {
                return Ok(claim::split_ready(&util::json_only(&last.stdout), self.f()));
            }
            if i < tries {
                (self.d.sleep)(delay);
            }
        }
        Err(format!(
            "rune-ready: query failed after {tries} attempt(s): {}",
            last.first_err_line()
        ))
    }

    /// `spira-claim stack <id>` — the stack this claim would carry, or an empty, unstacked
    /// proposal when the binary is missing or its answer does not parse: a claim never
    /// blocks on this the way it blocks on `lc_claim_bead` itself, since the worst case is
    /// only that this round misses the speed the stack would have bought it.
    pub(crate) fn stack_proposal(&self, id: &str, who: &str) -> stack::Proposal {
        let claim_bin = self.claim_bin.clone();
        let o = self.d.exec.exec(&claim_bin, &s(&["stack", id]), None, None);
        match stack::parse_proposal(&o.stdout) {
            Some(p) => p,
            None => {
                self.log(&format!(
                    "{who}: {id} — spira-claim stack did not answer ({}) — proceeding unstacked",
                    o.first_err_line()
                ));
                stack::Proposal::default()
            }
        }
    }

    fn dry_run(&self) -> i32 {
        self.log(&format!("{}: dry run — candidates:", self.f()));
        let rows: serde_json::Value = self
            .ready_set(1, Duration::ZERO)
            .ok()
            .and_then(|(j, _)| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        for r in rows.as_array().into_iter().flatten().take(10) {
            self.d.sink.out(r["id"].as_str().unwrap_or("?"));
        }
        0
    }

    /// A WORKING bead this name holds under another session that is still running: claiming
    /// a second would silently double-hold. A dead session's row is the reaper's, not a refusal.
    fn double_hold(&self, mine: &str) -> Result<Option<String>, String> {
        claim::double_hold(self.d.exec, mine, &|holder| {
            !spira_config::session::session_gone(holder, &spira_config::admission::RealProcs)
        })
    }

    /// The lifecycle claim: a Claim event per ranked candidate, carrying its stack proposal,
    /// until one applies. bd is read afterwards for the bead's content only. Ok(None): idle.
    fn lc_claim(
        &mut self,
        ids: &[String],
        resumable: &[String],
        tier: Option<&str>,
        who: &str,
    ) -> Result<Option<claim::Claimed>, i32> {
        let holder = self.s.holder.clone();
        match self.double_hold(&holder) {
            Ok(None) => {}
            Ok(Some(held)) => {
                self.log(&format!("{who}: refusing to claim — {held} is already WORKING under another live session of {}", self.s.dwarf));
                return Err(1);
            }
            Err(e) => {
                self.log(&format!("{who}: claim-error cannot tell whether another live session of {} holds a bead ({e}) — not claiming", self.s.dwarf));
                self.ledger
                    .awake(self.now(), self.f(), "claim-error double-hold read failed");
                return Err(1);
            }
        }
        let until = (self.now() + self.rune.lease_seconds()).to_string();
        let tries = self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u32;
        let delay = Duration::from_secs(self.conf.i("SPIRA_CLAIM_RETRY_DELAY_S").max(0) as u64);
        let directed = matches!(self.mode, Mode::Directed(_));
        let directs = match &self.mode {
            Mode::Directed(sm) => sm.claim_json(),
            _ => String::new(),
        };
        let mut stacks = std::collections::BTreeMap::new();
        let mut assigned = std::collections::BTreeMap::new();
        let mut judged = Judged::default();
        let mut instead = std::collections::BTreeMap::new();
        let mut stack_refusals = Vec::new();
        let (won, logs, unreachable) = claim::lc_claim_loop(
            ids,
            resumable,
            tier,
            who,
            |id| {
                let rc = self
                    .d
                    .exec
                    .exec("spira-lc", &s(&["unclaim", id, &holder]), None, None)
                    .code;
                rc <= 1
            },
            |id| {
                let exec = self.d.exec;
                let sleep = self.d.sleep;
                claim::unless_taken(directed, exec, id, tries, delay, sleep, || {
                    let launch = match self.launch_for(id, who, &mut judged) {
                        Ok(l) => l,
                        Err(reason) => {
                            return claim::Attempt {
                                rc: claim::LC_SKIPPED,
                                reason,
                            }
                        }
                    };
                    let launch_json = launch
                        .as_ref()
                        .filter(|l| l.fresh)
                        .map(|l| serde_json::to_string(&l.assignment).unwrap_or_default())
                        .unwrap_or_default();
                    let p = self.stack_proposal(id, who);
                    if let Some(reason) = p
                        .reason
                        .as_deref()
                        .filter(|r| !directed && !p.claimable && r.starts_with("Blocked"))
                    {
                        let line = format!("{who}: {id} refused by spira-claim stack ({reason}), trying the next ranked candidate");
                        self.log(&line);
                        stack_refusals.push(line);
                        return claim::Attempt {
                            rc: claim::LC_REFUSED,
                            reason: reason.to_string(),
                        };
                    }
                    let registered = launch
                        .as_ref()
                        .map_or(self.s.persona_executor.is_some(), |l| l.registered);
                    let chosen = match self.sign_in_for(id, registered) {
                        Ok(c) => c,
                        Err(reason) => {
                            return claim::Attempt {
                                rc: claim::LC_SKIPPED,
                                reason,
                            }
                        }
                    };
                    let account = match &chosen {
                        Some(c) => c.claude_dir(),
                        None => self.s.claude_config_dir.as_deref(),
                    }
                    .filter(|_| !registered)
                    .map(|d| d.display().to_string())
                    .unwrap_or_default();
                    if let Some(c) = chosen {
                        instead.insert(id.to_string(), c);
                    }
                    let mut claim_args = s(&[
                        id,
                        &holder,
                        &until,
                        &stack::stack_json(&p.stack),
                        &p.stack_depth.to_string(),
                        &p.stack_max_depth.to_string(),
                        &self.rune.name,
                        &directs,
                        &account,
                    ]);
                    if !launch_json.is_empty() {
                        claim_args.push(launch_json);
                    }
                    let o = self.d.seam.call("lc_claim_bead", &claim_args);
                    if let Some(l) = launch {
                        assigned.insert(id.to_string(), l.assignment);
                    }
                    o.stdout.lines().for_each(|l| self.d.sink.out(l));
                    o.stderr.lines().for_each(|l| self.d.sink.err(l));
                    stacks.insert(id.to_string(), p.stack);
                    let rc = claim::settle_claim(
                        o.code,
                        self.d.exec,
                        id,
                        &holder,
                        tries,
                        delay,
                        self.d.sleep,
                    );
                    // A lost reply (rc 2) leaves lc_claim_bead unable to write; on 0 and 3 any fact is its to write.
                    if o.code == 2 && rc == claim::LC_APPLIED {
                        let w = self.d.exec.exec(
                            &self.claim_bin,
                            &s(&["write-event", id, fact_kind::CLAIMED.as_str(), &holder]),
                            None,
                            None,
                        );
                        if w.code != 0 {
                            self.log(&format!(
                                "{who}: {id} claimed, but its claimed fact was not written ({})",
                                w.first_err_line()
                            ));
                        }
                    }
                    claim::Attempt {
                        rc,
                        reason: o.stderr,
                    }
                })
            },
        );
        self.s.refused.extend(stack_refusals);
        for l in logs {
            self.log(&l);
            self.s.refused.push(l);
        }
        let Some(id) = won else {
            if unreachable {
                self.log(&format!("{}: claim-error the lifecycle machine answered no claim — not reporting idle for a claim that never completed", self.f()));
                self.ledger.awake(
                    self.now(),
                    self.f(),
                    "claim-error lifecycle machine unreachable",
                );
                return Err(1);
            }
            return Ok(None);
        };
        self.s.stack = stacks.remove(&id).unwrap_or_default();
        if let Some(signed) = instead.remove(&id) {
            self.adopt_sign_in(Some(signed));
            if self.s.persona_executor.is_some() {
                self.s.claude_config_dir = None;
            }
        }
        if let Some(l) = assigned.remove(&id) {
            if l.executor != spira_config::LOCAL_EXECUTOR {
                self.s.claude_config_dir = None;
            }
            self.s.own_agent = Some(l.agent.clone());
            self.s.launch = Some(l);
        }
        if let Err(why) = claim::verify_held(self.d.exec, &id, &holder, tries, delay, self.d.sleep)
        {
            self.log(&format!("{who}: claim-error {why} — not starting a session on a row this holder does not hold"));
            self.ledger.awake(
                self.now(),
                self.f(),
                &format!("claim-error row not held for {id}"),
            );
            self.s.bead = id.clone();
            self.note(&format!("claim-error {why}"));
            self.release_unjudged("claim-error");
            return Err(1);
        }
        let mut raw = String::new();
        let mut row = None;
        for i in 1..=tries {
            (raw, row) = self.shown(&id);
            if row.is_some() {
                break;
            }
            if i < tries {
                (self.d.sleep)(delay);
            }
        }
        match row {
            Some(row) => {
                let repo = row.label_value("repo:").unwrap_or_default();
                Ok(Some(claim::Claimed { id, repo, row, raw }))
            }
            _ => {
                self.s.bead = id.clone();
                self.release_unjudged("claim-error");
                self.log(&format!(
                    "{who}: claimed {id}, but bd returned no record of it — released"
                ));
                self.ledger.awake(
                    self.now(),
                    self.f(),
                    &format!("claim-error no bd record for {id}"),
                );
                Err(1)
            }
        }
    }

    /// What a claim of `id` runs on, judged where it runs. A profiled persona's claim runs on the
    /// profile its row records, else the one the policy assigns it now; `Ok(None)` is a persona
    /// with no policy. `Err`: the candidate is passed over or left unclaimed, with the line saying
    /// why — its executor reports it unavailable or cannot answer, its profile is out of capacity,
    /// its row cannot be read, or its recorded executor is no longer registered.
    fn launch_for(
        &self,
        id: &str,
        who: &str,
        judged: &mut Judged,
    ) -> Result<Option<Launching>, String> {
        let Some(policy) = &self.s.launch_policy else {
            let Some(exec) = &self.s.persona_executor else {
                return Ok(None);
            };
            let agent = self
                .s
                .own_agent
                .clone()
                .unwrap_or_else(|| self.conf.agent());
            let model = self.session_model()?;
            self.ready_on(exec, id, None, &agent, &model, judged)?;
            return Ok(None);
        };
        let tries = self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u32;
        let delay = Duration::from_secs(self.conf.i("SPIRA_CLAIM_RETRY_DELAY_S").max(0) as u64);
        let row = claim::ask_row(self.d.exec, id, tries, delay, self.d.sleep).map_err(|e| {
            format!("{id}'s row cannot be read ({e}) — passed over, failing closed")
        })?;
        let (assignment, fresh) = match row.and_then(|r| r.launch) {
            Some(recorded) => (recorded, false),
            None => (policy.assign(id), true),
        };
        let spec = self.conf.s(spira_config::process::TOML_ENV);
        let what = format!("{id}'s profile {}", assignment.profile);
        let exec = executor::resolve_named(&spec, &what, &assignment.executor).map_err(|e| {
            format!(
                "{id} is assigned profile {} on executor {:?}, which cannot be resolved ({e}) — not claimed",
                assignment.profile, assignment.executor
            )
        })?;
        if let Some(exec) = &exec {
            self.ready_on(
                exec,
                id,
                Some(&assignment.profile),
                &assignment.agent,
                &assignment.model,
                judged,
            )?;
            return Ok(Some(Launching {
                assignment,
                fresh,
                registered: true,
            }));
        }
        if let Some(why) = &self.s.local_refusal {
            return Err(format!(
                "{id} is assigned local profile {} — passed over: {why}",
                assignment.profile
            ));
        }
        if assignment.agent.contains('/')
            && !spira_config::start_refusal::agent_present(&assignment.agent)
        {
            return Err(format!(
                "{id} is assigned profile {}, whose agent {} is not an executable program — not claimed",
                assignment.profile, assignment.agent
            ));
        }
        let open = *judged
            .local_open
            .entry(assignment.profile.clone())
            .or_insert_with(|| self.profile_open(&assignment, who));
        if !open {
            return Err(format!(
                "{id} is assigned profile {}, which is not open — passed over",
                assignment.profile
            ));
        }
        Ok(Some(Launching {
            assignment,
            fresh,
            registered: false,
        }))
    }

    /// Asks `exec`'s adapter, once a claim pass per launch, whether the launch can run there.
    /// `Ok` is open; the `Err` is the line for the candidate.
    fn ready_on(
        &self,
        exec: &executor::Registered,
        id: &str,
        profile: Option<&str>,
        agent: &str,
        model: &str,
        judged: &mut Judged,
    ) -> Result<(), String> {
        let key = format!("{}\0{}", exec.name, profile.unwrap_or_default());
        let answer = judged
            .asked
            .entry(key)
            .or_insert_with(|| self.ask_ready(exec, profile, agent, model))
            .clone();
        let on = match profile {
            Some(p) => format!("profile {p} on executor {}", exec.name),
            None => format!("executor {}", exec.name),
        };
        match answer {
            executor::Readiness::Open => Ok(()),
            executor::Readiness::Unavailable(why) => Err(format!(
                "{id} is assigned {on}, which reports it unavailable: {why} — passed over"
            )),
            executor::Readiness::Unreadable(why) => {
                Err(format!("{id} is assigned {on}: {why} — not claimed"))
            }
        }
    }

    fn ask_ready(
        &self,
        exec: &executor::Registered,
        profile: Option<&str>,
        agent: &str,
        model: &str,
    ) -> executor::Readiness {
        let request = executor::ready_request_path(self.run_dir(), self.f(), profile, &exec.name);
        let path = self.d.env.child().get("PATH").cloned().unwrap_or_default();
        exec.ask_ready(
            self.d.exec,
            &request,
            &path,
            self.conf.capacity_probe_timeout(),
            &executor::ReadyRequest {
                persona: self.f(),
                profile,
                agent,
                model,
            },
        )
    }

    /// Whether the launch profile's own account may be called now; a pause that cannot be read is not open.
    fn profile_open(&self, l: &lifecycle::bead::LaunchAssignment, who: &str) -> bool {
        let acct = crate::capacity::Account {
            rune: self.f(),
            dir: self.s.claude_config_dir.as_deref(),
            agent: Some(&l.agent),
        };
        let v = crate::capacity::check_and_probe_profile(
            &self.conf,
            self.d.exec,
            self.now(),
            &acct,
            &l.model,
            &self.bus,
        );
        for line in &v.log {
            self.log(line);
        }
        match v.state {
            crate::capacity::Paused::Open => true,
            crate::capacity::Paused::Paused(left) => {
                self.log(&format!(
                    "{who}: profile {} is out of capacity for another {left}s",
                    l.profile
                ));
                false
            }
            crate::capacity::Paused::Unknown => {
                self.log(&format!(
                    "{who}: profile {}'s capacity pause file could not be read (failing closed)",
                    l.profile
                ));
                false
            }
        }
    }

    /// The holds on a just-claimed row: the Claim event does not read them, so one applied
    /// between the ready read and a pool claim is caught here. A directed claim keeps them.
    /// A store that cannot tell is retried, then `Unknown`: never read as a hold, so it never
    /// releases the claim (sp-druc64).
    fn blocking_holds(&self, id: &str) -> claim::Holds {
        let tries = self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u32;
        let delay = Duration::from_secs(self.conf.i("SPIRA_CLAIM_RETRY_DELAY_S").max(0) as u64);
        claim::read_holds(self.d.exec, id, tries, delay, self.d.sleep)
    }

    /// The candidates to claim: the ranked ready set, or the one bead a directs names.
    fn candidates(&mut self) -> Result<Candidates, i32> {
        if let Mode::Directed(sm) = &self.mode {
            return Ok((vec![sm.bead.clone()], Vec::new(), None));
        }
        let tries = self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u32;
        let delay = Duration::from_secs(self.conf.i("SPIRA_CLAIM_RETRY_DELAY_S").max(0) as u64);
        let ready = match self.ready_set(tries, delay) {
            Ok((j, dropped)) => {
                for l in dropped {
                    self.log(&l);
                }
                j
            }
            Err(e) => {
                let e = if e.is_empty() {
                    "bd gave no reason".to_string()
                } else {
                    e
                };
                self.log(&format!("{}: claim-error {e} — retries exhausted, not reporting idle for a query that never completed", self.f()));
                self.ledger
                    .awake(self.now(), self.f(), &format!("claim-error {e}"));
                return Err(1);
            }
        };
        let ready = if ready.trim().is_empty() {
            "[]".to_string()
        } else {
            ready
        };
        let claim_bin = self.claim_bin.clone();
        let sel = Selector {
            exec: self.d.exec,
            git: self.d.git,
            claim_bin: &claim_bin,
            rune: &self.rune.name,
            scratch: &self.conf.run,
            pid: self.pid,
            repos: &self.conf.repos,
        };
        match sel.select(&ready) {
            Selection::ClaimError { log, ledger } => {
                self.log(&log);
                self.ledger.awake(self.now(), self.f(), &ledger);
                Err(1)
            }
            Selection::Ranked {
                ids,
                resumable,
                tier,
            } => Ok((ids, resumable, tier)),
        }
    }

    /// What turned the directed claim away: the row as read now, and each attempt's refusal.
    fn direct_refusal(&self, bead: &str, by: &str) -> String {
        let tries = self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u32;
        let delay = Duration::from_secs(self.conf.i("SPIRA_CLAIM_RETRY_DELAY_S").max(0) as u64);
        let row = claim::ask_row(self.d.exec, bead, tries, delay, self.d.sleep);
        direct::refusal_reason(bead, by, &row, &self.s.refused)
    }

    fn take_claim_turn(&self, who: &str) -> Option<claim::Turn> {
        if matches!(self.mode, Mode::Directed(_)) {
            return None;
        }
        let deadline = Duration::from_secs(5 * self.conf.i("SPIRA_CLAIM_RETRIES").max(1) as u64);
        let turn = claim::take_turn(&self.conf.run, &self.rune.name, deadline);
        if turn.is_none() {
            self.log(&format!(
                "{who}: the {} claim turn stayed taken — choosing without it",
                self.rune.name
            ));
        }
        turn
    }

    pub(crate) fn claim(&mut self) -> Result<(), i32> {
        self.take_name();
        let who = format!("{}/{}", self.f(), self.s.dwarf);
        let turn = self.take_claim_turn(&who);
        let chosen = self.candidates().and_then(|(ids, resumable, tier)| {
            self.lc_claim(&ids, &resumable, tier.as_deref(), &who)
        });
        drop(turn);
        let claimed = chosen?;
        let Some(c) = claimed else {
            if let Mode::Directed(sm) = &self.mode {
                let (bead, by) = (sm.bead.clone(), sm.by.clone());
                self.log(&format!("{who}: {bead} was not claimable — another claim won it or it left READY/REWORK; nothing directed for {by}"));
                let reason = self.direct_refusal(&bead, &by);
                self.d.sink.err(&util::log_line(
                    self.now(),
                    &format!("FATAL direct {bead}: {reason}"),
                ));
                self.ledger
                    .awake(self.now(), self.f(), &format!("direct-refused {reason}"));
                direct::write_refusal(self.run_dir(), &bead, &reason);
                return Err(1);
            }
            self.log(&format!("{}: nothing ready to claim", self.f()));
            self.ledger.awake(self.now(), self.f(), "idle");
            return Err(0);
        };
        self.s.bead = c.id.clone();
        self.s.claimed_at = Some(self.now());
        self.s.claimed = Some(c.row.clone());
        self.s.claimed_raw = c.raw.clone();
        self.log(&format!("{who}: claimed {}", c.id));
        self.ledger.awake(self.now(), self.f(), &c.id);
        self.sdo(
            "spira_event",
            &s(&[
                "dwarf.claimed",
                &c.id,
                &format!("{} claimed {}", self.s.dwarf, c.id),
                &format!("called from the {} rune", self.f()),
            ]),
        );

        // The baseline verdict compares the description against at close. A metadata write, so
        // not a description edit as bdq's live-claim fence reads it.
        if let Some(h) = bead::claimdesc::desc_hash(&c.raw) {
            let _ = self.d.bd.bd(&s(&[
                "update",
                &c.id,
                "--set-metadata",
                &format!("{}={h}", bead::claimdesc::HASH_KEY),
            ]));
        }

        // Read-after-claim: the predicate and the claim are not atomic.
        match self.blocking_holds(&c.id) {
            claim::Holds::Known(held)
                if !held.is_empty() && matches!(self.mode, Mode::Directed(_)) =>
            {
                self.log(&format!(
                    "{who}: directed claim of {} keeps its {} hold(s)",
                    c.id,
                    held.join(",")
                ));
                if held.iter().any(|h| h == "ask") {
                    self.s.inherited_ask = self.lc_bead(&c.id).and_then(|r| r.ask_since);
                }
            }
            claim::Holds::Known(held) if !held.is_empty() => {
                self.release_unjudged("hold-raced");
                self.log(&format!("{who}: {} carries a {} hold — released immediately after claim (race with the hold)", c.id, held.join(",")));
                self.ledger_done(0, "hold-raced");
                return Err(0);
            }
            claim::Holds::Known(_) => {}
            claim::Holds::Unknown(why) => {
                self.log(&format!("{who}: {} holds cannot be read ({why}) — keeping the claim; a hold is not assumed and nothing is released", c.id));
            }
        }

        if let Some(rc) = self.build_spec_gate(&c) {
            return Err(rc);
        }

        if let Some(rc) = self.escalation_gate(&c.id) {
            return Err(rc);
        }

        if strand::probe::holder_alive(self.run_dir(), &c.id) {
            self.release_unjudged("worktree-held");
            self.log(&format!("{who}: {} has a live holder (its hold or dwarf pidfile) — released, one dwarf per worktree", c.id));
            self.note(&format!("Released by dwarf: a live holder of {} (its hold or dwarf pidfile) is running. Claiming it would put two sessions in one checkout; it is claimable again once the holder is gone.", c.id));
            self.ledger_done(0, "worktree-held");
            return Err(0);
        }

        // ---- world-stop fence ----
        let label = self.conf.s("SPIRA_WORLD_STOP_LABEL");
        let has = c.row.has_label(&label);
        let live = self.live_peers();
        let skip = self.conf.set_nonempty("SPIRA_WORLD_STOP_SKIP");
        match decide::world_stop(has, &live, skip) {
            WorldStop::Refuse => {
                self.release_unjudged("world-stop-fence"); // literal-ok: ledger status name, not a label
                self.log(&format!("{who}: {} carries {label} — live dwarves present ({live}) — released. Set SPIRA_WORLD_STOP_SKIP=1 to override.", c.id));
                self.note(&format!("Released by dwarf: this bead carries {label} and requires the world halted while it runs. Live dwarves are present ({live}) and the world was not stopped. Wait for them to finish, or set SPIRA_WORLD_STOP_SKIP=1 to proceed with live dwarves."));
                self.ledger_done(0, "world-stop-fence"); // literal-ok: ledger status name, not a label
                return Err(0);
            }
            WorldStop::Stop => {
                let extra = if live.is_empty() {
                    String::new()
                } else {
                    format!(" (SPIRA_WORLD_STOP_SKIP set, live: {live})")
                };
                self.log(&format!(
                    "{who}: {} carries {label} — stopping the world before this session{extra}",
                    c.id
                ));
                if !self
                    .d
                    .exec
                    .exec(
                        "world",
                        &s(&["stop", "--why", &format!("{label} bead {}", c.id)]),
                        None,
                        None,
                    )
                    .success()
                {
                    self.log(&format!(
                        "{who}: {} world stop returned non-zero — proceeding",
                        c.id
                    ));
                }
                self.s.world_was_stopped = true;
            }
            WorldStop::None => {}
        }

        // ---- the repository comes from the bead; an unknown name is refused ----
        // spira_config::repos (sp-37rmg, "wave 4.11") in-process, instead of a bash seam
        // call per lookup — repo_root/repo_land/spira_home_repo were the most-called family
        // in the whole decomposition.
        self.s.repo_name = if c.repo.is_empty() {
            self.conf.repos.home_repo().to_string()
        } else {
            c.repo.clone()
        };
        let root = self.conf.repos.root(&self.s.repo_name);
        let repo = root.clone().map(PathBuf::from).unwrap_or_default();
        if !self.conf.repos.has_checkout(&self.s.repo_name) {
            let text = format!(
                "{}: {} names repo:{}, which repo-map does not resolve to a checkout. Register it: spira-config repo add {} --path <checkout> --queue local|forge",
                self.f(),
                c.id,
                self.s.repo_name,
                self.s.repo_name
            );
            self.log(&text);
            let first = self.record_refusal(Some(&spira_config::start_refusal::Refusal {
                kind: spira_config::start_refusal::Kind::Repo,
                rune: self.f().to_string(),
                input: self.s.repo_name.clone(),
                text,
            }));
            if first {
                self.sdo("park_unmapped", &s(&[&c.id, &self.s.repo_name]));
            }
            self.bump_requeue("unjudged-unmapped-repo");
            self.ledger_done(1, "unmapped-repo");
            // DESIGN.md §8.2: the world stopped for this bead is started again even here.
            self.restore_world();
            return Err(1);
        }
        self.s.repo = repo;
        self.s.repo_land = self.conf.repos.land(&self.s.repo_name);
        self.d.env.set("SPIRA_INCIDENT_REPO", &self.s.repo_name);
        self.log(&format!(
            "{}: {} works repo:{} at {} (land={})",
            self.f(),
            c.id,
            self.s.repo_name,
            self.s.repo.display(),
            self.s.repo_land
        ));

        // ---- the stacked base: a conflict here is a claim refusal, not a work-session
        // failure, so it is decided now, before work() ever arms the session (an unresolvable
        // base ref itself is left to work()'s own base block below, which refuses it exactly
        // as it always has — this check only ever fires when there is a stack to merge).
        if !self.s.stack.is_empty() {
            // spira_config::repos (sp-o88bx, "wave 4.12") in-process, instead of the
            // _dwarf_base/qualify_base_ref bash seam.
            let base =
                spira_config::repos::landref(&self.conf.repos, &self.s.repo.display().to_string())
                    .unwrap_or_default();
            if !base.is_empty() {
                let mut base_fq = spira_config::repos::qualify_base_ref(
                    &base,
                    &self.s.repo.display().to_string(),
                );
                if base_fq.is_empty() {
                    base_fq = base.clone();
                }
                self.build_claim_base(&c.id, &base_fq, &who)?;
            }
        }

        // ---- the branch is recorded on the bead ----
        let mut br = c.row.label_value("branch:").unwrap_or_default();
        if br.is_empty() {
            br = format!("spira/{}", c.id);
            let _ = self.d.bd.bd(&crate::bd::record_branch(&c.id, "", &br));
            self.log(&format!("{who}: {} takes branch {br}", c.id));
        } else {
            self.log(&format!("{who}: {} resumes recorded branch {br}", c.id));
        }
        self.s.branch = br;

        self.record_identity(&c.id);
        Ok(())
    }

    /// The claim's stacked base onto `base_fq`; a base that cannot be built refuses the claim.
    pub(crate) fn build_claim_base(
        &mut self,
        id: &str,
        base_fq: &str,
        who: &str,
    ) -> Result<(), i32> {
        // Read before the merge: a landing ref that moves during it must end the wait.
        let landing = format!("{base_fq}^{{commit}}");
        let landing_tip = self
            .d
            .git
            .git(&self.s.repo, &["rev-parse", "--verify", &landing])
            .text()
            .trim()
            .to_string();
        match stack::build_stacked_base(self.d.git, &self.s.repo, base_fq, &self.s.stack) {
            Ok(merged) => {
                self.s.base_fq = merged;
                Ok(())
            }
            Err(conflict) => {
                self.refuse_stack(id, base_fq, landing_tip, conflict, who);
                Err(0)
            }
        }
    }

    /// Releases a claim no session ran on, and records what the item now waits for: nothing
    /// claims it, asks about it or counts it until that changes.
    fn refuse_stack(
        &mut self,
        id: &str,
        base_fq: &str,
        landing_tip: String,
        conflict: stack::Conflict,
        who: &str,
    ) {
        use spira_config::stack_conflict::{self, Cause, Wait};
        let prereq = conflict.b.clone();
        let tip = self.s.stack.get(&prereq).cloned().unwrap_or_default();
        let commit = format!("{tip}^{{commit}}");
        let missing = !self
            .d
            .git
            .git(&self.s.repo, &["cat-file", "-e", &commit])
            .success();
        let (status, note, cause, parties) = if missing {
            (
                "stack-missing",
                format!("stack commit missing: {prereq} at {tip}"),
                Cause::Missing,
                [(prereq.clone(), tip.clone())].into(),
            )
        } else {
            // Everything merged before the failure could be the other side of it.
            let chain = self.s.stack.range(..=prereq.clone());
            (
                "stack-conflict",
                conflict.note(),
                Cause::Conflict {
                    landing_ref: base_fq.to_string(),
                    landing_tip,
                },
                chain.map(|(k, v)| (k.clone(), v.clone())).collect(),
            )
        };
        let wait = Wait {
            parties,
            repo: self.s.repo.clone(),
            cause,
        };
        if let Err(e) = stack_conflict::record_wait(self.run_dir(), &wait) {
            self.log(&format!(
                "{who}: {id} — the stack wait was not recorded: {e}"
            ));
        }
        // Before the release, so the claim leaves the row's builder count with it.
        let _ = self.d.exec.exec(
            "spira-lc",
            &s(&["disposition", id, "unbuilt", &note, &self.s.holder]),
            None,
            None,
        );
        self.release();
        self.bump_requeue(status);
        let waits = wait.describe();
        for party in wait.parties.keys() {
            bd::note(
                self.d.bd,
                party,
                &format!("{note} — the claim of {id}, stacked on it, was refused. {waits}."),
            );
        }
        if missing {
            self.report_missing(id, &prereq, &tip, &waits);
        }
        self.log(&format!("{who}: {id} — {note} — claim refused, {waits}"));
        self.note(&format!(
            "Released by dwarf: {note} while building this claim's stacked base. It waits: {waits}."
        ));
        self.ledger_done(0, status);
    }

    /// One message to the Concierge per missing commit, however many items are stacked on it.
    fn report_missing(&self, id: &str, prereq: &str, tip: &str, waits: &str) {
        use spira_config::stack_conflict;
        if !stack_conflict::take_report(self.run_dir(), prereq, tip) {
            return;
        }
        let subj = format!("{prereq}'s commit is missing: items stacked on it wait");
        let body = format!("## Note\n{prereq}'s commit {tip} is not in {}. The claim of {id} was refused; every item stacked on {prereq} waits, with no ask and no retry.\n\n{waits}.\n", self.s.repo.display());
        let o = self.d.exec.exec(
            "env",
            &s(&[
                "SPIRA_MAIL_ALLOW_BLOCKING=1",
                "mail",
                "send",
                "concierge",
                "--from",
                "Dwarf <dwarf@spira>",
                "--subject",
                &subj,
                "--kind",
                "note",
            ]),
            Some(body.into_bytes()),
            None,
        );
        if !o.success() {
            stack_conflict::untake_report(self.run_dir(), prereq, tip);
            self.log(&format!(
                "{}: the missing commit of {prereq} was not mailed: {}",
                self.f(),
                o.first_err_line()
            ));
        }
    }

    /// The dwarf's identity on disk, and the attempt's segment. Sibling records are written before
    /// the pidfile, so no reader sees a pidfile ahead of its start, session or lease record.
    pub(crate) fn record_identity(&mut self, bead: &str) {
        let pidfile = self
            .run_dir()
            .join(format!("dwarf-{}-{bead}.pid", self.f()));
        let logf = self.run_dir().join(format!("{bead}.log"));
        self.record_start(&pidfile, Some(bead));
        if spira_config::session::parse(&self.s.holder).is_some() {
            strand::probe::write_session(&pidfile, &self.s.holder);
        } else {
            let _ = std::fs::remove_file(strand::probe::session_file(&pidfile));
        }
        strand::probe::write_lease(&pidfile, self.now() + self.rune.lease_seconds());
        crate::naming::claim_name(&pidfile, &self.s.dwarf);
        let _ = std::fs::write(&pidfile, format!("{}\n", self.pid));
        // After the pidfile, so ship-pass sees a holder and does not move them straight back.
        if let Err(e) = spira_config::history::restore(self.run_dir(), bead) {
            self.log(&format!("{}: {bead}: history not restored: {e}", self.f()));
        }
        let mark =
            ledger::trace_mark_line(&logf, &self.s.dwarf, &self.conf.trace_mark(), self.now());
        append(&logf, &format!("{mark}\n"));
        append(&saga::saga_path(&logf), &format!("{mark}\n"));
        self.s.pidfile = Some(pidfile);
        self.s.logf = Some(logf);
    }

    /// Writes the start record beside `pidfile`; a dwarf whose record fails is counted unrecorded.
    pub(crate) fn record_start(&self, pidfile: &Path, bead: Option<&str>) {
        let direction = match &self.mode {
            Mode::Directed(d) => Some(unit_model::fleet::Direction {
                by: d.by.clone(),
                reason: d.reason.clone(),
            }),
            _ => None,
        };
        let record = unit_model::fleet::StartRecord {
            rune: self.f().to_string(),
            unit: self.own_unit.clone(),
            bead: bead.map(str::to_string),
            direction,
        };
        if let Some(bead) = bead.filter(|_| !self.own_unit.is_empty()) {
            let noted =
                spira_config::session_containers::note_unit(self.run_dir(), &self.own_unit, bead);
            if let Err(e) = noted {
                self.log(&format!(
                    "{}: {bead}: unit not recorded, so its end cannot find its containers: {e}",
                    self.f()
                ));
            }
        }
        let path = unit_model::fleet::start_record(pidfile);
        let written = serde_json::to_vec(&record)
            .map_err(std::io::Error::from)
            .and_then(|body| crate::util::write_atomic(&path, &body));
        if let Err(e) = written {
            self.log(&format!(
                "{}: start record {} not written: {e}",
                self.f(),
                path.display()
            ));
        }
    }

    /// Other live dwarves' pidfile names; a pidfile whose lease has run out is removed.
    fn live_peers(&self) -> String {
        let mut names = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.run_dir()) else {
            return String::new();
        };
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                n.starts_with("dwarf-") && n.ends_with(".pid")
            })
            .collect();
        files.sort();
        for pf in files {
            if !strand::probe::dwarf_alive(&pf) {
                let _ = std::fs::remove_file(&pf);
                let _ = std::fs::remove_file(strand::probe::session_file(&pf));
                let _ = std::fs::remove_file(strand::probe::lease_file(&pf));
                let _ = std::fs::remove_file(unit_model::fleet::start_record(&pf));
                continue;
            }
            names.push(
                pf.file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string(),
            );
        }
        names.join(", ")
    }

    pub fn restore_world(&mut self) {
        if self.s.world_was_stopped {
            self.s.world_was_stopped = false;
            self.log(&format!(
                "{}: {} {} bead — starting the world",
                self.f(),
                self.s.bead,
                self.conf.s("SPIRA_WORLD_STOP_LABEL")
            ));
            // Unattended, so it takes no lease: it starts only an installation that still holds it.
            let _ = self
                .d
                .exec
                .exec("world", &s(&["start", "--if-held"]), None, None);
        }
    }

    // ==== the armed region =============================================================

    pub(crate) fn work<'s>(&mut self, sc: &'s std::thread::Scope<'s, '_>) -> Result<(), Abort>
    where
        'a: 's,
    {
        let bead = self.s.bead.clone();
        let mail = self.conf.s("SPIRA_MAIL");
        crate::mailbox::open(&mail, &bead);
        self.d.env.set("BEAD_ID", &bead);
        self.d.env.set("SPIRA_MAIL", &mail);
        self.d.env.set("SPIRA_MAIL_FROM", &self.rune.mail_from());
        self.resolve_executor()
            .map_err(|e| Abort::Harness(format!("{}: {bead}: {e}", self.f())))?;
        self.s.feed = self.open_session_feed();
        self.start_heartbeat(sc);
        self.phase("building");
        self.check_stop()?;

        // ---- the base: a freshly fetched remote-tracking ref, never guessed ----
        // spira_config::repos (sp-o88bx, "wave 4.12") in-process, instead of the
        // _dwarf_base/qualify_base_ref bash seam.
        let repo_disp = self.s.repo.display().to_string();
        let Some(base) = spira_config::repos::landref(&self.conf.repos, &repo_disp) else {
            self.log(&format!(
                "{}: {bead} names repo:{}, whose land ref cannot be resolved",
                self.f(),
                self.s.repo_name
            ));
            self.note(&format!("Released by dwarf: repo:{} has no resolvable default branch — its registry row declares no `base`, its remote publishes no HEAD, and it is not a local-only repository. Give it a base. Refusing to guess: a branch cut from a guessed base rebases onto a ref nobody chose, and `main` is a guess that is wrong wherever a repository still uses `master`.", self.s.repo_name));
            return Err(Abort::Exit(
                1,
                format!(
                    "{}: {bead}: repo:{}'s land ref cannot be resolved",
                    self.f(),
                    self.s.repo_name
                ),
            ));
        };
        self.s.base_branch = spira_config::repos::ref_branch(&base);
        self.s.base_remote =
            spira_config::repos::ref_remote(&base, Some(&repo_disp)).unwrap_or_default();
        self.s.base = base;
        if !self.s.base_remote.is_empty()
            && !self
                .d
                .git
                .git(&self.s.repo, &["fetch", "-q", &self.s.base_remote])
                .success()
        {
            self.log(&format!(
                "{}: fetch of {} failed — basing on a possibly stale {}",
                self.f(),
                self.s.base_remote,
                self.s.base
            ));
        }
        if self.s.stack.is_empty() {
            self.s.base_fq = spira_config::repos::qualify_base_ref(&self.s.base, &repo_disp);
            if self.s.base_fq.is_empty() {
                self.s.base_fq = self.s.base.clone();
            }
        }
        // else: claim() already built base_fq as the landing ref merged with this claim's
        // stack (stacked-dependents-2026-09-28 §1) — every read site below inherits it.

        // ---- one dwarf, one worktree, under the sanctioned root ----
        let root = self.run_dir().join("worktree");
        let work = root.join(&bead);
        self.s.work = Some(work.clone());
        match worktree::evict_foreign(self.d.git, &work, &self.s.repo, self.now()) {
            worktree::Evict::Refused(why) => {
                return Err(Abort::Die(format!(
                    "{} belongs to another repository and could not be moved aside: {why}",
                    work.display()
                )))
            }
            worktree::Evict::Moved(aside) => {
                self.log(&format!(
                    "{}: {} was a worktree of another repository — moved to {}",
                    self.f(),
                    work.display(),
                    aside.display()
                ));
                self.note(&format!("Moved aside by dwarf: the worktree at {} belonged to a different repository than this bead's repo:{}. It is preserved at {} — nothing was deleted — and a fresh worktree was cut in the right checkout. A bead whose repo: label is corrected keeps its old worktree path, so without this every later call would go on working it in the old repository.", work.display(), self.s.repo_name, aside.display()));
            }
            worktree::Evict::Kept => {}
        }
        let mut branch = self.s.branch.clone();
        let repo = self.s.repo.clone();
        let acts = {
            let e = worktree::Ensure {
                git: self.d.git,
                repo: &repo,
                work: &work,
                bead_id: &bead,
                root: &root,
                base: &self.s.base,
                base_fq: &self.s.base_fq,
                rune: &self.rune.name,
                now: self.now(),
            };
            let prune = || {
                let _ = self
                    .d
                    .seam
                    .call("spira_prune_worktrees", &s(&[&repo.display().to_string()]));
            };
            worktree::ensure(&e, &mut branch, &prune)
        };
        let acts = acts.map_err(Abort::Die)?;
        let mut recorded = self.s.branch.clone();
        for a in acts {
            match a {
                worktree::Act::Log(l) => self.log(&l),
                worktree::Act::Note(n) => self.note(&n),
                worktree::Act::SetBranch(b) => {
                    let _ = self
                        .d
                        .bd
                        .bd(&crate::bd::record_branch(&bead, &recorded, &b));
                    recorded = b;
                }
            }
        }
        self.s.branch = branch;
        self.check_stop()?;

        // ---- a retry is rebased now, while nothing else can be inside ----
        let mut rebase_text = String::new();
        let branch_ref = format!("refs/heads/{}", self.s.branch);
        self.s.claim_head = self
            .d
            .git
            .git(&work, &["rev-parse", "--verify", "--quiet", &branch_ref])
            .stdout
            .trim()
            .to_string();
        let rb = self.d.seam.call(
            "_dwarf_rebase",
            &s(&[
                &self.s.branch,
                &self.s.base_fq,
                &repo.display().to_string(),
                &self.s.repo_name,
            ]),
        );
        for l in rb.stderr.lines() {
            self.d.sink.out(l);
        }
        if !rb.success() {
            self.s.rebase_conflicts = rb.stdout.trim_end().to_string();
            let c = if self.s.rebase_conflicts.is_empty() {
                "unknown".to_string()
            } else {
                self.s.rebase_conflicts.clone()
            };
            self.log(&format!(
                "{}: {} does not rebase onto {} — conflicts in {c}",
                self.f(),
                self.s.branch,
                self.s.base
            ));
            rebase_text = brief::rebase_brief(
                &self.s.branch,
                &self.s.base,
                &work.display().to_string(),
                &self.s.rebase_conflicts,
            );
        }

        // ---- prior work on the branch ----
        let range = format!("{}..{}", self.s.base_fq, self.s.branch);
        let n = self.d.git.git(&repo, &["rev-list", "--count", &range]);
        let n_prior = if n.success() {
            n.text().trim().to_string()
        } else {
            String::new()
        };
        let prior_log = match n_prior.as_str() {
            "" | "0" | "?" => String::new(),
            _ => self
                .d
                .git
                .git(
                    &repo,
                    &["log", "--format=  %h %s", "-n", "5", &self.s.branch],
                )
                .text(),
        };
        let wdisp = work.display().to_string();
        let resume = brief::resume_brief(&self.s.branch, &wdisp, &n_prior, &prior_log);
        let mut slain = String::new();
        if n_prior.parse::<i64>().unwrap_or(0) > 0 {
            let last = self
                .d
                .git
                .git(&repo, &["log", "--format=%s", "-1", &self.s.branch])
                .text();
            let (mut when, mut ds) = (String::new(), String::new());
            if last.contains(brief::SLAY_MARK) {
                when = self
                    .d
                    .git
                    .git(&repo, &["log", "--format=%ci", "-1", &self.s.branch])
                    .text();
                ds = self
                    .d
                    .git
                    .git(&repo, &["diff", "--stat", &self.s.base_fq, &self.s.branch])
                    .stdout
                    .lines()
                    .last()
                    .unwrap_or("")
                    .to_string();
            }
            slain = brief::slain_brief(
                &last,
                &n_prior,
                &self.s.base,
                &when,
                &ds,
                &self
                    .s
                    .logf
                    .as_deref()
                    .map(|p| saga::saga_path(p).display().to_string())
                    .unwrap_or_default(),
            );
        }

        // ---- exported for the commit guard and the session ----
        self.d.env.set("SPIRA_WORK", &wdisp);
        self.d.env.set("SPIRA_RUNE", self.f());

        // ---- pre-session dirty files and the worktree's hooks ----
        let mut dirty = Vec::new();
        let gd = self
            .d
            .git
            .git(&work, &["rev-parse", "--path-format=absolute", "--git-dir"]);
        if gd.success() && !gd.text().is_empty() {
            let gitdir = PathBuf::from(gd.text());
            let _ = self
                .d
                .git
                .git(&repo, &["config", "extensions.worktreeConfig", "true"]);
            let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            set.extend(
                self.d
                    .git
                    .git(&work, &["diff", "--name-only", "HEAD"])
                    .stdout
                    .lines()
                    .map(String::from),
            );
            set.extend(
                self.d
                    .git
                    .git(&work, &["ls-files", "--others", "--exclude-standard"])
                    .stdout
                    .lines()
                    .map(String::from),
            );
            set.retain(|l| !l.is_empty());
            dirty = set.into_iter().collect::<Vec<_>>();
            let body: String = dirty.iter().map(|l| format!("{l}\n")).collect();
            let _ = std::fs::write(gitdir.join("spira-dirty-before"), body);
            // The worktree's hooks are the RELEASE's (sp-31gtu): the dwarf's --home is the
            // release's spira/ (its launcher passes it), worktree-hooks.sh arms the worktree
            // with core.hooksPath naming hooks that run `<home>/hooks/pre-commit` by absolute
            // path, and those call spira-lint by name on the launcher's release PATH — so a
            // fresh worktree commits with no build of its own.
            crate::worktree::arm_hooks(self.d.exec, self.home(), &work, &|m| {
                self.log(&format!("{}: {bead} {m}", self.f()))
            });
        }

        // ---- one test fixture for the whole session ----
        let fixture_ms = self.build_fixture(&work);
        self.check_stop()?;

        // ---- the brief ----
        self.write_brief(
            &work,
            fixture_ms,
            (&n_prior, &prior_log),
            &resume,
            &slain,
            &rebase_text,
            &dirty,
        )?;

        self.s.session_epoch = self.now();
        self.check_stop()?;

        // ---- this session's own starting tip, read right before the model's turn (sp-1zxru-2) ----
        let start_tip = self.d.git.git(&work, &["rev-parse", "HEAD"]);
        self.s.session_start_tip = if start_tip.success() {
            start_tip.text().trim().to_string()
        } else {
            "?".into()
        };

        // ---- work ----
        self.phase("session");
        self.confirm_claim_held()?;
        self.session(&work)?;
        self.wiki_commit();
        self.verdict();
        Ok(())
    }

    fn build_fixture(&mut self, work: &Path) -> u64 {
        for k in [
            "TESTDB_SHARED",
            "TESTDB_NAME",
            "TESTDB_DIR",
            "TESTDB_BASELINE",
            "TESTDB_BIN",
            "TESTDB_SERVER_INIT_HASH",
        ] {
            self.d.env.unset(k);
        }
        let rel = self.conf.s("SPIRA_TESTDB_LIB");
        let lib = work.join(&rel);
        if rel.is_empty() || !lib.is_file() {
            return 0;
        }
        let name = format!(
            "dwarf{}",
            self.s
                .bead
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        );
        let t = std::time::Instant::now();
        let mut data = Vec::new();
        for r in [lib.display().to_string(), name] {
            data.extend_from_slice(r.as_bytes());
            data.push(0);
        }
        let o = self
            .d
            .exec
            .exec("bash", &s(&["-c", FIXTURE_UP]), Some(data), None);
        let ms = t.elapsed().as_millis() as u64;
        if !o.stdout.is_empty() {
            let mut l = o.stdout.lines().map(String::from);
            let mut nx = || l.next().unwrap_or_default();
            let f = FixtureInfo {
                name: nx(),
                dir: nx(),
                baseline: nx(),
                bin: nx(),
                started_service: nx(),
                mode: nx(),
                server_init_hash: nx(),
            };
            let env = self.d.env;
            env.set("TESTDB_SHARED", "1");
            env.set("TESTDB_NAME", &f.name);
            env.set("TESTDB_DIR", &f.dir);
            env.set("TESTDB_BASELINE", &f.baseline);
            env.set("TESTDB_BIN", &f.bin);
            env.set("TESTDB_STARTED_SERVICE", &f.started_service);
            env.set("TESTDB_MODE", &f.mode);
            env.set("TESTDB_SERVER_INIT_HASH", &f.server_init_hash);
            let mode = if f.mode.is_empty() {
                "embedded"
            } else {
                &f.mode
            };
            self.log(&format!(
                "{}: {} shares one test fixture {} ({mode}), built in {ms}ms",
                self.f(),
                self.s.bead,
                f.name
            ));
            self.s.fixture = Some(f);
            self.s.fixture_lib = Some(lib);
        } else {
            let why: String = o.stderr.replace('\n', " ").chars().take(500).collect();
            self.log(&format!(
                "{}: {} has no shared test fixture — its suites will each build their own: {why}",
                self.f(),
                self.s.bead
            ));
        }
        ms
    }

    /// The claimed bead's row as read once: held from the claim, or read now and kept (a directed or resumed call).
    pub(crate) fn held_raw(&mut self) -> String {
        if self.s.claimed_raw.trim().is_empty() {
            self.s.claimed_raw = bd::json(self.d.bd, &["show", &self.s.bead]);
        }
        self.s.claimed_raw.clone()
    }

    /// The session's system.md and task.md, by the rune's kind of brief.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_brief(
        &mut self,
        work: &Path,
        fixture_ms: u64,
        (n_prior, prior_log): (&str, &str),
        resume: &str,
        slain: &str,
        rebase: &str,
        dirty: &[String],
    ) -> Result<(), Abort> {
        if self.rune.static_prompt {
            self.write_static_prompt(work, n_prior, prior_log, rebase)
        } else {
            self.write_prompt(work, fixture_ms, resume, slain, rebase, dirty)
        }
    }

    pub(crate) fn write_static_prompt(
        &mut self,
        work: &Path,
        n_prior: &str,
        prior_log: &str,
        rebase: &str,
    ) -> Result<(), Abort> {
        let bead = self.s.bead.clone();
        let wdisp = work.display().to_string();
        let runes_file = self.home().join("runes").join(format!("{}.md", self.f()));
        let template = std::fs::read_to_string(&runes_file).map_err(|e| {
            Abort::Die(format!(
                "{}: cannot read {}: {e}",
                self.f(),
                runes_file.display()
            ))
        })?;
        let sys = template;

        let shown: serde_json::Value = serde_json::from_str(&self.held_raw()).unwrap_or_default();
        let row = if shown.is_array() {
            shown[0].clone()
        } else {
            shown
        };
        let field = |k: &str| {
            row.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let max = self.conf.i("SPIRA_BRIEF_NOTES_MAX_CHARS").max(0) as usize;
        let notes = if self.rune.notes_withheld {
            String::new()
        } else {
            brief::tail_notes(field("notes").trim(), max)
        };

        let mut prior = String::new();
        if !matches!(n_prior, "" | "0" | "?") {
            prior = format!(
                "`{}` carries {n_prior} commit(s) from a previous session:\n\n```\n{}\n```\n",
                self.s.branch,
                prior_log.trim_end()
            );
            prior.push_str(self.s.rejection_brief.trim());
            if !rebase.is_empty() {
                prior.push_str(&format!(
                    "\nIt does not rebase onto `{}`; conflicts in: {}.",
                    self.s.base,
                    if self.s.rebase_conflicts.is_empty() {
                        "unknown"
                    } else {
                        &self.s.rebase_conflicts
                    }
                ));
            }
        }
        let deadline_at = brief::call_deadline(self.rune.timeout_seconds, self.now());
        self.s.wall_deadline = deadline_at;
        let deadline = brief::deadline_brief(
            deadline_at,
            self.now(),
            deadline_at.and_then(util::local_hms_zone),
        );
        let head = self
            .d
            .git
            .git(work, &["rev-parse", "HEAD"])
            .stdout
            .trim()
            .to_string();
        let amendments = spira_config::amendment::all(&self.conf.s("SPIRA_MAIL"), &bead);
        let leads = self.lead_briefs(work, &head, &amendments);
        let history = brief::amendment_history_brief(&amendments);
        let mut task = brief::static_prompt(
            &leads,
            &brief::TaskFacts {
                id: &bead,
                title: &field("title"),
                repo: &self.s.repo_name,
                worktree: &wdisp,
                branch: &self.s.branch,
                landing_ref: &self.s.base,
                deadline: &deadline,
                filed_by: row["metadata"][bead::FILED_BY_KEY].as_str().unwrap_or(""),
                sheet: row["metadata"][bead::sheet::KEY].as_str().unwrap_or(""),
                description: &field("description"),
                notes: &notes,
                history: &history,
                prior: &prior,
            },
        );
        if !work.join("tools/test-sandbox/runner").is_file() {
            task.push_str(brief::SUITE_TESTS);
        }
        let _ = std::fs::write(self.run_dir().join(format!("{bead}.system.md")), sys);
        let _ = std::fs::write(self.run_dir().join(format!("{bead}.task.md")), task);
        Ok(())
    }

    pub(crate) fn write_prompt(
        &mut self,
        work: &Path,
        fixture_ms: u64,
        resume: &str,
        slain: &str,
        rebase: &str,
        dirty: &[String],
    ) -> Result<(), Abort> {
        let bead = self.s.bead.clone();
        let wdisp = work.display().to_string();
        let overlay = self.conf.overlay();
        let db = self.conf.db();
        let landing = brief::landing_brief(
            &self.s.repo_land,
            &self.s.branch,
            &self.s.base_branch,
            &self.s.repo_name,
            &self.s.base,
        );
        let park = brief::park_brief(
            &self.s.repo_land,
            &self.s.branch,
            &self.s.repo_name,
            &self.s.base_branch,
        );
        let fixture = brief::fixture_brief(
            self.s.fixture.as_ref(),
            &self.conf.s("SPIRA_TESTDB_LIB"),
            fixture_ms,
        );
        let deadline_at = brief::call_deadline(self.rune.timeout_seconds, self.now());
        self.s.wall_deadline = deadline_at;
        let deadline = brief::deadline_brief(
            deadline_at,
            self.now(),
            deadline_at.and_then(util::local_hms_zone),
        );

        let runes_file = self.home().join("runes").join(format!("{}.md", self.f()));
        let (runes, logs) = brief::runes_with_overlays(self.f(), &runes_file, &overlay);
        for l in logs {
            self.log(&format!("{}: {bead} {l}", self.f()));
        }
        let mut blocks = Vec::new();
        for (name, text) in [("PARK", park), ("FIXTURE", fixture), ("DEADLINE", deadline)] {
            let (t, l) = brief::block_overlay(&overlay, name, text);
            if let Some(l) = l {
                self.log(&format!("{}: {bead} {l}", self.f()));
            }
            blocks.push(t);
        }

        // The bead, bounded.
        let shown = self.d.bd.text(&bead);
        let body = util::strip_bd_hints(&shown.stdout)
            .trim_end_matches('\n')
            .to_string();
        let keep = self.conf.i("SPIRA_BRIEF_KEEP_RECURRENCES").max(0) as usize;
        let max = self.conf.i("SPIRA_BRIEF_NOTES_MAX_CHARS").max(0) as usize;
        let body = if self.rune.notes_withheld {
            brief::without_notes(&body)
        } else {
            body
        };
        let mut body = brief::bound_bead_notes(&format!("{body}\n"), keep, max)
            .trim_end_matches('\n')
            .to_string();
        let head = self
            .d
            .git
            .git(work, &["rev-parse", "HEAD"])
            .stdout
            .trim()
            .to_string();
        let amendments = spira_config::amendment::all(&self.conf.s("SPIRA_MAIL"), &bead);
        body = format!("{}{body}", self.lead_briefs(work, &head, &amendments));

        // A thrashed bead leads with its sticking point, while the tip has not moved.
        let mut banner = None;
        let meta = self.sv("_dwarf_thrash_meta", &s(&[&bead])).stdout;
        let mut ml = meta.lines();
        let (streak, tip, last) = (
            ml.next().unwrap_or("").to_string(),
            ml.next().unwrap_or("").to_string(),
            ml.next().unwrap_or("").to_string(),
        );
        if streak.trim().parse::<i64>().unwrap_or(0) >= 1 {
            let cur = self.d.git.git(work, &["rev-parse", "--short", "HEAD"]);
            let cur = if cur.success() {
                cur.text()
            } else {
                "?".into()
            };
            if !tip.is_empty() && tip == cur {
                banner = Some(brief::thrash_banner(&streak, &last));
            }
        }

        let scope = self.conf.s("SPIRA_SCOPE_LABEL");
        let home = self.home().display().to_string();
        let home_repo = self.conf.repos.home_repo().to_string();
        let mut single = vec![
            ("BEAD_ID", bead.clone()),
            (
                "SCRATCH",
                Self::session_scratch(self.run_dir(), &bead)
                    .display()
                    .to_string(),
            ),
            ("BRANCH", self.s.branch.clone()),
            ("REPO", wdisp.clone()),
            ("REPO_NAME", self.s.repo_name.clone()),
            ("HOME_REPO", home_repo),
            ("LANDING", landing),
            ("DB", db.clone()),
            ("SPIKE_DIR", self.conf.s("SPIRA_SPIKE_DIR")),
            ("SPIKE_PATHS", self.conf.s("SPIRA_SPIKE_PATHS")),
            ("WIKI_DIR", self.conf.s("SPIRA_WIKI")),
            // Tools by bare name (sp-gypjk): the dwarf's environment carries the
            // launcher's PATH, whose first entries are the release's bin/ and spira/.
            ("TESTENV", brief::TESTENV.into()),
            ("FOLLOWUP", brief::followup_brief(&bead)),
            ("NO_BD", brief::no_bd_brief()),
            ("SPIRA_HOME", home.clone()),
            ("RUN", self.run_dir().display().to_string()),
            (
                "SCOPE",
                if scope.is_empty() {
                    String::new()
                } else {
                    format!("{scope},")
                },
            ),
        ];
        // The tool placeholders (ASK, INCIDENT, SOP, DEP): `work` verbs, since the
        // model has no bd-reaching tool (sp-st0mm).
        single.extend(brief::tool_tokens());
        // The model has no bd and no path into the release (sp-st0mm, sp-zf4q3): no prompt
        // names the database or the harness's home, so neither is handed over.
        single.retain(|(k, _)| !brief::WITHHELD.contains(k));
        // A template that does not show the item still owes the session what was said on it.
        let unshown = if runes.contains("{{BEAD}}") || self.rune.notes_withheld {
            String::new()
        } else {
            let row: serde_json::Value = serde_json::from_str(&self.held_raw()).unwrap_or_default();
            let row = if row.is_array() { &row[0] } else { &row };
            let field = |k: &str| row[k].as_str().unwrap_or("").to_string();
            brief::item_brief(&bead, &field("description"), &field("notes"), keep, max)
        };
        let tokens = Tokens {
            single,
            bead: body,
            park: blocks[0].clone(),
            fixture: blocks[1].clone(),
            deadline: blocks[2].clone(),
        };
        let prompt = brief::render_prompt(&runes, &tokens, banner.as_deref());
        let statutes = self.statutes().map_err(Abort::Die)?;
        let (sys, mut task) = brief::split(&statutes, &prompt);
        task.push_str(&unshown);
        task.push_str(&self.s.rejection_brief);
        task.push_str(&brief::dirty_brief(dirty));
        // These are about commits, and name commands an enforced session is refused.
        if !self.rune.enforced {
            task.push_str(resume);
            task.push_str(slain);
            task.push_str(&brief::already_done_brief(&self.s.base, &bead, &wdisp));
        }
        task.push_str(rebase);
        let _ = std::fs::write(self.run_dir().join(format!("{bead}.system.md")), sys);
        let _ = std::fs::write(self.run_dir().join(format!("{bead}.task.md")), task);
        Ok(())
    }

    /// `render_memories "${RUNE_MEMORY_PREFIXES:-law-}" "" "${RUNE_STATUTE_CORE:-}"`, with
    /// this installation's own `SPIRA_STATUTE_CORE_LOCAL` slugs appended to whatever core the
    /// persona resolves (`brief::with_local_core`). Err when a declared core slug — local or
    /// not — names no memory (the brief would be silently thinned) or `SPIRA_RELEASE` is undeclared.
    pub fn statutes(&self) -> Result<String, String> {
        let cache = self.conf.s("SPIRA_MEMORIES_CACHE");
        let age = self.conf.i("SPIRA_MEMORIES_CACHE_AGE");
        let mut json = String::new();
        if !cache.is_empty() && Path::new(&cache).is_file() {
            let m = session::mtime(Path::new(&cache));
            if self.now() - m < age {
                json = std::fs::read_to_string(&cache).unwrap_or_default();
            }
        }
        if json.trim().is_empty() {
            // Not a registered config key — `Conf::or`, not the strict `Conf::s`.
            let cmd = self.conf.or("SPIRA_MEMORIES_CMD", "");
            json = if !cmd.is_empty() {
                self.d
                    .exec
                    .exec("bash", &s(&["-c", &cmd]), None, None)
                    .stdout
            } else {
                bd::json(self.d.bd, &["memories"])
            };
            if !cache.is_empty() && !json.trim().is_empty() {
                if let Some(p) = Path::new(&cache).parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                let _ = std::fs::write(&cache, format!("{}\n", json.trim_end_matches('\n')));
            }
        }
        let core = if self.rune.statute_core.is_empty() {
            self.conf.s("SPIRA_STATUTE_CORE")
        } else {
            self.rune.statute_core.clone()
        };
        let core = brief::with_local_core(&core, &self.conf.s("SPIRA_STATUTE_CORE_LOCAL"));
        let release = spira_config::release_env::release_root(
            self.d.env.seam_var(spira_config::RELEASE_ENV).as_deref(),
        )?;
        let missing = brief::missing_core(&json, &self.rune.memory_prefixes, &core);
        if !missing.is_empty() {
            return Err(format!("{}: core statute(s) declared but not found: {} — refusing to start with a thinned brief", self.f(), missing.join(", ")));
        }
        Ok(brief::render_memories(
            &json,
            &self.rune.memory_prefixes,
            120_000,
            &core,
            &brief::statute_reader(self.rune.enforced, &release.display().to_string()),
        ))
    }

    /// The executor this session is placed by: the claimed bead's recorded one, as its name
    /// resolves now, else the persona's.
    pub(crate) fn resolve_executor(&mut self) -> Result<(), String> {
        let spec = self.conf.s(spira_config::process::TOML_ENV);
        self.s.executor = match &self.s.launch {
            Some(l) => executor::resolve_named(
                &spec,
                &format!("{}'s profile {}", self.s.bead, l.profile),
                &l.executor,
            ),
            None => executor::resolve(&self.rune.name, &spec),
        }?;
        Ok(())
    }

    /// The model this session runs on: the escalation model once a bead is rejected twice, else its
    /// profile's recorded model, else the persona's.
    pub(crate) fn session_model(&self) -> Result<String, String> {
        match (&self.s.model_override, &self.s.launch) {
            (Some(m), _) => Ok(m.clone()),
            (None, Some(l)) => Ok(l.model.clone()),
            (None, None) => conf::persona_model(self.f(), &self.conf.s("SPIRA_TOML")),
        }
    }

    /// `dwarf_claude_argv <flag> <file>`.
    pub fn claude_argv(&self, sys_file: &Path) -> Result<Vec<String>, String> {
        let release = self.home().parent().unwrap_or(self.home());
        spira_config::pin::hold_or_warn(release);
        let flag = match self.rune.system_prompt {
            SystemPrompt::Replace => "--system-prompt-file",
            SystemPrompt::Append => "--append-system-prompt-file",
        };
        let model = self.session_model()?;
        let rework = if self.s.model_override.is_some() {
            "escalated"
        } else {
            "first"
        };
        let mut labels = vec![
            ("rune", self.f()),
            ("model", model.as_str()),
            ("rework", rework),
        ];
        if let Some(l) = &self.s.launch {
            labels.push(("profile", l.profile.as_str()));
        }
        spira_otel::metrics::process::event("attempt", &labels);
        let mut a = s(&["-p"]);
        a.extend(saga_claude::launch_flags(true));
        a.extend(s(&[
            "--system-prompt-snapshot",
            "on",
            flag,
            &sys_file.display().to_string(),
        ]));
        a.extend(s(&["--model", &model]));
        let scratch = Self::session_scratch(self.run_dir(), &self.s.bead);
        a.extend(self.rune.permission_args(&scratch));
        // No server the sign-in's account or config directory holds: only one named on this argv.
        a.push("--strict-mcp-config".into());
        let rules = self.rune.fenced_rules(&scratch);
        if self.rune.project_instructions == "none" {
            a.extend(s(&["--setting-sources", "user"]));
        }
        a.extend(s(&[
            "--settings",
            &dwarf_settings(
                self.home(),
                self.run_dir(),
                Some(self.conf.s("SPIRA_PROD"))
                    .filter(|p| !p.is_empty())
                    .as_deref()
                    .map(Path::new),
                self.rune.habits,
                self.s.work.as_deref().map(|w| (self.run_dir(), w)),
                self.s.executor.is_none().then(|| {
                    crate::bound::silence_bound(&self.conf.s("SPIRA_HEIMDALL_STILL_SECS"))
                }),
                rules.as_ref().map(|(a, d)| (a.as_str(), d.as_str())),
            ),
        ]));
        Ok(a)
    }

    /// The program this rune's sessions run: its own `agent`, which must exist and is never
    /// replaced, else `SPIRA_AGENT`. On a registered executor it is the name as configured: the
    /// worker resolves it.
    pub(crate) fn agent_bin(&self) -> Result<String, String> {
        if self.s.executor.is_some() {
            return Ok(self
                .s
                .own_agent
                .clone()
                .unwrap_or_else(|| self.conf.agent()));
        }
        let path = self.d.env.child().get("PATH").cloned().unwrap_or_default();
        if let Some(own) = &self.s.own_agent {
            return conf::resolve_own_agent(self.f(), own, &path);
        }
        let agent = self.conf.agent();
        if agent.contains('/') {
            return Ok(agent);
        }
        Ok(crate::escape::find_on_path(&path, &agent, is_executable).unwrap_or(agent))
    }

    /// How this session starts `tool`: the shipped adapter's arguments and the box. The task file
    /// is rewritten to carry the instructions ahead of the task.
    fn acp_launch(
        &self,
        signed: &restrict::SignIn,
        work: &Path,
        sys_file: &Path,
        task_file: &mut PathBuf,
        saga: &Path,
    ) -> Result<acp::Launch, String> {
        let (name, tool) = signed
            .tool
            .as_ref()
            .ok_or("a Claude sign-in takes no tool adapter")?;
        let release = self.home().parent().unwrap_or(self.home());
        spira_config::pin::hold_or_warn(release);
        spira_otel::metrics::process::event("attempt", &[("rune", self.f()), ("model", name)]);
        let system = std::fs::read_to_string(sys_file)
            .map_err(|e| format!("{}: {e}", sys_file.display()))?;
        let task = std::fs::read_to_string(&*task_file)
            .map_err(|e| format!("{}: {e}", task_file.display()))?;
        *task_file = self.run_dir().join(format!("{}.acp-task.md", self.s.bead));
        std::fs::write(&*task_file, format!("{system}{task}"))
            .map_err(|e| format!("{}: {e}", task_file.display()))?;
        let scratch = Self::session_scratch(self.run_dir(), &self.s.bead);
        let rules = self.rune.fenced_rules(&scratch);
        let prod = self.conf.s("SPIRA_PROD");
        let shipped = |name: &str| {
            spira_config::release_env::resolve_tool(
                name,
                self.d.env.seam_var(spira_config::RELEASE_ENV).as_deref(),
            )
        };
        acp::Launch::new(acp::Ask {
            name,
            tool,
            signin: &signed.dir,
            bead: &self.s.bead,
            id_prefix: &self.conf.s("SPIRA_ID_PREFIX"),
            run: self.run_dir(),
            home: self.home(),
            prod: Some(prod.as_str()).filter(|p| !p.is_empty()).map(Path::new),
            work,
            rules: rules.as_ref().map(|(a, d)| (a.as_str(), d.as_str())),
            system_bytes: system.len(),
            silence_secs: self.rune.lease_seconds(),
            saga: self.s.executor.is_none().then_some(saga),
            adapter: shipped("saga-adapter")?,
            init: shipped("dwarf")?,
        })
    }

    pub fn session(&mut self, work: &Path) -> Result<(), Abort> {
        let bead = self.s.bead.clone();
        let logf = self.s.logf.clone().expect("armed");
        self.log(&format!(
            "{}: working {bead} on {} (log: {})",
            self.f(),
            self.s.branch,
            logf.display()
        ));
        if !work.is_dir() {
            return Err(Abort::Die(format!("worktree missing: {}", work.display())));
        }
        let _ = std::env::set_current_dir(work);
        let gh = self.run_dir().join("dwarf-empty-gh");
        let _ = std::fs::create_dir_all(&gh);
        let env = self.d.env;
        env.set("GH_CONFIG_DIR", &gh.display().to_string());
        env.unset("GH_TOKEN");
        env.unset("GITHUB_TOKEN");
        env.set("GIT_SSH_COMMAND", "echo 'dwarf: no SSH credentials — landing.sh and the batcher handle forge writes' >&2; exit 1");
        env.set("GIT_TERMINAL_PROMPT", "0");
        self.export_session_tmpdir(work);
        if self.rune.enforced {
            let dir = Self::session_scratch(self.run_dir(), &bead);
            Self::make_session_scratch(&dir).map_err(|e| {
                Abort::Harness(format!(
                    "{}: {bead}: the session scratch {} cannot be made empty: {e}",
                    self.f(),
                    dir.display()
                ))
            })?;
        }
        env.set("GIT_ASKPASS", system_paths::BIN_FALSE);
        // THE BUILD CACHE (sp-z61hj; spira-config/DESIGN-build-cache.md): the agent's cargo
        // compiles through the box's one sccache, so a worktree never builds its dependencies
        // cold. A session is not a build: absent sccache falls back — loudly — to uncached.
        let path = env.child().get("PATH").cloned().unwrap_or_default();
        let setting = env.child().get(spira_config::build::CACHE_ENV).cloned();
        // THE SHARED STORE (sp-xtdqi): `SPIRA_SCCACHE_DAV_ADDR`, resolved in-process into
        // `self.conf` (`conf::merge_resolved_config`) the same as every other
        // `spira.toml`-only key — never a bare env read, which only ever saw it when an
        // operator's own shell had happened to export it first.
        let store = spira_config::build::Store::from_values(|k| {
            let v = self.conf.s(k);
            (!v.is_empty()).then_some(v)
        });
        for (k, v) in spira_config::build::cargo_home_env(|k| {
            let v = self.conf.s(k);
            (!v.is_empty()).then_some(v)
        }) {
            env.set(spira_config::build::CARGO_HOME_KEY, &v);
            env.set(&k, &v);
        }
        match spira_config::build::wrapper(&path, setting.as_deref()) {
            Ok(w) => {
                for (k, v) in w.env(store.as_ref()) {
                    env.set(&k, &v);
                }
                if w == spira_config::build::Wrapper::Off {
                    self.log(&format!("{}: {}", self.f(), w.describe()));
                }
            }
            Err(e) => self.log(&format!(
                "{}: {e} — this session's builds are UNCACHED",
                self.f()
            )),
        }
        match spira_config::build::tf_plugin_cache(self.run_dir()) {
            Ok(d) => env.set(
                spira_config::build::TF_PLUGIN_CACHE_ENV,
                &d.display().to_string(),
            ),
            Err(e) => self.log(&format!(
                "{}: no terraform provider cache ({e}) — terraform init downloads per worktree",
                self.f()
            )),
        }
        // THE OWNED BUILD DIRECTORY (sp-ke0uk8; spira-config build_dir): a rune that compiles
        // leases ONE cargo target on the compile disk for its whole bead, held until teardown —
        // the most recently idled one, selectively cleaned for this tree, never one another
        // session holds. Nothing trims it while it builds, and no build of this session goes
        // anywhere else. A rune that does not compile leases nothing and builds nowhere warm.
        for (k, v) in spira_config::build::base_dirs(work, None) {
            env.set(&k, &v);
        }
        if self.rune.builds {
            self.lease_build_dir(work)?;
            let bases = spira_config::build_dir::parse_bases(
                &self.conf.s(spira_config::build_dir::BASE_ENV),
            );
            for (k, v) in spira_config::shares::published(&bases)
                .map_err(Abort::Harness)?
                .env()
            {
                env.set(&k, &v);
            }
        } else {
            self.log(&format!(
                "{}: this rune does not build — no build directory",
                self.f()
            ));
        }
        // THE CALL JITTER (sp-f4ig1 §3.4): dwarves a pass called together start apart.
        let max = self.conf.i(spira_config::admission::JITTER_ENV).max(0) as u64;
        let seed = ((std::process::id() as u64) << 32)
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64)
                .unwrap_or(0);
        let j = spira_config::admission::jitter(max, seed);
        if j > 0 {
            self.log(&format!("{}: call jitter {j}s", self.f()));
            for _ in 0..j {
                self.check_stop()?;
                (self.d.sleep)(Duration::from_secs(1));
            }
            self.check_stop()?;
        }
        let mut launched = None;
        let mut resume = None;
        let mut tried = Vec::new();
        let mut starts = 0;
        // A resumed launch writes its message over the brief; a cold one elsewhere needs it back.
        let brief_file = self.run_dir().join(format!("{bead}.task.md"));
        let brief = std::fs::read(&brief_file).ok();
        let (rc, acp) = loop {
            let (rc, acp, trace) = self.launch_once(work, &logf, &mut resume, &mut launched)?;
            let Some(quiet) = self.stop.silent() else {
                break (rc, acp);
            };
            self.check_stop()?;
            starts += 1;
            self.record_silent(starts, &quiet, &trace);
            // A remote stop that was not confirmed may have left that session running.
            if self.stop.executor_failure().is_some() {
                break (rc, acp);
            }
            if starts == crate::silent::STARTS {
                self.publish_ended(rc, launched);
                self.give_up_silent();
                return Err(Abort::Silent);
            }
            tried.extend(self.running_sign_in());
            if self.change_sign_in(&tried) {
                resume = None;
                self.s.resumed = false;
                if let Some(brief) = &brief {
                    let _ = std::fs::write(&brief_file, brief);
                }
            }
        };
        let launched = launched.unwrap_or_else(|| self.now());
        let logged = saga::saga_path(&logf);
        let exited = self.now();
        self.s.session_exited_at = Some(exited);
        self.s.session_wall_s = Some((exited - launched).max(0));
        if let Some(ran) = saga::read_ran(&logged, &self.conf.trace_mark()) {
            self.record_fact(fact_kind::RAN, &ran);
        }
        // Interrupted: bash's trap ran before `SESSION_RC=$rc`, so SESSION_RC stays 0.
        self.check_stop()?;
        if let Some(refusal) = self.stop.usage_refusal() {
            self.s.usage_refusal = Some(refusal);
            self.s.session_rc = rc;
            return Ok(());
        }
        if acp && rc == i32::from(saga_acp::HARNESS_EXIT) {
            match why_the_session_ended(&logged, &self.conf.trace_mark()) {
                Some(why) if self.stop.executor_failure().is_none() => {
                    self.s.session_broke = true;
                    self.stop.fail_executor(&why);
                }
                _ => self.stop.fail_executor(
                    "the tool exited, stopped answering or sent what is not ACP; the session's log says which",
                ),
            }
        }
        if let Some(why) = self.stop.executor_failure() {
            return Err(Abort::Harness(format!("{}: {bead}: {why}", self.f())));
        }
        self.s.session_rc = rc;
        self.log(&format!("{}: {bead} session exited rc={rc}", self.f()));
        if let Some(why) = self.stop.result_pending() {
            return Err(Abort::Pending(why));
        }
        Ok(())
    }

    /// Before any teardown: the heartbeat is still beating, and nothing may follow the exit.
    fn publish_ended(&self, rc: i32, launched: Option<i64>) {
        if let Some(feed) = &self.s.feed {
            let exited = self.now();
            feed.ended(exited, rc, (exited - launched.unwrap_or(exited)).max(0));
        }
    }

    /// One launch of the session on the sign-in in force: its exit code, whether a tool other
    /// than Claude Code ran, and the trace from where it began.
    fn launch_once(
        &mut self,
        work: &Path,
        logf: &Path,
        resume: &mut Option<(Vec<String>, PathBuf)>,
        launched: &mut Option<i64>,
    ) -> Result<(i32, bool, session::FirstLine), Abort> {
        let bead = self.s.bead.clone();
        let env = self.d.env;
        let sys_file = self.run_dir().join(format!("{bead}.system.md"));
        let mut task_file = self.run_dir().join(format!("{bead}.task.md"));
        let tool = self.s.tool_sign_in.clone();
        let logged = saga::saga_path(logf);
        let mut acp = None;
        let (mut argv, agent) = match &tool {
            None => {
                let mut argv = self.claude_argv(&sys_file).map_err(Abort::Harness)?;
                // Asked once for a resumed session: asked again it starts cold, on a task file
                // that no longer holds the brief.
                let kept = match resume.clone() {
                    Some((args, file)) => {
                        task_file = file;
                        args
                    }
                    None => self.checkpoint_args(work, &task_file),
                };
                if self.s.resumed {
                    *resume = Some((kept.clone(), task_file.clone()));
                }
                argv.extend(kept);
                (argv, self.agent_bin().map_err(Abort::Harness)?)
            }
            Some(signed) => {
                let launch = self
                    .acp_launch(signed, work, &sys_file, &mut task_file, &logged)
                    .map_err(Abort::Harness)?;
                let (program, args) = launch.command();
                acp = Some(launch);
                (args, program)
            }
        };
        self.s.session_started = true;
        if self.rune.name == pilgrim_site::RUNE {
            self.walk_starts(&bead);
        }
        let child = env.child();
        let site = (self.rune.name == pilgrim_site::RUNE && tool.is_none())
            .then(|| {
                pilgrim_site::mcp_server(
                    &self.conf.s(pilgrim_site::MCP_SERVERS_KEY),
                    &self.s.repo_name,
                )
            })
            .flatten();
        if let Some((name, url)) = &site {
            pilgrim_site::attach_server(&mut argv, name, url);
        }
        let mut login = String::new();
        let (prog, args, mut spec_env) = {
            // The model runs bound to this bead under the restricted environment (design
            // §3.5; replaces the work-env.sh wrapper process, sp-zpaq0): same allow-list,
            // now applied in-process rather than through a subprocess and `env -i`.
            self.s.lc_model_restricted = true;
            // sp-zf4q3: the model's PATH names the release's model-bin/ (only `work`), never
            // the bin/ that holds `work` beside ~40 tools that call bd. Fail-closed.
            let path = child.get("PATH").cloned().unwrap_or_default();
            let model_bin = match restrict::model_bin_dir(&child, &path, is_executable) {
                Ok(d) => d,
                Err(e) => return Err(Abort::Die(format!("work-env: {e}"))),
            };
            let mut model_env = restrict::restricted_env(&bead, &child, &model_bin);
            if !self.rune.bins.is_empty() {
                let dir = self.run_dir().join(format!("{bead}.bin"));
                restrict::link_rune_bins(
                    &self.rune.name,
                    &self.rune.bins,
                    &model_bin,
                    Path::new(&spira_config::spira_env_bin(
                        child.get("HOME").map(String::as_str).unwrap_or_default(),
                    )),
                    &dir,
                    is_executable,
                )
                .map_err(Abort::Die)?;
                model_env
                    .entry("PATH".to_string())
                    .and_modify(|p| *p = format!("{p}:{}", dir.display()));
            }
            let resolved: std::collections::BTreeMap<String, String> = self
                .rune
                .env
                .iter()
                .map(|k| (k.clone(), self.conf.v.get(k).cloned().unwrap_or_default()))
                .collect();
            model_env.extend(
                restrict::declared_env(&self.rune.name, &self.rune.env, &resolved)
                    .map_err(Abort::Harness)?,
            );
            model_env.extend(
                self.s
                    .claude_config_dir
                    .as_deref()
                    .map(restrict::sign_in_pair),
            );
            if tool.is_none() {
                let model = self.session_model().map_err(Abort::Harness)?;
                model_env.insert(
                    system_paths::boxed::RAN_ENV.to_string(),
                    saga::ran(saga_claude::TOOL, Some(&model)),
                );
            }
            if self.rune.name == pilgrim_site::RUNE {
                if site.is_some() {
                    login = spira_config::release_env::tool("pilgrim-login")
                        .map_err(|e| Abort::Harness(format!("pilgrim sign-in: {e}")))?;
                } else {
                    self.log(&format!(
                        "{}: {} names no pilgrim MCP server — this walk has no site sign-in",
                        self.f(),
                        self.s.repo_name
                    ));
                }
                let signin = site_sign_in(
                    &site,
                    &agent,
                    &login,
                    &bead,
                    work,
                    self.s.claude_config_dir.as_deref(),
                );
                let said = pilgrim_site::open(self.d.exec, signin.as_ref(), &|k| self.conf.s(k))
                    .map_err(Abort::Harness)?;
                for l in said.lines().filter(|l| !l.trim().is_empty()) {
                    self.log(&format!("{}: {l}", self.f()));
                }
            }
            (agent.clone(), argv, model_env)
        };
        let signin = site_sign_in(
            &site,
            &agent,
            &login,
            &bead,
            work,
            self.s.claude_config_dir.as_deref(),
        );
        let request = crate::executor::request_path(self.run_dir(), &bead);
        let door = self.open_door(&bead, &child, &request)?;
        spec_env.insert("SPIRA_LC_SOCKET".into(), door.path().display().to_string());
        // A tool on this host runs in its box; a registered executor boxes its own.
        let boxed = match acp.as_ref().filter(|_| self.s.executor.is_none()) {
            Some(a) => Some(crate::boxed::BoxSpec {
                builds: self.box_builds()?,
                ..a.boxed.clone()
            }),
            None => None,
        };
        let spec = SessionSpec {
            prog,
            args,
            stdin_file: task_file,
            log: logf.to_path_buf(),
            cwd: work.to_path_buf(),
            env: spec_env,
            timeout: self.rune.timeout_seconds,
            halted: Some(self.run_dir().join("world.halted")),
            boxed,
        };
        if let Some(why) = brief::spent_wall(self.s.wall_deadline, self.now()) {
            pilgrim_site::close(self.d.exec, signin.as_ref());
            return Err(Abort::Die(format!("{}: {bead}: {why}", self.f())));
        }
        let link = match &self.s.executor {
            Some(_) => match self.attempt_link() {
                Ok(l) => l,
                Err(e) => {
                    pilgrim_site::close(self.d.exec, signin.as_ref());
                    return Err(Abort::Harness(format!("{}: {bead}: {e}", self.f())));
                }
            },
            None => None,
        };
        if launched.is_none() {
            // The row's builder claim count numbers this session among the bead's.
            let sessions = self
                .s
                .feed
                .as_ref()
                .and_then(|_| self.lc_bead(&bead)?.builder_claims);
            let now = self.now();
            *launched = Some(now);
            if let Some(feed) = &self.s.feed {
                feed.started(now, sessions);
            }
        }
        // The file the agent's own lines land in: a tool that writes its saga says nothing on
        // the trace, which holds only its stderr.
        let watched = match acp.is_none() && self.s.executor.is_none() {
            true => spec.log.clone(),
            false => saga::saga_path(&spec.log),
        };
        let watch = session::FirstLine::of(watched);
        let trace = session::FirstLine::of(spec.log.clone());
        self.stop.expect_first_line(watch.clone());
        self.give_turn();
        let rc = self.picking_up(&watch, || match &self.s.executor {
            None if acp.is_some() => self.d.launcher.run(&spec, &self.stop),
            None => self.run_translating(&spec),
            Some(exec) => {
                let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
                crate::executor::AdapterLauncher {
                    exec: exec.clone(),
                    place: crate::executor::Placement {
                        bead: bead.clone(),
                        persona: self.rune.name.clone(),
                        repo: self.s.repo.clone(),
                        branch: self.s.branch.clone(),
                        commit: self.s.session_start_tip.clone(),
                        store_address: door.path().to_path_buf(),
                        run_dir: self.run_dir().to_path_buf(),
                        system_prompt: read(&sys_file),
                        task: read(&spec.stdin_file),
                        attempt: link,
                        adapter: acp
                            .as_ref()
                            .map_or_else(executor::claude_adapter, |a| a.adapter.clone()),
                        boxed: acp.as_ref().map(acp::Launch::executor_box),
                    },
                }
                .run(&spec, &self.stop)
            }
        });
        drop(door);
        if !self.rune.bins.is_empty() {
            let _ = std::fs::remove_dir_all(self.run_dir().join(format!("{bead}.bin")));
        }
        // Published ended before the site is released; a silent launch is not the session's end.
        if self.stop.silent().is_none() {
            self.publish_ended(rc, *launched);
        }
        pilgrim_site::close(self.d.exec, signin.as_ref());
        Ok((rc, acp.is_some(), trace))
    }

    /// Runs the session on this host, writing its saga beside the output as that grows.
    fn run_translating(&self, spec: &SessionSpec) -> i32 {
        let mut pump = saga_claude::Pump::new(spec.log.clone(), saga::saga_path(&spec.log));
        let clock = self.d.clock;
        std::thread::scope(|sc| {
            let (running, exited) = std::sync::mpsc::channel::<()>();
            sc.spawn(move || loop {
                let last = !matches!(
                    exited.recv_timeout(SAGA_EVERY),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                );
                if let Err(e) = pump.step(clock() * 1000, last) {
                    eprintln!("dwarf: the saga could not be written: {e}");
                }
                if last {
                    break;
                }
            });
            let rc = self.d.launcher.run(spec, &self.stop);
            drop(running);
            rc
        })
    }

    /// The attempt this dwarf was started under, with the store that holds it.
    fn attempt_link(&self) -> Result<Option<crate::executor::AttemptLink>, String> {
        let child = self.d.env.child();
        let Some(id) = child.get("DWARF_ATTEMPT").filter(|a| !a.is_empty()) else {
            return Ok(None);
        };
        let socket = child
            .get("SPIRA_LC_SOCKET")
            .or_else(|| self.conf.v.get("SPIRA_LC_SOCKET"))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!("attempt {id} cannot record its executor: SPIRA_LC_SOCKET is unset")
            })?;
        Ok(Some(crate::executor::AttemptLink {
            id: id.clone(),
            lc: spira_store::lc_call::LcClient::socket(socket)
                .within(std::time::Duration::from_secs(2)),
            ask_wait: spira_store::lc_call::RECORD_WAIT,
        }))
    }

    /// The session's own address for the lifecycle service: it carries this item's requests as this
    /// rune and answers nothing once dropped.
    fn open_door(
        &self,
        bead: &str,
        child: &std::collections::BTreeMap<String, String>,
        request: &Path,
    ) -> Result<spira_store::session_door::SessionDoor, Abort> {
        let refuse = |why: String| Abort::Harness(format!("{}: {bead}: {why}", self.f()));
        let key = |k: &str| {
            child
                .get(k)
                .or_else(|| self.conf.v.get(k))
                .filter(|v| !v.is_empty())
                .cloned()
        };
        let service = key("SPIRA_LC_SOCKET").ok_or_else(|| {
            refuse("SPIRA_LC_SOCKET is unset: no address to give the session".into())
        })?;
        let prefix = key("SPIRA_ID_PREFIX").ok_or_else(|| {
            refuse(
                "SPIRA_ID_PREFIX is unset: the session's item cannot be told from another".into(),
            )
        })?;
        spira_store::session_door::SessionDoor::open_asking(
            &self.run_dir().join(format!("{bead}.door.sock")),
            std::path::Path::new(&service),
            spira_store::session_door::Binding {
                item: bead.to_string(),
                persona: self.rune.name.clone(),
                is_item_id: Box::new(move |s| bead::looks_like_bead_id(&prefix, s)),
            },
            match self.s.executor.clone() {
                Some(e) => Some(crate::executor::sync_before_submit(
                    e,
                    request.to_path_buf(),
                    self.attempt_link().map_err(refuse)?,
                    bead.to_string(),
                )),
                None => None,
            },
            None,
            Some(spira_store::askers::path(self.run_dir(), bead)),
        )
        .map_err(refuse)
    }

    /// Lease this session's owned build directory and point every build at it (sp-ke0uk8):
    /// `CARGO_TARGET_DIR` in the session's environment, which the agent's cargo, `testenv`'s
    /// unit run and `work checks` all resolve. Never waits: a lease takes an idle directory or
    /// makes a new one. It measures nothing and deletes nothing: the pool is its service's.
    pub(crate) fn lease_build_dir(&mut self, work: &Path) -> Result<(), Abort> {
        use spira_config::build_dir as bd;
        let f = self.f().to_string();
        if self.s.build_dir.is_none() {
            let bases = bd::parse_bases(&self.conf.s(bd::BASE_ENV));
            if bases.is_empty() {
                return Err(Abort::Harness(format!("{} is not set — a building dwarf has no build directory; set dwarf_build_base in the config document", bd::BASE_ENV)));
            }
            let ceiling = self.build_ceiling()?;
            let mut lease = bd::lease_for(
                &bases,
                &self.s.bead,
                &self.s.repo_name,
                ceiling,
                bd::HolderKind::Dwarf,
            )
            .map_err(|e| {
                let why = format!(
                    "cannot lease a build directory under {}: {e}",
                    self.conf.s(bd::BASE_ENV)
                );
                match e {
                    bd::LeaseError::Ceiling { .. } | bd::LeaseError::NoRoom(_) => {
                        Abort::LeaseRefused(why)
                    }
                    bd::LeaseError::BadRepository(_) | bd::LeaseError::Io(_) => Abort::Harness(why),
                }
            })?;
            lease.note_tree_path(work);
            for note in &lease.notes {
                self.log(&format!("{f}: {note}"));
            }
            let dir = lease.dir().to_path_buf();
            self.log(&format!(
                "{f}: build directory {} — {}",
                dir.display(),
                lease.start()
            ));
            // The shared selective clean: only the workspace crates whose bytes differ from the
            // tree this directory last built. A clean that cannot run leaves the directory
            // untrusted, so it is emptied — cold, never wrong.
            let path = self.d.env.child().get("PATH").cloned().unwrap_or_default();
            match bd::clean(
                &self.home().join(bd::CLEAN_SCRIPT),
                work,
                &dir,
                &path,
                false,
                &self.s.bead,
                Some(&self.s.repo_name),
            ) {
                Ok(out) => {
                    if let Some(report) = bd::clean_report(&dir) {
                        lease.note_cleaned(work, &report);
                    }
                    for l in out.lines().filter(|l| !l.trim().is_empty()) {
                        self.log(&format!("{f}: {l}"));
                    }
                }
                Err(e) => {
                    lease.after_failed_clean(&e);
                    self.log(&format!(
                        "{f}: selective clean of {} failed — {}",
                        dir.display(),
                        lease.report(&self.s.bead)
                    ));
                }
            }
            self.s.build_dir = Some(lease);
        }
        if let Some(l) = &self.s.build_dir {
            self.d
                .env
                .set("CARGO_TARGET_DIR", &l.dir().display().to_string());
            for (k, v) in spira_config::build::base_dirs(work, Some(l.dir())) {
                self.d.env.set(&k, &v);
            }
        }
        Ok(())
    }

    /// A reactive call is never held back by the party's limits, this one included.
    fn build_ceiling(&self) -> Result<usize, Abort> {
        if self.rune.reactive {
            return Ok(usize::MAX);
        }
        spira_config::process::cfg_parse(spira_config::build_dir::CEILING_ENV)
            .map_err(Abort::Harness)
    }

    /// Where this session's box leases its own build directory; `None` for a rune that builds none.
    pub(crate) fn box_builds(&self) -> Result<Option<crate::boxed::Builds>, Abort> {
        use spira_config::build_dir as bd;
        if !self.rune.builds {
            return Ok(None);
        }
        Ok(Some(crate::boxed::Builds {
            bases: bd::parse_bases(&self.conf.s(bd::BASE_ENV)),
            repo: self.s.repo_name.clone(),
            ceiling: self.build_ceiling()?,
        }))
    }

    /// Release the build directory to idle at the end of the run, recording the worktree's tree
    /// as the one it holds, so the next lease cleans exactly what differs from it.
    pub fn release_build_dir(&mut self) {
        let Some(mut lease) = self.s.build_dir.take() else {
            return;
        };
        if let Some(work) = self.s.work.clone().filter(|w| w.is_dir()) {
            lease.note_root(&work);
            let path = self.d.env.child().get("PATH").cloned().unwrap_or_default();
            if let Err(e) = spira_config::build_dir::clean(
                &self.home().join(spira_config::build_dir::CLEAN_SCRIPT),
                &work,
                lease.dir(),
                &path,
                true,
                &self.s.bead,
                Some(&self.s.repo_name),
            ) {
                self.log(&format!("{}: could not record the tree {} holds ({e}) — the next lease cleans its workspace crates", self.f(), lease.dir().display()));
            }
        }
        let dir = lease.dir().to_path_buf();
        let report = lease.report(&self.s.bead);
        let reserved = if self.s.submitted_at.is_some() {
            lease.release_reserved(&self.s.bead)
        } else {
            lease.release();
            Ok(())
        };
        if let Err(e) = reserved {
            self.log(&format!("{}: could not reserve build directory {d} for {}'s gate: cannot write {d}.gate: {e} — any session may lease it", self.f(), self.s.bead, d = dir.display()));
        }
        self.log(&format!(
            "{}: released build directory {}",
            self.f(),
            dir.display()
        ));
        self.log(&format!("{}: {report}", self.f()));
        spira_config::build_dir::meter_report(&report);
    }

    /// The session-id arguments for this launch. A checkpoint left by a world stop is
    /// resumed (the task file becomes the message that the world was down); one that cannot
    /// be resumed falls back to a cold claim of the kept branch, and the bead note says why.
    pub(crate) fn checkpoint_args(&mut self, work: &Path, task_file: &Path) -> Vec<String> {
        let bead = self.s.bead.clone();
        let who = self.s.dwarf.clone();
        let facts = self.d.exec.exec(
            "spira-lc",
            &s(&[
                "fact",
                "list",
                "--ids",
                &bead,
                "--kinds",
                &format!("{},{}", fact_kind::SESSION, fact_kind::CHECKPOINTED),
            ]),
            None,
            None,
        );
        let facts = if facts.success() {
            checkpoint::parse_facts(&facts.stdout)
        } else {
            Vec::new()
        };
        let persona = checkpoint::persona_hash(
            &std::fs::read(self.home().join("runes").join(format!("{}.md", self.f())))
                .unwrap_or_default(),
        );
        let cfg = checkpoint::config_dir(self.s.claude_config_dir.as_deref(), &self.d.env.child());
        let plan = checkpoint::plan(&facts, self.f(), &persona, work.is_dir(), |id| {
            checkpoint::transcript_exists(&cfg, id)
        });
        let (id, args) = match plan {
            checkpoint::Plan::Resume {
                session,
                stopped_at,
            } => {
                let msg = checkpoint::resume_message(stopped_at, self.now(), &self.s.branch);
                let _ = std::fs::write(task_file, msg);
                self.log(&format!(
                    "{}: {bead} resumes session {} after a world stop",
                    self.f(),
                    session.id
                ));
                self.s.resumed = true;
                let args = s(&["--resume", &session.id]);
                (session.id, args)
            }
            plan => {
                if let checkpoint::Plan::Cold { reason } = plan {
                    self.log(&format!(
                        "{}: {bead} checkpoint not resumable — claiming cold: {reason}",
                        self.f()
                    ));
                    self.note(&format!("Checkpoint not resumed: {reason}. This dwarf claimed the kept branch cold, from the bead and its notes, with no attempt charged for the stop."));
                }
                let id = checkpoint::new_session_id();
                let args = s(&["--session-id", &id]);
                (id, args)
            }
        };
        let fact = checkpoint::SessionFact {
            id: id.clone(),
            rune: self.f().to_string(),
            persona,
            worktree: work.display().to_string(),
        };
        let wrote = self.d.exec.exec(
            "spira-lc",
            &s(&[
                "fact",
                "add",
                &bead,
                "--kind",
                fact_kind::SESSION.as_str(),
                "--actor",
                &who,
                "--cause",
                &fact.cause(),
            ]),
            None,
            None,
        );
        if !wrote.success() {
            self.log(&format!(
                "{}: {bead} could not record session {id} (rc={}): a stop will not be checkpointed",
                self.f(),
                wrote.code
            ));
            self.s.session_id.clear();
        } else {
            self.s.session_id = id;
        }
        args
    }

    /// A slain session whose world is halted is held, not abandoned: the bead leaves WORKING
    /// but stays unclaimable until `world start` lifts the checkpoint hold. False when the
    /// session was never recorded or the hold was refused (the plain release then stands).
    /// It reads the halt stamp and not the dwarves lane: `world stop` writes the stamp before it
    /// slays, and cutover mode lifts it only after.
    pub(crate) fn checkpoint_across_stop(&self) -> bool {
        let id = &self.s.bead;
        if self.s.session_id.is_empty() || !self.run_dir().join("world.halted").is_file() {
            return false;
        }
        let now = self.now();
        let reason = spira_store::lc_state::checkpoint_reason(now + checkpoint::HOLD_SECS);
        let Some(held) = self.hold_unless_terminal(id, "wait", &reason, "dwarf", &[]) else {
            return false;
        };
        if !held.success() {
            self.log(&format!(
                "{}: {id} checkpoint hold refused (rc={}): {}",
                self.f(),
                held.code,
                held.stdout.trim()
            ));
            return false;
        }
        let wrote = self.d.exec.exec(
            "spira-lc",
            &s(&[
                "fact",
                "add",
                id,
                "--kind",
                fact_kind::CHECKPOINTED.as_str(),
                "--actor",
                &self.s.dwarf,
                "--cause",
                &now.to_string(),
            ]),
            None,
            None,
        );
        if !wrote.success() {
            let _ = self
                .d
                .exec
                .exec("spira-lc", &s(&["unhold", id, "wait", "dwarf"]), None, None);
            self.log(&format!(
                "{}: {id} checkpoint fact refused (rc={}): hold withdrawn",
                self.f(),
                wrote.code
            ));
            return false;
        }
        self.note(&format!("Checkpointed across a world stop: session {} is kept with branch {} and its worktree; `world start` lifts the hold and the next claim resumes it. No attempt charged.", self.s.session_id, self.s.branch));
        true
    }

    fn open_session_feed(&self) -> Option<Arc<SessionFeed>> {
        let cfg = |k: &str| {
            self.conf
                .v
                .get(k)
                .cloned()
                .ok_or_else(|| format!("{k} is not declared"))
        };
        let linger_s = self.conf.i("SPIRA_SESSION_LINGER_SECS");
        match SessionFeed::over_broker(&self.s.bead, self.f(), linger_s, &cfg) {
            Ok(feed) => Some(Arc::new(feed)),
            Err(e) => {
                self.log(&format!(
                    "{}: this session is not published: {e}",
                    self.s.bead
                ));
                None
            }
        }
    }

    fn start_heartbeat<'s>(&self, sc: &'s std::thread::Scope<'s, '_>)
    where
        'a: 's,
    {
        let hb = Heartbeat {
            bead: self.s.bead.clone(),
            rune: self.rune.name.clone(),
            run: self.conf.run.clone(),
            lease_s: self.rune.lease_seconds(),
            every: Duration::from_secs(self.rune.heartbeat_seconds.max(1)),
            wall_min: self.conf.i("SPIRA_THRASH_MINUTES"),
        };
        let beat = RealBeat {
            logf: self.s.logf.clone().unwrap_or_default(),
            bead: self.s.bead.clone(),
            work: self.run_dir().join("worktree").join(&self.s.bead),
            run: self.conf.run.clone(),
            repo_name: self.s.repo_name.clone(),
            mark: self.conf.trace_mark(),
            seam: self.d.seam,
            git: self.d.git,
            bd: self.d.bd,
            exec: self.d.exec,
            holder: self.s.holder.clone(),
            renew_rc: std::sync::Mutex::new(0),
            sink: self.d.sink,
            clock: self.d.clock,
            repos: self.conf.repos.clone(),
            feed: self.s.feed.clone(),
            usage: std::sync::Mutex::new(usage_tail_for(
                self.s.claude_config_dir.as_deref(),
                self.s.logf.clone().unwrap_or_default(),
                self.conf.run.clone(),
            )),
            repo: self.s.repo.clone(),
            executor: self.s.executor.clone(),
            overlap: (self.rune.builds && !self.conf.s("SPIRA_MAIL").is_empty()).then(|| {
                std::sync::Mutex::new(crate::overlap::Notifier::new(
                    &self.conf.s("SPIRA_MAIL"),
                    &self.s.bead,
                ))
            }),
            last_write: std::sync::Mutex::new(trace::LastWrite::default()),
        };
        let stop = Arc::clone(&self.stop);
        let shutdown = Arc::clone(&self.hb_shutdown);
        let done = Arc::clone(&self.hb_done);
        sc.spawn(move || {
            hb.run(&beat, &stop, &shutdown);
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
}

/// How long a line of output can wait to reach the saga.
const SAGA_EVERY: Duration = Duration::from_millis(200);

/// The heartbeat's view of the world.
pub struct RealBeat<'a> {
    pub logf: PathBuf,
    pub bead: String,
    pub work: PathBuf,
    pub run: PathBuf,
    pub repo_name: String,
    pub mark: String,
    pub seam: &'a dyn Seam,
    pub git: &'a dyn Git,
    pub bd: &'a dyn Bd,
    /// `spira-lc renew`'s runner, found by name like every other spira-lc call here.
    pub exec: &'a dyn Exec,
    /// The claim's holder — the name `lc_claim` claimed under (`dwarf-<name>`).
    pub holder: String,
    /// The last renewal's exit, so a refusal is logged once per change, not every beat.
    pub renew_rc: std::sync::Mutex<i32>,
    pub sink: &'a dyn Sink,
    pub clock: &'a (dyn Fn() -> i64 + Sync),
    /// spira_config::repos (sp-o88bx, "wave 4.12"): the heartbeat's base-ref read
    /// (family W, spira_landref) in-process, no longer through the seam. Owned, not
    /// borrowed: the heartbeat thread outlives `start_heartbeat`'s own `&self`, and
    /// `Registry` is cheap to clone (a repo-map's rows, a handful of strings).
    pub repos: spira_config::repos::Registry,
    pub feed: Option<Arc<SessionFeed>>,
    pub usage: std::sync::Mutex<Option<saga_claude::UsageTail>>,
    pub repo: PathBuf,
    /// The registered executor the session runs on: its processes are read from there.
    pub executor: Option<crate::executor::Registered>,
    /// Present for a persona that builds, which is the one that writes branch code.
    pub overlap: Option<std::sync::Mutex<crate::overlap::Notifier>>,
    pub last_write: std::sync::Mutex<trace::LastWrite>,
}

/// The reader of a session's trace for its account's usage; `None` on the default sign-in.
pub fn usage_tail_for(
    dir: Option<&Path>,
    trace: PathBuf,
    run: PathBuf,
) -> Option<saga_claude::UsageTail> {
    dir.map(|d| saga_claude::UsageTail::from_end(d, trace, run))
}

impl Beat for RealBeat<'_> {
    fn descendants(&self, agent: i32) -> Vec<session::Proc> {
        match &self.executor {
            None => session::descendants(agent),
            Some(e) => e.procs(&crate::executor::request_path(&self.run, &self.bead)),
        }
    }
    fn age_secs(&self, p: &session::Proc, now: i64) -> Option<i64> {
        match &self.executor {
            None => session::local_age_secs(p),
            Some(_) => i64::try_from(p.start).ok().map(|s| (now - s).max(0)),
        }
    }
    fn now(&self) -> i64 {
        (self.clock)()
    }
    fn usage(&self, now: i64, last: bool) {
        if let Some(t) = self
            .usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            t.step(now, last);
        }
    }
    fn trace_mtime(&self) -> i64 {
        session::mtime(&saga::saga_path(&self.logf))
    }
    fn trace_progress(&self) -> u64 {
        crate::checkpoint::trace_progress(&saga::saga_path(&self.logf))
    }
    fn fuse(&self) -> String {
        // `base` (family W, base refs): spira_config::repos in-process (sp-o88bx, "wave
        // 4.12"), not the spira_landref seam.
        let base: Option<String> = if self.repo_name.is_empty() {
            None
        } else {
            spira_config::repos::landref(&self.repos, &self.repo_name)
        };
        let commit_ahead_ts = base.as_deref().and_then(|b| {
            let o = self.git.git(
                &self.work,
                &["log", "--format=%ct", "-1", &format!("{b}..HEAD")],
            );
            o.success()
                .then(|| o.text())
                .filter(|t| !t.is_empty())
                .and_then(|t| t.parse::<i64>().ok())
        });
        let last_write = self
            .last_write
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .newest(
                &self.work,
                || {
                    let o = self
                        .git
                        .git(&self.work, &["rev-parse", "--git-path", "index"]);
                    let at = o.text();
                    (o.success() && !at.is_empty()).then(|| self.work.join(at))
                },
                || {
                    let o = self.git.git(&self.work, &["ls-files", "-z"]);
                    if !o.success() {
                        return Vec::new();
                    }
                    o.text()
                        .split('\0')
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from)
                        .collect()
                },
                trace::lstat_mtime,
            );
        trace::dwarf_fuse_minutes(&self.work, commit_ahead_ts, last_write, (self.clock)())
    }
    fn trace_last(&self, n: usize) -> String {
        let t = trace::trace_last(&saga::saga_path(&self.logf), &self.mark);
        let b = t.as_bytes();
        String::from_utf8_lossy(&b[..b.len().min(n)]).into_owned()
    }
    fn renew(&self, lease_until: i64) -> bool {
        // The lifecycle row's lease (sp-2jf0a); there is no bd claim to `bd heartbeat`. Never ends the heartbeat — its
        // lapse and thrash guards must keep watching the session whatever the machine says.
        // A refusal (reaped and handed on, already submitted, the machine unreachable) is
        // logged once per change; a holder that stops renewing simply expires.
        let o = self.exec.exec(
            "spira-lc",
            &s(&["renew", &self.bead, &self.holder, &lease_until.to_string()]),
            None,
            None,
        );
        let mut last = self.renew_rc.lock().unwrap_or_else(|e| e.into_inner());
        if o.code != *last {
            if o.code != 0 {
                self.log(&format!(
                    "{}: lifecycle lease renewal refused (rc={}): {}",
                    self.bead,
                    o.code,
                    o.first_err_line()
                ));
            }
            *last = o.code;
        }
        true
    }
    fn sent_back(&self) -> Option<String> {
        let refused = *self.renew_rc.lock().unwrap_or_else(|e| e.into_inner()) != 0;
        if !refused {
            return None;
        }
        let row = claim::ask_row(self.exec, &self.bead, 1, Duration::ZERO, &|_| {})
            .ok()
            .flatten();
        decide::sent_back(row.as_ref(), refused)
    }
    fn renewal_outcome(&self) -> Renewal {
        // Only 1 says the row left this holder's WORKING; 3 refuses an event on a row still read as it.
        match *self.renew_rc.lock().unwrap_or_else(|e| e.into_inner()) {
            claim::LC_APPLIED => Renewal::Applied,
            1 => Renewal::Refused,
            _ => Renewal::Unjudged,
        }
    }
    fn overlaps(&self) {
        let Some(n) = &self.overlap else { return };
        let Some(base) = spira_config::repos::landref(&self.repos, &self.repo_name) else {
            return;
        };
        let reader = crate::overlap::GitSiblings {
            git: self.git,
            exec: self.exec,
            repo: &self.repo,
            bead: &self.bead,
            base: &base,
        };
        n.lock().unwrap_or_else(|e| e.into_inner()).step(&reader);
    }
    fn feed(&self) -> Option<&SessionFeed> {
        self.feed.as_deref()
    }
    fn disposition(&self, status: &str, note: &str) {
        let o = self.exec.exec(
            "spira-lc",
            &s(&["disposition", &self.bead, status, note, &self.holder]),
            None,
            None,
        );
        if o.code != 0 {
            self.log(&format!(
                "{}: lifecycle disposition {status} refused (rc={}): {}",
                self.bead,
                o.code,
                o.first_err_line()
            ));
        }
    }
    fn log(&self, msg: &str) {
        self.sink.out(&util::log_line((self.clock)(), msg));
    }
}

/// The fixture build: the worktree's own testdb library, in a subshell, with the lib path
/// and the fixture name on stdin. Its seven lines are the whole interface.
pub const FIXTURE_UP: &str = r#"IFS= read -r -d '' __lib || exit 96
IFS= read -r -d '' __name || exit 96
. "$__lib" && testdb_up "$__name" >&2 &&
printf '%s\n%s\n%s\n%s\n%s\n%s\n%s\n' \
    "$TESTDB_NAME" "$TESTDB_DIR" "$TESTDB_BASELINE" "${TESTDB_BIN:-}" \
    "${TESTDB_STARTED_SERVICE:-0}" "${TESTDB_MODE:-embedded}" \
    "${TESTDB_SERVER_INIT_HASH:-}"
"#;

/// The fixture drop: only a fixture this process built (TESTDB_SHARED=0 marks the owner).
pub const FIXTURE_DROP: &str = r#"IFS= read -r -d '' __lib || exit 96
TESTDB_SHARED=0
. "$__lib" && testdb_drop
"#;

fn site_sign_in<'a>(
    site: &'a Option<(String, String)>,
    agent: &'a str,
    login: &'a str,
    bead: &'a str,
    work: &'a Path,
    config_dir: Option<&'a Path>,
) -> Option<pilgrim_site::SignIn<'a>> {
    site.as_ref().map(|(name, url)| pilgrim_site::SignIn {
        name,
        url,
        agent,
        login,
        bead,
        work,
        config_dir,
    })
}

pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn append(p: &Path, text: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
    {
        let _ = f.write_all(text.as_bytes());
    }
}

/// The `habits` dispatcher, a release binary on the launcher's PATH like `work`.
const HABITS_STOP_TIMEOUT_S: u32 = 600;
const FENCE_TIMEOUT_S: u32 = 30;

fn habit_hook(habits: &Path, timeout_s: u32) -> String {
    let cmd = serde_json::to_string(&habits.display().to_string()).unwrap();
    format!("{{\"type\": \"command\", \"command\": {cmd}, \"timeout\": {timeout_s}}}")
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

/// The fence hook runs in the session's restricted environment, which holds neither root; they ride on its command line.
fn fence_command(fence: &Path, run: &Path, prod: Option<&Path>) -> String {
    let mut c = String::new();
    if !run.as_os_str().is_empty() {
        c.push_str(&format!("SPIRA_RUN={} ", sh_quote(run)));
    }
    if let Some(prod) = prod.filter(|p| !p.as_os_str().is_empty()) {
        c.push_str(&format!("SPIRA_PROD={} ", sh_quote(prod)));
    }
    c.push_str(&sh_quote(fence));
    c
}

fn statute_hook(home: &Path) -> PathBuf {
    home.join("hooks").join("statute-check-hook.sh")
}

/// The command of each fence a session's calls are judged by, whatever tool makes them.
pub fn fence_commands(
    home: &Path,
    run: &Path,
    prod: Option<&Path>,
    search: Option<(&Path, &Path)>,
    rules: Option<(&str, &str)>,
) -> Vec<String> {
    let fence = home.join("hooks").join("dwarf-fence.sh");
    let mut out = Vec::new();
    for p in [
        fence.clone(),
        home.join("hooks").join("dwarf-amend-block.sh"),
        statute_hook(home),
        home.join("script-running-guard.sh"),
    ] {
        if !is_executable(&p) {
            continue;
        }
        out.push(if p == fence {
            fence_command(&fence, run, prod)
        } else {
            p.display().to_string()
        });
    }
    let dwarf_bin = home.parent().unwrap_or(home).join("bin").join("dwarf");
    if is_executable(&dwarf_bin) {
        let dwarf = sh_quote(&dwarf_bin);
        let scope = search
            .map(|(run, work)| format!(" --run {} --worktree {}", sh_quote(run), sh_quote(work)))
            .unwrap_or_default();
        out.push(format!("{dwarf} search-fence{scope}"));
        if let Some((allow, deny)) = rules {
            let tree = search
                .map(|(_, work)| format!(" --worktree {}", sh_quote(work)))
                .unwrap_or_default();
            out.push(format!(
                "{dwarf} tools-fence --allow {} --deny {}{tree}",
                sh_quote(Path::new(allow)),
                sh_quote(Path::new(deny)),
            ));
        }
    }
    out
}

/// Turns off the skills the account syncs down and those the agent program ships.
const OWN_SKILLS_ONLY: &str = r#""disableBundledSkills": true, "syncClaudeAiSkills": false, "skillOverrides": {"plugin-authoring": "off"}"#;

/// `dwarf_settings`: the --settings JSON, spelled as python's json.dumps spells it.
pub fn dwarf_settings(
    home: &Path,
    run: &Path,
    prod: Option<&Path>,
    habits: bool,
    search: Option<(&Path, &Path)>,
    silence: Option<std::time::Duration>,
    rules: Option<(&str, &str)>,
) -> String {
    let command_hook = |command: &str, timeout_s: u32| {
        format!(
            "{{\"type\": \"command\", \"command\": {}, \"timeout\": {timeout_s}}}",
            serde_json::to_string(command).unwrap()
        )
    };
    let hook = |p: &Path| command_hook(&p.display().to_string(), 5);
    // Each fence refuses on its own deadline, which must end before the hook's.
    let fence_hook = |command: &str| command_hook(command, FENCE_TIMEOUT_S);
    let mail = home.join("hooks").join("dwarf-mail-deliver.sh");
    let post = [hook(&mail)];
    let habits_bin = home.parent().unwrap_or(home).join("bin").join("habits");
    let mut groups = vec![format!("{{\"hooks\": [{}]}}", post.join(", "))];
    let habits = habits && is_executable(&habits_bin);
    if habits {
        groups.push(format!(
            "{{\"matcher\": \"Edit|Write|MultiEdit\", \"hooks\": [{}]}}",
            habit_hook(&habits_bin, 10)
        ));
    }
    let mut hooks = format!("\"PostToolUse\": [{}]", groups.join(", "));
    if habits {
        hooks.push_str(&format!(
            ", \"Stop\": [{{\"hooks\": [{}]}}]",
            habit_hook(&habits_bin, HABITS_STOP_TIMEOUT_S)
        ));
    }
    let statutes = statute_hook(home);
    let dwarf_bin = home.parent().unwrap_or(home).join("bin").join("dwarf");
    let pre: Vec<String> = fence_commands(home, run, prod, search, rules)
        .iter()
        .map(|c| fence_hook(c))
        .collect();
    let bash_group = is_executable(&dwarf_bin).then(|| {
        format!(
            "{{\"matcher\": \"Bash\", \"hooks\": [{}]}}",
            command_hook(&format!("{} bash-stdin", sh_quote(&dwarf_bin)), 5)
        )
    });
    if is_executable(&statutes) {
        hooks.push_str(&format!(
            ", \"PostCompact\": [{{\"hooks\": [{}]}}]",
            fence_hook(&format!("{} --compacted", statutes.display()))
        ));
    }
    if !pre.is_empty() {
        let mut groups = vec![format!("{{\"hooks\": [{}]}}", pre.join(", "))];
        groups.extend(bash_group);
        hooks.push_str(&format!(", \"PreToolUse\": [{}]", groups.join(", ")));
    }
    // The prefix leaves the call's command text alone, so allow lists still match it. The client
    // splits it at the last " -" and quotes the program.
    let prefix = silence
        .filter(|_| is_executable(&dwarf_bin))
        .map(|s| {
            let line = format!(
                "{} {} {}",
                dwarf_bin.display(),
                crate::bound::FLAG,
                s.as_millis()
            );
            format!(
                ", \"CLAUDE_CODE_SHELL_PREFIX\": {}",
                serde_json::to_string(&line).unwrap()
            )
        })
        .unwrap_or_default();
    format!(
        "{{{OWN_SKILLS_ONLY}, \"hooks\": {{{hooks}}}, \"env\": {{\"BASH_DEFAULT_TIMEOUT_MS\": \"1800000\", \"BASH_MAX_TIMEOUT_MS\": \"3600000\", \"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS\": \"1\", \"ENABLE_CLAUDEAI_MCP_SERVERS\": \"false\"{prefix}}}}}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tvybufz)]
    #[test]
    fn the_session_hooks_name_no_bd_hook() {
        let rel = testkit::TempDir::new("dwarf-settings-nobd");
        let home = rel.path().join("spira");
        std::fs::create_dir_all(&home).unwrap();
        for n in ["bd-close-unacked-guard.sh", "bd-unacked-comment-deliver.sh"] {
            testkit::write_exe(home.join(n), "#!/bin/sh\n");
        }
        let json = dwarf_settings(&home, Path::new("r/run"), None, false, None, None, None);
        assert!(!json.contains("bd-close-unacked-guard.sh"), "{json}");
        assert!(!json.contains("bd-unacked-comment-deliver.sh"), "{json}");
    }

    #[test_id(tnm6ol4)]
    #[test]
    fn habits_group_only_when_the_rune_sets_it() {
        let rel = testkit::TempDir::new("dwarf-settings-habits");
        let home = rel.path().join("spira");
        let hb = rel.path().join("bin").join("habits");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(hb.parent().unwrap()).unwrap();
        testkit::write_exe(&hb, "#!/bin/sh\n");
        let off: serde_json::Value = serde_json::from_str(&dwarf_settings(
            &home,
            Path::new("r/run"),
            None,
            false,
            None,
            None,
            None,
        ))
        .unwrap();
        assert_eq!(off["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
        assert!(off["hooks"]["Stop"].is_null());
        let on: serde_json::Value = serde_json::from_str(&dwarf_settings(
            &home,
            Path::new("r/run"),
            None,
            true,
            None,
            None,
            None,
        ))
        .unwrap();
        let post = on["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(post.len(), 2);
        assert_eq!(post[1]["matcher"], "Edit|Write|MultiEdit");
        let abs = hb.display().to_string();
        assert_eq!(
            post[1]["hooks"][0]["command"],
            abs.as_str(),
            "the model's PATH holds no habits; a bare name never runs"
        );
        assert_eq!(on["hooks"]["Stop"][0]["hooks"][0]["command"], abs.as_str());
        assert_eq!(
            post[0], off["hooks"]["PostToolUse"][0],
            "the existing group is untouched"
        );
        std::fs::remove_file(&hb).unwrap();
        let gone: serde_json::Value = serde_json::from_str(&dwarf_settings(
            &home,
            Path::new("r/run"),
            None,
            true,
            None,
            None,
            None,
        ))
        .unwrap();
        assert!(
            gone["hooks"]["Stop"].is_null(),
            "no habits binary, no habits hooks"
        );
    }

    #[test_id(tlcqeap)]
    #[test]
    fn the_statute_hook_is_a_pre_tool_use_hook_once_the_release_ships_it() {
        let d = testkit::TempDir::new("dwarf-settings-statute");
        let pre = |d: &Path| -> Vec<String> {
            let v: serde_json::Value = serde_json::from_str(&dwarf_settings(
                d,
                Path::new("r/run"),
                None,
                false,
                None,
                None,
                None,
            ))
            .unwrap();
            v["hooks"]["PreToolUse"].as_array().map_or(vec![], |g| {
                g[0]["hooks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|h| h["command"].as_str().unwrap().to_string())
                    .collect()
            })
        };
        assert!(pre(&d).is_empty());
        std::fs::create_dir_all(d.join("hooks")).unwrap();
        let hook = d.join("hooks").join("statute-check-hook.sh");
        testkit::write_exe(&hook, "#!/bin/sh\n");
        assert_eq!(pre(&d), [hook.display().to_string()]);
        let json = dwarf_settings(&d, Path::new("r/run"), None, false, None, None, None);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            v["hooks"]["PostCompact"][0]["hooks"][0]["command"],
            format!("{} --compacted", hook.display())
        );
    }

    #[test_id(tqm7qpq)]
    #[test]
    fn the_fence_hook_carries_the_run_and_prod_roots_on_its_command_line() {
        let d = testkit::TempDir::new("dwarf-settings-fence");
        std::fs::create_dir_all(d.join("hooks")).unwrap();
        let fence = d.join("hooks").join("dwarf-fence.sh");
        testkit::write_exe(&fence, "#!/bin/sh\n");
        let cmd = |prod: Option<&Path>| -> String {
            let v: serde_json::Value = serde_json::from_str(&dwarf_settings(
                &d,
                Path::new("r/run"),
                prod,
                false,
                None,
                None,
                None,
            ))
            .unwrap();
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            cmd(Some(Path::new("r/prod"))),
            format!(
                "SPIRA_RUN='r/run' SPIRA_PROD='r/prod' '{}'",
                fence.display()
            )
        );
        assert_eq!(
            cmd(None),
            format!("SPIRA_RUN='r/run' '{}'", fence.display())
        );
        assert_eq!(
            fence_command(&fence, Path::new("a b/it's"), None),
            format!("SPIRA_RUN='a b/it'\\''s' '{}'", fence.display())
        );
    }

    #[test_id(touslkd)]
    #[test]

    fn the_fence_hook_needs_the_dwarf_binary_and_carries_the_search_scope_only_with_a_worktree() {
        let d = testkit::TempDir::new("dwarf-settings-search");
        let home = d.path().join("spira");
        std::fs::create_dir_all(&home).unwrap();
        let (run, wt) = (Path::new("r/run"), Path::new("r/run/worktree/sp-a"));
        let cmds = |s: Option<(&Path, &Path)>| -> Vec<String> {
            let v: serde_json::Value = serde_json::from_str(&dwarf_settings(
                &home,
                Path::new("r/run"),
                None,
                false,
                s,
                None,
                None,
            ))
            .unwrap();
            v["hooks"]["PreToolUse"].as_array().map_or(vec![], |g| {
                g[0]["hooks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|h| h["command"].as_str().unwrap().to_string())
                    .collect()
            })
        };
        assert!(cmds(Some((run, wt))).is_empty(), "no bin/dwarf, no entry");
        let bin = d.path().join("bin").join("dwarf");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        testkit::write_exe(&bin, "#!/bin/sh\n");
        let store_only = cmds(None);
        assert_eq!(store_only.len(), 1);
        assert!(
            store_only[0].contains("search-fence") && !store_only[0].contains("--run"),
            "{store_only:?}"
        );
        let on = cmds(Some((run, wt)));
        assert_eq!(on.len(), 1);
        assert!(
            on[0].contains("search-fence")
                && on[0].contains("--run 'r/run'")
                && on[0].contains("--worktree 'r/run/worktree/sp-a'"),
            "{on:?}"
        );
        assert!(on[0].starts_with(&format!("'{}'", bin.display())));
    }

    #[test_id(t1fc005)]
    #[test]
    fn each_fence_is_its_own_hook_command_with_a_timeout_past_its_deadline() {
        let d = testkit::TempDir::new("dwarf-settings-each");
        let home = d.path().join("spira");
        let fences = [
            "hooks/dwarf-fence.sh",
            "hooks/dwarf-amend-block.sh",
            "hooks/statute-check-hook.sh",
            "script-running-guard.sh",
        ];
        std::fs::create_dir_all(home.join("hooks")).unwrap();
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        for f in fences {
            testkit::write_exe(home.join(f), "#!/bin/sh\n");
        }
        testkit::write_exe(d.path().join("bin").join("dwarf"), "#!/bin/sh\n");
        let v: serde_json::Value = serde_json::from_str(&dwarf_settings(
            &home,
            Path::new("r/run"),
            None,
            false,
            None,
            None,
            Some(("Read", "")),
        ))
        .unwrap();
        let hooks = v["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        let names = fences.into_iter().chain(["search-fence", "tools-fence"]);
        assert_eq!(hooks.len(), 6);
        for name in names {
            let of: Vec<_> = hooks
                .iter()
                .filter(|h| h["command"].as_str().unwrap().contains(name))
                .collect();
            assert_eq!(of.len(), 1, "{name}: {hooks:?}");
            assert_eq!(of[0]["timeout"], FENCE_TIMEOUT_S, "{name}");
        }
    }

    #[test_id(tsw9q7s)]
    #[test]
    fn a_bash_matched_group_runs_the_bash_stdin_hook_once_the_dwarf_binary_is_executable() {
        let d = testkit::TempDir::new("dwarf-settings-bash-stdin");
        let home = d.path().join("spira");
        std::fs::create_dir_all(&home).unwrap();
        let bin = d.path().join("bin").join("dwarf");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        testkit::write_exe(&bin, "#!/bin/sh\n");
        let v: serde_json::Value = serde_json::from_str(&dwarf_settings(
            &home,
            Path::new("r/run"),
            None,
            false,
            None,
            None,
            None,
        ))
        .unwrap();
        let groups = v["hooks"]["PreToolUse"].as_array().unwrap();
        let bash = groups
            .iter()
            .find(|g| g["matcher"] == "Bash")
            .unwrap_or_else(|| panic!("no Bash group: {groups:?}"));
        assert_eq!(
            bash["hooks"][0]["command"],
            format!("'{}' bash-stdin", bin.display()).as_str()
        );
    }
}
