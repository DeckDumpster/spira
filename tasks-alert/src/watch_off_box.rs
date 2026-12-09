//! # watch.off_box — contract
//!
//! Pages the Concierge when the control store's newest off-box revision falls behind. The measure
//! is taken from what was uploaded, so a stalled stager, a stalled uploader and a refused key
//! all page alike.
//!
//! - **Tick:** runs when the store gets a revision, when `shipped`, `last-drain.json` or `queue/snapshot`
//!   changes, or at the deadline `next_look_ms` armed: the moment the oldest unshipped revision could
//!   first be red, the moment the oldest staged snapshot passes its bound, the moment a failing observe
//!   has been blind for `SPIRA_LC_SHIP_MAX_AGE_SECS`. A standing RED or CANNOT TELL arms nothing: `shipped`, the store or the queue moving re-judges it. No destination arms nothing.
//! - **Observe:** `watch.off_box.observe` answers `NoDestination` with `SPIRA_LC_BACKUP_URL`
//!   empty, else `Seen`: the store's head and its oldest unshipped revision with when it started
//!   waiting (lc-serve's `ship-status`), the `shipped` revision and its mtime in the ship directory, the error a *revlog* drain recorded in `last-drain.json`
//!   (a snapshot drain's error is not a run upload's), and the mtime of the oldest staged
//!   snapshot. A `shipped` that is absent or unparsable is the probe's error, never revision 0.
//! - **Carry:** `blind_since_ms` is when the observe began failing; `red`, `snapshot_red` and
//!   `blind_red` are the crossings already paged. All are rows, so a restart neither repeats a
//!   page nor resets a clock. The wait clock is not carried: it is lc-serve's, so a restart of
//!   this task keeps it, and a tick that crosses nothing writes no row.
//! - **Decide:** red when the oldest unshipped revision is past `shipped` and has waited longer than `SPIRA_LC_SHIP_MAX_AGE_SECS` and the last revlog
//!   drain was refused, or exceeds `cycle_s` with no refusal: the shipper's worst healthy cycle
//!   (one upload deadline, one staging period and two shipper ticks). A stall
//!   that ends inside it is silent. Separately, red when the oldest staged snapshot is older than
//!   `SPIRA_LC_SHIP_SNAPSHOT_SECS`. An idle store, whose `shipped` equals its head however old, is
//!   never red; neither is no destination. A failed or timed-out observe makes and clears no RED:
//!   a standing RED stays; blind for longer than `SPIRA_LC_SHIP_MAX_AGE_SECS` it says `CANNOT TELL:`
//!   once, and the next answer says `CLEAR:` for the blindness and decides the rest afresh.
//! - **Act:** each standing RED or CANNOT TELL is held on `watch/off-box/all` until it clears,
//!   keyed by the crossing's time. The RED line carries the wait, the newest uploaded revision,
//!   when it left the box, and the last upload's own error.
//! - **Topic:** a condition, retained on `watch/off-box/all` while any RED or CANNOT TELL stands;
//!   a CLEAR ends it.

use std::path::Path;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::{cfg, cfg_parse};
use state_store_sqlite::durability::revlog::{REVLOG, SNAPSHOT};
use state_store_sqlite::durability::ship;

use crate::peers::{LastDrain, LAST_DRAIN, PUT_DEADLINE};
use task_kernel::answers::{answers_observe, carried, WATCH_PUBLISH};
use task_kernel::pattern;
use task_kernel::time::iso8601;
use task_kernel::watch_topics::{self, Standing, Watched};

