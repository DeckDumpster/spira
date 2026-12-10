//! [`Settler`] against the host: `bd`, the lifecycle machine, `git` and the `Units` port.

use crate::decide::Scope;
use crate::ports::Bd;
use crate::real::RealBd;
use crate::settle::{Candidate, Detector, FixState, Landing, Settler};

pub struct RealSettler<'a> {
    pub bd: &'a RealBd,
    pub db: String,
    pub incident_label: String,
    pub home_repo: String,
    pub registry: spira_config::repos::Registry,
    pub release_sha: Option<String>,
    /// The unit port the detector reads; `Err` says why there is none.
    pub units: Result<Box<dyn runtime::units::Units>, String>,
    /// The fixes the last `candidates` read, by id.
    pub fixes: std::cell::RefCell<std::collections::HashMap<String, serde_json::Value>>,
}

/// What a unit's facts say of its detector: failed is firing, anything else quiet (what
/// `systemctl is-failed` exited 0 and 1 for); no facts is an error.
pub fn detector_of(
    unit: &str,
    facts: Result<runtime::units::UnitFacts, String>,
) -> Result<Detector, String> {
    match facts?.state {
        runtime::units::UnitState::Failed => Ok(Detector::Firing(format!("{unit} is failed"))),
        _ => Ok(Detector::Quiet),
    }
}

/// What a failed unit's incident reads as cleared: the unit's latest run ended in success after the
/// incident was filed. A unit merely not failed, or not run since, has not cleared.
pub fn unit_clearing(
    unit: &str,
    facts: Result<runtime::units::UnitFacts, String>,
    filed_at_ms: u64,
) -> Result<Option<String>, String> {
    use runtime::units::{Exit, UnitState};
    let f = facts?;
    Ok(match (f.exit, f.since_ms) {
        (Some(Exit::Code(0)), Some(at)) if f.state == UnitState::Inactive && at > filed_at_ms => {
            Some(format!(
                "{unit}'s latest run ended in success at {}",
                crate::run::iso_now_public((at / 1000) as i64)
            ))
        }
        _ => None,
    })
}

