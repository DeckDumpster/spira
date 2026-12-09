use super::Cfg;
use crate::{
    branch_guard, cpu_throttle, disk_mem, env::Env, failed_units, gate_wait, lapsed, lc,
    log::fmt_compact, seams,
};
pub struct Halt {
    pub since: String,
    pub why: Option<String>,
}

#[derive(Clone)]
pub enum Drain {
    NotDraining,
    Draining { since: String, mins: Option<i64> },
}

pub struct ThrottleState {
    pub since: Option<String>,
    pub depth: Option<String>,
    pub drain: Option<String>,
    pub override_off: bool,
}

pub struct SweepData {
    pub now: i64,
    pub env: Env,
    pub halt: Option<Halt>,
    pub drain: Drain,
    pub throttle: ThrottleState,

    pub since_land_disp: String,
    pub last_land_id: Option<String>,
    pub gate_wait: gate_wait::GateWait,
    pub gate_win_label: String,
    /// `gate.log` was read and the SUBMITTED beads were listed: only then does an empty
    /// `gate_silence` say the gate is heard from.
    pub gate_read: bool,
    /// `gate.log` held enough rows to judge: only then does an empty `gate_slow` say it is not.
    pub gate_slow_judged: bool,
    /// The pipeline probe and the dwarf ledger were read: only then does a rune missing from
    /// `idle_while_ready` say it is not idle.
    pub idle_read: bool,
    pub gate_silence: Option<gate_wait::Silence>,
    pub gate_slow: Option<gate_wait::Slow>,
    pub gate_build_p90: Option<i64>,
    pub nv_worst: i64,
    pub nv_worst_key: Option<String>,
    pub nv_win_label: String,

    pub unsent_inflight_disp: String,

    pub yield_win_label: String,
    pub yield_note: String,

    pub tmp_pct: String,
    pub disk: disk_mem::DiskMem,
    pub dwarves_live_disp: String,
    pub cpu_throttle_breach: bool,
    pub cpu_throttle_disp: String,
    pub cpu_throttle_samples: std::collections::BTreeMap<String, cpu_throttle::Sample>,
    pub failed_units: Option<Vec<String>>,
    pub failed_invocations: std::collections::BTreeMap<String, String>,
    pub failed_unit_names: String,
    pub failed_units_warn_mins: i64,

    pub czar_block: String,
    pub lapsed: lapsed::Lapsed,
    pub lapsed_now: String,

    pub guard_block: String,

    pub snap_age_disp: String,
    pub snap_age_disp_raw: String,
    pub snap_age: Option<i64>,

    pub lapsed_count_disp: String,
    pub ask_label: String,

    // Carried through for escalate.rs, computed once here to avoid a second gather pass.
    pub idle_while_ready: Vec<(String, u32, String)>, // (rune, ready, last_idle_reason)
    pub release_status: Option<String>,
    pub slow_probes: Vec<String>,
    /// Epoch seconds at which a reading above next crosses its threshold with no write: see `dues`.
    pub due_at: Vec<super::dues::Due>,
}

/// Largest counter under `dir` written within `window_s`; `window_s <= 0` reads all time.
/// Counters are cleared only by a PASS on their own branch, so a dead branch's would pin it.
fn worst_noverdict(dir: &std::path::Path, now: i64, window_s: i64) -> (i64, Option<String>) {
    let mut worst = 0i64;
    let mut key: Option<String> = None;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (worst, key);
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() || p.extension().map(|x| x == "asked").unwrap_or(false) {
            continue;
        }
        if window_s > 0
            && mtime_secs(&p)
                .map(|m| now.saturating_sub(m) > window_s)
                .unwrap_or(true)
        {
            continue;
        }
        let Ok(t) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(n) = t.trim().parse::<i64>() else {
            continue;
        };
        if n > worst {
            worst = n;
            key = p.file_name().and_then(|s| s.to_str()).map(str::to_string);
        }
    }
    (worst, key)
}

fn mtime_secs(p: &std::path::Path) -> Option<i64> {
    let md = std::fs::metadata(p).ok()?;
    let d = md
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(d.as_secs() as i64)
}

fn win_label(w: i64) -> String {
    if w <= 0 {
        "all time".to_string()
    } else if w >= 86400 {
        format!("last {}d", w / 86400)
    } else if w >= 3600 {
        format!("last {}h", w / 3600)
    } else {
        format!("last {}m", w / 60)
    }
}

fn read_first_line(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.lines().next().map(|s| s.to_string()))
}

