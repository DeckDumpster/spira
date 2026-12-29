//! The data this pass handles (DESIGN.md §3), as typed values with their on-disk and
//! on-the-wire formats.

use gate::{BASE_LINE, STARTED_LINE};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A repository's land mode as lib.sh `repo_land` reports it (`queue.forge` → `queue`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LandMode {
    Push,
    Pr,
    Hold,
    Queue,
    QueueLocal,
    /// A value repo_land passed through that is none of the above: walked like push (the
    /// shell's `*)` arm), never refreshed.
    Other(String),
}

impl LandMode {
    pub fn parse(s: &str) -> LandMode {
        match s {
            "" | "push" => LandMode::Push,
            "pr" => LandMode::Pr,
            "hold" => LandMode::Hold,
            "queue" | "queue.forge" => LandMode::Queue,
            "queue.local" => LandMode::QueueLocal,
            o => LandMode::Other(o.to_string()),
        }
    }
    /// Whether the pass runs `skew refresh` on this repository's checkout.
    pub fn refreshed(&self) -> bool {
        matches!(self, LandMode::Push | LandMode::Queue)
    }
    /// `repo_land_queued`.
    pub fn queued(&self) -> bool {
        matches!(self, LandMode::Queue | LandMode::QueueLocal)
    }
    pub fn as_str(&self) -> &str {
        match self {
            LandMode::Push => "push",
            LandMode::Pr => "pr",
            LandMode::Hold => "hold",
            LandMode::Queue => "queue",
            LandMode::QueueLocal => "queue.local",
            LandMode::Other(s) => s,
        }
    }
}

/// One repository, resolved by lib.sh (context seam S1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRow {
    pub name: String,
    /// Empty when `repo_root` has no entry for the name.
    pub path: PathBuf,
    pub mode: LandMode,
    pub landref: Option<String>,
    pub base_fq: Option<String>,
    pub base_remote: Option<String>,
    pub base_branch: String,
    pub forge_ref: Option<String>,
    /// The repository's configured gate command; empty when it has none.
    #[serde(default)]
    pub gate_column: String,
}

