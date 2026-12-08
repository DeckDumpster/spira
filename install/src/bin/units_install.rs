//! `units-install` — the per-instance unit renderer/writer/pruner (`systemd/install.sh`, in
//! Rust). `deploy.sh`'s re-render step and `install`'s own phase 4 are its two callers;
//! DESIGN.md "Callers".
//!
//! usage: units-install [<instance>] [--diff | --render | --laptop | --drift | --list-manifest
//!        | --list-enable | --list-optional | --list-templates | --list-union
//!        | --list-manifest-union]
//!
//! No mode installs. Any other flag is refused with the usage line, exit 2, before anything
//! is read or written.
//!
//! `--drift` prints the lines the unit drift check holds for this box's unit directory, or
//! `units: clean`; exit 0 clean, 1 drift, 3 unreadable. It changes nothing.
//!
//! `--list-manifest` prints `unit <installed-name>` for every unit this box installs
//! (instances included, instanced templates excluded) and `unbuilt <installed-name>`
//! for a unit declined only because something buildable is missing right now — the read
//! `owned.sh` needs instead of sourcing the retired `systemd/units.sh` itself.
//!
//! `--list-enable` prints the `ENABLE` set alone, one installed name per line, in the same
//! build order `Manifest::enable` produces — what `units-manifest.sh` (still bash, outside
//! this bead) needs for the reconciler's Units invariant.
//!
//! `--list-optional` prints, as bare template names, the UNION of every template any
//! combination of this box's conditional inputs (dolt data, `SPIRA_SCCACHE_DAV_ADDR`,
//! `--system-user`, `repo_is_git_checkout`) can ever push into `OPTIONAL` — not just this box's own current
//! resolution.
//!
//! `--list-templates` prints this box's *current* resolution as `UNITS <template>` (bare
//! template name) and `OPTIONAL <template>` lines, plus `ENABLE <installed-name>` (the same
//! set `--list-enable` alone prints).
//!
//! `--list-union` prints `UNITS <template>`, `ENABLE <template>` (bare, unsuffixed — which
//! templates get enabled, not their per-instance names) and `OPTIONAL <template>` as the
//! UNION across every combination of this box's conditional inputs (dolt data,
//! `SPIRA_SCCACHE_DAV_ADDR`, `--system-user`, `repo_is_git_checkout`) — the "is this template listed ANYWHERE,
//! regardless of which branch a given box takes" completeness check.
//!
//! `--list-manifest-union` prints `unit <installed-name>` for every template any
//! combination of this box's FOUR conditional inputs (dolt data,
//! `SPIRA_SCCACHE_DAV_ADDR`, `--system-user`, `repo_is_git_checkout`) could
//! EVER install, resolved to this instance's installed name — not just this box's current
//! resolution, which `--list-manifest` probes fresh on every call. `owned.sh` unions this
//! into its removal manifest (sp-da4y0): a unit installed under yesterday's resolution
//! (the repo was a git checkout then) that today's `--list-manifest` no longer lists (not
//! seen as one now) is still a real file on disk that uninstall must still remove.

use install::bootstrap::{self, nonempty_env};
use install::install_units::{self, Ctx};
use install::systemctl::{RealSystemctl, Systemctl};
use install::unit_drift::{default_unit_dir, units_drift, UnitDrift};
use install::units_cli::{self, Mode};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    install::telemetry::metered("units-install", run_main)
}

