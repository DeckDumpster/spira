//! `deploy.faults`, for `deploy-fault-check`: each queue repository's deploy-fault marker and what
//! it stands against.

use std::path::{Path, PathBuf};
use std::process::Command;

use deciders::deploy_fault_check::{
    host_failed_units, Band, BandRead, Cause, Fault, Marker, Repo, Seen, Standing,
};
use runtime::units::{UnitHandle, UnitState, Units};
use spira_config::bounded::Counted as _;
use spira_config::input_hash::sha256_hex;
use watchtower::deploy_fault::{is_ancestor, parse, stamp_path, ACTIVATION_TASK};

use crate::sentinel::Env;

pub const FACT: &str = "deploy.faults";

/// What every fault is read against.
struct Ctx<'a> {
    env: &'a Env<'a>,
    run: PathBuf,
    release_bin: String,
    releases: Option<PathBuf>,
    spec: String,
    units: std::sync::Arc<dyn Units>,
}

/// A marker's head and why; none when there is no marker, an error when one says nothing either way.
pub fn marker(path: &Path) -> Result<Option<(String, String)>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse(&text)
        .map(|(h, w)| Some((h.to_string(), w.to_string())))
        .ok_or_else(|| format!("unreadable marker {}", path.display()))
}

/// The queue's repository directories, by name.
pub fn queue(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect())
}

/// What an attempt runs against, as one digest: the same digest would fail the same way.
fn attempt_identity(release_bin: &str, spec: &str, runs: &str, head: &str) -> String {
    let digest =
        |path: &str| std::fs::read(path).map_or_else(|e| e.kind().to_string(), |b| sha256_hex(&b));
    let mut inputs = format!("{head}\n{}\n{runs} {}\n", digest(release_bin), digest(runs));
    for layer in spec.split(':').filter(|p| !p.is_empty()) {
        inputs.push_str(&format!("{layer} {}\n", digest(layer)));
    }
    sha256_hex(inputs.as_bytes())
}

/// What `release status --json` says: the release in force, and the head's machine state.
fn release_status(
    release_bin: &str,
    head: &str,
) -> Result<(String, String, Option<Cause>), String> {
    let o = Command::new("timeout")
        .arg("5")
        .arg(release_bin)
        .args(["status", "--json", head])
        .counted()
        .output()
        .map_err(|e| format!("cannot run {release_bin}: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "release status --json exited {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("")
        ));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&o.stdout).map_err(|e| format!("release status --json: {e}"))?;
    Ok(head_status(&v, head))
}

fn head_status(v: &serde_json::Value, head: &str) -> (String, String, Option<Cause>) {
    let current = v["current"].as_str().unwrap_or("").to_string();
    let release = v["releases"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["sha"] == head));
    let state = release
        .and_then(|r| r["state"].as_str())
        .unwrap_or("unrecorded")
        .to_string();
    let cause = release
        .and_then(|r| r["cause"].as_str())
        .and_then(Cause::parse);
    (current, state, cause)
}

fn standing_of(
    checkout: &Result<String, String>,
    status: Result<(String, String, Option<Cause>), String>,
    head: &str,
) -> Result<(Standing, Option<Cause>), String> {
    let (current, state, cause) = status?;
    if current == head {
        return Ok((
            Standing::Carried(format!("{head} is already current")),
            cause,
        ));
    }
    let repo = checkout.clone()?;
    if !current.is_empty() && is_ancestor(&repo, head, &current)? {
        return Ok((
            Standing::Carried(format!(
                "current {current} contains {head}; a later release is in force"
            )),
            cause,
        ));
    }
    Ok((
        Standing::Behind {
            current,
            state,
            repo,
        },
        cause,
    ))
}

/// The first of `units` that is not active, with the state it is in.
fn not_active(units: &dyn Units, names: &[String]) -> Option<(String, String)> {
    names.iter().find_map(
        |u| match units.facts(&UnitHandle::named(u)).map(|f| f.state) {
            Ok(UnitState::Active) => None,
            Ok(state) => Some((u.clone(), format!("{state:?}").to_lowercase())),
            Err(e) => Some((u.clone(), format!("unread: {e}"))),
        },
    )
}

/// The release `release activating` names. An unreadable record is not one: the activation
/// takes the exclusion itself and refuses.
fn running_activation(run: &Path) -> Option<String> {
    release::waiting::activating(&release::deploy::state_dir(run))
        .ok()
        .flatten()
        .map(|w| w.sha)
}

/// For a head behind the release in force: the host unit its rollback waits on, the live unit
/// carrying its activation, and the release any activation is running for now.
fn running(
    units: &dyn Units,
    run: &Path,
    standing: &Standing,
    why: &str,
    head: &str,
) -> (Option<(String, String)>, Option<String>, Option<String>) {
    let Standing::Behind { state, .. } = standing else {
        return (None, None, None);
    };
    (
        (state == "rolled_back")
            .then(|| not_active(units, &host_failed_units(why)))
            .flatten(),
        activation_live(units, head),
        running_activation(run),
    )
}

