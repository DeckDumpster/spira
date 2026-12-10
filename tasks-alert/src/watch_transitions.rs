//! `watch.transitions`' row: its decision is the `watch-transitions` decider's, called on the
//! decider contract; here are the observe it asks (the dwell, which stays a store read chained on
//! the release records' answer, and every read outside the store), the read of what stood when
//! the observe answered nothing, and the log the decider's lines are appended to.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::*;
use spira_config::process::cfg;
use task_kernel::decide::Wiring;

pub use deciders::watch_transitions::*;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 5_000);

/// The config the process's own keys make.
pub fn pinned() -> Result<Config, String> {
    Config::read(&|key| cfg(key))
}

fn git(repo: &str, args: &[&str]) -> Result<String, String> {
    use runtime::ports::Proc;
    let spec = runtime::ports::ProcSpec {
        prog: "git".into(),
        args: ["-C", repo]
            .iter()
            .chain(args)
            .map(|s| s.to_string())
            .collect(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(5),
    };
    let out = runtime::ports::SysProc.run(&spec)?;
    if out.code != Some(0) {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The ref a landed tip is looked for on: `local/main` when the repo has it, else the repo map's land ref.
pub fn landing_ref(repo: &str) -> String {
    if git(
        repo,
        &["rev-parse", "--verify", "-q", "local/main^{commit}"],
    )
    .is_ok()
    {
        return "local/main".into();
    }
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    spira_config::repos::landref(&reg, repo).unwrap_or_else(|| "local/main".into())
}

/// The row's cadence: the configured period, or the default while the key does not resolve.
pub fn cadence_ms() -> u64 {
    pinned().map_or(DEFAULT_PERIOD_MS, |c| c.period_ms())
}

/// What the observe reads besides the stores: the halt and maintenance markers, the release records and the releases directory, the round's pace files, the gate's backoffs and admission, and the landing refs.
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    let pace = run.join("rounds-pace");
    let repos = std::fs::read_dir(&pace)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir());
    let mut out = vec![
        run.join("release/machine"),
        spira_world::freeze::maintenance_path(run),
        pace,
        run.join("gate-backoff"),
        spira_config::admission::Pool::Gate.dir(run),
    ];
    out.extend(repos);
    out.extend(pinned().map(|c| c.releases));
    out.extend(task_kernel::dirs::repo_map_files(s));
    out.sort();
    out.dedup();
    out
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
fn releases_in_effect(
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

/// The checkout `repo` has in the repo map.
pub fn repo_root(repo_map: &std::path::Path, repo: &str) -> Result<String, String> {
    let text =
        std::fs::read_to_string(repo_map).map_err(|e| format!("{}: {e}", repo_map.display()))?;
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), repo.to_string())]);
    let registry = spira_config::repos::Registry::new(Some(&text), &env, std::path::Path::new("/"));
    registry
        .root(repo)
        .map(|r| r.to_string())
        .ok_or_else(|| format!("repo map has no checkout for {repo}"))
}

