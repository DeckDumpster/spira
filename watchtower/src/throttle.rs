//! `--throttle-check` — admission gate for the task pool, called by the sentinel on every
//! pass. Two inputs, two outputs (watchtower.sh's own comment, kept verbatim as the
//! contract):
//!
//!   depth >= DEPTH_AT AND drain active  -> write stamp (throttle engaged, pool held at 0)
//!   depth >= DEPTH_AT AND drain zero    -> escalate WITHOUT writing stamp (stall, not capacity)
//!
//! Throttling a stalled queue delays repairs rather than reducing load — wrong answer every
//! time, which is why the two branches are kept as separate, named outcomes below rather
//! than folded into one "over threshold" case.

use crate::git;
use crate::incident::{self, Finding};
use crate::lc;
use crate::log::log;
use std::path::Path;

pub struct Cfg {
    pub depth_at: i64,
    pub release_at: i64,
    pub stall_mins: i64,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            depth_at: 16,
            release_at: 8,
            stall_mins: 50,
        }
    }
}

/// Depth: CERTIFIED beads whose branch still exists AND whose tip is not yet an ancestor of
/// the land ref. Stale rows (branch gone, or tip already merged) do not count. `None` is
/// spira-lc unreachable — the caller must not read it as an empty queue.
pub fn compute_depth(repo: Option<&str>, land_ref: Option<&str>) -> Option<i64> {
    let rows = lc::beads_in("CERTIFIED")?;
    Some(live_unlanded(
        &rows,
        |id| git::ref_exists(repo, &format!("refs/heads/spira/{id}")),
        |tip| land_ref.is_some_and(|l| git::is_ancestor(repo, tip, l)),
    ))
}

fn live_unlanded(
    rows: &[lc::BeadRow],
    branch_exists: impl Fn(&str) -> bool,
    on_land_ref: impl Fn(&str) -> bool,
) -> i64 {
    rows.iter()
        .filter(|b| branch_exists(&b.id))
        .filter(|b| b.tip.is_empty() || b.tip == "none" || !on_land_ref(&b.tip))
        .count() as i64
}

/// Minutes since the most recent LANDED bead, or `None` ("?" — drain unknown, treated as
/// drain zero, never as "nothing to drain").
pub fn minutes_since_last_landed(now: i64) -> Option<i64> {
    lc::last_landed().map(|(_, at)| (now - at) / 60)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Primary {
    /// depth >= depth_at, drain active (since_land known and below stall_mins).
    HighDepthDrainOk { already_throttled: bool },
    /// depth >= depth_at, drain not active (`?` or >= stall_mins) — a queue fault.
    HighDepthDrainZero,
    /// Was throttled, depth has dropped below release_at.
    Lift,
    /// Neither branch: log the current state, nothing to do.
    NoAction { throttled: bool },
}

/// The pure decision over already-gathered numbers — no IO, table-tested against the exact
/// scenarios of the admission throttle (critical pair, hysteresis, stale-CERTIFIED
/// filtering happens before this in `compute_depth`).
pub fn decide(depth: i64, since_land: Option<i64>, already_throttled: bool, cfg: &Cfg) -> Primary {
    let drain_ok = since_land.map(|m| m < cfg.stall_mins).unwrap_or(false);
    if depth >= cfg.depth_at {
        if drain_ok {
            Primary::HighDepthDrainOk { already_throttled }
        } else {
            Primary::HighDepthDrainZero
        }
    } else if already_throttled && depth < cfg.release_at {
        Primary::Lift
    } else {
        Primary::NoAction {
            throttled: already_throttled,
        }
    }
}

pub fn disp(v: Option<i64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
}

pub struct Ctx<'a> {
    pub run: &'a Path,
    pub db: &'a str,
    pub home_repo: &'a str,
    pub stamp: &'a Path,
    pub override_off: bool,
    pub repo: Option<&'a str>,
    pub land_ref: Option<&'a str>,
    /// Where the throttle's set and lift are said.
    pub bus: spira_pub::report::Bus,
}

/// The throttle's set (`Some`) or lift (`None`) on [`spira_pub::topics::QUEUE_THROTTLE`].
fn say(ctx: &Ctx, value: Option<serde_json::Value>) {
    let to = spira_pub::report::Reporter {
        bus: ctx.bus.clone(),
        name: "throttle".into(),
    };
    to.say(spira_pub::topics::QUEUE_THROTTLE, value.as_ref());
}

/// Ends each `incident:queue-throttle-<name>` alarm the intake holds.
fn end(ctx: &Ctx, names: &[&str]) {
    incident::clear_ended(ctx.run, |r| {
        r.strip_prefix("incident:queue-throttle-")
            .is_some_and(|n| names.contains(&n))
    });
}

/// Gathers, decides and performs the side effects (stamp write/remove, incident filing),
/// logging exactly the lines the bash logged. `world.halted` is checked by the caller
/// (`main.rs`) — shared by all four checks.
pub fn run(now: i64, cfg: &Cfg, ctx: &Ctx) {
    if ctx.override_off {
        if std::fs::remove_file(ctx.stamp).is_ok() {
            say(ctx, None);
            log("watchtower: throttle-check — override=off, admission not throttled");
        }
        end(ctx, &["engaged", "stall", "lifted"]);
        return;
    }

    let Some(depth) = compute_depth(ctx.repo, ctx.land_ref) else {
        log("watchtower: throttle-check skipped — spira-lc is unreachable, depth unknown");
        return;
    };
    judge(depth, minutes_since_last_landed(now), cfg, ctx);
}