fn activation_live(units: &dyn Units, head: &str) -> Option<String> {
    let name = runtime::units::unit_name(ACTIVATION_TASK, head).ok()?;
    let state = units.facts(&UnitHandle::named(&name)).ok()?.state;
    matches!(state, UnitState::Active | UnitState::Activating).then_some(name)
}

fn fault(ctx: &Ctx, name: &str, head: String, why: String) -> Fault {
    let stamp = std::fs::read_to_string(stamp_path(&ctx.run, name)).unwrap_or_default();
    let built = ctx
        .releases
        .as_deref()
        .map(|r| r.join(&head).join("bin/release"))
        .filter(|b| b.is_file());
    let runs = built
        .as_ref()
        .map_or_else(|| ctx.release_bin.clone(), |b| b.display().to_string());
    let identity = attempt_identity(&ctx.release_bin, &ctx.spec, &runs, &head);
    let checkout = ctx.env.repos.checkout(name);
    let (standing, cause) = standing_of(&checkout, release_status(&ctx.release_bin, &head), &head)
        .unwrap_or_else(|e| (Standing::Cannot(e), None));
    let (waiting, live, activating) = running(ctx.units.as_ref(), &ctx.run, &standing, &why, &head);
    Fault {
        stamp,
        built: built.is_some(),
        identity,
        standing,
        waiting,
        live,
        activating,
        cause,
        head,
        why,
    }
}

fn band(run: &Path) -> BandRead {
    match spira_config::holds::read_band(run) {
        spira_config::holds::BandRead::Band(b) => BandRead::Band(Band {
            cpu: b.cpu,
            io: b.io,
            cpu_over: b.cpu_over,
            io_over: b.io_over,
        }),
        spira_config::holds::BandRead::Unreadable(why) => BandRead::Unreadable(why),
    }
}

