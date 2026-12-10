//! What `watch.off_box` decides: whether the control store's newest off-box revision has fallen
//! behind, measured from what was uploaded, so a stalled stager, a stalled uploader and a refused
//! key all page alike. The store's head and its oldest unshipped revision arrive as the
//! `ship-status` fact; the ship directory's marker, last drain and staged snapshots are the
//! observe's answer. It does no input or output: the observe is `worker-host`'s.
//!
//! Red when the oldest unshipped revision is past `shipped` and has waited longer than
//! `SPIRA_LC_SHIP_MAX_AGE_SECS` with the last revlog drain refused, or longer than the shipper's
//! worst healthy cycle with none; separately, when the oldest staged snapshot is older than
//! `SPIRA_LC_SHIP_SNAPSHOT_SECS`. A failed observe neither makes nor clears a RED; blind past the
//! freshness bound it says `CANNOT TELL` once. Each standing RED is held on `watch/off-box/all`.

use conditions::{carried, resend, Change, Standing, Watching};
use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values,
    PUBLISH,
};
use serde::{Deserialize, Serialize};
use watcher_pure::iso8601::stamp;

pub const NAME: &str = "watch.off_box";
pub const STREAM: &str = "watch.off_box";
pub const TICK: &str = "watch.off_box.tick";
pub const STATE: &str = "watch.off_box.state";
pub const HEARD: &str = "watch.off_box.heard";
pub const OBSERVE: &str = "watch.off_box.observe";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];
pub const URL_KEY: &str = "SPIRA_LC_BACKUP_URL";
pub const DIR_KEY: &str = "SPIRA_LC_SHIP_DIR";
pub const MAX_AGE_KEY: &str = "SPIRA_LC_SHIP_MAX_AGE_SECS";
pub const SNAPSHOT_KEY: &str = "SPIRA_LC_SHIP_SNAPSHOT_SECS";
pub const SHIP_KEY: &str = "SPIRA_LC_SHIP_SECS";
pub const KEYS: &[&str] = &[
    URL_KEY,
    DIR_KEY,
    MAX_AGE_KEY,
    SNAPSHOT_KEY,
    SHIP_KEY,
    "SPIRA_RUN",
];
pub const ROW: &str = "off-box";
/// The fact the served store answers `ship-status` with.
pub const SHIP_STATUS: &str = "ship-status";
/// The shortest time between two looks.
pub const CADENCE_MS: u64 = 15_000;
pub const OBSERVE_DEADLINE_MS: u64 = 10_000;
/// The longest one upload may take: the shipper's put deadline.
pub const PUT_DEADLINE_S: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_age_s: u64,
    pub snapshot_s: u64,
    /// The longest a revision may wait through a healthy cycle: one upload, one staging period and two
    /// shipper ticks.
    pub cycle_s: u64,
}

/// The shipper's worst healthy cycle, in seconds, for the configured freshness bound and ship
/// tick: a run is staged at most once per quarter of the bound, never more often than a tick,
/// counted in milliseconds as the shipper counts it.
pub fn cycle_s(max_age_s: u64, ship_s: u64) -> u64 {
    let stage_s = ship_s.max(max_age_s / 4).saturating_mul(1_000) / 1_000;
    PUT_DEADLINE_S
        .saturating_add(stage_s)
        .saturating_add(ship_s.saturating_mul(2))
}

/// The oldest revision not yet off-box, and when lc-serve's shipper first saw it waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unshipped {
    pub rev: u64,
    pub since_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShipHead {
    pub head: u64,
    pub oldest_unshipped: Option<Unshipped>,
}

impl ShipHead {
    /// lc-serve's `ship-status` answer. One with no `oldest_unshipped` comes from a process that
    /// ships nothing, which cannot say that nothing is waiting.
    pub fn parse(text: &str) -> Result<ShipHead, String> {
        let said: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("ship-status: {e}: {text}"))?;
        let head = said["head"]
            .as_u64()
            .ok_or_else(|| format!("ship-status: no head in {text}"))?;
        let waiting = said
            .get("oldest_unshipped")
            .ok_or_else(|| format!("ship-status: no oldest_unshipped in {text}"))?;
        let oldest_unshipped = serde_json::from_value(waiting.clone())
            .map_err(|e| format!("ship-status: oldest_unshipped: {e}: {text}"))?;
        Ok(ShipHead {
            head,
            oldest_unshipped,
        })
    }
}

/// What the observe reads of the ship directory: `NoDestination` with `SPIRA_LC_BACKUP_URL`
/// empty. A `shipped` that is absent or unparsable is the observe's error, never revision 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shipped {
    NoDestination,
    Seen {
        shipped: u64,
        shipped_at_ms: u64,
        /// The error a *revlog* drain recorded in `last-drain.json`.
        last_error: Option<String>,
        /// The mtime of the oldest object in `queue/snapshot`; `None` with none staged.
        oldest_snapshot_ms: Option<u64>,
    },
}

