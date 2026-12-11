//! The world every task group reads: its configuration, the lifecycle store's door, and the
//! observe's bound on store calls. What only one group asks of it lives with that group.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

/// The key of the slots sampling cadence: the flow watcher reads the samples the cockpit's slow tier writes at it.
pub const SLOTS_CADENCE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub run_dir: PathBuf,
    /// `SPIRA_CR_TZ` and `SPIRA_CR_OPEN_HOUR` as configured; each is empty while unset.
    pub cr_tz: String,
    pub cr_open_hour: String,
    pub queue_dir: PathBuf,
    pub repo_map: PathBuf,
    pub home_repo: String,
    pub lc_socket: PathBuf,
    /// The runtime's control socket, which `scheduler status` is asked on.
    pub control_socket: PathBuf,
    pub proc_dir: PathBuf,
    pub mail: PathBuf,
    pub ask_label: String,
    pub wiki: PathBuf,
    /// `SPIRA_OVERRIDES`: where operator override specs are declared.
    pub overrides_dir: PathBuf,
    /// Where the cockpit ops document is kept (`spira_config::cockpit_view_dir`); empty without a runtime directory.
    pub cockpit_view_dir: PathBuf,
    pub metrics_endpoint: Option<String>,
    pub scope_label: String,
    /// Events per hour the queue stage must keep up; `None` when the operator declares none.
    pub velocity_floor: Option<f64>,
    /// Seconds a bead may stay SUBMITTED before review is overdue; `None` when none is declared.
    pub dwell_limit: Option<u64>,
    pub export_bin: String,
    /// The batch machine is served from the control store, so a round the store does not hold is stale.
    pub batches_on_store: bool,
    /// When set, every store call of an observe shares this bound: (started, total).
    pub observe_bound: Option<(std::time::Instant, std::time::Duration)>,
    /// Git program for the landing-ref and log reads; `None` is `git` on `PATH`.
    pub git_bin: Option<PathBuf>,
    /// Where the host round slot file lives; `None` reads as no host round.
    pub host_slot_dir: Option<PathBuf>,
    /// The clock the observe's bound and phase seconds run on, and how its worker is waited for.
    pub time: ObserveTime,
}

type NowFn = Arc<dyn Fn() -> std::time::Instant + Send + Sync + std::panic::RefUnwindSafe>;
type LapseFn = Arc<dyn Fn(std::time::Duration) + Send + Sync + std::panic::RefUnwindSafe>;

/// Real time unless a test holds it: `now` is the instant, and `lapse` stands in for waiting out a span on the worker, after which the worker is looked at once.
#[derive(Clone, Default)]
pub struct ObserveTime {
    pub now: Option<NowFn>,
    pub lapse: Option<LapseFn>,
}

impl std::fmt::Debug for ObserveTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObserveTime")
    }
}

impl PartialEq for ObserveTime {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for ObserveTime {}

impl ObserveTime {
    pub fn now(&self) -> std::time::Instant {
        self.now
            .as_ref()
            .map_or_else(std::time::Instant::now, |f| f())
    }

    pub fn since(&self, at: std::time::Instant) -> std::time::Duration {
        self.now().saturating_duration_since(at)
    }

    pub fn wait<T>(
        &self,
        rx: &std::sync::mpsc::Receiver<T>,
        span: std::time::Duration,
    ) -> Option<T> {
        match &self.lapse {
            Some(lapse) => {
                lapse(span);
                rx.try_recv().ok()
            }
            None => rx.recv_timeout(span).ok(),
        }
    }
}

pub struct MapRow {
    pub name: String,
    pub path: String,
    pub land: String,
}

pub fn map_rows(text: &str) -> Vec<MapRow> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('|').map(str::trim).collect();
            (f.len() >= 3 && !f[0].is_empty()).then(|| MapRow {
                name: f[0].into(),
                path: f[1].into(),
                land: f[2].into(),
            })
        })
        .collect()
}

/// `f` on a worker, abandoned when it has not answered within `left`: `None`.
pub fn run_within<T: Send + 'static>(
    left: std::time::Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    run_within_noting(&ObserveTime::default(), left, None, f, || {})
}

