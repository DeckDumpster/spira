//! What the transitions watcher's requests read outside the store: the observe over the release
//! records, the scheduler and git; the read of what stood when it answered nothing; and the log the
//! decider's lines are appended to.

use std::collections::BTreeMap;
use std::path::Path;

pub use deciders::watch_transitions::*;
use spira_config::process::cfg;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 5_000);

/// The config the process's own keys make.
pub fn pinned() -> Result<Config, String> {
    Config::read(&|key| cfg(key))
}

/// The repo map's land ref, where a landed tip is looked for in a checkout with no `local/main`.
pub(crate) fn mapped_land_ref(repo: &str) -> String {
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    spira_config::repos::landref(&reg, repo).unwrap_or_else(|| "local/main".into())
}

/// The commit the release `current` names was built from; `None` when there is no such link
/// or its MANIFEST cannot be read.
fn in_effect_commit(releases_dir: &std::path::Path) -> Option<String> {
    release::manifest::Manifest::load(&releases_dir.join("current"))
        .ok()
        .map(|m| m.commit)
}

/// The commits that count as in force: the one `current` names, and the newest the release
/// machine records activated. Either may lag the other, so a landing either contains is live.
pub(crate) fn releases_in_effect(
    releases: &[release::machine::Release],
    current: Option<&String>,
) -> Vec<String> {
    let newest_activated = releases
        .iter()
        .filter_map(|r| {
            let at = r
                .events
                .iter()
                .filter(|e| e.to == release::machine::ReleaseState::Activated)
                .map(|e| e.at)
                .max()?;
            Some((at, r.sha.clone()))
        })
        .max()
        .map(|(_, sha)| sha);
    let mut out: Vec<String> = current.cloned().into_iter().collect();
    out.extend(newest_activated.filter(|s| !out.contains(s)));
    out
}

/// The gate each SUBMITTED bead is in, from the queued and claimed jobs and the gate's admission
/// leases (`who` is the job's branch); `host_round` is the host round slot's state. A claimed job with no lease is still waiting for a slot.
pub fn gates_of(
    jobs: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    holders: &[spira_config::admission::Lease],
    host_round: &deciders::gate_worker::HostRound,
) -> BTreeMap<String, Gating> {
    use landing_pass::gateq::Where;
    jobs.iter()
        .filter(|(w, _)| matches!(w, Where::Inbox | Where::Claimed))
        .map(|(w, j)| {
            let lease = (*w == Where::Claimed)
                .then(|| holders.iter().find(|l| l.who == j.branch))
                .flatten();
            let held = *w == Where::Inbox
                && !deciders::gate_worker::startable_now(j.keeps_host(), host_round.holds(&j.repo));
            (
                j.bead.clone(),
                lease.map_or(
                    if held {
                        Gating::HeldByHostRound
                    } else {
                        Gating::Queued
                    },
                    |l| Gating::Running { since: l.since },
                ),
            )
        })
        .collect()
}

/// Marks each SUBMITTED bead whose own inputs answered. A queued job turns on the host round and
/// a claimed one on the leases; a bead whose job cannot be judged takes no back-off either.
pub fn mark_read(
    snap: &mut Snapshot,
    jobs: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    holders: Option<&[spira_config::admission::Lease]>,
    host_round: Option<deciders::gate_worker::HostRound>,
    backoffs: &[(String, u64)],
) {
    use landing_pass::gateq::Where;
    let (known, unknown): (Vec<_>, Vec<_>) = jobs.iter().cloned().partition(|(w, _)| match w {
        Where::Inbox => host_round.is_some(),
        Where::Claimed => holders.is_some(),
        _ => true,
    });
    let gates = gates_of(
        &known,
        holders.unwrap_or_default(),
        &host_round.unwrap_or_default(),
    );
    mark_gated(snap, &gates, backoffs);
    for b in &mut snap.beads {
        if !gates.contains_key(&b.id) && unknown.iter().any(|(_, j)| j.bead == b.id) {
            b.gate = None;
        }
    }
}

/// Everything the observe reads from the run volume, read together so a slow volume is one wait
/// that can be passed over, not one per file.
#[derive(Clone, Debug, Default)]
pub struct RunFacts {
    pub releases: Option<Result<Vec<release::machine::Release>, String>>,
    pub current: Option<String>,
    pub pace: Vec<(String, Option<String>)>,
    pub maintenance: Option<spira_world::freeze::Maintenance>,
    pub halt: Option<Halt>,
}