pub const NAME: &str = "watch.off_box";
pub const STREAM: &str = "watch.off_box";
pub const TICK: EventKindTag = "watch.off_box.tick";
pub const STATE: EventKindTag = "watch.off_box.state";
pub const OBSERVE: &str = "watch.off_box.observe";
pub const EFFECTS: &[&str] = &[OBSERVE, WATCH_PUBLISH];
pub const URL_KEY: &str = "SPIRA_LC_BACKUP_URL";
pub const DIR_KEY: &str = "SPIRA_LC_SHIP_DIR";
pub const KEYS: &[&str] = &[
    URL_KEY,
    DIR_KEY,
    "SPIRA_LC_SHIP_MAX_AGE_SECS",
    "SPIRA_LC_SHIP_SNAPSHOT_SECS",
    "SPIRA_LC_SHIP_SECS",
    "SPIRA_RUN",
];
pub const ROW: &str = "off-box";
/// The shortest time between two looks.
pub const CADENCE_MS: u64 = 15_000;
const OBSERVE_DEADLINE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_age_s: u64,
    pub snapshot_s: u64,
    /// The longest a revision may wait through a healthy cycle: one upload, one staging period and two
    /// shipper ticks.
    pub cycle_s: u64,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        let max_age_s: u64 = cfg_parse("SPIRA_LC_SHIP_MAX_AGE_SECS")?;
        let ship_s: u64 = cfg_parse("SPIRA_LC_SHIP_SECS")?;
        Ok(Config {
            max_age_s,
            snapshot_s: cfg_parse("SPIRA_LC_SHIP_SNAPSHOT_SECS")?,
            cycle_s: cycle_s(max_age_s, ship_s),
        })
    }
}

