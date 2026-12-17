//! The non-disruptive unit installer (`systemd/unit-ensure.sh`, in Rust): safe while dwarves
//! are active — installs missing or changed unit files and daemon-reloads, but never
//! restarts a running service. `landing-pass` runs this after every pass.

use crate::install_units::{
    execstart_target_ok, is_masked, place_broker_conf, read_deferred, render_all,
    retire_dropped_units, write_deferred, write_unit, Ctx,
};
use std::fs;

#[derive(Debug, Default)]
pub struct Report {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: u32,
    pub retired: Vec<String>,
    /// Files a retired persona left in the operator's rune directories.
    pub removed: Vec<std::path::PathBuf>,
    pub missing_target: Vec<String>,
    pub enabled_started: Vec<String>,
    pub errors: Vec<String>,
}

/// What [`run_under`] did.
pub enum Under {
    Ran(Report),
    /// A deployment adapter owns the units: nothing was written; the line says so.
    Aside(String),
}

/// [`run`], unless the deployment adapter `adapter` (`SPIRA_DEPLOY_ADAPTER`) owns the units.
pub fn run_under(
    ctx: &Ctx,
    retire: bool,
    adapter: &str,
    rune_dirs: &[std::path::PathBuf],
) -> Result<Under, String> {
    Ok(match crate::adapter::aside("unit-ensure", adapter)? {
        Some(line) => Under::Aside(line),
        None => {
            let mut r = run(ctx, retire);
            if retire {
                match crate::retired_persona::remove(ctx.systemctl, rune_dirs) {
                    Ok(removed) => r.removed = removed,
                    Err(e) => r.errors.push(e),
                }
            }
            Under::Ran(r)
        }
    })
}

