//! The sweep's readings, taken from the host: one part for each fact a decider asks for. Each
//! reading keeps its own probe cap; a reading that could not be taken is left unread, never zero.

use tower_readings::{Count, DiskMem, Drain, Halt, Lapsed, Limits, SweepData, ThrottleState};
use watchtower::sweep::dues;
use watchtower::sweep::Cfg;
use watchtower::{
    branch_guard, cpu_throttle, disk_mem, env::Env, failed_units, lapsed, lc, log::fmt_compact,
    seams,
};

/// What a fact carries of the sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    FailedUnits,
    Drain,
    Idle,
}

impl Part {
    pub fn of_fact(fact: &str) -> Option<Part> {
        use tower_readings::fact::*;
        Some(match fact {
            FAILED_UNITS => Part::FailedUnits,
            DRAIN => Part::Drain,
            IDLE => Part::Idle,
            _ => return None,
        })
    }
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

pub fn collect(
    now: i64,
    cfg: &Cfg,
    part: Part,
    prev: &std::collections::BTreeMap<String, cpu_throttle::Sample>,
) -> SweepData {
    let run = &cfg.spira_run;
    // A block that takes no part is read for no fact.
    let takes = |wanted: &[Part]| wanted.contains(&part);
    let mut out = SweepData {
        now,
        limits: Limits {
            drain_warn_mins: cfg.drain_warn_mins,
            gate_silence_window_s: cfg.gate_silence_window_s,
            idle_while_ready_n: cfg.idle_while_ready_n,
            failed_units_warn_mins: cfg.failed_units_warn_mins,
        },
        failed_units_warn_mins: cfg.failed_units_warn_mins,
        ask_label: cfg.ask_label.clone(),
        config_file: spira_config::FILE_NAME.to_string(),
        halt: read_halt(run),
        held: watchtower::incident::noted(run),
        ..SweepData::default()
    };

    // HALT / DRAIN -------------------------------------------------------------------
    let drain = read_drain(run, now);
    if takes(&[Part::Drain]) {
        out.drain = drain.clone();
    }

    // FAILED UNITS ---------------------------------------------------------------------
    if takes(&[Part::FailedUnits]) {
        let failed_runs = failed_units::gather_runs(&*cfg.units);
        let failed_units = failed_runs
            .as_ref()
            .map(|r| r.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>());
        out.failed_unit_names = failed_units.as_deref().unwrap_or(&[]).join(" ");
        out.failed_units = failed_units;
        out.failed_invocations = failed_runs.unwrap_or_default().into_iter().collect();
    }
    let mut unheard = vec![];
    if takes(&[Part::FailedUnits]) {
        let ended = watchtower::incident::ended(run, now, &*cfg.units);
        out.ended = ended.references;
        unheard = ended.next;
    }
    if takes(&[]) {
        let cpu_cfg = cpu_throttle::Cfg {
            units: cfg.cpu_throttle_units.clone(),
            warn_pct: cfg.cpu_throttle_warn_pct,
            min_periods: cfg.cpu_throttle_min_periods,
            cgroup_root: cfg.cgroup_root.clone(),
            manager: cfg.units.clone(),
        };
        let (cpu_rows, samples) = cpu_throttle::gather(&cpu_cfg, prev);
        let (breach, disp) = cpu_throttle::summarize(&cpu_rows, cfg.cpu_throttle_warn_pct);
        out.cpu_throttle_breach = breach;
        out.cpu_throttle_disp = disp;
        out.cpu_throttle_samples = samples
            .into_iter()
            .map(|(u, s)| {
                (
                    u,
                    tower_readings::Sample {
                        periods: s.periods,
                        throttled: s.throttled,
                    },
                )
            })
            .collect();
    }

    let mut env = Env::new();
    // LANDING FIELD ------------------------------------------------------------------
    if takes(&[]) {
        let (since_land_disp, last_land_id) = landing_field(&cfg.lc, now);
        out.since_land_disp = since_land_disp;
        out.last_land_id = last_land_id;
    }

    // YIELD ------------------------------------------------------------------------------
    if takes(&[]) {
        for (key, value) in strand::yield_report::report(
            &cfg.yield_dir,
            &cfg.gate_log(),
            cfg.yield_window_s.max(0) as u64,
            now.max(0) as u64,
        ) {
            env.set(key, value);
        }
        out.yield_win_label = win_label(cfg.yield_window_s);
        out.yield_note = match env.raw("YIELD_RECORDER") {
            Some("silent") => format!(
                "   <- the gate meter saw {} red(s) and none reached the record: THE RECORDER IS NOT RUNNING",
                env.g("YIELD_LOG_REDS")
            ),
            Some("absent") => "   <- nothing recorded here yet, and the meter has logged no reds either".to_string(),
            Some("?") | None => "   <- no positive control: the gate meter could not be read".to_string(),
            _ => String::new(),
        };
    }

    // NO-VERDICT STREAKS -----------------------------------------------------------------
    if takes(&[]) {
        let (worst, key) = worst_noverdict(&run.join("noverdict"), now, cfg.noverdict_window_s);
        out.nv_worst = worst;
        out.nv_worst_key = key;
        out.nv_win_label = win_label(cfg.noverdict_window_s);
    }

    // DWARVES ALIVE / IDLE-WHILE-READY -------------------------------------------------------
    if takes(&[Part::Idle]) {
        let ledger_path = run.join("dwarf-ledger.log");
        let probe = seams::pipeline_probe(
            &cfg.lib_sh_dir,
            if ledger_path.is_file() {
                ledger_path.to_str()
            } else {
                None
            },
        );
        out.dwarves_live_disp = match &probe {
            Some(p) => p
                .rune_counts
                .iter()
                .map(|(_, n)| *n as i64)
                .sum::<i64>()
                .to_string(),
            None => "?".to_string(),
        };
        let entered = ["WORKING", "SUBMITTED"]
            .map(|s| lc::beads_in(s).map(|beads| beads.iter().filter_map(|b| b.since).collect()));
        (out.idle_read, out.idle_while_ready) = idle_reading(
            &ledger_path,
            &probe,
            cfg.idle_while_ready_n,
            &entered,
            &spira_config::process::metrics_sink("source-tower"),
        );
    }

    // DISK / MEM / TMP ---------------------------------------------------------------------
    if takes(&[]) {
        out.tmp_pct = tmp_pct();
        let disk_cfg = disk_mem::Cfg {
            disk_warn_pct: cfg.disk_warn_pct,
            mem_warn_mb: cfg.mem_warn_mb,
        };
        let disk = disk_mem::render(
            disk_mem::disk_root_pct(),
            disk_mem::mem_available_mb(&cfg.meminfo_path),
            &disk_cfg,
        );
        out.disk = DiskMem {
            disk_breach: disk.disk_breach,
            disk_disp: disk.disk_disp,
            mem_breach: disk.mem_breach,
            mem_disp: disk.mem_disp,
        };
    }

    // THROTTLE STAMP -----------------------------------------------------------------------
    if takes(&[]) {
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
        out.throttle = ThrottleState {
            since: t_since,
            depth: t_depth,
            drain: t_drain,
            override_off: cfg.queue_throttle_override == "off",
        };
    }

    // LAPSED DWARVES -----------------------------------------------------------------------------
    if takes(&[]) {
        let prev_marker = std::fs::read_to_string(cfg.lapsed_marker())
            .unwrap_or_default()
            .trim()
            .to_string();
        out.lapsed_now = fmt_compact(now);
        let found = lapsed::read(&cfg.lapsed_dir(), &prev_marker);
        out.lapsed_count_disp = match &found.count {
            lapsed::Count::Known(n) => n.to_string(),
            lapsed::Count::Unknown => "?".to_string(),
        };
        out.lapsed = Lapsed {
            count: match found.count {
                lapsed::Count::Known(n) => Count::Known(n),
                lapsed::Count::Unknown => Count::Unknown,
            },
            section: found.section,
        };
    }

    // MENU / GUARD -----------------------------------------------------------------------------
    if takes(&[]) {
        out.guard_block = match seams::registry() {
            Ok(registry) => watchtower::deadline::call("branch guard", move || {
                branch_guard::block(&branch_guard::check(&registry))
            })
            .unwrap_or_else(|| {
                "  (unavailable — the branch guard did not answer within its deadline)".to_string()
            }),
            Err(e) => format!("  (unavailable — {e})"),
        };
    }

    out.due_at = dues::named(&dues::Readings {
        now,
        snap_age: None,
        snap_stale_s: cfg.snap_stale_s,
        drain_mins: match &drain {
            Drain::Draining { mins, .. } if takes(&[Part::Drain]) => *mins,
            _ => None,
        },
        drain_warn_mins: cfg.drain_warn_mins,
        gate_queued: vec![],
        gate_silence_window_s: cfg.gate_silence_window_s,
        noverdict_mtimes: if takes(&[]) && cfg.noverdict_window_s > 0 {
            noverdict_mtimes(&run.join("noverdict"))
        } else {
            vec![]
        },
        noverdict_window_s: cfg.noverdict_window_s,
    });
    out.due_at
        .extend(unheard.into_iter().map(|at| tower_readings::Due {
            at,
            reading: "a held alarm's end".into(),
        }));
    out.env = tower_readings::Env::from_pairs(env.pairs());
    out.slow_probes = watchtower::deadline::slow_probes();
    out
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
    watchtower::fsstat::usage(system_paths::TMP)
        .map_or_else(|| "?".to_string(), |u| format!("{}%", u.used_pct))
}

/// Whether the sweep could be read, and its idle-while-ready hits; a sweep that was read
/// pushes each rune's idle count.
fn idle_reading(
    ledger_path: &std::path::Path,
    probe: &Option<seams::PipelineProbe>,
    n: usize,
    entered: &[Option<Vec<i64>>],
    sink: &spira_otel::metrics::MetricsSink,
) -> (bool, Vec<(String, u32, String)>) {
    let read = probe.is_some() && std::fs::read_to_string(ledger_path).is_ok();
    let active_since: Vec<i64> = entered.iter().flatten().flatten().copied().collect();
    let hits = idle_while_ready_hits(ledger_path, probe, n, &active_since);
    let entered_read = entered.iter().all(Option::is_some);
    if let Some(p) = probe.as_ref().filter(|_| read && entered_read) {
        push_idle_ready(sink, &p.ready_by_rune, &hits);
    }
    (read, hits)
}

/// `spira_rune_idle_ready` for each rune whose ready count was read: its hit's count, else 0.
/// The zero is what ends the alarm, whose rule reads the last value pushed.
fn push_idle_ready(
    sink: &spira_otel::metrics::MetricsSink,
    ready_by_rune: &[(String, u32)],
    hits: &[(String, u32, String)],
) {
    let at = std::time::SystemTime::now();
    let series: Vec<_> = ready_by_rune
        .iter()
        .map(|(rune, _)| spira_otel::metrics::Series {
            name: "spira_rune_idle_ready".into(),
            value: hits
                .iter()
                .find(|(hit, _, _)| hit == rune)
                .map_or(0.0, |(_, ready, _)| f64::from(*ready)),
            labels: vec![("rune".into(), rune.clone())],
            at,
        })
        .collect();
    if !series.is_empty() {
        // Fire and forget: a lost count never costs the sweep its reading.
        let _ = sink.try_push_series(&series);
    }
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
            .and_then(watchtower::log::parse_iso_utc);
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

#[cfg(test)]
mod idle_reading_tests {
    use super::*;
    use spira_otel::metrics::fixture::{capture, fixture_sink_settled};
    use spira_otel::metrics::MetricsSink;

    fn probe() -> Option<seams::PipelineProbe> {
        Some(seams::probe_from(
            "rune-a rune-b",
            &|rune| u32::from(rune == "rune-b"),
            Some("rune-a 2\nrune-b 1"),
        ))
    }

    /// Both lifecycle reads answered, with nothing entered.
    fn entered() -> [Option<Vec<i64>>; 2] {
        [Some(vec![]), Some(vec![])]
    }

    /// `rune` to value of every idle sample one sweep over `ledger` pushed.
    fn pushed(ledger: &str) -> std::collections::BTreeMap<String, f64> {
        pushed_over(&probe(), ledger)
    }

    fn pushed_over(
        probe: &Option<seams::PipelineProbe>,
        ledger: &str,
    ) -> std::collections::BTreeMap<String, f64> {
        let dir = testkit::TempDir::new("idle-reading");
        let path = dir.path().join("dwarf-ledger.log");
        std::fs::write(&path, ledger).unwrap();
        let (_, samples) = capture(|sink| idle_reading(&path, probe, 3, &entered(), sink));
        samples
            .iter()
            .filter(|s| s.name == "spira_rune_idle_ready")
            .map(|s| (s.label("rune").unwrap_or_default().to_string(), s.value))
            .collect()
    }

    #[test_id(tcwv91h)]
    #[test]
    fn an_idle_sweep_pushes_each_runes_ready_work_left_idle() {
        let calls: String = ["rune-a", "rune-b"]
            .iter()
            .flat_map(|rune| {
                (0..3).map(move |m| format!("2026-01-01T00:0{m}:00Z awake {rune} idle\n"))
            })
            .collect();
        assert_eq!(
            pushed(&calls),
            [("rune-a".to_string(), 2.0), ("rune-b".to_string(), 0.0)].into()
        );
    }

    #[test_id(tw1eflb)]
    #[test]
    fn a_rune_with_no_ready_work_is_pushed_as_zero() {
        let probe = Some(seams::probe_from(
            "rune-a rune-c",
            &|_| 0,
            Some("rune-a 2\nrune-c 0"),
        ));
        let calls: String = (0..3)
            .map(|m| format!("2026-01-01T00:0{m}:00Z awake rune-a idle\n"))
            .collect();
        assert_eq!(
            pushed_over(&probe, &calls),
            [("rune-a".to_string(), 2.0), ("rune-c".to_string(), 0.0)].into()
        );
    }

    #[test_id(tp4wjcr)]
    #[test]
    fn a_sweep_with_no_ledger_pushes_nothing() {
        let dir = testkit::TempDir::new("idle-reading-none");
        let (addr, received) = fixture_sink_settled();
        let sink = MetricsSink::new(Some(&addr), "t", std::time::Duration::from_secs(5));
        let (read, _) = idle_reading(
            &dir.path().join("dwarf-ledger.log"),
            &probe(),
            3,
            &entered(),
            &sink,
        );
        assert!(!read);
        assert_eq!(received.settle(), None);
    }

    #[test_id(tzv57az)]
    #[test]
    fn a_sweep_that_could_not_read_what_entered_work_pushes_nothing() {
        let dir = testkit::TempDir::new("idle-reading-unread");
        let path = dir.path().join("dwarf-ledger.log");
        let calls: String = (0..3)
            .map(|m| format!("2026-01-01T00:0{m}:00Z awake rune-a idle\n"))
            .collect();
        std::fs::write(&path, calls).unwrap();
        let (addr, received) = fixture_sink_settled();
        let sink = MetricsSink::new(Some(&addr), "t", std::time::Duration::from_secs(5));
        let (_, hits) = idle_reading(&path, &probe(), 3, &[Some(vec![]), None], &sink);
        assert_eq!(hits.len(), 1, "the decider's hits stand: {hits:?}");
        assert_eq!(received.settle(), None);
    }
}
