//! The unit manifest: which templates this box runs and which of their installed names get
//! enabled (systemd/units.sh, in Rust). Pure data + naming, so it is unit-testable without a
//! filesystem — callers resolve the presence flags themselves and hand them in.

use crate::test_daemon::DockerTest;
use release::units::{subscriber_unit, SUBSCRIBERS, SUB_TEMPLATE};

const TEST_DAEMON_UNIT: &str = "spira-test-docker.service";

/// One template this box installs. `enable` is the template-level default; a template that
/// should never be auto-enabled (the `.service` half of a timer pair) carries `enable: false`
/// and the pairing timer carries `enable: true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    pub enable: bool,
}

/// An instanced template is installed once per name, never under its own: each instance is a
/// concrete `<template>-<name>-<instance>.service`.
fn is_instanced(template: &str) -> bool {
    template.ends_with("@.service")
}

fn t(name: &str, enable: bool) -> Template {
    Template {
        name: name.into(),
        enable,
    }
}

/// What the box tells the manifest builder about itself — everything units.sh either reads
/// from the environment via conf.sh, or discovers by probing.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub instance: String,
    /// `SPIRA_DOLT_DATA` is non-empty.
    pub dolt_data_set: bool,
    /// `SPIRA_DOLT_DURABLE` is non-empty: the store is RAM-backed and store-persist keeps its copy.
    pub dolt_durable_set: bool,
    /// `SPIRA_SCCACHE_DAV_ADDR` is non-empty (sp-xtdqi): this box names its own LAN address
    /// for the shared compilation cache.
    pub sccache_dav_addr_set: bool,
    /// The resolved `SPIRA_REPO` (`bootstrap::units_repo`'s own choice) is itself a git
    /// checkout. No template is gated on it; the root installer and acceptance still report it.
    pub repo_is_git_checkout: bool,
    /// The root installer's `--system-user` phase has installed the SYSTEM spira-lc unit
    /// (`spira_config::resolve::lc_system_mode`). Off is same-user mode, the default: this
    /// manifest then installs the operator's own `lc-serve.service` (sp-xfqnr).
    pub lc_system_mode: bool,
    /// The backend is docker: the test daemon is the operator's, checked before the Podman unit is dropped.
    pub docker_test: Option<DockerTest>,
}

#[derive(Debug, Clone, Default)]
pub struct Manifest {
    /// Set under the Docker backend; `install_units::run` and a retiring `unit-ensure` validate it first.
    pub docker_test: Option<DockerTest>,
    /// Every template this box installs.
    pub units: Vec<Template>,
    /// Templates this box deliberately declined (an absent unit that IS listed here is a
    /// choice; one that is in neither `units` nor `optional` is a forgotten row).
    pub optional: Vec<String>,
    /// The subset of `optional` that is absent only because something buildable is missing
    /// right now — an uninstall must still remove these if they were
    /// installed by an earlier run that had the dependency.
    pub unbuilt: Vec<String>,
    /// Notes worth printing (units.sh's informational `echo ... >&2` lines) — never fatal.
    pub notes: Vec<String>,
}