fn read_halt(run: &std::path::Path) -> Option<Halt> {
    let stamp = run.join("world.halted");
    if !stamp.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&stamp).unwrap_or_default();
    let since = text.lines().next().unwrap_or("").to_string();
    let why = text
        .lines()
        .nth(1)
        .and_then(|l| l.strip_prefix("why: "))
        .map(|s| s.to_string());
    Some(Halt { since, why })
}

fn read_drain(run: &std::path::Path, now: i64) -> Drain {
    let stamp = run.join("world.draining");
    if !stamp.is_file() {
        return Drain::NotDraining;
    }
    let since = read_first_line(&stamp).unwrap_or_default();
    let mins = std::fs::metadata(&stamp)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|mt| mt.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (now - d.as_secs() as i64) / 60);
    Drain::Draining { since, mins }
}

/// The claimable count the claim view gives, or `?` when it is missing or stale.
fn claim_ready(view_dir: Option<&std::path::Path>, now: i64) -> String {
    let claim = view_dir.and_then(|d| {
        cockpit_ops::lcview::read_fresh_claim(d, now, cockpit_ops::lcview::scheduler_writer_age)
    });
    claim
        .map(|c| cockpit_ops::lcview::claim_keys(&c))
        .and_then(|k| k.into_iter().find(|(k, _)| k == "SP_READY"))
        .map_or_else(|| "?".to_string(), |(_, v)| v)
}

/// The gates in a day below which the p90 is not judged.
const GATE_SLOW_MIN_ROWS: usize = 20;

