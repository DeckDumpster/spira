//! What the sentinel's store and log checks read outside the store: the queue's branches, the lock
//! files and the throttle stamp, the repository holding each certified branch, and the alarms the
//! intake holds. Each fact is the answer to
//! one message; the reading is data and the deciding is the check's.

use std::path::{Path, PathBuf};

use deciders::sentinel_wire::{Branch, Certified, HeldSeen, QueueAsk, QueueSeen};

/// What the program reads configuration, the environment, the repository map and git through.
pub struct Env<'a> {
    pub cfg: &'a dyn Fn(&str) -> Result<String, String>,
    pub getenv: &'a dyn Fn(&str) -> Option<String>,
    pub repos: &'a dyn Repos,
    pub git: &'a dyn Git,
}

pub trait Repos {
    /// The checkout the repo map names for `name`.
    fn checkout(&self, name: &str) -> Result<String, String>;
    /// Every registered repository's name and root.
    fn roots(&self) -> Result<Vec<(String, String)>, String>;
    fn is_pr(&self, name: &str) -> Result<bool, String>;
    /// The ref `name` lands on.
    fn landref(&self, name: &str) -> Option<String>;
    /// Every registered repository whose work lands by push, with its root.
    fn push_roots(&self) -> Result<Vec<(String, String)>, String>;
}

pub trait Git {
    fn ref_exists(&self, repo: &str, refname: &str) -> bool;
    /// The sha `refname` names in `repo`.
    fn ref_sha(&self, repo: &str, refname: &str) -> Option<String>;
    fn is_ancestor(&self, repo: &str, tip: &str, onto: &str) -> bool;
    /// The bead id of each `spira/<id>` branch the checkout at `root` holds.
    fn spira_branches(&self, root: &str) -> Vec<String>;
}

/// The repo map and git as the harness has them.
pub struct Real;

impl Real {
    fn registry() -> Result<spira_config::repos::Registry, String> {
        watchtower::seams::registry()
    }
}

impl Repos for Real {
    fn checkout(&self, name: &str) -> Result<String, String> {
        watchtower::seams::mapped_checkout(&Real::registry()?, name)
    }

    fn roots(&self) -> Result<Vec<(String, String)>, String> {
        let reg = Real::registry()?;
        Ok(reg
            .all()
            .into_iter()
            .filter_map(|n| reg.root(&n).map(|r| (n, r)))
            .collect())
    }

    fn is_pr(&self, name: &str) -> Result<bool, String> {
        Ok(Real::registry()?.land(name) == "pr")
    }

    fn landref(&self, name: &str) -> Option<String> {
        spira_config::repos::landref(&Real::registry().ok()?, name)
    }

    fn push_roots(&self) -> Result<Vec<(String, String)>, String> {
        let reg = Real::registry()?;
        Ok(reg
            .all()
            .into_iter()
            .filter(|n| reg.land(n) == "push")
            .filter_map(|n| reg.root(&n).map(|r| (n, r)))
            .collect())
    }
}

impl Git for Real {
    fn ref_exists(&self, repo: &str, refname: &str) -> bool {
        watchtower::git::ref_exists(Some(repo), refname)
    }

    fn ref_sha(&self, repo: &str, refname: &str) -> Option<String> {
        watchtower::git::ref_sha(Some(repo), refname)
    }

    fn is_ancestor(&self, repo: &str, tip: &str, onto: &str) -> bool {
        watchtower::git::is_ancestor(Some(repo), tip, onto)
    }

    fn spira_branches(&self, root: &str) -> Vec<String> {
        spira_config::git_refs::spira_tips(Path::new(root))
            .map(|tips| tips.into_keys().collect())
            .unwrap_or_default()
    }
}

fn run_dir(env: &Env) -> Result<PathBuf, String> {
    (env.cfg)("SPIRA_RUN").map(PathBuf::from)
}

fn noted(run: &Path) -> Vec<String> {
    watchtower::incident::noted(run)
}

fn input<T: serde::de::DeserializeOwned>(fact: &str, text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| format!("{fact} input: {e}"))
}

