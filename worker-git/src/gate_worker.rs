//! The program's side of `gate.worker`: the reads and moves its requests ask for, over the gate
//! queue, the host's admission and the legs' files. What the task decides is
//! `deciders::gate_worker`, which owns the names and the wire types used here.

use std::collections::BTreeMap;

use deciders::gate_worker::{gate_timeout, lock_wait, KILLED};
pub use deciders::gate_worker::{
    leg_key, leg_paths, Carry, Filing, Job, Leg, Slot, SlotJob, Snapshot, State, CANCEL, CLAIM,
    COMPLETE, DISCARD, KEYS, NAME, NOT_STARTED, OBSERVE, RECOVER, RETAIN_OUTPUT, RETURN, TIP,
    WITHDRAW,
};

/// `classify`'s answer: the verdict and the reason a non-verdict carries.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GateRun {
    pub verdict: String,
    pub reason: Option<String>,
}

/// Only the gate's own status may yield FAIL; not-found, not-started and killed are NO_VERDICT.
pub fn classify(rc: i32, out: &str) -> GateRun {
    let run = gate_worker::classify(rc, out.to_string());
    GateRun {
        verdict: run.outcome.word().to_string(),
        reason: run.reason,
    }
}

/// The pinned values a leg is built from: `$SPIRA_RUN`, `SPIRA_GATE_TIMEOUT`, and
/// `SPIRA_GATE_LOCK_WAIT` folded to at least twice the timeout.
pub fn pins(pinned: &BTreeMap<String, String>) -> Snapshot {
    let timeout = pinned.get("SPIRA_GATE_TIMEOUT").map(String::as_str);
    let mut base_env = spira_config::process::spec()
        .map(|toml| base_env(vec![], &toml))
        .unwrap_or_default();
    // A leg's gate is told its numbers; with none published it refuses by name.
    match spira_config::shares::configured() {
        Ok(env) => base_env.extend(env),
        Err(why) => eprintln!("gate-worker: {why}"),
    }
    Snapshot {
        run_dir: pinned.get("SPIRA_RUN").cloned().unwrap_or_default(),
        gate_timeout: gate_timeout(timeout),
        lock_wait: lock_wait(
            timeout,
            pinned
                .get("SPIRA_GATE_LOCK_WAIT")
                .map(String::as_str)
                .filter(|v| !v.trim().is_empty()),
        ),
        cpu_weight: pinned
            .get("SPIRA_BUILD_CPU_WEIGHT")
            .and_then(|w| w.trim().parse().ok()),
        base_env,
        ..Snapshot::default()
    }
}

// ---------------------------------------------------------------------------------------------
// Runners, run by the program that owns git, rounds and gates: the queue is `landing_pass::gateq`;
// the legs run as transient units.

/// What the runners reach outside themselves through.
pub struct Ports<'a> {
    /// `$SPIRA_RUN`: the queue, the legs' files and the admission directory are under it.
    pub run_dir: &'a std::path::Path,
    /// Where each move of a job is said.
    pub say: landing_pass::gateq::Say,
    pub pins: &'a dyn Fn(&str) -> Result<String, String>,
    pub units: Option<&'a dyn runtime::units::Units>,
    /// The VM pool's state directory, when the host has one.
    pub vm_state_dir: Option<&'a std::path::Path>,
    pub now_ms: u64,
    pub proc: &'a dyn runtime::ports::Proc,
    /// The checkout of a registered repository, `None` when it is not registered.
    pub repo_root: &'a dyn Fn(&str) -> Result<Option<String>, String>,
    /// Holds a bead with a reason.
    pub hold: &'a dyn Fn(&str, &str) -> Result<(), String>,
    /// A bead's lifecycle state; `None` when it has no row.
    pub bead_state: &'a dyn Fn(&str) -> Result<Option<String>, String>,
    /// Records, with the arguments of `spira-lc gate-wait`, that a gate gave way or started.
    pub gate_wait: &'a dyn Fn(&[&str]) -> Result<(), String>,
}

fn queue(p: &Ports) -> landing_pass::gateq::GateQueue {
    landing_pass::gateq::GateQueue::new(p.run_dir).announcing(p.say.clone())
}

pub fn task_job(j: &landing_pass::gateq::Job) -> Job {
    Job {
        repo: j.repo.clone(),
        branch: j.branch.clone(),
        tip: j.tip.clone(),
        bead: j.bead.clone(),
        fix: j.fix,
        express: j.express,
        gate_owned: j.gate_owned,
        rounds_off_host: j.rounds_off_host,
        priority: j.priority.clamp(0, i64::from(u8::MAX)) as u8,
        enqueued_ms: (j.queued / 1_000_000) as u64,
    }
}

