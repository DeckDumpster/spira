//! Unit tests over a `Fake` [`crate::ports::World`] — one scenario per decision point
//! doctor.sh's own dedicated suites exercised (test-doctor-concierge-singleton.sh,
//! test-doctor-config-files.sh, test-doctor-duckdb.sh, test-doctor-events-probe.sh,
//! test-doctor-failed-units.sh, test-doctor-gate-compile-check.sh, test-doctor-hotfix.sh,
//! test-doctor-operator-channel.sh, test-doctor-snap-fresh.sh,
//! test-doctor-store.sh — all retired by this bead, their coverage moved here).

use crate::needs::*;
use crate::ports::{DeclaredDisk, MetricsFlag, StoreMeta, Unread, World};
use crate::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Fake {
    pub env: RefCell<BTreeMap<String, String>>,
    pub which: RefCell<BTreeMap<String, PathBuf>>,
    pub dangling: RefCell<Result<Vec<spira_config::dangling_links::Dangling>, String>>,
    pub exec_files: RefCell<Vec<String>>,
    pub programs: RefCell<Vec<String>>,
    pub release_status: RefCell<String>,
    pub config_valid: RefCell<Result<(), String>>,
    pub md_files: RefCell<BTreeMap<PathBuf, Vec<String>>>,
    pub overrides: RefCell<Result<String, String>>,
    pub repo_names: RefCell<Vec<String>>,
    pub github_registered: RefCell<bool>,
    pub repo_fields: RefCell<BTreeMap<(String, String), String>>,
    pub cargo_dirs: RefCell<Vec<(PathBuf, String)>>,
    pub gate_defs:
        RefCell<BTreeMap<String, Result<spira_config::gate_source::DefinitionAnswer, String>>>,
    pub dirs: RefCell<Vec<PathBuf>>,
    pub files: RefCell<Vec<PathBuf>>,
    pub contents: RefCell<BTreeMap<PathBuf, String>>,
    pub bd_list: RefCell<Result<String, String>>,
    pub dolt_metrics: RefCell<MetricsFlag>,
    pub dolt_events: RefCell<usize>,
    pub store_meta: RefCell<BTreeMap<PathBuf, StoreMeta>>,
    pub active_units: RefCell<Vec<String>>,
    pub unit_swap_max: RefCell<Option<String>>,
    pub system_state: RefCell<Option<String>>,
    /// `(UnitFileState, ActiveState)` of a timer that is not enabled and running.
    pub timers: RefCell<BTreeMap<String, (String, String)>>,
    pub tcp_open: RefCell<bool>,
    pub root_passwordless: RefCell<Option<bool>>,
    pub bd_first_id: RefCell<Option<String>>,
    pub bump_ok: RefCell<bool>,
    pub counter: RefCell<String>,
    pub failed_units: RefCell<Result<Vec<String>, String>>,
    #[allow(clippy::type_complexity)]
    pub unit_execs: RefCell<Result<Vec<(String, String, String)>, String>>,
    pub spira_unit: RefCell<String>,
    pub spira_unit_asked: RefCell<Vec<(String, String)>>,
    pub scheduler_status: RefCell<Option<String>>,
    pub cockpit_snapshot: RefCell<Result<(), String>>,
    pub stray: RefCell<Vec<String>>,
    pub stdout: RefCell<Vec<String>>,
    pub watches_held: RefCell<usize>,
    pub sccache_help: RefCell<Option<String>>,
    pub sccache_show_stats: RefCell<Option<String>>,
    pub sccache_dav_addr: RefCell<Option<String>>,
    pub build_base: RefCell<Vec<PathBuf>>,
    pub tmpfs: RefCell<Vec<PathBuf>>,
    pub unnamed_roots: RefCell<Vec<String>>,
    pub placements: RefCell<Vec<(String, PathBuf, crate::ports::Placement)>>,
    pub mounted_disks: RefCell<Result<Vec<String>, String>>,
    pub daemon_bases: RefCell<Vec<String>>,
    pub hooks_path: RefCell<Option<String>>,
    pub env_programs: RefCell<Vec<String>>,
    pub env_installed: RefCell<Option<String>>,
    pub env_recorded: RefCell<Option<String>>,
    pub env_wanted: RefCell<Result<String, String>>,
    pub tool_versions: RefCell<BTreeMap<PathBuf, String>>,
    pub submission: RefCell<Option<String>>,
    pub funnel: RefCell<Option<(String, String)>>,
    pub roster: RefCell<Option<(Vec<String>, String)>>,
    pub plugin_list: RefCell<Result<String, String>>,
    pub claude_dirs: RefCell<Vec<(String, PathBuf)>>,
    pub root_scan: RefCell<crate::ports::RootScan>,
    pub root_targets: RefCell<Vec<PathBuf>>,
    pub settings: RefCell<Vec<(String, String)>>,
    pub publish_urls: RefCell<BTreeMap<String, String>>,
    pub gh_reply: RefCell<(i32, String)>,
    pub gh_asked: RefCell<Vec<String>>,
    pub sandbox: RefCell<Result<(), String>>,
    pub ref_files: RefCell<Vec<String>>,
    pub image: RefCell<Result<String, String>>,
    pub declared_disks: RefCell<BTreeMap<String, String>>,
    pub disk_answers: RefCell<BTreeMap<(PathBuf, String), DeclaredDisk>>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            env: RefCell::new(BTreeMap::from([(
                "SPIRA_TAILSCALE".to_string(),
                "true".to_string(),
            )])),
            which: RefCell::new(BTreeMap::new()),
            dangling: RefCell::new(Ok(Vec::new())),
            exec_files: RefCell::new(Vec::new()),
            programs: RefCell::new(Vec::new()),
            release_status: RefCell::new(String::new()),
            config_valid: RefCell::new(Ok(())),
            md_files: RefCell::new(BTreeMap::new()),
            overrides: RefCell::new(Ok(String::new())),
            repo_names: RefCell::new(Vec::new()),
            repo_fields: RefCell::new(BTreeMap::new()),
            cargo_dirs: RefCell::new(Vec::new()),
            gate_defs: RefCell::new(BTreeMap::new()),
            dirs: RefCell::new(Vec::new()),
            files: RefCell::new(Vec::new()),
            contents: RefCell::new(BTreeMap::new()),
            bd_list: RefCell::new(Err("no fixture".into())),
            dolt_metrics: RefCell::new(MetricsFlag::True),
            dolt_events: RefCell::new(0),
            store_meta: RefCell::new(BTreeMap::new()),
            active_units: RefCell::new(Vec::new()),
            unit_swap_max: RefCell::new(None),
            system_state: RefCell::new(Some("active".into())),
            timers: RefCell::new(BTreeMap::new()),
            tcp_open: RefCell::new(false),
            root_passwordless: RefCell::new(None),
            bd_first_id: RefCell::new(None),
            bump_ok: RefCell::new(false),
            counter: RefCell::new("0".into()),
            failed_units: RefCell::new(Ok(Vec::new())),
            unit_execs: RefCell::new(Ok(Vec::new())),
            spira_unit: RefCell::new(String::new()),
            spira_unit_asked: RefCell::new(Vec::new()),
            cockpit_snapshot: RefCell::new(Err("no snapshot is retained".into())),
            scheduler_status: RefCell::new(None),
            stray: RefCell::new(Vec::new()),
            stdout: RefCell::new(Vec::new()),
            watches_held: RefCell::new(0),
            sccache_help: RefCell::new(None),
            sccache_show_stats: RefCell::new(None),
            sccache_dav_addr: RefCell::new(None),
            build_base: RefCell::new(Vec::new()),
            tmpfs: RefCell::new(Vec::new()),
            placements: RefCell::new(Vec::new()),
            unnamed_roots: RefCell::new(Vec::new()),
            mounted_disks: RefCell::new(Err("no fixture".into())),
            daemon_bases: RefCell::new(Vec::new()),
            hooks_path: RefCell::new(None),
            env_programs: RefCell::new(Vec::new()),
            env_installed: RefCell::new(None),
            env_recorded: RefCell::new(None),
            env_wanted: RefCell::new(Err(String::new())),
            tool_versions: RefCell::new(BTreeMap::new()),
            submission: RefCell::new(None),
            funnel: RefCell::new(None),
            github_registered: RefCell::new(false),
            roster: RefCell::new(None),
            plugin_list: RefCell::new(Err("no fixture".into())),
            claude_dirs: RefCell::new(Vec::new()),
            settings: RefCell::new(Vec::new()),
            publish_urls: RefCell::new(BTreeMap::new()),
            gh_reply: RefCell::new((1, "gh: Validation Failed (HTTP 422)".into())),
            gh_asked: RefCell::new(Vec::new()),
            sandbox: RefCell::new(Ok(())),
            ref_files: RefCell::new(Vec::new()),
            image: RefCell::new(Ok("present".into())),
            declared_disks: RefCell::new(BTreeMap::new()),
            disk_answers: RefCell::new(BTreeMap::new()),
            root_scan: RefCell::new(crate::ports::RootScan::Seen(Vec::new())),
            root_targets: RefCell::new(Vec::new()),
        }
    }
}

impl Fake {
    fn cockpit_writer_fired(&self, secs_ago: u64) {
        let ms = (spira_config::vtime::now_epoch() as u64 - secs_ago) * 1000;
        *self.scheduler_status.borrow_mut() = Some(format!(
            r#"{{"tasks":[{{"name":"cockpit-snapshot","next_due_at":{ms}}}]}}"#
        ));
    }

    fn set(&self, k: &str, v: &str) {
        self.env.borrow_mut().insert(k.to_string(), v.to_string());
    }
}

impl World for Fake {
    fn claude_plugin_list(&self) -> Result<String, String> {
        self.plugin_list.borrow().clone()
    }
    fn claude_config_dirs(&self) -> Vec<(String, PathBuf)> {
        self.claude_dirs.borrow().clone()
    }
    fn env(&self, k: &str) -> Option<String> {
        self.env.borrow().get(k).cloned()
    }
    fn which(&self, name: &str) -> Option<PathBuf> {
        self.which.borrow().get(name).cloned()
    }
    fn is_executable_file(&self, p: &str) -> bool {
        self.exec_files.borrow().iter().any(|f| f == p)
    }
    fn spira_programs(&self) -> Result<Vec<String>, String> {
        Ok(self.programs.borrow().clone())
    }
    fn release_status(&self) -> String {
        self.release_status.borrow().clone()
    }
    fn spira_config_validate(&self, _toml_path: &Path) -> Result<(), String> {
        self.config_valid.borrow().clone()
    }
    fn find_md_files(&self, dir: &Path) -> Vec<String> {
        self.md_files.borrow().get(dir).cloned().unwrap_or_default()
    }
    fn overrides_doctor(&self) -> Result<String, String> {
        self.overrides.borrow().clone()
    }
    fn repo_names(&self) -> Vec<String> {
        self.repo_names.borrow().clone()
    }
    fn repo_field(&self, name: &str, field: &str) -> Option<String> {
        self.repo_fields
            .borrow()
            .get(&(name.to_string(), field.to_string()))
            .cloned()
    }
    fn ref_has_cargo_toml_within(&self, path: &Path, base: &str) -> bool {
        self.cargo_dirs
            .borrow()
            .iter()
            .any(|(d, b)| d == path && b == base)
    }
    fn gate_definition(
        &self,
        _home: &Path,
        name: &str,
    ) -> Result<spira_config::gate_source::DefinitionAnswer, String> {
        self.gate_defs
            .borrow()
            .get(name)
            .cloned()
            .unwrap_or_else(|| Err("no fixture".into()))
    }
    fn dir_exists(&self, p: &Path) -> bool {
        self.dirs.borrow().contains(&p.to_path_buf())
    }
    fn file_exists(&self, p: &Path) -> bool {
        self.files.borrow().contains(&p.to_path_buf())
    }
    fn read_file(&self, p: &Path) -> Option<String> {
        self.contents.borrow().get(p).cloned()
    }
    fn bd_list(&self, _timeout_secs: u64) -> Result<String, String> {
        self.bd_list.borrow().clone()
    }
    fn read_store_meta(&self, metadata_json: &Path) -> Option<StoreMeta> {
        self.store_meta.borrow().get(metadata_json).cloned()
    }
    fn systemd_user_is_active(&self, unit: &str) -> bool {
        self.active_units.borrow().iter().any(|u| u == unit)
    }
    fn systemd_system_state(&self, _unit: &str) -> Option<String> {
        self.system_state.borrow().clone()
    }
    fn systemd_user_property(&self, unit: &str, property: &str) -> Option<String> {
        if unit.ends_with(".timer") {
            let (file, active) = self
                .timers
                .borrow()
                .get(unit)
                .cloned()
                .unwrap_or_else(|| ("enabled".into(), "active".into()));
            return Some(if property == "UnitFileState" {
                file
            } else {
                active
            });
        }
        (unit == "dolt-beads.service" && property == "MemorySwapMax")
            .then(|| self.unit_swap_max.borrow().clone())
            .flatten()
    }
    fn tcp_connect(&self, _host: &str, _port: u16) -> bool {
        *self.tcp_open.borrow()
    }
    fn dolt_metrics_disabled(&self) -> MetricsFlag {
        self.dolt_metrics.borrow().clone()
    }
    fn dolt_root_passwordless(&self, _host: &str, _port: u16) -> Option<bool> {
        *self.root_passwordless.borrow()
    }
    fn dolt_events_count(&self) -> usize {
        *self.dolt_events.borrow()
    }
    fn bd_first_id(&self) -> Option<String> {
        self.bd_first_id.borrow().clone()
    }
    fn bump_write_event_try(
        &self,
        _id: &str,
        _kind: spira_config::fact_kind::FactKind,
        _actor: &str,
    ) -> bool {
        *self.bump_ok.borrow()
    }
    fn counter_events_query(&self, _id: &str, _etype: &str) -> String {
        self.counter.borrow().clone()
    }
    fn systemd_failed_units(&self, _pattern: &str) -> Result<Vec<String>, String> {
        self.failed_units.borrow().clone()
    }
    fn systemd_installed_unit_execs(&self) -> Result<Vec<(String, String, String)>, String> {
        self.unit_execs.borrow().clone()
    }
    fn spira_unit(&self, kind: &str, subkind: &str) -> String {
        self.spira_unit_asked
            .borrow_mut()
            .push((kind.into(), subkind.into()));
        self.spira_unit.borrow().clone()
    }
    fn scheduler_status(&self) -> Option<String> {
        self.scheduler_status.borrow().clone()
    }
    fn cockpit_snapshot(&self) -> Result<(), String> {
        self.cockpit_snapshot.borrow().clone()
    }
    fn concierge_stray_holders(&self, _concierge_sh: &Path) -> Vec<String> {
        self.stray.borrow().clone()
    }
    fn sccache_help(&self) -> Option<String> {
        self.sccache_help.borrow().clone()
    }
    fn sccache_show_stats(&self) -> Option<String> {
        self.sccache_show_stats.borrow().clone()
    }
    fn inotify_instances_held(&self) -> usize {
        *self.watches_held.borrow()
    }
    fn git_daemon_base_paths(&self, _port: u16) -> Vec<String> {
        self.daemon_bases.borrow().clone()
    }
    fn sccache_dav_addr(&self) -> Option<String> {
        self.sccache_dav_addr.borrow().clone()
    }
    fn dwarf_build_bases(&self) -> Vec<PathBuf> {
        self.build_base.borrow().clone()
    }
    fn container_backend_refusal(&self) -> Option<String> {
        None
    }
    fn placement_roots(&self) -> Vec<(String, Option<PathBuf>)> {
        self.placements
            .borrow()
            .iter()
            .map(|(k, p, _)| (k.clone(), Some(p.clone())))
            .chain(
                self.unnamed_roots
                    .borrow()
                    .iter()
                    .map(|k| (k.clone(), None)),
            )
            .collect()
    }
    fn root_writers(&self) -> crate::ports::RootScan {
        self.root_scan.borrow().clone()
    }
    fn root_targets(&self) -> Vec<PathBuf> {
        self.root_targets.borrow().clone()
    }
    fn placement_of(&self, p: &Path) -> crate::ports::Placement {
        self.placements
            .borrow()
            .iter()
            .find(|(_, q, _)| q == p)
            .map(|(_, _, v)| v.clone())
            .unwrap_or_else(|| crate::ports::Placement::Unresolved("no fixture".into()))
    }
    fn mounted_disks(&self) -> Result<Vec<String>, String> {
        self.mounted_disks.borrow().clone()
    }
    fn on_tmpfs(&self, p: &Path) -> bool {
        self.tmpfs.borrow().iter().any(|t| p.starts_with(t))
    }
    fn spira_env_programs(&self) -> Result<Vec<String>, String> {
        Ok(self.env_programs.borrow().clone())
    }
    fn spira_env_installed(&self) -> Option<String> {
        self.env_installed.borrow().clone()
    }
    fn spira_env_recorded(&self) -> Option<String> {
        self.env_recorded.borrow().clone()
    }
    fn spira_env_wanted(&self) -> Result<String, String> {
        self.env_wanted.borrow().clone()
    }
    fn dangling_bin_links(&self) -> Result<Vec<spira_config::dangling_links::Dangling>, String> {
        self.dangling.borrow().clone()
    }
    fn tool_version_line(&self, path: &Path) -> Option<String> {
        self.tool_versions.borrow().get(path).cloned()
    }
    fn git_hooks_path(&self, _repo: &Path) -> Option<String> {
        self.hooks_path.borrow().clone()
    }
    fn required_settings(&self) -> Result<Vec<(String, String)>, String> {
        Ok(self.settings.borrow().clone())
    }
    fn publish_url(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.publish_urls.borrow().get(name).cloned())
    }
    fn pr_probe(&self, _dir: &Path, slug: &str) -> Result<(i32, String), String> {
        self.gh_asked.borrow_mut().push(slug.to_string());
        Ok(self.gh_reply.borrow().clone())
    }
    fn sandbox(&self) -> Result<(), String> {
        self.sandbox.borrow().clone()
    }
    fn ref_has_file(&self, _repo: &Path, _rev: &str, file: &str) -> bool {
        self.ref_files.borrow().iter().any(|f| f == file)
    }
    fn round_image(&self, _name: &str, _tree: &Path, _rev: &str) -> Result<String, String> {
        self.image.borrow().clone()
    }
    fn disk_declarations(&self) -> BTreeMap<String, String> {
        self.declared_disks.borrow().clone()
    }
    fn on_declared_disk(&self, root: &Path, declared: &str) -> DeclaredDisk {
        self.disk_answers
            .borrow()
            .get(&(root.to_path_buf(), declared.to_string()))
            .cloned()
            .unwrap_or(DeclaredDisk::Elsewhere)
    }
    fn submission_status(&self) -> Option<String> {
        self.submission.borrow().clone()
    }
    fn setting(&self, name: &str) -> Result<String, String> {
        Ok(self.env.borrow().get(name).cloned().unwrap_or_default())
    }
    fn github_registered(&self) -> Result<bool, String> {
        Ok(*self.github_registered.borrow())
    }
    fn funnel_documents(&self) -> Option<(String, String)> {
        self.funnel.borrow().clone()
    }
    fn out(&self, s: &str) {
        self.stdout.borrow_mut().push(s.to_string());
    }
}

