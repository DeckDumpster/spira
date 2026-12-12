//! What the sentinel's deciders ask a host program to run, one function for each effect: the
//! alarm and condition bookkeeping, the queue throttle's stamp, the unit starts and restarts, the
//! landing leg and the reflect leg, the questions to the Concierge, and the epic close. A runner
//! is handed where the host's run directory, store socket and unit manager are, never a task.

use std::path::Path;

use runtime::units::{self, Units};
use serde::{Deserialize, Serialize};
use spira_store::lc_call::LcClient;

/// How long a store call of a runner may take.
const STORE_MS: u64 = 5_000;
/// How long the epic close, which tells each subscriber first, may take.
const CLOSE_MS: u64 = 30_000;

/// The landing leg's key under its decider's name.
pub const LANDING_KEY: &str = "landing";
/// The task the landing leg's unit is named for: the decider that starts it.
pub const LANDING_TASK: &str = "landing-start";
/// The task the reflect leg's unit is named for.
pub const REFLECT_TASK: &str = "reflect-judge";

pub const CONTENT_LABEL: &str = "sentinel-pass.content_label";
pub const RECOMPUTE_BLOCKED: &str = "sentinel-pass.recompute_blocked";
pub const STOP_HOLDER: &str = "sentinel-pass.stop_holder";
pub const STOP_DOOMED: &str = "sentinel-pass.stop_doomed";
pub const LANDING_START: &str = "sentinel-pass.landing_start";
pub const PILGRIMAGE_CLOSE: &str = "sentinel-pass.pilgrimage_close";
pub const ASK: &str = "sentinel-pass.ask";
pub const INCIDENT_EVENT: &str = "sentinel-pass.incident_event";
pub const REFLECT: &str = "sentinel-pass.reflect";
pub const ALARM: &str = deciders::sentinel_wire::ALARM;
pub const THROTTLE: &str = deciders::sentinel_wire::THROTTLE;
pub const CONDITION: &str = deciders::host_checks_wire::CONDITION;
pub const UNIT_RESTART: &str = deciders::host_checks_wire::UNIT_RESTART;
pub const SCCACHE_NOTE: &str = deciders::host_checks_wire::SCCACHE_NOTE;
pub const DEPLOY: &str = deciders::host_checks_wire::DEPLOY;
pub const HOST_SECTION: &str = deciders::host_checks_wire::HOST_SECTION;

/// Where a runner works: the host's run directory, the store's socket and its unit manager.
pub struct Site<'a> {
    pub run_dir: &'a Path,
    pub lc_socket: &'a Path,
    pub units: Option<&'a dyn Units>,
}

fn client(site: &Site, deadline_ms: u64) -> LcClient {
    LcClient::socket(site.lc_socket).within(std::time::Duration::from_millis(deadline_ms))
}

/// What a store write's runner is handed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Write {
    pub id: String,
    pub expect: String,
    pub version: u64,
    pub kind: String,
    pub cause: String,
    pub label: String,
    pub op: String,
    pub text: String,
    /// The landing leg's `RuntimeMaxSec`, in seconds.
    #[serde(default)]
    pub max_secs: u64,
    /// The landing log's rotation: size cap in megabytes, and files kept counting the live one.
    #[serde(default)]
    pub log_cap_mb: u64,
    #[serde(default)]
    pub log_keep: u64,
    /// CHECK 1's notice and CHECK 2d's event title.
    #[serde(default)]
    pub subject: String,
    /// CHECK 1: the addresses a completion is delivered to.
    #[serde(default)]
    pub subscribers: Vec<String>,
    /// CHECK 1: the epic's child count.
    #[serde(default)]
    pub total: usize,
    /// CHECK 8: the open plan beads judgement is shown.
    #[serde(default)]
    pub ids: Vec<String>,
}

fn answer(lc: &LcClient, args: &[&str]) -> Result<String, String> {
    let r = lc.call(args).map_err(|e| e.to_string())?;
    if r.code == 0 {
        Ok(r.out)
    } else {
        Err(format!(
            "spira-lc {} exited {}: {}",
            args.first().copied().unwrap_or(""),
            r.code,
            r.why()
        ))
    }
}

fn write_of(input: &str, what: &str) -> Result<Write, String> {
    serde_json::from_str(input).map_err(|e| format!("{what}: {e}"))
}