/// `run_within`, calling `note` once if `f` has not answered after `early` (when that is inside `left`).
pub fn run_within_noting<T: Send + 'static>(
    time: &ObserveTime,
    left: std::time::Duration,
    early: Option<std::time::Duration>,
    f: impl FnOnce() -> T + Send + 'static,
    note: impl FnOnce(),
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let task = spira_store::lc_call::current_task();
    let tally = spira_config::bounded::tally();
    std::thread::spawn(move || {
        let _ = tx.send(spira_config::bounded::in_tally(tally, || {
            spira_store::lc_call::as_task_of(task.as_deref(), f)
        }));
    });
    match early.filter(|e| *e < left) {
        Some(early) => match time.wait(&rx, early) {
            Some(answer) => Some(answer),
            None => {
                note();
                time.wait(&rx, left - early)
            }
        },
        None => time.wait(&rx, left),
    }
}

/// One call to the control store through the shared client, which sends it again through a restart.
pub fn lc_call(socket: &Path, argv: &[&str]) -> Result<String, spira_store::lc_call::LcError> {
    spira_store::lc_call::LcClient::socket(socket).answer(argv)
}

/// One store call held to what is left of its observe's bound; an absent store, a silent one, or no time left,
/// answers `store unavailable`, which an observe's snapshot carries as its `why`.
pub fn lc_bounded(
    client: &spira_store::lc_call::LcClient,
    total: std::time::Duration,
    spent: std::time::Duration,
    argv: &[&str],
    stdin: Option<&str>,
) -> Result<String, String> {
    use spira_store::lc_call::LcError;
    let left = total.saturating_sub(spent);
    if left.is_zero() {
        return Err(format!(
            "store unavailable: tried for {} s, the observe's bound, before spira-lc {}",
            total.as_secs(),
            argv.join(" ")
        ));
    }
    let client = client.at_most(left);
    let reply = match stdin {
        Some(body) => client.call_stdin(argv, body),
        None => client.call(argv),
    };
    reply.and_then(|r| r.into_answer()).map_err(|e| match e {
        LcError::NotRunning(m) | LcError::Fault(m) => format!("store unavailable: {m}"),
        LcError::ReadEnded(m) => format!("read ended at the store's read limit: {m}"),
        e => e.to_string(),
    })
}

pub fn strings(v: &Value) -> Vec<String> {
    let parsed = v
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    parsed
        .as_ref()
        .unwrap_or(v)
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

impl World {
    /// One spira-lc call, held to the observe's bound when it has one; an error names the command
    /// and what the store said.
    pub fn lc_named(&self, argv: &[&str]) -> Result<String, String> {
        if let Some((began, total)) = self.observe_bound {
            return lc_bounded(
                &spira_store::lc_call::LcClient::socket(&self.lc_socket),
                total,
                self.time.since(began),
                argv,
                None,
            );
        }
        lc_call(&self.lc_socket, argv).map_err(|e| {
            format!(
                "spira-lc {} failed: {}",
                argv.join(" "),
                e.to_string().trim()
            )
        })
    }

    /// A lifecycle `list` from the store view when this process keeps one (a stale view refuses, it
    /// does not fall through to the store), else [`Self::lc_named`].
    pub fn lc_listed(&self, argv: &[&str]) -> Result<String, String> {
        match store_view::held_list(argv) {
            Some(held) => held.map_err(|e| e.to_string()),
            None => self.lc_named(argv),
        }
    }

    pub fn lc_json(&self, argv: &[&str]) -> Result<Value, String> {
        let held = match self.observe_bound {
            Some((began, total)) if store_view::shared().is_some() => {
                let owned: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
                let left = total.saturating_sub(self.time.since(began));
                run_within(left, move || store_view::held_read(&owned.iter().map(String::as_str).collect::<Vec<_>>()))
                    .ok_or_else(|| format!("store unavailable: the view's answer to spira-lc {} was not ready in the observe's bound of {} s", argv.join(" "), total.as_secs()))?
            }
            _ => store_view::held_read(argv),
        };
        let text = match held {
            Some(held) => held.map_err(|e| e.to_string())?,
            None if self.observe_bound.is_some() => self.lc_named(argv)?,
            None => lc_call(&self.lc_socket, argv).map_err(|e| e.to_string())?,
        };
        serde_json::from_str(&text).map_err(|e| format!("{} unparsed: {e}", argv[0]))
    }
}