/// The shipper's worst healthy cycle, in seconds, for the configured freshness bound and ship tick.
pub fn cycle_s(max_age_s: u64, ship_s: u64) -> u64 {
    let stage_s = ship::stage_every_ms(ship_s, max_age_s) / 1_000;
    PUT_DEADLINE
        .as_secs()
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    NoDestination,
    Seen {
        head: u64,
        oldest_unshipped: Option<Unshipped>,
        shipped: u64,
        shipped_at_ms: u64,
        last_error: Option<String>,
        /// The mtime of the oldest object in `queue/snapshot`; `None` with none staged.
        oldest_snapshot_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub blind_since_ms: Option<u64>,
    pub red: bool,
    pub snapshot_red: bool,
    pub blind_red: bool,
    pub watch: Watched,
}

fn mtime_ms(path: &Path) -> Result<u64, String> {
    let t = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What `dir` and the store's `head` say; `Err` when either cannot be read.
pub fn observe_dir(
    url: &str,
    dir: &Path,
    head: impl FnOnce() -> Result<ShipHead, String>,
) -> Result<Snapshot, String> {
    if url.is_empty() {
        return Ok(Snapshot::NoDestination);
    }
    let marker = dir.join("shipped");
    let text =
        std::fs::read_to_string(&marker).map_err(|e| format!("{}: {e}", marker.display()))?;
    let shipped = text
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{}: not a revision: {:?}", marker.display(), text.trim()))?;
    let shipped_at_ms = mtime_ms(&marker)?;
    let last = dir.join(LAST_DRAIN);
    let last_error = match std::fs::read_to_string(&last) {
        Ok(t) => {
            let drain = serde_json::from_str::<LastDrain>(&t)
                .map_err(|e| format!("{}: {e}", last.display()))?;
            drain.error.filter(|_| drain.kind == REVLOG)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", last.display())),
    };
    let staged = dir.join("queue").join(SNAPSHOT);
    let oldest_snapshot_ms = ship::names(&runtime::ports::RealFs, &staged)?
        .iter()
        .filter_map(|n| mtime_ms(&staged.join(n)).ok())
        .min();
    let ShipHead {
        head,
        oldest_unshipped,
    } = head()?;
    Ok(Snapshot::Seen {
        head,
        oldest_unshipped,
        shipped,
        shipped_at_ms,
        last_error,
        oldest_snapshot_ms,
    })
}

/// The ship directory's files the observe reads: a change to one wakes the task.
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let dir = ship::dir_at(s.task_config().get(DIR_KEY).cloned(), s.run_dir());
    vec![
        dir.join("shipped"),
        dir.join(LAST_DRAIN),
        dir.join("queue").join(SNAPSHOT),
    ]
}

/// The runner of [`OBSERVE`].
pub fn observe(
    run: &Path,
    head: impl FnOnce() -> Result<ShipHead, String>,
) -> Result<String, String> {
    let dir = ship::dir_at(Some(cfg(DIR_KEY)?), run);
    let seen = observe_dir(&cfg(URL_KEY)?, &dir, head)?;
    serde_json::to_string(&seen).map_err(|e| e.to_string())
}

/// When to look again after `snap`, given the carry `decide` made from it: the first moment a
/// condition not yet paged could cross; `None` with nothing to wait for.
pub fn next_look_ms(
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
pub fn decide(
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
                let left = iso8601(secs(*shipped_at_ms));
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
fn standing(watch: &Watched, next: &Carry, opened: &[(&'static str, String)]) -> Vec<Standing> {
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

pub struct WatchOffBox {
    pub config: Result<Config, String>,
}

impl WatchOffBox {
    pub fn new(config: Config) -> Self {
        WatchOffBox { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchOffBox {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.off_box/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("blind_since_ms"),
    runtime::rows::Part::Field("red"),
    runtime::rows::Part::Field("snapshot_red"),
    runtime::rows::Part::Field("blind_red"),
    runtime::rows::Part::Field("watch"),
];

impl Handler for WatchOffBox {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                carried::<Carry>(view, &ev.stream, STATE).watch.input(ROW),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let cfg = match &self.config {
            Ok(c) => c,
            Err(e) => {
                ctx.event().set("config.refused", e.as_str());
                return vec![];
            }
        };
        let seen = match ev.kind.tag.as_str() {
            EFFECT_SUCCEEDED => serde_json::from_str::<Snapshot>(&ev.kind.body)
                .map_err(|e| format!("the observe answer did not parse: {e}")),
            EFFECT_FAILED => Err(ev.kind.body.clone()),
            _ => Err("the observe timed out".to_string()),
        };
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let (mut next, opened) = decide(&carry, &seen, ev.at, cfg);
        // `decide` starts afresh with no destination; the topics are still to be cleared.
        next.watch = carry.watch.clone();
        let held = standing(&carry.watch, &next, &opened);
        let acts = next.watch.pass(ROW, held, ev.at).into_iter().collect();
        let mut out = pattern::commands(STATE, &carry, &next, acts);
        if let Some(at) = next_look_ms(&seen, &next, cfg, ev.at) {
            // A registration with no wake has no sweep to honour a Due; a woken row drops the Timer.
            out.push(Command::Timer {
                at,
                kind: EventKind::new(TICK, ""),
            });
            out.push(Command::Due { at });
        }
        out
    }
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn ship_head(&self) -> Result<ShipHead, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&[
            "lifecycle/",
            "planning/",
            "batches/",
            "readiness/",
            "deliveries/",
        ]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchOffBox::boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, |e, _, s| {
            e.watch_track(&s.input);
            observe(e.run_dir(), || e.ship_head())
        })],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchOffBox::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("watch.off_box.observe", runtime::pools::EffectClass::Store)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use std::sync::{Arc, Mutex};

    const S: u64 = 1_000;

    fn cfg() -> Config {
        Config {
            max_age_s: 600,
            snapshot_s: 300,
            cycle_s: 100,
        }
    }

    fn seen(
        head: u64,
        waiting: Option<(u64, u64)>,
        shipped: u64,
        last_error: Option<&str>,
        snapshot_ms: Option<u64>,
    ) -> Result<Snapshot, String> {
        Ok(Snapshot::Seen {
            head,
            oldest_unshipped: waiting.map(|(rev, since_ms)| Unshipped { rev, since_ms }),
            shipped,
            shipped_at_ms: 7_000_000,
            last_error: last_error.map(String::from),
            oldest_snapshot_ms: snapshot_ms,
        })
    }

    fn waiting_since(since_ms: u64) -> Result<Snapshot, String> {
        seen(5, Some((5, since_ms)), 4, None, None)
    }

    fn ids(opened: &[(&'static str, String)]) -> Vec<&'static str> {
        opened.iter().map(|(id, _)| *id).collect()
    }

    fn red_carry() -> Carry {
        Carry {
            red: true,
            ..Carry::default()
        }
    }

    #[test_id(tfran3w)]
    #[test]
    fn a_wait_inside_the_healthy_cycle_is_silent() {
        let (next, opened) = decide(&Carry::default(), &waiting_since(0), 100 * S, &cfg());
        assert!(opened.is_empty());
        assert_eq!(next, Carry::default());
    }

    #[test_id(tbchf1l)]
    #[test]
    fn a_wait_past_the_cycle_with_no_refusal_crosses_to_red_once_naming_the_wait_and_revisions() {
        let (next, opened) = decide(&Carry::default(), &waiting_since(0), 100 * S + 1, &cfg());
        assert_eq!(ids(&opened), ["red"]);
        let line = &opened[0].1;
        assert!(line.starts_with("RED: control-store revisions up to 5 have waited 100s"));
        assert!(line.contains("past 100s"));
        assert!(line.contains("the newest uploaded revision is 4"));
        assert!(line.ends_with("the last upload's error: none"));
        assert!(next.red);
    }

    #[test_id(tnja6gk)]
    #[test]
    fn a_refused_drain_widens_the_bound_to_the_freshness_limit_and_names_the_error() {
        let refused = seen(5, Some((5, 0)), 4, Some("403 key refused"), None);
        let (_, opened) = decide(&Carry::default(), &refused, 599 * S, &cfg());
        assert!(opened.is_empty());
        let (next, opened) = decide(&Carry::default(), &refused, 601 * S, &cfg());
        assert_eq!(ids(&opened), ["red"]);
        assert!(opened[0].1.contains("past 600s"));
        assert!(opened[0]
            .1
            .ends_with("the last upload's error: 403 key refused"));
        assert!(next.red);
    }

    #[test_id(t8wr226)]
    #[test]
    fn a_long_upload_error_is_cut_to_two_hundred_characters() {
        let long = "e".repeat(500);
        let refused = seen(5, Some((5, 0)), 4, Some(&long), None);
        let (_, opened) = decide(&Carry::default(), &refused, 700 * S, &cfg());
        assert!(opened[0]
            .1
            .ends_with(&format!("error: {}", "e".repeat(200))));
    }

    #[test_id(td1wsxi)]
    #[test]
    fn a_standing_red_does_not_mail_again_and_stays_red() {
        let (next, opened) = decide(&red_carry(), &waiting_since(0), 900 * S, &cfg());
        assert!(opened.is_empty());
        assert!(next.red);
    }

    #[test_id(ttn97l1)]
    #[test]
    fn an_idle_store_is_never_red_however_old_its_shipped_marker() {
        let idle = seen(4, None, 4, None, None);
        let (next, opened) = decide(&Carry::default(), &idle, 999_999 * S, &cfg());
        assert!(opened.is_empty());
        assert!(!next.red);
    }

    #[test_id(t5uvbgo)]
    #[test]
    fn a_revision_already_shipped_is_not_waiting_even_if_listed() {
        let caught_up = seen(5, Some((5, 0)), 5, None, None);
        let (next, opened) = decide(&Carry::default(), &caught_up, 900 * S, &cfg());
        assert!(opened.is_empty());
        assert!(!next.red);
    }

    #[test_id(tkr4eev)]
    #[test]
    fn catching_up_clears_a_standing_red_without_mailing() {
        let idle = seen(5, None, 5, None, None);
        let (next, opened) = decide(&red_carry(), &idle, 900 * S, &cfg());
        assert!(opened.is_empty());
        assert!(!next.red);
    }

    #[test_id(t5fiwbb)]
    #[test]
    fn a_staged_snapshot_older_than_its_bound_crosses_to_red_once() {
        let stale = seen(4, None, 4, None, Some(0));
        let (next, opened) = decide(&Carry::default(), &stale, 300 * S, &cfg());
        assert!(opened.is_empty());
        assert!(!next.snapshot_red);
        let (next, opened) = decide(&Carry::default(), &stale, 301 * S, &cfg());
        assert_eq!(ids(&opened), ["snapshot"]);
        assert!(opened[0]
            .1
            .contains("has waited 301s without upload, past 300s"));
        assert!(next.snapshot_red);
        let (again, opened) = decide(&next, &stale, 400 * S, &cfg());
        assert!(opened.is_empty());
        assert!(again.snapshot_red);
    }

    #[test_id(t6hdaxj)]
    #[test]
    fn a_snapshot_drained_clears_its_red_and_leaves_the_revision_red_alone() {
        let before = Carry {
            red: true,
            snapshot_red: true,
            ..Carry::default()
        };
        let (next, opened) = decide(&before, &waiting_since(0), 900 * S, &cfg());
        assert!(opened.is_empty());
        assert!(next.red);
        assert!(!next.snapshot_red);
    }

    #[test_id(tdy1av8)]
    #[test]
    fn no_destination_resets_every_standing_red() {
        let before = Carry {
            blind_since_ms: Some(5),
            red: true,
            snapshot_red: true,
            blind_red: true,
            ..Carry::default()
        };
        let (next, opened) = decide(&before, &Ok(Snapshot::NoDestination), 1, &cfg());
        assert!(opened.is_empty());
        assert_eq!(next, Carry::default());
    }

    #[test_id(t2ushom)]
    #[test]
    fn a_failed_observe_starts_the_blind_clock_and_says_nothing_inside_the_bound() {
        let (next, opened) = decide(&Carry::default(), &Err("down".into()), 50 * S, &cfg());
        assert!(opened.is_empty());
        assert_eq!(next.blind_since_ms, Some(50 * S));
        assert!(!next.blind_red);
        let (next, opened) = decide(&next, &Err("down".into()), 650 * S, &cfg());
        assert!(opened.is_empty());
        assert_eq!(next.blind_since_ms, Some(50 * S));
    }

    #[test_id(tjdmenh)]
    #[test]
    fn blind_past_the_bound_says_cannot_tell_once() {
        let carry = Carry {
            blind_since_ms: Some(0),
            ..Carry::default()
        };
        let (next, opened) = decide(&carry, &Err("socket gone".into()), 601 * S, &cfg());
        assert_eq!(ids(&opened), ["blind"]);
        assert_eq!(
            opened[0].1,
            "CANNOT TELL: the off-box copy cannot be measured, for 601s, past 600s: socket gone"
        );
        assert!(next.blind_red);
        let (again, opened) = decide(&next, &Err("socket gone".into()), 700 * S, &cfg());
        assert!(opened.is_empty());
        assert!(again.blind_red);
    }

    #[test_id(tb81dd5)]
    #[test]
    fn blind_with_a_red_standing_says_the_red_stands_and_keeps_it() {
        let carry = Carry {
            blind_since_ms: Some(0),
            red: true,
            ..Carry::default()
        };
        let (next, opened) = decide(&carry, &Err("gone".into()), 601 * S, &cfg());
        assert!(opened[0].1.ends_with("gone; the RED already open stands"));
        assert!(next.red);
        assert!(next.blind_red);
    }

    #[test_id(t2r96uh)]
    #[test]
    fn a_failed_observe_neither_makes_nor_clears_a_red() {
        let (next, opened) = decide(&red_carry(), &Err("down".into()), 10 * S, &cfg());
        assert!(opened.is_empty());
        assert!(next.red);
        let (next, opened) = decide(&Carry::default(), &Err("down".into()), 10 * S, &cfg());
        assert!(opened.is_empty());
        assert!(!next.red);
    }

    #[test_id(tiiuhrc)]
    #[test]
    fn a_good_answer_ends_the_blindness_and_decides_the_rest_afresh() {
        let carry = Carry {
            blind_since_ms: Some(0),
            blind_red: true,
            ..Carry::default()
        };
        let (next, opened) = decide(&carry, &waiting_since(0), 900 * S, &cfg());
        assert_eq!(ids(&opened), ["red"]);
        assert_eq!(next.blind_since_ms, None);
        assert!(!next.blind_red);
        assert!(next.red);
    }

    #[test_id(tmb0ol4)]
    #[test]
    fn standing_holds_each_open_red_under_the_all_subject_with_its_opening_line() {
        let next = Carry {
            red: true,
            blind_red: true,
            ..Carry::default()
        };
        let opened = vec![("red", "RED: x".to_string())];
        let held = standing(&Watched::default(), &next, &opened);
        let by_id: Vec<(&str, &str, &str)> = held
            .iter()
            .map(|h| (h.id.as_str(), h.subject.as_str(), h.line.as_str()))
            .collect();
        assert_eq!(
            by_id,
            [
                ("red", "all", "RED: x"),
                (
                    "blind",
                    "all",
                    "CANNOT TELL: the off-box copy cannot be measured"
                ),
            ]
        );
    }

    #[test_id(t90kjrq)]
    #[test]
    fn standing_keeps_the_line_a_red_was_first_held_with() {
        let watch = Watched {
            held: vec![Standing {
                id: "snapshot".into(),
                subject: "all".into(),
                line: "first line".into(),
            }],
            ..Watched::default()
        };
        let next = Carry {
            snapshot_red: true,
            ..Carry::default()
        };
        let opened = vec![("snapshot", "second line".to_string())];
        assert_eq!(standing(&watch, &next, &opened)[0].line, "first line");
        assert!(standing(&watch, &Carry::default(), &[]).is_empty());
    }

    #[test_id(tw3zx76)]
    #[test]
    fn nothing_is_asked_to_wake_with_no_destination() {
        let snap = Ok(Snapshot::NoDestination);
        assert_eq!(next_look_ms(&snap, &red_carry(), &cfg(), 5), None);
    }

    #[test_id(tp5jngp)]
    #[test]
    fn a_waiting_revision_wakes_the_moment_it_could_first_be_red() {
        let at = next_look_ms(&waiting_since(10 * S), &Carry::default(), &cfg(), 20 * S);
        assert_eq!(at, Some(10 * S + 100 * S + 1));
        let refused = seen(5, Some((5, 10 * S)), 4, Some("e"), None);
        let at = next_look_ms(&refused, &Carry::default(), &cfg(), 20 * S);
        assert_eq!(at, Some(10 * S + 600 * S + 1));
    }

    #[test_id(txrl8gs)]
    #[test]
    fn a_wake_already_past_is_moved_to_the_next_millisecond() {
        let at = next_look_ms(&waiting_since(0), &Carry::default(), &cfg(), 500 * S);
        assert_eq!(at, Some(500 * S + 1));
    }

    #[test_id(t7dphly)]
    #[test]
    fn a_standing_red_arms_no_wake_for_its_own_revision() {
        assert_eq!(
            next_look_ms(&waiting_since(0), &red_carry(), &cfg(), 1),
            None
        );
    }

    #[test_id(thcif8q)]
    #[test]
    fn a_shipped_revision_arms_no_wake() {
        let caught_up = seen(5, Some((5, 0)), 5, None, None);
        assert_eq!(next_look_ms(&caught_up, &Carry::default(), &cfg(), 1), None);
    }

    #[test_id(t1tkjnw)]
    #[test]
    fn a_staged_snapshot_wakes_when_it_passes_its_bound_unless_already_red() {
        let staged = seen(4, None, 4, None, Some(40 * S));
        let at = next_look_ms(&staged, &Carry::default(), &cfg(), 50 * S);
        assert_eq!(at, Some(40 * S + 300 * S + 1));
        let red = Carry {
            snapshot_red: true,
            ..Carry::default()
        };
        assert_eq!(next_look_ms(&staged, &red, &cfg(), 50 * S), None);
    }

    #[test_id(tdbfcvn)]
    #[test]
    fn the_earlier_of_the_revision_and_snapshot_deadlines_wins() {
        let both = seen(5, Some((5, 0)), 4, None, Some(0));
        let at = next_look_ms(&both, &Carry::default(), &cfg(), 1);
        assert_eq!(at, Some(100 * S + 1));
    }

    #[test_id(ts9inqh)]
    #[test]
    fn a_blind_observe_wakes_when_the_blindness_passes_the_bound_and_not_after_it_is_said() {
        let blind = Err("down".to_string());
        let carry = Carry {
            blind_since_ms: Some(10 * S),
            ..Carry::default()
        };
        assert_eq!(
            next_look_ms(&blind, &carry, &cfg(), 20 * S),
            Some(10 * S + 600 * S + 1)
        );
        let said = Carry {
            blind_red: true,
            ..carry
        };
        assert_eq!(next_look_ms(&blind, &said, &cfg(), 20 * S), None);
        assert_eq!(
            next_look_ms(&blind, &Carry::default(), &cfg(), 20 * S),
            None
        );
    }

    fn answering(snap: Arc<Mutex<String>>) -> TaskRig {
        TaskRig::new(1, WatchOffBox::new(cfg()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(snap.lock().unwrap().clone()))
    }

    fn json(snap: Result<Snapshot, String>) -> String {
        serde_json::to_string(&snap.unwrap()).unwrap()
    }

    fn publishes(rig: &TaskRig) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| q.name == WATCH_PUBLISH)
            .map(|q| q.input.clone())
            .collect()
    }

    fn carries(rig: &TaskRig) -> Vec<Carry> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .map(|e| serde_json::from_str(&e.kind.body).unwrap())
            .collect()
    }

    #[test_id(tcysxn6)]
    #[test]
    fn a_stall_is_paged_once_at_the_deadline_it_armed_and_cleared_once_when_shipped() {
        let said = Arc::new(Mutex::new(json(waiting_since(0))));
        let mut rig = answering(said.clone());
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(publishes(&rig).is_empty());
        assert!(carries(&rig).is_empty());

        rig.advance(100 * S).unwrap();
        assert!(publishes(&rig).is_empty());
        rig.advance(1).unwrap();
        let pages = publishes(&rig);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].contains("RED: control-store revisions up to 5"));

        rig.advance(10_000 * S).unwrap();
        assert_eq!(publishes(&rig).len(), 1);
        assert_eq!(carries(&rig).len(), 1);
        assert!(carries(&rig)[0].red);

        *said.lock().unwrap() = json(seen(5, None, 5, None, None));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(publishes(&rig).len(), 2);
        assert!(!publishes(&rig)[1].contains("RED"));
        assert!(!carries(&rig)[1].red);
    }

    #[test_id(t4dsvmk)]
    #[test]
    fn a_healthy_idle_store_asks_only_to_look_and_arms_nothing_further() {
        let said = Arc::new(Mutex::new(json(seen(4, None, 4, None, None))));
        let mut rig = answering(said);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig.advance(1_000_000 * S).unwrap();
        assert_eq!(rig.requested().len(), 1);
        assert!(carries(&rig).is_empty());
    }

    #[test_id(tah5biu)]
    #[test]
    fn no_destination_answer_is_silent_and_arms_nothing() {
        let said = Arc::new(Mutex::new(json(Ok(Snapshot::NoDestination))));
        let mut rig = answering(said);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig.advance(1_000_000 * S).unwrap();
        assert_eq!(rig.requested().len(), 1);
        assert!(carries(&rig).is_empty());
    }

    #[test_id(tw3scsp)]
    #[test]
    fn a_failing_observe_pages_cannot_tell_after_the_freshness_bound_once_and_clears_on_recovery() {
        let mut rig = TaskRig::new(1, WatchOffBox::new(cfg()).registration())
            .unwrap()
            .double(OBSERVE, |_| Err("lc-serve unreachable".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(carries(&rig)[0].blind_since_ms, Some(0));
        rig.advance(600 * S).unwrap();
        assert!(publishes(&rig).is_empty());
        rig.advance(1).unwrap();
        let pages = publishes(&rig);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].contains("CANNOT TELL"));
        assert!(pages[0].contains("lc-serve unreachable"));
        rig.advance(10_000 * S).unwrap();
        assert_eq!(publishes(&rig).len(), 1);
    }

    #[test_id(twwfln1)]
    #[test]
    fn a_timed_out_observe_counts_as_blind_and_pages_nothing_inside_the_bound() {
        let said = Arc::new(Mutex::new(String::new()));
        let mut rig = answering(said).timing_out();
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(carries(&rig).len(), 1);
        assert_eq!(carries(&rig)[0].blind_since_ms, Some(0));
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tbdmz5x)]
    #[test]
    fn an_answer_that_does_not_parse_counts_as_blind() {
        let said = Arc::new(Mutex::new("not json".to_string()));
        let mut rig = answering(said);
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(carries(&rig)[0].blind_since_ms, Some(0));
        assert!(publishes(&rig).is_empty());
    }
}
