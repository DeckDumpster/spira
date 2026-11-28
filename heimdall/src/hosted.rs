//! Heimdall's in-scheduler checks, for the `reconcile.heimdall` task: each cause is read from
//! what owns the fact — a sibling task's `scheduler status`, the beads mirror file's mtime,
//! the unit manager's restart counts.
//! The scheduler itself is watched from outside by the watchdog, not here. Pure: `now` and the
//! readings in, the firing set out; no clock read, no child, no file.

use std::collections::{BTreeMap, BTreeSet};

use crate::classify::Firing;
use crate::reconcile::{step_keys, Step, Trigger};
use crate::state::KeyState;

/// The readings, each from the component that owns it. Times are epoch seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readings {
    pub now: i64,
    /// The sentinel task is armed in the scheduler.
    pub sentinel_armed: bool,
    /// When the sentinel task last fired, if it ever has.
    pub sentinel_last_fired: Option<i64>,
    /// (unit, restarts in the window) for the units that remain processes.
    pub restart_alerts: Vec<(String, u64)>,
    pub mirror_age_secs: Option<u64>,
    /// A wiki is configured and holds no mirror file.
    pub mirror_missing: bool,
    pub world_halted: bool,
    pub world_draining: bool,
    /// Beads holding a lease with no live dwarf past the ghost threshold.
    pub strands: Vec<String>,
    /// Per repo, its newest gate-run rows first.
    pub gate_runs: Vec<(String, Vec<serde_json::Value>)>,
    /// Each live builder whose command tree has stopped moving.
    pub stills: Vec<Still>,
}

/// A builder's `<bead>.still` file.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Still {
    pub bead: String,
    /// The command line of the tree's newest process.
    pub command: String,
    /// When the tree last stopped moving, epoch seconds.
    pub since: i64,
    /// How long `command` had run when the file was last written.
    pub command_secs: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub pass_stale: i64,
    pub mirror_stale: i64,
    pub restart_threshold: i64,
    pub restart_window: i64,
    pub red_streak: i64,
    pub noverdict_streak: i64,
    pub still_secs: i64,
}

fn age(sec: i64) -> String {
    if sec < 120 {
        format!("{sec}s")
    } else if sec < 7200 {
        format!("{}m", sec.div_euclid(60))
    } else {
        format!("{:.1}h", sec as f64 / 3600.0)
    }
}

