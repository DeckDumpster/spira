// reconciler: what the engine's rows read and do. Each observer returns `Check` values; a row
// (`rows::duties`) measures its gap from them and takes one bounded step through the owner's
// own verb. The hold sweep and the suspension reminders are read here for the engine's host.

use reconciler_engine::core::RawStatus;
use reconciler_engine::effect::is_shadowed;
use reconciler_engine::holds::{self, Outcome as HoldOutcome};
use reconciler_engine::{clock, mail, paths};
use spira_config::cockpit_hooks;
pub mod hold_sweep;
pub mod rows;
use serde::{Deserialize, Serialize};
use spira_store::lc_call::LcClient;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;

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
    pub cockpit_sessions: Vec<String>,
    pub dolt_data: String,
    /// `None` when the operator declares the key empty: no ceiling.
    pub max_live_dwarves: Option<i64>,
    pub max_dwarves: Option<i64>,
    pub cockpit_dashboards: Vec<String>,
    pub disk_paths: Vec<String>,
    pub disk_floor_pct: u32,
    pub untagged_images_max: u64,
    pub grace_secs: u64,
    pub activation_grace_secs: u64,
    pub fence_deadline_secs: u64,
    pub preflight_wall_secs: u64,
    pub now_secs: u64,
    pub now_iso: String,
    pub ctrl_path: PathBuf,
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
    /// Units the Units invariant does not judge: a unit whose liveness something else owns.
    pub skip_units: Vec<String>,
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
    /// `is-enabled` or `is-active` of a user unit: one of systemctl's state words.
    fn unit_state(&self, verb: &str, unit: &str) -> Result<String, String>;
    /// The installed names of every unit the installer enables, one per line.
    fn list_enable(&self) -> String;
    /// The shared read every `unit_state` answer comes from; `Err` when it is unanswered.
    fn unit_listing(&self) -> Result<(), String> {
        Ok(())
    }
    fn free_pct(&self, path: &str) -> Option<i64>;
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
    /// The branch HEAD names in the checkout at `path` (`HEAD` when detached); `None` when unreadable.
    fn head_branch(&self, _path: &Path) -> Option<String> {
        None
    }
    /// Whether a leg of `batch`'s round in `repo` is running; true when that cannot be told.
    fn round_legs_live(&self, _repo: &str, _batch: &str) -> bool {
        true
    }
    /// The tmux server: `Some(Some(identity))` when one answers, `Some(None)` when it is certainly down, `None` when only tmux can say.
    fn tmux_server(&self) -> Option<Option<String>> {
        None
    }
    /// The release activation running now and the units it waits on; `Err` when the release component cannot say.
    fn activation(&self) -> Result<Option<Activation>, String> {
        Err("this host cannot ask the release component".into())
    }
}

/// A running release activation: its release sha and the units it waits on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Activation {
    pub sha: String,
    pub units: Vec<String>,
}

