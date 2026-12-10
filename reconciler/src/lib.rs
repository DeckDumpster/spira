// reconciler: what the engine's rows read and do. Each observer returns `Check` values; a row
// (`rows::duties`) measures its gap from them and takes one bounded step through the owner's
// own verb. The hold sweep is read here for the engine's host.

use reconciler_engine::core::RawStatus;
use reconciler_engine::effect::is_shadowed;
use reconciler_engine::holds::{self, Outcome as HoldOutcome};
use reconciler_engine::{clock, mail, paths};
pub mod hold_sweep;
pub mod rows;
use serde::{Deserialize, Serialize};
use spira_store::lc_call::LcClient;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

// ──────────────────────────────────────────────────────────────────────────────
// Configuration — every program is a field of one injected Seams struct; every path is
// derived from a registered key.
// ──────────────────────────────────────────────────────────────────────────────

/// The programs a pass runs that the system, not the release, provides.
const SYSTEM_PROGRAMS: [&str; 4] = ["systemctl", "tmux", "git", "podman"];

/// Every program the pass runs, by name on the launcher's PATH, and the one unit it will
/// never remedy. A test injects its own; nothing here is read from the environment.
#[derive(Clone)]
pub struct Seams {
    pub systemctl: String,
    pub tmux: String,
    pub git: String,
    pub forge: String,
    pub units_install: String,
    pub spira_config: String,
    pub spira_claim: String,
    pub strand: String,
    pub queue_helpers: String,
    pub queue: String,
    pub spira_lc: String,
    pub bead: String,
    pub target_reap: String,
    pub podman: String,
    pub rebuild: String,
    pub layout: String,
    pub store_unit: String,
    pub store_gc_unit: String,
    pub lint: String,
    pub guard: String,
    pub test_registry: String,
    pub release: String,
}

impl Seams {
    /// Every release tool from `$SPIRA_RELEASE`, or the refusal naming it.
    pub fn production() -> Result<Seams, String> {
        Seams::from_release(std::env::var(spira_config::RELEASE_ENV).ok().as_deref())
    }

    /// System programs (and the store's unit) by name on the launcher's PATH; every
    /// release-shipped tool from `release`, or the refusal naming `SPIRA_RELEASE`.
    pub fn from_release(release: Option<&str>) -> Result<Seams, String> {
        Seams::resolving(|n| {
            if SYSTEM_PROGRAMS.contains(&n) || n.ends_with(".service") {
                Ok(n.to_string())
            } else {
                spira_config::release_env::resolve_tool(n, release)
            }
        })
    }

    /// Every program through `name`.
    pub fn resolving(name: impl Fn(&str) -> Result<String, String>) -> Result<Seams, String> {
        Ok(Seams {
            // FORK-EDGE: needs Units unit-file state (is-enabled) and enable; remedies run these as commands
            systemctl: name("systemctl")?,
            tmux: name("tmux")?,
            git: name("git")?,
            forge: name("forge")?,
            units_install: name("units-install")?,
            spira_config: name("spira-config")?,
            spira_claim: name("spira-claim")?,
            strand: name("strand")?,
            queue_helpers: name("queue-helpers")?,
            // FORK-EDGE: remedy program (queue lock clear is a declared remedy command)
            queue: name("queue")?,
            // FORK-EDGE: fixture stand-in — LcClient::for_bin runs it only for a declared SPIRA_LC_BIN or direct mode; production calls go over the socket (Config::lc)
            spira_lc: name("spira-lc")?,
            bead: name("bead")?,
            target_reap: name("target-reap")?,
            podman: name("podman")?,
            rebuild: name("rebuild")?,
            layout: name("layout")?,
            store_unit: name("dolt-beads.service")?,
            store_gc_unit: name("dolt-store-gc.service")?,
            lint: name("spira-lint")?,
            guard: name("lifecycle-guard")?,
            test_registry: name("test-registry")?,
            release: name("release")?,
        })
    }

    /// Every program by its bare name, for a [`Config`] read only for its rules and never run,
    /// and for a test that injects the seams it exercises.
    pub fn bare() -> Seams {
        Seams::resolving(|n| Ok(n.to_string())).expect("bare names always resolve")
    }
}

#[derive(Clone)]
pub struct Config {
    pub seams: Seams,
    pub spira_run: PathBuf,
    pub spira_home: String,
    pub log: PathBuf,
    pub store: std::sync::Arc<tsd::store::Pusher>,
    pub mail_root: PathBuf,
    pub release: String,
    pub shadow_kinds: Vec<String>,
    pub queue_dir: PathBuf,
    pub repo_map: Option<PathBuf>,
    pub releases_dir: PathBuf,
    /// `None` when the operator declares the key empty: no ceiling.
    pub max_live_dwarves: Option<i64>,
    pub max_dwarves: Option<i64>,
    pub grace_secs: u64,
    pub activation_grace_secs: u64,
    pub fence_deadline_secs: u64,
    pub now_secs: u64,
    pub now_iso: String,
    pub instance: String,
    pub breaker: Result<(u32, u32), String>,
    pub hold_diagnosis_deadline_secs: u64,
    /// Whether the earlier message may stand in for a diagnosis verdict that did not come.
    pub hold_diagnosis_fallback: bool,
    pub warden_label: String,
    pub scope_label: String,
    /// Reads with an in-process form; `None` launches the programs `seams` names.
    pub host: Option<Arc<dyn Host>>,
    /// The lifecycle store's client for a pass with no host; `None` resolves the configured one
    /// at the call.
    pub lc_client: Option<LcClient>,
    /// Answers to git questions, keyed by the shas that decide them, so a ref that did not move is not asked about twice.
    pub memo: Arc<std::sync::Mutex<Memo>>,
    /// Epoch seconds at which a condition this pass saw only time will change: the observers arm them, the pass reports the next.
    pub deadlines: Arc<std::sync::Mutex<Vec<u64>>>,
    /// Seconds a job may sit queued before its runner is judged gone.
    pub stranded_min_age: u64,
    /// Seconds a stranded run's rerun waits for its cancel.
    pub cancel_wait_secs: u64,
    /// The lowercase `owner/name` of each repository whose queued-job deadline has fallen due: the only ones the stranded-run check reads.
    pub stranded_due: std::collections::BTreeSet<String>,
}

pub const MAIN_REF: &str = "local/main";

/// The release the running harness copy is: the directory name above its `spira/` dir, or
/// `unknown` when the home cannot be located.
pub fn release_of(home: &str) -> String {
    release_name(Path::new(home))
}

fn release_name(home: &Path) -> String {
    home.parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// One message to a mailbox, as `mail send` takes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub mailbox: String,
    pub subject: String,
    pub kind: String,
    pub default: Option<String>,
    pub class: Option<String>,
    pub bead: Option<String>,
    pub body: String,
}

/// The reads and the one write an observer or the hold sweep makes that have an in-process
/// form. A `Config` with no host launches the programs its `Seams` name.
pub trait Host: Send + Sync {
    /// One spira-lc verb; `Err` on a refusal or a store that does not answer.
    fn lc(&self, argv: &[&str]) -> Result<String, String>;
    /// `<bead> <tip> <epoch>` per CERTIFIED bead with a `spira/<bead>` branch in `repo`.
    fn certified_list(&self, repo: &Path) -> String;
    /// `rune task|reactive|partitions|for-labels ...` and `repo landref <name>`.
    fn config(&self, argv: &[&str]) -> String;
    /// `Err` when a listing it reads did not answer: nothing can be said of stranded runs.
    fn stranded_runners(&self, repo: &Path) -> Result<String, String>;
    /// The lowercase `owner/name` the forge knows `repo` by; `None` when it has no forge remote.
    fn forge_slug(&self, _repo: &Path) -> Option<String> {
        None
    }
    fn send_mail(&self, mail: &Mail) -> Result<(), String>;
    /// Files an incident-lane bead; the id.
    fn file_incident(
        &self,
        _title: &str,
        _body: &str,
        _reference: &str,
        _cause: &str,
        _repo: &str,
        _labels: &str,
    ) -> Result<String, String> {
        Err("this host files no incident".into())
    }
    /// What a ref names in `repo`, read without running git.
    fn ref_sha(&self, _repo: &Path, _name: &str) -> Ref {
        Ref::Unknown
    }
    /// Whether a leg of `batch`'s round in `repo` is running; true when that cannot be told.
    fn round_legs_live(&self, _repo: &str, _batch: &str) -> bool {
        true
    }
}

