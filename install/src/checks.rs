//! The three refusals `units-install` and the root `install` phase 4 both run before
//! touching a unit: path collisions with a sibling instance's config, landref currency, and
//! live dwarves under this installation. Shared here so the two callers cannot drift.

use crate::bootstrap::nonempty_env;
use crate::guards;
use crate::systemctl::Systemctl;
use crate::values::HostValues;
use std::path::Path;

pub fn check_collisions(instance: &str, host: &HostValues) -> Result<(), Vec<String>> {
    let Some(conf_file) = nonempty_env("SPIRA_CONF_FILE") else {
        return Ok(());
    };
    let dir = match Path::new(&conf_file).parent() {
        Some(d) => d,
        None => return Ok(()),
    };
    let home = nonempty_env("HOME").unwrap_or_default();
    let mut others = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("conf") || p == Path::new(&conf_file)
            {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&p) {
                others.push(guards::parse_conf_keys(&p.to_string_lossy(), &text, &home));
            }
        }
    }
    let this: std::collections::BTreeMap<&str, &str> = [
        ("SPIRA_RUN", host.run.as_str()),
        ("SPIRA_DB", host.db.as_str()),
        ("SPIRA_PROD", host.prod.as_str()),
        ("SPIRA_DOLT_DATA", host.dolt_data.as_str()),
    ]
    .into_iter()
    .filter(|(_, v)| !v.is_empty())
    .collect();
    guards::check_path_collisions(instance, &this, &others)
}

/// Landref currency (`_check_landref_current`, systemd/install.sh): the checkout must be on
/// its landref branch and not behind it, unless it is a release install (no `.git`) or a
/// detached-HEAD tag checkout.
pub fn check_landref(host: &HostValues) -> Result<(), String> {
    let exe = crate::bootstrap::argv0_path();
    let unmeasured = currency(
        host,
        exe.as_deref(),
        &crate::bootstrap::unit_dir(),
        std::cell::LazyCell::new(|| registry_of(host)),
        !runs_from_release(exe.as_deref()) || spira_config::process::home_repo_ships_release()?,
    )?;
    if let Some(line) = unmeasured {
        println!("{line}");
    }
    Ok(())
}

/// `Ok(Some(line))`: the release was not judged, and the line says why.
fn currency(
    host: &HostValues,
    exe: Option<&Path>,
    unit_dir: &Path,
    registry: impl std::ops::Deref<Target = spira_config::repos::Registry>,
    ships_release: bool,
) -> Result<Option<String>, String> {
    if !ships_release && runs_from_release(exe) {
        return Ok(Some("install: the home repository ships no Spira release — release currency not measured here".into()));
    }
    if let Some(built_from) = exe.and_then(release_of).and_then(built_from) {
        let home = registry.home_repo();
        if built_from != home {
            return Ok(Some(format!("install: release was built from repository {built_from}, the home repository is {home} — release currency not measured here")));
        }
    }
    landref_currency(&host.repo, exe, no_spira_units_installed(unit_dir), || {
        spira_config::repos::landref(&registry, &host.repo)
    })
    .map(|()| None)
}