/// `release activating`'s answer: `none`, or the activation as JSON.
pub fn parse_activation(out: &str) -> Result<Option<Activation>, String> {
    match out.trim() {
        "none" => Ok(None),
        json => serde_json::from_str(json)
            .map(Some)
            .map_err(|e| format!("release activating gave no readable answer ({e}): {json:?}")),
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
        "COCKPIT_SESSIONS",
        "SPIRA_METRICS_ENDPOINT",
        "SPIRA_MAIL",
        "SPIRA_RECONCILER_SHADOW_KINDS",
        "SPIRA_QUEUE_DIR",
        "SPIRA_REPO_MAP",
        "SPIRA_RELEASES",
        "SPIRA_DOLT_DATA",
        "SPIRA_MAX_LIVE_DWARVES",
        "SPIRA_MAX_DWARVES",
        "COCKPIT_DASHBOARDS",
        "SPIRA_DISK_PATHS",
        "SPIRA_DISK_FLOOR_PCT",
        "SPIRA_UNTAGGED_IMAGES_MAX",
        "SPIRA_RECONCILER_GRACE_SECS",
        "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS",
        "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS",
        "SPIRA_PREFLIGHT_WALL_SECS",
        "SPIRA_CTRL",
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
        let sessions = get("COCKPIT_SESSIONS")?
            .split_whitespace()
            .map(String::from)
            .collect();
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
            cockpit_sessions: sessions,
            dolt_data: get("SPIRA_DOLT_DATA")?,
            max_live_dwarves: optional_count(get, "SPIRA_MAX_LIVE_DWARVES")?,
            max_dwarves: optional_count(get, "SPIRA_MAX_DWARVES")?,
            cockpit_dashboards: get("COCKPIT_DASHBOARDS")?
                .split_whitespace()
                .map(String::from)
                .collect(),
            disk_paths: get("SPIRA_DISK_PATHS")?
                .split_whitespace()
                .map(String::from)
                .collect(),
            disk_floor_pct: parsed::<u32>(get, "SPIRA_DISK_FLOOR_PCT")?,
            untagged_images_max: parsed::<u64>(get, "SPIRA_UNTAGGED_IMAGES_MAX")?,
            grace_secs: parsed::<u64>(get, "SPIRA_RECONCILER_GRACE_SECS")?,
            activation_grace_secs: parsed::<u64>(get, "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS")?,
            fence_deadline_secs: parsed::<u64>(get, "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS")?,
            preflight_wall_secs: parsed::<u64>(get, "SPIRA_PREFLIGHT_WALL_SECS")?,
            now_secs,
            now_iso,
            ctrl_path: PathBuf::from(get("SPIRA_CTRL")?),
            instance: get("SPIRA_INSTANCE")?,
            breaker,
            hold_diagnosis_deadline_secs: parsed::<u64>(get, "SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS")?,
            hold_diagnosis_fallback: get("SPIRA_HOLD_DIAGNOSIS_FALLBACK")?.trim() != "0",
            warden_label: get("SPIRA_WARDEN_LABEL")?,
            scope_label: get("SPIRA_SCOPE_LABEL")?,
            host: None,
            lc_client: None,
            skip_units: Vec::new(),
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

    fn unit_state(&self, verb: &str, unit: &str) -> Result<String, String> {
        match &self.host {
            Some(h) => h.unit_state(verb, unit),
            None => systemctl_state(&self.seams.systemctl, verb, unit),
        }
    }

    fn unit_listing(&self) -> Result<(), String> {
        match &self.host {
            Some(h) => h.unit_listing(),
            None => Ok(()),
        }
    }

    fn activation(&self) -> Result<Option<Activation>, String> {
        match &self.host {
            Some(h) => h.activation(),
            None => run_cmd_stdout(&self.seams.release, &["activating"])
                .and_then(|out| parse_activation(&out)),
        }
    }

    fn list_enable(&self) -> String {
        match &self.host {
            Some(h) => h.list_enable(),
            None => run_cmd(&self.seams.units_install, &["--list-enable"]),
        }
    }

    fn free_pct(&self, path: &str) -> Option<i64> {
        match &self.host {
            Some(h) => h.free_pct(path),
            None => free_pct(path),
        }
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

/// Free percent of a filesystem the way `df -kP` reports it: available over total, in 1 KiB
/// blocks, read in-process.
pub fn free_pct(path: &str) -> Option<i64> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: a zeroed statvfs is a valid out-parameter, and `c` is a NUL-terminated path.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let frsize = s.f_frsize as u128;
    let total = s.f_blocks as u128 * frsize / 1024;
    let avail = s.f_bavail as u128 * frsize / 1024;
    (total > 0).then(|| (avail * 100 / total) as i64)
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

// ──────────────────────────────────────────────────────────────────────────────
// Units: the ENABLE manifest is the desired set; systemctl is the observation.
// ──────────────────────────────────────────────────────────────────────────────

// `is-enabled`/`is-active` exit non-zero for the very states this asks about (a disabled
// unit, an inactive unit) — exit status alone cannot distinguish "disabled" from "systemctl
// could not tell you". systemctl's own contract is the discriminator: both verbs print one
// of a small set of known state words on stdout even on a non-zero exit; anything else
// (empty output, an error message, a missing binary) is genuinely unreadable.
/// The words `is-enabled` and `is-active` print for a unit they could tell about.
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

fn systemctl_state(systemctl: &str, verb: &str, unit: &str) -> Result<String, String> {
    let out = spira_config::bounded::bounded(systemctl)
        .args(["--user", verb, unit])
        .output()
        .map_err(|e| format!("{} {} {}: {}", systemctl, verb, unit, e))?;
    let word = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if is_state_word(&word) {
        return Ok(word);
    }
    let how = match out.status.code() {
        Some(124) => format!(
            "timed out after {}s",
            spira_config::bounded::CALL_TIMEOUT_SECS
        ),
        Some(c) => format!("exit status {}", c),
        None => "killed by a signal".to_string(),
    };
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(format!(
        "systemctl {} {}: {}; stdout {:?}; stderr {:?}",
        verb, unit, how, word, stderr
    ))
}

// ──────────────────────────────────────────────────────────────────────────────
// Declared overrides: a spira-ctrl suspension is desired state. The reconciler reads it
// every pass, never remedies what it covers, and reminds once when it falls due — it never
// lifts one.
// ──────────────────────────────────────────────────────────────────────────────

pub fn load_ctrl(cfg: &Config) -> spira_ctrl::CtrlData {
    spira_ctrl::read(&cfg.ctrl_path).unwrap_or_else(|e| {
        log_print(
            cfg,
            &format!(
                "reconciler: control file unreadable, no override honoured: {}",
                e
            ),
        );
        spira_ctrl::CtrlData::new()
    })
}

/// The suspension covering `unit`, as (subject, reason). A subject names a unit by its full
/// name, its name without the extension, or that without the instance suffix.
fn suspension_of(
    ctrl: &spira_ctrl::CtrlData,
    instance: &str,
    unit: &str,
) -> Option<(String, String)> {
    let subjects = [
        unit.to_string(),
        unit.rsplit_once('.')
            .map(|(b, _)| b.to_string())
            .unwrap_or_else(|| unit.to_string()),
        spira_ctrl::subject_of_masked_unit(unit, instance),
    ];
    subjects
        .into_iter()
        .find_map(|s| spira_ctrl::reason(ctrl, &s).map(|r| (s, r.to_string())))
}

#[derive(Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum Due {
    NotDue,
    Until(String),
    OwnerLanded(String),
}

/// A suspension is due when its `until` date has come, or its owner bead has landed.
fn reminder_due(owner: &str, until: Option<&str>, today: &str, owner_landed: bool) -> Due {
    if let Some(u) = until.filter(|u| *u <= today) {
        return Due::Until(u.to_string());
    }
    if owner_landed {
        return Due::OwnerLanded(owner.to_string());
    }
    Due::NotDue
}

fn owner_landed(cfg: &Config, owner: &str) -> bool {
    if owner.is_empty() {
        return false;
    }
    matches!(cfg.lc(&["show", owner]).and_then(|out| spira_store::lc_state::parse_show(&out)), Ok(Some(r)) if r.state == "LANDED")
}

fn reminder_body(subject: &str, why: &str, reason: &str, owner: &str) -> String {
    let owned = if owner.is_empty() {
        String::new()
    } else {
        format!(" Its owner is bead {owner}, the work expected to make the suspension unnecessary.")
    };
    format!(
        "## Note\n\nThe suspension of {subject} is due for review because {why}. It was recorded with this reason: {reason}.{owned}\n\n\
         The reconciler has not lifted the suspension and will not. Lift it with `ctrl resume {subject}`, or \
         extend it by suspending again with a new owner or --until.\n"
    )
}

/// One suspension that has fallen due and not been reminded of yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    pub marker: String,
    pub subject: String,
    pub why: String,
    pub mail: Mail,
}

/// Every suspension declared now (`live`, by marker) and those of them that are due and not in `sent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderPlan {
    pub live: std::collections::BTreeSet<String>,
    pub due: Vec<Reminder>,
}