fn roster_of(f: &Fake, runes: &[&str]) {
    *f.roster.borrow_mut() = Some((
        runes.iter().map(|r| r.to_string()).collect(),
        "ops.toml".into(),
    ));
}

fn levels(lines: &[Line]) -> Vec<Level> {
    lines.iter().map(|l| l.level).collect()
}

// ============================================================================ release tools

#[test_id(tewiv0e)]
#[test]
fn release_tools_all_resolve() {
    let f = Fake::default();
    // world.sh is the `world` binary now (sp-6onps) and mail.sh is the `mail` binary now
    // (sp-ooh1k) -- both come through spira_programs, not a hand-added suffix; gate
    // comes through spira_programs too, per the existing fixture below.
    f.programs.borrow_mut().push("gate".into());
    f.programs.borrow_mut().push("world".into());
    f.programs.borrow_mut().push("mail".into());
    f.which
        .borrow_mut()
        .insert("gate".into(), "bin/gate".into());
    f.which
        .borrow_mut()
        .insert("world".into(), "bin/world".into());
    f.which
        .borrow_mut()
        .insert("mail".into(), "bin/mail".into());
    f.which
        .borrow_mut()
        .insert("gate.sh".into(), "bin/gate.sh".into());
    let out = check_release_tools(&f);
    assert_eq!(levels(&out), vec![Level::Ok]);
}

#[test_id(tjcxhjl)]
#[test]
fn release_tools_missing_fails() {
    let empty = check_release_tools(&Fake::default());
    assert_eq!(levels(&empty), vec![Level::Fail], "{empty:?}");
    let f = Fake::default();
    f.programs.borrow_mut().push("gate".into());
    let out = check_release_tools(&f);
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0].msg.contains("gate"));
}

// ============================================================================ hotfix

#[test_id(t2bo9e4)]
#[test]
fn hotfix_none_standing() {
    let f = Fake::default();
    assert_eq!(levels(&check_hotfix(&f)), vec![Level::Ok]);
}

#[test_id(tmtplhc)]
#[test]
fn hotfix_below_threshold_warns() {
    let f = Fake::default();
    *f.release_status.borrow_mut() = "RUNNING UNLANDED abc123: testing a hotfix\n".into();
    let out = check_hotfix(&f);
    assert_eq!(out[0].level, Level::Warn);
}

#[test_id(to24w1j)]
#[test]
fn hotfix_past_alert_threshold_fails() {
    let f = Fake::default();
    *f.release_status.borrow_mut() =
        "RUNNING UNLANDED abc123: testing\nALERT stood 5h, past 4h threshold\n".into();
    let out = check_hotfix(&f);
    assert_eq!(out[0].level, Level::Fail);
}

// ============================================================================ config files
//
// `check_config_files` no longer goes through `World` at all (per Ryan 2026-10-05: one
// source of config) — it calls `spira_config::locate`/`load`/`process::cfg` directly, so
// these are real-environment tests, not `Fake`-driven ones. `Fake::default()` is passed
// only to satisfy the function's `&dyn World` parameter, which the function itself ignores.

#[test_id(tt36xkz)]
#[test]
fn config_files_fails_when_spira_toml_is_unset() {
    let _env = testkit::env(&[("SPIRA_TOML", None), ("SPIRA_CONF", None)]);
    let f = Fake::default();
    let out = check_config_files(&f);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].level, Level::Fail);
    assert!(
        out[0].msg.contains("SPIRA_TOML is not set"),
        "{:?}",
        out[0].msg
    );
}

#[test_id(teq5xpd)]
#[test]
fn config_files_fails_when_a_named_layer_is_missing() {
    let d = testkit::TempDir::new("doctor-config-files-missing-layer");
    let missing = d.join("no-such-file.toml");
    let _env = testkit::env(&[("SPIRA_TOML", missing.to_str())]);
    let f = Fake::default();
    let out = check_config_files(&f);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0].msg.contains("does not exist"), "{:?}", out[0].msg);
    assert!(out[0].msg.contains("no-such-file.toml"), "{:?}", out[0].msg);
}

#[test_id(tjuj1sn)]
#[test]
fn config_files_fails_when_the_document_does_not_validate() {
    let d = testkit::TempDir::new("doctor-config-files-malformed");
    let bad = d.join("bad-config.toml");
    std::fs::write(&bad, "this is not [valid toml").unwrap();
    let _env = testkit::env(&[("SPIRA_TOML", bad.to_str())]);
    let f = Fake::default();
    let out = check_config_files(&f);
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(
        out[0].level,
        Level::Ok,
        "the layer itself exists, so this line still passes"
    );
    assert_eq!(out[1].level, Level::Fail);
    assert!(out[1].msg.contains("fails validation"), "{:?}", out[1].msg);
}

// ============================================================================ runes overlays

#[test_id(tgq19jc)]
#[test]
fn runes_overlays_none_active() {
    let f = Fake::default();
    f.set("SPIRA_RUNES_OVERLAY", "overlay");
    assert_eq!(levels(&check_runes_overlays(&f)), vec![Level::Ok]);
}

#[test_id(tfpsrz0)]
#[test]
fn runes_overlays_active_named() {
    let f = Fake::default();
    f.set("SPIRA_RUNES_OVERLAY", "overlay");
    f.md_files
        .borrow_mut()
        .insert(PathBuf::from("overlay"), vec!["builder/note.md".into()]);
    let out = check_runes_overlays(&f);
    assert_eq!(out[0].level, Level::Ok);
    assert!(out[0].msg.contains("builder/note.md"));
}

// ============================================================================ overrides

#[test_id(tpenmo7)]
#[test]
fn overrides_no_problems() {
    let f = Fake::default();
    *f.overrides.borrow_mut() = Ok(String::new());
    assert_eq!(levels(&check_overrides(&f)), vec![Level::Ok]);
}

#[test_id(tgej74s)]
#[test]
fn overrides_problems_are_failures() {
    let f = Fake::default();
    *f.overrides.borrow_mut() = Err("spec-X: failed to apply\nspec-Y: stale-closed\n".into());
    let out = check_overrides(&f);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|l| l.level == Level::Fail));
}

// ============================================================================ gate compile check

use spira_config::gate_source::{DefinitionAnswer, DefinitionSource};

fn answer(
    land: &str,
    source: DefinitionSource,
    command: &str,
    build_tier: bool,
) -> DefinitionAnswer {
    DefinitionAnswer {
        land: land.into(),
        source,
        command: command.into(),
        build_tier,
    }
}

fn rust_repo(f: &Fake, name: &str, checkout_ref: &str, gate: DefinitionAnswer) {
    f.repo_names.borrow_mut().push(name.into());
    f.repo_fields
        .borrow_mut()
        .insert((name.into(), "path".into()), format!("r/{name}"));
    f.repo_fields
        .borrow_mut()
        .insert((name.into(), "base".into()), checkout_ref.into());
    f.cargo_dirs
        .borrow_mut()
        .push((PathBuf::from(format!("r/{name}")), checkout_ref.into()));
    f.dirs.borrow_mut().push(PathBuf::from(format!("r/{name}")));
    f.gate_defs.borrow_mut().insert(name.into(), Ok(gate));
}

#[test_id(tk8iv0c)]
#[test]
fn gate_compile_check_accepts_a_repository_gated_by_a_registered_policy() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "origin/main",
        answer("push", DefinitionSource::Policy, "testenv", false),
    );
    let out = check_gate_compile_check(&f);
    assert!(
        out.len() == 1 && out[0].level == Level::Ok && out[0].msg.contains("check policy"),
        "{:?}",
        out.iter().map(|l| &l.msg).collect::<Vec<_>>()
    );
}

#[test_id(tdi4fzz)]
#[test]
fn gate_compile_check_forge_landed_repo_is_ok() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "origin/main",
        answer("queue.forge", DefinitionSource::Column, "", false),
    );
    rust_repo(
        &f,
        "b",
        "origin/main",
        answer("pr", DefinitionSource::Column, "", false),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out.len(), 2);
    assert!(
        out.iter().all(|l| l.level == Level::Ok),
        "{:?}",
        out.iter().map(|l| &l.msg).collect::<Vec<_>>()
    );
}

#[test_id(t5ftp7z)]
#[test]
fn gate_compile_check_testenv_build_tier_is_ok() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "local/main",
        answer("queue.local", DefinitionSource::Testenv, "testenv x", true),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out[0].level, Level::Ok);
    assert!(out[0].msg.contains("build tier"));
}

#[test_id(ti4emoq)]
#[test]
fn gate_compile_check_testenv_without_build_tier_is_ok() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "local/main",
        answer("queue.local", DefinitionSource::Testenv, "testenv x", false),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out[0].level, Level::Ok, "{}", out[0].msg);
}

#[test_id(t3h90da)]
#[test]
fn gate_compile_check_reads_rust_from_the_landing_ref() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "local/main",
        answer("queue.local", DefinitionSource::Testenv, "testenv x", true),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out.len(), 1);
    assert!(!out[0].msg.contains("no repository"));
    let g = Fake::default();
    rust_repo(
        &g,
        "a",
        "local/main",
        answer("queue.local", DefinitionSource::Testenv, "testenv x", true),
    );
    g.repo_fields
        .borrow_mut()
        .insert(("a".into(), "base".into()), "other/ref".into());
    assert!(
        check_gate_compile_check(&g)[0]
            .msg
            .contains("no repository"),
        "a ref without Cargo.toml is skipped"
    );
}

#[test_id(tsbeaq6)]
#[test]
fn gate_compile_check_no_rust_repos() {
    let f = Fake::default();
    let out = check_gate_compile_check(&f);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].level, Level::Ok);
    assert!(out[0].msg.contains("no repository"));
}

#[test_id(t264exj)]
#[test]
fn gate_compile_check_without_a_landing_ref_fails_visibly() {
    let f = Fake::default();
    rust_repo(
        &f,
        "a",
        "local/main",
        answer("queue.local", DefinitionSource::Testenv, "testenv x", true),
    );
    f.repo_fields
        .borrow_mut()
        .remove(&("a".into(), "base".into()));
    let out = check_gate_compile_check(&f);
    assert_eq!(out[0].level, Level::Fail);
}

#[test_id(to5lcu0)]
#[test]
fn cargo_toml_is_found_within_two_levels_of_the_landing_ref_only() {
    use crate::real::lists_cargo_toml_within_two_levels as within;
    assert!(within("README\nCargo.toml\n") && within("a/Cargo.toml\n"));
    assert!(!within("a/b/Cargo.toml\nCargo.lock\nx/NotCargo.toml\n") && !within(""));
}

#[test_id(tscc9iy)]
#[test]
fn definition_json_that_is_not_the_typed_answer_is_refused() {
    assert!(DefinitionAnswer::from_json("gate: warning\n{}").is_err());
    let ok = answer("pr", DefinitionSource::Column, "c", false);
    assert_eq!(
        DefinitionAnswer::from_json(&format!("{}\n", ok.to_json())).unwrap(),
        ok
    );
}

#[test_id(tux4ul2)]
#[test]
fn gate_compile_check_reaches_build_fence() {
    let f = Fake::default();
    f.repo_names.borrow_mut().push("spira".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "path".into()), "repo".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "base".into()), "local/main".into());
    f.cargo_dirs
        .borrow_mut()
        .push((PathBuf::from("repo"), "local/main".into()));
    f.gate_defs.borrow_mut().insert(
        "spira".into(),
        Ok(answer(
            "queue.local",
            DefinitionSource::Tree,
            "fence1.sh && bash spira/build-fence.sh && fence2.sh",
            false,
        )),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].level, Level::Ok);
}

#[test_id(tsfc6w1)]
#[test]
fn gate_compile_check_missing_build_fence_fails() {
    let f = Fake::default();
    f.repo_names.borrow_mut().push("spira".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "path".into()), "repo".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "base".into()), "local/main".into());
    f.cargo_dirs
        .borrow_mut()
        .push((PathBuf::from("repo"), "local/main".into()));
    f.gate_defs.borrow_mut().insert(
        "spira".into(),
        Ok(answer(
            "queue.local",
            DefinitionSource::Tree,
            "fence1.sh && fence2.sh",
            false,
        )),
    );
    let out = check_gate_compile_check(&f);
    assert_eq!(out[0].level, Level::Fail);
}

#[test_id(ts4vys3)]
#[test]
fn gate_compile_check_unresolved_gate_fails() {
    let f = Fake::default();
    f.repo_names.borrow_mut().push("spira".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "path".into()), "repo".into());
    f.repo_fields
        .borrow_mut()
        .insert(("spira".into(), "base".into()), "local/main".into());
    f.cargo_dirs
        .borrow_mut()
        .push((PathBuf::from("repo"), "local/main".into()));
    f.gate_defs
        .borrow_mut()
        .insert("spira".into(), Err("no gate.steps".into()));
    let out = check_gate_compile_check(&f);
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0]
        .detail
        .as_deref()
        .unwrap_or("")
        .contains("no gate.steps"));
}

#[test_id(tqlqipj)]
#[test]
fn a_gate_finding_is_fatal_for_the_home_repository_and_a_warning_for_any_other() {
    let f = Fake::default();
    f.set("SPIRA_HOME_REPO", "harness");
    for name in ["harness", "product"] {
        rust_repo(
            &f,
            name,
            "local/main",
            answer("queue.local", DefinitionSource::Column, "", false),
        );
    }
    assert_eq!(
        levels(&check_gate_compile_check(&f)),
        vec![Level::Fail, Level::Warn]
    );
}

// ============================================================================ store

#[test_id(tk2pl6f)]
#[test]
fn store_missing_beads_fails_outside_install() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    let out = check_store(&f);
    assert_eq!(out[0].level, Level::Fail);
}

#[test_id(ttxoyfl)]
#[test]
fn store_missing_beads_warns_during_install() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    let out = check_store(&f);
    assert_eq!(out[0].level, Level::Warn);
}

#[test_id(t66y835)]
#[test]
fn store_bd_read_ok_and_server_mode() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_list.borrow_mut() = Ok("[]".into());
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_mode: Some("server".into()),
            ..Default::default()
        },
    );
    let out = check_store(&f);
    assert!(out.iter().any(|l| l.msg.contains("has a .beads")));
    assert!(out.iter().any(|l| l.msg == "the store answers"));
    assert!(out.iter().any(|l| l.msg.contains("store mode: server")));
    assert!(out.iter().all(|l| l.level != Level::Fail));
}

#[test_id(t3jbxsd)]
#[test]
fn store_embedded_mode_fails() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_list.borrow_mut() = Ok("[]".into());
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_mode: Some("embedded".into()),
            ..Default::default()
        },
    );
    let out = check_store(&f);
    let embedded = out
        .iter()
        .find(|l| l.level == Level::Fail && l.msg.contains("embedded mode"))
        .expect("an embedded store fails");
    let detail = embedded.detail.as_deref().unwrap_or("");
    assert!(
        !detail.contains("migrate to") && !detail.contains("to migrate"),
        "install does not migrate: {detail}"
    );
    assert!(detail.contains("db/.beads"), "{detail}");
}

#[test_id(tf8zcaf)]
#[test]
fn store_cannot_be_read_softens_during_install_when_server_not_active() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    f.set("SPIRA_DOLT_DATA", "dolt");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_list.borrow_mut() = Err("connection refused".into());
    let out = check_store(&f);
    assert!(out
        .iter()
        .any(|l| l.level == Level::Warn && l.msg.contains("cannot read the store")));
}

#[test_id(tydqmdj)]
#[test]
fn store_cannot_be_read_fails_outside_install() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_list.borrow_mut() = Err("connection refused".into());
    let out = check_store(&f);
    assert!(out
        .iter()
        .any(|l| l.level == Level::Fail && l.msg.contains("cannot read the store")));
}

#[test_id(tfauuse)]
#[test]
fn store_dolt_server_answering() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    *f.tcp_open.borrow_mut() = true;
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_server_host: "127.0.0.1".into(),
            dolt_server_port: Some(3306),
            ..Default::default()
        },
    );
    let out = check_store(&f);
    assert!(out
        .iter()
        .any(|l| l.level == Level::Ok && l.msg.contains("answering on 127.0.0.1:3306")));
}

#[test_id(tejmje1)]
#[test]
fn store_dolt_server_unreachable_fails() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    *f.tcp_open.borrow_mut() = false;
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_server_host: "127.0.0.1".into(),
            dolt_server_port: Some(3306),
            ..Default::default()
        },
    );
    let out = check_store(&f);
    assert!(out
        .iter()
        .any(|l| l.level == Level::Fail && l.msg.contains("no server answers")));
}

fn assert_install_refuses_an_unnamed_dolt_data_dir(out: &[Line]) {
    let named = out
        .iter()
        .find(|l| l.level == Level::Fail && l.msg.contains("SPIRA_DOLT_DATA"));
    let named = named.unwrap_or_else(|| panic!("no FAIL names SPIRA_DOLT_DATA: {out:?}"));
    assert!(
        named
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("spira.dolt_data"),
        "{named:?}"
    );
    assert!(
        !out.iter()
            .any(|l| l.msg.contains("managed independently") || l.msg.contains("server answering")),
        "{out:?}"
    );
}