/// conf.sh's settings, as the context seam exports them (DESIGN.md §2.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub home: PathBuf,
    pub run: PathBuf,
    pub repo: PathBuf,
    pub bd_timeout: u64,
    pub home_repo: String,
    pub land_maxsec: i64,
    pub gate_reserve: i64,
    pub gate_timeout: i64,
    pub gate_lock_wait: Option<String>,
    /// `SPIRA_CERTIFY_PAR`: how many certification gates the queued walk runs at once
    /// (DESIGN.md §8 D14). 1 is the serial walk.
    pub certify_par: usize,
    /// `SPIRA_GATE_WORKER`: queued repositories enqueue their certification gate for
    /// `gate-worker` instead of running it inside the pass.
    pub gate_worker: bool,
    pub verdict_ttl: u64,
    pub verdicts: PathBuf,
    pub deferral_escalate_at: u32,
    pub cutover_label: String,
    pub submitted_label: String,
    pub rebase_escalate_at: u32,
    pub git_name: String,
    pub git_email: String,
    pub queue_bin: Option<PathBuf>,
    pub queue_dir: PathBuf,
    pub lc_bin: Option<PathBuf>,
    pub halt_grace: u64,
    /// conf.sh's PATH (`SPIRA_PATH` prepended to the box's tail) — what every command
    /// landing.sh ran was looked up in. `halt` runs podman and testenv under it.
    pub path: Option<String>,
    pub bdjson_fixture: Option<PathBuf>,
    /// `SPIRA_PR_REFRESH_MAX` (default 5): how many times the pr pass rebases and re-pushes
    /// an open pull request before escalating (sp-t4y60, `needs_refresh`).
    pub pr_refresh_max: u32,
    /// `SPIRA_BATCHER_ENABLE` is not `0`: the operator cuts local rounds by hand.
    pub batcher_enable: bool,
    /// `SPIRA_BATCHER_FORGE_ENABLE` is not `0`: the forge switch, which alone holds the pr walk.
    pub batcher_forge_enable: bool,
    /// The config document conf.sh resolved (`SPIRA_TOML_FILE`).
    pub toml: Option<PathBuf>,
    /// `SPIRA_NOVERDICT_MAX` (default 3): consecutive same-reason NO_VERDICTs before
    /// `spira_land_noverdict` escalates.
    pub noverdict_max: u32,
    /// `SPIRA_NOVERDICT_CLASS_WINDOW` (default 86400s): a harness-fault class's count
    /// resets after this long since it last escalated.
    pub noverdict_class_window: i64,
    /// `SPIRA_GATE_BACKOFF` (default 300s): after the host could not give a gate room, the
    /// same tip is not queued again for this long.
    pub gate_backoff: i64,
    /// `SPIRA_MENDER_DEADLINE_SECS`: how long a mender has to judge a gate's death.
    pub mender_deadline: i64,
    /// `SPIRA_MENDER_LABEL` and `SPIRA_SCOPE_LABEL`: the labels that call a mender to the bead.
    pub mender_label: String,
    pub scope_label: String,
    /// `SPIRA_UNROUNDED_NOVERDICT_GRACE_SECS` (default 3600s): a SUBMITTED bead in no round is
    /// not escalated for a missing per-bead gate until the batcher has passed it over this long.
    pub unrounded_grace: i64,
    /// `SPIRA_REBASE_DECOMPOSE_FILES` (default 4): a rebase-loop branch touching this many
    /// files or more gets "split it" advice instead of "rebase it again".
    pub rebase_decompose_files: u32,
    /// `SPIRA_REBASE_GENERATED_FILES`: space-separated path substrings `spira_is_generated_file`
    /// matches (law-regenerate-derived-summaries).
    pub rebase_generated_files: String,
    /// Whether the repository map conf.sh resolved is a readable file. False means it was
    /// never configured and no fallback found one either — an empty `repos` list then means
    /// nothing could be seen, not that nothing needs landing (law-absence-needs-a-positive-
    /// control). The pr pass refuses to run rather than treat that as a quiet empty queue;
    /// only it consults this, because the gated pass always has the home repository.
    pub repo_map_ok: bool,
    /// `SPIRA_QUEUE_TEXT_ONLY`, split: the paths a queue.forge tip may change and be certified by lint.
    pub text_only: Vec<String>,
    /// `SPIRA_TEST_REVIEW_ARMED`: a submitted tip that adds or changes a test is read by the test code reviewer beside its gate.
    pub test_review_armed: bool,
    /// `SPIRA_GATE_JUDGE_DEADLINE_SECS`: how long the gate judge has to rule on a refutation.
    pub gate_judge_deadline_secs: u64,
}

impl Settings {
    /// Defaults for tests: everything under one run directory.
    pub fn for_run(run: PathBuf) -> Settings {
        Settings {
            home: run.join("home"),
            repo: run.join("repo"),
            bd_timeout: 180,
            home_repo: "spira".into(),
            land_maxsec: 0,
            gate_reserve: 2700,
            gate_timeout: 2700,
            gate_lock_wait: None,
            certify_par: 1,
            gate_worker: false,
            verdict_ttl: 86_400,
            verdicts: run.join("verdicts"),
            deferral_escalate_at: 5,
            cutover_label: "cutover-round".into(),
            submitted_label: "spira-submitted".into(),
            rebase_escalate_at: 3,
            git_name: "spira".into(),
            git_email: "spira@spira.invalid".into(),
            queue_bin: None,
            queue_dir: run.join("queue"),
            lc_bin: None,
            halt_grace: 30,
            path: None,
            bdjson_fixture: None,
            pr_refresh_max: 5,
            batcher_enable: true,
            batcher_forge_enable: true,
            toml: None,
            noverdict_max: 3,
            noverdict_class_window: 86_400,
            gate_backoff: 300,
            mender_deadline: 300,
            mender_label: "mender-failure".into(),
            scope_label: String::new(),
            unrounded_grace: 3600,
            rebase_decompose_files: 4,
            rebase_generated_files: String::new(),
            repo_map_ok: true,
            text_only: Vec::new(),
            test_review_armed: false,
            gate_judge_deadline_secs: 600,
            run,
        }
    }
}

