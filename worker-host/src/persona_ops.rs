//! `persona.ops`'s requests that touch files, the alert templates and the ledger: what the
//! scheduler asked the decider's session machine to have done, run here beside the unit manager.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use deciders::persona_ops::{BriefAsk, LedgerLine, Pause, Snapshot, NAME};
use runtime::units::UnitState;
use serde::Deserialize;

pub use deciders::persona_ops::{BRIEF, CLEANUP, INTAKE_INSTALL, LEDGER, OBSERVE};

/// The persona's rune.
pub const RUNE: &str = "ops";

const TRACE_MARK: &str = "=== spira attempt";

#[derive(Deserialize)]
struct Pinned<T> {
    cfg: BTreeMap<String, String>,
    act: T,
}

fn parse<T: serde::de::DeserializeOwned>(input: &str) -> Result<Pinned<T>, String> {
    serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))
}

fn get<'a>(cfg: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    cfg.get(k).map(String::as_str).unwrap_or("")
}

/// What the ops session's runners reach outside themselves through.
pub struct Place<'a> {
    pub run_dir: &'a Path,
    pub lc_socket: &'a Path,
    pub units: Option<&'a dyn runtime::units::Units>,
}

fn run_dir(p: &Place, cfg: &BTreeMap<String, String>) -> PathBuf {
    Some(get(cfg, "SPIRA_RUN"))
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| p.run_dir.to_path_buf())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0) // clock-safe: a ledger stamp and a pause comparison, read once per effect
}

fn lookup(cfg: &BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
    move |k: &str| {
        cfg.get(k)
            .cloned()
            .filter(|v| !v.is_empty())
            .or_else(|| spira_config::process::cfg(k).ok().filter(|v| !v.is_empty()))
    }
}

/// Every unit this task starts: its unit name with the key a glob.
fn unit_glob() -> String {
    let one = runtime::units::unit_name(NAME, "k").unwrap_or_default();
    format!("{}*", one.trim_end_matches("k.service"))
}