fn said(fact: &str, seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{fact}: {e}"))
}

/// The queue throttle's stamp file.
pub fn stamp_path(env: &Env, run: &Path) -> PathBuf {
    deciders::sentinel_wire::stamp_path((env.getenv)("SPIRA_THROTTLE_STAMP"), run)
}

/// Whether a certified row's tip is on the land ref: none when the row names no real tip.
fn landed(env: &Env, repo: &str, land_ref: Option<&str>, tip: &str) -> Option<bool> {
    (!(tip.is_empty() || tip == "none"))
        .then(|| land_ref.is_some_and(|l| env.git.is_ancestor(repo, tip, l)))
}

fn branches(env: &Env, repo: &str, land_ref: Option<&str>, rows: &[Certified]) -> Vec<Branch> {
    rows.iter()
        .map(|r| {
            let branch = env
                .git
                .ref_exists(repo, &format!("refs/heads/spira/{}", r.id));
            Branch {
                id: r.id.clone(),
                branch,
                landed: branch
                    .then(|| landed(env, repo, land_ref, &r.tip))
                    .flatten(),
            }
        })
        .collect()
}

/// `queue.read`: which of the asked rows have a branch and a tip not yet landed, whether the
/// throttle stamp is there, and which alarms the intake holds.
pub fn queue_read(env: &Env, text: &str) -> Result<String, String> {
    let ask: QueueAsk = input("queue.read", text)?;
    let run = run_dir(env)?;
    let repo = env.repos.checkout(&(env.cfg)("SPIRA_HOME_REPO")?)?;
    let land_ref = (env.getenv)("SPIRA_TC_LAND_REF").or_else(|| {
        env.repos
            .landref(&(env.cfg)("SPIRA_HOME_REPO").unwrap_or_default())
    });
    let seen = QueueSeen {
        rows: branches(env, &repo, land_ref.as_deref(), &ask.rows),
        stamped: stamp_path(env, &run).is_file(),
        noted: noted(&run),
        ..QueueSeen::default()
    };
    said("queue.read", &seen)
}