fn slot_job(input: &str, effect: &str) -> Result<SlotJob, String> {
    serde_json::from_str(input).map_err(|e| format!("{effect}: bad input: {e}"))
}

fn read_leg(rc_path: &str, out_path: &str) -> (Option<i32>, String) {
    let rc = std::fs::read_to_string(rc_path)
        .ok()
        .and_then(|t| t.trim().parse().ok());
    (rc, std::fs::read_to_string(out_path).unwrap_or_default())
}

/// A round placed on this host holds the host round slot; a round on a VM or the forge never
/// takes it. No directory reads as no host round.
pub fn host_round_in(state_dir: Option<&std::path::Path>) -> (bool, Option<String>) {
    state_dir.map_or((false, None), round_vm::host::HostSlot::state)
}

/// `MemAvailable` of a `/proc/meminfo` text, in MiB.
pub fn mem_available_mib(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find(|l| l.starts_with("MemAvailable:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? / 1024)
}

/// The snapshot: the queue's inbox, claims and per-repo running counts; the host's measured headroom; and for
/// each slot whose leg started, whether it still runs and, once ended, how.
pub fn observe(p: &Ports, input: &str) -> Result<String, String> {
    let carry: Carry = serde_json::from_str(input).unwrap_or_default();
    let mut pinned = BTreeMap::new();
    for k in KEYS {
        pinned.insert(k.to_string(), (p.pins)(k)?);
    }
    let q = queue(p);
    spira_config::process::spec()?;
    let mut snap = pins(&pinned);
    snap.run_dir = p.run_dir.display().to_string();
    snap.inbox = q.queued().iter().map(task_job).collect();
    snap.claimed = q
        .claimed_slots()
        .into_iter()
        .map(|s| (s, q.claimed(s).iter().map(task_job).collect()))
        .collect();
    snap.running_by_repo = q
        .running_by_repo()
        .into_iter()
        .map(|(r, n)| (r, n as u32))
        .collect();
    (snap.host_round_open, snap.host_round_repo) = host_round_in(p.vm_state_dir);
    snap.io_some_avg10 = round_vm::pressure::read_psi(round_vm::pressure::PSI_IO, "some", "avg10");
    snap.cpu_some_avg10 =
        round_vm::pressure::read_psi(round_vm::pressure::PSI_CPU, "some", "avg10");
    snap.mem_available_mib = mem_available_mib(&round_vm::pressure::meminfo());
    snap.now_ms = p.now_ms;
    for (i, slot) in carry.slots.iter().enumerate() {
        let (Some(job), true) = (&slot.job, slot.leg_started) else {
            continue;
        };
        let leg = match slot.state {
            State::Gating => "gate",
            _ => continue,
        };
        let (out_path, rc_path) = leg_paths(&snap.run_dir, i, leg, job);
        // Ask the unit before reading the files, so a leg ending in between is seen with its files.
        let unit_present = p
            .units
            .ok_or("no unit manager configured")?
            .facts(&runtime::units::UnitHandle::of(NAME, &leg_key(i, leg, job)).map_err(|e| e.0)?)
            .map_err(|e| e.0)?
            .state
            != runtime::units::UnitState::Absent;
        let (rc, out) = read_leg(&rc_path, &out_path);
        let running = rc.is_none() && unit_present;
        let run = (!running && leg == "gate" && has_trace(rc, &out))
            .then(|| classify(rc.unwrap_or(KILLED), &out));
        snap.legs.insert(
            i,
            Leg {
                running,
                rc,
                verdict: run.as_ref().map(|r| r.verdict.clone()),
                reason: run.and_then(|r| r.reason),
            },
        );
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

pub use task_kernel::git::{git, git_out};

/// `git rev-parse refs/heads/<branch>` in the job's repository; empty when it is gone.
pub fn tip(p: &Ports, input: &str) -> Result<String, String> {
    let sj = slot_job(input, TIP)?;
    let Some(root) = (p.repo_root)(&sj.job.repo)? else {
        return Ok(String::new());
    };
    let args = ["-C", &root, "rev-parse", "--verify", "--quiet"]
        .map(String::from)
        .into_iter()
        .chain([format!("refs/heads/{}", sj.job.branch)])
        .collect();
    let ran = p.proc.run(&runtime::ports::ProcSpec {
        prog: "git".into(),
        args,
        stdin: vec![],
        deadline: std::time::Duration::from_secs(5),
    });
    Ok(ran
        .ok()
        .filter(|o| o.code == Some(0))
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default())
}

/// The record only explains a wait to an alarm, so a failure to write it is said and the
/// effect stands: the alarm then fires as it would with nothing known.
fn told_gate_wait(p: &Ports, args: &[&str]) {
    if let Err(why) = (p.gate_wait)(args) {
        eprintln!("gate-wait {}: {why}", args.join(" "));
    }
}

fn gave_way(p: &Ports, bead: &str, tip: &str, repo: &str) {
    if !bead.is_empty() {
        told_gate_wait(p, &["gave-way", bead, tip, repo]);
    }
}

/// Claim the chosen job for the slot: one rename, refused when it is already claimed.
pub fn claim(p: &Ports, input: &str) -> Result<String, String> {
    let sj = slot_job(input, CLAIM)?;
    let q = queue(p);
    let submitted_at = q
        .queued()
        .iter()
        .find(|j| j.repo == sj.job.repo && j.branch == sj.job.branch && j.tip == sj.job.tip)
        .map_or(0, |j| j.submitted_at);
    q.claim_job(sj.slot, &sj.job.repo, &sj.job.branch, &sj.job.tip)
        .map(|_| {
            told_gate_wait(p, &["started", &sj.job.bead]);
            if submitted_at > 0 {
                landing_pass::telemetry::queue_interval(
                    &landing_pass::telemetry::sink(),
                    &sj.job.repo,
                    "gate_start",
                    (p.now_ms / 1000).saturating_sub(submitted_at) as f64,
                );
            }
            if let Err(e) = landing_pass::review::start(&sj.job.repo, &sj.job.bead, &sj.job.tip) {
                eprintln!("{CLAIM}: no test review for {}: {e}", sj.job.key());
            }
            format!("slot {} claimed {}", sj.slot, sj.job.key())
        })
        .ok_or_else(|| format!("{CLAIM}: {} is no longer queued — refused", sj.job.key()))
}

/// Drop the slot's claim on a job whose branch is gone or moved.
pub fn discard(p: &Ports, input: &str) -> Result<String, String> {
    let sj = slot_job(input, DISCARD)?;
    let q = queue(p);
    let job = q
        .claimed_job(sj.slot, &sj.job.repo, &sj.job.branch, &sj.job.tip)
        .ok_or_else(|| {
            format!(
                "{DISCARD}: slot {} does not hold {} — refused",
                sj.slot,
                sj.job.key()
            )
        })?;
    q.discard(sj.slot, &job);
    Ok(format!("slot {} dropped {}", sj.slot, sj.job.key()))
}

fn filing(input: &str, effect: &str) -> Result<Filing, String> {
    serde_json::from_str(input).map_err(|e| format!("{effect}: bad input: {e}"))
}

fn gate_run(f: &Filing) -> Result<landing_pass::model::GateRun, String> {
    let out = std::fs::read_to_string(&f.out_path).unwrap_or_default();
    if !has_trace(f.rc, &out) {
        return Err(format!(
            "{} ended with no status and no output",
            f.job.key()
        ));
    }
    Ok(gate_worker::classify(f.rc.unwrap_or(KILLED), out))
}

fn has_trace(rc: Option<i32>, out: &str) -> bool {
    rc.is_some() || !out.is_empty()
}

/// Keep a non-PASS gate's whole output (the newest 300 are kept).
pub fn retain_output(p: &Ports, input: &str) -> Result<String, String> {
    let f = filing(input, RETAIN_OUTPUT)?;
    let run = gate_run(&f).map_err(|why| format!("{RETAIN_OUTPUT}: {why} — refused"))?;
    let q = queue(p);
    let job = q
        .claimed_job(f.slot, &f.job.repo, &f.job.branch, &f.job.tip)
        .unwrap_or_else(|| {
            landing_pass::gateq::Job::new(
                &f.job.repo,
                &f.job.branch,
                &f.job.bead,
                &f.job.tip,
                f.job.fix,
            )
        });
    q.retain_output(&job, &run.out)
        .map(|p| p.display().to_string())
        .map_err(|e| format!("{RETAIN_OUTPUT}: {e}"))
}

/// File the verdict for the pass and free the slot's claim; the leg's files go with it.
pub fn complete(p: &Ports, input: &str) -> Result<String, String> {
    let f = filing(input, COMPLETE)?;
    let run = gate_run(&f).map_err(|why| {
        format!("{COMPLETE}: {why} — refused, the claim is recovered and the tip gated again")
    })?;
    let q = queue(p);
    let job = q
        .claimed_job(f.slot, &f.job.repo, &f.job.branch, &f.job.tip)
        .ok_or_else(|| {
            format!(
                "{COMPLETE}: slot {} does not hold {} — refused",
                f.slot,
                f.job.key()
            )
        })?;
    let word = run.outcome.word();
    let cancelled = run.outcome == landing_pass::model::GateOutcome::NoVerdict
        && matches!(
            run.reason.as_deref(),
            Some("cancelled" | landing_pass::gateq::HOST_ROUND)
        );
    let yielded = run.reason.as_deref() == Some(landing_pass::gateq::HOST_ROUND);
    let (repo, branch, tip, bead) = (
        job.repo.clone(),
        job.branch.clone(),
        job.tip.clone(),
        job.bead.clone(),
    );
    let settled = q
        .settle(
            f.slot,
            &landing_pass::gateq::Done {
                job,
                run,
                started_ms: f.started_ms,
                finished_ms: f.finished_ms,
                gate: String::new(),
            },
        )
        .map_err(|e| format!("{COMPLETE}: {e}"))?;
    if matches!(settled, landing_pass::gateq::Settled::Requeued) && yielded {
        gave_way(p, &bead, &tip, &repo);
    }
    let mut word = match &settled {
        landing_pass::gateq::Settled::Requeued => {
            "ended without a verdict, queued again".to_string()
        }
        _ => word.to_string(),
    };
    if let landing_pass::gateq::Settled::Held(h) = &settled {
        word = hold_verdictless(h, p.hold);
    }
    if cancelled && matches!((p.bead_state)(&bead), Ok(Some(s)) if s == "REWORK") {
        drop(q.take_done(&repo, &branch, &tip));
        q.withdraw(&repo, &branch, &tip);
        word = "cancelled, sent back: nothing kept".to_string();
    }
    let (out, rc) = leg_paths(&p.run_dir.display().to_string(), f.slot, "gate", &f.job);
    let _ = std::fs::remove_file(out);
    let _ = std::fs::remove_file(rc);
    Ok(format!("{} → {word}", f.job.key()))
}

/// Hold the bead. A hold that could not be placed is named in the answer: the filed verdict is
/// already in, so the failure is reported, never retried.
fn hold_verdictless(
    h: &landing_pass::gateq::Hold,
    hold: impl FnOnce(&str, &str) -> Result<(), String>,
) -> String {
    match hold(&h.bead, &h.reason) {
        Ok(()) => "held (hold placed)".to_string(),
        Err(why) => format!("held ({why})"),
    }
}

/// A slot's claims go back to the inbox.
pub fn recover(p: &Ports, input: &str) -> Result<String, String> {
    let slot: usize = input
        .trim()
        .parse()
        .map_err(|_| format!("{RECOVER}: bad slot {input:?}"))?;
    queue(p).recover(slot);
    Ok(format!("slot {slot} recovered"))
}

/// One claimed file its slot does not hold goes back to the inbox.
pub fn return_claim(p: &Ports, input: &str) -> Result<String, String> {
    let sj = slot_job(input, RETURN)?;
    let (open, round_repo) = host_round_in(p.vm_state_dir);
    let yielded = deciders::gate_worker::round_holds(open, round_repo.as_deref(), &sj.job.repo)
        && !sj.job.keeps_host();
    queue(p)
        .release(sj.slot, &sj.job.repo, &sj.job.branch, &sj.job.tip)
        .map(|_| {
            if yielded {
                gave_way(p, &sj.job.bead, &sj.job.tip, &sj.job.repo);
            }
            format!("slot {} returned {}", sj.slot, sj.job.key())
        })
        .ok_or_else(|| format!("{RETURN}: slot {} does not hold {}", sj.slot, sj.job.key()))
}

/// Ask a running gate to give the host to a round.
pub fn cancel(p: &Ports, input: &str) -> Result<String, String> {
    let sj = slot_job(input, CANCEL)?;
    queue(p)
        .yield_to_round(&sj.job.bead, &sj.job.branch)
        .map_err(|why| format!("{CANCEL}: {why}"))
}

/// A sent-back bead's gate leaves the queue; one whose row is not in REWORK keeps its gate.
pub fn withdraw(p: &Ports, bead: &str) -> Result<String, String> {
    match (p.bead_state)(bead)? {
        Some(state) if state == "REWORK" => queue(p)
            .withdraw_bead(bead, &format!("{bead} is sent back: its gate is withdrawn"))
            .map(|done| format!("{bead}: {done}"))
            .map_err(|why| format!("{WITHDRAW}: {why}")),
        state => Ok(format!(
            "{bead} is {}, not sent back: its gate stays",
            state.as_deref().unwrap_or("without a row")
        )),
    }
}

pub use task_kernel::unit_env::base_env;

#[cfg(test)]
mod tests {
    use task_kernel::unit_env::leg_env;

    #[test_id(tgwmem1)]
    #[test]
    fn mem_available_is_read_in_mib_from_the_meminfo_text() {
        let text = "MemTotal:       65000000 kB\nMemAvailable:   2097152 kB\n";
        assert_eq!(crate::gate_worker::mem_available_mib(text), Some(2048));
        assert_eq!(
            crate::gate_worker::mem_available_mib("MemTotal: 1 kB\n"),
            None
        );
    }

    #[test_id(tgw7adm)]
    #[test]
    fn the_caller_a_leg_names_is_the_one_the_gate_skips_its_pool_for() {
        assert_eq!(
            deciders::gate_worker::CALLER,
            spira_config::admission::WORKER_CALLER
        );
    }

    #[test_id(tag71v7)]
    #[test]
    fn a_leg_keeps_the_variable_it_set_and_gains_the_base_it_lacks() {
        let env = leg_env(
            vec![("HOME".into(), "mine".into())],
            "rel",
            "home",
            "cfg",
            "tail",
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("HOME"), Some("mine"));
        assert_eq!(get("SPIRA_RELEASE"), Some("rel"));
        assert_eq!(get("SPIRA_TOML"), Some("cfg"));
        assert_eq!(get("PATH"), Some("rel/bin:rel/spira:tail"));
    }

    #[test_id(tydd7hm)]
    #[test]
    fn the_job_the_decider_reads_carries_the_queues_gate_owned_mark() {
        let job = landing_pass::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false)
            .with_gate_owned(true)
            .with_rounds_off_host(true);
        let read = crate::gate_worker::task_job(&job);
        assert!(read.gate_owned && read.rounds_off_host);
    }

    #[test_id(t0c0q7h)]
    #[test]
    fn a_filed_pass_carries_the_landing_commit_the_gate_merged_onto() {
        let dir = testkit::TempDir::new("gate-filing-base");
        let out_path = dir.path().join("gate.out");
        std::fs::write(&out_path, "gate: BASE=b1\ngate: VERDICT=PASS\n").unwrap();
        let job = landing_pass::gateq::Job::new("spira", "spira/sp-a", "sp-a", "t1", false);
        let q = landing_pass::gateq::GateQueue::new(dir.path());
        q.enqueue(&job).unwrap();
        q.claim(0).unwrap();
        let proc = runtime::ports::SysProc;
        let p = crate::gate_worker::Ports {
            run_dir: dir.path(),
            say: std::sync::Arc::new(|_, _| {}),
            pins: &|_| Ok(String::new()),
            units: None,
            vm_state_dir: None,
            now_ms: 0,
            proc: &proc,
            repo_root: &|_| Ok(None),
            hold: &|_, _| Ok(()),
            bead_state: &|_| Ok(None),
            gate_wait: &|_| Ok(()),
        };
        let filing = crate::gate_worker::Filing {
            slot: 0,
            job: crate::gate_worker::task_job(&job),
            rc: Some(0),
            out_path: out_path.display().to_string(),
            started_ms: 1,
            finished_ms: 2,
        };
        crate::gate_worker::complete(&p, &serde_json::to_string(&filing).unwrap()).unwrap();
        let done = q.peek_done("spira", "spira/sp-a", "t1").unwrap();
        assert_eq!(done.run.merged_onto(), Some("b1"));
    }

    #[test_id(tb7ah14)]
    #[test]
    fn the_decider_watches_the_file_a_round_takes_the_host_with() {
        use decider::{Decider, Watch};
        assert!(
            deciders::gate_worker::Decide::WATCHES.contains(&Watch::PathOrBelow {
                key: "SPIRA_ROUND_VM_STATE_DIR",
                root: decider::Root::Run,
                under: "round-vm",
                below: &[round_vm::host::SLOT_FILE],
            })
        );
    }

    #[test_id(tm8vwec)]
    #[test]
    fn the_deciders_copy_of_the_ordering_rule_agrees_with_the_gate_queues() {
        for (fix, express, priority, running, queued) in [
            (true, false, 2, 1, 5),
            (false, true, 0, 0, 9),
            (false, false, 7, 3, 1),
        ] {
            assert_eq!(
                deciders::gate_worker::order_key(fix, express, priority, running, queued),
                landing_pass::gateq::order_key(fix, express, priority, running, queued)
            );
        }
    }
}