pub fn plan_reminders(
    cfg: &Config,
    ctrl: &spira_ctrl::CtrlData,
    sent: &std::collections::BTreeSet<String>,
) -> ReminderPlan {
    let today = &cfg.now_iso[..cfg.now_iso.len().min(10)];
    let mut plan = ReminderPlan::default();
    for subject in ctrl.keys() {
        let Some((owner, until)) = spira_ctrl::declared(ctrl, subject) else {
            continue;
        };
        let marker = format!("{}|{}|{}", subject, owner, until.unwrap_or(""));
        plan.live.insert(marker.clone());
        if sent.contains(&marker) {
            continue;
        }
        if let Some(day) = until
            .filter(|u| *u > today)
            .and_then(|u| reconciler_engine::clock::epoch_of_iso(&format!("{u}T00:00:00Z")))
        {
            cfg.arm(day);
        }
        let why = match reminder_due(owner, until, today, owner_landed(cfg, owner)) {
            Due::NotDue => continue,
            Due::Until(u) => format!("its until date {} has come", u),
            Due::OwnerLanded(o) => format!("its owner bead {} has landed", o),
        };
        let reason = spira_ctrl::reason(ctrl, subject).unwrap_or("");
        let mail = Mail {
            mailbox: "concierge".into(),
            subject: format!("SUSPENSION: {} is due for review", subject),
            kind: "note".into(),
            default: None,
            class: None,
            bead: None,
            body: reminder_body(subject, &why, reason, owner),
        };
        plan.due.push(Reminder {
            marker,
            subject: subject.to_string(),
            why,
            mail,
        });
    }
    plan
}

fn unit_key(cfg: &Config, unit: &str) -> String {
    if unit == cfg.seams.store_unit {
        format!("store:{}", unit)
    } else if unit.ends_with(".timer") {
        format!("units-timer:{}", unit)
    } else {
        format!("units-daemon:{}", unit)
    }
}

fn observe_units(cfg: &Config) -> Vec<Check> {
    let manifest_names = cfg.list_enable();
    let unit_names: Vec<&str> = manifest_names
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let ctrl = load_ctrl(cfg);
    let mut checks = Vec::new();
    let mut to_read = Vec::new();
    for unit in unit_names
        .into_iter()
        .filter(|u| !cfg.skip_units.iter().any(|s| s == u))
    {
        if let Some((subject, reason)) = suspension_of(&ctrl, &cfg.instance, unit) {
            checks.push(Check {
                key: unit_key(cfg, unit),
                raw: RawStatus::Deliberate {
                    reason: format!("suspended ({}): {}", subject, reason),
                },
                remedy: Remedy::Escalate,
            });
            continue;
        }
        to_read.push(unit);
    }
    match cfg.unit_listing() {
        Err(e) => {
            checks.push(Check {
                key: "units:listing".into(),
                raw: RawStatus::Unobservable {
                    reason: format!("{e}; {} units not observed", to_read.len()),
                },
                remedy: Remedy::Escalate,
            });
            return checks;
        }
        Ok(()) => checks.push(Check {
            key: "units:listing".into(),
            raw: RawStatus::Satisfied,
            remedy: Remedy::Escalate,
        }),
    }
    let mut activation = None;
    for unit in to_read {
        let enabled = cfg.unit_state("is-enabled", unit);
        let active = cfg.unit_state("is-active", unit);
        let (enabled, active) = match (enabled, active) {
            (Ok(e), Ok(a)) => (e, a),
            (e, a) => {
                let reasons: Vec<String> = [e.err(), a.err()].into_iter().flatten().collect();
                checks.push(Check {
                    key: format!("units:{}", unit),
                    raw: RawStatus::Unobservable {
                        reason: reasons.join(" | "),
                    },
                    remedy: Remedy::Escalate,
                });
                continue;
            }
        };
        let is_enabled = enabled == "enabled";
        let is_active = active == "active";

        if unit == cfg.seams.store_unit {
            // Never restart the store: a gap here always
            // escalates, whatever it is — including "just not enabled", since even `enable`
            // with no restart risks nothing but is still a decision left to a person for the
            // one unit an automatic fix cannot safely guess wrong on.
            let raw = if is_active {
                RawStatus::Satisfied
            } else {
                RawStatus::Gap {
                    desired: "active".into(),
                    observed: active.clone(),
                    since_hint: None,
                }
            };
            checks.push(Check {
                key: format!("store:{}", unit),
                raw,
                remedy: Remedy::Escalate,
            });
            continue;
        }

        // The release's install list names only what should be enabled and running.
        let (want_enabled, want_active) = (true, true);

        if want_active && active == "activating" && !unit.ends_with(".timer") {
            let waiting = activation.get_or_insert_with(|| cfg.activation());
            let raw = match waiting {
                Err(e) => Some(RawStatus::Unobservable { reason: format!("{unit} is activating and whether a release activation waits on it is unknown: {e}") }),
                Ok(Some(a)) if a.units.iter().any(|u| u == unit) => Some(RawStatus::Deliberate { reason: format!("waiting on activation {}", a.sha) }),
                Ok(_) => None,
            };
            if let Some(raw) = raw {
                checks.push(Check {
                    key: unit_key(cfg, unit),
                    raw,
                    remedy: Remedy::Escalate,
                });
                continue;
            }
        }

        if unit.ends_with(".timer") {
            let raw = if is_enabled == want_enabled && is_active == want_active {
                RawStatus::Satisfied
            } else {
                RawStatus::Gap {
                    desired: format!("enabled={},active={}", want_enabled, want_active),
                    observed: format!("{},{}", enabled, active),
                    since_hint: None,
                }
            };
            // The only desired shape is "enabled and active", the only one with a remedy.
            let remedy = if want_enabled && want_active {
                Remedy::Command {
                    program: cfg.seams.systemctl.clone(),
                    args: vec![
                        "--user".into(),
                        "enable".into(),
                        "--now".into(),
                        unit.to_string(),
                    ],
                }
            } else {
                Remedy::Escalate
            };
            checks.push(Check {
                key: format!("units-timer:{}", unit),
                raw,
                remedy,
            });
            continue;
        }

        // A daemon row: several *.service rows were found
        // disabled, not merely stopped. An inactive-but-wanted-active daemon is started, never
        // restarted: it may be mid-job, and a restart would run that job's start a second time; an
        // active-but-not-enabled one wanted enabled is enabled WITHOUT --now, so a unit
        // already running is never bounced just to satisfy its enablement bit. Wanting a
        // daemon down is not a shape this bead's remedy list covers, so it always escalates.
        let raw = if is_active == want_active && is_enabled == want_enabled {
            RawStatus::Satisfied
        } else {
            RawStatus::Gap {
                desired: format!("enabled={},active={}", want_enabled, want_active),
                observed: format!("{},{}", enabled, active),
                since_hint: None,
            }
        };
        let remedy = if want_active && !is_active {
            Remedy::Command {
                program: cfg.seams.systemctl.clone(),
                args: vec!["--user".into(), "start".into(), unit.to_string()],
            }
        } else if want_enabled && !is_enabled {
            Remedy::Command {
                program: cfg.seams.systemctl.clone(),
                args: vec!["--user".into(), "enable".into(), unit.to_string()],
            }
        } else {
            Remedy::Escalate
        };
        checks.push(Check {
            key: format!("units-daemon:{}", unit),
            raw,
            remedy,
        });
    }
    checks
}