pub use spira_config::git_refs::Ref;

/// Answers held at most this many; past it the older half is dropped and asked again.
const MEMO_MAX: usize = 2048;

/// What one pass keeps for the next, oldest first.
#[derive(Default)]
pub struct Memo {
    held: BTreeMap<String, String>,
    order: std::collections::VecDeque<String>,
}

impl Memo {
    fn get(&self, key: &str) -> Option<&String> {
        self.held.get(key)
    }

    fn insert(&mut self, key: String, value: String) {
        if let Some(held) = self.held.get_mut(&key) {
            *held = value;
            return;
        }
        if self.held.len() >= MEMO_MAX {
            for old in self.order.drain(..MEMO_MAX / 2) {
                self.held.remove(&old);
            }
        }
        self.order.push_back(key.clone());
        self.held.insert(key, value);
    }
}

impl Config {
    /// Every registered key `from_lookup` reads.
    pub const KEYS: &'static [&'static str] = &[
        "SPIRA_METRICS_ENDPOINT",
        "SPIRA_MAIL",
        "SPIRA_RECONCILER_SHADOW_KINDS",
        "SPIRA_QUEUE_DIR",
        "SPIRA_REPO_MAP",
        "SPIRA_RELEASES",
        "SPIRA_MAX_LIVE_DWARVES",
        "SPIRA_MAX_DWARVES",
        "SPIRA_RECONCILER_GRACE_SECS",
        "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS",
        "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS",
        "SPIRA_INSTANCE",
        "SPIRA_NO_PROGRESS_BREAKER_CLAIMS",
        "SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES",
        "SPIRA_STRANDED_RUNNER_MIN_AGE",
        "SPIRA_RECONCILER_CANCEL_WAIT_SECS",
        "SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS",
        "SPIRA_HOLD_DIAGNOSIS_FALLBACK",
        "SPIRA_WARDEN_LABEL",
        "SPIRA_SCOPE_LABEL",
    ];

    pub fn from_process(seams: Seams) -> Result<Config, String> {
        // SPIRA_RUN is resolved through the run-dir resolver, not a bare `cfg("SPIRA_RUN")`;
        // a config that fails to resolve is a named refusal, never a literal `/tmp/spira`.
        let spira_run = spira_config::resolve::run_dir_for_process()?;
        let spira_home = spira_config::resolve::locate_home_for_process()?
            .to_string_lossy()
            .into_owned();
        let (now_secs, now_iso) = (clock::now_secs(), clock::now_iso());
        Config::from_lookup(
            &spira_config::process::cfg,
            seams,
            spira_run,
            spira_home,
            now_secs,
            now_iso,
        )
    }

    /// `get` supplies every key in [`Config::KEYS`]; where the harness is and when this is are
    /// facts the caller knows, not keys.
    pub fn from_lookup(
        get: &dyn Fn(&str) -> Result<String, String>,
        seams: Seams,
        spira_run: PathBuf,
        spira_home: String,
        now_secs: u64,
        now_iso: String,
    ) -> Result<Config, String> {
        fn parsed<T: std::str::FromStr>(
            get: &dyn Fn(&str) -> Result<String, String>,
            key: &str,
        ) -> Result<T, String> {
            let raw = get(key)?;
            raw.trim()
                .parse::<T>()
                .map_err(|_| format!("{key} is not a valid value: {raw:?}"))
        }
        fn optional_count(
            get: &dyn Fn(&str) -> Result<String, String>,
            key: &str,
        ) -> Result<Option<i64>, String> {
            let raw = get(key)?;
            match raw.trim() {
                "" => Ok(None),
                n => n
                    .parse::<i64>()
                    .map(Some)
                    .map_err(|_| format!("{key} is not a valid value: {raw:?}")),
            }
        }
        let breaker = parsed::<u32>(get, "SPIRA_NO_PROGRESS_BREAKER_CLAIMS").and_then(|c| {
            Ok((
                c,
                parsed::<u32>(get, "SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES")?,
            ))
        });
        let metrics = get("SPIRA_METRICS_ENDPOINT")
            .ok()
            .filter(|e| !e.trim().is_empty());
        Ok(Config {
            log: spira_run.join("reconciler.log"),
            store: Arc::new(tsd::store::Pusher::new(metrics)),
            mail_root: PathBuf::from(get("SPIRA_MAIL")?),
            release: release_name(Path::new(&spira_home)),
            shadow_kinds: get("SPIRA_RECONCILER_SHADOW_KINDS")?
                .split_whitespace()
                .map(String::from)
                .collect(),
            queue_dir: PathBuf::from(get("SPIRA_QUEUE_DIR")?),
            repo_map: Some(PathBuf::from(get("SPIRA_REPO_MAP")?)),
            releases_dir: PathBuf::from(get("SPIRA_RELEASES")?),
            max_live_dwarves: optional_count(get, "SPIRA_MAX_LIVE_DWARVES")?,
            max_dwarves: optional_count(get, "SPIRA_MAX_DWARVES")?,
            grace_secs: parsed::<u64>(get, "SPIRA_RECONCILER_GRACE_SECS")?,
            activation_grace_secs: parsed::<u64>(get, "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS")?,
            fence_deadline_secs: parsed::<u64>(get, "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS")?,
            now_secs,
            now_iso,
            instance: get("SPIRA_INSTANCE")?,
            breaker,
            hold_diagnosis_deadline_secs: parsed::<u64>(get, "SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS")?,
            hold_diagnosis_fallback: get("SPIRA_HOLD_DIAGNOSIS_FALLBACK")?.trim() != "0",
            warden_label: get("SPIRA_WARDEN_LABEL")?,
            scope_label: get("SPIRA_SCOPE_LABEL")?,
            host: None,
            lc_client: None,
            memo: Arc::default(),
            deadlines: Arc::default(),
            stranded_min_age: parsed::<u64>(get, "SPIRA_STRANDED_RUNNER_MIN_AGE")?,
            cancel_wait_secs: parsed::<u64>(get, "SPIRA_RECONCILER_CANCEL_WAIT_SECS")?,
            stranded_due: Default::default(),
            seams,
            spira_run,
            spira_home,
        })
    }

    pub fn with_memo(mut self, memo: Arc<std::sync::Mutex<Memo>>) -> Config {
        self.memo = memo;
        self
    }

    pub fn with_host(mut self, host: Arc<dyn Host>) -> Config {
        self.host = Some(host);
        self
    }

    pub fn lc(&self, argv: &[&str]) -> Result<String, String> {
        match &self.host {
            Some(h) => h.lc(argv),
            None => {
                let bin = &self.seams.spira_lc;
                if !lc_served(argv) {
                    return Err(format!("{bin} {}: refused: the store does not serve this verb (it runs as its caller)", argv.join(" ")));
                }
                self.lc_client()?
                    .answer(argv)
                    .map_err(|e| format!("{bin} {}: {e}", argv.join(" ")))
            }
        }
    }

    /// `requeue-orphans --apply` spares the rounds whose legs are live; with the dry run
    /// unreadable it applies nothing.
    fn orphan_apply_argv(&self, argv: &[&str]) -> Option<Vec<String>> {
        let dry: Vec<&str> = argv.iter().copied().filter(|a| *a != "--apply").collect();
        let seen: serde_json::Value = serde_json::from_str(self.lc(&dry).ok()?.trim()).ok()?;
        let mut out: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        let repos = seen.get("repos").and_then(|r| r.as_object())?;
        for (batch, repo) in repos {
            let live = repo.as_str().is_some_and(|repo| {
                self.host
                    .as_ref()
                    .is_none_or(|h| h.round_legs_live(repo, batch))
            });
            if live {
                out.extend(["--live-round".to_string(), batch.clone()]);
            }
        }
        Some(out)
    }

    fn lc_client(&self) -> Result<LcClient, String> {
        match &self.lc_client {
            Some(c) => Ok(c.clone()),
            None => LcClient::for_bin(&self.seams.spira_lc),
        }
    }

    fn ref_read(&self, repo: &Path, name: &str) -> Ref {
        match self
            .host
            .as_ref()
            .map_or(Ref::Unknown, |h| h.ref_sha(repo, name))
        {
            Ref::Object(object) => {
                let peeled = self
                    .remembered(Some(format!("peel:{}:{object}", repo.display())), || {
                        peel(&self.seams.git, repo, &object)
                    });
                match peeled {
                    Some(sha) if !sha.is_empty() => Ref::Sha(sha),
                    _ => Ref::Unknown,
                }
            }
            other => other,
        }
    }

    fn ref_sha(&self, repo: &Path, name: &str) -> Option<String> {
        match self.ref_read(repo, name) {
            Ref::Sha(s) => Some(s),
            _ => None,
        }
    }

    /// The commit `name` names in `repo`, or empty. Where the ref files do not say, a hosted pass
    /// asks git once per state of the refs, and not at all where that state cannot be read.
    fn commit_of(&self, repo: &Path, name: &str) -> String {
        match self.ref_read(repo, name) {
            Ref::Sha(sha) => sha,
            Ref::Absent => String::new(),
            _ if self.host.is_some() => spira_config::git_refs::refs_digest(repo)
                .and_then(|refs| {
                    self.remembered(
                        Some(format!("rev:{}:{name}:{refs}", repo.display())),
                        || peel(&self.seams.git, repo, name),
                    )
                })
                .unwrap_or_default(),
            _ => run_cmd(
                &self.seams.git,
                &[
                    "-C",
                    &repo.to_string_lossy(),
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{name}^{{commit}}"),
                ],
            )
            .trim()
            .to_string(),
        }
    }

    fn arm(&self, at_secs: u64) {
        self.deadlines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(at_secs);
    }

    fn next_deadline(&self) -> Option<u64> {
        self.deadlines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
            .filter(|at| *at > self.now_secs)
            .min()
    }

    fn held_answer(&self, key: &str) -> Option<String> {
        self.memo
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
    }

    fn hold(&self, key: &str, value: String) {
        self.memo
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_string(), value);
    }

    /// The answer to a question, asked only when none is held for `key` (what decides it). Without
    /// a key every question is asked.
    fn remembered(
        &self,
        key: Option<String>,
        ask: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let Some(key) = key else { return ask() };
        if let Some(held) = self.held_answer(&key) {
            return Some(held);
        }
        let answer = ask()?;
        self.hold(&key, answer.clone());
        Some(answer)
    }

    fn certified_list(&self, repo: &Path) -> String {
        match &self.host {
            Some(h) => h.certified_list(repo),
            None => run_cmd(
                &self.seams.queue_helpers,
                &["certified-list", &repo.to_string_lossy()],
            ),
        }
    }

    fn config(&self, argv: &[&str]) -> String {
        match &self.host {
            Some(h) => h.config(argv),
            None => run_cmd(&self.seams.spira_config, argv),
        }
    }

    fn stranded_runners(&self, repo: &Path) -> Result<String, String> {
        match &self.host {
            Some(h) => h.stranded_runners(repo),
            None => run_cmd_stdout(
                &self.seams.forge,
                &["stranded-runners", &repo.to_string_lossy()],
            ),
        }
    }

    fn forge_slug(&self, repo: &Path) -> Option<String> {
        self.host.as_ref()?.forge_slug(repo)
    }

    pub fn send_mail(&self, mail: &Mail) -> Result<(), String> {
        match &self.host {
            Some(h) => h.send_mail(mail),
            None => send_mail_in_process(mail),
        }
    }

    /// Files what the hold sweep asks for: an incident-lane bead (the diagnosing session's call, or an incident), or a request to a persona.
    pub fn file_bead(&self, f: &hold_sweep::Filing) -> Result<String, String> {
        use hold_sweep::FilingKind;
        let incident = |reference: &str, cause: &str, labels: &str| match &self.host {
            Some(h) => h.file_incident(f.title, f.body, reference, cause, f.repo, labels),
            None => incident::intake::file_payload_with_id(f.title, f.body.as_bytes(), |e| {
                hold_incident_tune(e, reference, cause, f.repo, labels)
            })
            .and_then(|id| id.ok_or_else(|| "the intake filed nothing".to_string())),
        };
        match &f.kind {
            FilingKind::Diagnosis { labels, reference } => {
                incident(reference, "hold-diagnosis", labels)
            }
            FilingKind::Incident { reference } => incident(reference, "hold-harness-defect", ""),
            FilingKind::Request { persona } => self
                .lc(&[
                    "work",
                    "-",
                    "file",
                    f.title,
                    "--for",
                    persona,
                    "--repo",
                    f.repo,
                    "--body-file",
                    "-",
                    "--stdin",
                    f.body,
                    "--actor",
                    "reconciler",
                ])
                .map(|out| out.trim().to_string()),
        }
    }
}