/// The firing causes, sorted by key.
pub fn classify(r: &Readings, th: &Thresholds) -> Vec<Firing> {
    let mut out = Vec::new();
    let mut alert = |key: String, title: String, evidence: String| out.push(Firing { key, title, evidence });
    if !r.world_halted && !r.world_draining {
        if !r.sentinel_armed {
            alert("sentinel-stale".into(), "The sentinel task is not armed in the scheduler — the loop is not being run".into(), "ARMED     no\n\nNothing is being claimed, landed, reaped or reclaimed while this holds.".into());
        } else if let Some(at) = r.sentinel_last_fired.filter(|at| r.now - at > th.pass_stale) {
            alert(
                "sentinel-stale".into(),
                format!("The Spira sentinel has not fired in {}", age(r.now - at)),
                format!("LAST FIRED {} ago\nTHRESHOLD {}s\nARMED     yes\n\nNothing is being claimed, landed, reaped or reclaimed while this holds.\nDwarves already running are unaffected and will finish.", age(r.now - at), th.pass_stale),
            );
        }
    }
    if r.mirror_missing {
        alert("mirror-stale".into(), "The beads exporter is configured but has written no mirror".into(), "WRITTEN   never: the configured wiki holds no mirror file\n\nThe mirror is the copy of the database that reaches git, review and the phone.".into());
    }
    if let Some(a) = r.mirror_age_secs.map(|a| a as i64).filter(|a| *a > th.mirror_stale) {
        alert("mirror-stale".into(), format!("The beads mirror has not been rewritten in {}", age(a)), format!("WRITTEN   {} ago\nTHRESHOLD {}\n\nThe mirror is the copy of the database that reaches git, review and the phone.", age(a), age(th.mirror_stale)));
    }
    if !r.strands.is_empty() {
        alert("lease-unreclaimed".into(), format!("{} bead(s) hold a lease with no live dwarf", r.strands.len()), format!("--- ghosts ---\n{}", r.strands.iter().map(|s| format!("  {s}")).collect::<Vec<_>>().join("\n")));
    }
    for (unit, delta) in &r.restart_alerts {
        if (*delta as i64) <= th.restart_threshold {
            continue;
        }
        alert(
            format!("restart-loop:{unit}"),
            format!("{unit} restarted {delta} time(s) in the last {}", age(th.restart_window)),
            format!("UNIT      {unit}\nRESTARTS  {delta} in this {} window (threshold {})\n\nA unit that restarts forever never reaches 'failed' — incident intake misses it.", age(th.restart_window), th.restart_threshold),
        );
    }
    for (repo, rows) in &r.gate_runs {
        if let Some(s) = crate::streak::find(rows, th.red_streak.max(0) as usize) {
            out.push(crate::streak::firing(repo, &s));
        }
        if let Some(s) = crate::streak::find_noverdict(rows, th.noverdict_streak.max(0) as usize) {
            out.push(crate::streak::firing_noverdict(repo, &s));
        }
    }
    for Still { bead, command, since, command_secs } in &r.stills {
        if r.now - since > th.still_secs {
            let (running, silent) = (age(*command_secs), age(r.now - since));
            out.push(Firing {
                key: format!("builder-still:{bead}"),
                title: format!("{bead}: `{command}` has run {running} and its command tree has written nothing for {silent}"),
                evidence: format!("BEAD      {bead}\nCOMMAND   {command}\nRUNNING   {running}\nNO OUTPUT {silent}\nTHRESHOLD {}s\n\nThe lease renews while this holds, so only this alert says the session is not moving.", th.still_secs),
            });
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// One pass of the debounce machine over `firing`, with the counters saturated at their
/// thresholds: only `seen >= confirm` and `unseen >= clear` are ever read, so a steady key
/// leaves its state unchanged pass after pass instead of counting forever.
pub fn step(now: i64, confirm: i64, clear_n: i64, refresh: i64, db_reachable: bool, firing: &[Firing], prior: &BTreeMap<String, KeyState>) -> Vec<Step> {
    let keys: BTreeSet<String> = firing.iter().map(|f| f.key.clone()).collect();
    let mut steps = step_keys(now, confirm, clear_n, refresh, db_reachable, &keys, prior);
    for s in &mut steps {
        s.counters.seen = s.counters.seen.min(confirm.max(1));
        s.counters.unseen = s.counters.unseen.min(clear_n.max(1));
    }
    steps
}

/// Whether any step raises: what a pass with an unreachable store must not attempt.
pub fn raises(steps: &[Step]) -> Vec<String> {
    steps.iter().filter(|s| s.trigger == Trigger::ConfirmRaise).map(|s| s.key.clone()).collect()
}

/// An alert's description with its first-seen time already rendered (`when`), so no clock or
/// zone library is needed to write it.
pub fn body_at(key: &str, when: &str, flaps: i64, evidence: &str) -> String {
    crate::alerts::body_with(key, when, flaps, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-ops-detection-remediation-18
    #[test_id(tzteh3r)]
    #[test]
    fn a_no_verdict_streak_fires_at_the_configured_count() {
        let row = |b: &str| serde_json::json!({ "bead": b, "status": "NO_VERDICT", "reason": "x" });
        let rows = vec![row("a"), row("b"), row("c")];
        let keys = |n: i64| {
            let th = Thresholds { noverdict_streak: n, ..TH };
            let r = Readings { gate_runs: vec![("spira".into(), rows.clone())], ..Readings::default() };
            classify(&r, &th).into_iter().map(|f| f.key).filter(|k| k.starts_with("gate-")).collect::<Vec<_>>()
        };
        assert_eq!(keys(3), vec!["gate-noverdict-streak/spira".to_string()]);
        assert!(keys(4).is_empty());
    }

    fn still(bead: &str, command: &str, since: i64, command_secs: i64) -> Still {
        Still { bead: bead.into(), command: command.into(), since, command_secs }
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(tcu8d3n)]
    #[test]
    fn a_silent_builder_past_the_threshold_fires_naming_the_command_and_both_ages() {
        let binary = "target/debug/deps/spira_runtime-0123456789abcdef --lib";
        let r = Readings { now: 10_000, sentinel_armed: true, stills: vec![still("sp-a", binary, 10_000 - 960, 1_860), still("sp-b", "x", 9_900, 100)], ..Readings::default() };
        let f = classify(&r, &Thresholds { still_secs: 900, ..TH });
        assert_eq!(f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), ["builder-still:sp-a"]);
        assert_eq!(f[0].title, format!("sp-a: `{binary}` has run 31m and its command tree has written nothing for 16m"));
        for line in ["BEAD      sp-a", &format!("COMMAND   {binary}"), "RUNNING   31m", "NO OUTPUT 16m", "THRESHOLD 900s"] {
            assert!(f[0].evidence.lines().any(|l| l == line), "{line}: {f:?}");
        }
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(tl11iup)]
    #[test]
    fn the_threshold_measures_the_silence_not_the_commands_age() {
        let r = Readings { now: 10_000, sentinel_armed: true, stills: vec![still("sp-a", "cargo test", 10_000 - 600, 3_000)], ..Readings::default() };
        assert_eq!(classify(&r, &Thresholds { still_secs: 900, ..TH }), []);
    }

    const TH: Thresholds = Thresholds { pass_stale: 900, mirror_stale: 90_000, restart_threshold: 5, restart_window: 3600, red_streak: 4, noverdict_streak: 4, still_secs: 180 };

    // covers: UC-ops-detection-remediation-18
    #[test_id(tg86ckg)]
    #[test]
    fn a_stale_sentinel_fires_unless_the_world_is_halted() {
        let r = Readings { now: 10_000, sentinel_armed: true, sentinel_last_fired: Some(1_000), ..Readings::default() };
        assert_eq!(classify(&r, &TH).iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), ["sentinel-stale"]);
        assert!(classify(&Readings { world_halted: true, ..r.clone() }, &TH).is_empty());
        assert!(classify(&Readings { sentinel_last_fired: Some(9_500), ..r }, &TH).is_empty());
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(ttles2m)]
    #[test]
    fn a_missing_mirror_fires_mirror_stale() {
        let r = Readings { world_halted: true, mirror_missing: true, ..Readings::default() };
        let f = classify(&r, &TH);
        assert_eq!(f.iter().map(|f| (f.key.as_str(), f.title.as_str())).collect::<Vec<_>>(), [("mirror-stale", "The beads exporter is configured but has written no mirror")]);
    }

    #[test_id(tnk5fnw)]
    #[test]
    fn a_steady_firing_key_stops_counting_at_its_threshold() {
        let f = vec![Firing { key: "k".into(), title: "t".into(), evidence: String::new() }];
        let mut prior = BTreeMap::new();
        for _ in 0..5 {
            let s = step(100, 2, 2, 3600, true, &f, &prior);
            prior.insert("k".into(), s[0].on_success(100));
        }
        assert_eq!(prior["k"].seen, 2);
        assert_eq!(prior["k"].state, "firing");
    }
}