pub fn collect(now: i64, cfg: &Cfg) -> SweepData {
    let run = &cfg.spira_run;

    // HALT / DRAIN -------------------------------------------------------------------
    let halt = read_halt(run);
    let drain = read_drain(run, now);

    // FAILED UNITS ---------------------------------------------------------------------
    let failed_runs = failed_units::gather_runs(&*cfg.units);
    let failed_units = failed_runs
        .as_ref()
        .map(|r| r.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>());
    let failed_invocations: std::collections::BTreeMap<String, String> =
        failed_runs.unwrap_or_default().into_iter().collect();
    let cpu_cfg = cpu_throttle::Cfg {
        units: cfg.cpu_throttle_units.clone(),
        warn_pct: cfg.cpu_throttle_warn_pct,
        min_periods: cfg.cpu_throttle_min_periods,
        cgroup_root: cfg.cgroup_root.clone(),
        manager: cfg.units.clone(),
    };
    let (cpu_rows, cpu_throttle_samples) = cpu_throttle::gather(&cpu_cfg, &cfg.cpu_throttle_prev);
    let (cpu_throttle_breach, cpu_throttle_disp) =
        cpu_throttle::summarize(&cpu_rows, cfg.cpu_throttle_warn_pct);
    let failed_unit_names = failed_units.as_deref().unwrap_or(&[]).join(" ");

    // COCKPIT SNAPSHOT -------------------------------------------------------------------
    let mut env = Env::new();
    let snapshot = spira_pub::cockpit::read(&cfg.broker_socket).ok();
    let (snap_age, no_reply) =
        read_snapshot(&mut env, snapshot.as_deref(), &cfg.scheduler_socket, now);
    env.set(
        "SP_READY",
        claim_ready(cfg.cockpit_view_dir.as_deref(), now),
    );
    let snap_age_disp_raw = snap_age
        .map(|s| s.to_string())
        .unwrap_or_else(|| "?".into());
    let snap_age_disp = match snap_age {
        Some(s) if s >= cfg.snap_stale_s => {
            format!("FAULT ({s}s, stale above {}s)", cfg.snap_stale_s)
        }
        Some(s) => format!("{s}s"),
        None if no_reply => "FAULT (no last fire from the scheduler)".to_string(),
        None => "?s".to_string(),
    };

    let unsent_inflight_disp = match (
        env.raw("SP_UNSENT").and_then(|v| v.parse::<i64>().ok()),
        env.raw("SP_CLOSED_STRANDED")
            .and_then(|v| v.parse::<i64>().ok()),
    ) {
        (Some(u), Some(c)) => (u - c).to_string(),
        _ => "?".to_string(),
    };

    // LANDING FIELD ------------------------------------------------------------------
    let (since_land_disp, last_land_id) = landing_field(&cfg.lc, now);

    // GATE WAIT ------------------------------------------------------------------------
    let gate_log = std::fs::read_to_string(cfg.gate_log());
    let gate_log_text = gate_log.unwrap_or_default();
    let gw = gate_wait::compute(&gate_log_text, now, cfg.gate_window_s);
    let gate_win_label = gate_wait::window_label(cfg.gate_window_s);
    let gate_slow = gate_wait::slow(
        &gate_log_text,
        now,
        86400,
        cfg.gate_deadline_s,
        GATE_SLOW_MIN_ROWS,
    );
    let gate_slow_judged = gate_wait::judged(&gate_log_text, now, 86400, GATE_SLOW_MIN_ROWS);
    let gate_build_p90 = gate_wait::build_p90(&gate_log_text, now, 86400);
    let (gate_read, gate_silence, gate_queued) =
        read_gate_queue(run, &gate_log_text, now, cfg.gate_silence_window_s);

    // YIELD ------------------------------------------------------------------------------
    for (key, value) in strand::yield_report::report(
        &cfg.yield_dir,
        &cfg.gate_log(),
        cfg.yield_window_s.max(0) as u64,
        now.max(0) as u64,
    ) {
        env.set(key, value);
    }
    let yield_win_label = win_label(cfg.yield_window_s);
    let yield_note = match env.raw("YIELD_RECORDER") {
        Some("silent") => format!(
            "   <- the gate meter saw {} red(s) and none reached the record: THE RECORDER IS NOT RUNNING",
            env.g("YIELD_LOG_REDS")
        ),
        Some("absent") => "   <- nothing recorded here yet, and the meter has logged no reds either".to_string(),
        Some("?") | None => "   <- no positive control: the gate meter could not be read".to_string(),
        _ => String::new(),
    };

    // NO-VERDICT STREAKS -----------------------------------------------------------------
    let (nv_worst, nv_worst_key) =
        worst_noverdict(&run.join("noverdict"), now, cfg.noverdict_window_s);
    let nv_win_label = win_label(cfg.noverdict_window_s);

    // DWARVES ALIVE / IDLE-WHILE-READY -------------------------------------------------------
    let ledger_path = run.join("dwarf-ledger.log");
    let probe = seams::pipeline_probe(
        &cfg.lib_sh_dir,
        if ledger_path.is_file() {
            ledger_path.to_str()
        } else {
            None
        },
    );
    let dwarves_live_disp = match &probe {
        Some(p) => p
            .rune_counts
            .iter()
            .map(|(_, n)| *n as i64)
            .sum::<i64>()
            .to_string(),
        None => "?".to_string(),
    };
    let active_since: Vec<i64> = ["WORKING", "SUBMITTED"]
        .iter()
        .flat_map(|s| lc::beads_in(s).unwrap_or_default())
        .filter_map(|b| b.since)
        .collect();
    let idle_read = probe.is_some() && std::fs::read_to_string(&ledger_path).is_ok();
    let idle_while_ready =
        idle_while_ready_hits(&ledger_path, &probe, cfg.idle_while_ready_n, &active_since);

    // DISK / MEM / TMP ---------------------------------------------------------------------
    let tmp_pct = tmp_pct();
    let disk_cfg = disk_mem::Cfg {
        disk_warn_pct: cfg.disk_warn_pct,
        mem_warn_mb: cfg.mem_warn_mb,
    };
    let disk_pct = disk_mem::disk_root_pct();
    let mem_mb = disk_mem::mem_available_mb(&cfg.meminfo_path);
    let disk = disk_mem::render(disk_pct, mem_mb, &disk_cfg);

    // THROTTLE STAMP -----------------------------------------------------------------------
    let throttle_stamp_path = cfg.throttle_stamp();
    let (t_since, t_depth, t_drain) = if throttle_stamp_path.is_file() {
        let line = read_first_line(&throttle_stamp_path).unwrap_or_default();
        (
            extract_kv(&line, "since="),
            extract_kv(&line, "depth="),
            extract_kv(&line, "since_land=").map(|s| format!("{s}m")),
        )
    } else {
        (None, None, None)
    };
    let throttle = ThrottleState {
        since: t_since,
        depth: t_depth,
        drain: t_drain,
        override_off: cfg.queue_throttle_override == "off",
    };

    // CZAR TABLE -----------------------------------------------------------------------------
    let czar_block = czar_block(&env);

    // LAPSED DWARVES -----------------------------------------------------------------------------
    let prev_marker = std::fs::read_to_string(cfg.lapsed_marker())
        .unwrap_or_default()
        .trim()
        .to_string();
    let lapsed_now = fmt_compact(now);
    let lapsed = lapsed::read(&cfg.lapsed_dir(), &prev_marker);
    let lapsed_count_disp = match &lapsed.count {
        lapsed::Count::Known(n) => n.to_string(),
        lapsed::Count::Unknown => "?".to_string(),
    };

    // MENU / GUARD -----------------------------------------------------------------------------
    let guard_block = match seams::registry() {
        Ok(registry) => crate::deadline::call("branch guard", move || {
            branch_guard::block(&branch_guard::check(&registry))
        })
        .unwrap_or_else(|| {
            "  (unavailable — the branch guard did not answer within its deadline)".to_string()
        }),
        Err(e) => format!("  (unavailable — {e})"),
    };

    // RELEASE STATUS (for the hotfix escalation, computed here so escalate.rs need not
    // ask `release` a second time).
    let release_status = release_status();

    let due_at = super::dues::named(&super::dues::Readings {
        now,
        snap_age,
        snap_stale_s: cfg.snap_stale_s,
        drain_mins: match &drain {
            Drain::Draining { mins, .. } => *mins,
            Drain::NotDraining => None,
        },
        drain_warn_mins: cfg.drain_warn_mins,
        unsent_oldest_h: env.raw("SP_UNSENT_OLDEST_H").and_then(|v| v.parse().ok()),
        unsent_warn_h: cfg.unsent_warn_h,
        closed_oldest_h: env
            .raw("SP_CLOSED_STRANDED_OLDEST_H")
            .and_then(|v| v.parse().ok()),
        closed_warn_h: cfg.closed_stranded_warn_h,
        gate_queued,
        gate_silence_window_s: cfg.gate_silence_window_s,
        gate_slow_flips_at: gate_wait::slow_flips_at(
            &gate_log_text,
            now,
            86400,
            cfg.gate_deadline_s,
            GATE_SLOW_MIN_ROWS,
        ),
        noverdict_mtimes: if cfg.noverdict_window_s > 0 {
            noverdict_mtimes(&run.join("noverdict"))
        } else {
            vec![]
        },
        noverdict_window_s: cfg.noverdict_window_s,
    });

    SweepData {
        now,
        env,
        halt,
        drain,
        throttle,
        since_land_disp,
        last_land_id,
        gate_wait: gw,
        gate_win_label,
        gate_read,
        gate_slow_judged,
        idle_read,
        gate_silence,
        gate_slow,
        gate_build_p90,
        nv_worst,
        nv_worst_key,
        nv_win_label,
        unsent_inflight_disp,
        yield_win_label,
        yield_note,
        tmp_pct,
        disk,
        dwarves_live_disp,
        cpu_throttle_breach,
        cpu_throttle_disp,
        cpu_throttle_samples,
        failed_units,
        failed_invocations,
        failed_unit_names,
        failed_units_warn_mins: cfg.failed_units_warn_mins,
        czar_block,
        lapsed,
        lapsed_now,
        guard_block,
        snap_age_disp,
        snap_age_disp_raw,
        snap_age,
        lapsed_count_disp,
        ask_label: cfg.ask_label.clone(),
        idle_while_ready,
        release_status,
        slow_probes: crate::deadline::slow_probes(),
        due_at,
    }
}