/// The ship directory and the store's head together, as a turn decides from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Snapshot {
    NoDestination,
    Seen {
        head: u64,
        oldest_unshipped: Option<Unshipped>,
        shipped: u64,
        shipped_at_ms: u64,
        last_error: Option<String>,
        oldest_snapshot_ms: Option<u64>,
    },
}

/// The observe's answer joined with the turn's `ship-status`; the directory is read first, so
/// with no destination the head is not wanted.
pub fn joined(shipped: Shipped, facts: Result<&Facts, &str>) -> Result<Snapshot, String> {
    let Shipped::Seen {
        shipped,
        shipped_at_ms,
        last_error,
        oldest_snapshot_ms,
    } = shipped
    else {
        return Ok(Snapshot::NoDestination);
    };
    let ShipHead {
        head,
        oldest_unshipped,
    } = ShipHead::parse(facts?.read(SHIP_STATUS)?)?;
    Ok(Snapshot::Seen {
        head,
        oldest_unshipped,
        shipped,
        shipped_at_ms,
        last_error,
        oldest_snapshot_ms,
    })
}

/// `blind_since_ms` is when the observe began failing; `red`, `snapshot_red` and `blind_red` are
/// the crossings already paged. All are rows, so a restart neither repeats a page nor resets a
/// clock; the wait clock is lc-serve's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub blind_since_ms: Option<u64>,
    pub red: bool,
    pub snapshot_red: bool,
    pub blind_red: bool,
    pub watch: Watching,
}

/// When to look again after `snap`, given the carry `decide` made from it: the first moment a
/// condition not yet paged could cross; `None` with nothing to wait for.
fn next_look_ms(
    snap: &Result<Snapshot, String>,
    carry: &Carry,
    cfg: &Config,
    now_ms: u64,
) -> Option<u64> {
    let Ok(Snapshot::Seen {
        shipped,
        oldest_unshipped,
        oldest_snapshot_ms,
        last_error,
        ..
    }) = snap
    else {
        if matches!(snap, Ok(Snapshot::NoDestination)) {
            return None;
        }
        if carry.blind_red {
            return None;
        }
        return carry.blind_since_ms.map(|since| {
            since
                .saturating_add(cfg.max_age_s.saturating_mul(1_000))
                .saturating_add(1)
                .max(now_ms + 1)
        });
    };
    let limit_s = if last_error.is_some() {
        cfg.max_age_s
    } else {
        cfg.cycle_s
    };
    let waiting = oldest_unshipped
        .filter(|u| *shipped < u.rev && !carry.red)
        .map(|u| {
            u.since_ms
                .saturating_add(limit_s.saturating_mul(1_000))
                .saturating_add(1)
        });
    let staged = oldest_snapshot_ms
        .filter(|_| !carry.snapshot_red)
        .map(|at| {
            at.saturating_add(cfg.snapshot_s.saturating_mul(1_000))
                .saturating_add(1)
        });
    [waiting, staged]
        .into_iter()
        .flatten()
        .map(|at| at.max(now_ms + 1))
        .min()
}

fn secs(ms: u64) -> u64 {
    ms / 1_000
}

fn short(why: &str) -> String {
    why.chars().take(200).collect()
}