fn no_spira_units_installed(unit_dir: &Path) -> bool {
    match std::fs::read_dir(unit_dir) {
        Ok(rd) => !rd
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("spira-")),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

fn landref_currency(
    repo: &str,
    exe: Option<&Path>,
    fresh_install: bool,
    landref: impl Fn() -> Option<String>,
) -> Result<(), String> {
    if !Path::new(repo).join(".git").exists() {
        return Ok(());
    }
    let git = |args: &[&str]| -> (bool, String) {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output();
        match out {
            Ok(o) => (
                o.status.success(),
                String::from_utf8_lossy(&o.stdout).trim().to_string(),
            ),
            Err(_) => (false, String::new()),
        }
    };
    if let Some(commit) = exe.and_then(release_of).and_then(release_commit) {
        let Some(base) = landref() else {
            return Err(format!("cannot resolve landref for {repo}"));
        };
        return release_currency(&git, &commit, &base, fresh_install);
    }
    let (_, cur) = git(&["rev-parse", "--abbrev-ref", "HEAD"]);
    if cur == "HEAD" {
        let (ok, tag) = git(&["describe", "--exact-match", "--tags", "HEAD"]);
        if ok && !tag.is_empty() {
            println!("install: release install from tag {tag} — landref currency not applicable");
            return Ok(());
        }
    }
    let Some(base) = landref() else {
        return Err(format!("cannot resolve landref for {repo}"));
    };
    let base_short = spira_config::repos::ref_branch(&base);
    if cur != base_short.as_str() {
        return Err(format!("refusing — checkout is on branch {cur}, not the landref ({base_short}). switch to {base_short} first, or set SPIRA_INSTALL_FORCE=1 to override."));
    }
    let (_, behind) = git(&["rev-list", "--count", &format!("HEAD..{base}")]);
    let behind: u64 = behind.parse().unwrap_or(0);
    if behind > 0 {
        return Err(format!("refusing — checkout is {behind} commit(s) behind {base}. git -C {repo} pull --rebase, or set SPIRA_INSTALL_FORCE=1 to override."));
    }
    Ok(())
}

fn registry_of(host: &HostValues) -> spira_config::repos::Registry {
    spira_config::repos::Registry::from_env_checkout(
        std::env::vars().collect(),
        Path::new(&host.home),
    )
}

/// The directory holding `bin/<exe>`.
fn release_of(exe: &Path) -> Option<&Path> {
    exe.parent()?.parent()
}

fn runs_from_release(exe: Option<&Path>) -> bool {
    exe.and_then(release_of).and_then(release_commit).is_some()
}

/// The commit a release directory records in its `MANIFEST`; `None` for anything that is not one.
fn release_commit(release: &Path) -> Option<String> {
    spira_config::resolve::read_manifest_field(release, "commit")
}

/// The repository a release says it was built from.
fn built_from(release: &Path) -> Option<String> {
    release_commit(release)?;
    spira_config::resolve::read_manifest_field(release, "repo")
}

/// A release is as current as its own commit, never the lagging checkout's HEAD.
fn release_currency(
    git: &dyn Fn(&[&str]) -> (bool, String),
    commit: &str,
    base: &str,
    fresh_install: bool,
) -> Result<(), String> {
    let (ok, behind) = git(&["rev-list", "--count", &format!("{commit}..{base}")]);
    release_verdict(
        behind.parse::<u64>().ok().filter(|_| ok),
        commit,
        base,
        fresh_install,
    )
}

/// An unmeasurable release is admitted only on a fresh install: with no installed units there is
/// nothing it could regress, and a release built from a checkout the repository never held cannot be measured.
fn release_verdict(
    behind: Option<u64>,
    commit: &str,
    base: &str,
    fresh_install: bool,
) -> Result<(), String> {
    let Some(behind) = behind else {
        if fresh_install {
            return Ok(());
        }
        return Err(format!("refusing — release commit {commit} is not known to the repository, so its distance from {base} cannot be measured. set SPIRA_INSTALL_FORCE=1 to override."));
    };
    if behind > 0 {
        return Err(format!("refusing — release {commit} is {behind} commit(s) behind {base}. activate a newer release, or set SPIRA_INSTALL_FORCE=1 to override."));
    }
    Ok(())
}

/// `spira_live_dwarves` (lib.sh), reimplemented directly against [`Systemctl`]. Active units
/// only — `list_matching`'s file-known-or-ever-loaded union would also catch a dead or
/// never-started dwarf unit left over from a prior run, which is not one this install would
/// disrupt.
///
/// A dwarf runs by either name (`runtime::units::is_dwarf_unit`): `spira-dwarf-*-<instance>`,
/// or the scheduler's `spira-run-sentinel_2dcall-*` (sp-li4zys). The naming rule carries no
/// instance, so every scheduler-started dwarf under this user counts against this install.
pub fn live_dwarves(systemctl: &dyn Systemctl, instance: &str) -> Vec<String> {
    use runtime::units::{is_dwarf_unit, task_glob, DWARF_TASK};
    let mut live = systemctl.list_active_matching(&format!("spira-dwarf-*-{instance}.service"));
    live.extend(
        systemctl
            .list_active_matching(&task_glob(DWARF_TASK))
            .into_iter()
            .filter(|u| is_dwarf_unit(u)),
    );
    live.sort();
    live.dedup();
    live
}

/// [`preflight`] unless the operator set `SPIRA_INSTALL_FORCE`.
pub fn preflight_unless_forced(
    force: bool,
    instance: &str,
    host: &HostValues,
    systemctl: &dyn Systemctl,
) -> Result<(), Vec<String>> {
    if force {
        return Ok(());
    }
    preflight(instance, host, systemctl)
}

/// `spira-install`'s preflight: its one config has no sibling `*.conf` to collide with, and a
/// shared run directory is a conflict check of its own.
pub fn preflight_install(
    force: bool,
    instance: &str,
    host: &HostValues,
    systemctl: &dyn Systemctl,
) -> Result<(), Vec<String>> {
    if force {
        return Ok(());
    }
    refusals(Vec::new(), instance, host, systemctl)
}

/// Run all three, in the same order `units-install` does, `Err` naming every refusal line.
pub fn preflight(
    instance: &str,
    host: &HostValues,
    systemctl: &dyn Systemctl,
) -> Result<(), Vec<String>> {
    let mut lines = Vec::new();
    if let Err(l) = check_collisions(instance, host) {
        lines.extend(l.into_iter().map(|m| format!("refusing — {m}")));
    }
    refusals(lines, instance, host, systemctl)
}

fn refusals(
    mut lines: Vec<String>,
    instance: &str,
    host: &HostValues,
    systemctl: &dyn Systemctl,
) -> Result<(), Vec<String>> {
    if let Err(e) = check_landref(host) {
        lines.push(e);
    }
    let live = live_dwarves(systemctl, instance);
    if !live.is_empty() {
        lines.push(format!(
            "refusing — live dwarves for instance {instance} would be disrupted: {}",
            live.join(", ")
        ));
    }
    if lines.is_empty() {
        Ok(())
    } else {
        Err(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systemctl::{FakeSystemctl, FakeUnit};

    fn repo_with_commits(n: usize) -> (testkit::TempDir, Vec<String>) {
        let d = testkit::TempDir::new("landref");
        testkit::git(d.path(), &["init", "-q", "-b", "main"]);
        let shas = (0..n)
            .map(|i| {
                testkit::git(
                    d.path(),
                    &["commit", "-q", "--allow-empty", "-m", &format!("c{i}")],
                );
                testkit::git(d.path(), &["rev-parse", "HEAD"])
            })
            .collect();
        (d, shas)
    }

    fn git_in(repo: &Path) -> impl Fn(&[&str]) -> (bool, String) + '_ {
        move |args| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            (
                o.status.success(),
                String::from_utf8_lossy(&o.stdout).trim().to_string(),
            )
        }
    }

    fn release_dir_at(commit: &str) -> testkit::TempDir {
        let rel = testkit::TempDir::new("rel");
        std::fs::create_dir_all(rel.path().join("bin")).unwrap();
        std::fs::write(rel.path().join("MANIFEST"), format!("commit {commit}\n")).unwrap();
        rel
    }

    #[test_id(tq2ywom)]
    #[test]
    fn sp_io4b8m_the_guard_run_from_a_release_at_the_tip_passes_beside_a_lagging_checkout() {
        let (d, shas) = repo_with_commits(4);
        testkit::git(d.path(), &["checkout", "-q", "--detach", &shas[0]]);
        let rel = release_dir_at(&shas[3]);
        let exe = rel.path().join("bin/units-install");
        let repo = d.path().to_str().unwrap();
        assert_eq!(
            landref_currency(repo, Some(&exe), false, || Some("main".into())),
            Ok(())
        );
        assert!(
            landref_currency(repo, None, false, || Some("main".into())).is_err(),
            "the same checkout, run as a checkout, is behind"
        );
    }

    #[test_id(tfp0gls)]
    #[test]
    fn sp_io4b8m_the_guard_run_from_an_old_release_refuses() {
        let (d, shas) = repo_with_commits(4);
        let rel = release_dir_at(&shas[1]);
        let exe = rel.path().join("bin/units-install");
        let err = landref_currency(d.path().to_str().unwrap(), Some(&exe), false, || {
            Some("main".into())
        })
        .unwrap_err();
        assert!(err.contains("2 commit(s) behind main"), "{err}");
    }

    #[test_id(t4an3hi)]
    #[test]
    fn sp_io4b8m_a_release_with_no_resolvable_landref_is_refused() {
        let (d, shas) = repo_with_commits(1);
        let rel = release_dir_at(&shas[0]);
        let exe = rel.path().join("bin/units-install");
        assert!(landref_currency(d.path().to_str().unwrap(), Some(&exe), false, || None).is_err());
    }

    #[test_id(tu1jj6p)]
    #[test]
    fn sp_io4b8m_a_release_at_the_landref_tip_passes_though_the_checkout_head_lags() {
        let (d, shas) = repo_with_commits(4);
        testkit::git(d.path(), &["checkout", "-q", "--detach", &shas[0]]);
        let rel = testkit::TempDir::new("rel");
        std::fs::write(
            rel.path().join("MANIFEST"),
            format!("commit {}\nbuilt x\n", shas[3]),
        )
        .unwrap();
        let commit = release_commit(rel.path()).expect("manifest records a commit");
        assert_eq!(
            release_currency(&git_in(d.path()), &commit, "main", false),
            Ok(())
        );
    }

    #[test_id(tg839rv)]
    #[test]
    fn sp_io4b8m_a_release_older_than_the_landref_is_refused() {
        let (d, shas) = repo_with_commits(4);
        let err = release_currency(&git_in(d.path()), &shas[1], "main", false).unwrap_err();
        assert!(err.contains("2 commit(s) behind main"), "{err}");
    }

    #[test_id(t6ib9z9)]
    #[test]
    fn sp_io4b8m_a_release_commit_the_repository_does_not_know_is_refused() {
        let (d, _) = repo_with_commits(1);
        assert!(release_currency(&git_in(d.path()), &"0".repeat(40), "main", false).is_err());
    }

    #[test_id(trj99ep)]
    #[test]
    fn sp_0g8vmz_an_unmeasurable_release_is_admitted_on_a_fresh_install_only() {
        assert_eq!(release_verdict(None, "abc", "main", true), Ok(()));
        assert!(release_verdict(None, "abc", "main", false).is_err());
    }

    #[test_id(todoq9x)]
    #[test]
    fn sp_0g8vmz_a_release_behind_the_limit_is_refused_even_on_a_fresh_install() {
        assert!(release_verdict(Some(3), "abc", "main", true).is_err());
        assert_eq!(release_verdict(Some(0), "abc", "main", true), Ok(()));
    }

    #[test_id(tlp0wv5)]
    #[test]
    fn sp_0g8vmz_a_release_the_repository_never_held_passes_the_guard_on_a_fresh_install_only() {
        let (d, _) = repo_with_commits(2);
        let rel = release_dir_at(&"0".repeat(40));
        let exe = rel.path().join("bin/units-install");
        let repo = d.path().to_str().unwrap();
        assert_eq!(
            landref_currency(repo, Some(&exe), true, || Some("main".into())),
            Ok(())
        );
        assert!(landref_currency(repo, Some(&exe), false, || Some("main".into())).is_err());
    }

    #[test_id(tplz4e0)]
    #[test]
    fn sp_0g8vmz_a_unit_dir_holding_no_spira_unit_is_a_fresh_install() {
        let t = testkit::TempDir::new("units");
        assert!(no_spira_units_installed(t.path()));
        assert!(no_spira_units_installed(&t.path().join("absent")));
        std::fs::write(t.path().join("other.service"), "").unwrap();
        assert!(no_spira_units_installed(t.path()));
        std::fs::write(t.path().join("spira-runtime-x.service"), "").unwrap();
        assert!(!no_spira_units_installed(t.path()));
    }

    fn currency_of_a_release(manifest_tail: &str, home: &str) -> Result<Option<String>, String> {
        currency_with(manifest_tail, home, true, false)
    }

    fn currency_with(
        manifest_tail: &str,
        home: &str,
        ships_release: bool,
        known: bool,
    ) -> Result<Option<String>, String> {
        let (d, shas) = repo_with_commits(if known { 3 } else { 1 });
        let unknown = if known {
            shas[0].clone()
        } else {
            "0".repeat(40)
        };
        let rel = release_dir_at(&format!("{unknown}\n{manifest_tail}"));
        let units = testkit::TempDir::new("units");
        std::fs::write(units.path().join("spira-runtime-x.service"), "").unwrap();
        let host = HostValues {
            repo: d.path().to_str().unwrap().into(),
            ..Default::default()
        };
        let env = [("SPIRA_HOME_REPO".to_string(), home.to_string())].into();
        let registry = spira_config::repos::Registry::new(None, &env, d.path());
        currency(
            &host,
            Some(&rel.path().join("bin/units-install")),
            units.path(),
            &registry,
            ships_release,
        )
    }

    #[test_id(tjrw9r4)]
    #[test]
    fn a_release_is_not_measured_against_a_home_repository_that_ships_no_release() {
        for tail in ["repo spira\n", ""] {
            for known in [false, true] {
                let line = currency_with(tail, "spira", false, known)
                    .expect("admitted")
                    .expect("says why");
                assert!(
                    line.contains("not measured") && !line.contains('\n'),
                    "{line}"
                );
            }
        }
    }

    #[test_id(tz7weuv)]
    #[test]
    fn a_release_built_from_another_repository_is_admitted_and_the_line_names_both() {
        let line = currency_of_a_release("repo spira\n", "product")
            .expect("admitted")
            .expect("says why");
        assert!(
            line.contains("spira") && line.contains("product") && !line.contains('\n'),
            "{line}"
        );
    }

    #[test_id(t1qwy2q)]
    #[test]
    fn a_release_of_the_home_repository_or_naming_none_is_still_judged() {
        for tail in ["repo spira\n", ""] {
            let err = currency_of_a_release(tail, "spira").unwrap_err();
            assert!(err.contains("is not known to the repository"), "{err}");
        }
        assert!(currency_of_a_release("", "product").is_err());
    }

    #[test_id(trc5dso)]
    #[test]
    fn sp_io4b8m_a_directory_without_a_manifest_commit_is_not_a_release() {
        let t = testkit::TempDir::new("norel");
        assert_eq!(release_commit(t.path()), None);
    }

    #[test_id(txao39y)]
    #[test]
    fn sp_li4zys_a_live_dwarf_the_scheduler_started_refuses_the_install() {
        let s = FakeSystemctl::default();
        let own = "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service";
        s.set(
            own,
            FakeUnit {
                active: true,
                ..Default::default()
            },
        );
        s.set(
            "spira-run-landing_2dstart-landing.service",
            FakeUnit {
                active: true,
                ..Default::default()
            },
        );
        assert_eq!(
            live_dwarves(&s, "prod"),
            vec![own.to_string()],
            "the scheduler-named dwarf is live; the landing pass is not a dwarf"
        );
    }

    fn landref_repo() -> (testkit::TempDir, Vec<String>) {
        let (d, shas) = repo_with_commits(3);
        testkit::git(d.path(), &["branch", "land"]);
        (d, shas)
    }

    // covers: UC-instance-lifecycle-19
    #[test_id(ttxizt5)]
    #[test]
    fn a_checkout_on_the_wrong_branch_or_behind_the_landref_is_refused_and_a_release_or_tag_install_is_not_judged(
    ) {
        let (d, shas) = landref_repo();
        let repo = d.path().to_str().unwrap();
        let err = landref_currency(repo, None, false, || Some("land".into())).unwrap_err();
        assert!(
            err.contains("branch main")
                && err.contains("land")
                && err.contains("SPIRA_INSTALL_FORCE"),
            "{err}"
        );

        testkit::git(d.path(), &["checkout", "-q", "land"]);
        testkit::git(d.path(), &["commit", "-q", "--allow-empty", "-m", "ahead"]);
        testkit::git(d.path(), &["checkout", "-q", "-B", "main", &shas[0]]);
        testkit::git(d.path(), &["branch", "-f", "land", "main"]);
        testkit::git(d.path(), &["update-ref", "refs/remotes/up/main", &shas[2]]);
        let behind = landref_currency(repo, None, false, || Some("up/main".into())).unwrap_err();
        assert!(
            behind.contains("2 commit(s) behind") && behind.contains("SPIRA_INSTALL_FORCE"),
            "{behind}"
        );

        testkit::git(d.path(), &["branch", "-f", "tipref", "main"]);
        assert_eq!(
            landref_currency(repo, None, false, || Some("main".into())),
            Ok(()),
            "on the landref and current: not refused"
        );

        testkit::git(d.path(), &["tag", "v1", "main"]);
        testkit::git(d.path(), &["checkout", "-q", "--detach", "v1"]);
        assert_eq!(
            landref_currency(repo, None, false, || Some(
                "tipref-that-is-not-resolvable".into()
            )),
            Ok(()),
            "an exact-tag detached HEAD is a release install"
        );

        let artifact = testkit::TempDir::new("artifact");
        assert_eq!(
            landref_currency(artifact.path().to_str().unwrap(), None, false, || None),
            Ok(()),
            "an artifact deploy has no .git to judge"
        );
    }
}
