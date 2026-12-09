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
        let Some(obs) = task_kernel::flow::answer::<Observation>(view, ev, OBSERVE) else {
            return vec![];
        };
        let (next, acts) = decide(&carry, &obs, ev.at);
        task_kernel::flow::commands(&carry, &next, STATE, acts)
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: CockpitEnsure::boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![UNIT.to_string()],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, |_, _, _| observe())],
        keys: &[],
        wake: task_kernel::wake::keep,
        build: |_| CockpitEnsure.registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("cockpit.ensure.observe", runtime::pools::EffectClass::Host)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn obs(socket: &str) -> Observation {
        Observation {
            socket: Some(socket.into()),
            ..Observation::default()
        }
    }

    fn rig(answer: Result<String, String>) -> TaskRig {
        TaskRig::new(1, CockpitEnsure.registration())
            .expect("rig")
            .double(OBSERVE, move |_| answer.clone())
            .double(UNIT_START_INSTALLED, |_| Ok(String::new()))
    }

    fn started(r: &TaskRig) -> Vec<&runtime::taskrig::Requested> {
        r.requested().iter().filter(|q| q.name == UNIT_START_INSTALLED).collect()
    }

    fn booted(r: &mut TaskRig) {
        let (_, stream, kind) = CockpitEnsure::boot();
        r.tick(stream, kind).expect("boot");
    }

    #[test_id(t2c8bn1)]
    #[test]
    fn a_cockpit_never_seen_before_is_started_under_a_key_naming_the_time() {
        let (next, acts) = decide(&Carry::default(), &obs("s1"), 5_000);
        assert_eq!(next.held, Some(obs("s1")));
        assert_eq!(next.started_ms, 5_000);
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, UNIT_START_INSTALLED);
        assert_eq!(acts[0].key, "cockpit.ensure:5000");
        assert_eq!(acts[0].deadline_ms, START_DEADLINE_MS);
        assert!(acts[0].input.contains(UNIT));
    }

    #[test_id(tq7fdjk)]
    #[test]
    fn an_observation_equal_to_the_one_held_starts_nothing_and_changes_nothing() {
        let carry = Carry {
            held: Some(obs("s1")),
            started_ms: 1,
        };
        let (next, acts) = decide(&carry, &obs("s1"), 9_000);
        assert_eq!(next, carry);
        assert!(acts.is_empty());
    }

    #[test_id(t2c4t3q)]
    #[test]
    fn any_difference_in_the_observation_starts_the_unit_again() {
        let carry = Carry {
            held: Some(obs("s1")),
            started_ms: 1,
        };
        let mut moved = obs("s1");
        moved.conf.mouse = true;
        let (next, acts) = decide(&carry, &moved, 9_000);
        assert_eq!(next.held, Some(moved));
        assert_eq!(next.started_ms, 9_000);
        assert_eq!(acts.len(), 1);
        let (_, acts) = decide(&carry, &obs("s2"), 9_000);
        assert_eq!(acts.len(), 1);
    }

    #[test_id(tjswhq8)]
    #[test]
    fn the_first_look_waits_out_the_boot_delay_and_asks_nothing_before_it() {
        let mut r = rig(Ok(serde_json::to_string(&obs("s1")).expect("json")));
        booted(&mut r);
        assert!(r.requested().is_empty());
        r.advance(BOOT_DELAY_MS - 1).expect("advance");
        assert!(r.requested().is_empty());
        r.advance(1).expect("advance");
        assert_eq!(r.requested()[0].name, OBSERVE);
        assert_eq!(r.requested()[0].at, BOOT_DELAY_MS);
    }

    #[test_id(thkapvv)]
    #[test]
    fn an_observation_answer_starts_the_unit_once_and_the_same_answer_later_does_not() {
        let mut r = rig(Ok(serde_json::to_string(&obs("s1")).expect("json")));
        booted(&mut r);
        r.advance(BOOT_DELAY_MS).expect("advance");
        assert_eq!(started(&r).len(), 1);
        assert_eq!(started(&r)[0].key, format!("cockpit.ensure:{BOOT_DELAY_MS}"));
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(started(&r).len(), 1, "an unchanged cockpit is left alone");
    }

    #[test_id(t1h2awn)]
    #[test]
    fn an_observe_that_fails_starts_nothing() {
        let mut r = rig(Err("no layout conf".into()));
        booted(&mut r);
        r.advance(BOOT_DELAY_MS).expect("advance");
        assert_eq!(r.requested().len(), 1);
        assert!(started(&r).is_empty());
    }

    #[test_id(tcnsd84)]
    #[test]
    fn an_answer_that_is_not_an_observation_starts_nothing() {
        let mut r = rig(Ok("garbage".into()));
        booted(&mut r);
        r.advance(BOOT_DELAY_MS).expect("advance");
        assert!(started(&r).is_empty());
    }
}
