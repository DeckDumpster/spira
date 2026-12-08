//! Every threshold and path the sweep reads, with the bash's own defaults. `process::sweep_cfg`
//! builds it; everything downstream takes it by reference.

use std::path::PathBuf;

pub struct Cfg {
    pub spira_run: PathBuf,
    /// Where the scheduler keeps the cockpit document; none without a runtime directory.
    pub cockpit_view_dir: Option<PathBuf>,
    /// The REAL `spira/` install directory (where `lib.sh` and its siblings actually live),
    /// found via `process::lib_sh_dir` — never `$SPIRA_HOME`, which a
    /// caller may point elsewhere for data purposes while still expecting lib.sh's actual
    /// code (sp-lnmbq: the idle-while-ready fixture does exactly this).
    pub lib_sh_dir: String,
    pub db: String,
    pub home_repo: String,
    pub ask_label: String,

    pub snap_stale_s: i64,
    /// The scheduler's control socket, whose status says whether the cockpit is being written;
    /// empty reads as no answer.
    pub scheduler_socket: PathBuf,
    /// The broker whose `cockpit/snapshot` the sweep reads.
    pub broker_socket: PathBuf,
    pub gate_window_s: i64,
    pub gate_silence_window_s: i64,
    pub gate_deadline_s: i64,
    pub gate_log: Option<PathBuf>,
    pub noverdict_window_s: i64,
    pub noverdict_max: i64,
    pub yield_window_s: i64,
    pub yield_dir: PathBuf,
    pub disk_warn_pct: i64,
    pub mem_warn_mb: i64,
    pub meminfo_path: PathBuf,
    pub failed_units_warn_mins: i64,
    pub cpu_throttle_units: Vec<String>,
    pub cpu_throttle_warn_pct: i64,
    pub cpu_throttle_min_periods: i64,
    pub cgroup_root: String,
    /// The per-unit samples the last pass left in its caller's carry.
    pub cpu_throttle_prev: std::collections::BTreeMap<String, crate::cpu_throttle::Sample>,
    pub unsent_warn_h: i64,
    pub closed_stranded_warn_h: i64,
    pub drain_warn_mins: i64,
    pub idle_while_ready_n: usize,
    pub units: std::sync::Arc<dyn runtime::units::Units>,

    pub prompt_file: Option<PathBuf>,
    pub lapsed_dir: Option<PathBuf>,
    pub lapsed_marker: Option<PathBuf>,
    pub throttle_stamp: Option<PathBuf>,
    pub queue_throttle_override: String,

    /// The store's client: bd's rows through its content door.
    pub lc: spira_store::lc_call::LcClient,
}

impl Cfg {
    pub fn prompt_file(&self) -> PathBuf {
        self.prompt_file
            .clone()
            .unwrap_or_else(|| self.spira_run.join("ops-sweep-prompt.txt"))
    }
    pub fn lapsed_dir(&self) -> PathBuf {
        self.lapsed_dir
            .clone()
            .unwrap_or_else(|| self.spira_run.join("lapsed"))
    }
    pub fn lapsed_marker(&self) -> PathBuf {
        self.lapsed_marker
            .clone()
            .unwrap_or_else(|| self.spira_run.join("lapsed.swept"))
    }
    pub fn throttle_stamp(&self) -> PathBuf {
        self.throttle_stamp
            .clone()
            .unwrap_or_else(|| self.spira_run.join("queue-throttled"))
    }
    pub fn gate_log(&self) -> PathBuf {
        self.gate_log
            .clone()
            .unwrap_or_else(|| self.spira_run.join("gate.log"))
    }
}

#[cfg(test)]
impl Cfg {
    /// A sweep config over `d` with every threshold at a plain value, every path inside `d`, and
    /// no live store, unit or binary behind it.
    pub fn fixture(d: &std::path::Path) -> Cfg {
        Cfg {
            spira_run: d.to_path_buf(),
            cockpit_view_dir: Some(d.join("view")),
            lib_sh_dir: String::new(),
            db: "db".into(),
            home_repo: "spira".into(),
            ask_label: "needs-operator".into(), // literal-ok: test fixture
            snap_stale_s: 60,
            scheduler_socket: PathBuf::new(),
            broker_socket: d.join("broker.sock"),
            gate_window_s: 21600,
            gate_silence_window_s: 3600,
            gate_deadline_s: 300,
            gate_log: None,
            noverdict_window_s: 172800,
            noverdict_max: 3,
            yield_window_s: 86400,
            yield_dir: d.join("gate-yield"),
            disk_warn_pct: 90,
            mem_warn_mb: 1500,
            meminfo_path: PathBuf::from(format!("{}/meminfo", system_paths::PROC)),
            failed_units_warn_mins: 15,
            cpu_throttle_units: Vec::new(),
            cpu_throttle_warn_pct: 5,
            cpu_throttle_min_periods: 100,
            cgroup_root: system_paths::SYS_FS_CGROUP.into(),
            cpu_throttle_prev: Default::default(),
            unsent_warn_h: 24,
            closed_stranded_warn_h: 48,
            drain_warn_mins: 15,
            idle_while_ready_n: 5,
            units: std::sync::Arc::new(runtime::units::ScriptedUnits::new(std::sync::Arc::new(
                runtime::ports::VirtualClock::new(0),
            ))),
            prompt_file: None,
            lapsed_dir: None,
            lapsed_marker: None,
            throttle_stamp: None,
            queue_throttle_override: String::new(),
            lc: spira_store::lc_call::LcClient::socket("does/not/exist/lc.sock"),
        }
    }
}