// ──────────────────────────────────────────────────────────────────────────────
// Cockpit: the operator's tmux server has its sessions and both dashboards, unless the
// absence of every @cockpit pane says `layout down` was run on purpose.
// ──────────────────────────────────────────────────────────────────────────────

/// Memo key of the server identity and change stamp the cockpit was last found satisfied under.
const COCKPIT_HELD: &str = "cockpit-held";

fn observe_cockpit(cfg: &Config) -> Check {
    // `layout down` records this: the operator dismissed the dashboards on purpose, and a
    // deliberate state is not a fault (law-a-deliberate-state-is-not-a-fault). `layout up`
    // clears it the moment it rebuilds anything, so this is stale for no longer than the next
    // time the operator — or this very remedy — asks for the cockpit.
    if cfg.spira_run.join("cockpit.down").exists() {
        return Check {
            key: "cockpit".into(),
            raw: RawStatus::Satisfied,
            remedy: Remedy::Escalate,
        };
    }

    let server = cfg.host.as_ref().and_then(|h| h.tmux_server());
    let down = match &server {
        Some(answer) => answer.is_none(),
        None => !run_cmd_ok(&cfg.seams.tmux, &["list-sessions"]),
    };
    if down {
        return Check {
            key: "cockpit".into(),
            raw: RawStatus::Gap {
                desired: "tmux server up".into(),
                observed: "no server".into(),
                since_hint: None,
            },
            remedy: rebuild_remedy(cfg),
        };
    }
    let satisfied = Check {
        key: "cockpit".into(),
        raw: RawStatus::Satisfied,
        remedy: Remedy::Escalate,
    };
    let want_dashboards = &cfg.cockpit_dashboards;
    // The stamp is read before the look, so a change during it is asked about again.
    let moved = std::fs::metadata(cockpit_hooks::stamp(&cfg.spira_run)).map_or_else(
        |_| "absent".to_string(),
        |m| format!("{}.{}", m.mtime(), m.mtime_nsec()),
    );
    let identity = server.flatten().map(|id| {
        format!(
            "{id}:{}:{}:{moved}",
            cfg.cockpit_sessions.join(","),
            want_dashboards.join(",")
        )
    });
    if let Some(identity) = &identity {
        if cfg.held_answer(COCKPIT_HELD).as_ref() == Some(identity) {
            return satisfied;
        }
        // Cleared before asking: an identity that comes back after a change is asked again.
        cfg.hold(COCKPIT_HELD, String::new());
    }

    let dash_session = match cfg.cockpit_sessions.first() {
        Some(s) => s.clone(),
        None => "brain".to_string(),
    };
    let mut sessions = cfg.cockpit_sessions.clone();
    sessions.push("cockpit".to_string());
    for s in &sessions {
        if !run_cmd_ok(&cfg.seams.tmux, &["has-session", "-t", &format!("={}", s)]) {
            return Check {
                key: "cockpit".into(),
                raw: RawStatus::Gap {
                    desired: "sessions present".into(),
                    observed: format!("session {} missing", s),
                    since_hint: None,
                },
                remedy: rebuild_remedy(cfg),
            };
        }
    }

    let tags_out = run_cmd(
        &cfg.seams.tmux,
        &[
            "list-panes",
            "-t",
            &format!("{}:0", dash_session),
            "-F",
            "#{@cockpit}",
        ],
    );
    let tags: Vec<&str> = tags_out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let missing = want_dashboards.iter().any(|d| !tags.contains(&d.as_str()));

    if missing {
        return Check {
            key: "cockpit".into(),
            raw: RawStatus::Gap {
                desired: want_dashboards.join(","),
                observed: tags.join(","),
                since_hint: None,
            },
            remedy: ensure_remedy(cfg),
        };
    }

    // Without every hook a later change could leave the held answer standing for ever.
    let hooks = run_cmd(&cfg.seams.tmux, &cockpit_hooks::SHOW);
    if let Some((name, _)) = cockpit_hooks::missing(&hooks, &cfg.spira_run).first() {
        return Check {
            key: "cockpit".into(),
            raw: RawStatus::Gap {
                desired: "cockpit change hooks".into(),
                observed: format!("hook {name} missing"),
                since_hint: None,
            },
            remedy: ensure_remedy(cfg),
        };
    }

    if let Some(identity) = identity {
        cfg.hold(COCKPIT_HELD, identity);
    }
    satisfied
}

