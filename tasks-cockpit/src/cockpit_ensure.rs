//! `cockpit.ensure`'s row: its decision is the `cockpit-ensure` decider's, called on the decider
//! contract; here are the observe that stats the cockpit's inputs and asks tmux for the server's
//! identity, and the row's wake: its files, the tmux socket directory, the config layers and its
//! unit's end. It starts no program and reads no `/proc`, and runs only when one of those moves.

use std::path::Path;
use std::time::UNIX_EPOCH;

use decider::Decider;
pub use deciders::cockpit_ensure::*;
use runtime::event::{EventKind, Registration, RowCodec};
use spira_config::cockpit_hooks;
use task_kernel::decide::{Decides, Wiring};

pub const KEYS: &[&str] = &[];
pub const EFFECTS: &[&str] = &[OBSERVE, UNIT_START_INSTALLED];

/// The decider on its own stream.
pub fn registration() -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, (), wiring)).with_rows(RowCodec {
        stream: STREAM,
        also: &[],
        tag: STATE,
        split: runtime::rows::split_whole,
        join: runtime::rows::join_whole,
    })
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("cockpit.ensure/boot", STREAM, EventKind::new(TICK, ""))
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| Decide::min_gap_ms(&()),
        files,
        units: |_| vec![UNIT.to_string()],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[],
        keys: &[],
        wake: task_kernel::wake::keep,
        build: |_| registration(),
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
        let mut r = TaskRig::new(1, registration())
            .expect("rig")
            .double(OBSERVE, move |_| answer.clone())
            .double(UNIT_START_INSTALLED, |_| Ok(String::new()));
        let (_, stream, kind) = boot();
        r.tick(stream, kind).expect("boot");
        r
    }

    fn started(r: &TaskRig) -> usize {
        r.requested()
            .iter()
            .filter(|q| q.name == UNIT_START_INSTALLED)
            .count()
    }

    #[test_id(t5n2oyy)]
    #[test]
    fn the_decider_names_the_runtimes_unit_start_and_the_row_the_unit_it_starts() {
        assert_eq!(UNIT_START_INSTALLED, runtime::units::UNIT_START_INSTALLED);
        assert_eq!(UNIT, "cockpit-ensure.service");
    }

    #[test_id(tefxbre)]
    #[test]
    fn the_first_look_waits_out_the_boot_delay_then_starts_the_unit_once_for_an_unchanged_cockpit() {
        let mut r = rig(Ok(serde_json::to_string(&obs("s1")).expect("json")));
        r.advance(BOOT_DELAY_MS - 1).expect("advance");
        assert!(r.requested().is_empty());
        r.advance(1).expect("advance");
        assert_eq!(r.requested()[0].name, OBSERVE);
        assert_eq!(r.requested()[0].at, BOOT_DELAY_MS);
        let start = r
            .requested()
            .iter()
            .find(|q| q.name == UNIT_START_INSTALLED)
            .expect("the unit is started");
        assert_eq!(start.key, format!("cockpit.ensure:{BOOT_DELAY_MS}"));
        r.deliver(STREAM, EventKind::new(TICK, "")).expect("tick");
        assert_eq!(started(&r), 1, "an unchanged cockpit is left alone");
    }

    #[test_id(toei66e)]
    #[test]
    fn an_observe_that_fails_starts_nothing() {
        let mut r = rig(Err("no layout conf".into()));
        r.advance(BOOT_DELAY_MS).expect("advance");
        assert_eq!(r.requested().len(), 1);
        assert_eq!(started(&r), 0);
    }
}