/// The verdict over the gathered depth and drain, with its side effects.
fn judge(depth: i64, since_land: Option<i64>, cfg: &Cfg, ctx: &Ctx) {
    let already_throttled = ctx.stamp.is_file();

    let decided = decide(depth, since_land, already_throttled, cfg);
    match decided {
        Primary::HighDepthDrainOk { .. } => end(ctx, &["stall", "lifted"]),
        Primary::HighDepthDrainZero => {}
        Primary::Lift => end(ctx, &["engaged", "stall"]),
        Primary::NoAction { throttled: true } => end(ctx, &["stall"]),
        // The lift is said once; the next quiet pass ends it.
        Primary::NoAction { throttled: false } => end(ctx, &["engaged", "stall", "lifted"]),
    }
    match decided {
        Primary::HighDepthDrainOk {
            already_throttled: true,
        } => {
            log(&format!(
                "watchtower: throttle-check — still throttled (depth={}>={})",
                depth, cfg.depth_at
            ));
        }
        Primary::HighDepthDrainOk {
            already_throttled: false,
        } => {
            let since_land_m = since_land.unwrap_or(0);
            let since = crate::log::now_iso();
            let body = format!("since={since} depth={depth} since_land={since_land_m}m\n");
            if std::fs::write(ctx.stamp, body).is_ok() {
                say(
                    ctx,
                    Some(
                        serde_json::json!({"since": since, "depth": depth, "since_land_m": since_land_m}),
                    ),
                );
            }
            log(&format!(
                "watchtower: throttle engaged — depth={}>={}, since_land={}m",
                depth, cfg.depth_at, since_land_m
            ));
            let body = format!(
                "Queue admission throttled: CERTIFIED depth {} (threshold: {} branches), last landing {}m ago.\n\nBuilders are held; Ops, groomer, and other lanes continue.\n\nEngages when depth >= {} AND drain active (< {}m since landing).\nLifts when depth < {}.\nOverride: SPIRA_QUEUE_THROTTLE_OVERRIDE=off in {toml}\n",
                depth, cfg.depth_at, since_land_m, cfg.depth_at, cfg.stall_mins, cfg.release_at,
                toml = spira_config::FILE_NAME
            );
            let f = Finding::new(
                ctx.db,
                ctx.home_repo,
                &format!(
                    "QUEUE THROTTLED: depth {}, drain {}m since landing",
                    depth, since_land_m
                ),
                &body,
            )
            .priority(2)
            .reference("incident:queue-throttle-engaged")
            .cause("throttle-engaged");
            incident::alarm(&f);
            log("watchtower: throttle-engage escalation filed");
        }
        Primary::HighDepthDrainZero => {
            log(&format!(
                "watchtower: throttle-check — depth={}>={} but since_land={}m>={}m stall — not throttling (fault)",
                depth, cfg.depth_at, disp(since_land), cfg.stall_mins
            ));
            if !already_throttled {
                let body = format!(
                    "Queue depth {} above throttle threshold ({}) but drain has been zero for {}m (stall threshold: {}m).\n\nThis is a QUEUE FAULT, not a capacity condition. Throttling builders delays repairs.\nInvestigate: landing loop, batch CI, gate status.\n",
                    depth, cfg.depth_at, disp(since_land), cfg.stall_mins
                );
                let f = Finding::new(
                    ctx.db,
                    ctx.home_repo,
                    &format!(
                        "QUEUE: deep+stalled (depth {}, no landings for {}m)",
                        depth,
                        disp(since_land)
                    ),
                    &body,
                )
                .priority(1)
                .reference("incident:queue-throttle-stall")
                .cause("throttle-stall");
                incident::alarm(&f);
            }
        }
        Primary::Lift => {
            if std::fs::remove_file(ctx.stamp).is_ok() {
                say(ctx, None);
            }
            log(&format!(
                "watchtower: throttle lifted — depth={}<{}",
                depth, cfg.release_at
            ));
            let body = format!(
                "Queue throttle lifted: CERTIFIED depth now {} (below release threshold {}).\n\nBuilder admission is no longer throttled.\n",
                depth, cfg.release_at
            );
            let f = Finding::new(
                ctx.db,
                ctx.home_repo,
                &format!("QUEUE THROTTLE LIFTED: depth {}", depth),
                &body,
            )
            .priority(2)
            .reference("incident:queue-throttle-lifted")
            .cause("throttle-lifted");
            incident::alarm(&f);
            log("watchtower: throttle-lift escalation filed");
        }
        Primary::NoAction { throttled: false } => {}
        Primary::NoAction { throttled: true } => {
            log(&format!(
                "watchtower: throttle-check — throttled (depth={} since_land={}m)",
                depth,
                disp(since_land)
            ));
        }
    }
}