fn hold_incident_tune(
    e: &mut incident::intake::Env,
    reference: &str,
    cause: &str,
    repo: &str,
    labels: &str,
) {
    e.reference = Some(reference.to_string());
    e.cause = cause.to_string();
    e.repo = Some(repo.to_string());
    e.actor = Some("reconciler".into());
    e.kind = "bug".into();
    e.priority = "1".into();
    e.labels = labels.to_string();
    e.clear = incident::clear::no_clear();
}

/// The commit `object` (an id or a name) peels to, empty when git says it is none (exit 1);
/// `None` when git did not answer, which is not an answer to hold.
fn peel(git: &str, repo: &Path, object: &str) -> Option<String> {
    let out = spira_config::bounded::bounded(git)
        .args([
            "-C",
            &repo.to_string_lossy(),
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{object}^{{commit}}"),
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|sha| !sha.is_empty()),
        Some(1) => Some(String::new()),
        _ => None,
    }
}

fn send_mail_in_process(m: &Mail) -> Result<(), String> {
    mail::send(&mail::Message {
        mailbox: &m.mailbox,
        from: mail::FROM,
        subject: &m.subject,
        kind: &m.kind,
        default: m.default.as_deref(),
        class: m.class.as_deref(),
        bead: m.bead.as_deref(),
        body: &m.body,
    })
}

/// The verbs the lifecycle socket does not serve: they prove a landing from git in the
/// caller's own checkout (spira-lc composed.rs), and the reconciler never sends them.
pub const LC_UNSERVED: &[&str] = &[
    "deliver",
    "content-on-base",
    "close-on-land",
    "content-landed",
];

