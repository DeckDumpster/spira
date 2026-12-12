//! One pass of the program: look at what heimdall watches, decide, perform the effects and
//! carry the debounce counters to the next pass. The scheduler's own state is one more thing
//! looked at, so a scheduler that is down is a sighting, not the end of the pass.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ports::Clock;

use crate::conditions::{Conditions, Failure, LcConditions};
use crate::watch::{
    self, Act, Carry, Cfg, Clear, Snapshot, TaskStatus, Write, ALARMS, BROKER, CLEAR, FALLBACK,
    RAISE, REFRESH,
};
use spira_store::lc_call::LcClient;

pub use crate::hosted::Still;

/// The sentinel task's name in `scheduler status`.
pub const SENTINEL_TASK: &str = spira_config::scheduler_link::SENTINEL_TASK;
/// The carried debounce counters, beside the fallback document in the run directory.
pub const STATE_FILE: &str = "heimdall.state.json";
const FALLBACK_FILE: &str = "heimdall.alerts.json";

/// What a pass reaches outside its own process: every one is replaceable in a test.
pub struct Deps<'a> {
    pub clock: &'a dyn Clock,
    pub lc: &'a LcClient,
    pub bus: &'a crate::broker::Bus,
    pub run_dir: &'a Path,
    pub control: &'a Path,
    /// The operator's mail environment, or why there is none.
    pub mail: Result<mail::env::Env, String>,
    pub alarms: &'a dyn Fn(&crate::alarm::Alarms) -> Vec<String>,
    /// Where a full look pushes its run metric; none pushes nothing.
    pub metrics: Option<&'a str>,
}

/// The sentinel task's row of a `scheduler status` document. No document or no row is "cannot
/// tell", and nothing is judged stale on it.
pub fn sentinel_status(status: Option<&serde_json::Value>) -> TaskStatus {
    let row = status.and_then(|s| {
        s["tasks"]
            .as_array()?
            .iter()
            .find(|t| t["name"] == SENTINEL_TASK)
    });
    match row {
        Some(t) => TaskStatus {
            armed: t["mode"] == "act",
            next_due_ms: t["next_due_at"].as_u64(),
            effect_failures: u64::from(t["last_outcome"] == "failed"),
        },
        None => TaskStatus {
            armed: true,
            next_due_ms: None,
            effect_failures: 0,
        },
    }
}

