//! `--drift-check` — untracked or modified files in the production checkout, installed units and
//! drop-ins this install's manifest does not ship, or a declared bulk disk without its per-device
//! dirty cap (`bdi-drift`). One incident per class, deduped by ref, and not fenrir-exempt: drift
//! that never clears should escalate the longer nobody has looked.

use crate::incident::{self, AlarmOutcome, Finding};
use crate::log::log;
use install::checkout_drift::{checkout, Probe};

pub fn probe_of(d: install::unit_drift::UnitDrift) -> Probe {
    match d {
        install::unit_drift::UnitDrift::Clean => Probe::Clean,
        install::unit_drift::UnitDrift::Drift(t) => Probe::Drift(t),
        install::unit_drift::UnitDrift::Unreadable => Probe::Unreadable,
    }
}

pub const UNREADABLE_LIMIT: u32 = 3;

pub fn checkout_target(repo: Option<String>, release: Option<String>) -> Option<String> {
    repo.filter(|r| !r.is_empty())
        .or_else(|| release.filter(|r| !r.is_empty()))
}

pub fn is_retired_release(target: &str) -> bool {
    let p = std::path::Path::new(target);
    p.is_dir() && !p.join(".git").exists()
}

fn bump(state: &std::path::Path, unreadable: bool) -> u32 {
    if !unreadable {
        let _ = std::fs::remove_file(state);
        return 0;
    }
    let n = std::fs::read_to_string(state)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
        + 1;
    if let Some(dir) = state.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(state, n.to_string());
    n
}

/// The files a unit-drift probe names, relative to the unit directory: a drop-in keeps its `.d`
/// directory. The trailing hint line names none.
fn unit_files(probe: &str) -> Vec<String> {
    probe
        .lines()
        .filter_map(|l| {
            l.strip_prefix("UNSHIPPED ")
                .or_else(|| l.strip_prefix("RETIRE-NOW "))
        })
        .map(|l| std::path::Path::new(l.split_once(" (").map_or(l, |(path, _)| path)))
        .filter_map(|path| {
            let dropin = path
                .parent()
                .filter(|p| p.extension().is_some_and(|e| e == "d"));
            let base = dropin
                .and_then(std::path::Path::parent)
                .or_else(|| path.parent())?;
            Some(path.strip_prefix(base).ok()?.display().to_string())
        })
        .collect()
}

/// Raises at once when `files` differs from the list last raised: clearing first makes the intake
/// take the new title. The same list is left to the intake's reminder interval. The list is kept
/// only once the raise is taken, so a failed one is tried again. A suspended cause clears
/// nothing: no raise would replace the held alarm.
fn alarm_per_list(
    run_dir: &std::path::Path,
    now: i64,
    said: &std::path::Path,
    files: &[String],
    f: &Finding,
) -> AlarmOutcome {
    let list: String = files.iter().map(|name| format!("{name}\n")).collect();
    if crate::ctrl_gate::condition_suspended("unit-drift")
        || std::fs::read_to_string(said).is_ok_and(|s| s == list)
    {
        return incident::alarm_if_due(run_dir, now, f);
    }
    if let Err(e) = incident::clear("incident:unit-drift") {
        log(&format!(
            "watchtower: unit-drift list changed but the old alarm was not cleared: {e}"
        ));
        return AlarmOutcome::Failed;
    }
    let outcome = incident::alarm_outcome(f);
    if outcome == AlarmOutcome::Noted {
        let kept = said
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(said, list));
        if let Err(e) = kept {
            log(&format!(
                "watchtower: {}: {e} — the unit-drift list will be raised again",
                said.display()
            ));
        }
    }
    outcome
}

/// The declared bulk disks and the cap each must carry, as the config holds them.
pub struct BdiCfg {
    pub capped: String,
    pub max_ratio: String,
    pub sysfs: std::path::PathBuf,
}

impl BdiCfg {
    /// The one reading both callers use; `get`'s refusal names the missing key.
    pub fn read(get: impl Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        Ok(BdiCfg {
            capped: get("SPIRA_BDI_CAPPED")?,
            max_ratio: get("SPIRA_BDI_MAX_RATIO")?,
            sysfs: get("SPIRA_BDI_SYSFS")?.into(),
        })
    }
}

/// The retired checkout already named by this process: a standing fact is said once, and
/// again only when it changes.
static RETIRED_SAID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Records `retired` as the standing fact; true when it differs from the one last named.
fn newly_retired(retired: Option<&str>) -> bool {
    let mut said = RETIRED_SAID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if said.as_deref() == retired {
        return false;
    }
    *said = retired.map(str::to_string);
    retired.is_some()
}