/// `pending()` answers empty for a missing directory, so the queue counts as read only when
/// its inbox exists.
fn read_gate_queue(
    run: &std::path::Path,
    gate_log_text: &str,
    now: i64,
    window_s: i64,
) -> (bool, Option<gate_wait::Silence>, Vec<i64>) {
    if !run.join("gate-worker").join("inbox").is_dir() {
        return (false, None, vec![]);
    }
    let pending = landing_pass::gateq::GateQueue::new(run).pending();
    let queued = pending
        .iter()
        .filter(|(w, _)| matches!(w, landing_pass::gateq::Where::Inbox))
        .map(|(_, j)| (j.queued / 1_000_000_000) as i64)
        .collect();
    (
        true,
        gate_wait::silence(&pending, gate_wait::last_gate(gate_log_text), now, window_s),
        queued,
    )
}

/// The modification times of the counters `worst_noverdict` reads.
fn noverdict_mtimes(dir: &std::path::Path) -> Vec<i64> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().map(|x| x != "asked").unwrap_or(true))
        .filter_map(|p| mtime_secs(&p))
        .collect()
}

/// Minutes since the newest `LANDED` record and the bead it names; `?` and no bead when the
/// store cannot say or holds no readable landing — never `0`, which would read as "just landed".
fn landing_field(lc: &spira_store::lc_call::LcClient, now: i64) -> (String, Option<String>) {
    match lc::last_landed_on(lc) {
        Some((id, at)) => (((now - at) / 60).to_string(), Some(id)),
        None => ("?".to_string(), None),
    }
}