pub fn read(env: &Env) -> Result<String, String> {
    let queue_dir = PathBuf::from((env.cfg)("SPIRA_QUEUE_DIR")?);
    let release_bin = match (env.getenv)("SPIRA_RELEASE_BIN") {
        Some(b) => b,
        None => spira_config::release_env::tool("release")?,
    };
    let number = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(default)
    };
    let ctx = Ctx {
        env,
        run: PathBuf::from((env.cfg)("SPIRA_RUN")?),
        releases: (env.cfg)("SPIRA_RELEASES")
            .ok()
            .filter(|r| !r.is_empty())
            .map(PathBuf::from),
        spec: spira_config::process::spec().unwrap_or_default(),
        units: runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref()),
        release_bin,
    };
    let repos = queue(&queue_dir)?
        .into_iter()
        .map(|(name, dir)| {
            let path = dir.join("deploy-fault");
            let marker = match marker(&path) {
                Ok(None) => Marker::Absent,
                Err(e) => Marker::Unread(e),
                Ok(Some((head, why))) => Marker::Fault(Box::new(fault(&ctx, &name, head, why))),
            };
            Repo {
                dir: dir.display().to_string(),
                name,
                marker,
            }
        })
        .collect();
    super::said(
        FACT,
        &Seen {
            repos,
            band: band(&ctx.run),
            retry_secs: number("SPIRA_DEPLOY_FAULT_RETRY_SECS", 1800),
            build_timeout_secs: number("SPIRA_DEPLOY_FAULT_BUILD_TIMEOUT", 1800).max(1) as u64,
            release_bin: ctx.release_bin.clone(),
            releases: ctx.releases.as_ref().map(|r| r.display().to_string()),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tgkcxpg)]
    #[test]
    fn a_rolled_back_head_carries_the_cause_the_release_state_records_and_the_two_enums_agree() {
        let status = serde_json::json!({"current": "c0", "releases": [
            {"sha": "h1", "state": "rolled_back", "cause": "store_cannot_tell"},
            {"sha": "h2", "state": "rolled_back", "cause": null},
        ]});
        assert_eq!(
            head_status(&status, "h1"),
            (
                "c0".into(),
                "rolled_back".into(),
                Some(Cause::StoreCannotTell)
            )
        );
        assert_eq!(head_status(&status, "h2").2, None);
        assert_eq!(
            Cause::parse(release::machine::Cause::StoreCannotTell.as_str()),
            Some(Cause::StoreCannotTell)
        );
    }

    #[test_id(tq7n4we)]
    #[test]
    fn the_head_is_asked_for_by_name_so_an_archived_release_still_answers() {
        let dir = testkit::TempDir::new("source-deploy-ask");
        let bin = dir.path().join("release");
        testkit::write_exe(
            &bin,
            r#"#!/bin/sh
[ "$3" = h1 ] || exit 1
echo '{"current":"c0","releases":[{"sha":"h1","state":"rolled_back"}]}'
"#,
        );
        assert_eq!(
            release_status(&bin.display().to_string(), "h1"),
            Ok(("c0".into(), "rolled_back".into(), None))
        );
    }

    #[test_id(tm7q2xf)]
    #[test]
    fn a_manager_timeout_cause_reads_and_the_band_is_read_from_the_run_directory() {
        let status = serde_json::json!({"current": "c0", "releases": [
            {"sha": "h1", "state": "rolled_back", "cause": "manager_timed_out"},
        ]});
        assert_eq!(head_status(&status, "h1").2, Some(Cause::ManagerTimedOut));
        let dir = testkit::TempDir::new("source-deploy-band");
        std::fs::create_dir(dir.path().join("conditions")).unwrap();
        std::fs::write(
            spira_config::holds::band_path(dir.path()),
            r#"{"cpu":70.0,"io":1.0,"cpu_over":true,"io_over":false,"at":5}"#,
        )
        .unwrap();
        let BandRead::Band(b) = band(dir.path()) else {
            panic!()
        };
        assert!(b.cpu_over && !b.io_over && b.cpu == 70.0);
        assert!(matches!(
            band(&dir.path().join("none")),
            BandRead::Unreadable(_)
        ));
        for c in [
            release::machine::Cause::StoreCannotTell,
            release::machine::Cause::ManagerTimedOut,
        ] {
            assert!(Cause::parse(c.as_str()).is_some(), "{}", c.as_str());
        }
    }

    #[test_id(tm7q2xg)]
    #[test]
    fn a_read_carries_the_band_the_run_directory_records() {
        let dir = testkit::TempDir::new("source-deploy-read");
        let run = dir.path().join("run");
        let queue = dir.path().join("queue");
        std::fs::create_dir_all(run.join("conditions")).unwrap();
        std::fs::create_dir(&queue).unwrap();
        std::fs::write(
            spira_config::holds::band_path(&run),
            r#"{"cpu":1.0,"io":80.0,"cpu_over":false,"io_over":true,"at":5}"#,
        )
        .unwrap();
        let cfg = |key: &str| match key {
            "SPIRA_QUEUE_DIR" => Ok(queue.display().to_string()),
            "SPIRA_RUN" => Ok(run.display().to_string()),
            other => Err(format!("{other} is not set")),
        };
        let getenv = |k: &str| (k == "SPIRA_RELEASE_BIN").then(|| "release".to_string());
        let env = Env {
            cfg: &cfg,
            getenv: &getenv,
            repos: &crate::Real,
            git: &crate::Real,
        };
        let seen: Seen = serde_json::from_str(&read(&env).unwrap()).unwrap();
        let BandRead::Band(b) = seen.band else {
            panic!("{:?}", seen.band)
        };
        assert!(b.io_over && !b.cpu_over && b.io == 80.0);
    }

    #[test_id(tp5eq8m)]
    #[test]
    fn a_fault_behind_the_release_in_force_names_the_activation_that_is_running() {
        let dir = testkit::TempDir::new("source-deploy-activating");
        let units = runtime::units::ScriptedUnits::new(std::sync::Arc::new(
            runtime::ports::VirtualClock::new(0),
        ));
        let standing = Standing::Behind {
            current: String::new(),
            state: "rolled_back".into(),
            repo: "checkout".into(),
        };
        let activating = || running(&units, dir.path(), &standing, "why", "h1").2;
        assert_eq!(activating(), None);
        let held =
            release::waiting::begin_run(&release::deploy::state_dir(dir.path()), "beef").unwrap();
        assert_eq!(activating(), Some("beef".into()));
        drop(held);
        assert_eq!(activating(), None);
    }

    #[test_id(tp344o5)]
    #[test]
    fn a_marker_reads_as_its_head_and_why_and_a_missing_one_is_absent_but_a_garbled_one_is_unread()
    {
        let dir = testkit::TempDir::new("source-deploy-faults");
        let q = dir.path();
        for repo in ["faulted", "clean", "garbled", "blocked"] {
            std::fs::create_dir(q.join(repo)).unwrap();
        }
        std::fs::write(
            q.join("faulted/deploy-fault"),
            "abc123 unit.service: restart failed\n",
        )
        .unwrap();
        std::fs::write(q.join("garbled/deploy-fault"), "not-a-head because\n").unwrap();
        std::fs::create_dir(q.join("blocked/deploy-fault")).unwrap();
        std::fs::write(q.join("loose-file"), "").unwrap();
        let mut names: Vec<String> = queue(q).unwrap().into_iter().map(|(n, _)| n).collect();
        names.sort();
        assert_eq!(
            names,
            ["blocked", "clean", "faulted", "garbled", "loose-file"]
        );
        assert_eq!(
            marker(&q.join("faulted/deploy-fault")),
            Ok(Some((
                "abc123".into(),
                "unit.service: restart failed".into()
            )))
        );
        assert_eq!(marker(&q.join("clean/deploy-fault")), Ok(None));
        assert_eq!(marker(&q.join("loose-file/deploy-fault")), Ok(None));
        assert!(marker(&q.join("garbled/deploy-fault")).is_err());
        assert!(marker(&q.join("blocked/deploy-fault")).is_err());
        assert!(queue(&q.join("absent")).is_err());
    }
}