impl RunFacts {
    pub fn read(run_dir: &std::path::Path, releases_dir: &std::path::Path) -> RunFacts {
        RunFacts {
            releases: Some(
                release::machine::all(&run_dir.join("release")).map_err(|e| e.to_string()),
            ),
            current: in_effect_commit(releases_dir),
            pace: read_pace(run_dir),
            maintenance: spira_world::freeze::read_maintenance(run_dir),
            halt: crate::halt::read_halt(run_dir),
        }
    }

    fn records(&self) -> &[release::machine::Release] {
        self.releases
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map_or(&[], Vec::as_slice)
    }

    pub fn last_activation(&self) -> Option<u64> {
        task_kernel::activation::last_activation_in(self.records())
    }

    /// The maintenance, with whether the process that owns it lives.
    pub fn maintenance_seen(&self) -> Option<Maintenance> {
        self.maintenance
            .as_ref()
            .map(|m| crate::alerted::maintenance_of(m, spira_world::freeze::owner_alive(m)))
    }

    pub fn current_activation(&self) -> Option<task_kernel::activation::Activation> {
        task_kernel::activation::current_activation_in(self.records())
    }
}

/// What the observe knows outside the store, over the dwell `dwell(window, landed_after)` hands it:
/// the release machine records as `facts` read them, and git on that dwell's tips and landings. No
/// dwell handed (`Ok(None)`) leaves the snapshot's beads to the decider's declared read. Anything
/// unreadable, or no release ever recorded, is BLIND rather than an empty table.
pub fn observe(
    facts: &RunFacts,
    release_repo: &str,
    dwell: &dyn Fn(u64, u64) -> Result<Option<serde_json::Value>, String>,
    ancestor: Ancestor,
    window_s: u64,
    scheduler: Option<&str>,
) -> Snapshot {
    let releases = match facts.releases.clone().unwrap_or_else(|| Ok(vec![])) {
        Ok(r) => r,
        Err(e) => return blind(&format!("release machine records: {e}")),
    };
    if releases.is_empty() {
        return blind("no release machine record under run/release/machine");
    }
    let current = facts.current.clone();
    let recorded = releases
        .iter()
        .flat_map(|r| r.events.iter().map(move |e| (r, e)))
        .filter(|(r, e)| match e.to {
            release::machine::ReleaseState::Activated => true,
            release::machine::ReleaseState::Published => current.as_deref() == Some(r.sha.as_str()),
            _ => false,
        })
        .map(|(_, e)| e.at)
        .max();
    let activated = facts.last_activation();
    let activation = facts.current_activation();
    let blind = |why: &str| Snapshot {
        activated_at: activated,
        activation: activation.clone(),
        maintenance: facts.maintenance_seen(),
        ..blind(why)
    };
    let in_effect = releases_in_effect(&releases, current.as_ref());
    let after = if current.is_some() {
        0
    } else {
        recorded.unwrap_or(0)
    };
    let mut snap = match dwell(window_s, after) {
        Err(e) => return blind(&format!("spira-lc dwell: {e}")),
        Ok(None) => Snapshot {
            readable: true,
            activated_at: recorded,
            ..Default::default()
        },
        Ok(Some(d)) => {
            let landed = d["landed_after"][release_repo]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let unreleased = oldest_unreleased(landed, &in_effect, recorded, ancestor);
            let landed_after = unreleased
                .map(|at| (release_repo.to_string(), at))
                .into_iter()
                .collect();
            snapshot_of(&d, recorded, landed_after).unwrap_or_else(|e| blind(&e))
        }
    };
    snap.dwell_after = Some(after);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    snap.owners.extend(TASK_OWNERS.iter().map(|(edge, task)| {
        (
            edge.to_string(),
            task_owner(task_overdue_s(scheduler, task, now), now),
        )
    }));
    snap.owed = TASK_OWNERS
        .iter()
        .filter_map(|(edge, task)| Some((edge.to_string(), task_owed_at_s(scheduler, task)?)))
        .collect();
    let batcher_beat = snap.owners.get(CUT_EDGE).and_then(|o| o.beat);
    let pace = pace_owners_of(&facts.pace, batcher_beat);
    let batcher_owed = snap.owed.get(CUT_EDGE).copied();
    snap.owed.extend(
        pace.iter()
            .filter_map(|(key, _)| Some((key.clone(), batcher_owed?))),
    );
    snap.owners.extend(pace);
    snap
}

