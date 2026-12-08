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

use crate::tasks::d::pattern;
use crate::watchers::carried;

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
pub fn files(_: &crate::Settings) -> Vec<std::path::PathBuf> {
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
        let Some(obs) = pattern::answer::<Observation>(view, ev, OBSERVE) else {
            return vec![];
        };
        let (next, acts) = decide(&carry, &obs, ev.at);
        pattern::commands(STATE, &carry, &next, acts)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn obs() -> Observation {
        Observation {
            socket: Some("7:8.9".into()),
            moved_ns: Some(4),
            down: false,
            health_mtime_ns: Some(5),
            layout_mtime_ns: Some(6),
            conf: Conf {
                right_pct: 33,
                mouse: true,
                clipboard: true,
                idle_secs: 21_600,
            },
        }
    }

    fn held(o: &Observation) -> Carry {
        Carry {
            held: Some(o.clone()),
            started_ms: NOW,
        }
    }

    fn starts(carry: &Carry, o: &Observation, now: u64) -> usize {
        decide(carry, o, now).1.len()
    }

    #[test_id(tq1pjzg)]
    #[test]
    fn the_first_tick_starts_the_unit_once_and_names_it() {
        let (next, acts) = decide(&Carry::default(), &obs(), NOW);
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].input.as_str()),
            (
                UNIT_START_INSTALLED,
                serde_json::to_string(&UnitHandle::named(UNIT))
                    .unwrap()
                    .as_str()
            )
        );
        assert_eq!(next, held(&obs()));
    }

    #[test_id(t1gtw9l)]
    #[test]
    fn an_equal_observation_starts_nothing_and_leaves_the_carry_alone() {
        let c = held(&obs());
        let (next, acts) = decide(&c, &obs(), NOW + 3_600_000);
        assert!(acts.is_empty());
        assert_eq!(next, c);
    }

    #[test_id(t7gc5mx)]
    #[test]
    fn each_moved_input_starts_the_unit_once_and_is_then_held() {
        let base = obs();
        type Move = (&'static str, fn(&mut Observation));
        let moved: [Move; 9] = [
            ("the socket rebound", |o| o.socket = Some("7:8.10".into())),
            ("the server gone", |o| o.socket = None),
            ("a hook stamped a change", |o| o.moved_ns = Some(5)),
            ("down marker added", |o| o.down = true),
            ("health mtime", |o| o.health_mtime_ns = Some(7)),
            ("layout mtime", |o| o.layout_mtime_ns = Some(8)),
            ("layout binary removed", |o| o.layout_mtime_ns = None),
            ("right pct", |o| o.conf.right_pct = 40),
            ("mouse", |o| o.conf.mouse = false),
        ];
        for (what, change) in moved {
            let mut o = base.clone();
            change(&mut o);
            let (next, acts) = decide(&held(&base), &o, NOW + 60_000);
            assert_eq!(acts.len(), 1, "{what}");
            assert_eq!(
                starts(&next, &o, NOW + 120_000),
                0,
                "{what}: held after its start"
            );
        }
        let mut down = base.clone();
        down.down = true;
        assert_eq!(
            starts(&held(&down), &base, NOW + 60_000),
            1,
            "down marker removed"
        );
    }

    fn answered(view: &mut Projection, n: u32, at: u64, o: &Observation) -> Vec<Command> {
        let event = |id: String, kind: EventKind, cause: Option<EventId>| Event {
            id: EventId(id),
            stream: StreamKey(STREAM.into()),
            kind,
            at,
            cause,
            correlation: CorrelationId("c".into()),
        };
        let spec = serde_json::json!({"spec": {"name": OBSERVE}}).to_string();
        let asked = event(
            format!("r{n}"),
            EventKind::new(EFFECT_REQUESTED, &spec),
            None,
        );
        view.push(&asked);
        let body = serde_json::to_string(o).unwrap();
        let answer = event(
            format!("a{n}"),
            EventKind::new(EFFECT_SUCCEEDED, &body),
            Some(asked.id),
        );
        view.push(&answer);
        let out = CockpitEnsure.handle(&Ctx::new(at, 0), view, &answer);
        for (i, c) in out.iter().enumerate() {
            if let Command::Emit(kind) = c {
                view.push(&event(format!("s{n}.{i}"), kind.clone(), None));
            }
        }
        out
    }

    #[test_id(thecha6)]
    #[test]
    fn an_unchanged_observation_hours_after_a_start_arms_no_deadline_and_starts_nothing() {
        // (unit starts asked, deadlines armed)
        let asked = |out: Vec<Command>| {
            let (mut starts, mut dues) = (0, vec![]);
            for c in out {
                match c {
                    Command::Effect(e) if e.name == UNIT_START_INSTALLED => starts += 1,
                    Command::Due { at } => dues.push(at),
                    _ => {}
                }
            }
            (starts, dues)
        };
        let mut view = Projection::default();
        let first = asked(answered(&mut view, 1, NOW, &obs()));
        let later = asked(answered(&mut view, 2, NOW + 7 * 3_600_000, &obs()));
        assert_eq!((first, later), ((1, vec![]), (0, vec![])));
    }

    #[test_id(tlr5ye8)]
    #[test]
    fn a_start_is_recorded_under_the_observation_it_ran_against_so_a_red_is_not_retried() {
        let mut o = obs();
        o.down = true;
        let (next, acts) = decide(&held(&obs()), &o, NOW + 60_000);
        assert_eq!(acts.len(), 1);
        assert_eq!(next.held.as_ref(), Some(&o));
        assert_eq!(
            starts(&next, &o, NOW + 120_000),
            0,
            "the unit's failure is not an input"
        );
    }

    #[test_id(trz0d8o)]
    #[test]
    fn observe_reads_the_down_marker_the_release_binaries_and_the_conf_it_is_given() {
        let dir = testkit::TempDir::new("cockpit-ensure-observe");
        let (run, release) = (dir.join("run"), dir.join("release"));
        for d in [&run, &release.join("bin")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let conf = cockpit_ops::layout::Conf {
            spira_release: release.display().to_string(),
            cock: dir.join("cockpit"),
            run: run.clone(),
            cwd: String::new(),
            right_pct: 41,

            idle_secs: 99,
            mouse_on: false,
            clipboard_on: false,
            spira_repo: String::new(),
            spira_conf: None,
            runtime_dir: None,
        };
        let before = observe_at(&conf).unwrap();
        assert_eq!(
            (before.down, before.health_mtime_ns, before.layout_mtime_ns),
            (false, None, None)
        );
        assert_eq!(
            before.conf,
            Conf {
                right_pct: 41,
                mouse: false,
                clipboard: false,
                idle_secs: 99
            }
        );
        std::fs::write(conf.down_marker(), "").unwrap();
        std::fs::write(release.join("bin/lc-view"), "").unwrap();
        let after = observe_at(&conf).unwrap();
        assert!(
            after.down && after.health_mtime_ns.is_some() && after.layout_mtime_ns.is_none(),
            "{after:?}"
        );
        assert_ne!(before, after);
    }

    #[test_id(ty7csqz)]
    #[test]
    fn an_idle_observe_reads_no_proc_and_sees_the_stamp_and_the_socket() {
        use std::os::unix::net::UnixListener;
        let dir = testkit::TempDir::new("cockpit-ensure-idle");
        let (run, release, socks) = (dir.join("run"), dir.join("release"), dir.join("socks"));
        for d in [&run, &release.join("bin"), &socks] {
            std::fs::create_dir_all(d).unwrap();
        }
        let _env = testkit::env(&[("TMUX_TMPDIR", Some(socks.to_str().unwrap()))]);
        let tmux_dir = cockpit_hooks::socket_dir();
        std::fs::create_dir_all(&tmux_dir).unwrap();
        let conf = cockpit_ops::layout::Conf {
            spira_release: release.display().to_string(),
            cock: dir.join("cockpit"),
            run: run.clone(),
            cwd: String::new(),
            right_pct: 41,
            idle_secs: 99,
            mouse_on: false,
            clipboard_on: false,
            spira_repo: String::new(),
            spira_conf: None,
            runtime_dir: None,
        };
        let listener = UnixListener::bind(tmux_dir.join("default")).unwrap();
        let first = observe_at(&conf).unwrap();
        assert!(
            first.socket.is_some() && first.moved_ns.is_none(),
            "{first:?}"
        );
        assert_eq!(observe_at(&conf).unwrap(), first, "nothing moved");

        std::fs::write(cockpit_hooks::stamp(&run), "").unwrap();
        let stamped = observe_at(&conf).unwrap();
        assert_ne!(stamped, first);
        assert!(stamped.moved_ns.is_some());

        drop(listener);
        assert_eq!(
            observe_at(&conf).unwrap().socket,
            None,
            "a refused connect is no server"
        );
        std::fs::remove_file(tmux_dir.join("default")).unwrap();
        let _rebound = UnixListener::bind(tmux_dir.join("default")).unwrap();
        let rebound = observe_at(&conf).unwrap();
        assert!(
            rebound.socket.is_some() && rebound.socket != first.socket,
            "a new inode is another server"
        );
    }

    #[test_id(t092cnj)]
    #[test]
    fn the_unit_it_starts_is_one_the_installer_ships() {
        let m = install::manifest::build(&install::manifest::Inputs::default());
        assert!(
            m.units.iter().any(|u| u.name == UNIT),
            "{UNIT} is not in the manifest"
        );
    }
}
