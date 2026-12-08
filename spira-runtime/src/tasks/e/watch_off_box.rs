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

use crate::tasks::c::lc_ship::{LastDrain, LAST_DRAIN, PUT_DEADLINE};
use crate::tasks::d::pattern;
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{answers_observe, carried, iso8601, WATCH_PUBLISH};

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
pub fn files(s: &crate::settings::Settings) -> Vec<std::path::PathBuf> {
    let dir = ship::dir_at(s.task_config.get(DIR_KEY).cloned(), &s.world.run_dir);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn woken(task: WatchOffBox) -> Registration {
        crate::fixture::fixture_config_door();
        let row = crate::tasks::all().find(|t| t.name == NAME).unwrap();
        crate::waking(row, &crate::settings::fixture(), task.registration())
    }

    fn rig_for(task: WatchOffBox) -> runtime::taskrig::TaskRig {
        runtime::taskrig::TaskRig::new(1, woken(task))
            .unwrap()
            .with_sweep()
    }

    #[test_id(twg0irq)]
    #[test]
    fn a_stale_snapshot_publishes_the_condition_on_its_topic() {
        let task = WatchOffBox::new(Config {
            max_age_s: 60,
            snapshot_s: 10,
            cycle_s: 60,
        });
        let snap = Snapshot::Seen {
            head: 1,
            oldest_unshipped: None,
            shipped: 1,
            shipped_at_ms: 0,
            last_error: None,
            oldest_snapshot_ms: Some(0),
        };
        let world = serde_json::to_string(&snap).unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(world.clone()));
        rig.clock.advance_to(100_000);
        let (_, stream, kind) = WatchOffBox::boot();
        rig.tick(stream, kind).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{ROW}"), vec!["all"])
        );
        assert!(
            change.set["all"]
                .text
                .starts_with("RED: the oldest staged control-store snapshot"),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(tme90g8)]
    #[test]
    fn a_red_paged_before_the_topics_is_still_published() {
        let next = Carry {
            red: true,
            ..Carry::default()
        };
        let held = standing(&Watched::default(), &next, &[]);
        assert_eq!(
            held.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(),
            ["RED: control-store revisions are waiting without upload"]
        );
    }

    #[test_id(tok0qai)]
    #[test]
    fn another_writer_moving_the_head_under_a_shipper_that_keeps_up_writes_no_row_and_pages_nothing(
    ) {
        use runtime::ports::Clock;
        let task = WatchOffBox::new(Config {
            max_age_s: 60,
            snapshot_s: 10,
            cycle_s: 60,
        });
        let world = std::sync::Arc::new(std::sync::Mutex::new((1_000u64, 0u64)));
        let seen = world.clone();
        let mut rig = runtime::taskrig::TaskRig::new(1, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                let (head, since_ms) = *seen.lock().unwrap();
                let oldest_unshipped = Some(Unshipped {
                    rev: head,
                    since_ms,
                });
                serde_json::to_string(&Snapshot::Seen {
                    head,
                    oldest_unshipped,
                    shipped: head - 1,
                    shipped_at_ms: 0,
                    last_error: None,
                    oldest_snapshot_ms: None,
                })
                .map_err(|e| e.to_string())
            });
        let (_, stream, kind) = WatchOffBox::boot();
        rig.tick(stream, kind).unwrap();
        for _ in 0..100 {
            let mut moved = world.lock().unwrap();
            *moved = (moved.0 + 1, rig.clock.now_ms());
            drop(moved);
            rig.advance(CADENCE_MS).unwrap();
        }
        let looks = rig.requested().iter().filter(|q| q.name == OBSERVE).count();
        assert!(looks >= 25, "the looks ran: {looks}");
        let rows: Vec<String> = rig
            .journal
            .commits()
            .into_iter()
            .flat_map(|t| t.state)
            .map(|r| format!("{} = {}", r.skey, r.value))
            .collect();
        assert!(rows.is_empty(), "no state row is committed: {rows:?}");
        assert!(watch_topics::asked(&rig).is_empty(), "no RED is raised");
    }

    fn idle() -> Snapshot {
        Snapshot::Seen {
            head: 5,
            oldest_unshipped: None,
            shipped: 5,
            shipped_at_ms: 0,
            last_error: None,
            oldest_snapshot_ms: None,
        }
    }

    fn rig_of(
        answer: impl Fn() -> Result<String, String> + Send + Sync + 'static,
    ) -> runtime::taskrig::TaskRig {
        let task = WatchOffBox::new(Config {
            max_age_s: 60,
            snapshot_s: 3600,
            cycle_s: 319,
        });
        let mut rig = rig_for(task).double(OBSERVE, move |_| answer());
        let (_, stream, kind) = WatchOffBox::boot();
        rig.tick(stream, kind).unwrap();
        rig
    }

    fn looks(rig: &runtime::taskrig::TaskRig) -> Vec<u64> {
        rig.requested()
            .iter()
            .filter(|q| q.name == OBSERVE)
            .map(|q| q.at)
            .collect()
    }

    const DAY_MS: u64 = 86_400_000;

    fn change(rev: u64) -> EventKind {
        runtime::StoreChanged {
            rev,
            keys: vec!["lifecycle/sp-x".into()],
            reload: false,
            ..Default::default()
        }
        .kind()
    }

    fn texts(rig: &runtime::taskrig::TaskRig) -> Vec<String> {
        watch_topics::asked(rig)
            .into_iter()
            .flat_map(|c| {
                c.set
                    .into_values()
                    .map(|v| v.text)
                    .chain(c.clear.into_iter().map(|s| format!("CLEAR {s}")))
            })
            .collect()
    }

    fn ship_file(name: &str) -> String {
        crate::fixture::fixture_config_door();
        let s = crate::settings::fixture();
        files(&s)
            .into_iter()
            .find(|f| f.ends_with(name))
            .unwrap()
            .display()
            .to_string()
    }

    #[test_id(tvjgn5e)]
    #[test]
    fn an_idle_store_with_a_destination_is_looked_at_once_in_a_virtual_day() {
        let world = serde_json::to_string(&idle()).unwrap();
        let mut rig = rig_of(move || Ok(world.clone()));
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig), [0]);
    }

    #[test_id(tpz6629)]
    #[test]
    fn a_new_store_revision_is_looked_at_once_within_the_minimum_gap() {
        let world = serde_json::to_string(&idle()).unwrap();
        let mut rig = rig_of(move || Ok(world.clone()));
        rig.advance(CADENCE_MS).unwrap();
        rig.deliver(runtime::event::STORE_STREAM, change(7))
            .unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(looks(&rig), [0, CADENCE_MS]);
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig).len(), 2);
    }

    #[test_id(t286egi)]
    #[test]
    fn a_revision_left_unshipped_is_paged_at_the_crossing_next_look_gave_and_by_nothing_before() {
        let waiting = Snapshot::Seen {
            head: 6,
            oldest_unshipped: Some(Unshipped {
                rev: 6,
                since_ms: 0,
            }),
            shipped: 5,
            shipped_at_ms: 0,
            last_error: None,
            oldest_snapshot_ms: None,
        };
        let crossing = next_look_ms(
            &Ok(waiting.clone()),
            &Carry::default(),
            &Config {
                max_age_s: 60,
                snapshot_s: 3600,
                cycle_s: 319,
            },
            0,
        )
        .unwrap();
        let world = serde_json::to_string(&waiting).unwrap();
        let mut rig = rig_of(move || Ok(world.clone()));
        rig.advance(crossing - 1).unwrap();
        assert!(texts(&rig).is_empty());
        rig.advance(1).unwrap();
        assert_eq!(looks(&rig), [0, crossing]);
        let said = texts(&rig);
        assert!(said.len() == 1 && said[0].starts_with("RED: "), "{said:?}");
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig).len(), 2, "a standing RED arms no look");
    }

    #[test_id(txwiq3c)]
    #[test]
    fn a_standing_red_clears_from_the_wake_shipped_gives_with_no_look_between() {
        let stalled = Snapshot::Seen {
            head: 6,
            oldest_unshipped: Some(Unshipped {
                rev: 6,
                since_ms: 0,
            }),
            shipped: 5,
            shipped_at_ms: 0,
            last_error: Some("403".into()),
            oldest_snapshot_ms: None,
        };
        let (stalled, shipped) = (
            serde_json::to_string(&stalled).unwrap(),
            serde_json::to_string(&idle()).unwrap(),
        );
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let mut rig = rig_of(move || {
            Ok(if flag.load(std::sync::atomic::Ordering::SeqCst) {
                shipped.clone()
            } else {
                stalled.clone()
            })
        });
        rig.advance(61_000).unwrap();
        assert_eq!(texts(&rig).len(), 1);
        rig.advance(3_600_000).unwrap();
        let before = looks(&rig).len();
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        rig.deliver_files(&[&ship_file("shipped")]).unwrap();
        assert_eq!(
            (looks(&rig).len(), texts(&rig).last().map(String::as_str)),
            (before + 1, Some("CLEAR all"))
        );
    }

    #[test_id(tus6g8j)]
    #[test]
    fn no_destination_arms_no_timer() {
        let world = serde_json::to_string(&Snapshot::NoDestination).unwrap();
        let mut rig = rig_of(move || Ok(world.clone()));
        rig.advance(3_600_000).unwrap();
        assert_eq!(looks(&rig), [0]);
    }

    #[test_id(tejv585)]
    #[test]
    fn a_failed_observe_looks_again_at_the_blindness_crossing_and_not_before() {
        let mut rig = rig_of(|| Err("unreadable".to_string()));
        rig.advance(60_000).unwrap();
        assert_eq!(looks(&rig), [0]);
        rig.advance(1).unwrap();
        assert_eq!(looks(&rig), [0, 60_001]);
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig).len(), 2);
    }

    #[test_id(tphrvfr)]
    #[test]
    fn a_staged_snapshot_is_paged_when_it_crosses_its_bound_and_looked_at_no_more() {
        let task = WatchOffBox::new(Config {
            max_age_s: 60,
            snapshot_s: 30,
            cycle_s: 319,
        });
        let snap = Snapshot::Seen {
            head: 5,
            oldest_unshipped: None,
            shipped: 5,
            shipped_at_ms: 0,
            last_error: None,
            oldest_snapshot_ms: Some(0),
        };
        let world = serde_json::to_string(&snap).unwrap();
        let mut rig = rig_for(task).double(OBSERVE, move |_| Ok(world.clone()));
        let (_, stream, kind) = WatchOffBox::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig), [0, 30_001]);
        assert!(texts(&rig)
            .iter()
            .any(|t| t.starts_with("RED: the oldest staged")));
    }

    #[test_id(tukim03)]
    #[test]
    fn a_config_refusal_looks_once_and_arms_nothing() {
        let task = WatchOffBox {
            config: Err("refused".to_string()),
        };
        let mut rig =
            rig_for(task).double(OBSERVE, |_| Ok(serde_json::to_string(&idle()).unwrap()));
        let (_, stream, kind) = WatchOffBox::boot();
        rig.tick(stream, kind).unwrap();
        rig.advance(DAY_MS).unwrap();
        assert_eq!(looks(&rig), [0]);
        assert!(
            rig.wide_set("config.refused"),
            "the refusal is said on the tick's record"
        );
    }

    #[test_id(t80av7j)]
    #[test]
    fn a_standing_red_arms_no_look_and_blindness_arms_only_its_crossing() {
        let cfg = Config {
            max_age_s: 60,
            snapshot_s: 3600,
            cycle_s: 319,
        };
        let idle = Ok(idle());
        for carry in [
            Carry {
                red: true,
                ..Carry::default()
            },
            Carry {
                snapshot_red: true,
                ..Carry::default()
            },
            Carry {
                blind_red: true,
                ..Carry::default()
            },
            Carry::default(),
        ] {
            assert_eq!(next_look_ms(&idle, &carry, &cfg, 1_000), None, "{carry:?}");
        }
        let failed = Err("down".to_string());
        assert_eq!(
            next_look_ms(
                &failed,
                &Carry {
                    blind_since_ms: Some(1_000),
                    ..Carry::default()
                },
                &cfg,
                1_000
            ),
            Some(61_001)
        );
        assert_eq!(
            next_look_ms(
                &failed,
                &Carry {
                    blind_since_ms: Some(1_000),
                    blind_red: true,
                    ..Carry::default()
                },
                &cfg,
                70_000
            ),
            None
        );
    }
}