/// Seconds since `task` observed, by a `scheduler status` reply read at `now` (seconds); no reply
/// is a task that has not.
pub fn task_quiet_s(scheduler: Option<&str>, task: &str, now: u64) -> Option<u64> {
    spira_config::ticked::quiet_secs(scheduler?, task, now.saturating_mul(1000))
}

/// Seconds past due of `task`'s owed wake, by a `scheduler status` reply read at `now` (seconds);
/// no reply, or a task absent from it, is a task that has not beaten.
pub fn task_overdue_s(scheduler: Option<&str>, task: &str, now: u64) -> Option<u64> {
    spira_config::ticked::overdue_secs(scheduler?, task, now.saturating_mul(1000))
}

/// Epoch seconds `task`'s earliest owed wake falls due, by a `scheduler status` reply; none when it owes none.
pub fn task_owed_at_s(scheduler: Option<&str>, task: &str) -> Option<u64> {
    spira_config::ticked::owed_at_secs(scheduler?, task)
}

const LOG_TRIM_OVER: usize = 4_000;
const LOG_TRIM_KEEP: usize = 2_000;

/// Appends `line` to `run/transitions.log`, the `transitions|log` read contract. Past
/// `LOG_TRIM_OVER` lines the file is cut to its last `LOG_TRIM_KEEP`.
pub fn log_append(cfg: &Config, line: &str) -> Result<String, String> {
    use std::io::Write;
    if line.is_empty() {
        return Err("watch.transitions: an empty log line is refused".into());
    }
    let path = cfg.run.join("transitions.log");
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(err)?;
    writeln!(f, "{line}").map_err(err)?;
    drop(f);
    let text = std::fs::read_to_string(&path).map_err(err)?;
    let n = text.lines().count();
    if n > LOG_TRIM_OVER {
        let keep: Vec<&str> = text.lines().skip(n - LOG_TRIM_KEEP).collect();
        let tmp = path.with_extension("log.trim");
        std::fs::write(&tmp, keep.join("\n") + "\n").map_err(err)?;
        std::fs::rename(&tmp, &path).map_err(err)?;
    }
    Ok(path.display().to_string())
}

/// Each repo's cut owner under `<run_dir>/rounds-pace/`: the batcher's `beat`, failed by a `pause`.
pub fn pace_owners(run_dir: &std::path::Path, beat: Option<u64>) -> Vec<(String, Owner)> {
    pace_owners_of(&read_pace(run_dir), beat)
}

fn read_pace(run_dir: &std::path::Path) -> Vec<(String, Option<String>)> {
    std::fs::read_dir(run_dir.join("rounds-pace"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path().join("pause")).ok(),
            )
        })
        .collect()
}

/// Where a timed-out observe stood, from the worker's marker, read at `now_ms`: the part open and for how
/// long, the wait before the worker started, or that it had not begun, or that it had answered.
pub fn open_at_timeout(run: &Path, requested_at_ms: u64, now_ms: u64) -> (String, bool) {
    let text = std::fs::read_to_string(run.join(PHASE_MARKER)).unwrap_or_default();
    let mut words = text.split_whitespace();
    let began = words.next().and_then(|w| w.parse::<u64>().ok());
    match (began, words.next()) {
        (Some(began), Some(phase)) if began >= requested_at_ms => match phase {
            "done" => (
                "the observe answered but its answer was not delivered".into(),
                false,
            ),
            _ => {
                let (mut repo, mut at) = ("", std::collections::BTreeMap::new());
                for w in words {
                    match w.split_once('=') {
                        Some((k, v)) => drop(v.parse::<u64>().map(|v| at.insert(k, v))),
                        None => repo = w,
                    }
                }
                let open = at
                    .get("since")
                    .map(|s| now_ms.saturating_sub(*s) as f64 / 1000.0);
                let (part, store) = part_of(phase, repo);
                let waited = began.saturating_sub(requested_at_ms) as f64 / 1000.0;
                let mut said = format!("{part} was open");
                if let Some(open) = open {
                    said.push_str(&format!(" for {open:.2} s"));
                }
                said.push_str(&format!(
                    " (the request waited {waited:.2} s before the observe started"
                ));
                said.push(')');
                (said, store)
            }
        },
        (Some(_), Some(_)) => ("the observe had not yet started".into(), false),
        _ if text.trim().is_empty() => ("the observe had not yet started".into(), false),
        _ => ("the observe's phase record could not be read".into(), false),
    }
}