fn run_main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let (instance_arg, mode) = match units_cli::parse(&args) {
        Ok(parsed) => parsed,
        Err(usage) => {
            eprintln!("{usage}");
            return ExitCode::from(2);
        }
    };
    if let Some(i) = &instance_arg {
        std::env::set_var("SPIRA_INSTANCE", i);
    }
    let instance = instance_arg
        .or_else(|| nonempty_env("SPIRA_INSTANCE"))
        .unwrap_or_else(|| "prod".into());

    if mode == Some(Mode::Laptop) {
        let home = nonempty_env("SPIRA_HOME").unwrap_or_default();
        let dialer = Path::new(&home)
            .parent()
            .map(|p| p.join("cockpit/remote/cockpit"))
            .unwrap_or_default();
        if !dialer.is_file() {
            eprintln!(
                "units-install: --laptop: cockpit dialer not found at {}",
                dialer.display()
            );
            eprintln!("units-install: --laptop: run the full install on the host; only the server needs systemd units");
            return ExitCode::from(1);
        }
        let home_dir = nonempty_env("HOME").unwrap_or_default();
        let link = PathBuf::from(&home_dir).join(".local/bin/cockpit");
        let _ = std::fs::create_dir_all(link.parent().unwrap());
        let _ = std::fs::remove_file(&link);
        if std::os::unix::fs::symlink(&dialer, &link).is_err() {
            eprintln!("units-install: could not link {}", link.display());
            return ExitCode::from(1);
        }
        println!(
            "install: linked cockpit dialer: {} -> {}",
            link.display(),
            dialer.display()
        );
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::ListOptional) {
        let mut union: std::collections::BTreeSet<String> = Default::default();
        for dolt in [false, true] {
            for sccache in [false, true] {
                for lc_system in [false, true] {
                    for repo_git in [false, true] {
                        let m = install::manifest::build(&install::manifest::Inputs {
                            instance: instance.clone(),
                            dolt_data_set: dolt,
                            dolt_durable_set: dolt,
                            sccache_dav_addr_set: sccache,
                            repo_is_git_checkout: repo_git,
                            lc_system_mode: lc_system,
                        });
                        union.extend(m.optional);
                    }
                }
            }
        }
        for name in union {
            println!("{name}");
        }
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::ListUnion) {
        let mut units: std::collections::BTreeSet<String> = Default::default();
        let mut enable: std::collections::BTreeSet<String> = Default::default();
        let mut optional: std::collections::BTreeSet<String> = Default::default();
        for dolt in [false, true] {
            for (sccache, lc_system) in [(false, false), (false, true), (true, false), (true, true)]
            {
                for repo_git in [false, true] {
                    let m = install::manifest::build(&install::manifest::Inputs {
                        instance: instance.clone(),
                        dolt_data_set: dolt,
                        dolt_durable_set: dolt,
                        sccache_dav_addr_set: sccache,
                        repo_is_git_checkout: repo_git,
                        lc_system_mode: lc_system,
                    });
                    for u in &m.units {
                        units.insert(u.name.clone());
                        if u.enable {
                            enable.insert(u.name.clone());
                        }
                    }
                    optional.extend(m.optional);
                }
            }
        }
        for u in units {
            println!("UNITS {u}");
        }
        for e in enable {
            println!("ENABLE {e}");
        }
        for o in optional {
            println!("OPTIONAL {o}");
        }
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::ListManifestUnion) {
        for name in install::manifest::union_installed_names(&instance) {
            println!("unit {name}");
        }
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::Drift) {
        // The manifest lookups exit 1 on a config that does not resolve, which here would read as drift.
        let drift = match spira_config::process::cfg("SPIRA_DOLT_DATA") {
            Ok(_) => units_drift(&default_unit_dir()),
            Err(e) => {
                eprintln!("units-install: {e}");
                UnitDrift::Unreadable
            }
        };
        let report = units_cli::drift_report(drift);
        print!("{}", report.stdout);
        eprint!("{}", report.stderr);
        return ExitCode::from(report.exit);
    }

    let templates_dir = bootstrap::templates_dir();

    let manifest = match bootstrap::manifest_from_env(&instance) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("install: {e}");
            return ExitCode::from(1);
        }
    };

    if mode == Some(Mode::ListManifest) {
        for name in manifest.template_names() {
            println!("unit {}", install::manifest::inst_name(name, &instance));
        }
        for unit in manifest.instance_names(&instance) {
            println!("unit {unit}");
        }
        for name in &manifest.unbuilt {
            println!("unbuilt {}", install::manifest::inst_name(name, &instance));
        }
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::ListEnable) {
        for u in manifest.enable(&instance) {
            println!("{u}");
        }
        return ExitCode::SUCCESS;
    }

    if mode == Some(Mode::ListTemplates) {
        for u in manifest.template_names() {
            println!("UNITS {u}");
        }
        for o in &manifest.optional {
            println!("OPTIONAL {o}");
        }
        for e in manifest.enable(&instance) {
            println!("ENABLE {e}");
        }
        return ExitCode::SUCCESS;
    }

    let host = match bootstrap::host_from_env(&instance) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("units-install: {e}");
            return ExitCode::from(1);
        }
    };
    let dir = bootstrap::unit_dir();
    let systemctl = RealSystemctl::from_env();
    let suspended = bootstrap::suspended_set();
    let suspended_fn = |s: &str| suspended.contains(s);
    let world_halted = bootstrap::world_halted();

    if mode == Some(Mode::Render) {
        let ctx = Ctx {
            unit_dir: &dir,
            templates_dir: &templates_dir,
            host: &host,
            manifest: &manifest,
            systemctl: &systemctl,
            suspended: &suspended_fn,
            world_halted,
        };
        match install_units::render_all(&ctx) {
            Ok(rendered) => {
                for (inst, _tpl, text) in rendered {
                    println!("===== {inst} =====");
                    print!("{text}");
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("install: {e}");
                return ExitCode::from(1);
            }
        }
    }

    if mode == Some(Mode::Diff) {
        let ctx = Ctx {
            unit_dir: &dir,
            templates_dir: &templates_dir,
            host: &host,
            manifest: &manifest,
            systemctl: &systemctl,
            suspended: &suspended_fn,
            world_halted,
        };
        match install_units::diff(&ctx) {
            Ok(lines) => {
                if lines.is_empty() {
                    println!("installed units match what this box renders");
                    return ExitCode::SUCCESS;
                }
                for l in lines {
                    println!("{l}");
                }
                return ExitCode::from(1);
            }
            Err(e) => {
                eprintln!("install: {e}");
                return ExitCode::from(1);
            }
        }
    }

    if let Some(msg) = bootstrap::refuse_if_stale_release("units-install") {
        eprintln!("{msg}");
        return ExitCode::from(1);
    }

    // Every registered reader mailbox exists before units that read them start (sp-xp0u2:
    // an upgrade re-renders through here alone and never made them).
    if mode.is_none() {
        if let Err(e) = bootstrap::ensure_reader_mailboxes() {
            eprintln!("units-install: {e}");
            return ExitCode::from(1);
        }
    }

    // Path collisions, landref currency and live dwarves — refuse before touching anything,
    // unless overridden.
    if let Err(lines) = install::checks::preflight_unless_forced(
        nonempty_env("SPIRA_INSTALL_FORCE").is_some(),
        &instance,
        &host,
        &systemctl,
    ) {
        for l in lines {
            eprintln!("install: {l}");
        }
        eprintln!("install: override: SPIRA_INSTALL_FORCE=1");
        return ExitCode::from(1);
    }

    // Seed a split dev/prod checkout's own instance (install::seed_instance — sp-31dm0).
    if let Some(msg) =
        install::seed_instance::seed_prod_instance_if_split(&instance, &host.prod, &host.home)
    {
        println!("{msg}");
    }

    let _ = std::fs::create_dir_all(&dir);
    if let Some(run) = nonempty_env("SPIRA_RUN") {
        let _ = std::fs::create_dir_all(&run);
        let _ = std::fs::create_dir_all(Path::new(&run).join("watchd"));
    }

    let ctx = Ctx {
        unit_dir: &dir,
        templates_dir: &templates_dir,
        host: &host,
        manifest: &manifest,
        systemctl: &systemctl,
        suspended: &suspended_fn,
        world_halted,
    };
    let report = install_units::run(&ctx);
    for e in &report.errors {
        eprintln!("install: {e}");
    }
    if !report.errors.is_empty() {
        return ExitCode::from(1);
    }
    for u in &report.retired {
        println!("retired   {u} (a previous release installed it; this one does not ship it)");
    }
    for u in &report.drift {
        println!("drift     {u} (on this box, not shipped by this release, not installed by Spira's ledger; left in place)");
    }
    for u in &report.written {
        println!("installed {u}");
    }
    println!(
        "install: {} unit file(s) changed, {} unchanged{}",
        report.written.len(),
        report.unchanged,
        if report.masked.is_empty() {
            String::new()
        } else {
            format!(", {} masked (skipped)", report.masked.len())
        }
    );
    for m in &report.migrated_legacy {
        println!("migrated  {m} (disabled and removed; superseded by the per-instance unit)");
    }

    // Linger: unconditional here (systemd/install.sh's own call; the root installer's phase
    // also records a stamp for uninstall — both calls kept, DESIGN.md "Decisions").
    let _ = spira_config::bounded::bounded("loginctl")
        .arg("enable-linger")
        .arg(nonempty_env("USER").unwrap_or_else(whoami))
        .status();

    if let Some(cockpit) = nonempty_env("SPIRA_COCKPIT") {
        if let Some(run) = nonempty_env("SPIRA_RUN") {
            for f in install_units::migrate_cockpit_state(Path::new(&cockpit), Path::new(&run)) {
                println!("install: migrated cockpit state {f}");
            }
        }
    }

    // Prune spira-* units this manifest no longer names.
    //
    // DEST SCAN, ALONGSIDE systemctl's OWN LISTS, not instead of them: a unit file here
    // that systemd has not indexed yet (before this run's own daemon-reload, or when the
    // daemon's HOME differs from this process's — per-suite test isolation gives each
    // suite its own HOME, but a real daemon was started against the operator's) is an
    // orphan regardless of what the daemon's search path currently includes. `dir` is
    // where this binary writes unit files, so it is the ground truth a mocked or
    // not-yet-reloaded `systemctl` cannot be.
    let expected = install_units::expected_installed_names(&manifest, &instance);
    for glob in [
        format!("spira-*-{instance}.service"),
        format!("spira-*-{instance}.timer"),
    ] {
        let mut candidates = systemctl.list_matching(&glob);
        candidates.extend(glob_dir(&dir, &glob));
        for u in
            install_units::prune_targets(candidates.iter().map(|s| s.as_str()), &expected, |n| {
                n.starts_with("spira-dwarf-")
            })
        {
            let _ = systemctl.disable_now(&u);
            let _ = std::fs::remove_file(dir.join(&u));
            println!("pruned    {u} (no longer in the manifest)");
        }
    }

    // `release session-hook install` (sp-7jr34: replaces spira/install-session-hook.sh,
    // which is gone) — this call site is preserved unconditionally, matching
    // systemd/install.sh's own unconditional call.
    // batch-job: release runs for as long as its work does
    let hook_ok = match spira_config::release_env::tool("release") {
        Ok(release) => Command::new(release)
            .args(["session-hook", "install"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        Err(e) => {
            eprintln!("units-install: {e}");
            false
        }
    };
    if !hook_ok {
        eprintln!("note: the session hook was not registered — run release session-hook install");
    }

    if let Some(home) = nonempty_env("SPIRA_HOME") {
        let cr_src = Path::new(&home)
            .parent()
            .map(|p| p.join("cockpit/remote/cockpit-remote"))
            .unwrap_or_default();
        if cr_src.is_file() {
            if let Some(h) = nonempty_env("HOME") {
                let dst = PathBuf::from(&h).join(".local/bin/cockpit-remote");
                let _ = std::fs::create_dir_all(dst.parent().unwrap());
                let current = std::fs::read_link(&dst).ok();
                if current.as_deref() != Some(cr_src.as_path()) {
                    let _ = std::fs::remove_file(&dst);
                    if std::os::unix::fs::symlink(&cr_src, &dst).is_ok() {
                        println!(
                            "install: linked cockpit-remote: {} -> {}",
                            dst.display(),
                            cr_src.display()
                        );
                    }
                }
            }
        }
    }

    // End-state check: every ENABLE-set unit not masked/disabled/suspended must be active,
    // unless the world is deliberately halted.
    //
    // BOUNDED WAIT, NOT ONE IMMEDIATE POLL: a `Type=notify` unit
    // only reports active once its own first pass signals READY=1, which can take a few
    // real seconds (a cold collect.sh run) — comfortably inside systemd's own
    // `TimeoutStartSec`, but not necessarily inside the handful of milliseconds this
    // process takes to reach this check. `systemd/install.sh`'s original bash reached the
    // same check only after dozens of its own subprocess-spawning steps, which happened to
    // leave enough wall-clock time for this to never matter in practice; this port does the
    // same steps faster, so the wait that was accidental there is explicit here instead.
    if !world_halted {
        let live: Vec<String> = manifest
            .enable(&instance)
            .into_iter()
            .filter(|u| {
                if report.masked.contains(u) {
                    return false;
                }
                !suspended.contains(&install_units::ctrl_subject(u, &instance))
            })
            .collect();
        let candidates: Vec<String> = live
            .iter()
            .zip(systemctl.is_enabled_many(&live))
            .filter(|(u, enabled)| {
                !(enabled.as_deref() == Some("disabled") && !report.written.contains(*u))
            })
            .map(|(u, _)| u.clone())
            .collect();
        let max_wait = match spira_config::process::cfg_parse::<u64>("SPIRA_INSTALL_ACTIVE_WAIT") {
            Ok(w) => w,
            Err(e) => {
                eprintln!("units-install: {e}");
                return ExitCode::from(1);
            }
        };
        let start = std::time::Instant::now();
        let in_testenv = nonempty_env("SPIRA_IN_TESTENV").is_some();
        let inactive = |units: &[String]| -> Vec<String> {
            units
                .iter()
                .zip(systemctl.is_active_many(units))
                .filter(|(_, up)| !up)
                .map(|(u, _)| u.clone())
                .collect()
        };
        let mut not_active = inactive(&candidates);
        while !install_units::split_not_active(&not_active, in_testenv, &instance)
            .fatal
            .is_empty()
            && start.elapsed().as_secs() < max_wait
        {
            std::thread::sleep(std::time::Duration::from_secs(1));
            not_active = inactive(&candidates);
        }
        let starting = install_units::still_starting(&systemctl, &not_active, &instance);
        for u in &starting {
            println!("install: {u} is still starting (an image pull runs before it reads ready)");
        }
        not_active.retain(|u| !starting.contains(u));
        if !not_active.is_empty() {
            let split = install_units::split_not_active(&not_active, in_testenv, &instance);
            if !split.warn_only.is_empty() {
                eprintln!("\ninstall: {} unit(s) did not reach active inside this test fixture — expected where the install builds no lifecycle store:", split.warn_only.len());
                for u in &split.warn_only {
                    eprintln!("    {u}");
                }
            }
            if !split.fatal.is_empty() {
                eprintln!("\ninstall: ERROR — these units are enabled but not active:");
                for u in &split.fatal {
                    eprintln!("    {u}");
                }
                eprintln!("install: check journalctl --user -xe for details.");
                return ExitCode::from(1);
            }
        }
    }

    ExitCode::SUCCESS
}

fn whoami() -> String {
    spira_config::bounded::bounded("id")
        .arg("-un")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Every file directly under `dir` whose name matches `glob` (a single `*` wildcard, the
/// only shape `systemctl --user list-unit-files <glob>` is ever called with here).
fn glob_dir(dir: &Path, glob: &str) -> Vec<String> {
    let Some((pre, suf)) = glob.split_once('*') else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            (e.path().is_file()
                && n.starts_with(pre)
                && n.ends_with(suf)
                && n.len() >= pre.len() + suf.len())
            .then_some(n)
        })
        .collect()
}