// covers: UC-config-store-preflight-07
#[test_id(tsks6b7)]
#[test]
fn store_unset_dolt_data_fails_during_install() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    assert_install_refuses_an_unnamed_dolt_data_dir(&check_store(&f));
}

// covers: UC-config-store-preflight-07
#[test_id(t6g5llx)]
#[test]
fn store_empty_dolt_data_fails_during_install_even_with_a_server_answering() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    f.set("SPIRA_DOLT_DATA", "");
    *f.tcp_open.borrow_mut() = true;
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_server_host: "127.0.0.1".into(),
            dolt_server_port: Some(3306),
            ..Default::default()
        },
    );
    assert_install_refuses_an_unnamed_dolt_data_dir(&check_store(&f));
}

// ============================================================================ duckdb

#[test_id(t9m35gn)]
#[test]
fn duckdb_present() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("duckdb".into(), "usr/bin/duckdb".into());
    assert_eq!(levels(&check_duckdb(&f)), vec![Level::Ok]);
}

#[test_id(t5437vh)]
#[test]
fn duckdb_missing_fails() {
    let f = Fake::default();
    assert_eq!(levels(&check_duckdb(&f)), vec![Level::Fail]);
}

// ============================================================================ compilation cache

fn sends_back_to_spira_env(detail: &str) {
    assert!(
        detail.contains("spira-env carries it: re-run install"),
        "{detail}"
    );
    assert!(!detail.contains("apt "), "{detail}");
    assert!(!detail.contains("cargo install"), "{detail}");
}

#[test_id(t4n3x5r)]
#[test]
fn sccache_missing_fails_and_sends_back_to_spira_env() {
    let f = Fake::default();
    let lines = check_sccache(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    sends_back_to_spira_env(lines[0].detail.as_deref().unwrap());
}

#[test_id(tfkudgn)]
#[test]
fn sccache_missing_only_warns_off_an_operated_box() {
    // A testenv fixture container sets SPIRA_BUILD_CACHE=off and
    // carries no sccache at all, on purpose — SPIRA_OPERATED=0 is how check_operator_channel
    // already tells a fixture from a real box, and this check uses the same gate.
    let f = Fake::default();
    f.set("SPIRA_OPERATED", "0");
    assert_eq!(levels(&check_sccache(&f)), vec![Level::Warn]);
}

#[test_id(t8mbd3g)]
#[test]
fn sccache_present_but_built_without_webdav_fails_rather_than_passing_on_presence_alone() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("sccache".into(), "opt/spira/cargo/bin/sccache".into());
    *f.sccache_help.borrow_mut() = Some(
        "Usage: sccache ...\n\nEnabled features:\n    S3:        false\n    WebDAV:    false\n    OSS:       false\n".into(),
    );
    let lines = check_sccache(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    assert!(
        lines[0].msg.contains("without the webdav backend"),
        "{:?}",
        lines[0].msg
    );
    sends_back_to_spira_env(lines[0].detail.as_deref().unwrap());
}

#[test_id(t5njk0z)]
#[test]
fn sccache_with_webdav_enabled_passes() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("sccache".into(), "opt/spira/cargo/bin/sccache".into());
    *f.sccache_help.borrow_mut() = Some(
        "Usage: sccache ...\n\nEnabled features:\n    S3:        false\n    WebDAV:    true\n    OSS:       false\n".into(),
    );
    assert_eq!(levels(&check_sccache(&f)), vec![Level::Ok]);
}

#[test_id(tonlrng)]
#[test]
fn sccache_present_but_unresponsive_to_help_fails() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("sccache".into(), "opt/spira/cargo/bin/sccache".into());
    // sccache_help left at its default None: the binary could not be run (permissions,
    // a wrapper script that shadows the real one, etc).
    let lines = check_sccache(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    assert!(
        lines[0].msg.contains("did not answer --help"),
        "{:?}",
        lines[0].msg
    );
}

// -------------------------------------------------------- dwarf build directories (sp-ke0uk8)

#[test_id(t71crz0)]
#[test]
fn build_base_check_names_an_unset_key_a_base_in_ram_and_a_good_one() {
    let f = Fake::default();
    let unset = check_dwarf_build(&f);
    assert_eq!(levels(&unset), vec![Level::Fail]);
    assert!(
        unset[0].msg.contains("SPIRA_DWARF_BUILD_BASE"),
        "{:?}",
        unset[0].msg
    );
    assert!(
        unset[0]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("dwarf_build_base"),
        "{:?}",
        unset[0].detail
    );

    *f.build_base.borrow_mut() = vec!["srv/ssd-b/dwarf-build".into()];
    assert_eq!(
        levels(&check_dwarf_build(&f)),
        vec![Level::Ok],
        "a base on the compile disk is good"
    );

    f.tmpfs.borrow_mut().push("srv/ssd-b".into());
    let ram = check_dwarf_build(&f);
    assert_eq!(
        levels(&ram),
        vec![Level::Warn],
        "planted offender: a base in RAM must be caught"
    );
    assert!(ram[0].msg.contains("tmpfs"), "{:?}", ram[0].msg);

    *f.build_base.borrow_mut() = vec![
        "srv/ssd-b/dwarf-build".into(),
        "srv/ssd-c/dwarf-build".into(),
    ];
    f.tmpfs.borrow_mut().clear();
    f.tmpfs.borrow_mut().push("srv/ssd-c".into());
    assert_eq!(
        levels(&check_dwarf_build(&f)),
        vec![Level::Ok, Level::Warn],
        "each listed base is judged on its own"
    );
}

// -------------------------------------------------------- metrics stack

/// The report's lines that name the metrics store key, and doctor's exit code.
fn metrics_report(f: &Fake) -> (i32, Vec<String>) {
    let rc = run(f);
    let lines = f.stdout.borrow();
    let named = lines
        .iter()
        .filter(|l| l.contains("spira.metrics_data"))
        .cloned()
        .collect();
    (rc, named)
}

#[test_id(tl07awl)]
#[test]
fn a_configured_metrics_stack_without_its_container_client_is_fatal() {
    for (backend, other) in [("podman", "docker"), ("docker", "podman")] {
        let f = Fake::default();
        f.set("SPIRA_METRICS_DATA", "srv/metrics");
        f.set("SPIRA_CONTAINER_BACKEND", backend);
        f.which
            .borrow_mut()
            .insert(other.into(), format!("bin/{other}").into());
        let (rc, named) = metrics_report(&f);
        assert_eq!(rc, 1);
        assert!(
            named.len() == 1
                && named[0].contains("FAIL")
                && named[0].contains(backend)
                && !named[0].contains(other),
            "{named:?}"
        );
    }
}

#[test_id(thfm13z)]
#[test]
fn a_configured_metrics_stack_with_its_container_client_passes() {
    let f = Fake::default();
    f.set("SPIRA_METRICS_DATA", "srv/metrics");
    f.set("SPIRA_CONTAINER_BACKEND", "podman");
    f.which
        .borrow_mut()
        .insert("podman".into(), "bin/podman".into());
    let (_, named) = metrics_report(&f);
    assert!(
        named.len() == 1 && named[0].contains("ok") && named[0].contains("podman"),
        "{named:?}"
    );
}

#[test_id(t49193h)]
#[test]
fn an_idle_metrics_stack_says_nothing_about_its_container_client() {
    for data in [None, Some("")] {
        let f = Fake::default();
        if let Some(v) = data {
            f.set("SPIRA_METRICS_DATA", v);
        }
        let (_, named) = metrics_report(&f);
        assert!(named.is_empty(), "{named:?}");
    }
}

// -------------------------------------------------------- disk placement (sp-hpaak4)

#[test_id(t9mcnfd)]
#[test]
fn disk_placement_fails_a_root_on_the_root_fs_and_reports_every_root() {
    use crate::ports::Placement::*;
    let f = Fake::default();
    assert!(check_disk_placement(&f).is_empty());
    *f.placements.borrow_mut() = vec![
        (
            "podman graphroot".into(),
            "srv/ssd-c/containers".into(),
            OnRoot {
                canonical: "home/x/boot/storage".into(),
                source: "mapper-root".into(),
            },
        ),
        (
            "SPIRA_GATE_TARGET_ROOT".into(),
            "srv/ssd-b/gate".into(),
            Elsewhere,
        ),
        (
            "SPIRA_DOLT_DATA".into(),
            "srv/gone".into(),
            Unresolved("no such file".into()),
        ),
    ];
    f.unnamed_roots
        .borrow_mut()
        .push("SPIRA_GATE_TARGET_ROOT".into());
    *f.mounted_disks.borrow_mut() = Ok(vec!["sda".into(), "sdb".into()]);
    let lines = check_disk_placement(&f);
    assert_eq!(
        levels(&lines),
        vec![Level::Fail, Level::Ok, Level::Warn, Level::Warn]
    );
    assert!(lines[3].msg.contains("cannot tell"), "{:?}", lines[3].msg);
    assert!(
        lines[0].msg.contains("podman graphroot")
            && lines[0].msg.contains("home/x/boot/storage")
            && lines[0].msg.contains("mapper-root"),
        "{:?}",
        lines[0].msg
    );
    assert!(lines[0]
        .detail
        .as_deref()
        .unwrap_or("")
        .contains("disk-model"));
    assert!(lines[2].msg.contains("cannot tell"), "{:?}", lines[2].msg);
}

fn store_root_on_root_fs(disks: Result<Vec<String>, String>) -> Line {
    let f = Fake::default();
    let on_root = crate::ports::Placement::OnRoot {
        canonical: "home/x/.local/share/spira/run".into(),
        source: "dev-root".into(),
    };
    *f.placements.borrow_mut() = vec![(
        "SPIRA_LC_STORE_PATH (directory)".into(),
        "home/x/.local/share/spira/run".into(),
        on_root,
    )];
    *f.mounted_disks.borrow_mut() = disks;
    let mut lines = check_disk_placement(&f);
    assert_eq!(lines.len(), 1);
    lines.remove(0)
}

#[test_id(tblstue)]
#[test]
fn disk_placement_passes_a_root_on_the_root_fs_when_the_machine_mounts_one_disk() {
    let line = store_root_on_root_fs(Ok(vec!["vda".into()]));
    assert_eq!(line.level, Level::Ok, "{:?}", line.msg);
    assert_eq!(line.msg, "SPIRA_LC_STORE_PATH (directory) is on the root filesystem; this machine mounts one disk (vda), so there is none to place it on");
}

#[test_id(tii09gy)]
#[test]
fn disk_placement_fails_a_root_on_the_root_fs_when_another_disk_is_mounted() {
    let line = store_root_on_root_fs(Ok(vec!["sda".into(), "sdb".into()]));
    assert_eq!(line.level, Level::Fail);
    assert_eq!(line.msg, "SPIRA_LC_STORE_PATH (directory) resolves onto the root filesystem: home/x/.local/share/spira/run (on dev-root)");
    assert!(line.detail.as_deref().unwrap_or("").contains("disk-model"));
}

#[test_id(t40gz44)]
#[test]
fn disk_placement_fails_a_root_on_the_root_fs_when_the_disks_cannot_be_read() {
    let line = store_root_on_root_fs(Err("cannot read the mount table: denied".into()));
    assert_eq!(line.level, Level::Fail);
    assert_eq!(line.msg, "SPIRA_LC_STORE_PATH (directory) resolves onto the root filesystem and doctor cannot tell whether another disk exists: cannot read the mount table: denied");
}

#[test_id(tc2swle)]
#[test]
fn placement_roots_name_every_key_and_the_store_directory_and_keep_unset_ones() {
    let cfg = |k: &str| match k {
        "SPIRA_LC_STORE_PATH" => Some("vol/store/lc.db".to_string()),
        "SPIRA_DOLT_DATA" => Some("vol/dolt".to_string()),
        "SPIRA_GATE_TARGET_ROOT" => Some(String::new()),
        _ => None,
    };
    let roots = crate::real::placement_roots_from(cfg, vec!["vol/b1".into(), "vol/b2".into()]);
    let get = |k: &str| {
        roots
            .iter()
            .find(|(n, _)| n.starts_with(k))
            .map(|(_, p)| p.clone())
    };
    assert_eq!(get("SPIRA_DOLT_DATA"), Some(Some("vol/dolt".into())));
    assert_eq!(get("SPIRA_LC_STORE_PATH"), Some(Some("vol/store".into())));
    for unset in [
        "SPIRA_GATE_TARGET_ROOT",
        "SPIRA_CARGO_HOME",
        "SPIRA_TESTENV_SCRATCH_ROOT",
        "SPIRA_TESTENV_SANDBOX_TARGET_ROOT",
        "SPIRA_SCCACHE_DAV_ROOT",
    ] {
        assert_eq!(
            get(unset),
            Some(None),
            "{unset} must be a line even when unset"
        );
    }
    assert_eq!(
        roots
            .iter()
            .filter(|(n, _)| n.starts_with("SPIRA_DWARF_BUILD_BASE"))
            .count(),
        2
    );
}

#[test_id(tl04wos)]
#[test]
fn placement_roots_ask_podman_for_the_volume_path_and_keep_it_when_unanswered() {
    let asked = std::cell::RefCell::new(Vec::new());
    let roots = crate::real::podman_placement_roots(|f| {
        asked.borrow_mut().push(f.to_string());
        (f == "GraphRoot").then(|| "srv/ssd-a/containers".into())
    });
    assert_eq!(*asked.borrow(), vec!["GraphRoot", "VolumePath"]);
    assert_eq!(
        roots[0],
        (
            "podman graphroot".to_string(),
            Some("srv/ssd-a/containers".into())
        )
    );
    assert_eq!(roots[1], ("podman volume path".to_string(), None));
    let f = Fake::default();
    f.unnamed_roots.borrow_mut().push(roots[1].0.clone());
    let lines = check_disk_placement(&f);
    assert_eq!(levels(&lines), vec![Level::Warn]);
    assert!(
        lines[0].msg.contains("podman volume path") && lines[0].msg.contains("cannot tell"),
        "{:?}",
        lines[0].msg
    );
}

#[test_id(txz2ktc)]
#[test]
fn the_real_placement_roots_list_the_podman_volume_path_with_or_without_an_answer() {
    use crate::ports::World;
    let t = testkit::TempDir::new("doctor-podman-roots");
    let (empty, bin) = (t.join("empty"), t.join("bin"));
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let real = |path: &Path| crate::real::Real {
        home: t.join("spira"),
        env: [("PATH".to_string(), path.display().to_string())].into(),
        lc: String::new(),
        child_env: Vec::new(),
    };
    let find = |roots: &[(String, Option<PathBuf>)], k: &str| {
        roots.iter().find(|(n, _)| n == k).map(|(_, p)| p.clone())
    };

    let toml = spira_config::process::fixture_home().join("testlib/complete.toml");
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    spira_config::process::with_fresh(|| {
        let silent = real(&empty).placement_roots();
        assert_eq!(find(&silent, "podman volume path"), Some(None));

        let podman = bin.join("podman");
        testkit::write_exe(&podman, "#!/bin/sh\nprintf '%s' \"$3\"\n");
        let answered = real(&bin).placement_roots();
        assert_eq!(
            find(&answered, "podman graphroot"),
            Some(Some("{{.Store.GraphRoot}}".into()))
        );
        assert_eq!(
            find(&answered, "podman volume path"),
            Some(Some("{{.Store.VolumePath}}".into()))
        );
    })
    .unwrap();
}

#[test_id(tkxu05r)]
#[test]
fn disk_placement_fails_a_volume_path_on_root_while_the_graphroot_is_elsewhere() {
    use crate::ports::Placement::*;
    let f = Fake::default();
    *f.placements.borrow_mut() = vec![
        (
            "podman graphroot".into(),
            "srv/ssd-a/containers".into(),
            Elsewhere,
        ),
        (
            "podman volume path".into(),
            "home/x/boot/volumes".into(),
            OnRoot {
                canonical: "home/x/boot/storage/volumes".into(),
                source: "mapper-root".into(),
            },
        ),
    ];
    *f.mounted_disks.borrow_mut() = Ok(vec!["sda".into(), "sdb".into()]);
    let lines = check_disk_placement(&f);
    assert_eq!(levels(&lines), vec![Level::Ok, Level::Fail]);
    assert!(
        lines[0].msg.contains("podman graphroot"),
        "{:?}",
        lines[0].msg
    );
    assert!(
        lines[1].msg.contains("podman volume path")
            && lines[1].msg.contains("home/x/boot/storage/volumes")
            && lines[1].msg.contains("mapper-root"),
        "{:?}",
        lines[1].msg
    );
}

/// A directory no test's scratch shares a device with.
fn another_device() -> &'static Path {
    Path::new(system_paths::DEV)
}

#[test_id(ts3up4x)]
#[test]
fn judge_placement_follows_a_symlink_to_where_it_lands() {
    use crate::ports::Placement::*;
    let d = testkit::TempDir::new("doctor-placement");
    let root = d.path().join("rootfs");
    let target = d.path().join("real");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mounts = format!(
        "fakedev {} ext4 rw 0 0\notherdev nowhere ext4 rw 0 0\n",
        d.path().display()
    );
    match crate::real::judge_placement(&link, &root, &mounts) {
        OnRoot { canonical, source } => {
            assert_eq!(canonical, target.canonicalize().unwrap());
            assert_eq!(source, "fakedev");
        }
        other => panic!("same device as the passed root must be on root: {other:?}"),
    }
    assert_eq!(
        crate::real::judge_placement(&link, another_device(), ""),
        Elsewhere
    );
    assert!(matches!(
        crate::real::judge_placement(&d.path().join("missing"), &root, ""),
        Unresolved(_)
    ));
}

// -------------------------------------------------------- root-disk writers (sp-ohlz3o)

fn writer(pid: u32, comm: &str, path: &str, build: bool) -> crate::ports::RootWriter {
    crate::ports::RootWriter {
        pid,
        comm: comm.into(),
        unit: "app.slice".into(),
        path: path.into(),
        build,
    }
}

