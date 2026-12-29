//! The chokepoint verbs other crates call in-process (sentinel, landing-pass), with the same
//! bodies `hel <verb>` runs: one definition, no `hel` child. A unit stop goes through the
//! `Units` port, never a `systemctl` child (law-every-workflow-is-a-state-machine).

use std::path::Path;
use std::sync::Arc;

use runtime::units::{UnitHandle, Units};

use crate::ports::World;
use crate::real::{self, Real};
use crate::{locate_home, reap};

/// `hel holder-alive <id>`: a hold pidfile, a live dwarf pidfile or a live lease names a
/// holder. Err only when the run directory does not resolve.
pub fn holder_alive(id: &str) -> Result<bool, String> {
    Ok(reap::holder_alive(&real::run_dir()?, id))
}

/// `hel stop-holder <id>`: stop the unit of every holder the bead's pidfiles name, through
/// `units`, then wait for those units to leave (20 polls, 500 ms apart).
pub fn stop_holder(id: &str, units: &dyn Units) -> Result<(), String> {
    let run = real::run_dir()?;
    stop_holder_in(
        Path::new(system_paths::PROC),
        &run,
        id,
        units,
        20,
        &|| std::thread::sleep(std::time::Duration::from_millis(500)), /* waits-on: worktree occupants exiting; cap 20 polls */
    )
}

/// [`stop_holder`] over a given `/proc` and run directory, for tests.
pub fn stop_holder_in(
    proc_root: &Path,
    run: &Path,
    id: &str,
    units: &dyn Units,
    tries: u32,
    settle: &dyn Fn(),
) -> Result<(), String> {
    let mut failed: Vec<String> = Vec::new();
    let mut stop = |unit: &str| {
        if let Err(e) = units.stop(&UnitHandle::named(unit)) {
            failed.push(format!("{unit}: {}", e.0));
        }
    };
    // An unread unit counts as live; the tries are what ask it again.
    let silent = std::cell::Cell::new(false);
    let live = |unit: &str| match units.facts(&UnitHandle::named(unit)) {
        Ok(f) => runtime::units::is_live(f.state),
        Err(e) => {
            silent.set(silent.get() || runtime::units::unanswered(&e.0));
            true
        }
    };
    match reap::stop_occupants(proc_root, run, id, &mut stop, &live, tries, settle) {
        Ok(()) => Ok(()),
        Err(left) if silent.get() => Err(format!(
            "systemd is not answering, so whether {id}'s unit(s) {left:?} stopped is not known yet; run it again"
        )),
        Err(left) if failed.is_empty() => Err(format!(
            "{id} still has live unit(s) {left:?} after the unit stop"
        )),
        Err(left) => Err(format!(
            "{id} still has live unit(s) {left:?}; unit stop failed: {}",
            failed.join("; ")
        )),
    }
}

/// The chokepoint's `Real`, minimal: no context read, so a caller handing a repo path never
/// depends on the repo-name registry resolving.
pub fn real_world(status: Option<&str>) -> Result<Real, String> {
    let home = locate_home(
        std::env::var("SPIRA_HOME").ok().as_deref(),
        std::env::var(spira_config::RELEASE_ENV).ok().as_deref(),
    )
    .ok_or("cannot find lib.sh (set SPIRA_HOME or SPIRA_RELEASE)")?;
    let run = real::run_dir()?;
    Ok(Real::minimal(home, run.clone(), status.map(str::to_string))
        .with_reaplog(real::reaplog_path_in(&run)))
}

/// `hel destroy-worktree [--status-from <f>] <id> <path> <repo> <why>`: `Ok(Ok(()))` removed (or
/// nothing to remove), `Ok(Err(why))` refused or failed, `Err` what the CLI would die with.
pub fn destroy_worktree(
    status_from: Option<&str>,
    id: &str,
    path: &str,
    repo: &str,
    why: &str,
) -> Result<Result<(), String>, String> {
    let w = real_world(status_from)?;
    Ok(w.destroy_worktree(id, Path::new(path), Path::new(repo), why))
}

/// How one `reap-landed-branch` ended, before it is folded into the CLI's exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaped {
    Done,
    Queued,
    Failed(String),
}

