//! `cockpit.ensure`: starts the installed `cockpit-ensure.service` (`layout ensure`) only when
//! an input of the cockpit moved. It never judges cockpit health; that stays in `Layout::ensure`,
//! which it asks by starting the unit.
//!
//! Observe stats a few files, the tmux socket and the change stamp `<run>/cockpit.moved` that
//! tmux hooks touch, and starts no program and reads no `/proc`. It runs when one of those files,
//! the tmux socket directory, the config layers or its unit changes, and at boot plus
//! [`BOOT_DELAY_MS`], never because time passed. Decide starts the unit on the first tick and
//! when the observation differs from the one the last start ran against. The carry is that
//! observation and the time of the start, recorded when the start is asked, so a failed run is
//! not retried until an input moves; the red stays on the unit and in `run/cockpit-heal.log`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use runtime::event::*;
use runtime::units::{UnitHandle, UNIT_START_INSTALLED};
use serde::{Deserialize, Serialize};
use spira_config::cockpit_hooks;

use task_kernel::answers::carried;

pub const NAME: &str = "cockpit.ensure";
pub const STREAM: &str = "cockpit.ensure";
pub const TICK: EventKindTag = "cockpit.ensure.tick";
pub const STATE: EventKindTag = "cockpit.ensure.state";
pub const OBSERVE: &str = "cockpit.ensure.observe";
pub const EFFECTS: &[&str] = &[OBSERVE, UNIT_START_INSTALLED];
pub const KEYS: &[&str] = &[];

/// The unit `layout ensure` runs in; `install::manifest::build` ships it.
pub const UNIT: &str = "cockpit-ensure.service";
/// The shortest time between two looks.
pub const CADENCE_MS: u64 = 60_000;
pub const BOOT_DELAY_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const START_DEADLINE_MS: u64 = 10_000;
const BOOT: &str = "boot";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conf {
    pub right_pct: u32,
    pub mouse: bool,
    pub clipboard: bool,
    pub idle_secs: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub socket: Option<String>,
    pub moved_ns: Option<u64>,
    pub down: bool,
    pub health_mtime_ns: Option<u64>,
    pub layout_mtime_ns: Option<u64>,
    pub conf: Conf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub held: Option<Observation>,
    pub started_ms: u64,
}

/// The pure decision: the unit starts on the first tick and on a moved observation.
pub fn decide(carry: &Carry, obs: &Observation, now_ms: u64) -> (Carry, Vec<EffectSpec>) {
    if carry.held.as_ref() == Some(obs) {
        return (carry.clone(), vec![]);
    }
    let input = serde_json::to_string(&UnitHandle::named(UNIT)).unwrap_or_default();
    (
        Carry {
            held: Some(obs.clone()),
            started_ms: now_ms,
        },
        vec![EffectSpec::keyed(
            UNIT_START_INSTALLED,
            format!("{NAME}:{now_ms}"),
            input,
            START_DEADLINE_MS,
        )],
    )
}

fn mtime_ns(path: &Path) -> Option<u64> {
    let d = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?;
    u64::try_from(d.as_nanos()).ok()
}

pub fn observe_at(conf: &cockpit_ops::layout::Conf) -> Result<Observation, String> {
    let bin = Path::new(&conf.spira_release).join("bin");
    Ok(Observation {
        socket: cockpit_hooks::server_identity(),
        moved_ns: mtime_ns(&cockpit_hooks::stamp(&conf.run)),
        down: conf.down_marker().exists(),
        health_mtime_ns: mtime_ns(&bin.join(cockpit_ops::layout::HEALTH_BIN)),
        layout_mtime_ns: mtime_ns(&bin.join("layout")),
        conf: Conf {
            right_pct: conf.right_pct,
            mouse: conf.mouse_on,
            clipboard: conf.clipboard_on,
            idle_secs: conf.idle_secs,
        },
    })
}

/// What [`observe_at`] stats under `conf`, and the config layers its values come from.
pub fn watched(conf: &cockpit_ops::layout::Conf) -> Vec<std::path::PathBuf> {
    let layers = spira_config::process::spec().unwrap_or_default();
    let fixed = [
        conf.down_marker(),
        Path::new(&conf.spira_release).join("bin"),
        cockpit_hooks::stamp(&conf.run),
        cockpit_hooks::socket_dir(),
    ];
    fixed
        .into_iter()
        .chain(
            layers
                .split(':')
                .filter(|l| !l.is_empty())
                .map(std::path::PathBuf::from),
        )
        .collect()
}

/// [`watched`] for the cockpit's own conf; none when it does not resolve.
pub fn files(_: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    cockpit_ops::layout::Conf::from_env()
        .map(|c| watched(&c))
        .unwrap_or_default()
}

/// The observe runner: the cockpit's own conf, as `layout` resolves it.
pub fn observe() -> Result<String, String> {
    let obs = observe_at(&cockpit_ops::layout::Conf::from_env()?)?;
    serde_json::to_string(&obs).map_err(|e| e.to_string())
}

pub struct CockpitEnsure;

impl CockpitEnsure {
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit.ensure/boot", STREAM, EventKind::new(TICK, BOOT))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(RowCodec {
            stream: STREAM,
            also: &[],
            tag: STATE,
            split: runtime::rows::split_whole,
            join: runtime::rows::join_whole,
        })
    }
}

impl Handler for CockpitEnsure {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK && ev.kind.body == BOOT {
            let first = ev.at + BOOT_DELAY_MS;
            return vec![
                Command::Timer {
                    at: first,
                    kind: EventKind::new(TICK, ""),
                },
                Command::Due { at: first },
            ];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        let Some(obs) = task_kernel::cycle::answer::<Observation>(view, ev, OBSERVE) else {
            return vec![];
        };
        let (next, acts) = decide(&carry, &obs, ev.at);
        task_kernel::cycle::commands_under(STATE, &carry, &next, acts)
    }
}