/// The landing leg's unit under the naming rule.
fn landing_handle() -> Result<units::UnitHandle, String> {
    units::UnitHandle::of(LANDING_TASK, LANDING_KEY).map_err(|e| e.to_string())
}

/// `sentinel-pass.content_label`: a label added or removed through the store's content door.
pub fn content_label(site: &Site, input: &str) -> Result<String, String> {
    let w = write_of(input, CONTENT_LABEL)?;
    let op = if w.op == "add" { "add" } else { "remove" };
    answer(
        &client(site, STORE_MS),
        &["content", "label", op, &w.id, &w.label],
    )
}

/// `sentinel-pass.recompute_blocked` (bd `recompute-blocked`): the store's content door does
/// not serve the verb, so it is refused naming it, never a bd child.
pub fn recompute_blocked() -> Result<String, String> {
    Err(format!(
        "{RECOMPUTE_BLOCKED}: unserved — the store's content door has no `recompute-blocked` verb"
    ))
}

/// `sentinel-pass.pilgrimage_close`: CHECK 1's delivery, then the close. Every subscriber is
/// told first; one that cannot be reached leaves the epic open with a note and fails the
/// effect, so the marker drops and the next pass retries.
pub fn pilgrimage_close(site: &Site, input: &str) -> Result<String, String> {
    use sentinel::pilgrimage::{self, Address};
    let w = write_of(input, PILGRIMAGE_CLOSE)?;
    let lc = client(site, CLOSE_MS);
    let operator = spira_config::process::cfg("SPIRA_OPERATOR_ACTOR").unwrap_or_default();
    let mut failed = vec![];
    for addr in &w.subscribers {
        let delivered = match pilgrimage::address(addr, &operator) {
            Address::Operator => {
                let body = pilgrimage::note_body(&w.subject, &w.id, &w.text);
                sentinel::ask::send(&sentinel::ask::Mail {
                    mailbox: "operator",
                    from: "Pilgrimage <pilgrimage@spira>",
                    subject: &w.subject,
                    kind: "note",
                    default: "",
                    body: &body,
                    bead: "",
                    own_dedup: false,
                })
            }
            Address::Bead(id) => lc
                .call_stdin(
                    &["content", "note", &id, "--stdin", "--writer", "worker-host"],
                    &format!("{}\n{}", w.subject, w.text),
                )
                .map_err(|e| e.to_string())
                .and_then(|r| if r.code == 0 { Ok(()) } else { Err(r.why()) }),
            Address::Log => Ok(()),
            Address::Unknown(a) => Err(format!("unknown subscriber address '{a}'")),
        };
        if let Err(why) = delivered {
            failed.push(format!("{addr}: {why}"));
        }
    }
    if !failed.is_empty() {
        let _ = lc.call_stdin(
            &[
                "content",
                "note",
                &w.id,
                "--stdin",
                "--writer",
                "worker-host",
            ],
            pilgrimage::UNDELIVERED_NOTE,
        );
        return Err(format!("{}: DELIVERY FAILED — {}", w.id, failed.join("; ")));
    }
    answer(
        &lc,
        &[
            "close-epic",
            &w.id,
            &pilgrimage::close_reason(w.total, &w.subscribers),
        ],
    )
    .map(|_| w.subject.clone())
}

/// `sentinel-pass.ask`: one question to the Concierge, in-process over the mail library.
/// `subject`, `text` (the body), `cause` (the default) and `id` (the bead it is about).
pub fn ask(input: &str) -> Result<String, String> {
    let w = write_of(input, ASK)?;
    sentinel::ask::send(&concierge_question(&w)).map(|()| w.subject.clone())
}

fn concierge_question(w: &Write) -> sentinel::ask::Mail<'_> {
    sentinel::ask::Mail {
        mailbox: "concierge",
        from: "Sentinel <sentinel@spira>",
        subject: &w.subject,
        kind: "question",
        default: &w.cause,
        body: &w.text,
        bead: &w.id,
        own_dedup: true,
    }
}

/// `sentinel-pass.incident_event`: one `events.log` line, in-process; fails if it is not written.
pub fn incident_event(input: &str) -> Result<String, String> {
    let w = write_of(input, INCIDENT_EVENT)?;
    sentinel::edge::incident_event(&w.kind, &w.id, &w.subject, &w.text)
}