/// The gate each SUBMITTED bead is in, from the queued and claimed jobs and the gate's admission
/// leases (`who` is the job's branch); `host_round_open` is the host round slot's state. A claimed job with no lease is still waiting for a slot.
pub fn gates_of(
    jobs: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    holders: &[spira_config::admission::Lease],
    host_round_open: bool,
) -> BTreeMap<String, Gating> {
    use landing_pass::gateq::Where;
    jobs.iter()
        .filter(|(w, _)| matches!(w, Where::Inbox | Where::Claimed))
        .map(|(w, j)| {
            let lease = (*w == Where::Claimed)
                .then(|| holders.iter().find(|l| l.who == j.branch))
                .flatten();
            let held =
                *w == Where::Inbox && !task_kernel::startable_now(j.express, host_round_open);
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
        crate::activation::last_activation_in(self.records())
    }

    /// The maintenance, with whether the process that owns it lives.
    pub fn maintenance_seen(&self) -> Option<Maintenance> {
        self.maintenance
            .as_ref()
            .map(|m| crate::world::maintenance_of(m, spira_world::freeze::owner_alive(m)))
    }

    pub fn current_activation(&self) -> Option<crate::activation::Activation> {
        crate::activation::current_activation_in(self.records())
    }
}

/// The snapshot of the lifecycle control store (`dwell` through `lc`), the release machine
/// records as `facts` read them. Anything unreadable, or no
/// release ever recorded, is BLIND rather than an empty table.
pub fn observe(
    facts: &RunFacts,
    release_repo: &str,
    lc: &dyn Fn(&[&str]) -> Result<serde_json::Value, String>,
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
    let window = window_s.to_string();
    let after = if current.is_some() {
        0
    } else {
        recorded.unwrap_or(0)
    }
    .to_string();
    let argv = [
        "dwell",
        "--window",
        window.as_str(),
        "--landed-after",
        after.as_str(),
    ];
    let dwell = match lc(&argv) {
        Ok(v) => v,
        Err(e) => return blind(&format!("spira-lc dwell: {e}")),
    };
    let landed = dwell["landed_after"][release_repo]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let unreleased = oldest_unreleased(landed, &in_effect, recorded, ancestor);
    let landed_after = unreleased
        .map(|at| (release_repo.to_string(), at))
        .into_iter()
        .collect();
    let mut snap = snapshot_of(&dwell, recorded, landed_after).unwrap_or_else(|e| blind(&e));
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
                let into = |ms: Option<&u64>, since: u64| {
                    ms.map(|m| m.saturating_sub(since) as f64 / 1000.0)
                };
                let since = at.get("since").copied();
                let open = since.map(|s| now_ms.saturating_sub(s) as f64 / 1000.0);
                let parts = since
                    .filter(|_| phase == "dwell")
                    .zip(open)
                    .map(|(s, open)| {
                        DwellParts::of(
                            open,
                            into(at.get("call_from"), s),
                            into(at.get("call_to"), s),
                        )
                    });
                let (part, store) = open_part(phase, repo, parts.as_ref());
                let waited = began.saturating_sub(requested_at_ms) as f64 / 1000.0;
                let mut said = format!("{part} was open");
                if let Some(open) = open {
                    said.push_str(&format!(" for {open:.2} s"));
                }
                said.push_str(&format!(
                    " (the request waited {waited:.2} s before the observe started"
                ));
                if let Some(p) = parts {
                    said.push_str(&format!("; dwell: {}", p.describe()));
                }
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
        crate::activation::activation_window(&cfg.run, at_ms / 1000, cfg.activation_bound_s)
    };
    Unanswered {
        activation: window(ask.asked_at_ms).or_else(|| window(ask.at_ms)),
        maintenance: spira_world::freeze::read_maintenance(&cfg.run)
            .map(|m| crate::world::maintenance_of(&m, spira_world::freeze::owner_alive(&m))),
        open: ask
            .timed_out
            .then(|| open_at_timeout(&cfg.run, ask.asked_at_ms, ask.at_ms)),
    }
}

fn unanswered_run(input: &str) -> Result<String, String> {
    let ask: Unasked = serde_json::from_str(input).map_err(|e| format!("{UNANSWERED}: {e}"))?;
    serde_json::to_string(&unanswered_at(&pinned()?, &ask)).map_err(|e| e.to_string())
}

/// The decider on its own stream, with the batchers' and the landing task's carries and the
/// waiting rows and rounds handed to it; a config value it refuses stops this row alone.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.transitions.heard",
        source: None,
    };
    crate::decided::registration::<Decide>(NAME, wiring, pinned)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.transitions/boot", STREAM, EventKind::new(TICK, ""))
}

// ---- the task's row ----