/// One bead from the bulk scan (`bd show --json`), read the way landing.sh's scan read it.
/// A gate FAIL at `tip` judged under the deny list `deny`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgedRed {
    pub tip: String,
    pub deny: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadRow {
    pub id: String,
    /// The bead's lifecycle state, from spira-lc — `-` when the machine holds no row for it.
    /// bd's status and the retired submitted label are never read for it (sp-mve9i, design
    /// bead-lifecycle-state-machine §3.4: bd holds content, spira-lc holds state).
    #[serde(default = "no_state")]
    pub state: String,
    pub repo: String,
    pub labels: Vec<String>,
    pub superseded: bool,
    pub closed_at: String,
    pub priority: i64,
    pub external_ref: Option<String>,
    /// The bead's title — `land_pr`'s PR title (`"<id>: <title>"`, `"Spira"` when empty).
    pub title: String,
    /// The bead's notes, one entry per note (family R, sp-81t4d —
    /// `bead_cited_commit_on_base`'s own scan). `#[serde(default)]`: a fixture or an older
    /// snapshot with no `notes` key deserializes to an empty list, not a parse error.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Express, from the lifecycle row — never a bd label.
    #[serde(default)]
    pub express: bool,
    /// The lifecycle row's holds; any kind but manual stops its gate.
    #[serde(default)]
    pub holds: Vec<String>,
    /// Set for an item whose tips wait on an issue-match verdict.
    #[serde(default)]
    pub issue_match: Option<lifecycle::bead::IssueMatch>,
    /// The lifecycle row's reason: a timed `wait` hold's `snooze-until:<epoch>` lives here.
    #[serde(default)]
    pub reason: Option<String>,
    /// The gate red that left a REWORK row there, when a deny list shaped it.
    #[serde(default)]
    pub red: Option<JudgedRed>,
}

fn no_state() -> String {
    "-".into()
}

/// Whether a lifecycle state means the builder has handed the bead on — SUBMITTED onward —
/// which is what bd `closed` (or the submitted label) meant to every landing decision.
pub fn handed_on(state: &str) -> bool {
    state != "-" && spira_store::lc_state::past_builder(state)
}