/// `scheduler status` on the control socket; none when the scheduler does not answer.
pub fn scheduler_status(d: &Deps) -> Option<serde_json::Value> {
    runtime::socket::lc_call(d.control, &["scheduler", "status"])
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

/// Whether `status` holds no row for the sentinel.
pub fn sentinel_unread(status: Option<&serde_json::Value>) -> bool {
    status
        .and_then(|s| s["tasks"].as_array())
        .is_none_or(|rows| !rows.iter().any(|t| t["name"] == SENTINEL_TASK))
}

/// The still files of builders whose lease is live; a file left by a dead dwarf is not read.
pub fn stills(run_dir: &Path) -> Vec<Still> {
    let Ok(rd) = std::fs::read_dir(run_dir.join("dwarf")) else {
        return vec![];
    };
    let mut out: Vec<Still> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let bead = path
                .file_name()?
                .to_str()?
                .strip_suffix(".still")?
                .to_string();
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
            let since = doc["since"].as_i64()?;
            hel::reap::holder_alive(run_dir, &bead).then(|| Still {
                bead,
                command: doc["command"].as_str().unwrap_or_default().to_string(),
                since,
                command_secs: doc["command_secs"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| a.bead.cmp(&b.bead));
    out
}

/// What the loop looks like now: the sentinel task from `scheduler status` on `control`, the
/// store's heimdall conditions and gate rows, the run dir's halt and drain stamps, the builders'
/// still files and one connect to the broker. It writes nothing to the store; a store that
/// answers removes a fallback file left by an outage.
pub fn observe(d: &Deps, broker: Option<crate::broker::Reading>) -> Snapshot {
    let status = scheduler_status(d);
    let sentinel_unread = sentinel_unread(status.as_ref());
    let facts = crate::hosted::facts_runs(status.as_ref());
    let ops = LcConditions {
        client: d.lc.clone(),
    };
    let (db_reachable, conditions_unread, alert_rows, closed_rows) = match ops.list() {
        Ok(rows) => {
            let (firing, closed): (Vec<_>, Vec<_>) = rows.into_iter().partition(|c| c.firing());
            (
                true,
                false,
                firing.into_iter().map(|c| c.key).collect(),
                closed.into_iter().map(|c| (c.key, c.flaps)).collect(),
            )
        }
        Err(Failure::Saturated) => (true, true, vec![], BTreeMap::new()),
        Err(Failure::Other) => (false, false, vec![], BTreeMap::new()),
    };
    if db_reachable {
        crate::fallback::remove(&d.run_dir.join(FALLBACK_FILE));
    }
    let gate_runs = crate::gather::gate_runs(d.lc);
    Snapshot {
        sentinel: sentinel_status(status.as_ref()),
        db_reachable,
        conditions_unread,
        alert_rows,
        closed_rows,
        world_halted: d.run_dir.join("world.halted").exists(),
        world_draining: d.run_dir.join("world.draining").exists(),
        gate_runs: gate_runs.clone().unwrap_or_default(),
        gate_runs_unread: gate_runs.is_none(),
        sentinel_unread,
        facts_runs: facts.clone().unwrap_or_default(),
        facts_unread: facts.is_none(),
        stills: stills(d.run_dir),
        broker: broker.unwrap_or_else(|| crate::broker::check(d.bus)),
    }
}

fn ops(lc: &LcClient) -> LcConditions {
    LcConditions { client: lc.clone() }
}

/// What a down or returned broker owes the store and the operator.
fn broker(d: &Deps, lc: &LcClient, input: &str) -> Result<String, String> {
    let todos: Vec<crate::broker::Todo> = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let page_env = d.mail.clone().map(crate::broker::pager_env);
    let pager =
        |subject: &str, body: String| crate::broker::send_page(page_env.clone(), subject, body);
    let done = crate::broker::perform(&todos, &ops(lc), &pager, &|at| {
        reconciler_engine::clock::iso_of(at.max(0) as u64)
    });
    done.errors.iter().for_each(|e| eprintln!("heimdall: {e}"));
    serde_json::to_string(&done).map_err(|e| e.to_string())
}

/// `condition set <key> --status True`, for a raise and for a refresh.
fn raise(lc: &LcClient, input: &str) -> Result<String, String> {
    let w: Write = serde_json::from_str(input).map_err(|e| e.to_string())?;
    crate::alerts::alert_write(&ops(lc), &w.key, &w.title, &w.body)
        .map_err(|f| format!("{}: {f:?}", w.key))
}

/// `condition clear <key>`; nothing firing is success.
fn clear(lc: &LcClient, input: &str) -> Result<String, String> {
    let c: Clear = serde_json::from_str(input).map_err(|e| e.to_string())?;
    ops(lc)
        .clear(&c.key, "Cleared", &c.reason)
        .map(|()| c.key.clone())
        .map_err(|f| format!("{}: {f:?}", c.key))
}

/// The fallback document, written whole.
fn fallback(run_dir: &Path, input: &str) -> Result<String, String> {
    let doc: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    crate::fallback::write(&run_dir.join(FALLBACK_FILE), &doc)
        .map(|()| "written".into())
        .map_err(|e| e.to_string())
}

fn alarms(d: &Deps, input: &str) -> Result<String, String> {
    let alarms: crate::alarm::Alarms = serde_json::from_str(input).map_err(|e| e.to_string())?;
    serde_json::to_string(&(d.alarms)(&alarms)).map_err(|e| e.to_string())
}

fn perform(d: &Deps, act: &Act) -> Result<String, String> {
    let lc = d.lc.at_most(Duration::from_millis(act.deadline_ms));
    match act.name.as_str() {
        RAISE | REFRESH => raise(&lc, &act.input),
        CLEAR => clear(&lc, &act.input),
        FALLBACK => fallback(d.run_dir, &act.input),
        ALARMS => alarms(d, &act.input),
        BROKER => broker(d, &lc, &act.input),
        other => Err(format!("heimdall: no effect named {other}")),
    }
}

/// The carry the last pass left; none yet is a fresh one, and an unreadable file is refused, not
/// replaced, so a corrupt one cannot silently reset every debounce.
pub fn load(path: &Path) -> Result<Carry, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("{} is unreadable: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Carry::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the carry whole through a rename, so a pass cut short leaves the old or the new.
pub fn save(path: &Path, carry: &Carry) -> Result<(), String> {
    let text = serde_json::to_string(carry).map_err(|e| e.to_string())?;
    let tmp: PathBuf = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What one look found and left.
pub struct Looked {
    pub snap: Snapshot,
    pub carry: Carry,
    pub firing: usize,
    pub effects: usize,
    pub failed: usize,
}

/// One look: load the carry, observe (with the broker's reading when one was just taken), decide,
/// perform each effect, save what changed. A failed effect is reported and the look goes on; the
/// carry it decided is kept, as the scheduler's was.
pub fn look(cfg: &Cfg, d: &Deps, broker: Option<crate::broker::Reading>) -> Result<Looked, String> {
    let state = d.run_dir.join(STATE_FILE);
    let carry = load(&state)?;
    let snap = observe(d, broker);
    let (mut next, acts) = watch::decide(cfg, &carry, &snap, d.clock.now_ms())?;
    let mut failed = 0;
    for act in &acts {
        match perform(d, act) {
            Ok(body) if act.name == ALARMS => next = watch::alarms_delivered(&next, &body)?,
            Ok(body) if act.name == BROKER => next = watch::broker_done(&next, &body)?,
            Ok(_) => {}
            Err(e) => {
                failed += 1;
                eprintln!("heimdall: {}: {e}", act.name);
            }
        }
    }
    if next != carry || !state.exists() {
        save(&state, &next)?;
    }
    Ok(Looked {
        firing: next
            .keys
            .values()
            .filter(|k| watch::raised(k.phase))
            .count(),
        carry: next,
        snap,
        effects: acts.len(),
        failed,
    })
}

/// One look, reported as the program's `pass` line.
pub fn pass(cfg: &Cfg, d: &Deps) -> Result<String, String> {
    let l = look(cfg, d, None)?;
    Ok(format!(
        "{} firing, {} effects, {} failed",
        l.firing, l.effects, l.failed
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tv7x0h9)]
    #[test]
    fn a_scheduler_that_cannot_be_read_is_taken_as_armed_with_nothing_due() {
        assert_eq!(
            sentinel_status(None),
            TaskStatus {
                armed: true,
                next_due_ms: None,
                effect_failures: 0
            }
        );
    }

    #[test_id(t54pdb2)]
    #[test]
    fn the_sentinel_row_of_a_status_document_is_armed_in_act_mode_and_failed_on_a_failed_outcome() {
        let doc = serde_json::json!({"tasks":[{"name":"dead-holder-reclaim","mode":"act","next_due_at":5000,"last_outcome":"failed"}]});
        let row = sentinel_status(Some(&doc));
        assert_eq!(
            (row.armed, row.next_due_ms, row.effect_failures),
            (true, Some(5000), 1)
        );
    }

    #[test_id(t2uts79)]
    #[test]
    fn a_carry_is_reloaded_as_saved_and_a_corrupt_file_is_refused_not_replaced() {
        let dir = testkit::TempDir::new("heimdall-carry");
        let path = dir.join(STATE_FILE);
        assert_eq!(load(&path), Ok(Carry::default()));
        let mut carry = Carry::default();
        carry
            .keys
            .insert("sentinel-stale".into(), watch::KeyState::default());
        save(&path, &carry).unwrap();
        assert_eq!(load(&path), Ok(carry));
        std::fs::write(&path, "{").unwrap();
        assert!(load(&path).unwrap_err().contains("unreadable"));
    }
}