/// No server, or a session gone: only `rebuild` can make a cockpit from nothing.
fn rebuild_remedy(cfg: &Config) -> Remedy {
    Remedy::Command {
        program: cfg.seams.rebuild.clone(),
        args: Vec::new(),
    }
}

/// Sessions up and a dashboard missing: `layout ensure` heals in place and respawns nothing
/// that is fine.
fn ensure_remedy(cfg: &Config) -> Remedy {
    Remedy::Command {
        program: cfg.seams.layout.clone(),
        args: vec!["ensure".into()],
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Production/Release: the checkout SPIRA_HOME names is the activated release, or main.
// Read-only — the production checkout is never written by this program.
// ──────────────────────────────────────────────────────────────────────────────

fn on_main_branch(cfg: &Config) -> Option<bool> {
    if let Some(branch) = cfg
        .host
        .as_ref()
        .and_then(|h| h.head_branch(Path::new(&cfg.spira_home)))
    {
        return Some(branch == "main");
    }
    if !Path::new(&cfg.spira_home)
        .ancestors()
        .any(|dir| dir.join(".git").exists())
    {
        return None;
    }
    let out = spira_config::bounded::bounded(&cfg.seams.git)
        .args(["-C", &cfg.spira_home, "rev-parse", "--abbrev-ref", "HEAD"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|s| s.trim() == "main")
}

fn observe_release(cfg: &Config) -> Check {
    let home_resolved = fs::canonicalize(&cfg.spira_home).ok();
    let on_main = on_main_branch(cfg);

    let target_resolved = (!cfg.releases_dir.as_os_str().is_empty())
        .then(|| cfg.releases_dir.join("current"))
        .and_then(|p| fs::canonicalize(p).ok());

    let at_target = match (&home_resolved, &target_resolved) {
        (Some(h), Some(t)) => h.starts_with(t) || h == t,
        _ => false,
    };
    // A checkout on main always satisfies this invariant, whatever the declared target — the
    // same escape hatch the pre-desired-state logic always had.
    let at_release = at_target || on_main == Some(true);

    if at_release {
        return Check {
            key: "release".into(),
            raw: RawStatus::Satisfied,
            remedy: Remedy::Escalate,
        };
    }
    if home_resolved.is_none() || on_main.is_none() {
        return Check {
            key: "release".into(),
            raw: RawStatus::Unobservable {
                reason: "checkout or branch unreadable".into(),
            },
            remedy: Remedy::Escalate,
        };
    }
    Check {
        key: "release".into(),
        raw: RawStatus::Gap {
            desired: "the active release".to_string(),
            observed: format!("{:?}", home_resolved.unwrap()),
            since_hint: None,
        },
        remedy: Remedy::Escalate,
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Disk: a free-space floor on every path configured, observed with df (plus podman's own
// idea of its storage root — never a guessed path). The root filesystem once held 2.6 GB free
// of 62 GB mid-round with every suite running 2x slower, and nothing noticed until it hit 100%
// and crashed the store. The remedy reaps the build output of landed worktrees (target-reap)
// and prunes dangling podman images and unattached volumes (the store's own directory is
// instead collected online by starting `dolt-store-gc.service` without waiting on it); if that still does not clear the
// floor, the streak escalates to the Concierge exactly like any other remedy that did not hold.
// ──────────────────────────────────────────────────────────────────────────────

/// The store's data directory and podman's storage root, beside the configured paths. A derived path that cannot be read (podman not installed, the
/// store in server mode elsewhere) is simply omitted — there is no declared expectation it exist.
fn default_disk_paths(cfg: &Config) -> Vec<String> {
    let mut paths = Vec::new();
    if !cfg.dolt_data.is_empty() {
        paths.push(cfg.dolt_data.clone());
    }
    let graph_root = podman_graph_root(cfg);
    if !graph_root.trim().is_empty() {
        paths.push(graph_root.trim().to_string());
    }
    paths
}

/// The store's data directory is RAM-backed: reaping build output and podman storage frees
/// nothing there, so its remedy is an online collection of the live store.
fn disk_remedy(cfg: &Config, path: &str) -> Remedy {
    if !cfg.dolt_data.is_empty() && Path::new(path) == Path::new(&cfg.dolt_data) {
        let args = [
            "--user",
            "start",
            "--no-block",
            cfg.seams.store_gc_unit.as_str(),
        ]
        .map(String::from)
        .to_vec();
        return Remedy::Command {
            program: cfg.seams.systemctl.clone(),
            args,
        };
    }
    let podman = |args: &[&str]| {
        (
            cfg.seams.podman.clone(),
            args.iter().map(|a| a.to_string()).collect(),
        )
    };
    Remedy::Sequence(vec![
        (cfg.seams.target_reap.clone(), Vec::new()),
        podman(&["image", "prune", "-f"]),
        podman(&["volume", "prune", "-f"]),
    ])
}

fn observe_disk(cfg: &Config) -> Vec<Check> {
    let floor_pct = cfg.disk_floor_pct;
    let mut paths = cfg.disk_paths.clone();
    paths.extend(default_disk_paths(cfg));
    let mut seen = HashSet::new();
    paths.retain(|p| seen.insert(p.clone()));

    let mut checks = Vec::new();
    for path in paths {
        let raw = match cfg.free_pct(&path) {
            None if cfg.disk_paths.contains(&path) => RawStatus::Unobservable {
                reason: format!("could not read free space for {}", path),
            },
            None => continue,
            Some(free) if free >= floor_pct as i64 => RawStatus::Satisfied,
            Some(free) => RawStatus::Gap {
                desired: format!(">= {}% free", floor_pct),
                observed: format!("{}% free", free),
                since_hint: None,
            },
        };
        let remedy = match raw {
            RawStatus::Gap { .. } => disk_remedy(cfg, &path),
            _ => Remedy::Escalate,
        };
        checks.push(Check {
            key: format!("disk:{}", path),
            raw,
            remedy,
        });
    }
    checks
}

/// Memo key of when `podman info` last failed.
const PODMAN_INFO_FAILED: &str = "podman-info-failed";

/// podman's storage root, or empty when podman is absent or did not answer. A named root is
/// held for good, being configuration; a failure only for the grace period.
fn podman_graph_root(cfg: &Config) -> String {
    // Disk and untagged-images observe on two threads: one of them asks.
    static ASKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ASKING.lock().unwrap_or_else(|p| p.into_inner());
    let failed_lately = cfg
        .held_answer(PODMAN_INFO_FAILED)
        .and_then(|at| at.parse::<u64>().ok())
        .is_some_and(|at| cfg.now_secs.saturating_sub(at) < cfg.grace_secs);
    if failed_lately {
        return String::new();
    }
    let root = cfg.remembered(Some("podman-graph-root".to_string()), || {
        Some(run_cmd(
            &cfg.seams.podman,
            &["info", "--format", "{{.Store.GraphRoot}}"],
        ))
        .filter(|r| !r.trim().is_empty())
    });
    root.unwrap_or_else(|| {
        cfg.hold(PODMAN_INFO_FAILED, cfg.now_secs.to_string());
        String::new()
    })
}

fn images_stamp(graph_root: &str) -> Option<String> {
    let mut stamps: Vec<String> = std::fs::read_dir(graph_root.trim())
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with("-images"))
        .filter_map(|e| {
            let m = std::fs::metadata(e.path().join("images.json")).ok()?;
            Some(format!(
                "{}:{}.{}:{}",
                e.file_name().to_string_lossy(),
                m.mtime(),
                m.mtime_nsec(),
                m.len()
            ))
        })
        .collect();
    stamps.sort();
    (!stamps.is_empty()).then(|| stamps.join(","))
}

/// What moves when the store's images do, from stats alone: the image indexes, else the root's
/// own mtime. A root that cannot be stat'ed is counted once per grace period.
fn storage_stamp(cfg: &Config, graph_root: &str) -> String {
    images_stamp(graph_root)
        .or_else(|| {
            std::fs::metadata(graph_root.trim())
                .ok()
                .map(|m| format!("root:{}.{}", m.mtime(), m.mtime_nsec()))
        })
        .unwrap_or_else(|| format!("unstatable:{}", cfg.now_secs / cfg.grace_secs.max(1)))
}

/// The positive control on testenv's own image cleanup: a store holding more dangling
/// images than the configured bound is a gap, escalated, because the disk under it fills
/// silently otherwise. No podman storage root (podman absent) is no check, as for the disk.
pub fn observe_untagged_images(cfg: &Config) -> Vec<Check> {
    let podman = &cfg.seams.podman;
    let root = podman_graph_root(cfg);
    if root.trim().is_empty() {
        return Vec::new();
    }
    let key = format!("untagged:{root}:{}", storage_stamp(cfg, &root));
    let counted = cfg.remembered(Some(key), || {
        let o = spira_config::bounded::bounded(podman)
            .args(["images", "--quiet", "--filter", "dangling=true"])
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        Some(
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
                .to_string(),
        )
    });
    let raw = match counted.and_then(|n| n.parse::<u64>().ok()) {
        Some(n) => {
            if n <= cfg.untagged_images_max {
                RawStatus::Satisfied
            } else {
                RawStatus::Gap {
                    desired: format!("<= {} untagged images", cfg.untagged_images_max),
                    observed: format!("{n} untagged images"),
                    since_hint: None,
                }
            }
        }
        None => RawStatus::Unobservable {
            reason: "podman could not list its dangling images".into(),
        },
    };
    vec![Check {
        key: "images:untagged".into(),
        raw,
        remedy: Remedy::Escalate,
    }]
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

/// The units the installer declares and this pass judges.
pub fn declared_units(cfg: &Config) -> Vec<String> {
    cfg.list_enable()
        .lines()
        .map(str::trim)
        .filter(|u| !u.is_empty() && !cfg.skip_units.iter().any(|s| s == u))
        .map(String::from)
        .collect()
}

fn wait_live<'a>(
    cfg: &Config,
    lc: &'a dyn Fn(&[&str]) -> Result<String, String>,
    send: &'a dyn Fn(&Mail) -> Result<(), String>,
    file: &'a dyn Fn(&hold_sweep::Filing) -> Result<String, String>,
    arm: &'a dyn Fn(u64),
) -> hold_sweep::Live<'a> {
    hold_sweep::Live {
        lc,
        send,
        file,
        arm,
        mail_root: cfg.mail_root.clone(),
        run: cfg.spira_run.clone(),
        actor: "reconciler".to_string(),
        now: cfg.now_secs,
        deadline_secs: cfg.hold_diagnosis_deadline_secs,
        fallback: cfg.hold_diagnosis_fallback,
        call_labels: String::new(),
    }
}

/// The waits whose recorded time has passed and whose bead the no-progress breaker has not tripped.
pub fn elapsed_waits(cfg: &Config) -> Result<Vec<rows::duties::ElapsedWait>, String> {
    let (claims, minutes) = cfg.breaker.clone()?;
    let breaker = holds::Breaker::new(claims, minutes)?;
    let (lc, send, file, arm) = (
        |argv: &[&str]| cfg.lc(argv),
        |m: &Mail| cfg.send_mail(m),
        |f: &hold_sweep::Filing| cfg.file_bead(f),
        |at: u64| cfg.arm(at),
    );
    let mut live = wait_live(cfg, &lc, &send, &file, &arm);
    let mut out = Vec::new();
    for hold in live.holds_of(holds::Kind::Wait)? {
        let Some(holds::Action::LiftWait { until }) =
            holds::decide(cfg.now_secs, &hold, None, None)
        else {
            continue;
        };
        if holds::Env::exits(&mut live, &hold.bead)
            .is_ok_and(|exits| breaker.tripped(&exits).is_none())
        {
            out.push(rows::duties::ElapsedWait {
                bead: hold.bead,
                until,
            });
        }
    }
    Ok(out)
}

/// One elapsed wait lifted; a bead that has ended since is as lifted as it can be.
pub fn lift_wait(cfg: &Config, wait: &rows::duties::ElapsedWait) {
    let (lc, send, file, arm) = (
        |argv: &[&str]| cfg.lc(argv),
        |m: &Mail| cfg.send_mail(m),
        |f: &hold_sweep::Filing| cfg.file_bead(f),
        |at: u64| cfg.arm(at),
    );
    let mut live = wait_live(cfg, &lc, &send, &file, &arm);
    let hold = holds::Hold {
        bead: wait.bead.clone(),
        kind: holds::Kind::Wait,
        since: None,
        detail: None,
        actor: None,
    };
    if let Err(e) = holds::Env::act(
        &mut live,
        &hold,
        &holds::Action::LiftWait { until: wait.until },
    ) {
        log_print(
            cfg,
            &format!("reconciler: holds: lift of {} failed: {e}", wait.bead),
        );
    }
}

fn observe_queue_lock_age(cfg: &Config) -> Vec<Check> {
    let mut checks = Vec::new();
    for repo_name in queue_repo_names(&cfg.queue_dir) {
        let lock_path = cfg.queue_dir.join(&repo_name).join("lock");
        if !lock_path.exists() {
            continue;
        }
        let file = match fs::File::open(&lock_path) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let held = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0;
        if !held {
            // We took the lock ourselves — nobody else holds it. Release at once.
            unsafe {
                flock(file.as_raw_fd(), 8 /* LOCK_UN */)
            };
            continue;
        }
        let beat_path = cfg.queue_dir.join(&repo_name).join("lock.beat");
        let mtime = [&lock_path, &beat_path]
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .filter_map(|m| m.modified().ok())
            .filter_map(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .max();
        let raw = match mtime {
            None => RawStatus::Unobservable {
                reason: "lock file mtime unreadable".into(),
            },
            Some(mt) => {
                let age = cfg.now_secs.saturating_sub(mt);
                if age <= cfg.preflight_wall_secs {
                    cfg.arm(mt + cfg.preflight_wall_secs + 1);
                }
                if age > cfg.preflight_wall_secs {
                    RawStatus::Gap {
                        desired: format!("< {}s", cfg.preflight_wall_secs),
                        observed: format!("{}s", age),
                        since_hint: Some(mt),
                    }
                } else {
                    RawStatus::Satisfied
                }
            }
        };
        checks.push(Check {
            key: format!("queue-lock-age:{}", repo_name),
            raw,
            remedy: Remedy::Escalate,
        });
    }
    checks
}

// ──────────────────────────────────────────────────────────────────────────────
// Junk rows: a READY lifecycle row whose id is no bead in the store (prose and fixture
// keys). Unreadable store or machine is unobservable, never an empty store — an empty
// reading must not drop every row.
// ──────────────────────────────────────────────────────────────────────────────

const JUNK_ROW_PREFIX: &str = "junk-row:";

fn junk_row_ids(rows: &[spira_store::lc_state::Row], store_ids: &HashSet<String>) -> Vec<String> {
    rows.iter()
        .filter(|r| r.state == "READY" && !store_ids.contains(&r.bead_id))
        .map(|r| r.bead_id.clone())
        .collect()
}

const JUNK_IDS_PER_READ: usize = 100;

/// Which of `ids` the store holds a bead for: one bounded `content list --id` read per chunk.
fn store_bead_ids(cfg: &Config, ids: &[String]) -> Result<HashSet<String>, String> {
    let mut known = HashSet::new();
    for chunk in ids.chunks(JUNK_IDS_PER_READ) {
        let out = cfg.lc(&[
            "content",
            "list",
            "--all",
            "--brief",
            "--json",
            "--limit",
            "0",
            "--id",
            &chunk.join(","),
        ])?;
        let rows: Vec<serde_json::Value> = serde_json::from_str(out.trim())
            .map_err(|e| format!("content list: unparsable json: {e}"))?;
        known.extend(
            rows.iter()
                .filter_map(|r| r.get("id").and_then(|v| v.as_str()).map(String::from)),
        );
    }
    if known.is_empty() && !ids.is_empty() {
        return Err(format!("the store knows none of {} READY ids", ids.len()));
    }
    Ok(known)
}

fn observe_junk_rows(cfg: &Config) -> Vec<Check> {
    let unobservable = |reason: String| {
        vec![Check {
            key: "junk-row".into(),
            raw: RawStatus::Unobservable { reason },
            remedy: Remedy::Escalate,
        }]
    };
    let rows = match cfg
        .lc(&["list", "--state", "READY"])
        .and_then(|out| spira_store::lc_state::parse_rows(&out))
    {
        Ok(rows) => rows,
        Err(e) => return unobservable(e),
    };
    let ids: Vec<String> = rows.iter().map(|r| r.bead_id.clone()).collect();
    let store_ids = match store_bead_ids(cfg, &ids) {
        Ok(ids) => ids,
        Err(e) => return unobservable(e),
    };
    let junk = junk_row_ids(&rows, &store_ids);
    if !junk.is_empty() {
        log_print(
            cfg,
            &format!(
                "reconciler: invariant junk-row: {} READY row(s) read, {} without a bead",
                rows.len(),
                junk.len()
            ),
        );
    }
    junk.into_iter()
        .map(|id| Check {
            key: format!("{}{}", JUNK_ROW_PREFIX, id),
            raw: RawStatus::Gap {
                desired: "a bead in the store".into(),
                observed: "lifecycle row with no bead".into(),
                since_hint: None,
            },
            remedy: Remedy::Command {
                program: cfg.seams.spira_lc.clone(),
                args: vec![
                    "drop".into(),
                    id,
                    "reconciler: READY lifecycle row whose id is no bead in the store".into(),
                    "reconciler".into(),
                ],
            },
        })
        .collect()
}

// ──────────────────────────────────────────────────────────────────────────────
// Epic edges: a blocks edge onto an open epic can never clear, because an epic closes only
// when its children do. The remedy rewrites it as parent-child.
// ──────────────────────────────────────────────────────────────────────────────

const EPIC_EDGE_PREFIX: &str = "epic-blocks:";

fn epic_edge_pairs(out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.to_string(), w.next()?.to_string()))
        })
        .collect()
}

/// The JSON object a `plan` verb printed, skipping any notice lines before it.
fn plan_json(out: &str) -> Result<serde_json::Value, String> {
    out.char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || out.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| serde_json::from_str(&out[i..]).ok())
        .ok_or_else(|| {
            format!(
                "plan: no JSON in {:?}",
                out.chars().take(120).collect::<String>()
            )
        })
}

