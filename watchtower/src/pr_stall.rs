//! `--pr-stall-check` — PR-mode stall detector: a certified pr-mode bead older than the stall
//! window is escalated.

use crate::incident::{self, Finding};
use crate::lc;
use crate::log::log;
use crate::seams;
use spira_store::lc_call::LcClient;
use std::path::Path;

pub struct Cfg {
    pub stall_secs: i64,
}

impl Cfg {
    /// The check's config from the configured stall threshold in minutes.
    pub fn from_mins(stall_mins: i64) -> Cfg {
        Cfg {
            stall_secs: stall_mins * 60,
        }
    }
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg::from_mins(60)
    }
}

/// Beads CERTIFIED for longer than `stall_secs` in a pr-mode repo:
/// the landing pass never opened their pull request. Pure over its inputs.
pub fn unopened(
    certified: &[lc::BeadRow],
    repo_of: &dyn Fn(&str) -> Option<String>,
    is_pr: &dyn Fn(&str) -> bool,
    now: i64,
    stall_secs: i64,
) -> Vec<(String, String, i64)> {
    certified
        .iter()
        .filter_map(|b| {
            let age = now - b.since?;
            if age < stall_secs {
                return None;
            }
            let repo = repo_of(&b.id)?;
            is_pr(&repo).then(|| (b.id.clone(), repo, age))
        })
        .collect()
}

/// What one pass positively read, which is all that can end an alarm it raised.
#[derive(Debug, Default)]
pub struct Seen {
    /// The unopened references standing; `None` when the store did not answer.
    unopened: Option<Vec<String>>,
}

impl Seen {
    /// Whether the condition behind `reference`, one of this check's, has ended.
    pub fn ended(&self, reference: &str) -> bool {
        reference.starts_with("incident:pr-stall-unopened:")
            && self
                .unopened
                .as_ref()
                .is_some_and(|u| !u.iter().any(|s| s == reference))
    }
}

fn escalate_unopened(
    reg: &spira_config::repos::Registry,
    now: i64,
    act: &Acting,
    raise: &mut dyn FnMut(&Finding),
) -> Option<Vec<String>> {
    let Acting {
        lc,
        cfg,
        db,
        home_repo,
    } = *act;
    let certified = lc::beads_in_on(lc, "CERTIFIED")?;
    let mut standing = Vec::new();
    let repo_of = |id: &str| {
        let refname = format!("refs/heads/spira/{id}");
        reg.all().into_iter().find(|n| {
            reg.root(n)
                .map(|r| crate::git::ref_exists(Some(&r), &refname))
                .unwrap_or(false)
        })
    };
    let is_pr = |repo: &str| reg.land(repo) == "pr";
    for (id, repo, age) in unopened(
        &certified,
        &repo_of,
        &is_pr,
        now,
        (30 * 60).min(cfg.stall_secs),
    ) {
        let body = format!(
            "PR stall: bead {id} in pr-mode repo {repo} has been CERTIFIED for {} minutes and no pull request is open.\n\nThe landing pass opens it; check that its walk is not held (SPIRA_BATCHER_FORGE_ENABLE) and that the branch exists in the repository checkout.\n",
            age / 60
        );
        let f = Finding::new(
            db,
            home_repo,
            &format!("PR STALL: {id} in {repo} is certified with no pull request"),
            &body,
        )
        .priority(1)
        .reference(format!("incident:pr-stall-unopened:{repo}:{id}"))
        .cause("pr-stall-unopened");
        standing.extend(f.reference.clone());
        raise(&f);
        log(&format!("watchtower: pr-stall-check: {id} in {repo} certified {age}s with no pull request — escalated"));
    }
    Some(standing)
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let Some(lc) = lc::client() else {
        log("watchtower: pr-stall-check skipped — spira-lc is unreachable");
        return;
    };
    let registry = match seams::registry() {
        Ok(r) => r,
        Err(e) => {
            log(&format!("watchtower: pr-stall-check skipped — {e}"));
            return;
        }
    };
    let seen = pass(
        &registry,
        now,
        &Acting {
            lc: &lc,
            cfg,
            db,
            home_repo,
        },
        &mut |f| {
            incident::alarm(f);
        },
    );
    incident::clear_ended(run_dir, |r| seen.ended(r));
}

/// The store, config and filing identity one check pass acts with.
struct Acting<'a> {
    lc: &'a LcClient,
    cfg: &'a Cfg,
    db: &'a str,
    home_repo: &'a str,
}

