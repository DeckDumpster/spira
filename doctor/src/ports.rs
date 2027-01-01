//! Everything doctor's checks need from the world, as a trait (README.md "How it works").
//! `real.rs` implements it against the host: a one-shot `conf.sh`+`lib.sh` seam (the same
//! technique `skew` and `queue` use) captures every derived config value
//! once at startup, then each check reads it plus does its own probe, read-only except one reserved probe event (systemctl,
//! `bd`, a TCP connect, a file's mtime). `tests.rs`'s `Fake` returns canned data per check.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use spira_config::fact_kind::FactKind;

/// `dolt_mode` / `dolt_server_host` / `dolt_server_port` from a store's `metadata.json`.
#[derive(Debug, Clone, Default)]
pub struct StoreMeta {
    pub dolt_mode: Option<String>,
    pub dolt_server_host: String,
    pub dolt_server_port: Option<u16>,
}

pub trait World {
    /// A value `conf.sh` derived (or a bare process env var it passed through), captured
    /// once at startup.
    fn env(&self, k: &str) -> Option<String>;

    /// `command -v <name>` on the launcher's PATH; the resolved path when found.
    fn which(&self, name: &str) -> Option<PathBuf>;
    /// `[ -x <p> ]` — a literal executable-file test, never a PATH search (bash's own `go`
    /// candidate loop uses this, not `command -v`, for every candidate but the last).
    fn is_executable_file(&self, p: &str) -> bool;

    /// Every program the running release's workspace declares; Err says why it cannot be read.
    fn spira_programs(&self) -> Result<Vec<String>, String>;

    /// `release status` -> combined stdout.
    fn release_status(&self) -> String;

    /// `spira-config validate <toml>` -> Ok, or Err(combined output) when it fails to run
    /// or the document does not validate.
    fn spira_config_validate(&self, toml_path: &Path) -> Result<(), String>;

    /// `find <dir> -maxdepth 2 -name '*.md'`, each path relative to `dir`.
    fn find_md_files(&self, dir: &Path) -> Vec<String>;

    /// `overrides.sh doctor` -> Ok on exit 0, Err(its stdout, one problem per line) otherwise.
    fn overrides_doctor(&self) -> Result<String, String>;

    // ---- lib.sh repository-map seam (never re-derived; see skew/DESIGN.md §2 for the same rule) ----
    fn repo_names(&self) -> Vec<String>;
    fn repo_field(&self, name: &str, field: &str) -> Option<String>;
    /// Whether `base` (a ref of the checkout at `path`) carries a `Cargo.toml` within two levels.
    fn ref_has_cargo_toml_within(&self, path: &Path, base: &str) -> bool;
    /// `gate --home <home> --definition --json <name>` -> the typed answer, or Err(why it could
    /// not resolve — printed as `<unresolved: ...>`).
    fn gate_definition(
        &self,
        home: &Path,
        name: &str,
    ) -> Result<spira_config::gate_source::DefinitionAnswer, String>;

    // ---- store ----
    fn dir_exists(&self, p: &Path) -> bool;
    fn file_exists(&self, p: &Path) -> bool;
    /// The text of a file, or None when it is absent or unreadable.
    fn read_file(&self, p: &Path) -> Option<String>;
    /// `timeout 60 spira-lc content list --limit 1 --json` -> Ok(json) or Err(combined output).
    fn bd_list(&self, timeout_secs: u64) -> Result<String, String>;
    fn read_store_meta(&self, metadata_json: &Path) -> Option<StoreMeta>;
    fn systemd_user_is_active(&self, unit: &str) -> bool;
    /// `systemctl --user show <unit> -p <property> --value`; None when it could not be asked.
    fn systemd_user_property(&self, unit: &str, property: &str) -> Option<String>;
    /// The `ActiveState` of a system unit; `inactive` for one that is not installed, None when
    /// systemd could not be asked.
    fn systemd_system_state(&self, unit: &str) -> Option<String>;
    fn tcp_connect(&self, host: &str, port: u16) -> bool;
    /// What `dolt config --global --get metrics.disabled` answered. A read that did not finish
    /// is `Unreadable`, never `NotTrue`: it fails on its own terms.
    fn dolt_metrics_disabled(&self) -> MetricsFlag;
    /// Files in `~/.dolt/eventsData` — every dolt CLI start scans them.
    fn dolt_events_count(&self) -> usize;
    /// Whether `root` logs in to the server at `host:port` with an empty password; `None` when
    /// the probe could not run (no dolt client, server unreachable).
    fn dolt_root_passwordless(&self, host: &str, port: u16) -> Option<bool>;