#[test_id(tu5nzl1)]
#[test]
fn root_writers_fails_a_build_writer_and_warns_for_any_other() {
    use crate::ports::RootScan::Seen;
    let f = Fake::default();
    *f.root_scan.borrow_mut() = Seen(vec![
        writer(1, "cargo", "home/x/.cargo/.package-cache", true),
        writer(2, "syslogd", "var/log/syslog", false),
    ]);
    let lines = check_root_writers(&f);
    assert_eq!(levels(&lines), vec![Level::Fail, Level::Warn]);
    assert!(
        lines[0].msg.contains("cargo")
            && lines[0].msg.contains("home/x/.cargo")
            && lines[0].msg.contains("app.slice")
            && lines[0].msg.contains(": 1)"),
        "{:?}",
        lines[0].msg
    );
    assert!(lines[0]
        .detail
        .as_deref()
        .unwrap_or("")
        .contains("disk-model"));
}

#[test_id(tq840eq)]
#[test]
fn a_target_a_live_writer_holds_is_not_reported_as_unheld() {
    let f = Fake::default();
    *f.root_scan.borrow_mut() =
        crate::ports::RootScan::Seen(vec![writer(1, "rustc", "var/tmp/a-target/debug/x", true)]);
    *f.root_targets.borrow_mut() = vec!["var/tmp/a-target".into()];
    assert_eq!(levels(&check_root_writers(&f)), vec![Level::Fail]);
}

#[test_id(t0tquft)]
#[test]
fn scan_finds_a_writer_on_the_root_device_blind_without_proc_and_skips_itself() {
    use crate::ports::RootScan;
    let d = testkit::TempDir::new("doctor-scan");
    let proc = d.path().join("proc");
    let data = d.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("out");
    std::fs::write(&file, b"x").unwrap();
    for (pid, flags) in [("10", "0100002"), ("11", "0100000"), ("12", "0100002")] {
        let p = proc.join(pid);
        std::fs::create_dir_all(p.join("fd")).unwrap();
        std::fs::create_dir_all(p.join("fdinfo")).unwrap();
        std::os::unix::fs::symlink(&file, p.join("fd/3")).unwrap();
        std::fs::write(p.join("fdinfo/3"), format!("flags:\t{flags}\n")).unwrap();
        std::fs::write(p.join("comm"), "cargo\n").unwrap();
        std::fs::write(p.join("environ"), b"RUSTC_WRAPPER=/w\0").unwrap();
        std::fs::write(p.join("cgroup"), "0::/app.slice/u.service\n").unwrap();
    }
    std::fs::create_dir_all(proc.join("13")).unwrap();
    let RootScan::Seen(w) = crate::real::scan_root_writers(&proc, d.path(), 12) else {
        panic!("expected Seen")
    };
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(
        (w[0].pid, w[0].comm.as_str(), w[0].unit.as_str(), w[0].build),
        (10, "cargo", "u.service", true)
    );
    assert_eq!(w[0].path, file);
    let tgt = d.path().join("tgt");
    std::fs::create_dir_all(&tgt).unwrap();
    let p = proc.join("14");
    std::fs::create_dir_all(p.join("fd")).unwrap();
    std::fs::write(
        p.join("environ"),
        format!("CARGO_TARGET_DIR={}\0", tgt.display()),
    )
    .unwrap();
    let RootScan::Seen(w) = crate::real::scan_root_writers(&proc, d.path(), 12) else {
        panic!("expected Seen")
    };
    assert!(
        w.iter().any(|x| x.pid == 14 && x.path == tgt && x.build),
        "{w:?}"
    );
    assert!(matches!(
        crate::real::scan_root_writers(&d.path().join("none"), d.path(), 0),
        RootScan::Blind(_)
    ));
    assert!(
        matches!(
            crate::real::scan_root_writers(&proc.join("13"), d.path(), 0),
            RootScan::Blind(_)
        ),
        "no readable fd dir is blind, not empty"
    );
}

#[test_id(tgqblrt)]
#[test]
fn target_roots_are_the_tagged_children_only() {
    let d = testkit::TempDir::new("doctor-targets");
    std::fs::create_dir_all(d.path().join("a-target")).unwrap();
    std::fs::write(d.path().join("a-target/CACHEDIR.TAG"), b"").unwrap();
    std::fs::create_dir_all(d.path().join("plain")).unwrap();
    assert_eq!(
        crate::real::target_roots_in(d.path(), d.path()),
        vec![d.path().join("a-target")]
    );
    assert!(crate::real::target_roots_in(d.path(), Path::new(system_paths::PROC)).is_empty());
}

#[test_id(tgeguuu)]
#[test]
fn root_writers_warns_per_root_target_blind_and_says_ok_when_empty() {
    use crate::ports::RootScan::Blind;
    let f = Fake::default();
    assert_eq!(levels(&check_root_writers(&f)), vec![Level::Ok]);
    *f.root_targets.borrow_mut() = vec!["var/tmp/a-target".into(), "var/tmp/b-target".into()];
    let lines = check_root_writers(&f);
    assert_eq!(levels(&lines), vec![Level::Warn, Level::Warn]);
    assert!(
        lines[0].msg.contains("var/tmp/a-target"),
        "{:?}",
        lines[0].msg
    );
    *f.root_scan.borrow_mut() = Blind("no /proc".into());
    let lines = check_root_writers(&f);
    assert_eq!(levels(&lines), vec![Level::Warn, Level::Warn, Level::Warn]);
    assert!(lines[0].msg.contains("cannot tell who writes") && lines[0].msg.contains("no /proc"));
}

#[test_id(ts9re04)]
#[test]
fn root_writers_folds_twenty_writers_of_one_unit_comm_and_directory_to_one_line() {
    let f = Fake::default();
    *f.root_scan.borrow_mut() = crate::ports::RootScan::Seen(
        (0..20)
            .map(|i| writer(100 + i, "conmon", &format!("home/x/storage/f{i}"), false))
            .collect(),
    );
    let lines = check_root_writers(&f);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].msg.contains("20 pids"), "{:?}", lines[0].msg);
}

#[test_id(to136lj)]
#[test]
fn fdinfo_flags_are_writable_only_for_wronly_or_rdwr() {
    use crate::real::fdinfo_writable;
    assert!(fdinfo_writable("pos:\t0\nflags:\t0100002\nmnt_id:\t1\n"));
    assert!(fdinfo_writable("flags:\t01\n"));
    assert!(!fdinfo_writable("pos:\t0\nflags:\t0100000\n"));
    assert!(!fdinfo_writable("no flags here"));
}

#[test_id(tsej3qg)]
#[test]
fn build_is_a_harness_env_key_or_a_container_scope() {
    use crate::real::{cgroup_unit, is_build};
    assert!(is_build(
        b"PATH=/bin\0RUSTC_WRAPPER=/x/sccache\0",
        "0::/app.slice/a.service\n"
    ));
    assert!(is_build(b"CARGO_TARGET_DIR=/srv/t\0", ""));
    assert!(is_build(b"", "0::/user.slice/libpod-abc.scope/container\n"));
    assert!(is_build(
        b"PATH=/bin\0RUSTC_WRAPPER=\0",
        "0::/app.slice/a.service\n"
    ));
    assert!(!is_build(b"PATH=/bin\0", "0::/app.slice/a.service\n"));
    assert_eq!(
        cgroup_unit("0::/user.slice/libpod-abc.scope/container\n"),
        "container"
    );
}

#[test_id(t6vq650)]
#[test]
fn same_device_follows_a_symlink_and_reports_unstatable_as_none() {
    use crate::real::same_device;
    let d = testkit::TempDir::new("doctor-samedev");
    let file = d.path().join("f");
    std::fs::write(&file, b"x").unwrap();
    let link = d.path().join("l");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert_eq!(same_device(&file, d.path()), Some(true));
    assert_eq!(same_device(&link, d.path()), Some(true));
    assert_eq!(same_device(&file, another_device()), Some(false));
    assert_eq!(same_device(&d.path().join("missing"), d.path()), None);
}

// -------------------------------------------------------- compilation cache backend (sp-xtdqi)

#[test_id(teva3i6)]
#[test]
fn backend_check_is_a_no_op_when_no_store_is_configured() {
    let f = Fake::default();
    // SPIRA_SCCACHE_DAV_ADDR left unset.
    assert_eq!(levels(&check_sccache_backend(&f)), vec![Level::Ok]);
    assert!(check_sccache_backend(&f)[0]
        .msg
        .contains("no shared store configured"));
}

/// THE POSITIVE CONTROL: a configured store whose live server answers with a NON-webdav
/// `Cache location` (the local-disk shape) must FAIL on an operated box — this is the exact
/// defect sp-xtdqi exists to catch (a gate restarted the daemon before anyone re-exported
/// `SCCACHE_WEBDAV_ENDPOINT`, and it silently kept answering from disk).
#[test_id(t7rlnzo)]
#[test]
fn backend_check_fails_when_the_live_server_is_on_a_different_backend() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".into());
    *f.sccache_show_stats.borrow_mut() = Some("Compile requests                      0\nCache location                  Local disk: \"/var/cache/sccache\"\nVersion (client)                0.18.0\n".into());
    let lines = check_sccache_backend(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    assert!(
        lines[0].msg.contains("NOT on the shared store"),
        "{:?}",
        lines[0].msg
    );
    assert!(lines[0].msg.contains("Local disk"), "{:?}", lines[0].msg);
}

#[test_id(t5mp6cq)]
#[test]
fn backend_check_only_warns_off_an_operated_box() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".into());
    f.set("SPIRA_OPERATED", "0");
    *f.sccache_show_stats.borrow_mut() =
        Some("Cache location                  Local disk: \"/x\"\n".into());
    assert_eq!(levels(&check_sccache_backend(&f)), vec![Level::Warn]);
}

#[test_id(tz9nipg)]
#[test]
fn backend_check_passes_when_the_live_server_is_on_the_store() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".into());
    *f.sccache_show_stats.borrow_mut() = Some("Cache location                  webdav, name: , prefix: /\nVersion (client)                0.18.0\n".into());
    assert_eq!(levels(&check_sccache_backend(&f)), vec![Level::Ok]);
}

#[test_id(tq2mcs9)]
#[test]
fn backend_check_fails_when_show_stats_does_not_answer() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".into());
    // sccache_show_stats left at its default None.
    let lines = check_sccache_backend(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    assert!(
        lines[0].msg.contains("did not answer"),
        "{:?}",
        lines[0].msg
    );
}

#[test_id(t0mh1do)]
#[test]
fn backend_check_fails_when_show_stats_answers_with_no_cache_location_line() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".into());
    *f.sccache_show_stats.borrow_mut() = Some("some unexpected garbage\n".into());
    let lines = check_sccache_backend(&f);
    assert_eq!(levels(&lines), vec![Level::Fail]);
    assert!(
        lines[0].msg.contains("did not report a Cache location"),
        "{:?}",
        lines[0].msg
    );
}

/// THE FULL PIPELINE (sp-xtdqi-3): an address that lives only in the host config
/// document — never the environment — still feeds `check_sccache_backend`, which FAILS on
/// a fake "Local disk" location. This is the exact production scenario (configured,
/// unexported, server on the wrong backend) that used to report "no shared store
/// configured" blind, because `World::env` (`conf.sh`'s own bash capture) never carried a
/// NO-DEFAULT key like this one even when the host config document genuinely configured
/// it. `World::sccache_dav_addr` resolves this through `spira_config::process::cfg` alone
/// now (per Ryan 2026-10-05: one source of config) — the address below stands in for that
/// already-proven resolution; this test is about `check_sccache_backend`'s own judgement.
#[test_id(tfys02k)]
#[test]
fn backend_check_fails_on_an_address_resolved_from_a_fixture_config_with_nothing_exported() {
    let f = Fake::default();
    *f.sccache_dav_addr.borrow_mut() = Some("192.168.1.56:9431".to_string());
    *f.sccache_show_stats.borrow_mut() =
        Some("Cache location                  Local disk: \"/var/cache/sccache\"\n".into());
    let lines = check_sccache_backend(&f);
    assert_eq!(levels(&lines), vec![Level::Fail], "{lines:?}");
    assert!(
        lines[0].msg.contains("NOT on the shared store"),
        "{:?}",
        lines[0].msg
    );
}

// ============================================================================ events probe

#[test_id(t8fnlt4)]
#[test]
fn events_probe_no_database_warns() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    assert_eq!(levels(&check_events_probe(&f)), vec![Level::Warn]);
}

#[test_id(tb050ck)]
#[test]
fn events_probe_no_anchor_bead_warns() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    let out = check_events_probe(&f);
    assert_eq!(out[0].level, Level::Warn);
}

#[test_id(taib3lc)]
#[test]
fn events_probe_round_trip_ok() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_first_id.borrow_mut() = Some("sp-123".into());
    *f.bump_ok.borrow_mut() = true;
    *f.counter.borrow_mut() = "3".into();
    assert_eq!(levels(&check_events_probe(&f)), vec![Level::Ok]);
}

#[test_id(t28don7)]
#[test]
fn events_probe_write_refused_fails() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_first_id.borrow_mut() = Some("sp-123".into());
    *f.bump_ok.borrow_mut() = false;
    *f.counter.borrow_mut() = "0".into();
    let out = check_events_probe(&f);
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0].msg.contains("was refused"));
}

#[test_id(txs5394)]
#[test]
fn events_probe_write_discarded_fails() {
    let f = Fake::default();
    f.set("SPIRA_DB", "db");
    f.dirs.borrow_mut().push(PathBuf::from("db/.beads"));
    *f.bd_first_id.borrow_mut() = Some("sp-123".into());
    *f.bump_ok.borrow_mut() = true;
    *f.counter.borrow_mut() = "?".into();
    let out = check_events_probe(&f);
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0].msg.contains("are discarded"));
}

// ============================================================================ timers

#[test_id(t9tnh21)]
#[test]
fn a_backup_timer_never_started_disabled_or_missing_is_reported() {
    for (file, active, said) in [
        ("disabled", "inactive", "is disabled"),
        ("", "inactive", "is missing"),
        ("enabled", "inactive", "is enabled but inactive"),
    ] {
        let f = Fake::default();
        f.set("SPIRA_INSTANCE", "box");
        f.timers
            .borrow_mut()
            .insert("lc-backup.timer".into(), (file.into(), active.into()));
        let out = check_timers(&f);
        let bad: Vec<_> = out.iter().filter(|l| l.level == Level::Fail).collect();
        assert_eq!(bad.len(), 1, "{said}");
        assert!(
            bad[0].msg.contains(&format!("lc-backup.timer {said}")),
            "{}",
            bad[0].msg
        );
        assert!(
            out.iter()
                .any(|l| l.level == Level::Ok && l.msg.contains("lc-backup-drill.timer")),
            "{said}"
        );
    }
}

// ============================================================================ failed units

#[test_id(tir9coj)]
#[test]
fn failed_units_none() {
    let f = Fake::default();
    *f.failed_units.borrow_mut() = Ok(vec![]);
    assert_eq!(levels(&check_failed_units(&f)), vec![Level::Ok]);
}

#[test_id(t5wfc7o)]
#[test]
fn failed_units_outside_install_fails() {
    let f = Fake::default();
    *f.failed_units.borrow_mut() = Ok(vec!["spira-gate-prod.service".into()]);
    let out = check_failed_units(&f);
    assert_eq!(out[0].level, Level::Fail);
}

#[test_id(t600id1)]
#[test]
fn failed_units_during_install_warns() {
    let f = Fake::default();
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    *f.failed_units.borrow_mut() = Ok(vec!["spira-call-prod.service".into()]);
    let out = check_failed_units(&f);
    assert_eq!(out[0].level, Level::Warn);
    assert!(out[0].msg.contains("predates this install"));
}

#[test_id(t5h2e0n)]
#[test]
fn failed_unit_hint_names_no_journal_read() {
    for installing in [false, true] {
        let f = Fake::default();
        if installing {
            f.set("SPIRA_DOCTOR_INSTALLING", "1");
        }
        *f.failed_units.borrow_mut() = Ok(vec!["spira-gate-prod.service".into()]);
        let hint = check_failed_units(&f)[0].detail.clone().unwrap_or_default();
        assert!(
            hint.contains("systemctl --user status spira-gate-prod.service"),
            "{hint}"
        );
        assert!(!hint.contains("journal"), "{hint}");
    }
}

#[test_id(tx89rf5)]
#[test]
fn failed_units_query_fault_fails() {
    let f = Fake::default();
    *f.failed_units.borrow_mut() = Err("Failed to connect to bus".into());
    let out = check_failed_units(&f);
    assert_eq!(out[0].level, Level::Fail);
}

// ============================================================================ snapshot fresh

#[test_id(te3vkgc)]
#[test]
fn snapshot_missing_warns() {
    let f = Fake::default();
    f.set("SPIRA_RUN", "run");
    assert_eq!(levels(&check_snapshot_fresh(&f)), vec![Level::Warn]);
}

#[test_id(tctc60p)]
#[test]
fn snapshot_fresh_ok() {
    let f = Fake::default();
    *f.cockpit_snapshot.borrow_mut() = Ok(());
    f.cockpit_writer_fired(5);
    assert_eq!(levels(&check_snapshot_fresh(&f)), vec![Level::Ok]);
}