/// The REDs `seen` opens against `carry` at `now_ms`, as the carry that records them and each
/// one's topic id with the line it opened with.
fn decide(
    carry: &Carry,
    seen: &Result<Snapshot, String>,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<(&'static str, String)>) {
    let mut next = carry.clone();
    let mut opened = vec![];
    // `None`: the observe could not answer, so the standing RED is neither made nor cleared.
    let verdict: Option<Option<String>> = match seen {
        Ok(Snapshot::NoDestination) => {
            next = Carry::default();
            Some(None)
        }
        Ok(Snapshot::Seen {
            head,
            oldest_unshipped,
            shipped,
            shipped_at_ms,
            last_error,
            oldest_snapshot_ms,
        }) => {
            next.blind_since_ms = None;
            let snapshot_bound = cfg.snapshot_s.saturating_mul(1_000);
            let stale = oldest_snapshot_ms.filter(|at| now_ms.saturating_sub(*at) > snapshot_bound);
            if let (Some(at), false) = (stale, carry.snapshot_red) {
                opened.push(("snapshot", format!("RED: the oldest staged control-store snapshot has waited {}s without upload, past {}s", secs(now_ms.saturating_sub(at)), cfg.snapshot_s)));
            }
            next.snapshot_red = stale.is_some();
            let limit_s = if last_error.is_some() {
                cfg.max_age_s
            } else {
                cfg.cycle_s
            };
            let red = oldest_unshipped.filter(|u| *shipped < u.rev && now_ms.saturating_sub(u.since_ms) > limit_s.saturating_mul(1_000)).map(|u| {
                let wait = secs(now_ms.saturating_sub(u.since_ms));
                let left = stamp(secs(*shipped_at_ms));
                let why = last_error.as_deref().map_or("none".to_string(), short);
                format!("RED: control-store revisions up to {head} have waited {wait}s without upload, past {limit_s}s; the newest uploaded revision is {shipped}, which left the box at {left}; the last upload's error: {why}")
            });
            Some(red)
        }
        Err(e) => {
            let since = *next.blind_since_ms.get_or_insert(now_ms);
            let blind = now_ms.saturating_sub(since);
            if blind > cfg.max_age_s.saturating_mul(1_000) && !carry.blind_red {
                let standing = if carry.red {
                    "; the RED already open stands"
                } else {
                    ""
                };
                opened.push(("blind", format!("CANNOT TELL: the off-box copy cannot be measured, for {}s, past {}s: {}{standing}", secs(blind), cfg.max_age_s, short(e))));
                next.blind_red = true;
            }
            None
        }
    };
    if let Some(red) = verdict {
        next.blind_red = false;
        if let (Some(line), false) = (&red, carry.red) {
            opened.push(("red", line.clone()));
        }
        next.red = red.is_some();
    }
    (next, opened)
}

/// What the topic holds: each RED the carry stands in, with the line that opened it.
fn standing(watch: &Watching, next: &Carry, opened: &[(&'static str, String)]) -> Vec<Standing> {
    let reds = [
        (
            next.red,
            "red",
            "RED: control-store revisions are waiting without upload",
        ),
        (
            next.snapshot_red,
            "snapshot",
            "RED: a staged control-store snapshot is waiting without upload",
        ),
        (
            next.blind_red,
            "blind",
            "CANNOT TELL: the off-box copy cannot be measured",
        ),
    ];
    let held = reds
        .into_iter()
        .filter(|(open, ..)| *open)
        .map(|(_, id, unsaid)| {
            // A RED opened before the topics were carried has no line to take.
            watch.kept(id, "all", || {
                opened
                    .iter()
                    .find(|(o, _)| *o == id)
                    .map_or_else(|| unsaid.to_string(), |(_, line)| line.clone())
            })
        });
    held.collect()
}

/// The turn on an observe's answer `seen`: the carry it leaves, the topic's change and when to
/// look again.
pub fn pass(
    carry: &Carry,
    seen: &Result<Snapshot, String>,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Option<Change>, Option<u64>) {
    let (mut next, opened) = decide(carry, seen, now_ms, cfg);
    // `decide` starts afresh with no destination; the topics are still to be cleared.
    next.watch = carry.watch.clone();
    let held = standing(&carry.watch, &next, &opened);
    let change = next.watch.pass(ROW, held, now_ms);
    let wake = next_look_ms(seen, &next, cfg, now_ms);
    (next, change, wake)
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(SHIP_STATUS, vec![Arg::text(SHIP_STATUS)])],
        }
    }
}

fn observed(outcome: &Outcome, facts: Result<&Facts, &str>) -> Result<Snapshot, String> {
    match outcome {
        Outcome::Succeeded(body) => joined(
            serde_json::from_str(body)
                .map_err(|e| format!("the observe answer did not parse: {e}"))?,
            facts,
        ),
        Outcome::Failed(why) => Err(why.clone()),
        Outcome::TimedOut { .. } => Err("the observe timed out".to_string()),
        Outcome::Shadowed => Err(format!("the observe: {}", task_names::SHADOWED)),
    }
}

fn lost_publish(asked: &Asked, carry: &Carry) -> Option<Change> {
    let lost: Change = serde_json::from_str(&asked.input).ok()?;
    resend(&lost, &carry.watch.published)
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [decider::Watch] = &[decider::Watch::PathOrTreeTo {
        key: DIR_KEY,
        root: decider::Root::Run,
        under: "lc-ship",
        depth: 2,
    }];

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("blind_since_ms"),
        decider::Row::Field("red"),
        decider::Row::Field("snapshot_red"),
        decider::Row::Field("blind_red"),
        decider::Row::Field("watch"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let number = |key: &str| -> Result<u64, String> {
            let raw = values.get(key)?;
            raw.trim()
                .parse()
                .map_err(|_| format!("{key} must be a whole number of seconds, got {raw:?}"))
        };
        let max_age_s = number(MAX_AGE_KEY)?;
        Ok(Config {
            max_age_s,
            snapshot_s: number(SNAPSHOT_KEY)?,
            cycle_s: cycle_s(max_age_s, number(SHIP_KEY)?),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let was = input.carried;
        let unchanged = || Decision {
            effects: vec![],
            carry: was.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: carried(ROW, &was.watch.published),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                ..unchanged()
            },
            Event::Answered { asked, outcome } if asked.name == OBSERVE => {
                let seen = observed(outcome, input.facts);
                let (carry, change, next_wake_ms) = pass(was, &seen, input.now_ms, input.config);
                Decision {
                    effects: change.map(Effect::Publish).into_iter().collect(),
                    carry,
                    next_wake_ms,
                }
            }
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: lost_publish(asked, was)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                ..unchanged()
            },
            Event::Answered { .. } | Event::Heard { .. } => unchanged(),
        }
    }
}

#[cfg(test)]
mod tests;