/// Build the manifest for this box (units.sh's top-level body, in Rust).
pub fn build(inputs: &Inputs) -> Manifest {
    let mut m = Manifest {
        docker_test: inputs.docker_test.clone(),
        ..Manifest::default()
    };

    // The loop itself is `spira-runtime serve`: every timer and daemon its tasks replace
    // is gone from this list (scheduler-consolidation-2026-11-03 §1, §3 P5), and the install
    // that drops one retires it from a host that has it (`install_units::retire_dropped_units`).
    // What remains is the scheduler, the store and its door, the sources
    // the scheduler does not yet host, the clients (loom, the pane, the metrics stack) and the
    // Concierge's own service.
    // An instanced template is not an installed unit — never enabled directly.
    m.units.push(t(SUB_TEMPLATE, false));
    m.units.push(t("cockpit-ensure.service", false));
    m.units.push(t("concierge.service", false));
    m.units.push(t("lc-backup.service", false));
    m.units.push(t("lc-backup.timer", true));
    m.units.push(t("lc-backup-drill.service", false));
    m.units.push(t("lc-backup-drill.timer", true));
    m.units.push(t("spira-runtime.service", true));
    m.units.push(t(crate::broker::UNIT, true));
    // heimdall's checks run in `spira-heimdall serve`, a resident unit of its own, so they go on
    // while the scheduler is down.
    m.units.push(t("spira-heimdall-watch.service", true));

    // spira-lc.service: a SYSTEM unit installed by the root installer's --system-user phase,
    // never by the per-instance flow this manifest drives.
    m.optional.push("spira-lc.service".into());

    // spira-proc-starts.service: a SYSTEM unit holding CAP_BPF and CAP_PERFMON, installed only by
    // the root installer's --proc-starts phase; never a per-instance unit.
    m.optional.push("spira-proc-starts.service".into());

    // lc-serve.service (sp-xfqnr): the SAME-USER answer to the socket a dwarf's `work`
    // reaches spira-lc through — `spira-lc serve` as the operator on %t/spira-lc/sock, the
    // path spira_config::resolve::lc_socket_default gives every caller in this mode. In
    // system mode spira-lc.service already answers /run/spira-lc/sock as its own Unix user,
    // and a second, operator-run copy would hand the store to the credential the privilege
    // split exists to keep away from the operator, so it is declined there.
    if inputs.lc_system_mode {
        m.optional.push("lc-serve.service".into());
        m.notes.push(
            "spira-lc runs as a system service (--system-user) — not installing lc-serve.service."
                .into(),
        );
    } else {
        m.units.push(t("lc-serve.service", true));
    }

    // Mail delivery is the scheduler's: the `mail.arrived` source watches each registered
    // mailbox and the `mail.wake` task wakes its reader, so spira-mail-deliver is not shipped
    // and the install that drops it retires it from a host that has it.

    if inputs.dolt_data_set {
        m.units.push(t("dolt-beads.service", true));
        m.units.push(t("dolt-store-gc.service", false));
        if inputs.dolt_durable_set {
            m.units.push(t("dolt-persist.service", true));
        } else {
            m.optional.push("dolt-persist.service".into());
        }
    } else {
        m.optional.push("dolt-beads.service".into());
        m.optional.push("dolt-store-gc.service".into());
        m.optional.push("dolt-persist.service".into());
        m.notes
            .push("SPIRA_DOLT_DATA is empty — not installing dolt-beads.service.".into());
        m.notes.push(format!(
            "Start your Dolt server yourself, or set it in {}.",
            spira_config::FILE_NAME
        ));
    }

    m.units.push(t("spira-loom.service", true));
    m.units.push(t("spira-cockpit-snapshot.service", true));
    // unit-run-dbus stays: it publishes `unit/<name>/ran` and writes the rows loom's /units page reads.
    m.units.push(t("spira-unit-run-dbus.service", true));
    m.units.push(t("spira-metrics-vm.service", true));
    m.units.push(t("spira-metrics-logs.service", true));
    m.units.push(t("spira-metrics-collector.service", true));
    m.units.push(t("spira-metrics-grafana.service", true));
    // Where Grafana posts its alerts.
    m.units.push(t("spira-metrics-alarms.service", true));
    // The daemon a host round's tests reach (`docker-rootless`), on a store of its own.
    match &inputs.docker_test {
        None => m.units.push(t(TEST_DAEMON_UNIT, true)),
        Some(_) => {
            m.optional.push(TEST_DAEMON_UNIT.into());
            m.notes.push(format!(
                "SPIRA_CONTAINER_BACKEND is docker — not installing {TEST_DAEMON_UNIT}; host rounds use the dedicated daemon at SPIRA_TEST_DOCKER_SOCKET."
            ));
        }
    }

    // sccache-dav.service: a template whose Environment= lines bind one box's own LAN
    // address — operator inventory, never a literal in the public harness
    // (law-harness-ships-mechanism-not-inventory). `SPIRA_SCCACHE_DAV_ADDR` carries that
    // address as a conf.d key (sp-xtdqi, reversing sp-xjnzl's original "installed by hand"
    // call): set, this renders and installs the unit like any other; unset, it is declined
    // here like spira-lc.service — never installed on a fresh box, and never inside a test
    // fixture's isolated network namespace, which has no address to set.
    if inputs.sccache_dav_addr_set {
        m.units.push(t("sccache-dav.service", true));
    } else {
        m.optional.push("sccache-dav.service".into());
        m.notes
            .push("SPIRA_SCCACHE_DAV_ADDR is empty — not installing sccache-dav.service.".into());
        m.notes.push(format!(
            "Set it in {} (this box's own LAN address, e.g. 192.168.1.56:9431) and re-run install.",
            spira_config::FILE_NAME
        ));
    }

    m
}

