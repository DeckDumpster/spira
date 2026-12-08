//! The store server's unit over time: the shipped unit file under systemd's job and start-limit
//! rules, watched by the reconciler's own unit row, on the virtual clock. The test sandbox has no
//! user manager, so the rules are modelled: a `restart` of a unit that is starting runs the start
//! again, a `start` merges into the job already running, and a start past `StartLimitBurst` within
//! `StartLimitIntervalSec` leaves the unit failed with nothing left to retry it.

use std::sync::{Arc, Mutex};

use reconciler::rows::world::{duties, World};
use reconciler::{Activation, Config, Host, Mail, Seams};
use reconciler_engine::table::{Engine, EngineConfig, MemIncidents, MemRecords, Wake};
use runtime::ports::{Clock, VirtualClock};

const STORE: &str = "lc-serve.service";
const SECOND: u64 = 1000;
const STOP_MS: u64 = 35;
const READY_MS: u64 = 340;
const LONG_AGO: u64 = 3600 * SECOND;

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Active,
    Stopping { until: u64 },
    Activating { until: u64 },
    AutoRestart { at: u64 },
    Failed(&'static str),
}

struct Unit {
    on_failure: bool,
    restart_ms: u64,
    interval_ms: u64,
    burst: usize,
    state: State,
    window: (u64, usize),
    starts: Vec<u64>,
    crashes_on_start: bool,
}

fn setting(text: &str, key: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .next_back()
        .map(str::to_string)
}

fn number(text: &str, key: &str, default: u64) -> u64 {
    setting(text, key).map_or(default, |v| {
        v.parse()
            .unwrap_or_else(|_| panic!("{key}={v} is not a number of seconds"))
    })
}

impl Unit {
    /// Running for an hour, so its first start is outside every limit window. Unset keys take
    /// systemd's own defaults.
    fn running(text: &str) -> Unit {
        Unit {
            on_failure: matches!(
                setting(text, "Restart").as_deref(),
                Some("on-failure" | "always")
            ),
            restart_ms: number(text, "RestartSec", 0) * SECOND,
            interval_ms: number(text, "StartLimitIntervalSec", 10) * SECOND,
            burst: number(text, "StartLimitBurst", 5) as usize,
            state: State::Active,
            window: (0, 0),
            starts: Vec::new(),
            crashes_on_start: false,
        }
    }

    fn begin_start(&mut self, now: u64) {
        if self.interval_ms > 0 {
            if self.window.1 == 0 || now >= self.window.0 + self.interval_ms {
                self.window = (now, 0);
            }
            if self.window.1 >= self.burst {
                self.state = State::Failed("start-limit-hit");
                return;
            }
            self.window.1 += 1;
        }
        self.starts.push(now);
        self.state = State::Activating {
            until: now + READY_MS,
        };
    }

    fn advance(&mut self, to: u64) {
        loop {
            match self.state {
                State::Stopping { until } if until <= to => self.begin_start(until),
                State::AutoRestart { at } if at <= to => self.begin_start(at),
                State::Activating { until } if until <= to => {
                    if self.crashes_on_start {
                        self.crash(until);
                    } else {
                        self.state = State::Active;
                    }
                }
                _ => return,
            }
        }
    }

    fn crash(&mut self, now: u64) {
        self.state = if self.on_failure {
            State::AutoRestart {
                at: now + self.restart_ms,
            }
        } else {
            State::Failed("exit-code")
        };
    }

    fn verb(&mut self, verb: &str, now: u64) {
        match (verb, self.state) {
            ("restart", State::Active | State::Activating { .. }) => {
                self.state = State::Stopping {
                    until: now + STOP_MS,
                }
            }
            ("restart" | "start", State::AutoRestart { .. } | State::Failed(_)) => {
                self.begin_start(now)
            }
            ("restart" | "start", _) => {}
            (other, _) => panic!("the reconciler asked systemd to {other}"),
        }
    }

    fn is_active(&self) -> &'static str {
        match self.state {
            State::Active => "active",
            State::Stopping { .. } => "deactivating",
            State::Activating { .. } | State::AutoRestart { .. } => "activating",
            State::Failed(_) => "failed",
        }
    }
}

fn shipped_store_unit() -> String {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    std::fs::read_to_string(root.join("systemd").join(STORE)).unwrap()
}

struct Manager(Arc<Mutex<Unit>>);

impl Host for Manager {
    fn unit_state(&self, verb: &str, _: &str) -> Result<String, String> {
        Ok(if verb == "is-enabled" {
            "enabled"
        } else {
            self.0.lock().unwrap().is_active()
        }
        .into())
    }
    fn list_enable(&self) -> String {
        format!("{STORE}\n")
    }
    fn free_pct(&self, _: &str) -> Option<i64> {
        Some(90)
    }
    fn lc(&self, _: &[&str]) -> Result<String, String> {
        Err("no store".into())
    }
    fn certified_list(&self, _: &std::path::Path) -> String {
        String::new()
    }
    fn config(&self, _: &[&str]) -> String {
        String::new()
    }
    fn stranded_runners(&self, _: &std::path::Path) -> Result<String, String> {
        Ok(String::new())
    }
    fn send_mail(&self, _: &Mail) -> Result<(), String> {
        Ok(())
    }
    fn activation(&self) -> Result<Option<Activation>, String> {
        Ok(None)
    }
}