/// The binary that hosts CHECK 8's inference leg.
pub const REFLECT_BIN: &str = crate::NAME;

pub fn reflect_argv(bin: &std::path::Path, ids: &[String]) -> Vec<String> {
    let mut argv = vec![
        bin.to_string_lossy().into_owned(),
        sentinel::reflect::VERB.into(),
    ];
    argv.extend(ids.iter().cloned());
    argv
}

/// `sentinel-pass.reflect`: CHECK 8's inference leg as a unit (`worker-host reflect <ids>`),
/// appending to `$SPIRA_RUN/reflect.log`; one model call runs for minutes.
pub fn reflect(site: &Site, input: &str) -> Result<String, String> {
    let w = write_of(input, REFLECT)?;
    let manager = site.units.ok_or("no unit manager configured")?;
    let reflect_bin =
        spira_config::release_env::tool(REFLECT_BIN).map_err(|e| format!("{REFLECT}: {e}"))?;
    let pass_env = [
        "PATH",
        "SPIRA_RELEASE",
        "SPIRA_TOML",
        "HOME",
        "SPIRA_HOME",
        "SPIRA_RUN",
    ];
    let env = pass_env
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let argv = reflect_argv(std::path::Path::new(&reflect_bin), &w.ids);
    let unit = units::UnitSpec {
        task: REFLECT_TASK.into(),
        key: format!("reflect-{:016x}", runtime::event::fnv1a(input)),
        argv,
        env,
        cwd: None,
    };
    let props = units::UnitProps {
        output_append: Some(site.run_dir.join("reflect.log")),
        runtime_max_ms: Some((sentinel::reflect::AGENT_TIMEOUT_SECS + 60) * 1000),
        ..units::UnitProps::default()
    };
    let input =
        serde_json::to_string(&units::StartSpec { unit, props }).map_err(|e| e.to_string())?;
    units::effect(manager, units::UNIT_START, &input)
}

/// `sentinel-pass.stop_holder`: hel stops whatever still works in the bead's worktree.
pub fn stop_holder(site: &Site, input: &str) -> Result<String, String> {
    let w = write_of(input, STOP_HOLDER)?;
    let units = site.units.ok_or("no unit manager configured")?;
    sentinel::hel_verbs::stop_holder(&w.id, units)
        .map(|()| format!("stopped the holder of {}", w.id))
}

/// `sentinel-pass.stop_doomed`: both rows re-read live; one no longer WORKING on that stack, or a
/// prerequisite no longer red at that tip, is refused, a stop already pending is left alone, else the dwarf's heartbeat is asked to stop.
pub fn stop_doomed(site: &Site, input: &str) -> Result<String, String> {
    let w = write_of(input, STOP_DOOMED)?;
    let lc = client(site, STORE_MS);
    let shown: serde_json::Value = serde_json::from_str(&answer(&lc, &["show", &w.id])?)
        .map_err(|e| format!("show {}: {e}", w.id))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    let bead = &shown["bead"];
    let state = bead["state"].as_str().unwrap_or_default();
    let stacked = sentinel::model::parse_stack_tips(bead.get("stack"))
        .get(&w.label)
        .is_some_and(|t| *t == w.cause);
    if state != "WORKING" || !stacked {
        return Err(format!(
            "{} is {state}, no longer working stacked on {} at {}",
            w.id, w.label, w.cause
        ));
    }
    let prereq: serde_json::Value = serde_json::from_str(&answer(&lc, &["show", &w.label])?)
        .map_err(|e| format!("show {}: {e}", w.label))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    let red = matches!(prereq["bead"]["known_red"].as_i64(), Some(1))
        || prereq["bead"]["known_red"].as_str() == Some("1");
    if !red || prereq["bead"]["tip"].as_str() != Some(w.cause.as_str()) {
        return Err(format!("{} is no longer known red at {}", w.label, w.cause));
    }
    let run = &site.run_dir;
    if dwarf::stop::requested(run, &w.id) {
        return Ok(format!("a stop is already pending on {}", w.id));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    dwarf::stop::request(run, &w.id, &w.text, now)
}

/// `sentinel-pass.landing_start`: the landing leg as a unit under the naming rule.
pub fn landing_start(site: &Site, input: &str) -> Result<String, String> {
    let manager = site.units.ok_or("no unit manager configured")?;
    if matches!(
        manager.facts(&landing_handle()?).map(|f| f.state),
        Ok(units::UnitState::Active | units::UnitState::Activating)
    ) {
        return Err("a landing is already in flight".into());
    }
    let w = write_of(input, LANDING_START)?;
    if w.log_cap_mb > 0 {
        if let Err(err) = queue::ops::rotate_landing_log(
            site.run_dir,
            w.log_cap_mb.saturating_mul(1024 * 1024),
            w.log_keep as usize,
        ) {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!("landing.log rotation failed: {err}");
            }
        }
    }
    let landing = spira_config::release_env::tool("landing-pass")
        .map_err(|e| format!("{LANDING_START}: {e}"))?;
    let pass_env = [
        "PATH",
        "SPIRA_RELEASE",
        "SPIRA_TOML",
        "HOME",
        "SPIRA_HOME",
        "SPIRA_RUN",
        "SPIRA_DB",
        "SPIRA_REPO",
        "SPIRA_REPO_MAP",
    ];
    let env = pass_env
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let unit = units::UnitSpec {
        task: LANDING_TASK.into(),
        key: LANDING_KEY.into(),
        argv: vec![landing, "land".into()],
        env,
        cwd: None,
    };
    let props = landing_props(&w, site.run_dir);
    let input =
        serde_json::to_string(&units::StartSpec { unit, props }).map_err(|e| e.to_string())?;
    units::effect(manager, units::UNIT_START, &input)
}