/// What stood when the observe answered nothing, read for `ask`: the activation whose window
/// held at the ask or at the answer, the maintenance and whether its owner lives, and after a
/// timeout the observe's phase marker.
pub fn unanswered_at(cfg: &Config, ask: &Unasked) -> Unanswered {
    let window = |at_ms: u64| {
        task_kernel::activation::activation_window(&cfg.run, at_ms / 1000, cfg.activation_bound_s)
    };
    Unanswered {
        activation: window(ask.asked_at_ms).or_else(|| window(ask.at_ms)),
        maintenance: spira_world::freeze::read_maintenance(&cfg.run)
            .map(|m| crate::alerted::maintenance_of(&m, spira_world::freeze::owner_alive(&m))),
        open: ask
            .timed_out
            .then(|| open_at_timeout(&cfg.run, ask.asked_at_ms, ask.at_ms)),
    }
}

pub fn unanswered_run(input: &str) -> Result<String, String> {
    let ask: Unasked = serde_json::from_str(input).map_err(|e| format!("{UNANSWERED}: {e}"))?;
    serde_json::to_string(&unanswered_at(&pinned()?, &ask)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t8lpx4h)]
    #[test]
    fn the_releases_in_force_are_the_one_current_names_and_the_newest_activated() {
        use release::machine::{Release, ReleaseEvent, ReleaseState};
        let activated = |sha: &str, at| Release {
            sha: sha.into(),
            events: vec![ReleaseEvent {
                to: ReleaseState::Activated,
                reason: String::new(),
                at,
                restarted: vec![],
                cause: None,
                ready: None,
                previous: None,
            }],
        };
        let cut = Release {
            sha: "cut".into(),
            events: vec![],
        };
        let all = [activated("old", 1), activated("new", 9), cut];
        assert_eq!(
            releases_in_effect(&all, Some(&"cur".to_string())),
            vec!["cur", "new"]
        );
        assert_eq!(
            releases_in_effect(&all, Some(&"new".to_string())),
            vec!["new"]
        );
        assert!(releases_in_effect(&[], None).is_empty());
    }

    #[test_id(tjeqgpu)]
    #[test]
    fn the_observe_asks_for_a_dwell_after_zero_with_a_current_release_else_after_the_recorded_activation(
    ) {
        use release::machine::{Release, ReleaseEvent, ReleaseState};
        let releases = vec![Release {
            sha: "old".into(),
            events: vec![ReleaseEvent {
                to: ReleaseState::Activated,
                reason: String::new(),
                at: 700,
                restarted: vec![],
                cause: None,
                ready: None,
                previous: None,
            }],
        }];
        let run = |current: Option<&str>| {
            let facts = RunFacts {
                releases: Some(Ok(releases.clone())),
                current: current.map(String::from),
                ..Default::default()
            };
            let asked = std::cell::RefCell::new(vec![]);
            let snap = observe(
                &facts,
                "rel",
                &|window, after| {
                    asked.borrow_mut().push((window, after));
                    Ok(None)
                },
                &|_, _| Ok(false),
                1800,
                None,
            );
            (snap, asked.into_inner())
        };
        let (current, asked) = run(Some("cur"));
        assert_eq!(asked, vec![(1800, 0)]);
        assert_eq!(current.dwell_after, Some(0));
        let (recorded, asked) = run(None);
        assert_eq!(asked, vec![(1800, 700)]);
        assert_eq!(recorded.dwell_after, Some(700));
        assert!(recorded.readable && recorded.beads.is_empty());
    }

    #[test_id(t8z6k78)]
    #[test]
    fn a_queued_job_is_queued_a_claimed_one_with_a_lease_runs_and_a_done_one_is_not_gated() {
        use landing_pass::gateq::{Job, Where};
        let job = |bead: &str, branch: &str, express: bool| Job {
            repo: "r".into(),
            branch: branch.into(),
            bead: bead.into(),
            tip: "t".into(),
            fix: false,
            queued: 0,
            priority: 1,
            express,
            gate_owned: false,
            rounds_off_host: false,
            deaths: vec![],
            submitted_at: 0,
        };
        let lease = spira_config::admission::Lease {
            slot: 0,
            pid: 1,
            start: 0,
            who: "br2".into(),
            since: 55,
            waited: 0,
            last: 0,
            weight: 1,
            until: None,
        };
        let jobs = vec![
            (Where::Inbox, job("b1", "br1", false)),
            (Where::Claimed, job("b2", "br2", false)),
            (Where::Claimed, job("b3", "br3", false)),
            (Where::Done, job("b4", "br4", false)),
            (Where::Inbox, job("b5", "br5", true)),
        ];
        let open = gates_of(
            &jobs,
            std::slice::from_ref(&lease),
            &deciders::gate_worker::HostRound {
                open: true,
                repo: None,
            },
        );
        assert_eq!(open["b1"], Gating::HeldByHostRound);
        assert_eq!(open["b2"], Gating::Running { since: 55 });
        assert_eq!(open["b3"], Gating::Queued);
        assert!(!open.contains_key("b4"));
        assert_eq!(open["b5"], Gating::Queued);
        let owned = Job {
            gate_owned: true,
            ..job("b6", "br6", false)
        };
        let marked = gates_of(
            &[(Where::Inbox, owned)],
            &[],
            &deciders::gate_worker::HostRound {
                open: true,
                repo: None,
            },
        );
        assert_eq!(marked["b6"], Gating::Queued);
        let other = deciders::gate_worker::HostRound {
            open: true,
            repo: Some("other".into()),
        };
        assert_eq!(gates_of(&jobs, &[], &other)["b1"], Gating::Queued);
        let closed = gates_of(&jobs, &[lease], &Default::default());
        assert_eq!(closed["b1"], Gating::Queued);
    }
}