/// Whether `argv` is a verb the store serves over its socket.
pub fn lc_served(argv: &[&str]) -> bool {
    argv.first()
        .is_some_and(|v| !LC_UNSERVED.contains(v) && !v.starts_with("admin-"))
}

pub fn log_print(cfg: &Config, msg: &str) {
    let line = format!(
        "{} spira: {}\n",
        clock::iso_of(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
        msg
    );
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&cfg.log)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// One thing to reconcile: a key, this pass's raw reading, and what to do about a gap.
// ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Remedy {
    /// No deterministic fix — a gap here always escalates to the Concierge.
    Escalate,
    Command {
        program: String,
        args: Vec<String>,
    },
    /// A command whose act the host records as `note` once it has run.
    Noted {
        note: String,
        program: String,
        args: Vec<String>,
    },
    /// Every step runs, in order, whether or not an earlier one succeeded.
    Sequence(Vec<(String, Vec<String>)>),
}

impl Remedy {
    pub fn steps(&self) -> Vec<(&str, Vec<&str>)> {
        match self {
            Remedy::Escalate => Vec::new(),
            Remedy::Command { program, args } | Remedy::Noted { program, args, .. } => {
                vec![(program.as_str(), args.iter().map(String::as_str).collect())]
            }
            Remedy::Sequence(steps) => steps
                .iter()
                .map(|(p, a)| (p.as_str(), a.iter().map(String::as_str).collect()))
                .collect(),
        }
    }