    // ---- events probe ----
    /// The first bead id `content list --limit 1 --json` returns, or None.
    fn bd_first_id(&self) -> Option<String>;
    /// `_bump_write_event_try <id> <event-type> <actor>` (lib.sh seam) -> whether it wrote.
    fn bump_write_event_try(&self, id: &str, kind: FactKind, actor: &str) -> bool;
    /// `_counter_events_query <id> <event-type>` (lib.sh seam) -> a decimal count, or "?" on
    /// a read failure — matching bash's own "never choke on a non-digit" guard.
    fn counter_events_query(&self, id: &str, etype: &str) -> String;

    // ---- systemd units ----
    /// `systemctl --user list-units --state=failed --no-legend --plain <pattern>`.
    /// Err only when the query itself could not run; Ok(unit names) otherwise (empty = none).
    fn systemd_failed_units(&self, pattern: &str) -> Result<Vec<String>, String>;
    /// Every installed `spira-*` unit file as (unit, state, ExecStart path),
    /// path empty when none resolves. Err(first output line) when the manager cannot be
    /// queried.
    fn systemd_installed_unit_execs(&self) -> Result<Vec<(String, String, String)>, String>;
    /// `spira_unit <kind> <subkind>` (lib.sh seam) — a rendered unit name for a hint line.
    fn spira_unit(&self, kind: &str, subkind: &str) -> String;

    // ---- snapshot freshness ----
    /// Whether `cockpit/snapshot` holds a snapshot, or why it cannot be said to.
    fn cockpit_snapshot(&self) -> Result<(), String>;

    /// The scheduler's `scheduler status` reply, or None when it gives none.
    fn scheduler_status(&self) -> Option<String>;

    // ---- operator channel ----

    /// The inotify instances held by the processes this user can read, which the limit counts
    /// together.
    fn inotify_instances_held(&self) -> usize;

    // ---- concierge singleton ----
    /// `bash <concierge.sh> _stray-holders` -> PIDs, one per line, empty when none.
    fn concierge_stray_holders(&self, concierge_sh: &Path) -> Vec<String>;

    // ---- concierge channel plugin ----
    /// `claude plugin list --json`'s stdout; Err names a client that is not on `PATH`, or how it failed.
    fn claude_plugin_list(&self) -> Result<String, String>;

    // ---- claude sign-ins ----
    /// `(rune, dir)` for each Claude sign-in a persona lists, from the loaded config.
    fn claude_config_dirs(&self) -> Vec<(String, PathBuf)>;

    // ---- compilation cache ----
    /// `sccache --help`'s stdout, verbatim; `None` if `sccache` could not be run at all
    /// (absent is reported separately via [`World::which`] — this is "it ran, here is what
    /// it says about itself"). sp-xjnzl: a binary built `--no-default-features` compiles and
    /// runs fine but silently drops every remote backend, so presence alone (`which`) is not
    /// a health check — the "Enabled features:" block this prints is the only place that
    /// says so.
    fn sccache_help(&self) -> Option<String>;

    /// `sccache --show-stats`'s `Cache location` line, verbatim (trimmed), or `None` if the
    /// binary could not be run at all. sp-xtdqi: querying a server that is already running
    /// only reads its socket — the daemon's own backend was fixed at ITS spawn time, which is
    /// exactly the fact this check exists to surface (a config that names a store is not the
    /// same question as a server that is actually on it).
    fn sccache_show_stats(&self) -> Option<String>;

    /// `SPIRA_SCCACHE_DAV_ADDR`, resolved in-process the same way `spira_config::build`
    /// resolves it for a real build (law-a-binary-resolves-the-config-it-reads): env first,
    /// then the host config document. sp-xtdqi-3: this is NOT the same as [`World::env`] —
    /// that is `conf.sh`'s own bash capture, and `conf.sh` carries no statement at all for a
    /// NO-DEFAULT key like this one, so a box that genuinely configured it (in the host config,
    /// never exported) was invisible to the bash capture and this check passed blind.
    fn sccache_dav_addr(&self) -> Option<String>;

    /// Every directory `SPIRA_DWARF_BUILD_BASE` lists, through the one config door; empty when unset.
    fn dwarf_build_bases(&self) -> Vec<PathBuf>;
    /// Whether `p` is on a tmpfs.
    fn on_tmpfs(&self, p: &Path) -> bool;

    /// Why the declared container backend cannot be read, when it cannot; no client is run then.
    fn container_backend_refusal(&self) -> Option<String>;
    /// Every heavy-write root as (config key or name, configured path): the ones whose disk
    /// the disk model fixes. The path is `None` when the root cannot be named (key unset, the
    /// container client unanswering).
    fn placement_roots(&self) -> Vec<(String, Option<PathBuf>)>;
    /// Where `p` lands once symlinks are followed, against the root filesystem.
    fn placement_of(&self, p: &Path) -> Placement;
    /// The kernel names of the whole disks this machine mounts filesystems from, the disk under
    /// `/` among them; Err says which read left that uncountable.
    fn mounted_disks(&self) -> Result<Vec<String>, String>;