fn extract_kv(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let token: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// `/tmp`'s Use% as `df /tmp` printed it (`83%`), `?` when it cannot be read.
fn tmp_pct() -> String {
    crate::fsstat::usage(system_paths::TMP)
        .map_or_else(|| "?".to_string(), |u| format!("{}%", u.used_pct))
}

fn czar_row(env: &Env, label: &str, tag: &str) -> String {
    format!(
        "  {:<22} {:<22} {:<12} {}\n",
        label,
        env.g(&format!("SP_CZAR_{tag}_FIRED")),
        env.g(&format!("SP_CZAR_{tag}_BY")),
        env.g(&format!("SP_CZAR_{tag}_OUTCOME"))
    )
}

/// Per-class display of the four queue-check trigger classes, read from the `SP_CZAR_*`
/// keys `cockpit.sh`'s `czar_triggers_keys` writes. `pub(super)` so `collect::tests` can
/// assert each class renders `?` throughout when unset and is untouched by another
/// class's keys.
pub(super) fn czar_block(env: &Env) -> String {
    let mut s = format!(
        "  {:<22} {:<22} {:<12} {}\n",
        "class", "last fired", "handled by", "outcome"
    );
    s += &czar_row(env, "deadlock", "DEADLOCK");
    s += &czar_row(env, "attribution-failed", "ATTRIB");
    s += &czar_row(env, "sort-failed", "SORT");
    s.push_str(czar_row(env, "loop-stalled", "STALL").trim_end());
    s
}

/// What `release status` prints; `None` when it cannot answer.
fn release_status() -> Option<String> {
    use release::config::{process_env, Config, Flags};
    let cfg = Config::resolve(&Flags::default(), &process_env()).ok()?;
    release::activate::status(&cfg).ok()
}

/// A rune with ready work whose last N calls ALL came back "idle", no dwarf of it is
/// alive, and no bead entered WORKING/SUBMITTED since the first of those calls. Lifecycle
/// rows carry no persona, so any such transition in the window counts as the rune working.
fn idle_while_ready_hits(
    ledger_path: &std::path::Path,
    probe: &Option<seams::PipelineProbe>,
    n: usize,
    active_since: &[i64],
) -> Vec<(String, u32, String)> {
    let mut out = Vec::new();
    let Some(p) = probe else { return out };
    if !ledger_path.is_file() {
        return out;
    }
    let Ok(text) = std::fs::read_to_string(ledger_path) else {
        return out;
    };
    let lines: Vec<&str> = text.lines().collect();
    for (rune, ready) in &p.ready_by_rune {
        if *ready == 0 {
            continue;
        }
        let matching: Vec<&str> = lines
            .iter()
            .filter(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                f.len() >= 3 && f[1] == "awake" && f[2] == rune.as_str()
            })
            .cloned()
            .collect();
        if matching.len() < n {
            continue;
        }
        let last_n = &matching[matching.len() - n..];
        let reasons: Vec<String> = last_n
            .iter()
            .map(|l| l.split_whitespace().skip(3).collect::<Vec<_>>().join(" "))
            .collect();
        if p.rune_counts.iter().any(|(f, c)| f == rune && *c > 0) {
            continue;
        }
        let window_start = last_n[0]
            .split_whitespace()
            .next()
            .and_then(crate::log::parse_iso_utc);
        if let Some(start) = window_start {
            if active_since.iter().any(|at| *at >= start) {
                continue;
            }
        }
        if reasons.iter().all(|r| r == "idle") {
            out.push((
                rune.clone(),
                *ready,
                reasons.last().cloned().unwrap_or_default(),
            ));
        }
    }
    out
}

/// Reads the snapshot at `file` into `env`, every stored time as its age at `now`. Answers the
/// snapshot's age, which is the cockpit writer's (`None` with no snapshot or no answer), and
/// whether a snapshot was there that the scheduler gave no answer for.
fn read_snapshot(
    env: &mut Env,
    snapshot: Option<&str>,
    scheduler_socket: &std::path::Path,
    now: i64,
) -> (Option<i64>, bool) {
    let Some(text) = snapshot else {
        return (None, false);
    };
    let reply = (!scheduler_socket.as_os_str().is_empty())
        .then(|| {
            spira_config::scheduler_link::tasks(
                scheduler_socket,
                &cockpit_ops::health::ages::reply_tasks(),
            )
            .ok()
        })
        .flatten();
    let reply = spira_config::scheduler_link::with_cockpit_writer(reply);
    let (content, age) = cockpit_ops::health::ages::with_scheduler(text, reply.as_deref(), now);
    env.merge_lines(&content, "SP_");
    env.age_forms(now);
    (age, age.is_none())
}