impl Manifest {
    /// The installed unit names that should be enabled, per-instance, in manifest order
    /// followed by the instanced units.
    pub fn enable(&self, instance: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .units
            .iter()
            .filter(|u| u.enable)
            .map(|u| inst_name(&u.name, instance))
            .collect();
        out.extend(self.instance_names(instance));
        out
    }

    /// Every instanced unit as `(template, name)`: the subscribers. A subscriber runs where its
    /// template's row is.
    pub fn instances(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let ships_sub = self.units.iter().any(|u| u.name == SUB_TEMPLATE);
        SUBSCRIBERS
            .into_iter()
            .filter(move |_| ships_sub)
            .map(|s| (SUB_TEMPLATE, s))
    }

    /// The installed names of [`instances`](Manifest::instances).
    pub fn instance_names<'a>(&'a self, instance: &'a str) -> impl Iterator<Item = String> + 'a {
        self.instances()
            .map(move |(_, name)| subscriber_unit(name, instance))
    }

    /// Every template name this box installs, excluding the instanced ones (callers render
    /// those once per name instead).
    pub fn template_names(&self) -> Vec<&str> {
        self.units
            .iter()
            .map(|u| u.name.as_str())
            .filter(|n| !is_instanced(n))
            .collect()
    }

    /// A unit file name present on disk that this manifest neither installs nor declined —
    /// units.sh's `unlisted`/`--diff`'s `UNLISTED` check, generalised over an arbitrary set of
    /// on-disk `.service`/`.timer` basenames in the templates directory.
    ///
    /// Checks membership in `self.units` directly, not `template_names()`: an instanced
    /// template is in `units` but not a unit of its own, and must not read as forgotten.
    pub fn unlisted<'a>(&self, on_disk: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let known: std::collections::BTreeSet<&str> = self
            .units
            .iter()
            .map(|u| u.name.as_str())
            .chain(self.optional.iter().map(|s| s.as_str()))
            .collect();
        on_disk
            .into_iter()
            .filter(|n| !known.contains(n))
            .map(str::to_string)
            .collect()
    }
}

/// Every template name any combination of this box's FOUR conditional inputs (dolt data,
/// `SPIRA_SCCACHE_DAV_ADDR`, `--system-user`, `repo_is_git_checkout`) could ever push into `Manifest::units` — the same completeness union
/// `--list-optional`/`--list-union` already compute for a human,
/// factored out here so a REMOVAL caller gets it too (sp-da4y0).
///
/// `manifest_from_env` probes every one of these fresh on each call — `repo_is_git_
/// checkout` in particular is a filesystem check, not a frozen fact from install time — so
/// `units-install --list-manifest`'s CURRENT resolution can legitimately differ from what
/// was true when a unit was actually installed. A unit this box installed under
/// yesterday's resolution (the repo was a git checkout then) is still one this box's
/// manifest could install; an uninstall that only ever asks "what would I install right
/// now" misses it. Instanced templates are excluded exactly as `template_names()` excludes
/// them.
pub fn union_template_names() -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    for dolt in [false, true] {
        for sccache in [false, true] {
            for lc_system in [false, true] {
                for repo_git in [false, true] {
                    let inputs = Inputs {
                        dolt_data_set: dolt,
                        dolt_durable_set: dolt,
                        sccache_dav_addr_set: sccache,
                        docker_test: None,
                        lc_system_mode: lc_system,
                        repo_is_git_checkout: repo_git,
                        ..Default::default()
                    };
                    set.extend(
                        build(&inputs)
                            .units
                            .into_iter()
                            .map(|u| u.name)
                            .filter(|n| !is_instanced(n)),
                    );
                }
            }
        }
    }
    set.into_iter().collect()
}

/// [`union_template_names`], resolved to this instance's installed names via [`inst_name`]
/// — what a removal caller actually needs to check against disk.
pub fn union_installed_names(instance: &str) -> Vec<String> {
    let subscribers = SUBSCRIBERS.iter().map(|s| subscriber_unit(s, instance));
    union_template_names()
        .iter()
        .map(|n| inst_name(n, instance))
        .chain(subscribers)
        .collect()
}

