//! What `watch.skew` decides: whether to ask the operator about a release that trails the landed
//! base, and when. Each wake asks the observe for the snapshot (the release in force, git, the
//! release tool's verdicts and the queue lock); on its answer skew's own check runs over that
//! snapshot, a question goes out once for each condition and a declined refresh is timed from its
//! first pass. The core is skew's, one copy, in [`skew_core`] over the [`ports::World`] seam.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};

use ports::{StatusRow, World};

pub mod ports;
pub mod release_tag;
pub mod skew_core;

#[cfg(test)]
mod tests;

pub const NAME: &str = "watch.skew";
pub const STREAM: &str = "watch.skew";
pub const TICK: &str = "watch.skew.tick";
pub const STATE: &str = "watch.skew.state";
pub const OBSERVE: &str = "watch.skew.observe";
pub const ESCALATE: &str = "watch.skew.escalate";
pub const LOG: &str = "watch.skew.log";
pub const REFRESH: &str = "watch.skew.refresh";
pub const EFFECTS: &[&str] = &[OBSERVE, ESCALATE, LOG, REFRESH];
pub const KEYS: &[&str] = &[
    "SPIRA_RELEASES",
    "SPIRA_RELEASE_REPO",
    "SPIRA_GH_INTAKE_REPO",
    "SPIRA_GH",
    "SPIRA_RUN",
    "SPIRA_QUEUE_DIR",
    "SPIRA_HOME_REPO_SHIPS_RELEASE",
];
/// Every ref of any repository.
pub const ALL_REF_TOPICS: &str = "ref/#";
/// The decline streak counts a pass for each of these since the decline began.
pub const CADENCE_MS: u64 = 3_600_000;
const OBSERVE_DEADLINE_MS: u64 = 60_000;
/// The decline streak alarms at this many passes, then every `DECLINE_EVERY` after.
pub const DECLINE_ALARM: u32 = 3;
pub const DECLINE_EVERY: u32 = 180;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub releases: String,
    pub release_repo: String,
    pub gh_intake_repo: String,
    pub gh: String,
    pub run: String,
    pub queue_dir: String,
    pub ships_release: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Local,
    Release,
    Checkout,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verify {
    pub ok: bool,
    pub out: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The home repo's checkout, which the decline-streak log line names.
    pub repo: String,
    pub mode: Mode,
    pub activated: Option<String>,
    pub manifest_commit: Option<String>,
    pub base: Option<String>,
    pub tip: Option<String>,
    pub hotfix_line: Option<String>,
    pub verify: Verify,
    pub queue_lock_held: bool,
    pub tags: Vec<String>,
    pub tag_sidecar: Option<String>,
    pub decline_streak: u32,
    pub stamps: BTreeMap<String, String>,
    /// How many commits `tip` is ahead of the running commit, when it descends from it; `None`
    /// when it does not (or nothing is running behind it).
    #[serde(default)]
    pub behind: Option<u64>,
    /// Each release tag's commit, for the MANIFEST-MISMATCH check in release mode.
    #[serde(default)]
    pub tag_commits: BTreeMap<String, String>,
    /// The checkout's own commit: what a Home repository that ships no release is judged by.
    #[serde(default)]
    pub head: Option<String>,
}

/// `{ escalated: {cksum(key)→condition}, declined: {repo→n} }`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub escalated: BTreeMap<String, String>,
    pub declined: BTreeMap<String, u32>,
    /// When the standing decline began, ms: the streak counts the cadences since.
    pub declined_since: Option<u64>,
}

/// The name the snapshot world gives the home repo; the snapshot is of that repo alone.
const HOME: &str = "home";
const ESCALATED: &str = "skew.escalated-";
const DECLINED: &str = "skew.refresh-declined-";
const WRITE_DEADLINE_MS: u64 = 5_000;
const ESCALATE_DEADLINE_MS: u64 = 30_000;
const REFRESH_DEADLINE_MS: u64 = 300_000;

/// The operator question `escalate` asks, as `watch.skew.escalate` carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub from: String,
    pub subject: String,
    pub body: String,
    pub default: String,
}

/// skew's `World` answered from one snapshot and the carry: every read the check and the refresh
/// judgement make comes from the snapshot, every stamp from the carry, and the two writes they
/// can make (the operator question and the refresh alarm line) are collected as acts.
struct SnapWorld<'a> {
    snap: &'a Snapshot,
    cfg: &'a Config,
    carry: std::cell::RefCell<Carry>,
    acts: std::cell::RefCell<Vec<Request>>,
}