pub fn run(ctx: &Ctx, retire: bool) -> Report {
    let mut r = Report::default();
    if retire {
        if let Err(e) = crate::install_units::check_test_daemon(ctx) {
            r.errors.push(e);
            return r;
        }
    }
    let rendered = match render_all(ctx) {
        Ok(v) => v,
        Err(e) => {
            r.errors.push(e);
            return r;
        }
    };

    // Before any unit is enabled. A running broker keeps its old config until its next restart.
    if let Err(e) = place_broker_conf(ctx, &rendered) {
        r.errors.push(e);
        return r;
    }

    let mut newly_installed: std::collections::BTreeSet<String> = Default::default();
    for (inst, _tpl, text) in &rendered {
        let dest = ctx.unit_dir.join(inst);
        if is_masked(&dest) {
            continue;
        }
        match fs::read_to_string(&dest) {
            Ok(installed) if installed == *text => r.unchanged += 1,
            existing => {
                if existing.is_err() {
                    newly_installed.insert(inst.clone());
                }
                if let Err(e) = write_unit(ctx.unit_dir, inst, text) {
                    r.errors.push(format!("{inst}: {e}"));
                    continue;
                }
                if existing.is_err() {
                    r.installed.push(inst.clone());
                } else {
                    r.updated.push(inst.clone());
                }
            }
        }
    }

    if !r.installed.is_empty() || !r.updated.is_empty() {
        let _ = ctx.systemctl.daemon_reload();
    }

    if retire {
        let mut ir = crate::install_units::Report::default();
        retire_dropped_units(ctx, &rendered, &mut ir);
        r.retired = ir.retired;
    }

    // Enable+start only ENABLE units that are newly installed or were deferred for a missing
    // target — updated (DIFFERS) units are not restarted here; that is the operator's call
    // (`units-install`'s job instead).
    let deferred = read_deferred(ctx.unit_dir);
    let mut still_deferred = std::collections::BTreeSet::new();
    for u in ctx.manifest.enable(&ctx.host.instance) {
        let dest = ctx.unit_dir.join(&u);
        if !(newly_installed.contains(&u) || deferred.contains(&u)) || is_masked(&dest) {
            continue;
        }
        let text = fs::read_to_string(&dest).unwrap_or_default();
        if let Err(e) = execstart_target_ok(&text) {
            r.missing_target.push(format!("{u} ({e})"));
            still_deferred.insert(u);
            continue;
        }
        if ctx.systemctl.enable(&u).is_ok() {
            let _ = ctx.systemctl.enable_now(&u);
            r.enabled_started.push(u);
        } else if deferred.contains(&u) {
            still_deferred.insert(u);
        }
    }
    if let Err(e) = write_deferred(ctx.unit_dir, &still_deferred) {
        r.errors
            .push(format!("cannot record the deferred enables: {e}"));
    }

    r
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::manifest::{build, Inputs};
    use crate::systemctl::FakeSystemctl;
    use crate::values::HostValues;

    fn host() -> HostValues {
        HostValues {
            toml: "h/cfg.toml".into(),
            home: "h".into(),
            repo: "h".into(),
            run: "run".into(),
            db: "db".into(),
            cockpit: "h/cockpit".into(),
            dolt_data: "".into(),
            dolt: "usr/bin/dolt".into(),
            prod: "".into(),
            instance: "prod".into(),
            snap_stale_s: "600".into(),
            watchtower_start_timeout_s: "360".into(),
            path_tail: "".into(),
            env_bin: "h/.local/lib/spira-env/bin".into(),
            sccache_dav_addr: "".into(),
            sccache_dav_root: "run/sccache-dav".into(),
            test_docker_socket: "run/test-docker/spira-test-docker.sock".into(),
            repo_map: "".into(),
            lc_password_file: "h/lc.credential".into(),
            lc_store_path: String::new(),
            watchdog_every_s: "60".into(),
            dolt_mem_limit_mib: "40000".into(),
            dolt_mem_max_mib: "50000".into(),
            unit_user: String::new(),
            broker_socket: "run/broker.sock".into(),
        }
    }

    fn tiny_manifest() -> crate::manifest::Manifest {
        crate::manifest::Manifest {
            units: vec![
                crate::manifest::Template {
                    name: "spira-example.service".into(),
                    enable: false,
                },
                crate::manifest::Template {
                    name: "spira-example.timer".into(),
                    enable: true,
                },
            ],
            ..Default::default()
        }
    }

    fn td() -> testkit::TempDir {
        testkit::TempDir::new("ensure-test")
    }

    #[test_id(t1go048)]
    #[test]
    fn ensure_installs_missing_units_and_enables_only_new_ones_but_never_restarts() {
        let base = td();
        let unit_dir = base.join("units");
        let tmpl_dir = base.join("templates");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::create_dir_all(&tmpl_dir).unwrap();
        std::fs::write(
            tmpl_dir.join("spira-example.service"),
            "[Service]\nExecStart=/bin/true\n",
        )
        .unwrap();
        std::fs::write(
            tmpl_dir.join("spira-example.timer"),
            "[Unit]\nUnit=spira-example.service\n",
        )
        .unwrap();

        let manifest = tiny_manifest();
        let h = host();
        let sc = FakeSystemctl::default();
        let no_suspend = |_: &str| false;
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };

        let r = run(&ctx, false);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.installed.len(), 2);
        assert!(r
            .enabled_started
            .contains(&"spira-example-prod.timer".to_string()));
        assert_eq!(sc.restarts.borrow().len(), 0);

        // A second run with the template unchanged: no-op.
        let r2 = run(&ctx, false);
        assert_eq!(r2.installed.len(), 0);
        assert_eq!(r2.updated.len(), 0);
        assert_eq!(r2.unchanged, 2);

        // A changed template installs but does NOT restart or re-enable (operator's call).
        std::fs::write(
            tmpl_dir.join("spira-example.service"),
            "[Service]\nExecStart=/bin/false\n",
        )
        .unwrap();
        let r3 = run(&ctx, false);
        assert_eq!(r3.updated, vec!["spira-example-prod.service".to_string()]);
        assert_eq!(sc.restarts.borrow().len(), 0);
    }

    fn retire_fixture(
        retire: bool,
    ) -> (testkit::TempDir, std::path::PathBuf, FakeSystemctl, Report) {
        let base = td();
        let unit_dir = base.join("units");
        let tmpl_dir = base.join("templates");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::create_dir_all(&tmpl_dir).unwrap();
        std::fs::write(
            tmpl_dir.join("spira-example.service"),
            "[Service]\nExecStart=/bin/true\n",
        )
        .unwrap();
        std::fs::write(
            tmpl_dir.join("spira-example.timer"),
            "[Unit]\nUnit=spira-example.service\n",
        )
        .unwrap();
        std::fs::write(
            unit_dir.join("spira-dropped-prod.service"),
            "[Service]\nExecStart=/bin/true\n",
        )
        .unwrap();
        let manifest = tiny_manifest();
        let h = host();
        let sc = FakeSystemctl::default();
        let no_suspend = |_: &str| false;
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        let r = run(&ctx, retire);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        (base, unit_dir, sc, r)
    }

    #[test_id(tvbnvc8)]
    #[test]
    fn retire_removes_an_instance_unit_the_release_dropped_and_keeps_the_shipped_ones() {
        let (_base, unit_dir, _sc, r) = retire_fixture(true);
        assert_eq!(r.retired, vec!["spira-dropped-prod.service".to_string()]);
        assert!(!unit_dir.join("spira-dropped-prod.service").exists());
        assert!(unit_dir.join("spira-example-prod.service").exists());
        assert!(unit_dir.join("spira-example-prod.timer").exists());
    }

    /// An existing host converges on activation (`release activate` runs `unit-ensure --retire`):
    /// against the real manifest and the real templates, every unit a previous release installed
    /// and this one no longer renders — a ported loop timer and its service, a retired timer
    /// (watch-refresh), a retired daemon unit (queue-watch), the retired cockpit collector with its drop-in — is stopped, disabled and
    /// removed, ledgered or not, while the scheduler's own unit stays.
    #[test_id(tvkncq6)]
    #[test]
    fn activation_retires_every_installed_unit_the_manifest_dropped_and_keeps_the_scheduler() {
        let base = td();
        let unit_dir = base.join("units");
        std::fs::create_dir_all(&unit_dir).unwrap();
        let tmpl_dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        let dropped = [
            "spira-sentinel-prod.service",
            "spira-sentinel-prod.timer",
            "spira-refresh-prod.timer",
            "spira-queue-watch-prod.service",
            "spira-mail-deliver-prod.service",
            "spira-cockpit-prod.service",
            "spira-psi-sample-prod.service",
            "spira-psi-sample-prod.timer",
        ];
        for u in dropped {
            std::fs::write(unit_dir.join(u), "[Service]\nExecStart=/bin/true\n").unwrap();
        }
        let dropin = unit_dir.join("spira-cockpit-prod.service.d");
        std::fs::create_dir_all(&dropin).unwrap();
        std::fs::write(dropin.join("tick-30.conf"), "[Service]\nEnvironment=X=1\n").unwrap();
        std::fs::write(unit_dir.join(".spira-installed-units"), "spira-sentinel-prod.service\nspira-sentinel-prod.timer\nspira-queue-watch-prod.service\nspira-mail-deliver-prod.service\nspira-psi-sample-prod.service\nspira-psi-sample-prod.timer\n").unwrap();
        let manifest = build(&Inputs {
            instance: "prod".into(),
            dolt_data_set: true,
            dolt_durable_set: true,
            sccache_dav_addr_set: false,
            docker_test: None,
            repo_is_git_checkout: true,
            lc_system_mode: false,
        });
        // The real manifest places the broker config in the run directory.
        let h = HostValues {
            run: base.join("run").display().to_string(),
            ..host()
        };
        let sc = FakeSystemctl::default();
        let no_suspend = |_: &str| false;
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        let r = run(&ctx, true);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        for u in dropped {
            assert!(
                r.retired.contains(&u.to_string()),
                "{u} not retired: {:?}",
                r.retired
            );
            assert!(!unit_dir.join(u).exists(), "{u} still on disk");
            assert!(
                sc.disabled_now.borrow().contains(&u.to_string()),
                "{u} not stopped and disabled"
            );
        }
        assert!(
            !dropin.exists(),
            "the retired collector's drop-in directory is removed with it"
        );
        assert!(
            unit_dir.join("spira-runtime-prod.service").exists(),
            "the scheduler is installed"
        );
        assert!(
            !r.retired.iter().any(|u| u.starts_with("spira-runtime-")),
            "{:?}",
            r.retired
        );
        assert!(
            run(&ctx, true).retired.is_empty(),
            "a second activation has nothing left to retire"
        );
    }

    #[test_id(tdmfia5)]
    #[test]
    fn without_retire_a_dropped_unit_is_left_alone() {
        let (_base, unit_dir, _sc, r) = retire_fixture(false);
        assert!(r.retired.is_empty());
        assert!(unit_dir.join("spira-dropped-prod.service").exists());
    }

    const DEFERRED: &str = "spira-example-prod.service";

    /// One ENABLE unit whose ExecStart names a program that is not there yet.
    pub(crate) fn deferred_fixture() -> (testkit::TempDir, crate::manifest::Manifest) {
        let base = td();
        std::fs::create_dir_all(base.join("units")).unwrap();
        std::fs::create_dir_all(base.join("templates")).unwrap();
        std::fs::write(
            base.join("templates/spira-example.service"),
            format!("[Service]\nExecStart={}\n", base.join("tool").display()),
        )
        .unwrap();
        let manifest = crate::manifest::Manifest {
            units: vec![crate::manifest::Template {
                name: "spira-example.service".into(),
                enable: true,
            }],
            ..Default::default()
        };
        (base, manifest)
    }

    #[test_id(t9r8t3f)]
    #[test]
    fn a_unit_deferred_for_a_missing_target_is_enabled_by_the_first_pass_that_finds_it() {
        let (base, manifest) = deferred_fixture();
        let (unit_dir, tmpl_dir) = (base.join("units"), base.join("templates"));
        let (h, sc, no_suspend) = (host(), FakeSystemctl::default(), |_: &str| false);
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };

        let first = run(&ctx, false);
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        assert!(
            first.missing_target.iter().any(|m| m.starts_with(DEFERRED)),
            "{:?}",
            first.missing_target
        );
        assert!(first.enabled_started.is_empty() && sc.enabled_now.borrow().is_empty());

        testkit::write_exe(base.join("tool"), "");
        let second = run(&ctx, false);
        assert_eq!(second.enabled_started, [DEFERRED]);
        assert_eq!(sc.enabled_now.borrow().as_slice(), [DEFERRED]);

        let third = run(&ctx, false);
        assert!(
            third.enabled_started.is_empty(),
            "{:?}",
            third.enabled_started
        );
        assert_eq!(sc.enabled_now.borrow().len(), 1);
    }

    #[test_id(tckhlk2)]
    #[test]
    fn an_operator_disable_after_the_deferred_enable_stands_against_both_installers() {
        let (base, manifest) = deferred_fixture();
        let (unit_dir, tmpl_dir) = (base.join("units"), base.join("templates"));
        let (h, sc, no_suspend) = (host(), FakeSystemctl::default(), |_: &str| false);
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        run(&ctx, false);
        testkit::write_exe(base.join("tool"), "");
        assert_eq!(run(&ctx, false).enabled_started, [DEFERRED]);

        sc.set(
            DEFERRED,
            crate::systemctl::FakeUnit {
                active: false,
                enabled: Some("disabled".into()),
                ..Default::default()
            },
        );
        assert!(run(&ctx, false).enabled_started.is_empty());
        let installed = crate::install_units::run(&ctx);
        assert!(installed.errors.is_empty(), "{:?}", installed.errors);
        assert_eq!(
            installed.enabled_actions,
            [(
                DEFERRED.to_string(),
                crate::decide::Action::OperatorDisabled
            )]
        );
        assert_eq!(
            sc.enabled_now.borrow().len(),
            1,
            "only the deferred enable itself"
        );
        assert_eq!(
            sc.units.borrow()[DEFERRED].enabled.as_deref(),
            Some("disabled")
        );
    }

    #[test_id(tmff3bh)]
    #[test]
    fn a_deferral_lasts_while_the_target_is_missing_and_ends_when_the_unit_leaves_the_enable_set_or_is_masked(
    ) {
        let (base, manifest) = deferred_fixture();
        let (unit_dir, tmpl_dir) = (base.join("units"), base.join("templates"));
        let (h, sc, no_suspend) = (host(), FakeSystemctl::default(), |_: &str| false);
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        let listed =
            || std::fs::read_to_string(unit_dir.join(".spira-deferred-enable")).unwrap_or_default();
        run(&ctx, false);

        let again = run(&ctx, false);
        assert!(
            again.missing_target.iter().any(|m| m.starts_with(DEFERRED)),
            "{:?}",
            again.missing_target
        );
        assert_eq!(listed(), format!("{DEFERRED}\n"));

        let mut off = manifest.clone();
        off.units[0].enable = false;
        run(
            &Ctx {
                manifest: &off,
                ..ctx
            },
            false,
        );
        assert_eq!(listed(), "", "no longer in the ENABLE set");

        std::fs::write(
            unit_dir.join(".spira-deferred-enable"),
            format!("{DEFERRED}\n"),
        )
        .unwrap();
        std::fs::remove_file(unit_dir.join(DEFERRED)).unwrap();
        std::os::unix::fs::symlink(system_paths::DEV_NULL, unit_dir.join(DEFERRED)).unwrap();
        run(
            &Ctx {
                unit_dir: &unit_dir,
                templates_dir: &tmpl_dir,
                host: &h,
                manifest: &manifest,
                systemctl: &sc,
                suspended: &no_suspend,
                world_halted: false,
                probe: &crate::test_daemon::Unprobed,
            },
            false,
        );
        assert_eq!(listed(), "", "masked");
        assert!(sc.enabled_now.borrow().is_empty());
    }

    #[test_id(toe7uoo)]
    #[test]
    fn a_refused_enable_keeps_the_unit_deferred_for_both_installers() {
        let (base, manifest) = deferred_fixture();
        let (unit_dir, tmpl_dir) = (base.join("units"), base.join("templates"));
        let (h, sc, no_suspend) = (host(), FakeSystemctl::default(), |_: &str| false);
        let ctx = Ctx {
            unit_dir: &unit_dir,
            templates_dir: &tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        run(&ctx, false);
        testkit::write_exe(base.join("tool"), "");
        sc.set(
            DEFERRED,
            crate::systemctl::FakeUnit {
                enabled: Some("disabled".into()),
                ..Default::default()
            },
        );
        sc.enable_fails.borrow_mut().insert(DEFERRED.into());
        let listed =
            || std::fs::read_to_string(unit_dir.join(".spira-deferred-enable")).unwrap_or_default();

        assert!(run(&ctx, false).enabled_started.is_empty());
        assert_eq!(listed(), format!("{DEFERRED}\n"), "after unit-ensure");
        crate::install_units::run(&ctx);
        assert_eq!(listed(), format!("{DEFERRED}\n"), "after units-install");

        sc.enable_fails.borrow_mut().clear();
        assert_eq!(run(&ctx, false).enabled_started, [DEFERRED]);
        assert_eq!(listed(), "");
    }

    /// A unit directory holding one installed unit, templates for two more, and a deployment
    /// adapter on disk; what each writer does to the directory is then compared with before.
    struct Owned {
        _base: testkit::TempDir,
        unit_dir: std::path::PathBuf,
        tmpl_dir: std::path::PathBuf,
        adapter: String,
    }

    impl Owned {
        fn new() -> Owned {
            let base = td();
            let unit_dir = base.join("units");
            let tmpl_dir = base.join("templates");
            std::fs::create_dir_all(&unit_dir).unwrap();
            std::fs::create_dir_all(&tmpl_dir).unwrap();
            std::fs::write(
                tmpl_dir.join("spira-example.service"),
                "[Service]\nExecStart=/bin/true\n",
            )
            .unwrap();
            std::fs::write(
                tmpl_dir.join("spira-example.timer"),
                "[Unit]\nUnit=spira-example.service\n",
            )
            .unwrap();
            std::fs::write(
                unit_dir.join("spira-dropped-prod.service"),
                "[Service]\nExecStart=/bin/true\n",
            )
            .unwrap();
            let adapter = base.join("adapter");
            testkit::write_exe(&adapter, "#!/bin/sh\nexit 0\n");
            Owned {
                adapter: adapter.display().to_string(),
                _base: base,
                unit_dir,
                tmpl_dir,
            }
        }

        fn listing(&self) -> Vec<(String, String)> {
            let mut files: Vec<_> = std::fs::read_dir(&self.unit_dir)
                .unwrap()
                .flatten()
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        std::fs::read_to_string(e.path()).unwrap_or_default(),
                    )
                })
                .collect();
            files.sort();
            files
        }
    }

    fn untouched(sc: &FakeSystemctl) {
        assert_eq!(sc.reloads.get(), 0);
        assert!(sc.restarts.borrow().is_empty());
        assert!(sc.enabled_now.borrow().is_empty());
        assert!(sc.disabled_now.borrow().is_empty());
        assert!(sc.disabled.borrow().is_empty());
    }

    #[test_id(tn2d7ra)]
    #[test]
    fn unit_ensure_under_an_adapter_writes_enables_and_removes_nothing_and_says_so() {
        let o = Owned::new();
        let (manifest, h, sc, no_suspend) = (
            tiny_manifest(),
            host(),
            FakeSystemctl::default(),
            |_: &str| false,
        );
        let ctx = Ctx {
            unit_dir: &o.unit_dir,
            templates_dir: &o.tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        let before = o.listing();

        let said = match run_under(&ctx, true, &o.adapter, &[]).unwrap() {
            Under::Aside(line) => line,
            Under::Ran(_) => panic!("unit-ensure wrote units under an adapter"),
        };

        assert!(
            said.contains("owns the units") && said.contains(&o.adapter),
            "{said}"
        );
        assert_eq!(o.listing(), before);
        untouched(&sc);
        let Under::Ran(r) = run_under(&ctx, true, "", &[]).unwrap() else {
            panic!("the built-in renderer is the default");
        };
        assert_eq!(r.installed.len(), 2, "control: with no adapter it installs");
        assert_eq!(r.retired, ["spira-dropped-prod.service"]);
    }

    #[test_id(tx29am3)]
    #[test]
    fn a_retiring_unit_ensure_takes_the_retired_personas_rune_copies_and_session() {
        let o = Owned::new();
        let (manifest, h, sc, no_suspend) = (
            tiny_manifest(),
            host(),
            FakeSystemctl::default(),
            |_: &str| false,
        );
        let ctx = Ctx {
            unit_dir: &o.unit_dir,
            templates_dir: &o.tmpl_dir,
            host: &h,
            manifest: &manifest,
            systemctl: &sc,
            suspended: &no_suspend,
            world_halted: false,
            probe: &crate::test_daemon::Unprobed,
        };
        let runes = o.tmpl_dir.with_file_name("operator-runes");
        std::fs::create_dir_all(&runes).unwrap();
        std::fs::write(runes.join("ops.rune"), "x").unwrap();
        let ran = |retire| match run_under(&ctx, retire, "", std::slice::from_ref(&runes)) {
            Ok(Under::Ran(r)) => r,
            _ => panic!("the built-in renderer is the default"),
        };
        assert!(ran(false).removed.is_empty() && sc.kills.borrow().is_empty());
        assert_eq!(ran(true).removed, [runes.join("ops.rune")]);
        assert_eq!(*sc.kills.borrow(), ["spira-run-persona.ops-*.service"]);
    }

    #[test_id(tq8f3yc)]
    #[test]
    fn units_install_refuses_while_an_adapter_owns_the_units_and_names_release_activate() {
        let o = Owned::new();
        use crate::units_cli::{guard, Mode};
        let e = guard(None, &o.adapter).unwrap_err();
        assert!(e.contains("release activate <sha>"), "{e}");
        assert_eq!(
            guard(Some(Mode::Diff), &o.adapter),
            Ok(()),
            "a read is left alone"
        );
        assert_eq!(guard(None, ""), Ok(()));
        assert_eq!(crate::adapter::refuse("units-install", ""), Ok(()));
        let e = crate::adapter::refuse("units-install", "relative/adapter").unwrap_err();
        assert!(e.contains("SPIRA_DEPLOY_ADAPTER"), "{e}");
    }

    #[test_id(tj6w1pe)]
    #[test]
    fn spira_installs_unit_phase_installs_no_unit_while_an_adapter_owns_the_units() {
        use crate::orchestrate::{phase_4_units, Phase4};
        let o = Owned::new();
        let (manifest, h, sc, no_suspend) = (
            tiny_manifest(),
            host(),
            FakeSystemctl::default(),
            |_: &str| false,
        );
        let before = o.listing();
        let phase = |adapter: &str| {
            phase_4_units(
                &o.unit_dir,
                &o.tmpl_dir,
                &h,
                &manifest,
                &sc,
                &no_suspend,
                false,
                &crate::test_daemon::Unprobed,
                adapter,
            )
        };

        let Ok(Phase4::Aside(line)) = phase(&o.adapter) else {
            panic!("the unit phase installed under an adapter");
        };

        assert!(line.contains("release activate <sha>"), "{line}");
        assert_eq!(o.listing(), before);
        untouched(&sc);
        let Ok(Phase4::Installed(r)) = phase("") else {
            panic!("the built-in renderer is the default");
        };
        assert!(
            !r.written.is_empty(),
            "control: with no adapter it installs"
        );
    }
    mod docker_backend {
        use super::*;
        use crate::install_units;
        use crate::test_daemon::tests::{info, Paths, Stub};
        use crate::test_daemon::DockerTest;

        const UNIT: &str = "spira-test-docker-prod.service";

        struct Box {
            _base: testkit::TempDir,
            unit_dir: std::path::PathBuf,
            tmpl_dir: std::path::PathBuf,
            h: HostValues,
            sc: FakeSystemctl,
        }

        fn host_box(with_old_unit: bool) -> Box {
            let base = td();
            let unit_dir = base.join("units");
            std::fs::create_dir_all(&unit_dir).unwrap();
            if with_old_unit {
                std::fs::write(unit_dir.join(UNIT), "[Service]\nExecStart=/bin/true\n").unwrap();
            }
            let h = HostValues {
                run: base.join("run").display().to_string(),
                ..host()
            };
            let tmpl_dir = spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join("systemd");
            Box {
                _base: base,
                unit_dir,
                tmpl_dir,
                h,
                sc: FakeSystemctl::default(),
            }
        }

        fn manifest(docker: Option<DockerTest>) -> crate::manifest::Manifest {
            build(&Inputs {
                instance: "prod".into(),
                dolt_data_set: true,
                dolt_durable_set: true,
                sccache_dav_addr_set: false,
                docker_test: docker,
                repo_is_git_checkout: true,
                lc_system_mode: false,
            })
        }

        fn ctx<'a>(
            b: &'a Box,
            m: &'a crate::manifest::Manifest,
            probe: &'a dyn crate::test_daemon::DaemonProbe,
            suspended: &'a dyn Fn(&str) -> bool,
        ) -> Ctx<'a> {
            Ctx {
                unit_dir: &b.unit_dir,
                templates_dir: &b.tmpl_dir,
                host: &b.h,
                manifest: m,
                systemctl: &b.sc,
                suspended,
                world_halted: false,
                probe,
            }
        }

        fn failing() -> Stub {
            Stub::default()
        }

        #[test_id(tci0xog)]
        #[test]
        fn the_landing_passs_ensure_installs_no_test_daemon_and_never_probes_on_a_bare_host() {
            let p = Paths::new();
            let b = host_box(false);
            let (m, probe, sus) = (manifest(Some(p.declared(""))), failing(), |_: &str| false);
            let r = run(&ctx(&b, &m, &probe, &sus), false);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(probe.calls.borrow().is_empty());
            assert!(!b.unit_dir.join(UNIT).exists());
            assert!(b.unit_dir.join("spira-runtime-prod.service").exists());
            assert!(!b.sc.enabled_now.borrow().iter().any(|u| u == UNIT));
            assert!(b
                .sc
                .enabled_now
                .borrow()
                .iter()
                .any(|u| u == "spira-runtime-prod.service"));
        }

        #[test_id(te517ey)]
        #[test]
        fn the_landing_passs_ensure_leaves_an_installed_test_daemon_as_it_is() {
            let p = Paths::new();
            let b = host_box(true);
            let (m, probe, sus) = (manifest(Some(p.declared(""))), failing(), |_: &str| false);
            let r = run(&ctx(&b, &m, &probe, &sus), false);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(probe.calls.borrow().is_empty());
            assert_eq!(
                std::fs::read_to_string(b.unit_dir.join(UNIT)).unwrap(),
                "[Service]\nExecStart=/bin/true\n"
            );
            assert!(b.sc.disabled_now.borrow().is_empty());
        }

        #[test_id(touj8ne)]
        #[test]
        fn the_binarys_entry_point_succeeds_on_a_docker_host_whose_probe_would_fail() {
            let b = host_box(true);
            let p = Paths::new();
            let (m, probe, sus) = (manifest(Some(p.declared(""))), failing(), |_: &str| false);
            let Ok(Under::Ran(r)) = run_under(&ctx(&b, &m, &probe, &sus), false, "", &[]) else {
                panic!("the landing pass's ensure did not run");
            };
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(probe.calls.borrow().is_empty());
            assert!(b.unit_dir.join(UNIT).exists());
        }

        #[test_id(tvty8i0)]
        #[test]
        fn an_activations_ensure_refuses_a_bad_endpoint_before_writing_or_retiring_anything() {
            let p = Paths::new();
            let b = host_box(true);
            let (m, sus) = (manifest(Some(p.declared(&p.test_sock))), |_: &str| false);
            let mut same = p.healthy();
            same.answers.insert(
                p.test_endpoint(),
                Ok(info("F", "data/test", "[name=rootless]")),
            );
            let r = run(&ctx(&b, &m, &same, &sus), true);
            assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
            assert!(
                r.errors[0].contains("SPIRA_TEST_DOCKER_SOCKET"),
                "{:?}",
                r.errors
            );
            assert!(b.unit_dir.join(UNIT).exists());
            assert!(!b.unit_dir.join("spira-runtime-prod.service").exists());
            assert!(b.sc.disabled_now.borrow().is_empty());
        }

        #[test_id(tq377en)]
        #[test]
        fn an_activations_ensure_retires_the_test_daemon_once_the_endpoint_passes() {
            let p = Paths::new();
            let b = host_box(true);
            let (m, sus) = (manifest(Some(p.declared(&p.test_sock))), |_: &str| false);
            let ok = p.healthy();
            let r = run(&ctx(&b, &m, &ok, &sus), true);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(!b.unit_dir.join(UNIT).exists());
            assert!(b.sc.disabled_now.borrow().iter().any(|u| u == UNIT));
        }

        #[test_id(tb7pamz)]
        #[test]
        fn units_install_refuses_each_bad_endpoint_naming_its_key_and_writes_nothing() {
            let p = Paths::new();
            let mut same_root = p.healthy();
            same_root.answers.insert(
                p.test_endpoint(),
                Ok(info("T", "data/fixture", "[name=rootless]")),
            );
            let mut not_rootless = p.healthy();
            not_rootless.answers.insert(
                p.test_endpoint(),
                Ok(info("T", "data/test", "[name=seccomp]")),
            );
            let mut same_id = p.healthy();
            same_id.answers.insert(
                p.test_endpoint(),
                Ok(info("F", "data/test", "[name=rootless]")),
            );
            let mut own = p.declared(&p.test_sock);
            own.fixture_endpoint = p.test_endpoint();
            let cases: Vec<(DockerTest, Stub, &str)> = vec![
                (p.declared(""), p.healthy(), "SPIRA_TEST_DOCKER_SOCKET"),
                (
                    p.declared(&p.podman_sock),
                    p.healthy(),
                    "SPIRA_TEST_DOCKER_SOCKET",
                ),
                (own, p.healthy(), "SPIRA_DOCKER_HOST"),
                (
                    p.declared(&p.test_sock),
                    failing(),
                    "SPIRA_TEST_DOCKER_SOCKET",
                ),
                (p.declared(&p.test_sock), not_rootless, "name=seccomp"),
                (p.declared(&p.test_sock), same_id, "SPIRA_DOCKER_HOST"),
                (p.declared(&p.test_sock), same_root, "SPIRA_DOCKER_HOST"),
            ];
            for (t, probe, names) in cases {
                let b = host_box(true);
                let (m, sus) = (manifest(Some(t.clone())), |_: &str| true);
                let r = install_units::run(&ctx(&b, &m, &probe, &sus));
                assert_eq!(r.errors.len(), 1, "{t:?}: {:?}", r.errors);
                assert!(r.errors[0].contains(names), "{t:?}: {:?}", r.errors);
                assert!(r.written.is_empty() && r.retired.is_empty(), "{t:?}");
                assert!(b.unit_dir.join(UNIT).exists(), "{t:?}");
            }
        }

        #[test_id(t7hn50e)]
        #[test]
        fn units_install_with_a_passing_endpoint_removes_the_earlier_releases_test_daemon() {
            let p = Paths::new();
            let b = host_box(true);
            let (m, sus) = (manifest(Some(p.declared(&p.test_sock))), |_: &str| true);
            let ok = p.healthy();
            let r = install_units::run(&ctx(&b, &m, &ok, &sus));
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(!b.unit_dir.join(UNIT).exists());
            assert!(b.sc.disabled_now.borrow().iter().any(|u| u == UNIT));
            assert!(!b.sc.enabled_now.borrow().iter().any(|u| u == UNIT));
            assert!(!r.written.iter().any(|u| u == UNIT));
        }

        #[test_id(tw5l343)]
        #[test]
        fn phase_4_refuses_an_empty_declaration_and_passes_a_good_endpoint_without_the_unit() {
            let p = Paths::new();
            let b = host_box(false);
            let sus = |_: &str| true;
            let bad = manifest(Some(p.declared("")));
            let Ok(crate::orchestrate::Phase4::Installed(r)) = crate::orchestrate::phase_4_units(
                &b.unit_dir,
                &b.tmpl_dir,
                &b.h,
                &bad,
                &b.sc,
                &sus,
                false,
                &p.healthy(),
                "",
            ) else {
                panic!("phase 4 did not run");
            };
            assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
            assert!(r.errors[0].contains("SPIRA_TEST_DOCKER_SOCKET"));
            assert!(std::fs::read_dir(&b.unit_dir).unwrap().next().is_none());

            let good = manifest(Some(p.declared(&p.test_sock)));
            let Ok(crate::orchestrate::Phase4::Installed(r)) = crate::orchestrate::phase_4_units(
                &b.unit_dir,
                &b.tmpl_dir,
                &b.h,
                &good,
                &b.sc,
                &sus,
                false,
                &p.healthy(),
                "",
            ) else {
                panic!("phase 4 did not run");
            };
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(!b.unit_dir.join(UNIT).exists());
            assert!(!b.sc.enabled_now.borrow().iter().any(|u| u == UNIT));
            assert!(good.enable("prod").iter().all(|u| u != UNIT));
        }

        #[test_id(tyhl2ua)]
        #[test]
        fn a_podman_host_still_installs_enables_and_rerenders_the_unit_without_probing() {
            let b = host_box(false);
            let (m, probe, sus) = (manifest(None), failing(), |_: &str| true);
            let r = run(&ctx(&b, &m, &probe, &sus), false);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(b.unit_dir.join(UNIT).exists());
            assert!(m.enable("prod").iter().any(|u| u == UNIT));
            let r = run(&ctx(&b, &m, &probe, &sus), true);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            let r = install_units::run(&ctx(&b, &m, &probe, &sus));
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(b.unit_dir.join(UNIT).exists());
            assert!(probe.calls.borrow().is_empty());
        }
    }
}