/// The host's unit port: the user manager over D-Bus where there is one.
pub fn host_units() -> Result<Box<dyn runtime::units::Units>, String> {
    #[cfg(target_os = "linux")]
    {
        let clock: std::sync::Arc<dyn runtime::ports::Clock> =
            std::sync::Arc::new(runtime::ports::WallClock);
        runtime::units::SystemdUnits::connect(clock)
            .map(|u| Box::new(u) as Box<dyn runtime::units::Units>)
            .map_err(|e| format!("the user manager: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("no unit manager on this platform".into())
    }
}

pub fn blocks_of(bead: &serde_json::Value) -> Vec<String> {
    let id = bead.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let mut out: Vec<String> = bead
        .get("dependencies")
        .and_then(|d| d.as_array())
        .map(|a| {
            a.iter()
                .filter(|d| {
                    d.get("dep_type")
                        .or_else(|| d.get("type"))
                        .and_then(|t| t.as_str())
                        == Some("blocks")
                })
                .filter(|d| {
                    d.get("issue_id")
                        .and_then(|i| i.as_str())
                        .is_none_or(|i| i == id)
                })
                .filter_map(|d| {
                    d.get("depends_on_id")
                        .and_then(|i| i.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out.dedup();
    out
}

/// A commit-message pattern matching `id` as a whole bead id, not a prefix of another.
pub fn id_pattern(id: &str) -> String {
    format!(
        "(^|[^A-Za-z0-9-]){}([^A-Za-z0-9.-]|$)",
        id.replace('.', "\\.")
    )
}

fn git(root: &str, args: &[&str]) -> Result<(i32, String), String> {
    let out = spira_config::bounded::bounded("git")
        .args(["-C", root])
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    ))
}

pub fn is_bead_id(s: &str) -> bool {
    s.len() > 3
        && s.starts_with("sp-")
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

impl RealSettler<'_> {
    /// The fix's repo, checkout and landing ref. A successor's bead is read on first need: only
    /// a superseded fix reaches one.
    fn where_landed(&self, fix: &str) -> Result<(String, String, String), String> {
        if !self.fixes.borrow().contains_key(fix) {
            let read = self.bd.list_ids_json(&[fix.to_string()], None)?;
            self.fixes.borrow_mut().extend(
                read.into_iter()
                    .filter_map(|b| Some((b.get("id")?.as_str()?.to_string(), b))),
            );
        }
        let bead = self
            .fixes
            .borrow()
            .get(fix)
            .cloned()
            .ok_or_else(|| format!("{fix} not found"))?;
        let repo = bead
            .get("labels")
            .and_then(|l| l.as_array())
            .and_then(|a| {
                a.iter()
                    .filter_map(|l| l.as_str())
                    .find_map(|l| l.strip_prefix("repo:"))
            })
            .unwrap_or(&self.home_repo)
            .to_string();
        let (root, base) = place(&self.registry, &repo)?;
        Ok((repo, root, base))
    }
}

/// The checkout and landing ref of `repo`.
pub fn place(registry: &spira_config::repos::Registry, repo: &str) -> Result<(String, String), String> {
    let root = registry
        .root(repo)
        .ok_or_else(|| format!("repo {repo} has no checkout"))?;
    let base = registry
        .base(repo)
        .filter(|b| !b.is_empty())
        .ok_or_else(|| format!("repo {repo} has no landing ref"))?;
    Ok((root, base))
}

/// The commit on `base` in the checkout `root` that names `fix`.
pub fn landing_on(root: &str, base: &str, fix: &str) -> Result<Landing, String> {
    let (rc, sha) = git(
        root,
        &[
            "log",
            base,
            "--format=%H",
            "-E",
            "--grep",
            &id_pattern(fix),
            "-n",
            "1",
        ],
    )?;
    if rc != 0 || sha.is_empty() {
        return Err(format!("no commit on {base} names {fix}"));
    }
    Ok(Landing { sha })
}

/// Whether the commit `landing` that landed `fix` in `repo` is in the active release: a repo other
/// than `home_repo` has no release, so its landing stands.
pub fn in_force(
    registry: &spira_config::repos::Registry,
    home_repo: &str,
    release_sha: Option<&str>,
    repo: &str,
    fix: &str,
) -> Result<Option<Landing>, String> {
    let (root, base) = place(registry, repo)?;
    let Landing { sha } = landing_on(&root, &base, fix)?;
    if repo != home_repo {
        return Ok(Some(Landing { sha }));
    }
    let release = release_sha.ok_or("the active release is not a commit sha")?;
    match git(&root, &["merge-base", "--is-ancestor", &sha, release])?.0 {
        0 => Ok(Some(Landing { sha })),
        1 => Ok(None),
        rc => Err(format!("git merge-base exited {rc}")),
    }
}

impl Settler for RealSettler<'_> {
    fn candidates(&self) -> Result<Vec<Candidate>, String> {
        let open: Vec<_> = self
            .bd
            .list_beads(Scope::Unfinished, Some(&self.incident_label), None, None)?
            .into_iter()
            .filter(|(r, _)| r.status == crate::decide::BeadStatus::Open)
            .map(|(r, bead)| Candidate {
                fixes: blocks_of(&bead),
                filed_at: bead
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .and_then(crate::run::parse_iso8601)
                    .map(|t| t as u64),
                id: r.id,
                external_ref: r.external_ref,
                labels: r.labels,
            })
            .collect();
        let mut all: Vec<String> = open.iter().flat_map(|c| c.fixes.clone()).collect();
        all.sort();
        all.dedup();
        let read = self.bd.list_ids_json(&all, None)?;
        *self.fixes.borrow_mut() = read
            .into_iter()
            .filter_map(|b| Some((b.get("id")?.as_str()?.to_string(), b)))
            .collect();
        Ok(open)
    }

    fn fix_state(&self, fix: &str) -> Result<FixState, String> {
        match spira_store::lc_state::row(fix)? {
            Some(r) if matches!(r.state.as_str(), "LANDED" | "DONE") => Ok(FixState::Landed),
            Some(r) if r.state == "SUPERSEDED" => match r.reason.filter(|b| is_bead_id(b)) {
                Some(by) => Ok(FixState::Superseded { by }),
                None => Err("superseded with no successor recorded".into()),
            },
            Some(r) => Ok(FixState::Unlanded(r.state)),
            None => Err("no lifecycle row".into()),
        }
    }

    fn landing_on_base(&self, fix: &str) -> Result<Landing, String> {
        let (_, root, base) = self.where_landed(fix)?;
        landing_on(&root, &base, fix)
    }

    fn landing_in_force(&self, fix: &str) -> Result<Option<Landing>, String> {
        let (repo, ..) = self.where_landed(fix)?;
        in_force(
            &self.registry,
            &self.home_repo,
            self.release_sha.as_deref(),
            &repo,
            fix,
        )
    }

    fn detect(&self, c: &Candidate) -> Result<Detector, String> {
        detect_in(&self.units, c.external_ref.as_deref())
    }

    fn clearing(&self, c: &Candidate) -> Result<Option<String>, String> {
        clearing_in(&self.units, &c.labels, c.external_ref.as_deref(), c.filed_at)
    }

    fn close(&self, id: &str, evidence: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close(id, evidence, "incident", None)
    }

    fn close_cleared(&self, id: &str, evidence: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close_cleared(id, evidence, "incident")
            .map_err(|e| e.to_string())
    }

    fn persist(&self, id: &str, label: &str, note: &str) -> Result<(), String> {
        if !self.bd.note(&self.db, id, note) {
            return Err("bd note failed".into());
        }
        if !self.bd.label_add(&self.db, id, label) {
            return Err("bd label add failed".into());
        }
        Ok(())
    }

    fn now_iso(&self) -> String {
        crate::run::iso_now_public(spira_config::vtime::now_epoch() as i64)
    }
    fn fired_label(&self, fixes: &[String]) -> String {
        crate::settle::fired_label(fixes)
    }
}

/// The detector of the incident whose reference is `external_ref`, read through `units`.
pub fn detect_in(
    units: &Result<Box<dyn runtime::units::Units>, String>,
    external_ref: Option<&str>,
) -> Result<Detector, String> {
    let Some(unit) = external_ref.and_then(|r| r.strip_prefix("incident:")) else {
        return Ok(Detector::NoProbe);
    };
    if ![".service", ".timer", ".socket", ".scope"]
        .iter()
        .any(|s| unit.ends_with(s))
    {
        return Ok(Detector::NoProbe);
    }
    let units = units.as_ref().map_err(|e| format!("units: {e}"))?;
    detector_of(
        unit,
        units
            .facts(&runtime::units::UnitHandle::named(unit))
            .map_err(|e| format!("units: {e}")),
    )
}

/// The reading that ended the condition of an incident filed with a unit detector, read through
/// `units`; `Ok(None)` when it holds or the incident declares no such detector.
pub fn clearing_in(
    units: &Result<Box<dyn runtime::units::Units>, String>,
    labels: &[String],
    external_ref: Option<&str>,
    filed_at: Option<u64>,
) -> Result<Option<String>, String> {
    if spira_store::incident::Clear::of_labels(labels) != crate::clear::by(crate::clear::UNIT_DETECTOR) {
        return Ok(None);
    }
    let unit = external_ref
        .and_then(|r| r.strip_prefix("incident:"))
        .ok_or("no unit in the reference")?;
    let filed = filed_at.ok_or("the filing time is unread")?;
    let units = units.as_ref().map_err(|e| format!("units: {e}"))?;
    unit_clearing(
        unit,
        units
            .facts(&runtime::units::UnitHandle::named(unit))
            .map_err(|e| format!("units: {e}")),
        filed * 1000,
    )
}

/// The 40-hex directory name of `$SPIRA_RELEASE`, when it is one.
pub fn release_sha_of(release: &str) -> Option<String> {
    let given = std::path::Path::new(release.trim_end_matches('/'));
    let resolved = std::fs::canonicalize(given).unwrap_or_else(|_| given.to_path_buf());
    let name = resolved.file_name()?.to_str()?;
    (name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit())).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sp-ipwlic: the detector reads the unit's state through the port: failed fires, every
    /// other state (absent included) is quiet, and no facts is an error, never quiet.
    #[test_id(tv0z4d8)]
    #[test]
    fn the_detector_reads_failed_from_the_unit_port() {
        use runtime::units::{UnitFacts, UnitState};
        let at = |state| {
            Ok(UnitFacts {
                state,
                ..UnitFacts::absent()
            })
        };
        assert!(
            matches!(detector_of("u.service", at(UnitState::Failed)), Ok(Detector::Firing(m)) if m == "u.service is failed")
        );
        for quiet in [
            UnitState::Active,
            UnitState::Inactive,
            UnitState::Absent,
            UnitState::Activating,
        ] {
            assert!(matches!(
                detector_of("u.service", at(quiet)),
                Ok(Detector::Quiet)
            ));
        }
        assert!(detector_of("u.service", Err("bus down".into())).is_err());
    }

    #[test_id(td1mss9)]
    #[test]
    fn a_failed_unit_clears_on_a_successful_run_since_the_filing_and_not_on_being_merely_not_failed(
    ) {
        use runtime::units::{Exit, UnitFacts, UnitState};
        let filed = 1_000_000;
        let facts = |state, exit, since_ms| {
            Ok(UnitFacts {
                state,
                exit,
                since_ms,
                ..UnitFacts::absent()
            })
        };
        assert!(
            matches!(
                detector_of(
                    "u.service",
                    facts(UnitState::Inactive, Some(Exit::Code(1)), Some(filed - 5))
                ),
                Ok(Detector::Quiet)
            ),
            "the settle detector reads it quiet"
        );
        assert_eq!(
            unit_clearing(
                "u.service",
                facts(UnitState::Inactive, Some(Exit::Code(1)), Some(filed - 5)),
                filed
            ),
            Ok(None),
            "inactive with no run since the filing"
        );
        assert_eq!(
            unit_clearing(
                "u.service",
                facts(UnitState::Inactive, Some(Exit::Code(0)), Some(filed - 5)),
                filed
            ),
            Ok(None),
            "a success from before the filing"
        );
        assert_eq!(
            unit_clearing(
                "u.service",
                facts(UnitState::Failed, Some(Exit::Code(0)), Some(filed + 5)),
                filed
            ),
            Ok(None)
        );
        assert_eq!(
            unit_clearing(
                "u.service",
                facts(UnitState::Active, Some(Exit::Code(0)), Some(filed + 5)),
                filed
            ),
            Ok(None),
            "a restarted unit still running has not ended a run"
        );
        assert_eq!(
            unit_clearing(
                "u.service",
                facts(UnitState::Inactive, Some(Exit::Code(1)), Some(filed + 5)),
                filed
            ),
            Ok(None),
            "a later run that failed"
        );
        let cleared = unit_clearing(
            "u.service",
            facts(
                UnitState::Inactive,
                Some(Exit::Code(0)),
                Some(filed + 5_000),
            ),
            filed,
        )
        .unwrap()
        .unwrap();
        assert!(
            cleared.starts_with("u.service's latest run ended in success at "),
            "{cleared}"
        );
        assert!(
            unit_clearing("u.service", Err("bus down".into()), filed).is_err(),
            "no facts is no clear"
        );
    }

    #[test_id(tc4wcjc)]
    #[test]
    fn a_labelled_unit_incident_is_read_through_the_unit_port_and_an_unlabelled_one_is_not() {
        use runtime::units::{Exit, ScriptedUnits, UnitFacts, UnitState};
        let units = std::sync::Arc::new(ScriptedUnits::new(std::sync::Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        units.install(
            "u.service",
            UnitFacts {
                state: UnitState::Inactive,
                main_pid: None,
                exit: Some(Exit::Code(0)),
                since_ms: Some(9_000),
            },
        );
        struct Shared(std::sync::Arc<ScriptedUnits>);
        impl runtime::units::Units for Shared {
            fn start(
                &self,
                s: &runtime::units::UnitSpec,
            ) -> runtime::Result<runtime::units::UnitHandle> {
                self.0.start(s)
            }
            fn stop(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
                self.0.stop(h)
            }
            fn restart(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
                self.0.restart(h)
            }
            fn facts(&self, h: &runtime::units::UnitHandle) -> runtime::Result<UnitFacts> {
                self.0.facts(h)
            }
        }
        let bd = RealBd { lc: None };
        let s = RealSettler {
            units: Ok(Box::new(Shared(units))),
            ..settler(&bd)
        };
        let labelled = |label: String| Candidate {
            id: "sp-i".into(),
            external_ref: Some("incident:u.service".into()),
            labels: vec!["incident".into(), label],
            fixes: vec![],
            filed_at: Some(5),
        };
        let unit = spira_store::incident::Clear::By(crate::intake::UNIT_DETECTOR.into());
        assert!(s
            .clearing(&labelled(unit.label()))
            .unwrap()
            .is_some_and(|r| r.contains("u.service")));
        assert_eq!(
            s.clearing(&labelled(spira_store::incident::Clear::NoClear.label())),
            Ok(None)
        );
        let filed_after = Candidate {
            filed_at: Some(10),
            ..labelled(unit.label())
        };
        assert_eq!(
            s.clearing(&filed_after),
            Ok(None),
            "the run ended before the filing"
        );
    }

    fn settler<'a>(bd: &'a RealBd) -> RealSettler<'a> {
        RealSettler {
            bd,
            db: String::new(),
            incident_label: "incident".into(),
            home_repo: "home".into(),
            registry: spira_config::repos::Registry::from_env(
                Default::default(),
                std::path::Path::new("nonexistent"),
            ),
            release_sha: None,
            units: Err("none".into()),
            fixes: Default::default(),
        }
    }

    /// sp-7crdc8: a settle tick reads the lifecycle, the open incidents by id, then every
    /// fix by id, all through the door and none by a spawned `bdq`.
    #[test_id(tzhawhp)]
    #[test]
    fn a_settle_tick_reads_incidents_and_their_fixes_in_three_door_requests() {
        use serde_json::json;
        let live = |id: &str, st: &str| json!({"bead_id": id, "state": st});
        let inc = |id: &str, fix: &str| json!({"id": id, "labels": ["incident"], "dependencies": [{"issue_id": id, "depends_on_id": fix, "type": "blocks"}]});
        let rows = vec![
            inc("sp-i1", "sp-f1"),
            inc("sp-i2", "sp-f1"),
            json!({"id": "sp-f1", "labels": ["repo:other"]}),
        ];
        let fake = std::sync::Arc::new(spira_store::lc_call::fake::Content::new(rows).with_live(
            vec![
                live("sp-i1", "READY"),
                live("sp-i2", "REWORK"),
                live("sp-f1", "LANDED"),
            ],
        ));
        let bd = RealBd {
            lc: Some(spira_store::lc_call::LcClient::over(fake.clone(), true)),
        };
        let s = settler(&bd);
        let cands = s.candidates().unwrap();
        assert_eq!(
            cands.iter().map(|c| c.fixes.clone()).collect::<Vec<_>>(),
            vec![vec!["sp-f1".to_string()]; 2]
        );
        assert_eq!(
            s.landing_in_force("sp-f1").unwrap_err(),
            "repo other has no checkout",
            "the repo: label of the cached fix drives the lookup"
        );
        let seen = fake.requests();
        assert!(s
            .landing_in_force("sp-unread")
            .unwrap_err()
            .contains("not found"));
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0], ["list", "--live"]);
        for r in &seen[1..] {
            assert!(r.iter().any(|a| a == "--id"), "{r:?}");
        }
    }

    #[test_id(tkzeh78)]
    #[test]
    fn only_a_bead_id_is_followed_as_a_successor() {
        assert!(is_bead_id("sp-l9i5io") && is_bead_id("sp-ab.1"));
        for no in ["", "sp-", "duplicate of sp-x", "sp-x y", "other"] {
            assert!(!is_bead_id(no), "{no}");
        }
    }

    #[test_id(txfxw86)]
    #[test]
    fn blocks_of_keeps_only_this_beads_blocks_edges() {
        let b: serde_json::Value = serde_json::from_str(
            r#"{"id":"i","dependencies":[{"issue_id":"i","depends_on_id":"f","dep_type":"blocks"},
            {"issue_id":"i","depends_on_id":"r","dep_type":"relates-to"},{"issue_id":"x","depends_on_id":"o","dep_type":"blocks"}]}"#,
        )
        .unwrap();
        assert_eq!(blocks_of(&b), vec!["f"]);
    }

    #[test_id(twlbdbg)]
    #[test]
    fn the_id_pattern_does_not_match_a_longer_or_child_id() {
        let re = id_pattern("sp-ab.1");
        assert!(re.contains("sp-ab\\.1"));
        assert!(!re.contains("sp-ab.1"));
    }

    #[test_id(tv6zwi7)]
    #[test]
    fn release_sha_is_the_forty_hex_directory_name() {
        let sha = "9f6f7e976db26649b7e4b753de0a992b1fc2f75b";
        assert_eq!(
            release_sha_of(&format!("r/spira-releases/{sha}/")),
            Some(sha.to_string())
        );
        assert_eq!(release_sha_of("r/checkout"), None);
    }

    #[test_id(tbzjtju)]
    #[test]
    fn release_sha_follows_a_current_symlink() {
        let sha = "9f6f7e976db26649b7e4b753de0a992b1fc2f75b";
        let tmp = testkit::TempDir::new("settle-sym");
        let dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(dir.join(sha)).unwrap();
        std::os::unix::fs::symlink(dir.join(sha), dir.join("current")).unwrap();
        let got = release_sha_of(dir.join("current").to_str().unwrap());
        assert_eq!(got, Some(sha.to_string()));
    }
}