impl SnapWorld<'_> {
    fn releases(&self) -> PathBuf {
        PathBuf::from(&self.cfg.releases)
    }

    fn running(&self) -> Option<&String> {
        self.snap.manifest_commit.as_ref()
    }

    fn act(&self, name: &str, key: String, input: String, deadline_ms: u64) {
        self.acts
            .borrow_mut()
            .push(Request {
                name: name.into(),
                key,
                input,
                deadline_ms,
            });
    }
}

impl World for SnapWorld<'_> {
    fn repo_names(&self) -> Vec<String> {
        vec![HOME.into()]
    }
    fn repo_root(&self, name: &str) -> Option<PathBuf> {
        (name == HOME).then(|| PathBuf::from(&self.snap.repo))
    }
    fn repo_field(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn same_repo(&self, a: &Path, b: &Path) -> bool {
        a == b
    }
    fn repo_store(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }
    fn home_repo(&self) -> String {
        HOME.into()
    }
    fn landref(&self, _: &Path) -> Option<String> {
        self.snap.base.clone()
    }
    fn repo_land(&self, _: &str) -> String {
        match self.snap.mode {
            Mode::Local => "queue.local".into(),
            Mode::Release | Mode::Checkout => "queue".into(),
        }
    }
    fn ref_remote(&self, _: &str, _: &Path) -> Option<String> {
        None
    }
    fn ref_branch(&self, base: &str) -> String {
        base.rsplit('/').next().unwrap_or(base).into()
    }
    fn is_git_repo(&self, p: &Path) -> bool {
        p == Path::new(&self.snap.repo) && self.snap.tip.is_some()
    }
    fn harness_in_ref(&self, _: &Path, _: &str) -> Vec<String> {
        vec![]
    }
    fn changed_files(&self, _: &Path, _: &str, _: &str) -> Vec<String> {
        vec![]
    }
    fn tags_matching(&self, _: &Path, _: &str) -> Vec<String> {
        vec![]
    }
    fn local_tag_sidecars(&self, _: &Path) -> Vec<String> {
        self.snap.tags.clone()
    }
    fn rev_parse(&self, _: &Path, rev: &str, _: bool) -> Option<String> {
        if Some(rev) == self.snap.base.as_deref() {
            return self.snap.tip.clone();
        }
        if rev == "HEAD" {
            return self.running().cloned();
        }
        let tag = rev.strip_suffix("^{commit}").unwrap_or(rev);
        self.snap.tag_commits.get(tag).cloned()
    }
    fn rev_parse_short(&self, repo: &Path, rev: &str) -> Option<String> {
        self.rev_parse(repo, rev, false)
            .map(|s| s.chars().take(7).collect())
    }
    fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> bool {
        self.snap.behind.is_some()
    }
    fn rev_list_count(&self, _: &Path, _: &str) -> Option<u64> {
        self.snap.behind
    }
    fn current_branch(&self, _: &Path) -> String {
        String::new()
    }
    fn dirty_tracked(&self, _: &Path) -> String {
        String::new()
    }
    fn stash_push(&self, _: &Path, _: &str) -> Result<(), String> {
        Err("the snapshot world writes nothing".into())
    }
    fn restore_deleted(&self, _: &Path) -> Result<(), String> {
        Err("the snapshot world writes nothing".into())
    }
    fn fetch(&self, _: &Path, _: &str) -> bool {
        true
    }
    fn diff_status(&self, _: &Path, _: &str) -> Vec<StatusRow> {
        vec![]
    }
    fn show_file(&self, _: &Path, _: &str, _: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_mode(&self, _: &Path, _: &str, _: &str) -> Option<String> {
        None
    }
    fn reset_mixed(&self, _: &Path, _: &str) -> bool {
        false
    }
    fn merge_ff_only(&self, _: &Path, _: &str) -> bool {
        false
    }
    fn release_verify_no_pre_activate(&self, _: &str, _: Option<&Path>) -> (bool, String) {
        (self.snap.verify.ok, self.snap.verify.out.clone())
    }
    fn release_status(&self) -> String {
        self.snap.hotfix_line.clone().unwrap_or_default()
    }
    fn release_build_verify_activate(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: &Path,
    ) -> Result<(), String> {
        Err("the snapshot world writes nothing".into())
    }
    fn overrides_apply(&self, _: &Path) {}
    fn gh_release_list(&self, _: &str) -> Result<String, String> {
        Err("the snapshot carries the release tags".into())
    }
    fn mail_send_question(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Err("the snapshot world asks only under a condition key".into())
    }
    fn mail_send_condition_question(
        &self,
        condition_key: &str,
        subject: &str,
        body: &str,
        default_action: &str,
    ) -> Result<(), String> {
        let q = Question {
            from: FROM.into(),
            subject: subject.into(),
            body: body.into(),
            default: default_action.into(),
        };
        self.act(
            ESCALATE,
            format!("watch.skew:{:016x}", conditions::fnv1a(condition_key)),
            serde_json::to_string(&q).unwrap_or_default(),
            ESCALATE_DEADLINE_MS,
        );
        Ok(())
    }
    fn now_stamp(&self) -> String {
        String::new()
    }
    fn env(&self, k: &str) -> Result<Option<String>, String> {
        Ok(match k {
            "SPIRA_RELEASES" => Some(self.cfg.releases.clone()),
            "SPIRA_RELEASE_REPO" => Some(self.cfg.release_repo.clone()),
            "SPIRA_GH_INTAKE_REPO" => Some(self.cfg.gh_intake_repo.clone()),
            "SPIRA_GH" => Some(self.cfg.gh.clone()),
            "SPIRA_RUN" => Some(self.cfg.run.clone()),
            "SPIRA_QUEUE_DIR" => Some(self.cfg.queue_dir.clone()),
            skew_core::SHIPS_RELEASE_KEY => Some(u8::from(self.cfg.ships_release).to_string()),
            "SPIRA_REPO" => Some(self.snap.repo.clone()),
            _ => None,
        })
    }
    fn is_symlink(&self, p: &Path) -> bool {
        p == self.releases().join("current")
            && self.snap.activated.is_some()
            && self.snap.mode != Mode::Checkout
    }
    fn readlink(&self, p: &Path) -> Option<String> {
        (p == self.releases().join("current"))
            .then(|| self.snap.activated.clone())
            .flatten()
    }
    fn exists(&self, _: &Path) -> bool {
        true
    }
    fn read_to_string(&self, p: &Path) -> Option<String> {
        let name = self.snap.activated.as_deref()?;
        if p == self.releases().join(name).join("MANIFEST") {
            return self
                .snap
                .manifest_commit
                .as_ref()
                .map(|c| format!("commit {c}\n"));
        }
        if p == self.releases().join(".tags").join(name) {
            return self.snap.tag_sidecar.clone();
        }
        None
    }
    fn write_staged(&self, _: &Path, _: &[u8], _: bool) -> Result<(), String> {
        Err("the snapshot world writes nothing".into())
    }
    fn remove_file(&self, _: &Path) {}
    fn mkdir_p(&self, _: &Path) {}
    fn queue_lock_held(&self, _: &str) -> bool {
        self.snap.queue_lock_held
    }
    fn stamp_read(&self, key: &str) -> Option<String> {
        let c = self.carry.borrow();
        if let Some(k) = key.strip_prefix(ESCALATED) {
            return c.escalated.get(k).cloned();
        }
        if key.starts_with(DECLINED) {
            return c.declined.get(&self.snap.repo).map(u32::to_string);
        }
        None
    }
    fn stamp_write(&self, key: &str, val: &str) {
        let mut c = self.carry.borrow_mut();
        if let Some(k) = key.strip_prefix(ESCALATED) {
            c.escalated.insert(k.into(), val.into());
        } else if key.starts_with(DECLINED) {
            match val.trim().parse::<u32>() {
                Ok(0) | Err(_) => c.declined.remove(&self.snap.repo),
                Ok(n) => c.declined.insert(self.snap.repo.clone(), n),
            };
        }
    }
    fn run_log_append(&self, name: &str, line: &str) {
        if name == skew_core::REFRESH_ALARM_LOG {
            self.act(
                LOG,
                format!(
                    "watch.skew:refresh-declined:{}:{:016x}",
                    self.snap.repo,
                    conditions::fnv1a(line)
                ),
                line.into(),
                WRITE_DEADLINE_MS,
            );
        }
    }
    fn index_lock_age_secs(&self, _: &Path) -> Option<u64> {
        None
    }
    fn remove_index_lock(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn git_running_in(&self, _: &Path) -> bool {
        false
    }
    fn out(&self, _: &str) {}
    fn err(&self, _: &str) {}
}

/// Who the question is from.
pub const FROM: &str = "Skew check <skew@spira>";

/// The refresh judgement, then the check, then `escalate` once per condition key, all skew's own
/// functions run over the snapshot. Under `queue.local` the judgement is skew's check-only
/// `refresh`. Elsewhere a running commit behind its base is refreshed by `watch.skew.refresh`
/// (skew's `refresh` on the host) unless the queue lock is held: a land is in flight, so the pass
/// declines and the decline streak (skew's own, alarming at 3 and every 180 after) counts it.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<Request>) {
    let w = SnapWorld {
        snap,
        cfg,
        carry: std::cell::RefCell::new(carry.clone()),
        acts: std::cell::RefCell::new(vec![]),
    };
    let repo = PathBuf::from(&snap.repo);
    match snap.mode {
        Mode::Local => {
            skew_core::refresh(&w, None, false);
        }
        Mode::Release | Mode::Checkout => match (
            if cfg.ships_release {
                w.running()
            } else {
                snap.head.as_ref()
            },
            snap.tip.as_ref(),
        ) {
            (Some(running), Some(tip)) if running != tip => {
                if snap.queue_lock_held {
                    bump_by_time(
                        &w,
                        &repo,
                        now_ms,
                        "the queue lock is held; a land is in flight",
                    );
                } else {
                    w.act(
                        REFRESH,
                        format!("watch.skew:refresh:{}:{tip}", snap.repo),
                        snap.repo.clone(),
                        REFRESH_DEADLINE_MS,
                    );
                }
            }
            _ => skew_core::decline_streak_clear(&w, &repo),
        },
    }
    skew_core::check(&w, true);
    let mut next = w.carry.into_inner();
    if !(matches!(snap.mode, Mode::Release | Mode::Checkout) && snap.queue_lock_held) {
        next.declined_since = None;
        if snap.mode != Mode::Local {
            next.declined.remove(&snap.repo);
        }
    }
    (next, w.acts.into_inner())
}

/// The streak is the cadences since the decline began, not the passes that saw it: each one it
/// has not yet counted is a bump of skew's own, which alarms at its thresholds.
fn bump_by_time(w: &SnapWorld, repo: &Path, now_ms: u64, what: &str) {
    let since = *w.carry.borrow_mut().declined_since.get_or_insert(now_ms);
    let due = u32::try_from(now_ms.saturating_sub(since) / CADENCE_MS).unwrap_or(u32::MAX);
    let counted = w
        .carry
        .borrow()
        .declined
        .get(&w.snap.repo)
        .copied()
        .unwrap_or(0);
    for _ in counted..due {
        skew_core::decline_streak_bump(w, repo, what);
    }
}

/// When the standing decline next alarms, in ms: the streak counts a cadence each.
pub fn next_alarm(carry: &Carry, snap: &Snapshot) -> Option<u64> {
    let since = carry.declined_since?;
    let counted = u64::from(carry.declined.get(&snap.repo).copied().unwrap_or(0));
    let (first, every) = (u64::from(DECLINE_ALARM), u64::from(DECLINE_EVERY));
    let n = if counted < first {
        first
    } else {
        first + ((counted - first) / every + 1) * every
    };
    Some(since + n * CADENCE_MS)
}


/// The snapshot the decision is made over, from the observe's answer.
pub fn snapshot_of(body: &str) -> Option<Snapshot> {
    serde_json::from_str(body).ok()
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Map("escalated"),
        Row::Map("declined"),
        Row::Field("declined_since"),
    ];

    const TOPICS: &'static [&'static str] = &[ALL_REF_TOPICS];

    const WATCHES: &'static [Watch] = &[
        Watch::PathUnder("SPIRA_RELEASES", ".tags"),
        Watch::Path("SPIRA_RELEASES"),
        Watch::RepoMap,
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            releases: values.get("SPIRA_RELEASES")?.into(),
            release_repo: values.get("SPIRA_RELEASE_REPO")?.into(),
            gh_intake_repo: values.get("SPIRA_GH_INTAKE_REPO")?.into(),
            gh: values.get("SPIRA_GH")?.into(),
            run: values.get("SPIRA_RUN")?.into(),
            queue_dir: values.get("SPIRA_QUEUE_DIR")?.into(),
            ships_release: match values.get("SPIRA_HOME_REPO_SHIPS_RELEASE")? {
                "1" | "true" => true,
                "0" | "false" => false,
                o => return Err(format!("SPIRA_HOME_REPO_SHIPS_RELEASE is {o:?}, not a boolean")),
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = || Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                ..unchanged()
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match snapshot_of(body) {
                Some(snap) => {
                    let (next, acts) = decide(carry, &snap, input.now_ms, input.config);
                    let next_wake_ms = next_alarm(&next, &snap);
                    Decision {
                        effects: acts.into_iter().map(Effect::Request).collect(),
                        carry: next,
                        next_wake_ms,
                    }
                }
                None => unchanged(),
            },
            Event::Answered { .. } | Event::Heard { .. } => unchanged(),
        }
    }
}

/// The decider; it declares no fact, the snapshot being the observe's answer.
#[derive(Default)]
pub struct Decide;