/// The properties `systemd-run` gave the landing leg (`sentinel/src/dispatch.rs`):
/// `RuntimeMaxSec=SPIRA_LAND_MAXSEC` (none when it is 0) and both streams appended to
/// `$SPIRA_RUN/landing.log`, the tail the land escalation quotes.
pub fn landing_props(w: &Write, run_dir: &std::path::Path) -> units::UnitProps {
    units::UnitProps {
        runtime_max_ms: (w.max_secs > 0).then_some(w.max_secs * 1000),
        output_append: Some(run_dir.join("landing.log")),
        ..units::UnitProps::default()
    }
}

/// `sentinel-pass.alarm`: an incident raised or its held references cleared, as the deciders ask.
pub fn alarm(site: &Site, input: &str) -> Result<String, String> {
    use deciders::sentinel_wire::Alarm;
    use watchtower::incident::{self, Finding};
    let alarm: Alarm = serde_json::from_str(input).map_err(|e| format!("{ALARM}: {e}"))?;
    match alarm {
        Alarm::Raise {
            title,
            body,
            priority,
            reference,
            cause,
            if_due,
            escalates,
        } => {
            let cfg = spira_config::process::cfg;
            let mut found =
                Finding::new(&cfg("SPIRA_DB")?, &cfg("SPIRA_HOME_REPO")?, &title, &body)
                    .priority(priority)
                    .reference(&reference)
                    .cause(cause);
            found.fenrir_exempt = !escalates;
            let raised = if if_due {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                incident::alarm_if_due(site.run_dir, now, &found) != incident::AlarmOutcome::Failed
            } else {
                incident::alarm(&found)
            };
            if raised {
                Ok(reference)
            } else {
                Err(format!("{ALARM}: {reference} was not filed"))
            }
        }
        Alarm::Clear { references } => {
            let failed: Vec<String> = references
                .iter()
                .filter_map(|r| incident::clear(r).err().map(|e| format!("{r}: {e}")))
                .collect();
            if failed.is_empty() {
                Ok(format!("{} cleared", references.len()))
            } else {
                Err(format!("{ALARM}: {}", failed.join("; ")))
            }
        }
    }
}

/// `sentinel-pass.throttle`: the queue throttle's stamp written or removed, and said on its topic.
pub fn throttle(site: &Site, input: &str) -> Result<String, String> {
    let named = watchtower::process::getenv("SPIRA_THROTTLE_STAMP");
    set_stamp(
        &deciders::sentinel_wire::stamp_path(named, site.run_dir),
        input,
    )
}