#[test_id(ti6l1u0)]
#[test]
fn no_retained_snapshot_warns_with_why() {
    let f = Fake::default();
    f.cockpit_writer_fired(5);
    let out = check_snapshot_fresh(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
}

#[test_id(taeuarf)]
#[test]
fn snapshot_stale_fails() {
    let f = Fake::default();
    f.set("SPIRA_SNAP_STALE_S", "60");
    *f.cockpit_snapshot.borrow_mut() = Ok(());
    f.cockpit_writer_fired(120);
    let out = check_snapshot_fresh(&f);
    assert_eq!(out[0].level, Level::Fail);
}

#[test_id(twh0e3s)]
#[test]
fn a_stale_snapshot_hint_names_the_scheduler_unit() {
    let f = Fake::default();
    *f.cockpit_snapshot.borrow_mut() = Ok(());
    check_snapshot_fresh(&f);
    assert_eq!(
        *f.spira_unit_asked.borrow(),
        vec![("runtime".to_string(), "service".to_string())]
    );
}

#[test_id(t291yzr)]
#[test]
fn snapshot_threshold_key_decides_between_fresh_and_stale() {
    let f = Fake::default();
    f.set("SPIRA_SNAP_STALE_S", "7");
    *f.cockpit_snapshot.borrow_mut() = Ok(());
    f.cockpit_writer_fired(20);
    assert_eq!(levels(&check_snapshot_fresh(&f)), vec![Level::Fail]);
    f.cockpit_writer_fired(0);
    assert_eq!(levels(&check_snapshot_fresh(&f)), vec![Level::Ok]);
}

#[test_id(trtqzca)]
#[test]
fn a_scheduler_that_does_not_answer_leaves_a_just_written_snapshot_stale() {
    let f = Fake::default();
    *f.cockpit_snapshot.borrow_mut() = Ok(());
    assert_eq!(levels(&check_snapshot_fresh(&f)), vec![Level::Fail]);
}

// ============================================================================ operator channel

#[test_id(t2g3erj)]
#[test]
fn operator_channel_everything_present() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("inotifywait".into(), "bin/inotifywait".into());
    let out = check_operator_channel(&f);
    assert!(out.iter().all(|l| l.level == Level::Ok));
}

#[test_id(t787kkk)]
#[test]
fn operator_channel_reports_mail_mute_only_when_on() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("inotifywait".into(), "bin/inotifywait".into());
    let has = |f: &Fake| {
        check_operator_channel(f)
            .iter()
            .any(|l| l.msg.contains("mail is muted"))
    };
    assert!(!has(&f));
    f.set("SPIRA_MAIL_MUTE", "0");
    assert!(!has(&f));
    f.set("SPIRA_MAIL_MUTE", "true");
    assert!(has(&f));
    f.set("SPIRA_MAIL_MUTE", "1");
    assert!(has(&f));
    assert!(check_operator_channel(&f)
        .iter()
        .all(|l| l.level == Level::Ok));
}

#[test_id(t7gnwky)]
#[test]
fn a_retired_mail_client_key_still_set_is_never_checked() {
    let f = Fake::default();
    f.which
        .borrow_mut()
        .insert("inotifywait".into(), "bin/inotifywait".into());
    f.set("COCKPIT_SESSIONS", "chat");
    f.set(concat!("COCKPIT", "_MAIL"), concat!("ae", "rc"));
    let out = check_operator_channel(&f);
    assert!(
        out.iter().all(|l| l.level != Level::Fail),
        "{:?}",
        out.iter().map(|l| &l.msg).collect::<Vec<_>>()
    );
}

#[test_id(tj1fldf)]
#[cfg(target_os = "linux")]
#[test]
fn operator_channel_missing_inotify_fails_when_operated() {
    let f = Fake::default();
    let out = check_operator_channel(&f);
    let line = out
        .iter()
        .find(|l| l.level == Level::Fail && l.msg.contains("inotifywait"))
        .unwrap();
    sends_back_to_spira_env(line.detail.as_deref().unwrap());
}

#[test_id(t6vmao1)]
#[cfg(target_os = "linux")]
#[test]
fn operator_channel_missing_inotify_warns_when_not_operated() {
    let f = Fake::default();
    f.set("SPIRA_OPERATED", "0");
    let out = check_operator_channel(&f);
    assert!(out
        .iter()
        .any(|l| l.level == Level::Warn && l.msg.contains("inotifywait")));
}

// ============================================================================ file watches

#[cfg(target_os = "linux")]
#[test_id(tnk63ei)]
#[test]
fn file_watches_warn_only_when_a_test_run_would_not_fit_in_what_is_left() {
    let f = Fake::default();
    let limit = 200;
    f.contents.borrow_mut().insert(
        system_paths::INOTIFY_MAX_USER_INSTANCES.into(),
        format!("{limit}\n"),
    );
    *f.watches_held.borrow_mut() = limit - TEST_RUN_WATCHES;
    let fits = check_file_watches(&f);
    assert_eq!(levels(&fits), vec![Level::Ok]);
    assert!(fits[0].msg.starts_with("112 of 200 "), "{}", fits[0].msg);

    *f.watches_held.borrow_mut() += 1;
    let short = check_file_watches(&f);
    assert_eq!(levels(&short), vec![Level::Warn]);
    let detail = short[0].detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("fs.inotify.max_user_instances=1024 | sudo tee"),
        "{detail}"
    );
}

#[cfg(target_os = "linux")]
#[test_id(tk0g9do)]
#[test]
fn an_unreadable_watch_limit_is_said_not_counted_as_room() {
    let f = Fake::default();
    let out = check_file_watches(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    run(&f);
    let report = f.stdout.borrow().join("\n");
    assert!(
        report.contains("file watches\n  warn  cannot tell fs.inotify.max_user_instances"),
        "{report}"
    );
}

// ============================================================================ concierge singleton

#[test_id(tx9actj)]
#[test]
fn concierge_singleton_none_found() {
    let f = Fake::default();
    f.set("SPIRA_REPO", "repo");
    f.exec_files.borrow_mut().push("repo/concierge.sh".into());
    assert_eq!(levels(&check_concierge_singleton(&f)), vec![Level::Ok]);
}

#[test_id(tqqq53c)]
#[test]
fn concierge_singleton_stray_found_fails() {
    let f = Fake::default();
    f.set("SPIRA_REPO", "repo");
    f.exec_files.borrow_mut().push("repo/concierge.sh".into());
    f.stray.borrow_mut().push("12345".into());
    let out = check_concierge_singleton(&f);
    assert_eq!(out[0].level, Level::Fail);
    assert!(out[0].detail.as_deref().unwrap_or("").contains("12345"));
}

#[test_id(te924sx)]
#[test]
fn concierge_singleton_resolves_from_release_when_repo_unset() {
    let f = Fake::default();
    f.set("SPIRA_HOME", "rel/spira");
    f.exec_files
        .borrow_mut()
        .push("rel/spira/../concierge.sh".into());
    assert_eq!(levels(&check_concierge_singleton(&f)), vec![Level::Ok]);
}

#[test_id(tustlkp)]
#[test]
fn concierge_singleton_no_concierge_sh_warns() {
    let f = Fake::default();
    f.set("SPIRA_REPO", "repo");
    let out = check_concierge_singleton(&f);
    assert_eq!(out[0].level, Level::Warn);
}

// ============================================================================ run() overall tally

// ============================================================================ prod checkout

fn exec_row(unit: &str, state: &str, path: &str) -> (String, String, String) {
    (unit.into(), state.into(), path.into())
}

#[test_id(tey3b8c)]
#[test]
fn prod_checkout_unit_outside_releases_fails() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Ok(vec![exec_row(
        "spira-sentinel-prod.service",
        "enabled",
        "fixture/checkout/spira/sentinel.sh",
    )]);
    let out = check_prod_checkout(&f);
    assert_eq!(levels(&out), vec![Level::Fail]);
    assert!(out[0].msg.contains("spira-sentinel-prod.service"));
    assert!(out[0]
        .detail
        .as_deref()
        .unwrap()
        .contains("fixture/checkout/spira/sentinel.sh"));
}

#[test_id(td9ms3r)]
#[test]
fn prod_checkout_all_under_releases_is_ok() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Ok(vec![exec_row(
        "spira-x.service",
        "enabled",
        "fixture/releases/current/x.sh",
    )]);
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Ok]);
}

#[test_id(tslc20g)]
#[test]
fn prod_checkout_a_program_in_the_pinned_tool_environment_is_ok_and_a_lookalike_is_not() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    f.set("HOME", "fixture/home");
    let env_bin = spira_config::spira_env_bin("fixture/home");
    *f.unit_execs.borrow_mut() = Ok(vec![exec_row(
        "spira-broker-prod.service",
        "enabled",
        &format!("{env_bin}/mosquitto"),
    )]);
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Ok]);
    *f.unit_execs.borrow_mut() = Ok(vec![exec_row(
        "spira-x.service",
        "enabled",
        &format!("{env_bin}-old/mosquitto"),
    )]);
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Fail]);
}

#[test_id(t9c1p7r)]
#[test]
fn prod_checkout_sibling_prefix_is_outside() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Ok(vec![exec_row(
        "spira-x.service",
        "enabled",
        "fixture/releases-old/x",
    )]);
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Fail]);
}

#[test_id(tsabdta)]
#[test]
fn prod_checkout_each_offender_gets_a_line() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Ok(vec![
        exec_row("a.service", "enabled", "co/a"),
        exec_row("b.service", "enabled", "fixture/releases/b"),
        exec_row("c.service", "static", "co/c"),
    ]);
    assert_eq!(
        levels(&check_prod_checkout(&f)),
        vec![Level::Fail, Level::Fail]
    );
}

#[test_id(tp5zzdj)]
#[test]
fn prod_checkout_transient_and_dwarf_units_are_not_flagged() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Ok(vec![
        exec_row("spira-job.service", "transient", "co/job"),
        exec_row("spira-dwarf-x.service", "static", "co/dwarf"),
        exec_row("spira-nopath.service", "enabled", ""),
    ]);
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Ok]);
}

#[test_id(t94ol5h)]
#[test]
fn prod_checkout_probe_failure_fails() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "fixture/releases");
    *f.unit_execs.borrow_mut() = Err("Failed to connect to bus".into());
    assert_eq!(levels(&check_prod_checkout(&f)), vec![Level::Fail]);
}

#[test_id(t6lse9t)]
#[test]
fn identity_pages_fail_when_two_repositories_are_registered_and_no_page_can_be_read() {
    let f = Fake::default();
    *f.repo_names.borrow_mut() = vec!["a".into()];
    assert_eq!(levels(&check_identity_pages(&f)), vec![Level::Ok]);
    *f.repo_names.borrow_mut() = vec!["a".into(), "b".into()];
    f.set("SPIRA_WIKI", "w");
    let unset = check_identity_pages(&f);
    assert_eq!(levels(&unset), vec![Level::Fail]);
    assert!(
        unset[0].msg.contains("SPIRA_IDENTITY_PROJECTS"),
        "{}",
        unset[0].msg
    );
    f.set("SPIRA_IDENTITY_PROJECTS", "projects");
    assert_eq!(levels(&check_identity_pages(&f)), vec![Level::Fail]);
    f.dirs.borrow_mut().push("w/projects".into());
    assert_eq!(levels(&check_identity_pages(&f)), vec![Level::Ok]);
}

#[test_id(tzd96f1)]
#[test]
fn mirror_check_warns_on_a_daemon_serving_another_state_dir() {
    let f = Fake::default();
    f.set("SPIRA_ROUND_VM_STATE_DIR", "srv/round-vm");
    *f.daemon_bases.borrow_mut() = vec!["old/place".into()];
    let lines = check_round_vm_mirror(&f);
    assert_eq!(levels(&lines), vec![Level::Warn]);
    assert!(
        lines[0].msg.contains("old/place") && lines[0].msg.contains("srv/round-vm"),
        "{:?}",
        lines[0].msg
    );
}

#[test_id(tljhnqz)]
#[test]
fn mirror_check_passes_on_the_configured_dir_and_when_no_daemon_runs() {
    let f = Fake::default();
    f.set("SPIRA_ROUND_VM_STATE_DIR", "srv/round-vm");
    assert_eq!(levels(&check_round_vm_mirror(&f)), vec![Level::Ok]);
    *f.daemon_bases.borrow_mut() = vec!["srv/round-vm/".into()];
    assert_eq!(levels(&check_round_vm_mirror(&f)), vec![Level::Ok]);
}

#[test_id(tz3vp7v)]
#[test]
fn mirror_check_defaults_the_state_dir_to_run_round_vm() {
    let f = Fake::default();
    f.set("SPIRA_RUN", "r");
    *f.daemon_bases.borrow_mut() = vec!["r/round-vm".into()];
    assert_eq!(levels(&check_round_vm_mirror(&f)), vec![Level::Ok]);
    *f.daemon_bases.borrow_mut() = vec!["elsewhere".into()];
    assert_eq!(levels(&check_round_vm_mirror(&f)), vec![Level::Warn]);
}

#[test_id(t87x8s6)]
#[test]
fn daemon_base_path_reads_only_a_git_daemon_on_the_port() {
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let argv = v(&[
        "git",
        "daemon",
        "--port=9430",
        "--base-path=x",
        "--export-all",
    ]);
    assert_eq!(crate::real::daemon_base_path(&argv, 9430), Some("x".into()));
    assert_eq!(crate::real::daemon_base_path(&argv, 9431), None);
    assert_eq!(
        crate::real::daemon_base_path(&v(&["vim", "daemon", "--port=9430", "--base-path=x"]), 9430),
        None
    );
}

#[test_id(tybookw)]
#[test]
fn dolt_telemetry_check_passes_when_disabled_and_the_backlog_is_small() {
    let f = Fake::default();
    f.env
        .borrow_mut()
        .insert("SPIRA_DOLT_DATA".into(), "d".into());
    let out = check_dolt_telemetry(&f);
    assert!(out.iter().all(|l| l.level == Level::Ok), "{out:?}");
}

#[test_id(tj9px7h)]
#[test]
fn dolt_telemetry_check_fails_when_metrics_are_not_disabled() {
    let f = Fake::default();
    f.env
        .borrow_mut()
        .insert("SPIRA_DOLT_DATA".into(), "d".into());
    *f.dolt_metrics.borrow_mut() = MetricsFlag::NotTrue;
    let out = check_dolt_telemetry(&f);
    assert!(
        out.iter()
            .any(|l| l.level == Level::Fail && l.msg.contains("metrics.disabled")),
        "{out:?}"
    );
}

#[test_id(tln7lht)]
#[test]
fn dolt_telemetry_check_says_it_could_not_read_the_flag_and_why() {
    let f = Fake::default();
    f.env
        .borrow_mut()
        .insert("SPIRA_DOLT_DATA".into(), "d".into());
    *f.dolt_metrics.borrow_mut() = MetricsFlag::Unreadable {
        program: "dolt".into(),
        cause: Unread::Deadline { secs: "5".into() },
        stderr: "warming up".into(),
    };
    let out = check_dolt_telemetry(&f);
    let fails: Vec<_> = out.iter().filter(|l| l.level == Level::Fail).collect();
    assert_eq!(fails.len(), 1, "{out:?}");
    assert_eq!(
        fails[0].msg,
        "cannot read dolt metrics.disabled — no answer within 5 s"
    );
    let detail = fails[0].detail.as_deref().unwrap();
    assert!(detail.contains("dolt stderr: warming up"), "{detail}");
    assert!(!detail.contains("--add"), "{detail}");
    assert!(
        out.iter().all(|l| !l.msg.contains("is not true")),
        "{out:?}"
    );
}

#[test_id(tg68s52)]
#[test]
fn dolt_telemetry_check_names_each_way_the_read_did_not_finish() {
    for (cause, observed) in [
        (Unread::NotFound, "program not found"),
        (Unread::NotExecutable, "not executable"),
        (Unread::Signal(9), "killed by signal 9"),
        (Unread::NotStarted("exec format".into()), "exec format"),
    ] {
        let f = Fake::default();
        f.env
            .borrow_mut()
            .insert("SPIRA_DOLT_DATA".into(), "d".into());
        *f.dolt_metrics.borrow_mut() = MetricsFlag::Unreadable {
            program: "dolt".into(),
            cause,
            stderr: "said".into(),
        };
        let out = check_dolt_telemetry(&f);
        let fails: Vec<_> = out.iter().filter(|l| l.level == Level::Fail).collect();
        assert_eq!(fails.len(), 1, "{out:?}");
        assert!(fails[0].msg.contains("cannot read"), "{out:?}");
        assert!(fails[0].msg.contains(observed), "{out:?}");
        let detail = fails[0].detail.as_deref().unwrap();
        assert!(detail.contains("dolt stderr: said"), "{detail}");
        if observed == "program not found" {
            sends_back_to_spira_env(detail);
            assert!(detail.contains("SPIRA_DOLT_BIN"), "{detail}");
        }
        assert!(!detail.contains("--add"), "{detail}");
    }
}

#[test_id(t97gv7d)]
#[test]
fn dolt_telemetry_check_fails_on_an_events_backlog_over_the_bound() {
    let f = Fake::default();
    f.env
        .borrow_mut()
        .insert("SPIRA_DOLT_DATA".into(), "d".into());
    *f.dolt_events.borrow_mut() = 101;
    assert!(check_dolt_telemetry(&f)
        .iter()
        .any(|l| l.level == Level::Fail && l.msg.contains("eventsData")));
    *f.dolt_events.borrow_mut() = 100;
    assert!(check_dolt_telemetry(&f)
        .iter()
        .all(|l| l.level == Level::Ok));
}

#[test_id(tarift7)]
#[test]
fn dolt_telemetry_check_is_silent_on_a_host_that_runs_no_dolt_server() {
    let f = Fake::default();
    *f.dolt_metrics.borrow_mut() = MetricsFlag::NotTrue;
    *f.dolt_events.borrow_mut() = 500;
    assert!(check_dolt_telemetry(&f).is_empty());
}

fn root_fixture(state: Option<bool>) -> Fake {
    let f = Fake::default();
    f.env.borrow_mut().insert("SPIRA_DB".into(), "db".into());
    f.files
        .borrow_mut()
        .push(PathBuf::from("db/.beads/metadata.json"));
    f.store_meta.borrow_mut().insert(
        PathBuf::from("db/.beads/metadata.json"),
        StoreMeta {
            dolt_server_host: "127.0.0.1".into(),
            dolt_server_port: Some(3307),
            ..Default::default()
        },
    );
    *f.root_passwordless.borrow_mut() = state;
    f
}

#[test_id(t1kymmo)]
#[test]
fn doctor_flags_a_passwordless_dolt_root() {
    let out = check_root_closed(&root_fixture(Some(true)));
    assert!(
        out.iter()
            .any(|l| l.level == Level::Fail && l.msg.contains("passwordless")),
        "{out:?}"
    );
}

#[test_id(t3rwr98)]
#[test]
fn doctor_accepts_a_closed_dolt_root_and_is_silent_when_it_cannot_probe() {
    assert!(check_root_closed(&root_fixture(Some(false)))
        .iter()
        .all(|l| l.level == Level::Ok));
    assert!(check_root_closed(&root_fixture(None)).is_empty());
}