#[cfg(test)]
mod unanswered {
    use super::*;
    use release::machine::{Release, ReleaseEvent, ReleaseState};

    const ACTIVATED_AT: u64 = 1_700_000_000;
    const BOUND_S: u64 = 90;

    fn cfg(run: &Path) -> Config {
        Config {
            ships_release: true,
            period_s: 120,
            working_min: 2,
            submit_bound_s: 600,
            cut_bound_s: 900,
            pr_bound_s: 1200,
            gate_timeout_s: 300,
            certify_par: 2,
            deliver_bound_s: 1000,
            activate_bound_s: 1500,
            ask_bound_s: 700,
            release_repo: "rel".into(),
            heartbeat_bound_s: 120,
            task_bound_s: 60,
            round_max_open: 2,
            releases: run.join("releases"),
            repo_map: run.join("map"),
            activation_bound_s: BOUND_S,
            run: run.into(),
            grace_s: 300,
        }
    }

    fn activated(run: &Path) {
        let event = ReleaseEvent {
            to: ReleaseState::Activated,
            reason: String::new(),
            at: ACTIVATED_AT,
            restarted: vec![],
            cause: None,
            ready: None,
            previous: None,
        };
        let r = Release {
            sha: "a".repeat(40),
            events: vec![event],
        };
        release::machine::save(&run.join("release"), &r).unwrap();
    }

    fn maintained_by(run: &Path, pid: u32) {
        let m = spira_world::freeze::Maintenance {
            owner: "restore".into(),
            why: "restore".into(),
            since: ACTIVATED_AT,
            pid,
        };
        std::fs::write(
            spira_world::freeze::maintenance_path(run),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
    }

    /// Asked inside the activation window, answered after it closed.
    fn ask() -> Unasked {
        Unasked {
            asked_at_ms: (ACTIVATED_AT + 10) * 1000,
            at_ms: (ACTIVATED_AT + BOUND_S + 100) * 1000,
            why: "timed out".into(),
            timed_out: false,
        }
    }

    #[test_id(tweikz0)]
    #[test]
    fn what_stood_is_the_activation_open_at_the_ask_and_a_maintenance_whose_owner_is_gone() {
        let dir = testkit::TempDir::new("unanswered");
        let none = unanswered_at(&cfg(dir.path()), &ask());
        assert_eq!(none.activation, None);
        assert_eq!(none.maintenance, None);

        activated(dir.path());
        maintained_by(dir.path(), u32::MAX);
        let found = unanswered_at(&cfg(dir.path()), &ask());
        assert_eq!(found.activation.map(|a| a.since), Some(ACTIVATED_AT));
        let m = found.maintenance.expect("the planted maintenance");
        assert_eq!(m.owner, "restore");
        assert!(!m.owner_alive);

        maintained_by(dir.path(), std::process::id());
        let alive = unanswered_at(&cfg(dir.path()), &ask());
        assert!(alive.maintenance.is_some_and(|m| m.owner_alive));
    }
}