/// The store prefixes whose change wakes the row, and the readiness its declared row read joins.
pub const READS: task_kernel::Reads = task_kernel::Reads::Looks {
    wakes: &["lifecycle/", "batches/", "deliveries/", "planning/"],
    looks: &["readiness/"],
};

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: READS,
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| cadence_ms(),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::round::FILTER,
            spira_pub::topics::GATE_JOBS,
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (LOG_APPEND, |_, _, s| log_append(&pinned()?, &s.input)),
            (UNANSWERED, |_, _, s| unanswered_run(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "watch.transitions.log_append",
        runtime::pools::EffectClass::Host,
    ),
    (
        "watch.transitions.observe",
        runtime::pools::EffectClass::Host,
    ),
    (
        "watch.transitions.unanswered",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn bead(id: &str, repo: &str, state: &str, since: u64) -> Bead {
        Bead {
            id: id.into(),
            repo: repo.into(),
            state: state.into(),
            since,
            ..Default::default()
        }
    }

    fn snap(beads: Vec<Bead>) -> Snapshot {
        Snapshot {
            readable: true,
            horizon: 90_000,
            beads,
            ..Default::default()
        }
    }

    fn beating(at: u64) -> Owner {
        Owner {
            beat: Some(at),
            failed: None,
        }
    }

    #[test_id(t3asml4)]
    #[test]
    fn a_task_owner_beat_is_now_less_how_far_past_due_it_is() {
        assert_eq!(task_owner(Some(30), 100), beating(70));
        assert_eq!(task_owner(Some(500), 100), beating(0));
        assert_eq!(task_owner(None, 100), Owner::default());
    }

    #[test_id(t19jwnt)]
    #[test]
    fn a_standing_pause_is_the_cut_owner_failing_and_names_the_repo_key() {
        let o = pace_owner(Some(9), Some("  disk full \n"));
        assert_eq!(o.failed.as_deref(), Some("paused: disk full"));
        assert_eq!(pace_owner(Some(9), None).failed, None);
        let owners = pace_owners_of(
            &[("a".into(), None), ("b".into(), Some("x".into()))],
            Some(4),
        );
        assert_eq!(owners[0].0, "SUBMITTED→IN_DELIVERY a");
        assert_eq!(owners[1].1.failed.as_deref(), Some("paused: x"));
        assert_eq!(owners[0].1.beat, Some(4));
    }

    #[test_id(tbp32wk)]
    #[test]
    fn a_tip_on_the_landing_ref_marks_a_bead_landed_and_an_untestable_one_stays_waiting() {
        let mut s = snap(vec![
            bead("a", "r", "SUBMITTED", 1),
            bead("b", "r", "CERTIFIED", 1),
            bead("c", "r", "SUBMITTED", 1),
            bead("d", "r", "WORKING", 1),
        ]);
        for (b, tip) in s.beads.iter_mut().zip(["t1", "t2", "t3", "t4"]) {
            b.tip = Some(tip.into());
        }
        s.beads[3].landed = false;
        mark_landed(&mut s, &|_, tip| match tip {
            "t1" => Ok(true),
            "t2" => Ok(false),
            "t3" => Err("no git".into()),
            _ => Ok(true),
        });
        let landed: Vec<bool> = s.beads.iter().map(|b| b.landed).collect();
        assert_eq!(landed, vec![true, false, false, false]);
    }

    #[test_id(t21v6ax)]
    #[test]
    fn a_submitted_bead_takes_its_gate_else_its_tips_backoff_and_other_states_take_none() {
        let mut s = snap(vec![
            bead("a", "r", "SUBMITTED", 1),
            bead("b", "r", "SUBMITTED", 1),
            bead("c", "r", "SUBMITTED", 1),
            bead("d", "r", "CERTIFIED", 1),
        ]);
        s.beads[1].tip = Some("tb".into());
        let gates = BTreeMap::from([
            ("a".to_string(), Gating::Queued),
            ("d".to_string(), Gating::Queued),
        ]);
        mark_gated(&mut s, &gates, &[("tb".into(), 77)]);
        assert_eq!(s.beads[0].gate, Some(Gating::Queued));
        assert_eq!(s.beads[1].gate, Some(Gating::BackingOff { until: 77 }));
        assert_eq!(s.beads[2].gate, None);
        assert_eq!(s.beads[3].gate, None);
    }

    #[test_id(tjmprr3)]
    #[test]
    fn a_pr_mode_repos_waiting_beads_are_marked_and_filled_from_the_landing_task() {
        let mut s = snap(vec![
            bead("a", "pr", "SUBMITTED", 1),
            bead("b", "plain", "SUBMITTED", 1),
            bead("c", "pr", "WORKING", 1),
        ]);
        mark_prs(&mut s, &|repo| repo == "pr");
        assert!(s.beads[0].pr.is_some());
        assert!(s.beads[1].pr.is_none());
        assert!(s.beads[2].pr.is_none());
        let read = PrRead {
            number: 2,
            status: PrStatus::Green,
            since: 9,
        };
        fill_prs(
            &mut s,
            &BTreeMap::from([("a".to_string(), read)]),
            &BTreeMap::new(),
        );
        assert_eq!(s.beads[0].pr.as_ref().unwrap().read, Some(read));
        assert!(s.beads[1].pr.is_none());
    }

    #[test_id(t947373)]
    #[test]
    fn a_dwell_answer_becomes_a_snapshot_with_a_deliver_tabled_as_a_cut() {
        let dwell = serde_json::json!({
            "beads": [{"id": "b", "repo": "r", "state": "READY", "since": 5}],
            "horizon": 7,
            "last": {"r": {"Deliver": 40, "Claim": -3, "Submit": null}}
        });
        let s = snapshot_of(&dwell, Some(9), BTreeMap::new()).unwrap();
        assert!(s.readable);
        assert_eq!(s.horizon, 7);
        assert_eq!(s.activated_at, Some(9));
        assert_eq!(s.last["r"]["Cut"], 40);
        assert_eq!(s.last["r"]["Claim"], 0);
        assert!(!s.last["r"].contains_key("Submit"));
        assert_eq!(s.beads[0].id, "b");
    }

    #[test_id(tdx5j43)]
    #[test]
    fn a_dwell_answer_missing_a_part_is_refused_naming_it() {
        let no_beads = serde_json::json!({"horizon": 1, "last": {}});
        assert!(snapshot_of(&no_beads, None, BTreeMap::new())
            .unwrap_err()
            .contains("no beads"));
        let no_horizon = serde_json::json!({"beads": [], "last": {}});
        assert!(snapshot_of(&no_horizon, None, BTreeMap::new())
            .unwrap_err()
            .contains("no horizon"));
        let no_last = serde_json::json!({"beads": [], "horizon": 1});
        assert!(snapshot_of(&no_last, None, BTreeMap::new())
            .unwrap_err()
            .contains("no last"));
        let bad = serde_json::json!({"beads": [{"id": 3}], "horizon": 1, "last": {}});
        assert!(snapshot_of(&bad, None, BTreeMap::new())
            .unwrap_err()
            .contains("unparsed"));
    }

    fn landing(at: i64, commit: &str) -> serde_json::Value {
        serde_json::json!({"at": at, "commit": commit})
    }

    #[test_id(tga2bmw)]
    #[test]
    fn the_oldest_landing_no_release_in_effect_contains_is_when_activation_is_owed() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|c, _| Ok(c == "old");
        let landed = [landing(10, "old"), landing(20, "new")];
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, anc), Some(20));
    }

    #[test_id(tu0qmkt)]
    #[test]
    fn a_release_containing_the_newest_landing_contains_them_all() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|c, _| Ok(c == "new");
        let landed = [landing(10, "old"), landing(20, "new")];
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, anc), None);
    }

    #[test_id(tf2f2u4)]
    #[test]
    fn a_landing_whose_ancestry_cannot_be_tested_counts_as_unreleased() {
        let in_effect = vec!["rel1".to_string()];
        let anc: Ancestor = &|_, _| Err("no git".into());
        assert_eq!(
            oldest_unreleased(&[landing(10, "c")], &in_effect, Some(99), anc),
            Some(10)
        );
    }

    #[test_id(tpphjs7)]
    #[test]
    fn with_no_release_in_effect_or_no_commit_a_landing_is_judged_by_the_recorded_activation() {
        let anc: Ancestor = &|_, _| Ok(true);
        let landed = [landing(10, ""), landing(30, "")];
        assert_eq!(
            oldest_unreleased(&landed, &["r".into()], Some(20), anc),
            Some(30)
        );
        assert_eq!(oldest_unreleased(&landed, &[], Some(5), anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], None, anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], Some(30), anc), None);
    }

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
            deaths: vec![],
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
        let open = gates_of(&jobs, std::slice::from_ref(&lease), true);
        assert_eq!(open["b1"], Gating::HeldByHostRound);
        assert_eq!(open["b2"], Gating::Running { since: 55 });
        assert_eq!(open["b3"], Gating::Queued);
        assert!(!open.contains_key("b4"));
        assert_eq!(open["b5"], Gating::Queued);
        let closed = gates_of(&jobs, &[lease], false);
        assert_eq!(closed["b1"], Gating::Queued);
    }

    #[test_id(tfs2o5a)]
    #[test]
    fn an_open_dwell_is_a_store_read_only_while_the_stores_answer_is_awaited() {
        let waiting = DwellParts::of(10.0, Some(2.0), None);
        assert_eq!(waiting.held, Held::Answer);
        assert_eq!(
            open_part("dwell", "", Some(&waiting)),
            ("store read: dwell".into(), true)
        );
        let after = DwellParts::of(10.0, Some(2.0), Some(6.0));
        assert_eq!(after.held, Held::After);
        assert!(!open_part("dwell", "", Some(&after)).1);
        let before = DwellParts::of(10.0, None, None);
        assert_eq!(before.held, Held::RunVolume);
        assert!(!open_part("dwell", "", Some(&before)).1);
    }

    #[test_id(tmdxs1y)]
    #[test]
    fn dwell_parts_add_up_to_the_open_time_and_a_call_is_clamped_inside_it() {
        let p = DwellParts::of(10.0, Some(2.0), Some(6.0));
        assert_eq!((p.run_volume, p.answer, p.other), (2.0, 4.0, 4.0));
        let late = DwellParts::of(5.0, Some(9.0), None);
        assert_eq!((late.run_volume, late.answer, late.other), (5.0, 0.0, 0.0));
        assert!(p.describe().contains("waiting on the answer 4.00 s"));
    }

    #[test_id(tgmh3cx)]
    #[test]
    fn phases_name_their_part_and_only_the_store_reads_blame_the_store() {
        assert!(part_of("blocked", "").1);
        assert!(part_of("open_rounds", "").1);
        assert!(!part_of("scheduler", "").1);
        assert_eq!(
            part_of("mark_landed", "r"),
            ("landed ancestry (git on repo r)".to_string(), false)
        );
        assert_eq!(part_of("mark_landed", "").0, "landed ancestry (git)");
        assert_eq!(part_of("whatever", "").0, "the observe's own start");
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
        }
    }

    fn activated(run: &Path) {
        let event = ReleaseEvent {
            to: ReleaseState::Activated,
            reason: String::new(),
            at: ACTIVATED_AT,
            restarted: vec![],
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