// ============================================================================ git hooks

fn hooks_fixture(path: Option<&str>) -> Fake {
    hooks_fixture_at("repo", path)
}

fn hooks_fixture_at(repo: &str, path: Option<&str>) -> Fake {
    let f = Fake::default();
    f.set("SPIRA_REPO", repo);
    f.set("SPIRA_HOME", &format!("{repo}/spira"));
    *f.hooks_path.borrow_mut() = path.map(String::from);
    f
}

#[test_id(t437xd8)]
#[test]
fn hooks_path_fails_naming_a_displaced_value() {
    let out = check_hooks_path(&hooks_fixture(Some("somewhere/else")));
    assert_eq!(levels(&out), vec![Level::Fail]);
    assert!(
        out[0].msg.contains("somewhere/else") && out[0].msg.contains("repo/spira/hooks"),
        "{:?}",
        out[0].msg
    );
}

#[test_id(tinww7y)]
#[test]
fn hooks_path_fails_when_unset() {
    assert_eq!(
        levels(&check_hooks_path(&hooks_fixture(None))),
        vec![Level::Fail]
    );
}

#[test_id(ts3pui7)]
#[test]
fn hooks_path_passes_relative_and_absolute_forms() {
    assert_eq!(
        levels(&check_hooks_path(&hooks_fixture(Some("spira/hooks")))),
        vec![Level::Ok]
    );
    let root = testkit::TempDir::new("doctor-hooks-path");
    let repo = root.join("repo").display().to_string();
    let abs = format!("{repo}/spira/hooks/");
    assert_eq!(
        levels(&check_hooks_path(&hooks_fixture_at(&repo, Some(&abs)))),
        vec![Level::Ok]
    );
}

const STORE_A: &str = "nix/store/aaa-spira-env";
const DIGEST_A: &str = "aaaaaaaaaaaa1111aaaaaaaaaaaa1111";
const DIGEST_B: &str = "bbbbbbbbbbbb2222bbbbbbbbbbbb2222";

fn env_fixture(recorded: &str, wanted: &str, bd: &str) -> Fake {
    let f = Fake::default();
    f.set("HOME", "h");
    *f.env_programs.borrow_mut() = vec!["bd".into()];
    *f.env_installed.borrow_mut() = Some(STORE_A.into());
    *f.env_recorded.borrow_mut() = Some(recorded.into());
    *f.env_wanted.borrow_mut() = Ok(wanted.into());
    f.which.borrow_mut().insert("bd".into(), PathBuf::from(bd));
    f
}

#[test_id(tqxutg3)]
#[test]
fn spira_env_is_clean_when_the_stamp_is_the_releases_flake_digest_and_the_tool_resolves_inside() {
    let out = check_spira_env(&env_fixture(
        DIGEST_A,
        DIGEST_A,
        "h/.local/lib/spira-env/bin/bd",
    ));
    assert_eq!(levels(&out), vec![Level::Ok]);
    assert!(
        out[0]
            .msg
            .contains("matches this release's flake (aaaaaaaaaaaa)"),
        "{:?}",
        out[0].msg
    );
}