#[derive(Deserialize)]
enum EdgeKind {
    #[serde(rename = "blocks")]
    Blocks,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct PlanEdge {
    issue_id: String,
    depends_on_id: String,
    #[serde(rename = "type")]
    kind: EdgeKind,
}

/// `<child> <epic>` per open epic with a `blocks` edge from a dependent, from the store's planning reads.
fn epic_edges_read(cfg: &Config) -> Result<String, String> {
    let epics = plan_json(&cfg.lc(&["plan", "items", "--type", "epic", "--open"])?)?;
    let ids: Vec<&str> = epics["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["id"].as_str())
        .collect();
    let mut out = String::new();
    for chunk in ids.chunks(100) {
        let edges =
            plan_json(&cfg.lc(&["plan", "edges", "--ids", &chunk.join(","), "--dependents"])?)?;
        let edges: Vec<PlanEdge> = serde_json::from_value(edges["edges"].clone())
            .map_err(|e| format!("plan edges: {e}"))?;
        for e in edges.iter().filter(|e| matches!(e.kind, EdgeKind::Blocks)) {
            out.push_str(&format!("{} {}\n", e.issue_id, e.depends_on_id));
        }
    }
    Ok(out)
}

fn observe_epic_edges(cfg: &Config) -> Vec<Check> {
    let out = match epic_edges_read(cfg) {
        Ok(out) => out,
        Err(reason) => {
            return vec![Check {
                key: "epic-blocks-edge".into(),
                raw: RawStatus::Unobservable { reason },
                remedy: Remedy::Escalate,
            }]
        }
    };
    epic_edge_pairs(&out)
        .into_iter()
        .map(|(child, epic)| Check {
            key: format!("{}{}:{}", EPIC_EDGE_PREFIX, child, epic),
            raw: RawStatus::Gap {
                desired: "a parent-child edge onto an epic".into(),
                observed: format!("{} blocked by open epic {}", child, epic),
                since_hint: None,
            },
            remedy: Remedy::Command {
                program: cfg.seams.bead.clone(),
                args: vec!["dep".into(), "convert".into(), child, epic],
            },
        })
        .collect()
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

fn observe_main_health(cfg: &Config) -> Vec<Check> {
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
// What the engine's host reads besides its rows: the hold sweep and the suspension reminders.
// ──────────────────────────────────────────────────────────────────────────────

pub fn world_halted(cfg: &Config) -> bool {
    cfg.spira_run.join("world.halted").exists()
}

pub const REMEDIES_LANE: &str = "remedies";

/// Why a pass must take no step: the world is halted, or the remedies lane is stopped on every
/// registered repo (cutover mode holds it while the halt stamp is lifted).
fn held(cfg: &Config) -> Option<String> {
    if world_halted(cfg) {
        return Some("reconciler: skipped — world is halted".to_string());
    }
    spira_config::scoped_stop::skip_if_stopped_registered(
        &cfg.spira_run,
        "reconciler",
        REMEDIES_LANE,
    )
    .unwrap_or_else(|e| Some(format!("reconciler: refused — {e}")))
}

/// Everything one pass reads, for a caller that decides elsewhere.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub now_secs: u64,
    pub halted: bool,
    pub reminders: ReminderPlan,
    pub holds: HoldsReport,
    /// The earliest epoch second after `now_secs` at which something this pass saw only time will change, if any.
    #[serde(default)]
    pub due_secs: Option<u64>,
}

/// The suspensions due a reminder. `reminded` is the set of reminders already sent.
pub fn observe_reminders(
    cfg: &Config,
    reminded: &std::collections::BTreeSet<String>,
) -> Observation {
    if let Some(why) = held(cfg) {
        log_print(cfg, &why);
        return Observation {
            now_secs: cfg.now_secs,
            halted: true,
            ..Observation::default()
        };
    }
    let reminders = plan_reminders(cfg, &load_ctrl(cfg), reminded);
    Observation {
        now_secs: cfg.now_secs,
        halted: false,
        reminders,
        holds: HoldsReport::default(),
        due_secs: cfg.next_deadline(),
    }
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
        reminders: ReminderPlan::default(),
        holds: sweep_holds(cfg),
        due_secs: cfg.next_deadline(),
    }
}