/// The body of `hel reap-landed-branch`, against a given world. `caller` names who asked in the
/// reap log; the diagnostic line goes to stderr.
pub fn reap_landed_branch_on(
    w: &Real,
    id: &str,
    branch: &str,
    repo: &str,
    why: &str,
    caller: &str,
) -> Reaped {
    let repo = Path::new(repo);
    let base_info = w.base(repo);
    let base_ref = base_info.as_ref().map(|b| b.landref.as_str());
    let remote = base_info.as_ref().and_then(|b| b.remote.as_deref());
    let (run, reaplog_path) = (w.run(), w.reaplog_path());
    let log = |m: &str| eprintln!("{} spira: {m}", reap::utc_now());
    let label_remove = |id: &str, label: &str| w.label_remove(id, label);
    match reap::reap_landed_branch(
        &run,
        &reaplog_path,
        id,
        branch,
        repo,
        why,
        caller,
        base_ref,
        remote,
        w,
        &log,
        &label_remove,
    ) {
        reap::ReapOutcome::Done => Reaped::Done,
        reap::ReapOutcome::Queued => Reaped::Queued,
        reap::ReapOutcome::Failed(m) => Reaped::Failed(m),
    }
}

/// `hel reap-landed-branch` for an in-process caller: `Ok(())` reaped; `Err` carries what the
/// CLI printed (`certified-queued`, the failure) or, for a context the CLI died on, its reason.
pub fn reap_landed_branch(
    status_from: Option<&str>,
    id: &str,
    branch: &str,
    repo: &str,
    why: &str,
) -> Result<(), String> {
    let w = real_world(status_from)?;
    match reap_landed_branch_on(&w, id, branch, repo, why, "") {
        Reaped::Done => Ok(()),
        Reaped::Queued => Err("certified-queued".into()),
        Reaped::Failed(m) if m.trim().is_empty() => Err("unknown".into()),
        Reaped::Failed(m) => Err(m.trim().to_string()),
    }
}

/// The host's unit manager.
pub fn default_units() -> Result<Box<dyn Units>, String> {
    runtime::units::asked_again(|| {
        runtime::units::connect(Arc::new(runtime::ports::WallClock)).map_err(|e| e.0)
    })
    .map(|u| Box::new(u) as Box<dyn Units>)
}

/// `hel hand-tree`: a worktree no bead names, cut by hand and held by a unit or a pid.
pub mod hand_tree {
    use std::path::{Path, PathBuf};

    use crate::git::Git;
    use crate::reap::{self, ClaimProbe};

    pub const USAGE: &str = "hand-tree add <name> --repo <name|path> --at <ref> | hold <name> --unit <unit> | --pid <pid> | list | drop <name>";

    /// The user manager's `ControlGroup` of a unit; `""` when it reports none.
    pub trait ControlGroups {
        fn control_group(&self, unit: &str) -> Result<String, String>;
    }

