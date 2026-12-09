//! The /api/ops route — reads the collector's retained snapshot and serves it as JSON.
//!
//! NEVER CALLS bd, git OR A PROBE. That is health.sh's own rule and the reason the
//! collector exists: those sources cost seconds a pass and a pane that shelled out would
//! freeze on every repaint. This route reads the retained value this process holds, checks two
//! stamps, and calls systemctl once — all inside the 5-second cache.
//!
//! PARSE the snapshot; DO NOT SOURCE IT. The format is KEY='VALUE' with '\'' for an embedded
//! apostrophe. A line that does not match is skipped, never guessed at.
//!
//! A KEY ABSENT FROM THE SNAPSHOT IS ABSENT FROM THE JSON. The renderer prints ? for an absent
//! key rather than substituting 0 — a panel that reports a broken check as all-clear
//! displaces the suspicion that would have prompted a look.

use serde_json::{Map, Value};
use std::collections::HashMap;
use std::time::{Instant, SystemTime};

/// Parse a shell single-quoted value of the form `'VALUE'`, where embedded apostrophes
/// are encoded as `'\''` (close-quote, backslash-apostrophe, open-quote).
///
/// Returns `None` if the string does not begin with `'`.
/// A line that does not parse cleanly is dropped rather than guessed at.
pub fn parse_shell_value(s: &str) -> Option<String> {
    if !s.starts_with('\'') {
        return None;
    }
    let mut result = String::new();
    let mut chars = s.chars();
    chars.next(); // consume the opening '

    loop {
        match chars.next() {
            None => return None, // unterminated — malformed
            Some('\'') => {
                // Closing quote. A '\'' sequence immediately following means an embedded
                // apostrophe: the shell convention is close-quote, backslash-quote,
                // open-quote. Consume the \ and the literal ', then open the next section.
                let mut peek = chars.clone();
                if peek.next() == Some('\\') && peek.next() == Some('\'') {
                    chars.next(); // consume \
                    chars.next(); // consume ' (the literal apostrophe)
                    result.push('\'');
                    // The next char should open the next single-quoted section.
                    let mut peek2 = chars.clone();
                    if peek2.next() == Some('\'') {
                        chars.next(); // consume the opening ' of the next section
                    } else {
                        // Embedded apostrophe at the very end — valid.
                        break;
                    }
                } else {
                    // Normal end of value.
                    break;
                }
            }
            Some(c) => result.push(c),
        }
    }
    Some(result)
}

/// Parse a snapshot of KEY='VALUE' lines, or carry why there is none. Returns (data, error).
///
/// Only SP_* keys are captured. `cockpit-collect` (sp-kt4l3; formerly `spira/cockpit.sh`)
/// uses this format.
pub fn parse_env(
    snapshot: Result<String, String>,
) -> (HashMap<String, String>, Option<String>) {
    let content = match snapshot {
        Ok(s) => s,
        Err(e) => return (HashMap::new(), Some(e)),
    };

    let mut data = HashMap::new();
    for line in content.lines() {
        let Some(eq) = line.find('=') else { continue };
        let key = line[..eq].trim();
        if !key.starts_with("SP_") {
            continue;
        }
        if let Some(value) = parse_shell_value(&line[eq + 1..]) {
            data.insert(key.to_string(), value);
        }
    }
    (data, None)
}

/// The HALT and DRAIN world state, read directly from stamps — not from the snapshot.
///
/// A dead collector would render a halted world as healthy if the banner read the snapshot
/// instead of the stamps. Two file checks and one systemctl call, inside the 5-second cache.
pub struct WorldState {
    pub halted: bool,
    pub halted_since: Option<String>,
    pub halted_why: Option<String>,
    pub draining: bool,
    pub draining_age_s: Option<u64>,
    pub sentinel_active: Option<bool>,
}