fn set_stamp(stamp: &std::path::Path, input: &str) -> Result<String, String> {
    use deciders::sentinel_wire::Throttle;
    let to = spira_pub::report::Reporter {
        bus: Default::default(),
        name: "throttle".into(),
    };
    match serde_json::from_str(input).map_err(|e| format!("{THROTTLE}: {e}"))? {
        Throttle::Engage {
            since,
            depth,
            since_land_m,
        } => {
            let body = format!("since={since} depth={depth} since_land={since_land_m}m\n");
            std::fs::write(stamp, body).map_err(|e| format!("{THROTTLE}: {e}"))?;
            let said =
                serde_json::json!({"since": since, "depth": depth, "since_land_m": since_land_m});
            to.say(spira_pub::topics::QUEUE_THROTTLE, Some(&said));
            Ok("engaged".into())
        }
        Throttle::Lift => {
            match std::fs::remove_file(stamp) {
                Ok(()) => to.say(spira_pub::topics::QUEUE_THROTTLE, None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{THROTTLE}: {e}")),
            }
            Ok("lifted".into())
        }
    }
}

/// `sentinel-pass.condition`: a host check's standing condition raised unless an unfinished bead
/// holds it, or a cleared one ended with the beads that held it.
pub fn condition(site: &Site, input: &str) -> Result<String, String> {
    use deciders::host_checks_wire::{CondAct, DEDUPED, HELD, NOTED};
    use watchtower::conditions::{self, Raised};
    let act: CondAct = serde_json::from_str(input).map_err(|e| format!("{CONDITION}: {e}"))?;
    let lc = LcClient::configured()?;
    match act {
        CondAct::Raise {
            reference,
            title,
            body,
            priority,
            cause,
            ..
        } => {
            let cfg = spira_config::process::cfg;
            let f = watchtower::incident::Finding::new(
                &cfg("SPIRA_DB")?,
                &cfg("SPIRA_HOME_REPO")?,
                &title,
                &body,
            )
            .priority(priority)
            .reference(&reference)
            .cause(cause);
            Ok(match conditions::raise(&lc, &f)? {
                Raised::Noted => NOTED,
                Raised::Deduped => DEDUPED,
                Raised::Held => HELD,
            }
            .to_string())
        }
        CondAct::Clear { reference, .. } => {
            let lc_bin = spira_store::lifecycle_row::lc_bin()?;
            conditions::clear(site.run_dir, &lc, &lc_bin, &reference)?;
            Ok(format!("{reference} cleared"))
        }
    }
}

/// `sentinel-pass.unit_restart`: one unit restarted through the host's unit manager.
pub fn unit_restart(site: &Site, input: &str) -> Result<String, String> {
    let r: deciders::host_checks_wire::Restart =
        serde_json::from_str(input).map_err(|e| format!("{UNIT_RESTART}: {e}"))?;
    site.units
        .ok_or("no unit manager configured")?
        .restart(&units::UnitHandle::named(&r.unit))
        .map(|()| format!("{} restarted", r.unit))
        .map_err(|e| format!("{UNIT_RESTART}: {}: {}", r.unit, e.0))
}

/// `sentinel-pass.sccache_note`: the sccache server's health in the gate-death ledger.
pub fn sccache_note(site: &Site, input: &str) -> Result<String, String> {
    let n: deciders::host_checks_wire::SccacheNote =
        serde_json::from_str(input).map_err(|e| format!("{SCCACHE_NOTE}: {e}"))?;
    spira_config::gate_death::note_sccache(
        &spira_config::gate_death::ledger_sccache(site.run_dir),
        n.at,
        n.wedged,
        &n.named,
    );
    Ok(if n.wedged { "wedged" } else { "healthy" }.into())
}

/// `sentinel-pass.deploy`: a landing deploy retried, or a marker the release in force carries cleared.
pub fn deploy(site: &Site, input: &str) -> Result<String, String> {
    use deciders::deploy_fault_check::{Act, Answer};
    use std::path::{Path, PathBuf};
    use watchtower::deploy_fault::{self as df, Retry};
    let act: Act = serde_json::from_str(input).map_err(|err| format!("{DEPLOY}: {err}"))?;
    let r = match act {
        Act::Clear { name, dir, head } => {
            return df::clear(Path::new(&dir), site.run_dir, &name, &head)
                .map_err(|err| format!("{DEPLOY}: {err}"))
        }
        Act::Retry(r) => r,
    };
    let cfg = df::Cfg {
        release_bin: r.release_bin.clone(),
        build_timeout_secs: r.build_timeout_secs,
        releases: r.releases.as_ref().map(PathBuf::from),
        units: units::host(watchtower::process::getenv("SPIRA_SYSTEMCTL").as_deref()),
        exec: df::exec,
    };
    let tried = df::retry(
        &cfg,
        Path::new(&r.dir),
        &df::stamp_path(site.run_dir, &r.name),
        df::Attempt {
            head: &r.head,
            at: r.at,
            identity: &r.identity,
            built: cfg.releases.as_deref(),
            behind: (&r.current, &r.state, &r.repo),
            redrive: r.redrive(),
        },
    );
    let answer = match tried {
        Retry::Activated(how) => Answer::Activated(how),
        Retry::Failed(why) => Answer::Failed(why),
        Retry::Not(why) => Answer::Not(why),
    };
    serde_json::to_string(&answer).map_err(|err| format!("{DEPLOY}: {err}"))
}

/// `sentinel-pass.host_section`: the host section. The pressure band is published by the
/// scheduler, which outlives the turn.
pub fn host_section(site: &Site) -> Result<String, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    watchtower::host_real::section(site.run_dir, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use task_kernel::shape::LANDING_RUN_UNIT;

    #[test_id(t76fgkp)]
    #[test]
    fn the_reflect_leg_is_started_as_this_program_with_the_sentinels_verb_and_the_bead_ids() {
        let argv = reflect_argv(
            std::path::Path::new("r/bin/worker-host"),
            &["a".into(), "b".into()],
        );
        assert_eq!(REFLECT_BIN, crate::NAME);
        assert_eq!(
            argv,
            ["r/bin/worker-host", sentinel::reflect::VERB, "a", "b"]
        );
    }

    fn engage() -> String {
        r#"{"engage":{"since":"2026-01-01T00:00:00Z","depth":9,"since_land_m":4}}"#.into()
    }

    #[test_id(thuc0sg)]
    #[test]
    fn the_declared_landing_run_unit_is_the_one_the_landing_leg_runs_as() {
        assert_eq!(
            Ok(LANDING_RUN_UNIT.to_string()),
            units::unit_name(LANDING_TASK, LANDING_KEY).map_err(|e| e.to_string())
        );
    }

    #[test_id(tlk0w1d)]
    #[test]
    fn the_landing_start_decider_requests_the_unit_this_runner_starts_and_wakes_on_its_end() {
        use ::decider::Decider;
        use deciders::{landing_stale, landing_start};
        assert_eq!(landing_start::START, LANDING_START);
        assert_eq!(landing_start::UNIT, "spira-landing");
        assert_eq!(landing_stale::ASK, ASK);
        let ended = [spira_pub::units::topic(LANDING_RUN_UNIT)];
        assert_eq!(landing_start::Decide::TOPICS, ended);
        assert_eq!(landing_stale::Decide::TOPICS, ended);
    }

    #[test_id(trz692x)]
    #[test]
    fn an_engage_writes_the_stamp_and_a_lift_removes_it_and_a_lift_with_none_is_not_a_failure() {
        let dir = testkit::TempDir::new("throttle-stamp");
        let stamp = dir.path().join("queue-throttled");
        assert_eq!(set_stamp(&stamp, &engage()), Ok("engaged".into()));
        assert_eq!(
            std::fs::read_to_string(&stamp).unwrap(),
            "since=2026-01-01T00:00:00Z depth=9 since_land=4m\n"
        );
        assert_eq!(set_stamp(&stamp, r#""lift""#), Ok("lifted".into()));
        assert!(!stamp.exists());
        assert_eq!(set_stamp(&stamp, r#""lift""#), Ok("lifted".into()));
    }

    #[test_id(t01jdrb)]
    #[test]
    fn a_stamp_that_cannot_be_written_or_removed_fails_the_effect() {
        let dir = testkit::TempDir::new("throttle-stamp-fail");
        let stamp = dir.path().join("absent").join("queue-throttled");
        assert!(set_stamp(&stamp, &engage()).is_err());
        let held = dir.path().join("held");
        std::fs::create_dir_all(held.join("inner")).unwrap();
        assert!(set_stamp(&held, r#""lift""#).is_err());
    }

    fn site<'a>(run: &'a Path, units: Option<&'a dyn Units>) -> Site<'a> {
        Site {
            run_dir: run,
            lc_socket: run,
            units,
        }
    }

    #[test_id(tozvcmq)]
    #[test]
    fn a_unit_restart_restarts_the_named_unit_and_one_the_manager_refuses_fails_the_effect() {
        let scripted =
            units::ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        scripted.install(
            "spira-sccache.service",
            units::UnitFacts {
                state: units::UnitState::Active,
                main_pid: None,
                exit: None,
                since_ms: None,
            },
        );
        let here = Path::new("");
        let host = site(here, Some(&scripted));
        let restart = |unit: &str| {
            let r = deciders::host_checks_wire::Restart { unit: unit.into() };
            unit_restart(&host, &serde_json::to_string(&r).unwrap())
        };
        assert_eq!(
            restart("spira-sccache.service"),
            Ok("spira-sccache.service restarted".into())
        );
        assert!(restart("spira-absent.service").is_err());
        assert_eq!(
            scripted.calls(),
            [
                "restart spira-sccache.service",
                "restart spira-absent.service"
            ]
        );
        let none = site(here, None);
        let r = deciders::host_checks_wire::Restart {
            unit: "spira-sccache.service".into(),
        };
        assert!(unit_restart(&none, &serde_json::to_string(&r).unwrap()).is_err());
    }

    #[test_id(txslge7)]
    #[test]
    fn an_sccache_note_appends_its_answer_to_the_run_directorys_ledger() {
        let dir = testkit::TempDir::new("sccache-note");
        let host = site(dir.path(), None);
        let note = |at: u64, wedged: bool| {
            let n = deciders::host_checks_wire::SccacheNote {
                at,
                wedged,
                named: "spira-gate-a".into(),
            };
            sccache_note(&host, &serde_json::to_string(&n).unwrap())
        };
        assert_eq!(note(100, true), Ok("wedged".into()));
        assert_eq!(note(101, false), Ok("healthy".into()));
        let ledger =
            std::fs::read_to_string(spira_config::gate_death::ledger_sccache(dir.path())).unwrap();
        assert_eq!(
            ledger,
            "100\twedged\tspira-gate-a\n101\thealthy\tspira-gate-a\n"
        );
    }

    #[test_id(t5k340k)]
    #[test]
    fn a_deploy_clear_removes_the_marker_naming_its_head_the_stamp_and_the_blind_file() {
        let dir = testkit::TempDir::new("deploy-clear");
        let (run, repo) = (dir.path().join("run"), dir.path().join("queue/alpha"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let files = [
            repo.join("deploy-fault"),
            run.join("deploy-fault-retry.alpha"),
            run.join("deploy-fault-blind.alpha"),
        ];
        let clear = |head: &str| {
            let act = deciders::deploy_fault_check::Act::Clear {
                name: "alpha".into(),
                dir: repo.display().to_string(),
                head: head.into(),
            };
            deploy(&site(&run, None), &serde_json::to_string(&act).unwrap())
        };
        std::fs::write(&files[0], "beef01 a.service: restart failed\n").unwrap();
        for f in &files[1..] {
            std::fs::write(f, "beef01 100\n").unwrap();
        }
        assert!(clear("cafe02").is_ok());
        assert!(files[0].exists(), "a later fault's marker was cleared");
        assert!(!files[1].exists() && !files[2].exists());
        assert!(clear("beef01").unwrap().contains("marker cleared"));
        assert!(files.iter().all(|f| !f.exists()));
        assert!(clear("beef01").is_ok());
    }

    #[test_id(tdflgge)]
    #[test]
    fn the_landing_leg_has_a_runtime_cap_only_when_one_is_pinned_and_appends_to_the_landing_log() {
        let run = Path::new("run");
        let capped = landing_props(
            &Write {
                max_secs: 90,
                ..Write::default()
            },
            run,
        );
        assert_eq!(capped.runtime_max_ms, Some(90_000));
        assert_eq!(capped.output_append, Some(run.join("landing.log")));
        assert_eq!(landing_props(&Write::default(), run).runtime_max_ms, None);
    }
}