    pub struct Systemctl;
    impl ControlGroups for Systemctl {
        fn control_group(&self, unit: &str) -> Result<String, String> {
            // FORK-EDGE: the Units port exposes no ControlGroup; one read at record time
            let o = spira_config::bounded::bounded("systemctl")
                .args(["--user", "show", "-p", "ControlGroup", "--value", unit])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("systemctl: {e}"))?;
            if !o.status.success() {
                return Err(format!("systemctl --user show {unit} failed"));
            }
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        }
    }

    pub enum Holder<'a> {
        Unit(&'a str),
        Pid(&'a str),
    }

    fn tree_path(run: &Path, name: &str) -> Result<PathBuf, String> {
        if name.is_empty() || name.starts_with('.') || name.contains('/') || name.starts_with("sp-")
        {
            return Err(format!("{name:?} is not a hand-tree name: it must not be empty, start with '.', contain '/' or look like a bead id (sp-…)"));
        }
        Ok(run.join("worktree").join(name))
    }

    /// `add`: a detached worktree of `repo` at `at`, as `run/worktree/<name>`.
    pub fn add(run: &Path, name: &str, repo: &Path, at: &str) -> Result<PathBuf, String> {
        let path = tree_path(run, name)?;
        if path.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", path.display()));
        }
        std::fs::create_dir_all(run.join("worktree"))
            .map_err(|e| format!("{}: {e}", run.join("worktree").display()))?;
        let g = Git(repo);
        if !g.ok(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            &path.to_string_lossy(),
            at,
        ]) {
            return Err(format!(
                "git worktree add {} {at} failed in {}",
                path.display(),
                repo.display()
            ));
        }
        Ok(path)
    }

    /// `hold`: write or replace the record that says who holds the tree.
    pub fn hold(
        run: &Path,
        name: &str,
        holder: Holder,
        groups: &dyn ControlGroups,
    ) -> Result<PathBuf, String> {
        let path = tree_path(run, name)?;
        if !path.is_dir() {
            return Err(format!(
                "{} is not a tree; run 'hel hand-tree add {name} …' first",
                path.display()
            ));
        }
        let [pid_rec, unit_rec] = [
            run.join(format!("hold-{name}.pid")),
            run.join(format!("hold-{name}.unit")),
        ];
        let (rec, other, body) = match holder {
            Holder::Pid(pid) => {
                if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
                    return Err(format!("--pid {pid:?} is not a process id"));
                }
                (pid_rec, unit_rec, format!("{pid}\n"))
            }
            Holder::Unit(unit) => {
                let group = groups.control_group(unit)?;
                if group.is_empty() {
                    return Err(format!("the user manager reports no ControlGroup for {unit}: start the unit first, then hold the tree"));
                }
                let dir =
                    Path::new(system_paths::SYS_FS_CGROUP).join(group.trim_start_matches('/'));
                (unit_rec, pid_rec, format!("{unit}\n{}\n", dir.display()))
            }
        };
        std::fs::write(&rec, body).map_err(|e| format!("{}: {e}", rec.display()))?;
        let _ = std::fs::remove_file(other);
        Ok(rec)
    }

    fn record_of(run: &Path, name: &str) -> Option<(PathBuf, bool)> {
        let pid = run.join(format!("hold-{name}.pid"));
        if pid.exists() {
            return Some((pid.clone(), reap::hold_alive(&pid)));
        }
        let unit = run.join(format!("hold-{name}.unit"));
        unit.exists()
            .then(|| (unit.clone(), reap::unit_hold_alive(&unit)))
    }

    /// `list`: one line per non-dot tree under the root that has no bead row.
    pub fn list(run: &Path, bd: &dyn ClaimProbe) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(run.join("worktree")) else {
            return vec![];
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort();
        names
            .into_iter()
            .filter(|n| matches!(bd.probe(n), Ok(None)))
            .map(|n| match record_of(run, &n) {
                Some((rec, alive)) => format!(
                    "{n}\t{}\t{}",
                    rec.display(),
                    if alive { "held" } else { "holder gone" }
                ),
                None => format!("{n}\tno holder record"),
            })
            .collect()
    }

    /// `drop`: remove the tree through the chokepoint, then its record.
    pub fn drop_tree(
        run: &Path,
        reaplog_path: &Path,
        name: &str,
        bd: &dyn ClaimProbe,
    ) -> Result<(), String> {
        let path = tree_path(run, name)?;
        let repo = if path.exists() {
            crate::terminal::repo_of(&path)
                .ok_or_else(|| format!("{} is not a linked git worktree", path.display()))?
        } else {
            run.to_path_buf()
        };
        reap::destroy_worktree_as(
            run,
            reaplog_path,
            name,
            &path,
            &repo,
            "hel hand-tree drop",
            bd,
            true,
        )?;
        for r in [format!("hold-{name}.pid"), format!("hold-{name}.unit")] {
            let _ = std::fs::remove_file(run.join(r));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use runtime::units::ScriptedUnits;

    const UNIT: &str = "spira-dwarf-andvari-sp-a-1.service";

    /// Every call goes to the script except `stop`, which does nothing: a unit that will not go.
    struct StayingUnits<'a>(&'a ScriptedUnits);
    impl Units for StayingUnits<'_> {
        fn start(&self, s: &runtime::units::UnitSpec) -> runtime::Result<UnitHandle> {
            self.0.start(s)
        }
        fn stop(&self, _: &UnitHandle) -> runtime::Result<()> {
            Ok(())
        }
        fn restart(&self, h: &UnitHandle) -> runtime::Result<()> {
            self.0.restart(h)
        }
        fn facts(&self, h: &UnitHandle) -> runtime::Result<runtime::units::UnitFacts> {
            self.0.facts(h)
        }
    }

    fn occupied(
        t: &testkit::TempDir,
        units: &ScriptedUnits,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let (proc, run) = (t.join("proc"), t.join("run"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("dwarf-builder-sp-a.pid"), "100").unwrap();
        std::fs::write(
            run.join("dwarf-builder-sp-a.lease"),
            (i64::MAX / 2).to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(proc.join("100")).unwrap();
        std::fs::write(
            proc.join("100/cgroup"),
            format!("0::/user.slice/user@1000.service/app.slice/{UNIT}\n"),
        )
        .unwrap();
        units.install(
            UNIT,
            runtime::units::UnitFacts {
                state: runtime::units::UnitState::Active,
                main_pid: Some(100),
                exit: None,
                since_ms: None,
            },
        );
        (proc, run)
    }

    #[test_id(tybzl83)]
    #[test]
    fn stop_holder_stops_the_dwarf_unit_through_the_units_port() {
        let t = testkit::TempDir::new("hel-verbs-stop-holder");
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let (proc, run) = occupied(&t, &units);
        let r = stop_holder_in(&proc, &run, "sp-a", &units, 3, &|| {});
        assert_eq!(r, Ok(()));
        assert_eq!(units.calls(), vec![format!("stop {UNIT}")]);
    }

    #[test_id(tcn7mxr)]
    #[test]
    fn stop_holder_names_the_unit_that_will_not_leave() {
        let t = testkit::TempDir::new("hel-verbs-stop-holder-stays");
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let (proc, run) = occupied(&t, &units);
        let e = stop_holder_in(&proc, &run, "sp-a", &StayingUnits(&units), 2, &|| {}).unwrap_err();
        assert!(e.contains(UNIT), "{e}");
    }

    #[test_id(tx5k1vc)]
    #[test]
    fn hand_tree_add_hold_list_drop_round_trip() {
        use super::hand_tree as ht;
        struct Cg(&'static str);
        impl ht::ControlGroups for Cg {
            fn control_group(&self, _: &str) -> Result<String, String> {
                Ok(self.0.into())
            }
        }
        struct NoRow;
        impl reap::ClaimProbe for NoRow {
            fn probe(&self, _: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                Ok(None)
            }
        }
        let t = testkit::TempDir::new("hel-verbs-hand-tree");
        let run = t.join("run");
        let repo = t.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for a in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "base"],
        ] {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(o.status.success());
        }
        let log = run.join("reap.log");

        let tree = ht::add(&run, "hand-a", &repo, "main").unwrap();
        assert_eq!(tree, run.join("worktree/hand-a"));
        assert!(tree.join(".git").exists());
        for bad in ["sp-abc123", ".x", "a/b", "hand-a"] {
            assert!(ht::add(&run, bad, &repo, "main").is_err(), "{bad}");
        }

        assert!(
            ht::hold(&run, "hand-a", ht::Holder::Unit("u.service"), &Cg(""))
                .unwrap_err()
                .contains("start the unit first")
        );
        ht::hold(
            &run,
            "hand-a",
            ht::Holder::Pid(&std::process::id().to_string()),
            &Cg(""),
        )
        .unwrap();
        assert!(run.join("hold-hand-a.pid").exists());
        assert!(ht::list(&run, &NoRow)
            .iter()
            .any(|l| l.starts_with("hand-a\t") && l.ends_with("held")));
        assert!(ht::drop_tree(&run, &log, "hand-a", &NoRow)
            .unwrap_err()
            .contains("a live process holds it"));
        assert!(tree.exists());

        std::fs::write(run.join("hold-hand-a.pid"), "999999999").unwrap();
        assert!(ht::list(&run, &NoRow)
            .iter()
            .any(|l| l.ends_with("holder gone")));
        assert_eq!(ht::drop_tree(&run, &log, "hand-a", &NoRow), Ok(()));
        assert!(!tree.exists() && !run.join("hold-hand-a.pid").exists());

        let tree = ht::add(&run, "hand-b", &repo, "main").unwrap();
        let rec = ht::hold(
            &run,
            "hand-b",
            ht::Holder::Unit("u.service"),
            &Cg("user.slice/u.service"),
        )
        .unwrap();
        let cg = Path::new(system_paths::SYS_FS_CGROUP).join("user.slice/u.service");
        assert_eq!(
            std::fs::read_to_string(&rec).unwrap(),
            format!("u.service\n{}\n", cg.display())
        );
        assert!(tree.exists());
        let fixture = t.join("cg");
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(&rec, format!("u.service\n{}\n", fixture.display())).unwrap();
        assert!(ht::drop_tree(&run, &log, "hand-b", &NoRow)
            .unwrap_err()
            .contains("a live process holds it"));
        assert!(tree.exists());
        std::fs::remove_dir_all(&fixture).unwrap();
        assert_eq!(ht::drop_tree(&run, &log, "hand-b", &NoRow), Ok(()));
        assert!(!tree.exists() && !rec.exists());
    }
}