/// `bd show`'s `notes` field, normalized to one string per note: a plain string splits on
/// `\n` (blank lines dropped), a list takes each element's `text` (an object) or itself (a
/// string), anything else is empty — the same shape `ask::bead_context`'s own inline match
/// uses, kept here as its own small duplicate rather than widening that function's
/// signature for one more caller.
fn normalize_notes(v: Option<&serde_json::Value>) -> Vec<String> {
    match v {
        Some(serde_json::Value::String(s)) => s
            .split('\n')
            .filter(|n| !n.trim().is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .map(|n| match n {
                serde_json::Value::Object(m) => m
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                    .to_string(),
                serde_json::Value::String(s) => s.clone(),
                x => x.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl BeadRow {
    /// Parse one element of `bd show --json`: bd's content only. `None` when it carries no
    /// id. The state is `-` until the store's reader joins the lifecycle row onto it.
    pub fn from_json(v: &serde_json::Value, home_repo: &str) -> Option<BeadRow> {
        let id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            return None;
        }
        let labels: Vec<String> = v
            .get("labels")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let repo = labels
            .iter()
            .find_map(|l| l.strip_prefix("repo:").map(String::from))
            .unwrap_or_else(|| home_repo.to_string());
        // `bd show` names the field dependency_type, `bd list` names it type: accept either.
        let superseded = v
            .get("dependencies")
            .and_then(|x| x.as_array())
            .map(|deps| {
                deps.iter().any(|d| {
                    d.get("dependency_type")
                        .or_else(|| d.get("type"))
                        .and_then(|t| t.as_str())
                        == Some("supersedes")
                })
            })
            .unwrap_or(false);
        let closed_at = v
            .get("closed_at")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("9999-99-99")
            .to_string();
        let priority = v.get("priority").and_then(|x| x.as_i64()).unwrap_or(9999);
        let external_ref = v
            .get("external_ref")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty() && *s != "-")
            .map(String::from);
        let title = v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let notes = normalize_notes(v.get("notes"));
        Some(BeadRow {
            id,
            state: no_state(),
            repo,
            labels,
            superseded,
            closed_at,
            priority,
            external_ref,
            title,
            notes,
            express: false,
            holds: Vec::new(),
            issue_match: None,
            reason: None,
            red: None,
        })
    }

    /// The builder has handed this bead on (its lifecycle row is SUBMITTED onward).
    pub fn handed_on(&self) -> bool {
        handed_on(&self.state)
    }

    pub fn has_label(&self, l: &str) -> bool {
        !l.is_empty() && self.labels.iter().any(|x| x == l)
    }
}

/// The gate's four outcomes (conf.sh).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateOutcome {
    Pass,
    Fail,
    BaseFail,
    NoVerdict,
}

pub const GATE_NOVERDICT: i32 = 75;
/// The reason a branch's gate died at its cap on both of its runs.
pub const DIED_TWICE: &str = "died-twice";
pub const GATE_BASEFAIL: i32 = 76;
/// Must equal `spira_claim::events::BASE_RED_CAUSE`, which classifies it as uncharged.
pub const BASE_RED_CAUSE: &str = "gate-base-red";

impl GateOutcome {
    /// `spira_gate_outcome`.
    pub fn of(rc: i32) -> GateOutcome {
        match rc {
            0 => GateOutcome::Pass,
            GATE_NOVERDICT => GateOutcome::NoVerdict,
            GATE_BASEFAIL => GateOutcome::BaseFail,
            _ => GateOutcome::Fail,
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            GateOutcome::Pass => "PASS",
            GateOutcome::Fail => "FAIL",
            GateOutcome::BaseFail => "BASE_FAIL",
            GateOutcome::NoVerdict => "NO_VERDICT",
        }
    }
    /// `spira_gate_blames_branch`: the one outcome that may reopen and charge.
    pub fn blames_branch(self) -> bool {
        self == GateOutcome::Fail
    }
}

/// One gate run: its status, its whole transcript (stdout and stderr together), and the
/// two fields read from the gate's own machine line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRun {
    pub rc: i32,
    pub outcome: GateOutcome,
    pub out: String,
    /// `gate: VERDICT=X reason=R …` — the last one; None when the gate printed none.
    pub reason: Option<String>,
    /// `… suite=S …` — the last one; "-" when none.
    pub suite: String,
    /// `… ran=W` — what the trial judged by (`testenv:<tiers>`, `gate.steps`, `column`, `syntax`); `-` when none, and for a done file written before the gate printed it.
    #[serde(default = "dash")]
    pub ran: String,
    /// The last `gate: STARTED=S` line: when the run that judged it started, epoch seconds; 0 when it did not say.
    #[serde(default)]
    pub started: u64,
}

fn dash() -> String {
    "-".into()
}

impl GateRun {
    pub fn parse(rc: i32, out: String) -> GateRun {
        let mut reason = None;
        let mut suite = None;
        let mut ran = None;
        for line in out.split('\n') {
            if let Some(rest) = line.strip_prefix("gate: VERDICT=") {
                // reason: VERDICT=[A-Z_]* immediately followed by " reason=".
                let word_end = rest
                    .find(|c: char| !(c.is_ascii_uppercase() || c == '_'))
                    .unwrap_or(rest.len());
                if let Some(r) = rest[word_end..].strip_prefix(" reason=") {
                    let v: String = r.chars().take_while(|c| *c != ' ').collect();
                    reason = Some(v);
                }
                // suite: the last " suite=" on the line (sed's greedy .*).
                if let Some(i) = rest.rfind(" suite=") {
                    let v: String = rest[i + 7..].chars().take_while(|c| *c != ' ').collect();
                    suite = Some(v);
                }
                if let Some(i) = rest.rfind(" ran=") {
                    ran = Some(
                        rest[i + 5..]
                            .chars()
                            .take_while(|c| *c != ' ')
                            .collect::<String>(),
                    );
                }
            }
        }
        let suite = suite
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        let mut outcome = GateOutcome::of(rc);
        if outcome == GateOutcome::Fail && reason.as_deref() == Some("over-cap") {
            outcome = GateOutcome::NoVerdict;
        }
        let started = out
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(STARTED_LINE))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        GateRun {
            rc,
            outcome,
            out,
            reason,
            suite,
            ran: ran.filter(|r| !r.is_empty()).unwrap_or_else(dash),
            started,
        }
    }
    /// The landing-ref commit the gate merged the branch onto: the last `gate: BASE=<commit>` line.
    pub fn merged_onto(&self) -> Option<&str> {
        self.out
            .lines()
            .filter_map(|l| l.strip_prefix(BASE_LINE))
            .map(str::trim)
            .rfind(|c| !c.is_empty())
    }
    /// The gate ended at its cap or was killed before any verdict: a host fault, not the branch's.
    pub fn cap_death(&self) -> bool {
        self.outcome == GateOutcome::NoVerdict
            && matches!(self.reason.as_deref(), Some("died" | "over-cap"))
    }
    /// A FAIL that names no reason and printed nothing: the gate was never heard from, so no
    /// verdict was reached.
    pub fn unjudged(&self) -> bool {
        self.outcome == GateOutcome::Fail
            && self.reason.as_deref().unwrap_or("").is_empty()
            && self.out.trim().is_empty()
    }
    /// The step a red gate failed at and that step's last output line: the verdict's `suite`
    /// (else the first red `gate-step`), and the last line the gate printed that is not its own
    /// bookkeeping. Either is empty when the output does not say.
    pub fn red_at(&self) -> (String, String) {
        spira_config::red_at::red_at(&self.suite, &self.out)
    }
    /// The deny list the gate said it judged under; empty when it resolved none.
    pub fn deny_judged(&self) -> &str {
        self.out
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(spira_config::unit_tier::JUDGED_LINE))
            .unwrap_or("")
            .trim()
    }
    pub fn reason_or(&self, dflt: &str) -> String {
        self.reason
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| dflt.to_string())
    }
}