/// One check pass over `reg`: certified-but-unopened escalations. Nothing is filed when the store
/// cannot answer.
fn pass(
    reg: &spira_config::repos::Registry,
    now: i64,
    act: &Acting,
    raise: &mut dyn FnMut(&Finding),
) -> Seen {
    let seen = Seen {
        unopened: escalate_unopened(reg, now, act, raise),
    };
    match &seen.unopened {
        None => log("watchtower: pr-stall-check skipped — spira-lc is unreachable"),
        Some(u) if !u.is_empty() => log("watchtower: pr-stall-check complete"),
        Some(_) => {}
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tuzt8ww)]
    #[test]
    fn a_certified_bead_with_no_pull_request_is_a_stall_only_in_a_pr_repo() {
        let row = |id: &str, since| lc::BeadRow {
            id: id.into(),
            tip: "t".into(),
            since: Some(since),
        };
        let certified = [row("sp-old", 0), row("sp-new", 3000), row("sp-q", 0)];
        let repo_of = |id: &str| Some(if id == "sp-q" { "qrepo" } else { "prrepo" }.to_string());
        let is_pr = |r: &str| r == "prrepo";
        let got = unopened(&certified, &repo_of, &is_pr, 3600, 1800);
        assert_eq!(
            got,
            vec![("sp-old".to_string(), "prrepo".to_string(), 3600)]
        );
    }

    use crate::lc::scripted::scripted_by;

    /// A pr-mode repo `testrepo` whose checkout carries the branches `spira/<id>` for `ids`, as a registry.
    fn world(d: &std::path::Path, ids: &[&str]) -> spira_config::repos::Registry {
        let repo = d.join("testrepo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{args:?}"
            )
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ]);
        for id in ids {
            git(&["branch", &format!("spira/{id}")]);
        }
        let map = format!("testrepo|{}|pr|origin/main||\n", repo.display());
        spira_config::repos::Registry::new(Some(&map), &Default::default(), d)
    }

    fn passed(reg: &spira_config::repos::Registry, lc: &LcClient, cfg: &Cfg) -> Vec<Finding> {
        let mut raised = Vec::new();
        pass(
            reg,
            10_000,
            &Acting {
                lc,
                cfg,
                db: "db",
                home_repo: "spira",
            },
            &mut |f| raised.push(f.clone()),
        );
        raised
    }

    #[test_id(tv5na49)]
    #[test]
    fn the_configured_stall_minutes_are_what_decides_a_stall() {
        let d = testkit::TempDir::new("wt-prs-mins");
        let reg = world(d.path(), &["sp-stale"]);
        let certified = r#"[{"bead_id":"sp-stale","tip":"t","since":8800}]"#;
        let (_, lc) = scripted_by(&[("list --state CERTIFIED", 0, certified)]);
        assert_eq!(Cfg::from_mins(20).stall_secs, 1200);
        assert_eq!(
            passed(&reg, &lc, &Cfg::from_mins(20)).len(),
            1,
            "20 minutes old against a 20 minute threshold"
        );
        assert!(
            passed(&reg, &lc, &Cfg::from_mins(21)).is_empty(),
            "and not against 21: the threshold is the configured one"
        );
    }

    // Spawns git through `world`: a certified bead is judged only if a checkout carries its branch.
    #[test_id(tebyhk9)]
    #[test]
    fn a_pass_that_cannot_read_the_certified_rows_files_nothing_and_ends_no_alarm() {
        let d = testkit::TempDir::new("wt-prs-nocert");
        let reg = world(d.path(), &["sp-stale"]);
        let (t, lc) = scripted_by(&[("list --state CERTIFIED", 2, "cannot tell")]);
        let mut raised = Vec::new();
        let seen = pass(
            &reg,
            10_000,
            &Acting {
                lc: &lc,
                cfg: &Cfg::default(),
                db: "db",
                home_repo: "spira",
            },
            &mut |f| raised.push(f.clone()),
        );
        assert!(
            !seen.ended("incident:pr-stall-unopened:testrepo:sp-stale"),
            "unopened is unknown, so no alarm ends"
        );
        assert!(raised.is_empty(), "{raised:?}");
        assert!(
            t.seen.lock().unwrap().iter().all(|a| a[0] == "list"),
            "no event was sent"
        );
    }

    #[test_id(t1e6nnc)]
    #[test]
    fn a_pass_with_no_stall_logs_nothing_and_one_with_a_stall_says_it_completed() {
        let d = testkit::TempDir::new("wt-prs-lines");
        let reg = world(d.path(), &["sp-stale"]);
        let (_, quiet) = scripted_by(&[("list --state CERTIFIED", 0, "[]")]);
        crate::log::capture::start();
        assert!(passed(&reg, &quiet, &Cfg::default()).is_empty());
        assert_eq!(crate::log::capture::take(), Vec::<String>::new());
        let certified = r#"[{"bead_id":"sp-stale","tip":"t","since":1}]"#;
        let (_, stale) = scripted_by(&[("list --state CERTIFIED", 0, certified)]);
        let raised = passed(&reg, &stale, &Cfg::default());
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(
            raised[0].reference.as_deref(),
            Some("incident:pr-stall-unopened:testrepo:sp-stale")
        );
        let said = crate::log::capture::take();
        assert_eq!(
            said.last().map(String::as_str),
            Some("watchtower: pr-stall-check complete"),
            "{said:?}"
        );
    }

    #[test_id(t7whl3c)]
    #[test]
    fn a_pr_alarm_ends_only_when_the_pass_read_that_it_did() {
        const UNOPENED: &str = "incident:pr-stall-unopened:r:sp-a";
        assert!(!Seen::default().ended(UNOPENED));
        assert!(Seen {
            unopened: Some(vec![])
        }
        .ended(UNOPENED));
        assert!(!Seen {
            unopened: Some(vec![UNOPENED.into()])
        }
        .ended(UNOPENED));
        assert!(
            !Seen {
                unopened: Some(vec![])
            }
            .ended("incident:release-skew"),
            "another check's alarm is not this one's to end"
        );
    }
}