/// `persona.ops.observe`: the halt, the rune, the wanted sweep it is handed, the live sessions
/// (this task's own units), the drain and the account's pause.
pub fn run_observe(e: &Place, input: &str) -> Result<String, String> {
    #[derive(Default, Deserialize)]
    struct In {
        cfg: BTreeMap<String, String>,
        sweep: Option<String>,
    }
    let In { cfg, sweep } = serde_json::from_str::<In>(input).unwrap_or_default();
    let run = run_dir(e, &cfg);
    let home = spira_config::resolve::locate_home_for_process()?;
    let rune_file = home.join("runes").join(format!("{RUNE}.rune"));
    let prompt = sweep.unwrap_or_default();
    let max = u32::from(rune_file.is_file());
    let live = e
        .units
        .and_then(|u| u.list(&unit_glob()).ok())
        .map(|l| {
            l.iter()
                .filter(|d| matches!(d.state, UnitState::Active | UnitState::Activating))
                .count() as u32
        })
        .unwrap_or(0);
    let pause_file = Some(get(&cfg, "SPIRA_CAPACITY_PAUSE"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("capacity-pause"));
    let own = spira_config::process::spec()
        .ok()
        .and_then(|spec| dwarf::conf::persona_claude_config_dirs(RUNE, &spec).ok())
        .unwrap_or_default();
    let pause = match dwarf::capacity::rune_pause_state(&pause_file, RUNE, &own, now_secs()) {
        dwarf::capacity::PauseState::Open => Pause::Open,
        dwarf::capacity::PauseState::Paused { until, .. } => Pause::Paused {
            left_s: (until - now_secs()) as u64,
        },
        dwarf::capacity::PauseState::Unknown => Pause::Unknown,
    };
    let snap = Snapshot {
        halted: run.join("world.halted").exists(),
        rune_present: rune_file.is_file(),
        prompt_head: prompt.lines().next().unwrap_or("").to_string(),
        prompt: prompt.trim_end_matches('\n').to_string(),
        live,
        max,
        draining: run.join("world.draining").is_file(),
        pause,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `persona.ops.intake_install`: wires the alert templates' incident drop-ins (`release`'s
/// intake as a library); an unset `SPIRA_ALERT_GLOB` is a no-op.
pub fn run_intake_install(input: &str) -> Result<String, String> {
    let p: Pinned<serde_json::Value> = parse(input)?;
    let pattern = Some(get(&p.cfg, "SPIRA_ALERT_GLOB").to_string()).filter(|g| !g.is_empty());
    if pattern.is_none() {
        return Ok(release::intake::NO_GLOB.to_string());
    }
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let unit_dir = env("SPIRA_UNIT_DIR")
        .map(PathBuf::from)
        .or_else(|| env("XDG_CONFIG_HOME").map(|x| PathBuf::from(x).join("systemd/user")))
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config/systemd/user")))
        .ok_or("no systemd unit directory: set SPIRA_UNIT_DIR, XDG_CONFIG_HOME or HOME")?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let o = release::intake::Opts {
        unit_dir,
        pattern,
        incident: home.join("incident.sh"),
        reload: true,
    };
    match release::intake::install(
        &release::intake::RealTemplates,
        &release::systemctl::RealSystemctl::from_env(),
        &o,
    )? {
        None => Ok(release::intake::NO_GLOB.to_string()),
        Some(r) if r.unverified.is_empty() => {
            Ok(format!("{} template(s), {} wired", r.total, r.wired.len()))
        }
        Some(r) => Err(format!(
            "{} template(s), {} wired, {} unverified: {}",
            r.total,
            r.wired.len(),
            r.unverified.len(),
            r.unverified.join(" ")
        )),
    }
}

/// `persona.ops.brief`: the name, the statutes (memories over the store's socket), the two
/// brief files and the session's argv (`dwarf::ops_sweep::brief`).
pub fn run_brief(e: &Place, input: &str) -> Result<String, String> {
    let p: Pinned<BriefAsk> = parse(input)?;
    let cfg = &p.cfg;
    let home = spira_config::resolve::locate_home_for_process()?;
    let run = run_dir(e, cfg);
    let rune = dwarf::ops_sweep::rune(&home, RUNE, &lookup(cfg))?;
    let bc = dwarf::ops_sweep::BriefCfg {
        agent: get(cfg, "SPIRA_AGENT").to_string(),
        memories_cache: get(cfg, "SPIRA_MEMORIES_CACHE").to_string(),
        memories_cache_age: get(cfg, "SPIRA_MEMORIES_CACHE_AGE").parse().unwrap_or(0),
        statute_core: get(cfg, "SPIRA_STATUTE_CORE").to_string(),
        statute_core_local: get(cfg, "SPIRA_STATUTE_CORE_LOCAL").to_string(),
        prod: get(cfg, "SPIRA_PROD").to_string(),
        toml: spira_config::process::spec()?,
        capacity_pause: get(cfg, "SPIRA_CAPACITY_PAUSE").to_string(),
    };
    let lc = spira_store::lc_call::LcClient::socket(e.lc_socket);
    let memories = || {
        lc.answer(&["content", "memories", "--json"])
            .map_err(String::from)
    };
    let mut base: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    base.insert(
        "SPIRA_LC_SOCKET".to_string(),
        e.lc_socket.display().to_string(),
    );
    for k in &rune.env {
        base.insert(k.clone(), get(cfg, k).to_string());
    }
    let b = dwarf::ops_sweep::brief(
        &home,
        &run,
        &rune,
        p.act.prompt.trim_end_matches('\n'),
        &p.act.run_id,
        &bc,
        now_secs(),
        &base,
        &dwarf::escape::is_executable,
        &memories,
    )?;
    if let Some(line) = &b.pick {
        use std::io::Write;
        let line = format!(
            "{} spira: ops sweep {} {line}\n",
            dwarf::util::iso_utc(now_secs()),
            p.act.run_id
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(run.join("ops.log"))
            .and_then(|mut f| f.write_all(line.as_bytes()));
    }
    serde_json::to_string(&b).map_err(|e| e.to_string())
}

/// `persona.ops.ledger`: one line on `dwarf-ledger.log`; a done line carries the session's
/// spend from its log.
pub fn run_ledger(e: &Place, input: &str) -> Result<String, String> {
    let p: Pinned<LedgerLine> = parse(input)?;
    let run = run_dir(e, &p.cfg);
    let log = p
        .act
        .run_id
        .as_ref()
        .map(|id| run.join(format!("sweep-{RUNE}-{id}.log")));
    let done = (p.act.what == "done")
        .then(|| (p.act.rc.unwrap_or(1), p.act.detail.as_str(), log.as_deref()));
    dwarf::ops_sweep::ledger_line(
        &run,
        now_secs(),
        RUNE,
        done,
        &p.act.detail,
        p.act.why.as_deref(),
        TRACE_MARK,
    );
    if let (Some(why), Some(id)) = (&p.act.why, &p.act.run_id) {
        use std::io::Write;
        let full = p.act.error.as_deref().unwrap_or(why);
        let line = format!(
            "{} spira: ops sweep {id} harness-red: {full}\n",
            dwarf::util::iso_utc(now_secs())
        );
        return std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(run.join("ops.log"))
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .map(|_| format!("{} {RUNE} {}", p.act.what, p.act.detail))
            .map_err(|e| format!("{NAME}: ops.log: {e}"));
    }
    Ok(format!("{} {RUNE} {}", p.act.what, p.act.detail))
}

/// `persona.ops.cleanup`: removes the run's brief and name files, then prunes older sweep files.
pub fn run_cleanup(e: &Place, input: &str) -> Result<String, String> {
    let p: Pinned<Option<String>> = parse(input)?;
    let run = run_dir(e, &p.cfg);
    let id = p.act.as_deref().unwrap_or("");
    if !id.is_empty() {
        dwarf::ops_sweep::cleanup(&run, RUNE, id);
    }
    let num = |k: &str| {
        get(&p.cfg, k)
            .parse::<u32>()
            .map_err(|_| format!("{NAME}: {k} missing or not a number"))
    };
    let (days, max) = (
        num("SPIRA_OPS_SWEEP_KEEP_DAYS")?,
        num("SPIRA_RESULTS_PRUNE_MAX")?,
    );
    let gone = dwarf::ops_sweep::prune(&run, RUNE, id, days, max as usize, now_secs() as u64);
    Ok(format!(
        "cleaned; pruned {} ({} over-age left)",
        gone.removed, gone.left
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0p9s1a)]
    #[test]
    fn the_decider_reads_the_statute_refusal_and_the_brief_the_runner_writes() {
        assert_eq!(
            deciders::persona_ops::STATUTE_MISSING,
            dwarf::ops_sweep::STATUTE_MISSING
        );
        let brief = dwarf::ops_sweep::SweepBrief {
            name: "ops-unit".into(),
            sys_file: PathBuf::from("sys/dir/sys.md"),
            task_file: PathBuf::from("sys/dir/task.md"),
            log: PathBuf::from("log"),
            argv: vec!["claude".into()],
            env: vec![("K".into(), "V".into())],
            pick: Some("picked".into()),
        };
        let body = serde_json::to_string(&brief).unwrap();
        let read: deciders::persona_ops::Brief = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (read.name, read.sys_file, read.argv, read.env),
            (brief.name, brief.sys_file, brief.argv, brief.env)
        );
    }

    #[test_id(t1p9s1b)]
    #[test]
    fn a_ledger_line_the_decider_asks_for_is_read_from_the_act_beside_the_pinned_config() {
        let config = deciders::persona_ops::Config {
            interval_ms: 1,
            pinned: BTreeMap::from([("K".to_string(), "v".to_string())]),
        };
        let line = LedgerLine {
            what: "awake".into(),
            detail: "sweep".into(),
            rc: None,
            run_id: Some("r1".into()),
            why: None,
            error: None,
        };
        let input = deciders::persona_ops::pinned(&config, serde_json::to_value(&line).unwrap());
        let read: Pinned<LedgerLine> = parse(&input).unwrap();
        assert_eq!((read.cfg, read.act), (config.pinned, line));
    }

    #[test_id(t2p9s1c)]
    #[test]
    fn what_the_decider_names_is_what_the_scheduler_and_the_broker_name() {
        use deciders::persona_ops as po;
        assert_eq!(po::UNIT_START, runtime::units::UNIT_START);
        assert_eq!(po::TOPIC_CHANGED, runtime::TOPIC_CHANGED);
        assert_eq!(po::OPS_TOPIC, spira_pub::persona::OPS_TOPIC);
        assert_eq!(
            <po::Decide as decider::Decider>::TOPICS,
            [
                spira_pub::topics::WORLD_STATE,
                spira_pub::topics::STOPS,
                spira_pub::persona::OPS_TOPIC
            ]
        );
        let unit = po::UnitSpec {
            task: NAME.into(),
            key: "r1".into(),
            argv: vec!["claude".into()],
            env: vec![("K".into(), "V".into())],
            cwd: Some(PathBuf::from("sys/dir")),
        };
        let asked: runtime::units::UnitSpec =
            serde_json::from_str(&serde_json::to_string(&unit).unwrap()).unwrap();
        assert_eq!(
            (asked.task, asked.key, asked.argv, asked.env, asked.cwd),
            (unit.task, unit.key, unit.argv, unit.env, unit.cwd)
        );
    }

    #[test_id(t3p9s1d)]
    #[test]
    fn the_pass_messages_the_decider_refuses_are_the_ones_the_pass_parser_refuses() {
        for payload in [
            r#"{"state":"wanted","prompt":"p"}"#,
            r#"{"state":"nominal"}"#,
            r#"{"state":"finished","at":1}"#,
        ] {
            assert_eq!(spira_pub::persona::parse(payload), None, "{payload}");
        }
    }
}