    /// Every process holding a file open for writing, or building into a `CARGO_TARGET_DIR`,
    /// on the root filesystem right now.
    fn root_writers(&self) -> RootScan;
    /// Direct children of `/var/tmp` and `$HOME` that are cargo target roots on the root
    /// filesystem. Named, never sized.
    fn root_targets(&self) -> Vec<PathBuf>;

    /// The `--base-path` of every `git daemon` process serving `port`, read from the process
    /// table. Empty when none is.
    fn git_daemon_base_paths(&self, port: u16) -> Vec<String>;

    /// `git -C <repo> config --get core.hooksPath`, verbatim; `None` when unset or git cannot run.
    fn git_hooks_path(&self, repo: &Path) -> Option<String>;

    // ---- spira-env ----
    /// The names of the executables in the installed env's `bin/`.
    fn spira_env_programs(&self) -> Result<Vec<String>, String>;
    /// The store path `~/.local/lib/spira-env` resolves to; `None` when it is absent.
    fn spira_env_installed(&self) -> Option<String>;
    /// The flake digest the build recorded beside the env; `None` when there is no stamp.
    fn spira_env_recorded(&self) -> Option<String>;
    /// The flake digest of the running release.
    fn spira_env_wanted(&self) -> Result<String, String>;
    /// `~/.local/bin` symlinks into the releases directory or the tool environment whose target
    /// does not exist; `Err` when the directory could not be read.
    fn dangling_bin_links(&self) -> Result<Vec<spira_config::dangling_links::Dangling>, String>;
    /// First line of `<path> --version`; `None` when it could not be run.
    fn tool_version_line(&self, path: &Path) -> Option<String>;

    // ---- mail submission ----
    /// `spira-submission status` (key=value lines); `None` when the binary is absent or failed.
    fn submission_status(&self) -> Option<String>;

    /// `name` as the config resolves it.
    fn setting(&self, name: &str) -> Result<String, String>;
    /// Whether a registered repository's checkout is on GitHub.
    fn github_registered(&self) -> Result<bool, String>;
    /// `tailscale status --json` and `tailscale serve status --json`; `None` when `tailscale` is absent or failed.
    fn funnel_documents(&self) -> Option<(String, String)>;

    // ---- what this machine must have ----
    /// Every registry key marked `REQUIRED`, with the value it resolves to (empty when unset).
    fn required_settings(&self) -> Result<Vec<(String, String)>, String>;
    /// The URL `name` publishes to; `None` when it publishes nowhere or has no remote.
    fn publish_url(&self, name: &str) -> Result<Option<String>, String>;
    /// Asks GitHub, through `SPIRA_GH` in `dir`, to open a pull request in `slug` from a branch
    /// that does not exist: its exit code and stderr. Nothing is opened.
    fn pr_probe(&self, dir: &Path, slug: &str) -> Result<(i32, String), String>;
    /// Starts the builders' sandbox as this user.
    fn sandbox(&self) -> Result<(), String>;
    /// Whether `rev` of the checkout at `repo` carries `file`.
    fn ref_has_file(&self, repo: &Path, rev: &str, file: &str) -> bool;
    /// `round-vm image-check`'s stdout: `present`, or `absent <tag> ...`.
    fn round_image(&self, name: &str, tree: &Path, rev: &str) -> Result<String, String>;
    /// The config's `[disk]` table.
    fn disk_declarations(&self) -> BTreeMap<String, String>;
    /// Whether `root` lands where `declared` (a mount point, or `memory`) says.
    fn on_declared_disk(&self, root: &Path, declared: &str) -> DeclaredDisk;

    fn out(&self, s: &str);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredDisk {
    Yes,
    Elsewhere,
    /// The declared path is not a mount point, so nothing can be on that disk.
    NotMounted,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsFlag {
    True,
    NotTrue,
    Unreadable {
        program: String,
        cause: Unread,
        stderr: String,
    },
}

/// Why the flag could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    Deadline { secs: String },
    NotFound,
    NotExecutable,
    Signal(i32),
    NotStarted(String),
}

/// Where a path's canonical form lives, relative to the root filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    OnRoot { canonical: PathBuf, source: String },
    Elsewhere,
    Unresolved(String),
}

/// One process writing to the root filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootWriter {
    pub pid: u32,
    pub comm: String,
    /// The last component of the process's cgroup path.
    pub unit: String,
    pub path: PathBuf,
    /// Belongs to a build or test: a harness build env, or a container scope.
    pub build: bool,
}

/// What a scan of `/proc` found. `Blind` is a scan that could read no process at all, which
/// must never read as "no writers".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootScan {
    Seen(Vec<RootWriter>),
    Blind(String),
}