/// The cause a red gate records. A branch that no longer merges onto a moved base was not
/// judged, so it must not read as a red that charges an attempt.
pub fn red_cause(judged: &str, reason: &str) -> String {
    if reason.starts_with("no-rebase") {
        "no-rebase".into()
    } else {
        judged.into()
    }
}

#[cfg(test)]
mod red_cause_tests {
    use super::red_cause;

    #[test_id(tbcsk47)]
    #[test]
    fn a_no_rebase_red_is_not_a_judged_cause() {
        assert_eq!(red_cause("cert-gate-red", "no-rebase"), "no-rebase");
        assert_eq!(red_cause("gate-red", "no-rebase"), "no-rebase");
        assert_eq!(red_cause("gate-red", "suites-failed"), "gate-red");
    }
}

/// `landing.status`, rewritten on every exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusFile {
    pub at: u64,
    pub rc: i32,
    pub branches: u64,
    pub moved: u64,
}

impl StatusFile {
    pub fn render(&self) -> String {
        format!(
            "SP_LAND_AT={}\nSP_LAND_RC={}\nSP_LAND_BRANCHES={}\nSP_LAND_MOVED={}\n",
            self.at, self.rc, self.branches, self.moved
        )
    }
}

/// `landing.run`: what a running pass is doing, for `halt`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub pid: String,
    pub started: String,
    pub repo: String,
    pub branch: String,
    pub phase: String,
}