pub async fn read_world_state(
    run: &str,
    instance: &str,
    units: Option<&dyn runtime::units::Units>,
) -> WorldState {
    let halted_path = format!("{run}/world.halted");
    let halted = std::path::Path::new(&halted_path).exists();
    let (halted_since, halted_why) = if halted {
        match std::fs::read_to_string(&halted_path) {
            Ok(s) => {
                let mut lines = s.lines();
                let since = lines.next().map(str::to_string);
                let why = lines
                    .find(|l| l.starts_with("why: "))
                    .map(|l| l[5..].to_string());
                (since, why)
            }
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    let draining_path = format!("{run}/world.draining");
    let draining_meta = std::fs::metadata(&draining_path);
    let draining = draining_meta.is_ok();
    let draining_age_s = draining_meta
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
        .map(|d| d.as_secs());

    // Try the instance-suffixed timer name first, then the plain one — same order health.sh uses.
    let sentinel_active = units.and_then(|u| check_sentinel(u, instance));

    WorldState {
        halted,
        halted_since,
        halted_why,
        draining,
        draining_age_s,
        sentinel_active,
    }
}

/// Whether the sentinel's timer (the instance's, else the plain one) is active, through the
/// `Units` port. A unit the manager knows nothing of reads inactive, as `is-active` said;
/// `None` when neither could be read at all.
pub fn check_sentinel(units: &dyn runtime::units::Units, instance: &str) -> Option<bool> {
    let names = [
        format!("spira-sentinel-{instance}.timer"),
        "spira-sentinel.timer".to_string(),
    ];
    let mut found_inactive = false;
    for name in &names {
        if let Ok(f) = units.facts(&runtime::units::UnitHandle::named(name)) {
            if f.state == runtime::units::UnitState::Active {
                return Some(true);
            }
            found_inactive = true;
        }
    }
    found_inactive.then_some(false)
}

/// One cached read of the ops endpoint.
pub struct OpsSnapshot {
    pub taken: Instant,
    pub obj: Map<String, Value>,
}

pub use cockpit_ops::lcview::{claim_keys, is_claim_key};

impl OpsSnapshot {
    /// `scheduler` is the `scheduler tasks` reply, `None` when there is none: it carries the
    /// loop times and says how long ago the cockpit's writer ran, which is the snapshot's age.
    pub async fn take(
        run: &str,
        broker_socket: &str,
        instance: &str,
        units: Option<&dyn runtime::units::Units>,
        scheduler: Option<&str>,
    ) -> OpsSnapshot {
        let (mut data, cockpit_error) =
            parse_env(crate::cockpit_snapshot(broker_socket).await);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        for (key, task) in cockpit_ops::health::ages::LOOP_PULSE {
            let at = scheduler.and_then(|r| spira_config::scheduler_link::last_fired_secs(r, task));
            data.insert(
                key.to_string(),
                at.map_or("?".to_string(), |t| t.to_string()),
            );
        }
        for (key, value) in data.iter_mut() {
            *value = cockpit_ops::health::ages::age_form(key, value, now);
        }
        let cockpit_age_s = spira_config::scheduler_link::cockpit_writer_overdue(scheduler, now);
        let world = read_world_state(run, instance, units).await;

        let mut obj = Map::new();
        for (k, v) in data.iter().filter(|(k, _)| !is_claim_key(k)) {
            obj.insert(k.clone(), Value::String(v.clone()));
        }
        obj.insert(
            "cockpit_env_age_s".into(),
            cockpit_age_s.map_or(Value::Null, |a| a.into()),
        );
        obj.insert(
            "cockpit_env_error".into(),
            cockpit_error.map_or(Value::Null, Value::String),
        );
        obj.insert("halted".into(), Value::Bool(world.halted));
        if let Some(s) = world.halted_since {
            obj.insert("halted_since".into(), Value::String(s));
        }
        if let Some(w) = world.halted_why {
            obj.insert("halted_why".into(), Value::String(w));
        }
        obj.insert("draining".into(), Value::Bool(world.draining));
        if let Some(age) = world.draining_age_s {
            obj.insert("draining_age_s".into(), age.into());
        }
        obj.insert(
            "sentinel_active".into(),
            world.sentinel_active.map_or(Value::Null, Value::Bool),
        );

        OpsSnapshot {
            taken: Instant::now(),
            obj,
        }
    }

    /// The body, with the claimable keys read from `claim` now; with none, they are absent
    /// and the renderer shows `?`.
    pub fn body(&self, claim: Option<&cockpit_ops::lcview::Snapshot>) -> String {
        let mut obj = self.obj.clone();
        for (k, v) in claim.map(claim_keys).unwrap_or_default() {
            obj.insert(k, Value::String(v));
        }
        serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".to_string())
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────
//
// Every assertion that something is ABSENT pairs with one showing the same check can find
// something present: a test that cannot fail when the implementation is wrong is no test.