    pub fn note(&self) -> Option<String> {
        match self {
            Remedy::Noted { note, .. } => Some(note.clone()),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        self.steps()
            .iter()
            .map(|(p, a)| format!("{} {}", p, a.join(" ")))
            .collect::<Vec<_>>()
            .join(" ; ")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub key: String,
    pub raw: RawStatus,
    pub remedy: Remedy,
}

pub fn run_cmd(program: &str, args: &[&str]) -> String {
    spira_config::bounded::bounded(program)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default()
}

/// Stdout when the program exited zero; the reason otherwise.
pub fn run_cmd_stdout(program: &str, args: &[&str]) -> Result<String, String> {
    let out = spira_config::bounded::bounded(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{program} {} exited {}: {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{program}: {e}"))
}

const WAIT_CANCEL_FLAG: &str = "--wait-cancel";
const CANCEL_STEP_MARGIN_SECS: u64 = 30;

/// A remedy step that waits on a cancel is given the wait plus the calls around it; every other
/// step keeps the plain call deadline.
fn remedy_step_deadline(args: &[&str]) -> String {
    let wait = args
        .iter()
        .position(|a| *a == WAIT_CANCEL_FLAG)
        .and_then(|i| args.get(i + 1))
        .and_then(|w| w.parse::<u64>().ok());
    match wait {
        Some(wait) => (wait + CANCEL_STEP_MARGIN_SECS).to_string(),
        None => spira_config::bounded::CALL_TIMEOUT_SECS.to_string(),
    }
}

pub fn remedy_step_failed(program: &str, args: &[&str], why: &str) -> String {
    format!(
        "reconciler: remedy step {program} {} failed: {why}",
        args.join(" ")
    )
}

/// One remedy step, `Err` naming its program, args and how it failed.
pub fn run_remedy_step(program: &str, args: &[&str]) -> Result<(), String> {
    let said = |why: &str| remedy_step_failed(program, args, why);
    let status = spira_config::bounded::bounded_for(program, &remedy_step_deadline(args))
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| said(&e.to_string()))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(c) => Err(said(&format!("exit {c}"))),
        None => Err(said("killed by a signal")),
    }
}

pub fn run_cmd_ok(program: &str, args: &[&str]) -> bool {
    spira_config::bounded::bounded(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run_cmd_err(program: &str, args: &[&str], deadline_secs: u64) -> Result<(), String> {
    let said = |why: String| format!("{} {}: {}", program, args.join(" "), why);
    let out = spira_config::bounded::bounded_for(program, &deadline_secs.to_string())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| said(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let code = match out.status.code() {
        Some(124) => format!("exit 124 (hit the {deadline_secs}s deadline)"),
        Some(c) => format!("exit {c}"),
        None => "killed by a signal".to_string(),
    };
    Err(said(format!(
        "{code}: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

fn clear_main_health_tree(
    git: &str,
    repo: &str,
    tree: &Path,
    deadline_secs: u64,
) -> Result<(), String> {
    let t = tree.to_string_lossy();
    let _ = run_cmd_err(git, &["-C", repo, "worktree", "unlock", &t], deadline_secs);
    let _ = run_cmd_err(
        git,
        &["-C", repo, "worktree", "remove", "--force", "--force", &t],
        deadline_secs,
    );
    let _ = fs::remove_dir_all(tree);
    run_cmd_err(git, &["-C", repo, "worktree", "prune"], deadline_secs)
}

fn fresh_main_health_tree(
    git: &str,
    repo: &str,
    tree: &Path,
    sha: &str,
    deadline_secs: u64,
) -> Result<(), String> {
    clear_main_health_tree(git, repo, tree, deadline_secs)?;
    // batch-job: a full checkout of the spira tree, bounded by SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS
    run_cmd_err(
        git,
        &[
            "-C",
            repo,
            "worktree",
            "add",
            "--detach",
            &tree.to_string_lossy(),
            sha,
        ],
        deadline_secs,
    )
}

// ──────────────────────────────────────────────────────────────────────────────
// Repo map
// ──────────────────────────────────────────────────────────────────────────────

fn repo_map_rows(repo_map: &Option<PathBuf>) -> Vec<(String, PathBuf)> {
    let Some(content) = repo_map.as_ref().and_then(|p| fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    content
        .lines()
        .map(str::trim)
        .filter(|t| !t.starts_with('#') && !t.is_empty())
        .filter_map(|t| {
            let parts: Vec<&str> = t.splitn(6, '|').collect();
            (parts.len() >= 2 && !parts[1].trim().is_empty())
                .then(|| (parts[0].trim().to_string(), PathBuf::from(parts[1].trim())))
        })
        .collect()
}

fn repo_root(name: &str, repo_map: &Option<PathBuf>) -> Option<PathBuf> {
    repo_map_rows(repo_map)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, p)| p)
}

fn repo_map_names(repo_map: &Option<PathBuf>) -> Vec<String> {
    let mut names: Vec<String> = repo_map_rows(repo_map)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    names.sort();
    names.dedup();
    names
}

fn queue_repo_names(queue_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(queue_dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    out
}

/// The words systemd names a unit's file and active states by; any other answer is unreadable.
pub fn is_state_word(word: &str) -> bool {
    const KNOWN: &[&str] = &[
        "enabled",
        "disabled",
        "static",
        "masked",
        "linked",
        "alias",
        "generated",
        "indirect",
        "enabled-runtime",
        "active",
        "inactive",
        "failed",
        "activating",
        "deactivating",
        "reloading",
    ];
    KNOWN.contains(&word)
}

// ──────────────────────────────────────────────────────────────────────────────
// Queue: structural checks
// ──────────────────────────────────────────────────────────────────────────────

fn branch_mergeable(git: &str, repo: &Path, base: &str, branch: &str) -> Option<bool> {
    let out = spira_config::bounded::bounded(git)
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            &format!("attr.tree={base}"),
            "merge-tree",
            "--write-tree",
            "--no-messages",
            base,
            branch,
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or("");
    let tree_id = first.len() >= 40 && first.bytes().all(|b| b.is_ascii_hexdigit());
    match out.status.code() {
        Some(0) if tree_id => Some(true),
        Some(1) if tree_id => Some(false),
        _ => None,
    }
}

fn mergeable_remembered(cfg: &Config, repo: &Path, base: &str, branch: &str) -> Option<bool> {
    let key = cfg
        .ref_sha(repo, base)
        .zip(cfg.ref_sha(repo, &format!("refs/heads/{branch}")))
        .map(|(b, t)| format!("merge:{}:{b}:{t}", repo.display()));
    cfg.remembered(key, || {
        branch_mergeable(&cfg.seams.git, repo, base, branch).map(|m| m.to_string())
    })
    .map(|m| m == "true")
}

fn observe_queue_mergeable(cfg: &Config) -> Vec<Check> {
    let mut checks = Vec::new();
    for repo_name in queue_repo_names(&cfg.queue_dir) {
        let repo_path = match repo_root(&repo_name, &cfg.repo_map) {
            Some(p) => p,
            None => continue,
        };
        let base = cfg.config(&["repo", "landref", &repo_name]);
        let base = base.trim();
        if base.is_empty() {
            continue;
        }
        let out = cfg.certified_list(&repo_path);
        for line in out.lines() {
            let Some(id) = line.split_whitespace().next() else {
                continue;
            };
            let branch = format!("spira/{id}");
            let branch = branch.as_str();
            let key = format!("queue-mergeable:{}:{}", repo_name, id);
            let raw = match mergeable_remembered(cfg, &repo_path, base, branch) {
                None => RawStatus::Unobservable {
                    reason: format!("cannot read {} in {}", branch, repo_name),
                },
                Some(true) => RawStatus::Satisfied,
                Some(false) => RawStatus::Gap {
                    desired: format!("{} merges onto {}", branch, base),
                    observed: "conflict".into(),
                    since_hint: None,
                },
            };
            checks.push(Check {
                key,
                raw,
                remedy: Remedy::Command {
                    program: cfg.seams.queue.clone(),
                    args: vec![
                        "eject".into(),
                        id.to_string(),
                        "--reason".into(),
                        "reconciler: certified branch no longer merges onto its base — needs rebase".into(),
                        repo_name.clone(),
                    ],
                },
            });
        }
    }
    checks
}

const STRANDED_RUN_PREFIX: &str = "queue-stranded-run:";

struct StrandedRun {
    run: String,
    job: String,
    label: String,
    queued: String,
    runner: String,
}

fn stranded_runs(out: &str) -> Vec<StrandedRun> {
    let mut runs: Vec<StrandedRun> = Vec::new();
    for line in out.lines().filter(|l| l.starts_with("STRANDED ")) {
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|w| w.strip_prefix(name))
                .unwrap_or_default()
                .to_string()
        };
        let run = field("run=");
        if run.is_empty() || runs.iter().any(|r| r.run == run) {
            continue;
        }
        let job = line
            .split_once("job=\"")
            .and_then(|(_, rest)| rest.split_once("\" label="))
            .map(|(j, _)| j.to_string())
            .unwrap_or_default();
        runs.push(StrandedRun {
            run,
            job,
            label: field("label="),
            queued: field("queued="),
            runner: field("runner="),
        });
    }
    runs
}

fn observe_queue_stranded_runs(cfg: &Config) -> Vec<Check> {
    let mut checks = Vec::new();
    for repo_name in repo_map_names(&cfg.repo_map) {
        let Some(repo_path) = repo_root(&repo_name, &cfg.repo_map) else {
            continue;
        };
        if !cfg
            .forge_slug(&repo_path)
            .is_some_and(|slug| cfg.stranded_due.contains(&slug))
        {
            continue;
        }
        let repo_str = repo_path.to_string_lossy().to_string();
        let out = match cfg.stranded_runners(&repo_path) {
            Ok(out) => out,
            Err(reason) => {
                checks.push(Check {
                    key: format!("queue-stranded-runs:{repo_name}"),
                    raw: RawStatus::Unobservable {
                        reason: format!(
                            "cannot tell whether {repo_name} has stranded runs: {reason}"
                        ),
                    },
                    remedy: Remedy::Escalate,
                });
                continue;
            }
        };
        for StrandedRun {
            run,
            job,
            label,
            queued,
            runner,
        } in stranded_runs(&out)
        {
            let waited = queued.trim_end_matches('s').parse::<u64>().unwrap_or(0);
            checks.push(Check {
                key: format!("{STRANDED_RUN_PREFIX}{repo_name}:{run}"),
                raw: RawStatus::Gap {
                    desired: "every queued job's runner label is carried by an online runner".into(),
                    observed: format!("run {run} queued on {label}, runner gone"),
                    since_hint: Some(cfg.now_secs.saturating_sub(waited.max(cfg.grace_secs))),
                },
                remedy: Remedy::Noted {
                    note: format!("repo={repo_name} run={run} job=\"{job}\" label={label} queued={queued} runner={runner}"),
                    program: cfg.seams.forge.clone(),
                    args: vec!["workflow-rerun".into(), repo_str.clone(), run, WAIT_CANCEL_FLAG.into(), cfg.cancel_wait_secs.to_string()],
                },
            });
        }
    }
    checks
}

fn orphan_reading(out: &str) -> RawStatus {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(out.trim()) else {
        return RawStatus::Unobservable {
            reason: "spira-lc requeue-orphans gave no readable answer".into(),
        };
    };
    let Some(orphans) = v.get("orphans").and_then(|o| o.as_array()) else {
        return RawStatus::Unobservable {
            reason: "spira-lc requeue-orphans named no orphans field".into(),
        };
    };
    if orphans.is_empty() {
        return RawStatus::Satisfied;
    }
    let ids: Vec<&str> = orphans.iter().filter_map(|o| o.as_str()).collect();
    RawStatus::Gap {
        desired: "no bead IN_DELIVERY without an open batch naming it".into(),
        observed: ids.join(" "),
        since_hint: None,
    }
}

const LANDED_BATCH_PREFIX: &str = "batch-landed:";

struct GreenBatch {
    id: String,
    repo: String,
    version: String,
    head: String,
}

fn green_batches(out: &str) -> Option<Vec<GreenBatch>> {
    let v: serde_json::Value = serde_json::from_str(out.trim()).ok()?;
    let text = |b: &serde_json::Value, k: &str| match b.get(k) {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(n @ serde_json::Value::Number(_)) => Some(n.to_string()),
        _ => None,
    };
    Some(
        v.as_array()?
            .iter()
            .filter(|b| b.get("state").and_then(|s| s.as_str()) == Some("GREEN"))
            .filter_map(|b| {
                Some(GreenBatch {
                    id: text(b, "batch_id")?,
                    repo: text(b, "repo")?,
                    version: text(b, "version")?,
                    head: text(b, "head")?,
                })
            })
            .filter(|g| !g.head.is_empty())
            .collect(),
    )
}

fn head_on_ref(cfg: &Config, repo: &Path, head: &str, landref: &str) -> Option<bool> {
    let key = cfg
        .ref_sha(repo, landref)
        .map(|l| format!("anc:{}:{head}:{l}", repo.display()));
    cfg.remembered(key, || {
        head_on_ref_asked(cfg, repo, head, landref).map(|a| a.to_string())
    })
    .map(|a| a == "true")
}

fn head_on_ref_asked(cfg: &Config, repo: &Path, head: &str, landref: &str) -> Option<bool> {
    let status = spira_config::bounded::bounded(&cfg.seams.git)
        .args([
            "-C",
            &repo.to_string_lossy(),
            "merge-base",
            "--is-ancestor",
            head,
            landref,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn observe_landed_batches(cfg: &Config) -> Vec<Check> {
    let out = cfg
        .lc(&["list", "--batches", "--window", "1"])
        .unwrap_or_default();
    let Some(greens) = green_batches(&out) else {
        return vec![Check {
            key: "batch-landed".into(),
            raw: RawStatus::Unobservable {
                reason: "spira-lc list --batches gave no readable answer".into(),
            },
            remedy: Remedy::Escalate,
        }];
    };
    let mut checks = Vec::new();
    for g in greens {
        let Some(repo_path) = repo_root(&g.repo, &cfg.repo_map) else {
            continue;
        };
        let landref = cfg.config(&["repo", "landref", &g.repo]);
        let landref = landref.trim();
        if landref.is_empty() {
            continue;
        }
        let raw = match head_on_ref(cfg, &repo_path, &g.head, landref) {
            None => RawStatus::Unobservable {
                reason: format!("cannot compare {} with {} in {}", g.head, landref, g.repo),
            },
            Some(false) => RawStatus::Satisfied,
            Some(true) => RawStatus::Gap {
                desired: format!("batch {} LANDED", g.id),
                observed: format!("GREEN with head {} already on {}", g.head, landref),
                since_hint: None,
            },
        };
        checks.push(Check {
            key: format!("{LANDED_BATCH_PREFIX}{}:{}", g.repo, g.id),
            raw,
            remedy: Remedy::Command {
                program: cfg.seams.spira_lc.clone(),
                args: vec![
                    "land".into(),
                    g.id.clone(),
                    "--expect".into(),
                    "GREEN".into(),
                    "--version".into(),
                    g.version.clone(),
                    "--actor".into(),
                    "reconciler".into(),
                    "--sha".into(),
                    g.head.clone(),
                ],
            },
        });
    }
    checks
}

fn observe_lc_orphans(cfg: &Config) -> Check {
    let actor = "reconciler";
    let raw = orphan_reading(
        &cfg.lc(&["requeue-orphans", "--actor", actor])
            .unwrap_or_default(),
    );
    let first = match &raw {
        RawStatus::Gap { observed, .. } => observed.split_whitespace().next().map(String::from),
        _ => None,
    };
    let mut args: Vec<String> = ["requeue-orphans", "--actor", actor, "--apply"]
        .map(String::from)
        .to_vec();
    args.extend(first.into_iter().flat_map(|id| ["--only".to_string(), id]));
    Check {
        key: "lc-orphan-in-delivery".into(),
        raw,
        remedy: Remedy::Command {
            program: cfg.seams.spira_lc.clone(),
            args,
        },
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Main health: the landing ref must pass the fences every branch is judged by. A base
// that is red turns every bead's gate red, so a red fence escalates at once.
// ──────────────────────────────────────────────────────────────────────────────

struct Fence {
    class: &'static str,
    program: String,
    args: Vec<String>,
}

fn base_fences(cfg: &Config, tree: &str, sha: &str) -> Vec<Fence> {
    let deny_list = paths::main_health_deny_list(&cfg.spira_run)
        .to_string_lossy()
        .into_owned();
    vec![
        Fence {
            class: "lint",
            program: cfg.seams.lint.clone(),
            args: vec![
                "--root".into(),
                tree.into(),
                "--base".into(),
                sha.into(),
                "--deny-list".into(),
                deny_list,
            ],
        },
        Fence {
            class: "lifecycle-guard",
            program: cfg.seams.guard.clone(),
            args: vec!["--gate".into(), tree.into()],
        },
    ]
}

fn fence_judge(program: &str) -> Result<String, String> {
    fs::canonicalize(program)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("cannot resolve the fence program {program}: {e}"))
}

/// Writes the registry's deny list as of now where the lint fence reads it, and returns its rows:
/// the lint verdict depends on them, so a cached one stands only while they are unchanged.
fn snapshot_deny_list(cfg: &Config) -> Result<String, String> {
    let program = &cfg.seams.test_registry;
    let at = cfg.now_secs.to_string();
    let said = |why: String| format!("no deny list for lint: {program} deny-list --at {at}: {why}");
    let out = spira_config::bounded::bounded(program)
        .args(["deny-list", "--at", &at])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| said(e.to_string()))?;
    if !out.status.success() {
        let code = out
            .status
            .code()
            .map_or("killed by a signal".to_string(), |c| format!("exit {c}"));
        return Err(said(format!(
            "{code}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let path = paths::main_health_deny_list(&cfg.spira_run);
    fs::write(&path, text.as_bytes())
        .map_err(|e| said(format!("cannot write {}: {e}", path.display())))?;
    // The first line is the header, which names the instant asked about.
    Ok(text
        .split_once('\n')
        .map_or("", |(_, rows)| rows)
        .to_string())
}

/// What a fence's verdict was reached with, beside the sha: the program, and the registry rows lint read.
struct Judge {
    program: String,
    rows: String,
}

fn cached_verdict(
    entry: &serde_json::Value,
    class: &str,
    sha: &str,
    judge: &Judge,
) -> Option<RawStatus> {
    let rows = entry
        .get("rows")
        .and_then(|r| r.as_str())
        .unwrap_or_default();
    if entry.get("sha")?.as_str()? != sha
        || entry.get("judge")?.as_str()? != judge.program
        || rows != judge.rows
    {
        return None;
    }
    match entry.get("observed").and_then(|o| o.as_str()) {
        None => Some(RawStatus::Satisfied),
        Some(observed) => Some(RawStatus::Gap {
            desired: format!("{} passes on {}", class, MAIN_REF),
            observed: observed.to_string(),
            since_hint: None,
        }),
    }
}

fn active_release(cfg: &Config) -> String {
    if cfg.releases_dir.as_os_str().is_empty() {
        return cfg.release.clone();
    }
    fs::canonicalize(cfg.releases_dir.join("current"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| cfg.release.clone())
}

fn lint_awaiting_activation(cfg: &Config, repo: &str, sha: &str) -> Option<RawStatus> {
    let git = &cfg.seams.git;
    let release = cfg.commit_of(Path::new(repo), &active_release(cfg));
    let release = release.as_str();
    if release.is_empty() {
        return None;
    }
    let contained = cfg.remembered(Some(format!("anc:{repo}:{sha}:{release}")), || {
        Some(
            run_cmd_ok(
                git,
                &["-C", repo, "merge-base", "--is-ancestor", sha, release],
            )
            .to_string(),
        )
    });
    if contained.as_deref() != Some("false") {
        return None;
    }
    let oldest = cfg
        .remembered(Some(format!("oldest:{repo}:{release}:{sha}")), || {
            Some(run_cmd(
                git,
                &[
                    "-C",
                    repo,
                    "log",
                    "--reverse",
                    "--format=%ct",
                    &format!("{}..{}", release, sha),
                ],
            ))
        })
        .unwrap_or_default();
    let landed: u64 = oldest.lines().next()?.trim().parse().ok()?;
    let lag = cfg.now_secs.saturating_sub(landed);
    if lag <= cfg.activation_grace_secs {
        cfg.arm(landed + cfg.activation_grace_secs + 1);
        return Some(RawStatus::Deliberate {
            reason: format!(
                "pending activation: {} is {}, the active release is {}",
                MAIN_REF, sha, release
            ),
        });
    }
    Some(RawStatus::Gap {
        desired: format!("the active release contains {}", MAIN_REF),
        observed: format!(
            "lint not judged: {} is {} but the active release is {}; activation has lagged {}s (grace {}s)",
            MAIN_REF, sha, release, lag, cfg.activation_grace_secs
        ),
        since_hint: None,
    })
}

pub fn observe_main_health(cfg: &Config) -> Vec<Check> {
    let Some(repo) = repo_root("spira", &cfg.repo_map) else {
        return Vec::new();
    };
    let repo_str = repo.to_string_lossy().to_string();
    let git = &cfg.seams.git;
    let unobservable = |reason: String| {
        vec![Check {
            key: "main-health".into(),
            raw: RawStatus::Unobservable { reason },
            remedy: Remedy::Escalate,
        }]
    };
    let sha = cfg.commit_of(&repo, MAIN_REF);
    if sha.is_empty() {
        return unobservable(format!("{} does not resolve in {}", MAIN_REF, repo_str));
    }
    let cache_path = paths::main_health_cache(&cfg.spira_run);
    let mut cache: serde_json::Map<String, serde_json::Value> = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let lint_pending = lint_awaiting_activation(cfg, &repo_str, &sha);
    let pending_check = lint_pending.map(|raw| Check {
        key: "main-health:lint".into(),
        raw,
        remedy: Remedy::Escalate,
    });
    let lint_is_pending = pending_check.is_some();
    let judged = move |f: &Fence| !(lint_is_pending && f.class == "lint");
    let fences: Vec<Fence> = base_fences(cfg, "", &sha)
        .into_iter()
        .filter(judged)
        .collect();
    let judge_of = |f: &Fence| -> Result<Judge, String> {
        let program = fence_judge(&f.program)?;
        let rows = if f.class == "lint" {
            snapshot_deny_list(cfg)?
        } else {
            String::new()
        };
        Ok(Judge { program, rows })
    };
    let judges: std::collections::HashMap<&'static str, Result<Judge, String>> =
        fences.iter().map(|f| (f.class, judge_of(f))).collect();
    let cached =
        |cache: &serde_json::Map<String, serde_json::Value>, class: &str| -> Option<RawStatus> {
            let judge = judges.get(class)?.as_ref().ok()?;
            cached_verdict(cache.get(class)?, class, &sha, judge)
        };
    if fences.iter().all(|f| cached(&cache, f.class).is_some()) {
        let mut checks: Vec<Check> = pending_check.into_iter().collect();
        checks.extend(fences.iter().map(|f| Check {
            key: format!("main-health:{}", f.class),
            raw: cached(&cache, f.class).expect("checked above"),
            remedy: Remedy::Escalate,
        }));
        return checks;
    }
    let tree = paths::main_health_tree(&cfg.spira_run);
    let tree_str = tree.to_string_lossy().to_string();
    if let Err(e) = fresh_main_health_tree(git, &repo_str, &tree, &sha, cfg.fence_deadline_secs) {
        return unobservable(format!("cannot check out {} into {}: {}", sha, tree_str, e));
    }
    let mut checks: Vec<Check> = pending_check.into_iter().collect();
    for fence in base_fences(cfg, &tree_str, &sha).into_iter().filter(judged) {
        let judge = match &judges[fence.class] {
            Ok(j) => j,
            Err(reason) => {
                cache.remove(fence.class);
                checks.push(Check {
                    key: format!("main-health:{}", fence.class),
                    raw: RawStatus::Unobservable {
                        reason: reason.clone(),
                    },
                    remedy: Remedy::Escalate,
                });
                continue;
            }
        };
        if let Some(raw) = cached(&cache, fence.class) {
            checks.push(Check {
                key: format!("main-health:{}", fence.class),
                raw,
                remedy: Remedy::Escalate,
            });
            continue;
        }
        let started = std::time::Instant::now();
        // batch-job: a fence over a whole checkout runs to SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS (a hang guard), not the 5 s call deadline
        let out = spira_config::bounded::bounded_for(
            &judge.program,
            &cfg.fence_deadline_secs.to_string(),
        )
        .args(&fence.args)
        .current_dir(&tree)
        .stdin(Stdio::null())
        .output();
        let elapsed = started.elapsed().as_secs_f64();
        let log = paths::main_health_log(&cfg.spira_run, fence.class);
        let raw = match &out {
            Err(e) => RawStatus::Unobservable {
                reason: format!("{}: {}", judge.program, e),
            },
            Ok(o) if o.status.success() => RawStatus::Satisfied,
            Ok(o) => {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                let _ = fs::write(&log, text);
                match o.status.code() {
                    Some(1) => RawStatus::Gap {
                        desired: format!("{} passes on {}", fence.class, MAIN_REF),
                        observed: format!("{} red at {} by {} (output in {})", fence.class, sha, judge.program, log.display()),
                        since_hint: None,
                    },
                    Some(124) => RawStatus::Unobservable {
                        reason: format!(
                            "{} timed out on {}: killed at the {}s deadline (SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS) after {:.1}s; output in {}",
                            fence.class, sha, cfg.fence_deadline_secs, elapsed, log.display()
                        ),
                    },
                    code => RawStatus::Unobservable {
                        reason: format!(
                            "{} {} on {} after {:.1}s; output in {}",
                            fence.class,
                            code.map_or("killed by a signal".to_string(), |c| format!("exit {}", c)),
                            sha,
                            elapsed,
                            log.display()
                        ),
                    },
                }
            }
        };
        match &raw {
            RawStatus::Satisfied => {
                cache.insert(
                    fence.class.to_string(),
                    serde_json::json!({ "sha": sha, "judge": judge.program, "rows": judge.rows }),
                );
            }
            RawStatus::Gap { observed, .. } => {
                cache.insert(fence.class.to_string(), serde_json::json!({ "sha": sha, "judge": judge.program, "rows": judge.rows, "observed": observed }));
            }
            _ => {
                cache.remove(fence.class);
            }
        }
        checks.push(Check {
            key: format!("main-health:{}", fence.class),
            raw,
            remedy: Remedy::Escalate,
        });
    }
    let _ = fs::write(&cache_path, serde_json::Value::Object(cache).to_string());
    let _ = clear_main_health_tree(git, &repo_str, &tree, cfg.fence_deadline_secs);
    checks
}

// ──────────────────────────────────────────────────────────────────────────────
// A row's step: the owner's verb, run in this process.
// ──────────────────────────────────────────────────────────────────────────────

/// Runs a remedy's steps in order, each whether or not an earlier one succeeded. A step that is a
/// `spira-lc` verb the store serves goes over the store's socket; the rest run as bounded child programs.
pub fn perform_remedy(cfg: &Config, steps: &[(String, Vec<String>)]) {
    for (program, args) in steps {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        if *program == cfg.seams.spira_lc && lc_served(&argv) {
            if argv.first() == Some(&"requeue-orphans") && argv.contains(&"--apply") {
                match cfg.orphan_apply_argv(&argv) {
                    Some(probed) => {
                        let _ = cfg.lc(&probed.iter().map(String::as_str).collect::<Vec<_>>());
                    }
                    None => log_print(
                        cfg,
                        "reconciler: requeue-orphans dry run unreadable; nothing applied",
                    ),
                }
                continue;
            }
            let _ = cfg.lc(&argv);
            continue;
        }
        // FORK-EDGE: remedy program — declared remedies (systemctl enable/restart, forge, bead, queue) run as commands
        if let Err(e) = run_remedy_step(program, &argv) {
            log_print(cfg, &e);
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Hold sweep: every held bead visited, moved one step for its kind (reconciler_engine::holds).
// Throttled to its own cadence — it costs a store read per held bead — and its remedies are
// telemetered and measured like any other, under the kind `holds`.
// ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepOutcome {
    Done,
    Shadowed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTaken {
    pub key: String,
    pub desc: String,
    pub outcome: StepOutcome,
}

/// What one hold sweep did, or why it could not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldsReport {
    /// False while the sweep's own cadence says it is not due.
    pub ran: bool,
    pub breaker_unconfigured: Option<String>,
    pub cannot_tell: Option<String>,
    pub visited: usize,
    pub wanted: Vec<String>,
    pub skipped: Vec<String>,
    pub taken: Vec<StepTaken>,
    /// `<key> <session>` for each diagnosing session the pass started.
    #[serde(default)]
    pub started: Vec<String>,
    /// `<key> <why>` for each use of the earlier message in place of a verdict.
    #[serde(default)]
    pub fallbacks: Vec<String>,
}

/// What the hold sweep remembers between passes, under the run directory.
pub const HOLD_SWEEP_STATE: &str = "hold-sweep.json";

/// A remedy event for the metrics store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventRow {
    pub event: String,
    pub key: String,
    pub action: String,
}

/// The log lines and remedy events one hold sweep's report amounts to.
pub fn hold_record(report: &HoldsReport) -> (Vec<String>, Vec<EventRow>) {
    let (mut log, mut events) = (Vec::new(), Vec::new());
    if !report.ran {
        return (log, events);
    }
    let mut event = |event: &str, key: &str, action: &str| {
        events.push(EventRow {
            event: event.into(),
            key: key.into(),
            action: action.into(),
        })
    };
    if let Some(e) = &report.breaker_unconfigured {
        log.push(format!(
            "reconciler: holds: no-progress breaker unconfigured, waits not lifted: {e}"
        ));
    }
    if let Some(e) = &report.cannot_tell {
        log.push(format!(
            "reconciler: holds: cannot tell, nothing acted on: {e}"
        ));
        return (log, events);
    }
    log.extend(
        report
            .skipped
            .iter()
            .map(|note| format!("reconciler: holds: skipped {note}")),
    );
    for started in &report.started {
        let (key, session) = started.split_once(' ').unwrap_or((started, ""));
        log.push(format!(
            "reconciler: {key} → diagnosing session started: {session}"
        ));
        event("diagnose", key, session);
    }
    for fallback in &report.fallbacks {
        let (key, why) = fallback.split_once(' ').unwrap_or((fallback, ""));
        log.push(format!(
            "reconciler: {key} → hold diagnosis fell back to the earlier message: {why}"
        ));
        event("fallback", key, why);
    }
    for t in &report.taken {
        let desc = &t.desc;
        match &t.outcome {
            StepOutcome::Done => {
                log.push(format!("reconciler: {} → remedy: {desc}", t.key));
                event("remedy", &t.key, desc);
            }
            StepOutcome::Shadowed => {
                log.push(format!(
                    "reconciler: {} → remedy held (shadow): {desc}",
                    t.key
                ));
                event("shadow", &t.key, desc);
            }
            StepOutcome::Failed(e) => {
                log.push(format!("reconciler: {} → {desc} failed: {e}", t.key));
                if desc.starts_with("no-verdict-fault") {
                    event("fault", &t.key, e);
                }
            }
        }
    }
    if !report.taken.is_empty() {
        log.push(format!(
            "reconciler: holds: visited {}, acted {}",
            report.visited,
            report.taken.len()
        ));
    }
    (log, events)
}

pub fn sweep_holds(cfg: &Config) -> HoldsReport {
    let state_path = cfg.spira_run.join(HOLD_SWEEP_STATE);
    let mut state = holds::load_state(&state_path);
    let lc = |argv: &[&str]| cfg.lc(argv);
    let send = |m: &Mail| cfg.send_mail(m);
    let file = |f: &hold_sweep::Filing| cfg.file_bead(f);
    let arm = |at: u64| cfg.arm(at);
    let mut live = hold_sweep::Live {
        lc: &lc,
        send: &send,
        file: &file,
        arm: &arm,
        mail_root: cfg.mail_root.clone(),
        run: cfg.spira_run.clone(),
        actor: "reconciler".to_string(),
        now: cfg.now_secs,
        deadline_secs: cfg.hold_diagnosis_deadline_secs,
        fallback: cfg.hold_diagnosis_fallback,
        call_labels: [cfg.scope_label.as_str(), cfg.warden_label.as_str()]
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(","),
    };
    let shadow = is_shadowed(&cfg.shadow_kinds, "holds");
    let breaker = cfg
        .breaker
        .clone()
        .and_then(|(claims, minutes)| holds::Breaker::new(claims, minutes));
    let mut report = HoldsReport {
        ran: true,
        ..HoldsReport::default()
    };
    let breaker = match breaker {
        Ok(b) => Some(b),
        Err(e) => {
            report.breaker_unconfigured = Some(e);
            None
        }
    };
    match holds::sweep(cfg.now_secs, &mut live, &mut state, shadow, breaker) {
        Err(e) => {
            report.cannot_tell = Some(e);
            state.last_pass = cfg.now_secs;
        }
        Ok(r) => {
            if let Some(at) = r.next_due {
                cfg.arm(at);
            }
            report.visited = r.visited;
            report.wanted = r.wanted.into_iter().collect();
            report.skipped = r.skipped;
            report.started = r
                .started
                .iter()
                .map(|s| format!("{} {}", s.key, s.session))
                .collect();
            report.fallbacks = r
                .fallbacks
                .iter()
                .map(|(k, n)| format!("{k} {}", n.line()))
                .collect();
            report.taken = r
                .taken
                .iter()
                .map(|t| StepTaken {
                    key: t.key.clone(),
                    desc: format!("{} {}", t.action.name(), t.bead),
                    outcome: match &t.outcome {
                        HoldOutcome::Done => StepOutcome::Done,
                        HoldOutcome::Shadowed => StepOutcome::Shadowed,
                        HoldOutcome::Failed(e) => StepOutcome::Failed(e.clone()),
                    },
                })
                .collect();
        }
    }
    // A time the last good pass knew outlives a pass that could not read the hold it belongs to.
    if report.cannot_tell.is_some() || !report.skipped.is_empty() {
        if let Some(at) = state.next_due {
            cfg.arm(at);
        }
    }
    if report.cannot_tell.is_none() {
        state.next_due = cfg.next_deadline();
    }
    let _ = holds::save_state(&state_path, &state);
    report
}

// ──────────────────────────────────────────────────────────────────────────────
// What the engine's host reads besides its rows: the hold sweep.
// ──────────────────────────────────────────────────────────────────────────────

pub fn world_halted(cfg: &Config) -> bool {
    cfg.spira_run.join("world.halted").exists()
}

pub const REMEDIES_LANE: &str = "remedies";

/// Why a pass must take no step: the world is halted, or the remedies lane is stopped on every
/// registered repo (cutover mode holds it while the halt stamp is lifted).
fn held(cfg: &Config) -> Option<String> {
    held_in(&cfg.spira_run)
}

/// [`held`] for the run directory `run`.
pub fn held_in(run: &Path) -> Option<String> {
    if run.join("world.halted").exists() {
        return Some("reconciler: skipped — world is halted".to_string());
    }
    spira_config::scoped_stop::skip_if_stopped_registered(run, "reconciler", REMEDIES_LANE)
        .unwrap_or_else(|e| Some(format!("reconciler: refused — {e}")))
}

/// Everything one pass reads, for a caller that decides elsewhere.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub now_secs: u64,
    pub halted: bool,
    pub holds: HoldsReport,
    /// The earliest epoch second after `now_secs` at which something this pass saw only time will change, if any.
    #[serde(default)]
    pub due_secs: Option<u64>,
}

/// The hold sweep, which acts as it reads.
pub fn observe_holds(cfg: &Config) -> Observation {
    if let Some(why) = held(cfg) {
        log_print(cfg, &why);
        return Observation {
            now_secs: cfg.now_secs,
            halted: true,
            ..Observation::default()
        };
    }
    Observation {
        now_secs: cfg.now_secs,
        halted: false,
        holds: sweep_holds(cfg),
        due_secs: cfg.next_deadline(),
    }
}