/// A hand `restart` of the running store server, then the reconciler's unit row woken by the
/// unit's change `after_ms` later, its remedy applied to the unit. Returns what the reconciler
/// asked systemd for, and the starts made.
fn restart_watched_by_the_reconciler(after_ms: u64) -> (Vec<String>, Vec<u64>, State) {
    let dir = testkit::TempDir::new("store-redrive");
    let asked = dir.path().join("asked");
    let systemctl = dir.path().join("systemctl");
    testkit::write_exe(
        &systemctl,
        &format!("#!/bin/sh\necho \"$2 $3\" >> '{}'\n", asked.display()),
    );

    let unit = Arc::new(Mutex::new(Unit::running(&shipped_store_unit())));
    let seams = Seams {
        systemctl: systemctl.display().to_string(),
        ..Seams::bare()
    };
    let mut cfg = Config::from_lookup(
        &|_| Ok("1".into()),
        seams,
        dir.path().join("run"),
        dir.path().display().to_string(),
        0,
        String::new(),
    )
    .unwrap();
    cfg.log = dir.path().join("reconciler.log");
    cfg.ctrl_path = dir.path().join("ctrl");
    let cfg = cfg.with_host(Arc::new(Manager(unit.clone())));
    let world = World {
        config: Arc::new(move || Ok(cfg.clone())),
        stranded_due: Arc::new(Default::default),
    };

    let clock = VirtualClock::new(0);
    let engine_cfg = EngineConfig {
        backstop_ms: 300 * SECOND,
        step_budget: 8,
        handoff: 3,
        grace_ms: 600 * SECOND,
    };
    let mut engine = Engine::new(
        engine_cfg,
        Arc::new(clock.clone()),
        Box::new(MemRecords::default()),
        Box::new(MemIncidents::default()),
    );
    for parts in duties(&world, 120 * SECOND).unwrap() {
        engine.register_parts(parts).unwrap();
    }

    unit.lock().unwrap().verb("restart", clock.now_ms());
    clock.advance_to(after_ms);
    unit.lock().unwrap().advance(after_ms);
    engine.wake(&Wake::Unit(STORE.into()));
    let asked: Vec<String> = std::fs::read_to_string(&asked)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    for line in &asked {
        let (verb, named) = line.split_once(' ').unwrap();
        assert_eq!(named, STORE);
        unit.lock().unwrap().verb(verb, clock.now_ms());
    }
    let mut unit = unit.lock().unwrap();
    unit.advance(10 * SECOND);
    (asked, unit.starts.clone(), unit.state)
}

#[test_id(tcm698r)]
#[test]
fn one_restart_of_the_store_server_is_one_start_though_the_reconciler_sees_it_mid_job() {
    for (phase, after_ms) in [("stopping", 10), ("starting", 100)] {
        let (asked, starts, state) = restart_watched_by_the_reconciler(after_ms);
        assert!(
            asked.iter().any(|a| a.ends_with(STORE)),
            "positive control: the reconciler acted while {phase}"
        );
        assert_eq!(
            (starts.len(), state),
            (1, State::Active),
            "seen while {phase}: started at {starts:?} ms"
        );
    }
}

/// Restarts `unit` every `every` ms, `times` times, with no one else acting, then leaves it 10 s.
fn restarted_in_a_burst(unit: &mut Unit, times: u64, every: u64) {
    for n in 0..times {
        let at = LONG_AGO + n * every;
        unit.advance(at);
        unit.verb("restart", at);
    }
    unit.advance(LONG_AGO + (times - 1) * every + 10 * SECOND);
}

// covers: UC-instance-lifecycle-31
#[test_id(t0qul4m)]
#[test]
fn a_burst_of_restarts_that_would_hit_a_start_limit_leaves_the_store_server_running() {
    let mut limited = Unit::running(
        "Restart=on-failure\nRestartSec=5\nStartLimitIntervalSec=60\nStartLimitBurst=5\n",
    );
    restarted_in_a_burst(&mut limited, 6, SECOND);
    assert_eq!(
        limited.state,
        State::Failed("start-limit-hit"),
        "positive control: a limited unit is left failed"
    );

    let mut unit = Unit::running(&shipped_store_unit());
    restarted_in_a_burst(&mut unit, 20, SECOND);
    assert_eq!(
        unit.state,
        State::Active,
        "{STORE} is left {:?} after {} starts",
        unit.state,
        unit.starts.len()
    );
}

// covers: UC-instance-lifecycle-31
#[test_id(t4hx1wm)]
#[test]
fn a_store_server_that_crashes_on_every_start_is_redriven_until_one_stays_up() {
    let mut unit = Unit::running(&shipped_store_unit());
    unit.crashes_on_start = true;
    unit.crash(LONG_AGO);
    let healed = LONG_AGO + 600 * SECOND;
    unit.advance(healed);
    assert!(
        !matches!(unit.state, State::Failed(_)),
        "{STORE} is left {:?} after {} starts",
        unit.state,
        unit.starts.len()
    );
    let widest = unit.starts.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(
        unit.starts.len() > 60 && widest <= 10 * SECOND,
        "{} starts, widest gap {widest} ms",
        unit.starts.len()
    );

    unit.crashes_on_start = false;
    unit.advance(healed + 10 * SECOND);
    assert_eq!(unit.state, State::Active);
}