/// `alarms.held`: the references the intake holds an alarm for.
pub fn alarms_held(env: &Env) -> Result<String, String> {
    said(
        "alarms.held",
        &HeldSeen {
            noted: noted(&run_dir(env)?),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;

    struct Fixture {
        run: PathBuf,
        envs: BTreeMap<String, String>,
        refs: Vec<(String, String)>,
        landed: Vec<String>,
        pr: Vec<String>,
    }

    impl Repos for Fixture {
        fn checkout(&self, name: &str) -> Result<String, String> {
            Ok(format!("checkout-of-{name}"))
        }
        fn roots(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("alpha".into(), "root-a".into()),
                ("beta".into(), "root-b".into()),
            ])
        }
        fn is_pr(&self, name: &str) -> Result<bool, String> {
            Ok(self.pr.iter().any(|p| p == name))
        }
        fn landref(&self, _: &str) -> Option<String> {
            Some("origin/main".into())
        }
        fn push_roots(&self) -> Result<Vec<(String, String)>, String> {
            Ok(self
                .roots()?
                .into_iter()
                .filter(|(n, _)| !self.pr.iter().any(|p| p == n))
                .collect())
        }
    }

    impl Git for Fixture {
        fn ref_exists(&self, repo: &str, refname: &str) -> bool {
            self.refs.iter().any(|(r, n)| r == repo && n == refname)
        }
        fn ref_sha(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn is_ancestor(&self, _: &str, tip: &str, onto: &str) -> bool {
            onto == "origin/main" && self.landed.iter().any(|t| t == tip)
        }
        fn spira_branches(&self, root: &str) -> Vec<String> {
            self.refs
                .iter()
                .filter(|(r, _)| r == root)
                .filter_map(|(_, n)| Some(n.strip_prefix("refs/heads/spira/")?.to_string()))
                .collect()
        }
    }

    fn fixture(root: &Path) -> Fixture {
        Fixture {
            run: root.to_path_buf(),
            envs: BTreeMap::new(),
            refs: vec![],
            landed: vec![],
            pr: vec![],
        }
    }

    fn with<T>(f: &Fixture, body: impl FnOnce(&Env) -> T) -> T {
        let cfg = |k: &str| match k {
            "SPIRA_RUN" => Ok(f.run.display().to_string()),
            "SPIRA_HOME_REPO" => Ok("home".to_string()),
            "SPIRA_QUEUE_DIR" => Ok(f.run.join("queue").display().to_string()),
            other => Err(format!("{other} is not set")),
        };
        let getenv = |k: &str| f.envs.get(k).cloned();
        body(&Env {
            cfg: &cfg,
            getenv: &getenv,
            repos: f,
            git: f,
        })
    }

    fn row(id: &str, tip: &str) -> Certified {
        Certified {
            id: id.into(),
            tip: tip.into(),
            since: None,
        }
    }

    #[test_id(tehy3k6)]
    #[test]
    fn a_queue_read_says_which_asked_rows_have_a_branch_and_a_tip_not_on_the_land_ref() {
        let dir = testkit::TempDir::new("source-queue");
        let mut f = fixture(dir.path());
        f.refs = vec![
            ("checkout-of-home".into(), "refs/heads/spira/sp-a".into()),
            ("checkout-of-home".into(), "refs/heads/spira/sp-b".into()),
            ("checkout-of-home".into(), "refs/heads/spira/sp-c".into()),
        ];
        f.landed = vec!["tip-b".into()];
        std::fs::write(dir.path().join("queue-throttled"), "since=x").unwrap();
        let ask = QueueAsk {
            rows: vec![
                row("sp-a", "tip-a"),
                row("sp-b", "tip-b"),
                row("sp-c", "none"),
                row("sp-d", "tip-d"),
            ],
        };
        let said = with(&f, |e| queue_read(e, &serde_json::to_string(&ask).unwrap())).unwrap();
        let seen: QueueSeen = serde_json::from_str(&said).unwrap();
        let by: Vec<_> = seen
            .rows
            .iter()
            .map(|b| (b.id.as_str(), b.branch, b.landed))
            .collect();
        assert_eq!(
            by,
            [
                ("sp-a", true, Some(false)),
                ("sp-b", true, Some(true)),
                ("sp-c", true, None),
                ("sp-d", false, None)
            ]
        );
        assert!(seen.stamped);
    }

    #[test_id(t3nqbwq)]
    #[test]
    fn the_land_ref_the_environment_names_stands_over_the_repo_maps_and_a_stamp_path_over_the_runs()
    {
        let dir = testkit::TempDir::new("source-queue-env");
        let mut f = fixture(dir.path());
        f.refs = vec![("checkout-of-home".into(), "refs/heads/spira/sp-a".into())];
        f.landed = vec!["tip-a".into()];
        f.envs
            .insert("SPIRA_TC_LAND_REF".into(), "elsewhere".into());
        let stamp = dir.path().join("my-stamp");
        f.envs
            .insert("SPIRA_THROTTLE_STAMP".into(), stamp.display().to_string());
        std::fs::write(&stamp, "since=x").unwrap();
        let ask = serde_json::to_string(&QueueAsk {
            rows: vec![row("sp-a", "tip-a")],
        })
        .unwrap();
        let seen: QueueSeen =
            serde_json::from_str(&with(&f, |e| queue_read(e, &ask)).unwrap()).unwrap();
        assert_eq!(
            seen.rows[0].landed,
            Some(false),
            "the fixture lands only on origin/main"
        );
        assert!(seen.stamped);
    }

    #[test_id(tk3f57l)]
    #[test]
    fn the_alarms_held_are_the_references_in_the_intakes_state_file() {
        let dir = testkit::TempDir::new("source-held");
        let f = fixture(dir.path());
        let seen: HeldSeen = serde_json::from_str(&with(&f, alarms_held).unwrap()).unwrap();
        assert!(seen.noted.is_empty());
    }
}