/// Every timer an install enables on any box, under its installed name.
pub fn timers(instance: &str) -> Vec<String> {
    let mut units = build(&Inputs::default()).enable(instance);
    units.retain(|u| u.ends_with(".timer"));
    units
}

/// Every service the installer enables, as `(template, installed name)`.
pub fn services(instance: &str) -> Vec<(String, String)> {
    let manifest = build(&Inputs::default());
    let plain = manifest
        .units
        .iter()
        .filter(|u| u.enable && u.name.ends_with(".service"))
        .map(|u| (u.name.clone(), inst_name(&u.name, instance)));
    let instanced = manifest
        .instances()
        .map(|(t, name)| (t.to_string(), subscriber_unit(name, instance)));
    plain.chain(instanced).collect()
}

/// `inst_name` (units.sh): a `spira-*.service`/`.timer` template gets the instance suffix
/// appended before its extension; everything else (shared units, and instanced templates,
/// which are never installed directly) keeps its plain name.
pub fn inst_name(template: &str, instance: &str) -> String {
    if is_instanced(template) {
        return template.to_string();
    }
    if let Some(base) = template.strip_suffix(".service") {
        if base.starts_with("spira-") {
            return format!("{base}-{instance}.service");
        }
    }
    if let Some(base) = template.strip_suffix(".timer") {
        if base.starts_with("spira-") {
            return format!("{base}-{instance}.timer");
        }
    }
    template.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t28vjbc)]
    #[test]
    fn a_podman_box_installs_and_enables_the_test_only_daemon() {
        let m = build(&Inputs::default());
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "spira-test-docker.service" && u.enable));
    }

    #[test_id(tpslvy1)]
    #[test]
    fn a_docker_box_neither_installs_nor_enables_the_podman_test_daemon_and_says_why() {
        let p = crate::test_daemon::tests::Paths::new();
        let m = build(&Inputs {
            docker_test: Some(p.declared(&p.test_sock)),
            ..Inputs::default()
        });
        assert!(m
            .units
            .iter()
            .all(|u| u.name != "spira-test-docker.service"));
        assert!(m.enable("prod").iter().all(|u| !u.contains("test-docker")));
        assert!(m.optional.iter().any(|u| u == "spira-test-docker.service"));
        assert!(
            m.notes
                .iter()
                .any(|n| n.contains("SPIRA_CONTAINER_BACKEND")),
            "{:?}",
            m.notes
        );
        assert!(m.docker_test.is_some());
    }

    fn inputs() -> Inputs {
        Inputs {
            instance: "prod".into(),
            dolt_data_set: true,
            dolt_durable_set: false,
            sccache_dav_addr_set: false,
            docker_test: None,
            repo_is_git_checkout: true,
            lc_system_mode: false,
        }
    }

    /// THE POSITIVE CONTROL (sp-xtdqi): `sccache-dav.service` was unconditionally declined
    /// before this bead — reversing that is the whole point of part (a), so this must fail
    /// against the old manifest.rs and pass only once the `if inputs.sccache_dav_addr_set`
    /// branch exists.
    #[test_id(t8sxgvw)]
    #[test]
    fn sccache_dav_is_installed_and_enabled_only_when_its_address_is_set() {
        let m = build(&inputs());
        assert!(
            !m.units.iter().any(|u| u.name == "sccache-dav.service"),
            "no address: not installed"
        );
        assert!(m.optional.contains(&"sccache-dav.service".to_string()));
        assert!(
            m.notes.iter().any(|n| n.contains("SPIRA_SCCACHE_DAV_ADDR")),
            "{:?}",
            m.notes
        );

        let mut i = inputs();
        i.sccache_dav_addr_set = true;
        let m2 = build(&i);
        let u = m2
            .units
            .iter()
            .find(|u| u.name == "sccache-dav.service")
            .expect("installed once the address is set");
        assert!(
            u.enable,
            "a plain long-running service, enabled like spira-loom.service"
        );
        assert!(!m2.optional.contains(&"sccache-dav.service".to_string()));
    }

    #[test_id(tau9ux9)]
    #[test]
    fn the_cockpit_snapshot_program_ships_a_template_and_is_enabled_with_the_install() {
        let m = build(&inputs());
        let unit = m
            .units
            .iter()
            .find(|u| u.name == "spira-cockpit-snapshot.service")
            .expect("the manifest installs the cockpit snapshot unit");
        assert!(unit.enable, "the install starts it");
        assert!(union_template_names().contains(&"spira-cockpit-snapshot.service".to_string()));
        assert!(m
            .enable("prod")
            .contains(&"spira-cockpit-snapshot-prod.service".to_string()));
    }

    /// The flow pass runs inside spira-runtime; a timer that still fired the binary would run it twice.
    #[test_id(t1tde5s)]
    #[test]
    fn the_reconciler_flow_timer_and_service_are_not_shipped() {
        let m = build(&inputs());
        let shipped: Vec<&str> = m
            .units
            .iter()
            .map(|u| u.name.as_str())
            .filter(|n| n.starts_with("spira-reconciler-flow"))
            .collect();
        assert!(shipped.is_empty(), "{shipped:?}");
        assert!(!spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/spira-reconciler-flow.timer")
            .exists());
    }

    /// The scheduler consolidation (`scheduler-consolidation-2026-11-03` §1, §3 P5): every loop
    /// timer a `spira-runtime serve` task replaces, the two retired timers (watch-refresh,
    /// concierge-guard) and the SMTP listener the `submission` source now owns. Activation runs
    /// the scheduler and not both, so none of them is in the manifest or on disk.
    const RETIRED_BY_THE_SCHEDULER: [&str; 57] = [
        "alarms",
        "archive",
        "archivist",
        "call",
        "cert-sweep-full",
        "cert-sweep-sample",
        "cockpit",
        "concierge-guard",
        "dolt-boot-check",
        "escape-census",
        "event-continuity",
        "export-beads",
        "filings-collect",
        "gate-check",
        "gate-worker",
        "gh-intake",
        "heimdall",
        "idea-prompt",
        "incident-settle",
        "kit-bump",
        "landing-pass",
        "lifecycle-section",
        "mail-deliver",
        "mail-reconcile",
        "mail-tidy",
        "mend-watch",
        "moot-sweep",
        "nix-gc",
        "notify",
        "perf-happy-path",
        "perf-watch",
        "publish",
        "reap-terminal",
        "reclaim",
        "reconcile-content",
        "reconciler-goodput",
        "refresh",
        "refusal-watch",
        "round-vm-ami-prune",
        "round-vm-drain",
        "rounds-forge",
        "rounds",
        "runtime-watch",
        "sentinel",
        "sift",
        "skew",
        "sop-lint",
        "statute-audit",
        "straggler-sweep",
        "submission-provision",
        "target-reap",
        "tsd-prune",
        "verdict",
        "verify-asks",
        "vm-pool-section",
        "watchtower",
        "worktree-reaper",
    ];

    #[test_id(tf9in1x)]
    #[test]
    fn the_concierge_timer_is_retired_and_its_service_is_shipped() {
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        let union = union_template_names();
        assert!(
            !union.iter().any(|n| n == "concierge.timer"),
            "concierge.timer is still in the manifest"
        );
        assert!(
            !dir.join("concierge.timer").exists(),
            "concierge.timer is still a template"
        );
        assert!(
            union.iter().any(|n| n == "concierge.service")
                && dir.join("concierge.service").exists(),
            "positive control: the service the concierge.ensure task starts is shipped"
        );
    }

    #[test_id(t94k0vx)]
    #[test]
    fn no_unit_the_scheduler_replaces_is_shipped() {
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        let union = union_template_names();
        let mut names: Vec<String> = RETIRED_BY_THE_SCHEDULER
            .iter()
            .flat_map(|b| [format!("spira-{b}.service"), format!("spira-{b}.timer")])
            .collect();
        names.push("spira-submission.service".into());
        names.push("spira-exec-census.service".into());
        for n in &names {
            assert!(!union.contains(n), "{n} is still in the manifest");
            assert!(!dir.join(n).exists(), "{n} is still a template");
        }
        for keep in [
            "spira-runtime.service",
            "lc-backup.timer",
            "spira-unit-run-dbus.service",
            "spira-loom.service",
            "concierge.service",
            "cockpit-ensure.service",
        ] {
            assert!(
                union.iter().any(|n| n == keep),
                "positive control: {keep} is still shipped"
            );
        }
    }

    #[test_id(tw8fxtw)]
    #[test]
    fn the_store_ships_its_unit_and_no_boot_check_and_the_watch_reads_that_unit() {
        let m = build(&Inputs {
            dolt_data_set: true,
            ..inputs()
        });
        let shipped: Vec<&str> = m
            .units
            .iter()
            .map(|u| u.name.as_str())
            .filter(|n| n.contains("dolt-boot-check"))
            .collect();
        assert!(shipped.is_empty(), "{shipped:?}");
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "dolt-beads.service" && u.enable));
        let key = std::fs::read_to_string(
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join("spira/conf.d/SPIRA_DOLT_UNIT"),
        )
        .unwrap();
        assert!(
            key.contains(":=dolt-beads.service}"),
            "the unit the watch reads by default is the one shipped: {key}"
        );
    }

    #[test_id(t774nl8)]
    #[test]
    fn the_cockpit_ensure_timer_is_retired_and_its_service_is_still_shipped() {
        let m = build(&inputs());
        let names = m.template_names();
        assert!(
            !names.contains(&"cockpit-ensure.timer"),
            "the scheduler's cockpit.ensure task replaces the timer"
        );
        assert!(
            names.contains(&"cockpit-ensure.service"),
            "the task starts this unit"
        );
        assert!(!spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/cockpit-ensure.timer")
            .exists());
    }

    #[test_id(tszkqsm)]
    #[test]
    fn no_vm_pool_section_unit_is_shipped() {
        let m = build(&inputs());
        let shipped: Vec<&str> = m
            .units
            .iter()
            .map(|u| u.name.as_str())
            .filter(|n| n.starts_with("spira-vm-pool-section"))
            .collect();
        assert!(shipped.is_empty(), "{shipped:?}");
        assert!(
            m.units.iter().any(|u| u.name == "lc-backup.timer"),
            "positive control: a shipped timer is seen"
        );
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        for n in [
            "spira-vm-pool-section.service",
            "spira-vm-pool-section.timer",
        ] {
            assert!(!dir.join(n).exists(), "{n} is still a template");
        }
    }

    #[test_id(tdqd55u)]
    #[test]
    fn no_pressure_sampler_unit_is_shipped() {
        let m = build(&inputs());
        assert!(!m
            .units
            .iter()
            .any(|u| u.name.starts_with("spira-psi-sample")));
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        assert!(!dir.join("spira-psi-sample.timer").exists());
        assert!(!dir.join("spira-psi-sample.service").exists());
    }

    #[test_id(tknl7gm)]
    #[test]
    fn no_retired_upkeep_unit_is_shipped() {
        let mut i = inputs();
        i.dolt_data_set = true;
        i.dolt_durable_set = true;
        let m = build(&i);
        let named =
            |n: &String| n.starts_with("spira-psi-sample") || n.starts_with("dolt-persist-compact");
        assert!(!m.units.iter().map(|u| &u.name).any(named));
        assert!(!m.optional.iter().any(named));
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        for n in [
            "dolt-persist-compact.timer",
            "dolt-persist-compact.service",
            "spira-psi-sample.timer",
            "spira-psi-sample.service",
        ] {
            assert!(!dir.join(n).exists(), "{n}");
        }
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "lc-backup-drill.timer" && u.enable));
    }

    #[test_id(typyah6)]
    #[test]
    fn no_round_template_unit_is_shipped() {
        let m = build(&inputs());
        assert!(!m
            .units
            .iter()
            .any(|u| u.name.starts_with("spira-round-template")));
        assert!(!m
            .optional
            .iter()
            .any(|n| n.starts_with("spira-round-template")));
    }

    /// sp-xfqnr: same-user mode (no --system-user) installs and enables the operator's own
    /// serve unit, shared across instances (no suffix); system mode declines it.
    #[test_id(t9tvbj1)]
    #[test]
    fn lc_serve_is_installed_and_enabled_only_in_same_user_mode() {
        let m = build(&inputs());
        let u = m
            .units
            .iter()
            .find(|u| u.name == "lc-serve.service")
            .expect("same-user mode installs it");
        assert!(
            u.enable,
            "the service starts itself and binds its own socket"
        );
        assert!(
            m.enable("prod").contains(&"lc-serve.service".to_string()),
            "shared name, never instance-suffixed"
        );
        assert!(!m.enable("prod").contains(&"lc-serve.socket".to_string()));
        assert!(!m.optional.contains(&"lc-serve.service".to_string()));

        let mut i = inputs();
        i.lc_system_mode = true;
        let m2 = build(&i);
        assert!(
            !m2.units.iter().any(|u| u.name == "lc-serve.service"),
            "system mode: not installed"
        );
        assert!(
            m2.optional.contains(&"lc-serve.service".to_string()),
            "declined, so never UNLISTED"
        );
        assert!(!m2.enable("prod").iter().any(|u| u.starts_with("lc-serve")));
        assert!(m2.unlisted(["lc-serve.service"]).is_empty());
    }

    /// sp-pk9tyi: nothing holds the store's socket while no store is behind it.
    #[test_id(trrkc9q)]
    #[test]
    fn no_socket_unit_ships_and_the_serve_units_own_their_runtime_directory() {
        let systemd = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        let sockets: Vec<_> = std::fs::read_dir(&systemd)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".socket"))
            .collect();
        assert!(sockets.is_empty(), "{sockets:?}");
        for (unit, target) in [
            ("lc-serve.service", "default.target"),
            ("spira-lc.service", "multi-user.target"),
        ] {
            let text = std::fs::read_to_string(systemd.join(unit)).unwrap();
            let lines: Vec<&str> = text.lines().map(str::trim).collect();
            assert!(
                !lines
                    .iter()
                    .any(|l| l.starts_with("Requires=") && l.contains(".socket")),
                "{unit} requires a socket"
            );
            assert!(lines.contains(&"RuntimeDirectory=spira-lc"), "{unit}");
            assert!(
                lines.contains(&format!("WantedBy={target}").as_str()),
                "{unit}"
            );
        }
        let e = build(&inputs()).enable("prod");
        assert!(e.contains(&"lc-serve.service".to_string()));
        assert!(!e.iter().any(|u| u.ends_with(".socket")), "{e:?}");
    }

    #[test_id(tk4fh7n)]
    #[test]
    fn dolt_beads_is_included_and_enabled_only_when_dolt_data_is_set() {
        let m = build(&inputs());
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "dolt-beads.service" && u.enable));
        assert!(!m.optional.contains(&"dolt-beads.service".to_string()));
        assert!(!m.units.iter().any(|u| u.name.starts_with("dolt-tmp-prune")));
        assert!(!m.optional.iter().any(|u| u.starts_with("dolt-tmp-prune")));
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "dolt-store-gc.service" && !u.enable));
        assert!(!m.optional.contains(&"dolt-store-gc.service".to_string()));

        let mut i = inputs();
        i.dolt_data_set = false;
        let m = build(&i);
        assert!(!m.units.iter().any(|u| u.name == "dolt-beads.service"));
        assert!(m.optional.contains(&"dolt-beads.service".to_string()));
        assert!(!m.units.iter().any(|u| u.name.starts_with("dolt-tmp-prune")));
        assert!(!m.units.iter().any(|u| u.name == "dolt-store-gc.service"));
        assert!(m.optional.contains(&"dolt-store-gc.service".to_string()));
    }

    #[test_id(tb5ztr8)]
    #[test]
    fn the_persist_units_come_with_a_durable_copy_and_only_then() {
        let m = build(&inputs());
        assert!(
            !m.units.iter().any(|u| u.name.starts_with("dolt-persist")),
            "no durable copy: not installed"
        );
        assert!(m.optional.contains(&"dolt-persist.service".to_string()));

        let mut i = inputs();
        i.dolt_durable_set = true;
        let m = build(&i);
        assert!(m
            .units
            .iter()
            .any(|u| u.name == "dolt-persist.service" && u.enable));
        assert!(
            union_template_names().contains(&"dolt-persist.service".to_string()),
            "uninstall knows the unit"
        );
    }

    #[test_id(te07pcd)]
    #[test]
    fn mail_delivery_ships_no_unit() {
        let m = build(&inputs());
        assert!(!m
            .template_names()
            .iter()
            .any(|n| n.starts_with("spira-mail-deliver")));
        assert!(!m
            .optional
            .iter()
            .chain(&m.unbuilt)
            .any(|n| n.starts_with("spira-mail-deliver")));
        assert!(
            !union_template_names()
                .iter()
                .any(|n| n.starts_with("spira-mail-deliver")),
            "no box's manifest ships it"
        );
    }

    #[test_id(tn5t20z)]
    #[test]
    fn enable_lists_per_instance_names() {
        let m = build(&inputs());
        let en = m.enable("prod");
        assert!(en.contains(&"spira-runtime-prod.service".to_string()));
        assert!(en.contains(&"lc-backup.timer".to_string())); // shared unit, no suffix
        assert!(!en.iter().any(|u| u == "spira-runtime.service")); // never the un-suffixed name
    }

    #[test_id(tzbeant)]
    #[test]
    fn inst_name_leaves_shared_and_instanced_template_names_alone() {
        assert_eq!(
            inst_name("spira-sentinel.timer", "test"),
            "spira-sentinel-test.timer"
        );
        assert_eq!(inst_name("concierge.service", "test"), "concierge.service");
        assert_eq!(
            inst_name("spira-sub@.service", "test"),
            "spira-sub@.service"
        );
    }

    #[test_id(tpwf1z3)]
    #[test]
    fn the_timers_the_unit_run_listener_reads_are_the_ones_the_manifest_ships() {
        let mut shipped: Vec<String> = union_template_names()
            .iter()
            .filter(|n| n.ends_with(".timer"))
            .map(|n| inst_name(n, "test"))
            .collect();
        shipped.sort();
        let mut read = spira_config::unit::shipped_timers().to_vec();
        read.sort();
        assert_eq!(read, shipped);
    }

    #[test_id(t1jipyy)]
    #[test]
    fn unlisted_finds_a_forgotten_unit_file_but_not_a_declined_one() {
        let m = build(&inputs());
        let on_disk = [
            "spira-runtime.service",
            "spira-forgotten-new.service",
            "spira-lc.service",
        ];
        let u = m.unlisted(on_disk);
        assert_eq!(u, vec!["spira-forgotten-new.service".to_string()]);
    }

    #[test_id(tfplhqz)]
    #[test]
    fn proc_starts_is_an_optional_system_unit_the_manifest_never_installs() {
        let m = build(&inputs());
        assert!(m
            .optional
            .contains(&"spira-proc-starts.service".to_string()));
        assert!(!m
            .units
            .iter()
            .any(|u| u.name == "spira-proc-starts.service"));
        assert!(!union_template_names().contains(&"spira-proc-starts.service".to_string()));
        let dir = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        assert!(dir.join("spira-proc-starts.service").is_file());
        assert!(m.unlisted(["spira-proc-starts.service"]).is_empty());
    }

    #[test_id(t1uayd6)]
    #[test]
    fn the_concierges_subscriber_is_one_enabled_unit_named_for_it_and_the_instance() {
        let m = build(&inputs());
        let want = "spira-sub-concierge-prod.service".to_string();
        assert!(m.enable("prod").contains(&want), "{:?}", m.enable("prod"));
        assert!(
            union_installed_names("prod").contains(&want),
            "a removal finds it"
        );
        assert!(!m.template_names().contains(&"spira-sub@.service"));
        assert!(m.unlisted(["spira-sub@.service"]).is_empty());
    }

    /// sp-da4y0: the dolt, mail-deliver, sccache and lc-serve units are declined under SOME
    /// resolutions of the inputs — exactly the shape a removal pass must not miss. The union
    /// must carry them regardless, and resolve them to this instance's installed names.
    #[test_id(t10l2lp)]
    #[test]
    fn union_template_names_carries_a_conditionally_declined_template() {
        let names = union_template_names();
        for n in [
            "sccache-dav.service",
            "dolt-beads.service",
            "lc-serve.service",
        ] {
            assert!(
                names.contains(&n.to_string()),
                "{n} missing from union: {names:?}"
            );
        }
        assert!(
            !names.iter().any(|n| n == "spira-sub@.service"),
            "an instanced template is never a unit of its own"
        );

        let installed = union_installed_names("test");
        assert!(installed.contains(&"dolt-beads.service".to_string()));
        assert!(
            installed.contains(&"lc-serve.service".to_string()),
            "shared name, never instance-suffixed"
        );
    }

    /// A name this manifest never produces under ANY input combination (an unrelated or
    /// retired template) must never appear — the union is bounded to real templates, not
    /// every unit file a disk scan might turn up (an actually-unknown stray from an older
    /// harness version must stay a reported STRAY, never get swept into a silent removal).
    #[test_id(tn7t5cm)]
    #[test]
    fn union_template_names_never_invents_an_unknown_template() {
        let names = union_template_names();
        assert!(!names.iter().any(|n| n == "spira-legacy-shard.service"));
    }
}