impl RunRecord {
    pub fn parse(text: &str) -> RunRecord {
        let mut r = RunRecord::default();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k {
                    "pid" => r.pid = v.into(),
                    "started" => r.started = v.into(),
                    "repo" => r.repo = v.into(),
                    "branch" => r.branch = v.into(),
                    "phase" => r.phase = v.into(),
                    _ => {}
                }
            }
        }
        r
    }
    pub fn render(&self) -> String {
        let mut s = format!("pid={}\nstarted={}\n", self.pid, self.started);
        if !self.repo.is_empty() {
            s.push_str(&format!("repo={}\n", self.repo));
        }
        if !self.branch.is_empty() {
            s.push_str(&format!("branch={}\n", self.branch));
        }
        if !self.phase.is_empty() {
            s.push_str(&format!("phase={}\n", self.phase));
        }
        s
    }
}

/// One incident the pass files in-process: the intake sets its labels, never the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentFiling {
    /// Whether the pass can see this condition end: the detector that closes it, or no clear.
    pub clear: spira_store::incident::Clear,
    pub cause: String,
    pub repo: String,
    pub reference: String,
    pub title: String,
    pub body: String,
}

/// What `rebase_branch` reports through its globals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebase {
    pub ok: bool,
    /// conflict | rebase-refused | no-base | no-branch | no-worktree (empty on success).
    pub failure: String,
    pub conflicts: String,
    pub refused_reason: String,
}

/// What `recut_onto` reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recut {
    pub ok: bool,
    pub applied: u32,
    pub conflicts: String,
}

#[cfg(test)]
mod gate_run_tests {
    use super::*;

    #[test_id(tx7frax)]
    #[test]
    fn the_hard_cap_kill_is_no_verdict_not_red() {
        let g = GateRun::parse(
            1,
            "gate: VERDICT=FAIL reason=over-cap branch=b repo=r suite=- (killed)\n".into(),
        );
        assert_eq!(g.outcome, GateOutcome::NoVerdict);
        assert!(!g.outcome.blames_branch());
        assert_eq!(g.reason_or("x"), "over-cap");
    }

    #[test_id(t2vbao7)]
    #[test]
    fn a_red_fence_is_named_with_the_line_it_printed() {
        let msg = "gate fixture-config: spira/testlib/complete.toml does not resolve against the landing ref";
        let out = format!("{msg}\ngate-step RED rc=1 :: fixture-config\ngate: VERDICT=FAIL reason=branch-red branch=b repo=r suite=fixture-config\n");
        assert_eq!(
            GateRun::parse(1, out).red_at(),
            ("fixture-config".to_string(), msg.to_string())
        );
        let unnamed = "boom\ngate-step RED rc=1 :: spira-lint\ngate: VERDICT=FAIL reason=branch-red branch=b repo=r suite=-\n";
        assert_eq!(
            GateRun::parse(1, unnamed.into()).red_at(),
            ("spira-lint".to_string(), "boom".to_string())
        );
    }

    #[test_id(twz9rzj)]
    #[test]
    fn a_branch_red_stays_red() {
        let g = GateRun::parse(
            1,
            "gate: VERDICT=FAIL reason=branch-red branch=b repo=r suite=s\n".into(),
        );
        assert_eq!(g.outcome, GateOutcome::Fail);
    }
}

#[cfg(test)]
mod ran_tests {
    use super::GateRun;

    #[test_id(tfzq719)]
    #[test]
    fn the_verdict_line_names_what_the_gate_ran() {
        let g = GateRun::parse(0, "noise\ngate: VERDICT=PASS reason=pass branch=spira/x repo=margin suite=- ran=testenv:gate,ci\n".into());
        assert_eq!(g.ran, "testenv:gate,ci");
        assert_eq!(
            GateRun::parse(
                0,
                "gate: VERDICT=PASS reason=pass branch=b repo=r suite=-".into()
            )
            .ran,
            "-"
        );
    }

    #[test_id(tgrntk2)]
    #[test]
    fn a_done_file_written_before_ran_existed_still_reads() {
        let g = GateRun::parse(
            0,
            "gate: VERDICT=PASS reason=pass branch=b repo=r suite=- ran=column".into(),
        );
        let mut v = serde_json::to_value(&g).unwrap();
        v.as_object_mut().unwrap().remove("ran");
        let back: GateRun = serde_json::from_value(v).unwrap();
        assert_eq!(back.ran, "-");
    }
}