pub fn run(
    now: i64,
    repo: &str,
    db: &str,
    home_repo: &str,
    run_dir: &std::path::Path,
    bdi: &BdiCfg,
) {
    let units = || {
        probe_of(install::unit_drift::units_drift(
            &install::unit_drift::default_unit_dir(),
        ))
    };
    pass(now, repo, db, home_repo, run_dir, bdi, &units);
}

#[allow(clippy::too_many_arguments)]
fn pass(
    now: i64,
    repo: &str,
    db: &str,
    home_repo: &str,
    run_dir: &std::path::Path,
    bdi: &BdiCfg,
    units: &dyn Fn() -> Probe,
) {
    let classes: [(&str, &str, String); 3] = [
        (
            "checkout-drift",
            "checkout",
            format!(
                "CHECKOUT DRIFT: {repo} carries untracked or modified files git does not expect"
            ),
        ),
        ("unit-drift", "units", String::new()),
        (
            "bdi-drift",
            "bdi",
            "BDI DRIFT: a declared bulk disk is missing its per-device dirty cap".to_string(),
        ),
    ];
    let said = run_dir.join("conditions").join("unit-drift.list");
    let mut found = false;
    for (cause, what, title) in classes {
        let state = run_dir
            .join("conditions")
            .join(format!("drift-unreadable-{what}.count"));
        if what == "checkout" && !repo.is_empty() && is_retired_release(repo) {
            bump(&state, false);
            let retired = [
                format!("incident:{cause}"),
                format!("incident:drift-unreadable-{what}"),
            ];
            incident::clear_ended(run_dir, |r| retired.iter().any(|x| x == r));
            if newly_retired(Some(repo)) {
                log(&format!("watchtower: drift-check: checkout half retired — {repo} is a release directory, not a git checkout"));
            }
            continue;
        }
        if what == "checkout" {
            newly_retired(None);
        }
        let probe = match what {
            "units" => units(),
            "bdi" => install::bdi_drift::bdi_drift(&bdi.capped, &bdi.max_ratio, &bdi.sysfs),
            _ if repo.is_empty() => Probe::Unreadable,
            _ => checkout(repo),
        };
        let blind = matches!(probe, Probe::Unreadable | Probe::NoAnswer);
        let n = bump(&state, blind);
        if !blind {
            incident::clear_ended(run_dir, |r| {
                r == format!("incident:drift-unreadable-{what}")
            });
        }
        found |= !matches!(probe, Probe::Clean);
        match probe {
            Probe::Drift(out) => {
                let files = (what == "units").then(|| unit_files(&out));
                let title = match &files {
                    Some(files) => format!(
                        "UNIT DRIFT: {} installed unit file(s) this install does not ship: {}",
                        files.len(),
                        files.join(", ")
                    ),
                    None => title,
                };
                let mut f = Finding::new(db, home_repo, &title, &out)
                    .reference(format!("incident:{cause}"))
                    .cause(cause);
                f.fenrir_exempt = false;
                let outcome = match &files {
                    Some(files) => alarm_per_list(run_dir, now, &said, files, &f),
                    None => incident::alarm_if_due(run_dir, now, &f),
                };
                if outcome == AlarmOutcome::Noted {
                    log(&format!("watchtower: drift-check filed {cause} escalation"));
                }
            }
            Probe::Unreadable | Probe::NoAnswer => {
                log(&format!(
                    "watchtower: drift-check: {what} check could not run ({n} consecutive)"
                ));
                if n >= UNREADABLE_LIMIT {
                    let title = format!("DRIFT CHECK BLIND: the {what} drift check could not run {n} times in a row");
                    let body = format!("the {what} drift check exited without a verdict {n} consecutive runs; the {what} half of the drift check is not checking anything.");
                    let f = Finding::new(db, home_repo, &title, &body)
                        .reference(format!("incident:drift-unreadable-{what}"))
                        .cause(format!("drift-unreadable-{what}"));
                    if incident::alarm_if_due(run_dir, now, &f) == AlarmOutcome::Noted {
                        log(&format!(
                            "watchtower: drift-check filed {what} unreadable escalation"
                        ));
                    }
                }
            }
            Probe::Clean => {
                incident::clear_ended(run_dir, |r| r == format!("incident:{cause}"));
                if what == "units" {
                    let _ = std::fs::remove_file(&said);
                }
            }
        }
    }
    if found {
        log("watchtower: drift-check complete");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t40ifkg)]
    #[test]
    fn target_prefers_repo_then_release() {
        assert_eq!(
            checkout_target(Some("r".into()), Some("rel".into())).as_deref(),
            Some("r")
        );
        assert_eq!(
            checkout_target(None, Some("rel".into())).as_deref(),
            Some("rel")
        );
        assert_eq!(checkout_target(Some(String::new()), None), None);
    }

    #[test_id(thyte7s)]
    #[test]
    fn an_uncapped_declared_disk_files_one_bdi_drift_incident() {
        let d = testkit::TempDir::new("wt-bdi-drift");
        let disk = d.join("sysfs/8:32");
        std::fs::create_dir_all(&disk).unwrap();
        std::fs::write(disk.join("strict_limit"), "0\n").unwrap();
        std::fs::write(disk.join("max_ratio"), "100\n").unwrap();
        let sysfs = d.join("sysfs").display().to_string();
        let toml = spira_config::process::fixture_toml(
            &d,
            &[
                ("SPIRA_BDI_CAPPED", "8:32"),
                ("SPIRA_BDI_MAX_RATIO", "7"),
                ("SPIRA_BDI_SYSFS", &sysfs),
            ],
        );
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let user = d.join("home");
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
            ("HOME", user.to_str()),
        ]);
        incident::recorder::start();
        spira_config::process::with_fresh(|| {
            let cfg = BdiCfg::read(spira_config::process::cfg).unwrap();
            run(1000, "", "db", "spira", &d.join("run"), &cfg);
        })
        .unwrap();
        let raised: Vec<Finding> = incident::recorder::calls()
            .into_iter()
            .filter_map(|c| match c {
                incident::recorder::Call::Raised(f) => Some(f),
                incident::recorder::Call::Cleared(_) => None,
            })
            .collect();
        let refs: Vec<_> = raised
            .iter()
            .map(|f| (f.reference.as_deref(), f.title.as_str()))
            .collect();
        assert_eq!(
            refs,
            [(
                Some("incident:bdi-drift"),
                "BDI DRIFT: a declared bulk disk is missing its per-device dirty cap"
            )]
        );
        assert!(
            raised[0]
                .body
                .contains("UNCAPPED 8:32 (bdi 8:32: strict_limit=0 max_ratio=100, want 1 and 7)"),
            "{}",
            raised[0].body
        );
    }

    fn no_disks() -> BdiCfg {
        BdiCfg {
            capped: String::new(),
            max_ratio: "5".into(),
            sysfs: "unread".into(),
        }
    }

    use install::unit_drift::units_drift_with;
    use std::collections::BTreeSet;

    fn shipped() -> Result<BTreeSet<String>, String> {
        Ok(["spira-runtime-prod.service", "spira-dolt.timer"]
            .map(String::from)
            .into())
    }

    fn fixture(files: &[&str]) -> testkit::TempDir {
        let d = testkit::TempDir::new("unit-drift");
        for f in files {
            let p = d.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        d
    }

    fn probe(
        d: &testkit::TempDir,
        shipped: Result<BTreeSet<String>, String>,
        local: &str,
    ) -> Probe {
        probe_of(units_drift_with(d.path(), shipped, local, "", &|b| {
            b == "sp-gone"
        }))
    }

    #[test_id(tqhu0dw)]
    #[test]
    fn a_shipped_unit_and_a_known_dropin_are_clean() {
        let d = fixture(&[
            "spira-runtime-prod.service",
            "spira-dolt.timer",
            "spira-runtime-prod.service.d/cadence.conf",
        ]);
        assert!(matches!(probe(&d, shipped(), ""), Probe::Clean));
    }

    #[test_id(tkzxe5d)]
    #[test]
    fn an_unshipped_unit_is_drift_naming_it() {
        let d = fixture(&["spira-dolt.timer", "foo.service"]);
        let want = format!(
            "UNSHIPPED {}/foo.service (unit file this install does not ship)\ndrift: to accept a file, declare it as a [[unit]] (path, reason, and bead or permanent = true) in the local-units manifest\n",
            d.path().display()
        );
        assert!(matches!(probe(&d, shipped(), ""), Probe::Drift(t) if t == want));
    }

    #[test_id(twm5rw3)]
    #[test]
    fn a_declared_local_unit_is_clean_until_its_bead_lands() {
        let d = fixture(&["foo.service", "bar.service"]);
        let local = "[[unit]]\npath = \"foo.service\"\npermanent = true\n[[unit]]\npath = \"bar.service\"\nbead = \"sp-open\"\n";
        assert!(matches!(probe(&d, shipped(), local), Probe::Clean));
        let landed = "[[unit]]\npath = \"foo.service\"\nbead = \"sp-gone\"\n";
        let d = fixture(&["foo.service"]);
        match probe(&d, shipped(), landed) {
            Probe::Drift(t) => assert!(t.starts_with(&format!("RETIRE-NOW {}/foo.service (declared local override; retiring bead sp-gone has landed)", d.path().display()))),
            _ => panic!("expected drift"),
        }
    }

    #[test_id(tbninzy)]
    #[test]
    fn an_unknown_dropin_is_drift() {
        let d = fixture(&[
            "spira-dolt.timer",
            "spira-dolt.timer.d/refuse-manual-stop.conf",
        ]);
        let want_line = format!("UNSHIPPED {}/spira-dolt.timer.d/refuse-manual-stop.conf (drop-in no repo mechanism installs)", d.path().display());
        assert!(
            matches!(probe(&d, shipped(), ""), Probe::Drift(t) if t.lines().next() == Some(want_line.as_str()))
        );
    }

    #[test_id(t8t3h3d)]
    #[test]
    fn an_unreadable_manifest_is_unreadable_never_clean() {
        let d = fixture(&["foo.service"]);
        assert!(matches!(
            probe(&d, Err("no manifest".into()), ""),
            Probe::Unreadable
        ));
        assert!(matches!(
            probe(&d, Ok(BTreeSet::new()), ""),
            Probe::Unreadable
        ));
    }

    #[test_id(tfg55hk)]
    #[test]
    fn a_declaration_without_a_bead_is_named_and_trailing_comments_are_ignored() {
        let d = fixture(&["foo.service", "ok.service"]);
        let local = "[[unit]]\n  path = \"foo.service\"  # why\n[[unit]]\npath = \"ok.service\" # x\npermanent = true # y\n";
        let want = format!(
            "UNSHIPPED {}/foo.service (declared but names no bead and is not permanent = true)",
            d.path().display()
        );
        assert!(
            matches!(probe(&d, shipped(), local), Probe::Drift(t) if t.lines().next() == Some(want.as_str()) && !t.contains("ok.service"))
        );
    }

    #[test_id(t3dzum5)]
    #[test]
    fn the_retired_checkout_half_is_said_once_however_many_passes_see_it() {
        let d = testkit::TempDir::new("wt-drift-retired");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        incident::recorder::start();
        let repo = d.join("a-release");
        std::fs::create_dir_all(&repo).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        crate::log::capture::start();
        let said = |units: &dyn Fn() -> Probe| {
            super::pass(0, &repo, "db", "spira", &d, &no_disks(), units);
            crate::log::capture::take()
        };
        let want = format!("watchtower: drift-check: checkout half retired — {repo} is a release directory, not a git checkout");
        assert_eq!(said(&|| Probe::Clean), [want]);
        assert_eq!(
            said(&|| Probe::Clean),
            Vec::<String>::new(),
            "a clean pass over an unchanged release says nothing"
        );
        assert_eq!(
            said(&|| Probe::Drift("UNSHIPPED x\n".into())),
            [
                "watchtower: drift-check filed unit-drift escalation",
                "watchtower: drift-check complete"
            ]
        );
    }

    #[test_id(t9z6wri)]
    #[test]
    fn a_probe_git_never_answered_counts_as_blind_until_the_escalation_is_filed() {
        let d = testkit::TempDir::new("wt-drift-no-answer");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        incident::recorder::start();
        let repo = d.join("a-release");
        std::fs::create_dir_all(&repo).unwrap();
        crate::log::capture::start();
        let mut said = Vec::new();
        for _ in 0..UNREADABLE_LIMIT {
            super::pass(
                0,
                repo.to_str().unwrap(),
                "db",
                "spira",
                &d,
                &no_disks(),
                &|| Probe::NoAnswer,
            );
            said.extend(crate::log::capture::take());
        }
        let want = format!(
            "watchtower: drift-check: units check could not run ({UNREADABLE_LIMIT} consecutive)"
        );
        assert!(said.contains(&want), "{said:?}");
        assert!(
            said.contains(&"watchtower: drift-check filed units unreadable escalation".to_string()),
            "{said:?}"
        );
    }

    #[test_id(t7bnugn)]
    #[test]
    fn the_unit_drift_alarm_names_its_files_and_is_raised_once_per_list() {
        use super::incident::recorder::Call;
        let d = testkit::TempDir::new("wt-drift-list");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        crate::log::capture::start();
        let two = "UNSHIPPED /u/a.service (unit file this install does not ship)\nUNSHIPPED /u/b.timer (unit file this install does not ship)\ndrift: to accept a file, declare it\n";
        let three = "UNSHIPPED /u/a.service (unit file this install does not ship)\nUNSHIPPED /u/b.timer (unit file this install does not ship)\nRETIRE-NOW /u/c.service.d/x.conf (declared local override; retiring bead sp-gone has landed)\ndrift: to accept a file, declare it\n";
        let pass = |now: i64, text: &str| {
            incident::recorder::start();
            super::pass(now, "", "db", "spira", &d, &no_disks(), &|| {
                Probe::Drift(text.to_string())
            });
            let calls: Vec<Call> = incident::recorder::calls()
                .into_iter()
                .filter(|c| match c {
                    Call::Raised(f) => f.reference.as_deref() == Some("incident:unit-drift"),
                    Call::Cleared(r) => r == "incident:unit-drift",
                })
                .collect();
            let filed = crate::log::capture::take()
                .into_iter()
                .filter(|l| l.contains("filed unit-drift"))
                .count();
            (calls, filed)
        };
        let titles = |calls: &[Call]| {
            calls
                .iter()
                .map(|c| match c {
                    Call::Raised(f) => f.title.clone(),
                    Call::Cleared(r) => format!("clear {r}"),
                })
                .collect::<Vec<_>>()
        };
        // What the intake keeps once it has taken a note.
        let held = |noted: i64| {
            std::fs::write(
                d.join("incident-alarms.tsv"),
                format!("incident:unit-drift\t{noted}\t1000\tt\n"),
            )
            .unwrap()
        };
        let two_title =
            "UNIT DRIFT: 2 installed unit file(s) this install does not ship: a.service, b.timer";

        let (calls, filed) = pass(1000, two);
        assert_eq!(titles(&calls), ["clear incident:unit-drift", two_title]);
        assert!(matches!(&calls[1], Call::Raised(f) if f.body == two));
        assert_eq!(filed, 1);
        held(1000);

        let (calls, filed) = pass(1060, two);
        assert_eq!((titles(&calls), filed), (vec![], 0));

        let reminder = 1000 + ::incident::alarm::REMINDER_S;
        let (calls, filed) = pass(reminder, two);
        assert_eq!((titles(&calls), filed), (vec![two_title.to_string()], 1));
        held(reminder);

        let (calls, filed) = pass(reminder + 60, three);
        assert_eq!(titles(&calls), ["clear incident:unit-drift", "UNIT DRIFT: 3 installed unit file(s) this install does not ship: a.service, b.timer, c.service.d/x.conf"]);
        assert_eq!(filed, 1);

        incident::recorder::start();
        super::pass(reminder + 120, "", "db", "spira", &d, &no_disks(), &|| {
            Probe::Clean
        });
        assert!(
            !d.join("conditions/unit-drift.list").exists(),
            "a clean reading forgets the list, so its return is raised"
        );
        let (calls, _) = pass(reminder + 180, three);
        assert_eq!(calls.len(), 2);
    }

    #[test_id(t2c1fky)]
    #[test]
    fn a_suspended_unit_drift_keeps_the_held_alarm_and_the_list_is_raised_once_resumed() {
        let d = testkit::TempDir::new("wt-drift-suspended");
        let ctrl = d.join("ctrl.json");
        let mut data = Default::default();
        spira_ctrl::suspend(&mut data, "unit-drift", "why", "who", "when", "by");
        spira_ctrl::write_atomic(&ctrl, &data).unwrap();
        let toml =
            spira_config::process::fixture_toml(&d, &[("SPIRA_CTRL", ctrl.to_str().unwrap())]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        incident::recorder::start();
        crate::log::capture::start();
        let pass = || {
            super::pass(1000, "", "db", "spira", &d, &no_disks(), &|| {
                Probe::Drift("UNSHIPPED /u/a.service (x)\n".into())
            })
        };
        let unit_calls = || {
            incident::recorder::raised_text()
                .matches("incident:unit-drift|")
                .count()
        };
        spira_config::process::with_fresh(|| {
            pass();
            assert_eq!(
                incident::recorder::calls(),
                [],
                "neither cleared nor raised"
            );
            assert!(!d.join("conditions/unit-drift.list").exists());
            assert!(!crate::log::capture::take()
                .iter()
                .any(|l| l.contains("filed unit-drift")));
            std::fs::remove_file(&ctrl).unwrap();
            pass();
            assert_eq!(unit_calls(), 1);
        })
        .unwrap();
    }
}