#[test_id(tu3eqo3)]
#[test]
fn spira_env_names_both_digests_when_the_stamp_differs() {
    let f = env_fixture(DIGEST_A, DIGEST_B, "h/.local/lib/spira-env/bin/bd");
    let out = check_spira_env(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert!(out[0].msg.contains("drifted"), "{:?}", out[0].msg);
    let d = out[0].detail.as_deref().unwrap();
    assert!(
        d.contains(DIGEST_A) && d.contains(DIGEST_B) && d.contains(STORE_A),
        "{d}"
    );
}

#[test_id(to4ai8p)]
#[test]
fn spira_env_without_a_source_stamp_warns_that_it_predates_stamps() {
    let f = env_fixture(DIGEST_A, DIGEST_A, "h/.local/lib/spira-env/bin/bd");
    *f.env_recorded.borrow_mut() = None;
    let out = check_spira_env(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert!(out[0].msg.contains("no source stamp"), "{:?}", out[0].msg);
}

#[test_id(tzo8wc3)]
#[test]
fn spira_env_reports_a_release_whose_flake_cannot_be_read() {
    let f = env_fixture(DIGEST_A, DIGEST_A, "h/.local/lib/spira-env/bin/bd");
    *f.env_wanted.borrow_mut() = Err("cannot read flake.lock".into());
    let out = check_spira_env(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert_eq!(out[0].detail.as_deref(), Some("cannot read flake.lock"));
}

#[test_id(tearsvw)]
#[test]
fn spira_env_flags_a_stray_binary_ahead_of_the_env() {
    let f = env_fixture(DIGEST_A, DIGEST_A, "h/.local/bin/bd");
    let out = check_spira_env(&f);
    assert_eq!(levels(&out), vec![Level::Ok, Level::Warn]);
    assert!(out[1].msg.contains("h/.local/bin/bd"), "{:?}", out[1].msg);
    f.env_programs.borrow_mut().clear();
    let unlisted = check_spira_env(&f);
    assert_eq!(levels(&unlisted), vec![Level::Ok, Level::Warn]);
    assert!(unlisted[1].msg.contains("cannot tell"), "{unlisted:?}");
}

fn dangling(link: &str, target: &str) -> spira_config::dangling_links::Dangling {
    spira_config::dangling_links::Dangling {
        link: link.into(),
        target: target.into(),
    }
}

#[test_id(tm1dsug)]
#[test]
fn a_dangling_bin_link_into_the_releases_or_the_env_is_a_warning_naming_the_link_and_target() {
    let f = Fake::default();
    *f.dangling.borrow_mut() = Ok(vec![
        dangling(
            "h/.local/bin/cockpit-remote",
            "r/current/cockpit/remote/cockpit-remote",
        ),
        dangling("h/.local/bin/hunk", "h/.local/lib/spira-env/bin/hunk"),
    ]);
    let out = check_dangling_bin_links(&f);
    assert_eq!(levels(&out), vec![Level::Warn, Level::Warn]);
    assert!(
        out[0].msg.contains("h/.local/bin/cockpit-remote")
            && out[0]
                .msg
                .contains("r/current/cockpit/remote/cockpit-remote"),
        "{:?}",
        out[0].msg
    );
    assert!(
        out[1].msg.contains("h/.local/bin/hunk")
            && out[1].msg.contains("h/.local/lib/spira-env/bin/hunk"),
        "{:?}",
        out[1].msg
    );
    assert!(
        out[0].detail.as_deref().unwrap().contains("spira-install"),
        "{:?}",
        out[0].detail
    );
}

#[test_id(tazjh8u)]
#[test]
fn bin_links_that_all_resolve_are_one_ok_line() {
    let f = Fake::default();
    *f.dangling.borrow_mut() = Ok(Vec::new());
    assert_eq!(levels(&check_dangling_bin_links(&f)), vec![Level::Ok]);
}

#[test_id(t0hs52e)]
#[test]
fn an_unreadable_bin_directory_is_a_warning_never_an_ok() {
    let f = Fake::default();
    *f.dangling.borrow_mut() = Err("cannot read h/.local/bin: denied".into());
    let out = check_dangling_bin_links(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert!(out[0].msg.contains("denied"), "{:?}", out[0].msg);
}

#[test_id(tgqqznb)]
#[test]
fn spira_env_flags_a_commit_stamped_dev_build() {
    let f = env_fixture(DIGEST_A, DIGEST_A, "h/.local/bin/bd");
    f.tool_versions.borrow_mut().insert(
        PathBuf::from("h/.local/bin/bd"),
        "bd version 1.3.1 (dev: abc1234)".into(),
    );
    let out = check_spira_env(&f);
    assert!(out.iter().any(|l| l.msg.contains("dev build")), "{out:?}");
}

#[test_id(tfrya0t)]
#[test]
fn spira_env_warns_once_when_not_installed() {
    let f = env_fixture(DIGEST_A, DIGEST_A, "h/.local/lib/spira-env/bin/bd");
    *f.env_installed.borrow_mut() = None;
    *f.env_recorded.borrow_mut() = None;
    assert_eq!(levels(&check_spira_env(&f)), vec![Level::Warn]);
}

#[test_id(tu6hqzz)]
#[test]
fn the_real_world_scans_home_bin_against_the_releases_directory_and_the_env() {
    let t = testkit::TempDir::new("doctor-dangling-real");
    let (home, releases) = (t.join("home"), t.join("releases"));
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(releases.join("current")).unwrap();
    std::fs::write(releases.join("current/live"), "").unwrap();
    let env_gone = home.join(spira_config::SPIRA_ENV_REL).join("bin/gone");
    let rel_gone = releases.join("current/gone");
    for (name, target) in [
        ("env", env_gone.clone()),
        ("rel", rel_gone.clone()),
        ("live", releases.join("current/live")),
        ("outside", t.join("nowhere")),
    ] {
        std::os::unix::fs::symlink(target, bin.join(name)).unwrap();
    }
    let found = crate::real::dangling_in(&home, &releases).unwrap();
    let got: Vec<_> = found
        .iter()
        .map(|d| (d.link.clone(), d.target.clone()))
        .collect();
    assert_eq!(
        got,
        [(bin.join("env"), env_gone), (bin.join("rel"), rel_gone)]
    );
    std::fs::remove_dir_all(&bin).unwrap();
    assert!(crate::real::dangling_in(&home, &releases).is_err());
}

/// A release tree with no list of dependencies: the answers come from its manifests, the installed
/// env's `bin/` and the flake.
#[test_id(t2ipm8y)]
#[test]
fn a_release_with_no_dependency_list_names_a_missing_program_and_a_shadowed_tool() {
    let t = testkit::TempDir::new("doctor-no-list");
    let (home, release, host) = (t.join("home"), t.join("release"), t.join("host"));
    std::fs::create_dir_all(release.join("spira")).unwrap();
    std::fs::write(
        release.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(release.join("a")).unwrap();
    std::fs::write(
        release.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\n[[bin]]\nname = \"here\"\n[[bin]]\nname = \"never-listed\"\n",
    )
    .unwrap();
    let env_bin = PathBuf::from(spira_config::spira_env_bin(&home.display().to_string()));
    std::fs::create_dir_all(&env_bin).unwrap();
    std::fs::create_dir_all(&host).unwrap();
    testkit::write_exe(release.join("spira/here"), "#!/bin/sh\n");
    testkit::write_exe(release.join("spira/gate.sh"), "#!/bin/sh\n");
    testkit::write_exe(env_bin.join("tool"), "#!/bin/sh\n");
    testkit::write_exe(host.join("tool"), "#!/bin/sh\necho tool 1.0\n");
    let path = [&host, &release.join("spira"), &env_bin]
        .map(|d| d.display().to_string())
        .join(":");
    let env = [
        ("HOME".to_string(), home.display().to_string()),
        ("PATH".to_string(), path),
    ]
    .into();
    let real = crate::real::Real {
        home: release.join("spira"),
        env,
        lc: String::new(),
        child_env: Vec::new(),
    };

    let tools = check_release_tools(&real);
    assert_eq!(levels(&tools), vec![Level::Fail], "{tools:?}");
    assert_eq!(tools[0].msg, "not on PATH: never-listed");

    assert_eq!(real.spira_env_programs(), Ok(vec!["tool".to_string()]));
    for flake in ["flake.nix", "flake.lock"] {
        std::fs::write(release.join(flake), flake).unwrap();
    }
    std::fs::write(
        home.join(spira_config::SPIRA_ENV_SOURCE_REL),
        "an-older-flake\n",
    )
    .unwrap();
    let said: Vec<String> = check_spira_env(&real).into_iter().map(|l| l.msg).collect();
    assert_eq!(
        said,
        [
            "spira-env has drifted from this release's flake".to_string(),
            format!(
                "tool resolves to {}, outside spira-env",
                host.join("tool").display()
            ),
        ]
    );

    std::fs::remove_dir_all(&env_bin).unwrap();
    assert!(real.spira_env_programs().is_err());
    std::fs::remove_file(release.join("Cargo.toml")).unwrap();
    let unread = check_release_tools(&real);
    assert_eq!(levels(&unread), vec![Level::Fail], "{unread:?}");
    assert!(unread[0].msg.contains("cannot tell"), "{unread:?}");
}

#[test_id(tjmsxum)]
#[test]
fn the_real_world_reads_the_stamp_the_releases_digest_and_the_env_bin() {
    let t = testkit::TempDir::new("doctor-env-real");
    let (home, release) = (t.join("home"), t.join("release"));
    std::fs::create_dir_all(home.join(spira_config::SPIRA_ENV_REL).join("bin")).unwrap();
    std::fs::create_dir_all(release.join("spira")).unwrap();
    for (name, body) in [("flake.nix", "a"), ("flake.lock", "bc")] {
        std::fs::write(release.join(name), body).unwrap();
    }
    std::fs::write(home.join(spira_config::SPIRA_ENV_REL).join("bin/bd"), "").unwrap();
    let env = [("HOME".to_string(), home.display().to_string())].into();
    let real = crate::real::Real {
        home: release.join("spira"),
        env,
        lc: String::new(),
        child_env: Vec::new(),
    };
    assert_eq!(real.spira_env_recorded(), None);
    let digest = spira_config::flake_digest(&release).unwrap();
    std::fs::write(
        home.join(spira_config::SPIRA_ENV_SOURCE_REL),
        format!("{digest}\n"),
    )
    .unwrap();
    assert_eq!(real.spira_env_recorded(), Some(digest.clone()));
    assert_eq!(real.spira_env_wanted(), Ok(digest));
}

// ============================================================================ mail submission

fn submission(status: &str) -> Vec<Line> {
    let f = Fake::default();
    *f.submission.borrow_mut() = Some(status.to_string());
    check_submission(&f)
}

const HEALTHY: &str = "configured=1\ntailnet=1\nlistening=1\naddr=100.64.0.1:2587\niface=tailscale0\nfirewall=open\ncert_days=80\npassword=ok\n";

#[test_id(tpm4b9c)]
#[test]
fn submission_without_the_operator_grant_names_the_command() {
    let out = submission("configured=0\ntailnet=1\noperator=missing\n");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].level, Level::Warn);
    assert!(
        out[0]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("tailscale set --operator"),
        "{:?}",
        out[0].detail
    );
}

#[test_id(t96o67v)]
#[test]
fn submission_absent_binary_is_silent() {
    assert!(check_submission(&Fake::default()).is_empty());
}

#[test_id(t36743d)]
#[test]
fn submission_healthy_is_all_ok() {
    assert!(submission(HEALTHY).iter().all(|l| l.level == Level::Ok));
}

#[test_id(twi0e20)]
#[test]
fn submission_not_listening_hint_points_at_the_producers_log() {
    let out = submission(&HEALTHY.replace("listening=1", "listening=0"));
    let hint = out
        .iter()
        .find(|l| l.msg.contains("not listening"))
        .and_then(|l| l.detail.clone())
        .unwrap_or_default();
    assert!(
        hint.contains("scheduler's log") && hint.contains("`spira-submission:`"),
        "{hint}"
    );
    assert!(!hint.contains("journal"), "{hint}");
}

#[test_id(t68igba)]
#[test]
fn submission_configured_but_not_listening_fails() {
    let out = submission(&HEALTHY.replace("listening=1", "listening=0"));
    assert!(
        out.iter()
            .any(|l| l.level == Level::Fail && l.msg.contains("not listening")),
        "{out:?}"
    );
}

#[test_id(t4kvm1m)]
#[test]
fn submission_listening_behind_a_closed_firewall_is_its_own_row() {
    let out = submission(&HEALTHY.replace("firewall=open", "firewall=closed"));
    let l = out
        .iter()
        .find(|l| l.level == Level::Fail)
        .expect("a failing row");
    assert!(
        l.msg.contains("unreachable on the tailnet interface"),
        "{l:?}"
    );
    assert!(!l.msg.contains("not listening"));
    assert!(l
        .detail
        .as_deref()
        .unwrap()
        .contains("ufw allow in on tailscale0 to any port 2587"));
}

#[test_id(tjocib0)]
#[test]
fn submission_certificate_under_21_days_warns_and_expired_fails() {
    let out = submission(&HEALTHY.replace("cert_days=80", "cert_days=20"));
    assert!(
        out.iter()
            .any(|l| l.level == Level::Warn && l.msg.contains("expires in 20 days")),
        "{out:?}"
    );
    assert!(submission(&HEALTHY.replace("cert_days=80", "cert_days=21"))
        .iter()
        .all(|l| l.level == Level::Ok));
    assert!(submission(&HEALTHY.replace("cert_days=80", "cert_days=0"))
        .iter()
        .any(|l| l.level == Level::Fail));
}

#[test_id(tktmo96)]
#[test]
fn submission_password_drift_fails() {
    let out = submission(&HEALTHY.replace("password=ok", "password=drifted"));
    assert!(
        out.iter()
            .any(|l| l.level == Level::Fail && l.msg.contains("drifted")),
        "{out:?}"
    );
}

#[test_id(ta8epvn)]
#[test]
fn submission_unconfigured_warns_only_when_tailscale_is_up() {
    assert_eq!(
        submission("configured=0\ntailnet=1\n")[0].level,
        Level::Warn
    );
    assert_eq!(submission("configured=0\ntailnet=0\n")[0].level, Level::Ok);
}

fn tailscale_off(f: Fake) -> Fake {
    f.env
        .borrow_mut()
        .insert("SPIRA_TAILSCALE".into(), "false".into());
    f
}

#[test_id(t5ub6qb)]
#[test]
fn with_tailscale_off_the_funnel_check_is_silent_and_the_unconfigured_submission_line_names_no_tailscale(
) {
    let out = check_funnel(&tailscale_off(funnel_world("9123", None)));
    assert!(out.is_empty(), "{out:?}");
    let f = tailscale_off(Fake::default());
    *f.submission.borrow_mut() = Some("configured=0\n".to_string());
    let out = check_submission(&f);
    assert_eq!(levels(&out), [Level::Ok]);
    let said = format!("{} {:?}", out[0].msg, out[0].detail).to_lowercase();
    assert!(
        !said.contains("tailscale") && !said.contains("tailnet"),
        "{said}"
    );
}

#[test_id(tlcnmi3)]
#[test]
fn with_tailscale_off_a_configured_submission_is_still_judged_without_naming_tailscale() {
    let f = tailscale_off(Fake::default());
    *f.submission.borrow_mut() = Some(
        "configured=1\nlistening=1\naddr=10.0.0.1:2587\niface=eth0\nfirewall=closed\ncert_days=5\npassword=missing\n"
            .to_string(),
    );
    let out = check_submission(&f);
    assert_eq!(levels(&out), [Level::Fail, Level::Warn, Level::Fail]);
    for l in &out {
        let said = format!("{} {:?}", l.msg, l.detail).to_lowercase();
        assert!(
            !said.contains("tailscale") && !said.contains("tailnet"),
            "{said}"
        );
    }
}

#[test_id(t12bg97)]
#[test]
fn an_unset_tailscale_switch_is_refused_by_name_by_the_funnel_check() {
    let f = funnel_world("9123", None);
    f.env.borrow_mut().remove("SPIRA_TAILSCALE");
    let out = check_funnel(&f);
    assert_eq!(levels(&out), [Level::Fail]);
    assert!(out[0].msg.contains("SPIRA_TAILSCALE"), "{}", out[0].msg);
}

#[test_id(tj2dcxs)]
#[test]
fn dovecot_dropin_absent_where_dovecot_is_not_installed_says_nothing() {
    assert!(check_dovecot_dropin(&Fake::default()).is_empty());
}

#[test_id(tdxbx4a)]
#[test]
fn dovecot_dropin_missing_warns_and_present_is_ok() {
    let f = Fake::default();
    f.files.borrow_mut().push(
        Path::new(&format!(
            "{}/dovecot.service",
            system_paths::USR_LIB_SYSTEMD_SYSTEM
        ))
        .to_path_buf(),
    );
    let out = check_dovecot_dropin(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert!(out[0].detail.as_deref().unwrap().contains("--system-user"));
    assert!(out[0]
        .detail
        .as_deref()
        .unwrap()
        .contains("systemctl restart dovecot"));
    f.files
        .borrow_mut()
        .push(Path::new(system_paths::DOVECOT_DROPIN).to_path_buf());
    assert_eq!(levels(&check_dovecot_dropin(&f)), vec![Level::Ok]);
}

#[test_id(tehibem)]
#[test]
fn the_channel_is_ok_only_where_the_managed_settings_admit_the_plugin() {
    let judged = |text: Option<&str>| {
        let f = Fake::default();
        f.which
            .borrow_mut()
            .insert("claude".into(), PathBuf::from("bin/claude"));
        if let Some(text) = text {
            f.contents.borrow_mut().insert(
                PathBuf::from(system_paths::CLAUDE_MANAGED_SETTINGS),
                text.to_string(),
            );
        }
        check_channel_managed_settings(&f)
    };
    for planted in [
        None,
        Some(
            r#"{"channelsEnabled": true, "allowedChannelPlugins": [{"marketplace": "other", "plugin": "x"}]}"#,
        ),
        Some(
            r#"{"channelsEnabled": false, "allowedChannelPlugins": [{"marketplace": "spira", "plugin": "spira-sub"}]}"#,
        ),
        Some("{not json"),
    ] {
        let out = judged(planted);
        assert_eq!(levels(&out), vec![Level::Fail], "{planted:?}");
        let detail = out[0].detail.as_deref().unwrap();
        assert!(
            detail.contains("\"allowedChannelPlugins\"") && detail.contains("sudo "),
            "{detail}"
        );
        assert!(
            detail.contains(system_paths::CLAUDE_MANAGED_SETTINGS),
            "{detail}"
        );
    }
    let admitting = r#"{"channelsEnabled": true, "allowedChannelPlugins": [{"marketplace": "other", "plugin": "x"}, {"marketplace": "spira", "plugin": "spira-sub"}]}"#;
    assert_eq!(levels(&judged(Some(admitting))), vec![Level::Ok]);
}

#[test_id(t7luptv)]
#[test]
fn installing_only_warns_of_the_managed_settings_so_the_phase_that_prints_them_is_reached() {
    let f = Fake::default();
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    let out = check_channel_managed_settings(&f);
    assert_eq!(levels(&out), vec![Level::Warn]);
    assert!(
        out[0].detail.as_deref().unwrap().contains("sudo "),
        "{out:?}"
    );
}

const PLUGIN_ENTRY: &str = r#"[{"id": "spira-sub@spira", "scope": "user", "enabled": false,
    "readFromFolder": "rels/current/spira/claude-plugins/spira-sub"}]"#;

/// A host whose current release ships the plugin and whose managed settings admit it.
fn concierge_host(list: Result<&str, &str>) -> Fake {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "rels");
    f.dirs
        .borrow_mut()
        .push(PathBuf::from("rels/current/spira/claude-plugins"));
    f.contents.borrow_mut().insert(
        PathBuf::from(system_paths::CLAUDE_MANAGED_SETTINGS),
        spira_config::claude_channel::MANAGED_SETTINGS_JSON.to_string(),
    );
    *f.plugin_list.borrow_mut() = list.map(str::to_string).map_err(str::to_string);
    f.which
        .borrow_mut()
        .insert("claude".into(), PathBuf::from("bin/claude"));
    f
}

/// What `run` prints under the "concierge" heading.
fn concierge_section(f: &Fake) -> Vec<String> {
    run(f);
    let out = f.stdout.borrow();
    let at = out
        .iter()
        .position(|l| l == "concierge")
        .expect("a concierge section");
    out[at + 1..]
        .iter()
        .take_while(|l| !l.is_empty())
        .cloned()
        .collect()
}

#[test_id(tk54lfg)]
#[test]
fn an_admitted_channel_whose_plugin_the_client_lacks_fails_the_concierge_section() {
    let said = concierge_section(&concierge_host(Ok("[]"))).join("\n");
    assert!(
        said.contains("FAIL") && said.contains("rels/current/bin/spira-install --channel-plugin"),
        "{said}"
    );
}

#[test_id(t3xe1vd)]
#[test]
fn the_channel_plugin_is_ok_only_where_the_client_lists_it_from_the_current_release() {
    let out = check_channel_plugin_installed(&concierge_host(Ok(PLUGIN_ENTRY)));
    assert_eq!(levels(&out), vec![Level::Ok], "{out:?}");
    for (list, why) in [
        (Ok("[]".to_string()), "no spira-sub@spira entry"),
        (
            Ok(PLUGIN_ENTRY.replace("rels/current/", "rels/0123abc/")),
            "rels/0123abc/",
        ),
        (
            Err("claude plugin list failed"),
            "claude plugin list failed",
        ),
    ] {
        let out = check_channel_plugin_installed(&concierge_host(list.as_deref().map_err(|e| *e)));
        assert_eq!(levels(&out), vec![Level::Fail], "{list:?}");
        assert!(out[0].msg.contains(why), "{list:?}: {}", out[0].msg);
        assert!(
            out[0]
                .detail
                .as_deref()
                .unwrap()
                .contains("rels/current/bin/spira-install --channel-plugin"),
            "{out:?}"
        );
    }
}

#[test_id(tfo1j84)]
#[test]
fn installing_only_warns_of_a_missing_channel_plugin_and_a_release_without_one_says_nothing() {
    let f = concierge_host(Ok("[]"));
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    assert_eq!(
        levels(&check_channel_plugin_installed(&f)),
        vec![Level::Warn]
    );
    f.dirs.borrow_mut().clear();
    assert!(check_channel_plugin_installed(&f).is_empty());
}

#[test_id(tly8g50)]
#[test]
fn an_unset_releases_directory_is_named_rather_than_read_as_a_relative_path() {
    let f = concierge_host(Ok(PLUGIN_ENTRY));
    f.set("SPIRA_RELEASES", "");
    let out = check_channel_plugin_installed(&f);
    assert_eq!(levels(&out), vec![Level::Fail]);
    assert!(out[0].msg.contains("SPIRA_RELEASES is not set"), "{out:?}");
}

#[test_id(thx1nsn)]
#[test]
fn a_host_with_no_agent_client_is_warned_of_the_channel_and_never_failed() {
    let f = concierge_host(Err("claude is not on PATH"));
    f.which.borrow_mut().clear();
    f.contents.borrow_mut().clear();
    assert_eq!(
        levels(&check_channel_managed_settings(&f)),
        vec![Level::Warn]
    );
    let out = check_channel_plugin_installed(&f);
    assert_eq!(levels(&out), vec![Level::Warn], "{out:?}");
    assert!(
        out[0].detail.as_deref().is_some_and(|d| d.contains(
            "Install the agent client, then run: rels/current/bin/spira-install --channel-plugin"
        )),
        "{out:?}"
    );
}

fn builder_on_its_own_account(credentials: Option<&str>) -> Fake {
    let f = Fake::default();
    let dir = PathBuf::from("accounts/builder");
    f.claude_dirs
        .borrow_mut()
        .push(("builder".into(), dir.clone()));
    if let Some(c) = credentials {
        f.contents
            .borrow_mut()
            .insert(dir.join(".credentials.json"), c.to_string());
    }
    f
}

#[test_id(tvblcva)]
#[test]
fn a_signed_in_directory_is_ok_with_its_subscription_and_tier() {
    let f = builder_on_its_own_account(Some(
        r#"{"claudeAiOauth":{"refreshToken":"r","subscriptionType":"max","rateLimitTier":"max_5x"}}"#,
    ));
    let out = check_claude_sign_ins(&f);
    assert_eq!(levels(&out), vec![Level::Ok], "{out:?}");
    assert_eq!(
        out[0].msg,
        "builder: accounts/builder signed in (max, max_5x); no reading yet"
    );
}

#[test_id(tqsguxv)]
#[test]
fn a_directory_with_no_sign_in_fails_with_the_login_and_unset_commands() {
    let f = builder_on_its_own_account(None);
    let out = check_claude_sign_ins(&f);
    assert_eq!(levels(&out), vec![Level::Fail], "{out:?}");
    assert!(
        out[0]
            .msg
            .contains("builder: accounts/builder holds no Claude sign-in"),
        "{out:?}"
    );
    let detail = out[0].detail.as_deref().unwrap();
    assert!(
        detail.contains("CLAUDE_CONFIG_DIR=accounts/builder claude")
            && detail.contains("/login")
            && detail.contains("spira-config unset persona.builder.sign_ins"),
        "{detail}"
    );
}

#[test_id(toyxw51)]
#[test]
fn a_signed_in_directory_line_names_both_percents_and_the_age_of_its_reading() {
    let creds = r#"{"claudeAiOauth":{"refreshToken":"r","subscriptionType":"max","rateLimitTier":"max_5x"}}"#;
    let f = builder_on_its_own_account(Some(creds));
    f.set("SPIRA_RUN", "run-fixture");
    let seen = spira_config::vtime::now_epoch() as i64 - 240;
    let body = format!(
        r#"{{"dir":"accounts/builder","five_hour":{{"util":0.34,"resets_at":{},"observed_at":{seen}}},"seven_day":{{"util":0.61,"resets_at":{},"observed_at":{seen}}}}}"#,
        seen + 9000,
        seen + 90000
    );
    let path = spira_config::claude_usage::reading_path(
        Path::new("run-fixture"),
        Path::new("accounts/builder"),
    );
    f.contents.borrow_mut().insert(path, body);
    let out = check_claude_sign_ins(&f);
    assert_eq!(levels(&out), vec![Level::Ok], "{out:?}");
    assert!(
        out[0].msg.ends_with("last reading 34% 5h / 61% 7d, 4m ago"),
        "{out:?}"
    );
}

#[test_id(tsk4m2e)]
#[test]
fn a_reading_held_by_a_live_session_shows_the_hold_age_and_says_so() {
    let creds = r#"{"claudeAiOauth":{"refreshToken":"r","subscriptionType":"max","rateLimitTier":"max_5x"}}"#;
    let f = builder_on_its_own_account(Some(creds));
    f.set("SPIRA_RUN", "run-fixture");
    let now = spira_config::vtime::now_epoch() as i64;
    let (seen, held) = (now - 2400, now - 60);
    let body = format!(
        r#"{{"dir":"accounts/builder","five_hour":null,"seven_day":{{"util":0.61,"resets_at":{},"observed_at":{seen}}},"held_at":{held}}}"#,
        now + 90000
    );
    let path = spira_config::claude_usage::reading_path(
        Path::new("run-fixture"),
        Path::new("accounts/builder"),
    );
    f.contents.borrow_mut().insert(path, body);
    let out = check_claude_sign_ins(&f);
    assert!(
        out[0].msg.ends_with("1m ago, held by a live session"),
        "{out:?}"
    );
}

#[test_id(to8mpcs)]
#[test]
fn a_signed_in_directory_with_no_reading_says_so_and_stays_ok() {
    let creds = r#"{"claudeAiOauth":{"refreshToken":"r"}}"#;
    let f = builder_on_its_own_account(Some(creds));
    f.set("SPIRA_RUN", "run-fixture");
    let out = check_claude_sign_ins(&f);
    assert_eq!(levels(&out), vec![Level::Ok], "{out:?}");
    assert!(out[0].msg.ends_with("no reading yet"), "{out:?}");
}

#[test_id(tqydm63)]
#[test]
fn installing_only_warns_of_a_directory_with_no_sign_in() {
    let f = builder_on_its_own_account(None);
    f.set("SPIRA_DOCTOR_INSTALLING", "1");
    assert_eq!(levels(&check_claude_sign_ins(&f)), vec![Level::Warn]);
}

#[test_id(t2h350u)]
#[test]
fn with_no_rune_naming_a_directory_the_section_prints_nothing() {
    assert!(check_claude_sign_ins(&Fake::default()).is_empty());
}

#[test_id(tdqrrqb)]
#[test]
fn doctor_without_spira_toml_refuses_naming_it() {
    let e = require_spec(None).unwrap_err();
    assert!(e.contains("SPIRA_TOML is not set"), "{e}");
    assert!(require_spec(Some("")).unwrap_err().contains("SPIRA_TOML"));
    assert_eq!(
        require_spec(Some("c/one-source.toml")).unwrap(),
        "c/one-source.toml"
    );
}

#[test_id(t3qhj7t)]
#[test]
fn a_host_cargo_config_that_sets_what_the_harness_declares_warns_naming_file_and_key() {
    let f = Fake::default();
    f.set("CARGO_HOME", "ch");
    f.set("SPIRA_RUN", "srun");
    f.contents.borrow_mut().insert(
        PathBuf::from("ch/config.toml"),
        "[build]\njobs = 6\n".into(),
    );
    f.contents.borrow_mut().insert(
        PathBuf::from("srun/.cargo/config"),
        "[env]\nRUST_TEST_THREADS = \"4\"\n".into(),
    );
    let out = check_host_cargo_config(&f);
    assert_eq!(levels(&out), vec![Level::Warn, Level::Warn]);
    assert!(
        out[0].msg.contains("ch/config.toml") && out[0].msg.contains("build.jobs"),
        "{}",
        out[0].msg
    );
    assert!(
        out[1].msg.contains("srun/.cargo/config") && out[1].msg.contains("env.RUST_TEST_THREADS"),
        "{}",
        out[1].msg
    );
}

#[test_id(tsg0yd1)]
#[test]
fn a_host_cargo_config_setting_only_incremental_profiles_or_tmpdir_is_ok() {
    let f = Fake::default();
    f.set("CARGO_HOME", "ch");
    f.contents.borrow_mut().insert(
        PathBuf::from("ch/config.toml"),
        "[build]\nincremental = false\n[env]\nTMPDIR = \"/t\"\n[profile.dev]\ncodegen-units = 4\n"
            .into(),
    );
    assert_eq!(levels(&check_host_cargo_config(&f)), vec![Level::Ok]);
}

#[test_id(ti3t10p)]
#[test]
fn a_clean_or_absent_host_cargo_config_is_ok() {
    let f = Fake::default();
    f.set("CARGO_HOME", "ch");
    assert_eq!(levels(&check_host_cargo_config(&f)), vec![Level::Ok]);
    f.contents.borrow_mut().insert(
        PathBuf::from("ch/config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n[env]\nSCCACHE_DIR = \"x\"\n".into(),
    );
    assert_eq!(levels(&check_host_cargo_config(&f)), vec![Level::Ok]);
}

#[test_id(t9e7anw)]
#[test]
fn doctor_run_reports_host_cargo_drift_found_under_a_run_ancestor() {
    let f = Fake::default();
    f.set("SPIRA_RUN", "srun");
    f.contents.borrow_mut().insert(
        PathBuf::from("srun/.cargo/config.toml"),
        "[build]\njobs = 6\n".into(),
    );
    run(&f);
    let out = f.stdout.borrow().join("\n");
    assert!(
        out.contains("host cargo config")
            && out.contains("srun/.cargo/config.toml sets build.jobs"),
        "{out}"
    );
}

#[test_id(t6vyp03)]
#[test]
fn a_help_flag_prints_usage_and_opens_no_world() {
    for flag in ["--help", "-h"] {
        let mut out = Vec::new();
        let rc = cli(&[flag.to_string()], &mut out, || -> Result<Fake, String> {
            panic!("{flag} opened a world")
        });
        assert_eq!(rc, 0, "{flag}");
        assert_eq!(String::from_utf8(out).unwrap(), USAGE, "{flag}");
    }
}

#[test_id(ttqorv4)]
#[test]
fn the_source_check_line_never_moves_the_exit_status_whether_it_warns_or_is_ok() {
    let lacking = Fake::default();
    roster_of(&lacking, &["builder"]);
    let holding = Fake::default();
    roster_of(&holding, &["builder", "source-check"]);
    let declared_nothing = Fake::default();
    let rc = run(&declared_nothing);
    assert_eq!(run(&lacking), rc);
    assert_eq!(run(&holding), rc);
}

#[test_id(tld8z1k)]
#[test]
fn no_arguments_open_the_world_and_return_the_run_code() {
    let want = run(&Fake::default());
    let f = Fake::default();
    let mut out = Vec::new();
    let mut opened = false;
    let rc = cli(&[], &mut out, || {
        opened = true;
        Ok(f)
    });
    assert!(opened);
    assert_eq!(rc, want);
    assert!(out.is_empty());
}

#[test_id(ti5qev3)]
#[test]
fn a_world_that_cannot_open_exits_3() {
    let rc = cli(&[], &mut Vec::new(), || -> Result<Fake, String> {
        Err("no world".into())
    });
    assert_eq!(rc, 3);
}

// ============================================================================ forge webhook

#[test_id(tuphfjj)]
#[test]
fn a_dormant_listener_is_reported_with_the_blank_settings_and_both_commands() {
    let f = funnel_world("", None);
    *f.github_registered.borrow_mut() = true;
    for (k, v) in [("SPIRA_GH_APP_ID", "1"), ("SPIRA_GH_APP_KEY", "key.pem")] {
        f.env.borrow_mut().insert(k.into(), v.into());
    }
    let out = check_listener(&f);
    let said = &out[0].msg;
    for named in [
        "spira.forge_hook_port and spira.forge_hook_secret_file",
        "`spira-install`",
        "`forge webhook`",
    ] {
        assert!(said.contains(named), "{said}");
    }

    let off = check_listener(&tailscale_off(f));
    assert!(!off[0].msg.contains("spira-install"), "{}", off[0].msg);
}

#[test_id(ti2ils5)]
#[test]
fn a_listener_is_not_reported_when_configured_or_when_no_app_or_repository_expects_it() {
    let f = funnel_world("9123", None);
    *f.github_registered.borrow_mut() = true;
    for (k, v) in [
        ("SPIRA_GH_APP_ID", "1"),
        ("SPIRA_GH_APP_KEY", "key.pem"),
        ("SPIRA_FORGE_HOOK_SECRET_FILE", "secret"),
    ] {
        f.env.borrow_mut().insert(k.into(), v.into());
    }
    assert!(check_listener(&f).is_empty());

    f.env.borrow_mut().remove("SPIRA_FORGE_HOOK_SECRET_FILE");
    assert_eq!(check_listener(&f).len(), 1);
    *f.github_registered.borrow_mut() = false;
    assert!(check_listener(&f).is_empty());
    *f.github_registered.borrow_mut() = true;
    f.env.borrow_mut().remove("SPIRA_GH_APP_ID");
    assert!(check_listener(&f).is_empty());
}

fn funnel_world(hook_port: &str, documents: Option<(&str, &str)>) -> Fake {
    let f = Fake::default();
    f.env
        .borrow_mut()
        .insert("SPIRA_FORGE_HOOK_PORT".into(), hook_port.into());
    f.env
        .borrow_mut()
        .insert("SPIRA_FORGE_HOOK_FUNNEL_PORT".into(), "8443".into());
    *f.funnel.borrow_mut() = documents.map(|(a, b)| (a.to_string(), b.to_string()));
    f
}

const RUNNING: &str =
    r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","CapMap":{"funnel":null}}}"#;
const MAPPED: &str = r#"{"TCP":{"8443":{"HTTPS":true}},"Web":{"box.tail.ts.net:8443":{"Handlers":{"/github":{"Proxy":"http://127.0.0.1:9123/github"}}}},"AllowFunnel":{"box.tail.ts.net:8443":true}}"#;

#[test_id(tp3ry1h)]
#[test]
fn an_absent_funnel_mapping_is_reported_by_name_and_doctor_does_not_repair_it() {
    let out = check_funnel(&funnel_world("9123", Some((RUNNING, "{}"))));
    assert_eq!(levels(&out), [Level::Fail]);
    assert!(
        out[0]
            .msg
            .contains("Funnel mapping for /github is missing or wrong")
            && out[0].msg.contains("127.0.0.1:9123"),
        "{}",
        out[0].msg
    );
    assert!(
        out[0]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("spira-install"),
        "{:?}",
        out[0].detail
    );
}

#[test_id(td7nmnk)]
#[test]
fn a_mapping_to_another_port_is_reported_and_a_correct_one_is_ok() {
    let elsewhere = MAPPED.replace("9123", "1111");
    let out = check_funnel(&funnel_world("9123", Some((RUNNING, &elsewhere))));
    assert!(
        levels(&out) == [Level::Fail] && out[0].msg.contains("http://127.0.0.1:1111"),
        "{out:?}"
    );
    let bare = MAPPED.replace("9123/github", "9123");
    let out = check_funnel(&funnel_world("9123", Some((RUNNING, &bare))));
    assert!(
        levels(&out) == [Level::Fail] && out[0].msg.contains("http://127.0.0.1:9123"),
        "{out:?}"
    );
    assert_eq!(
        levels(&check_funnel(&funnel_world(
            "9123",
            Some((RUNNING, MAPPED))
        ))),
        [Level::Ok]
    );
}

#[test_id(tsmnu5v)]
#[test]
fn the_funnel_check_is_silent_while_the_listener_is_not_configured_and_warns_when_tailscale_cannot_be_read(
) {
    assert!(check_funnel(&funnel_world("", Some((RUNNING, "{}")))).is_empty());
    assert_eq!(
        levels(&check_funnel(&funnel_world("9123", None))),
        [Level::Warn]
    );
    let stopped = RUNNING.replace("Running", "Stopped");
    assert_eq!(
        levels(&check_funnel(&funnel_world(
            "9123",
            Some((&stopped, MAPPED))
        ))),
        [Level::Warn]
    );
}

#[test_id(t23quc1)]
#[test]
fn a_funnel_port_that_also_serves_other_handlers_is_reported_as_publishing_them() {
    let shared = MAPPED.replace(
        r#""Handlers":{"#,
        r#""Handlers":{"/":{"Proxy":"http://127.0.0.1:8788"},"#,
    );
    let out = check_funnel(&funnel_world("9123", Some((RUNNING, &shared))));
    assert!(
        levels(&out) == [Level::Fail] && out[0].msg.contains("would publish more than /github"),
        "{out:?}"
    );
}

#[test_id(tn1x7fr)]
#[test]
fn nix_min_free_check_names_the_lines_missing_from_nix_conf_and_passes_when_both_are_set() {
    let f = Fake::default();
    f.env.borrow_mut().insert("NIX_CONF_DIR".into(), "n".into());
    let conf = PathBuf::from("n/nix.conf");
    let out = check_nix_min_free(&f);
    assert!(
        out[0].level == Level::Warn && out[0].msg.contains("min-free or max-free"),
        "{out:?}"
    );
    f.contents
        .borrow_mut()
        .insert(conf.clone(), "# min-free = 1\nmin-free = 100\n".into());
    let out = check_nix_min_free(&f);
    assert!(
        out[0].level == Level::Warn
            && out[0].msg.contains("max-free")
            && !out[0].msg.contains("min-free"),
        "{out:?}"
    );
    f.contents
        .borrow_mut()
        .insert(conf, "min-free = 100\nmax-free=200\n".into());
    assert_eq!(check_nix_min_free(&f)[0].level, Level::Ok);
}

#[test_id(tk0t5pf)]
#[test]
fn a_store_in_ram_that_can_be_swapped_out_is_reported_and_either_protection_clears_it() {
    let f = Fake::default();
    f.set("SPIRA_DOLT_DATA", "srv/store");
    let table = Path::new(system_paths::PROC).join("mounts");
    let mounted = |options: &str| {
        f.contents.borrow_mut().insert(
            table.clone(),
            format!("disk srv ext4 rw 0 0\ntmpfs srv/store tmpfs {options} 0 0\n"),
        );
    };
    mounted("rw,noatime");
    for swap_max in [None, Some("infinity")] {
        *f.unit_swap_max.borrow_mut() = swap_max.map(String::from);
        let out = check_store_swap(&f);
        assert!(
            out[0].level == Level::Warn && out[0].msg.contains("can be swapped out"),
            "{out:?}"
        );
    }
    *f.unit_swap_max.borrow_mut() = Some("0".into());
    assert_eq!(check_store_swap(&f)[0].level, Level::Ok);
    *f.unit_swap_max.borrow_mut() = None;
    mounted("rw,noatime,noswap");
    assert_eq!(check_store_swap(&f)[0].level, Level::Ok);
}

#[test_id(t67x1jq)]
#[test]
fn a_store_on_disk_is_not_reported_for_swap() {
    let f = Fake::default();
    f.set("SPIRA_DOLT_DATA", "srv/store");
    f.contents.borrow_mut().insert(
        Path::new(system_paths::PROC).join("mounts"),
        "tmpfs srv/other tmpfs rw 0 0\ndisk srv ext4 rw 0 0\n".into(),
    );
    assert!(check_store_swap(&f).is_empty());
}

// -------------------------------------------------------- what a machine must have

/// The one line a check gave, which must be fatal and carry `fix` in its advice.
fn lacks(mut lines: Vec<Line>, fix: &str) -> Line {
    assert_eq!(levels(&lines), vec![Level::Fail], "{lines:?}");
    let line = lines.remove(0);
    assert!(
        line.detail.as_deref().unwrap_or("").contains(fix),
        "{line:?}"
    );
    line
}

#[test_id(tvfidjk)]
#[test]
fn an_empty_required_setting_is_a_lack_naming_the_command_that_sets_it() {
    let f = Fake::default();
    f.set("SPIRA_TOML", "base.toml:host.toml");
    *f.settings.borrow_mut() = vec![("SPIRA_REAPLOG".into(), "".into())];
    let line = lacks(
        check_settings(&f),
        "spira-config set spira.reaplog <value> host.toml",
    );
    assert!(line.msg.contains("spira.reaplog"), "{line:?}");
    f.settings.borrow_mut()[0].1 = "run/reap.log".into();
    assert_eq!(levels(&check_settings(&f)), vec![Level::Ok]);
}

fn github_fake(code: i32, said: &str) -> Fake {
    let f = Fake::default();
    f.repo_names.borrow_mut().push("app".into());
    f.publish_urls
        .borrow_mut()
        .insert("app".into(), "git@github.com:someone/app.git".into());
    *f.gh_reply.borrow_mut() = (code, said.into());
    f
}

#[test_id(tp24vtq)]
#[test]
fn a_gh_that_is_not_signed_in_or_not_permitted_is_a_lack() {
    let unsigned = github_fake(
        4,
        "To get started with GitHub CLI, please run:  gh auth login",
    );
    lacks(check_github(&unsigned), "gh auth login");
    for refused in [
        "gh: Resource not accessible by personal access token (HTTP 403)",
        "gh: Not Found (HTTP 404)",
    ] {
        lacks(check_github(&github_fake(1, refused)), "someone/app");
    }
}

#[test_id(t8g1d72)]
#[test]
fn a_validation_refusal_is_a_permitted_sign_in_and_an_unreachable_github_only_warns() {
    let f = github_fake(1, "gh: Validation Failed (HTTP 422)");
    assert_eq!(levels(&check_github(&f)), vec![Level::Ok]);
    assert_eq!(*f.gh_asked.borrow(), ["someone/app"]);
    let down = github_fake(1, "error connecting to api.github.com");
    assert_eq!(levels(&check_github(&down)), vec![Level::Warn]);
}

#[test_id(tpnt6ss)]
#[test]
fn a_machine_with_no_github_repository_is_asked_for_no_sign_in() {
    let f = github_fake(4, "gh auth login");
    f.publish_urls
        .borrow_mut()
        .insert("app".into(), "git/app.git".into());
    assert!(check_github(&f).is_empty());
    assert!(f.gh_asked.borrow().is_empty());
    assert_eq!(
        github_slug("https://github.com/o/r.git").as_deref(),
        Some("o/r")
    );
    assert_eq!(github_slug("https://github.com.example/o/r"), None);
}

#[test_id(thjcehh)]
#[test]
fn a_sandbox_that_does_not_start_is_a_lack_and_apparmor_names_its_setting() {
    let f = Fake::default();
    *f.sandbox.borrow_mut() = Err("setting up uid map: Permission denied".into());
    lacks(check_sandbox(&f), "user namespaces");
    f.contents.borrow_mut().insert(
        system_paths::APPARMOR_USERNS_RESTRICTION.into(),
        "1\n".into(),
    );
    lacks(
        check_sandbox(&f),
        "kernel.apparmor_restrict_unprivileged_userns=0",
    );
    *f.sandbox.borrow_mut() = Err("cannot start bwrap: not found".into());
    lacks(check_sandbox(&f), "apt install bubblewrap");
}

#[test_id(tmwfej2)]
#[test]
fn a_round_repository_without_its_landing_test_image_is_a_lack() {
    let f = Fake::default();
    f.repo_names.borrow_mut().push("app".into());
    for (field, v) in [
        ("land", "queue.local"),
        ("path", "co"),
        ("base", "local/main"),
    ] {
        f.repo_fields
            .borrow_mut()
            .insert(("app".into(), field.into()), v.into());
    }
    *f.image.borrow_mut() = Ok("absent f2656".into());
    assert!(check_round_image(&f).is_empty(), "no image is declared");
    f.ref_files
        .borrow_mut()
        .push("spira/testenv/Containerfile".into());
    lacks(check_round_image(&f), "container image --tree .");
    *f.image.borrow_mut() = Err("the executor did not answer".into());
    assert_eq!(levels(&check_round_image(&f)), vec![Level::Warn]);
    *f.image.borrow_mut() = Ok("present".into());
    assert_eq!(levels(&check_round_image(&f)), vec![Level::Ok]);
}

fn disk_fake(declared: &str, answer: DeclaredDisk) -> Fake {
    let f = Fake::default();
    f.placements.borrow_mut().push((
        "SPIRA_CARGO_HOME".into(),
        "tmp".into(),
        crate::ports::Placement::Elsewhere,
    ));
    f.declared_disks
        .borrow_mut()
        .insert("cargo_home".into(), declared.into());
    f.disk_answers
        .borrow_mut()
        .insert(("tmp".into(), declared.into()), answer);
    f
}

#[test_id(tcd5dlh)]
#[test]
fn a_root_off_its_declared_disk_is_a_lack() {
    lacks(
        check_declared_disks(&disk_fake("memory", DeclaredDisk::Elsewhere)),
        "\"cargo_home\"",
    );
    lacks(
        check_declared_disks(&disk_fake("srv/ssd", DeclaredDisk::NotMounted)),
        "sudo mount srv/ssd",
    );
    let there = disk_fake("memory", DeclaredDisk::Yes);
    assert_eq!(levels(&check_declared_disks(&there)), vec![Level::Ok]);
}

#[test_id(tz3xr4z)]
#[test]
fn a_root_with_no_declared_disk_only_warns_even_where_placement_fails_it() {
    let f = Fake::default();
    let on_root = crate::ports::Placement::OnRoot {
        canonical: "gate".into(),
        source: "dev-root".into(),
    };
    f.placements
        .borrow_mut()
        .push(("SPIRA_GATE_TARGET_ROOT".into(), "gate".into(), on_root));
    *f.mounted_disks.borrow_mut() = Ok(vec!["sda".into(), "sdb".into()]);
    assert_eq!(levels(&check_disk_placement(&f)), vec![Level::Fail]);
    assert_eq!(levels(&check_declared_disks(&f)), vec![Level::Warn]);
    assert_eq!(run_needs(&f), 0);
    f.declared_disks
        .borrow_mut()
        .insert("gate_target_root".into(), "srv/ssd".into());
    assert_eq!(run_needs(&f), 1);
    assert!(
        !check_disk_placement(&f)
            .iter()
            .any(|l| l.level == Level::Fail),
        "a declared root is judged by its declaration"
    );
}

#[test_id(t6fc9pv)]
#[test]
fn needs_alone_fails_on_a_lack_and_a_fixture_is_only_warned() {
    let f = Fake::default();
    *f.sandbox.borrow_mut() = Err("refused".into());
    let mut out = Vec::new();
    let rc = cli(&["--needs".to_string()], &mut out, || Ok(f));
    assert_eq!(rc, 1);
    let fixture = Fake::default();
    *fixture.sandbox.borrow_mut() = Err("refused".into());
    fixture.set("SPIRA_OPERATED", "0");
    assert_eq!(
        levels(&check_needs(&fixture))
            .iter()
            .filter(|l| **l == Level::Fail)
            .count(),
        0
    );
    assert_eq!(run_needs(&fixture), 0);
}

#[cfg(target_os = "linux")]
#[test_id(t3igxd0)]
#[test]
fn a_process_counter_that_is_not_running_is_warned_of_with_its_command() {
    let f = Fake::default();
    f.set("SPIRA_RELEASES", "rel");
    assert_eq!(check_proc_starts(&f), Vec::new());
    for state in [Some("inactive"), Some("failed"), None] {
        *f.system_state.borrow_mut() = state.map(String::from);
        let out = check_needs(&f);
        let line = out
            .iter()
            .find(|l| l.msg.contains("spira-proc-starts.service"))
            .expect("the counter is named");
        assert_eq!(line.level, Level::Warn);
        assert_eq!(
            line.detail.as_deref(),
            Some("sudo rel/current/bin/spira-install --proc-starts")
        );
        assert_eq!(run_needs(&f), 0);
    }
}

#[test_id(tzbztqi)]
#[test]
fn a_declared_disk_is_judged_by_the_device_the_root_lands_on() {
    use crate::real::judge_declared;
    let here = testkit::TempDir::new("declared-disk");
    let not_a_mount = here.path().to_str().unwrap();
    assert_eq!(
        judge_declared(here.path(), not_a_mount),
        DeclaredDisk::NotMounted
    );
    assert_eq!(
        judge_declared(&here.path().join("not-yet"), system_paths::PROC),
        DeclaredDisk::Elsewhere
    );
    assert_eq!(
        judge_declared(Path::new(system_paths::PROC_SELF), system_paths::PROC),
        DeclaredDisk::Yes
    );
}

#[test_id(tmf0nqx)]
#[test]
fn a_directory_declared_by_its_path_is_a_root_of_its_own() {
    let f = Fake::default();
    let dir = system_paths::TMP;
    f.declared_disks
        .borrow_mut()
        .insert(dir.into(), "memory".into());
    lacks(check_declared_disks(&f), "memory");
    f.disk_answers
        .borrow_mut()
        .insert((dir.into(), "memory".into()), DeclaredDisk::Yes);
    assert_eq!(levels(&check_declared_disks(&f)), vec![Level::Ok]);
}
