//! `watch.mend`'s row: its decision is the `watch.mend` decider's, called on the decider
//! contract with the store's `mend-watch --times` read by the scheduler; here are the runners that
//! read the scoped stops, append the mend-watch log and lift a stop for it.

use decider::Decider;
pub use deciders::watch_mend::*;
use runtime::event::*;
use spira_config::process::cfg;
use spira_config::scoped_stop;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

pub const KEYS: &[&str] = &["SPIRA_RUN"];
/// The least time between two ticks.
pub const CADENCE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub run: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            run: cfg("SPIRA_RUN")?,
        })
    }
}

/// The decider on its own stream, refused when the runners' config does not resolve.
pub fn registration(config: Result<Config, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.mend.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, (), wiring))
        .with_refused(config.err())
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.mend/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("seeded"),
    runtime::rows::Part::Field("seen"),
];

/// The observe: per scoped stop with a `bead:ID=STATE` condition, whether the bead's `history`
/// over [`LcClient`] shows it entering the state since the stop was set.
pub fn observe(cfg: &Config) -> Result<Stops, String> {
    let lc = LcClient::configured()?;
    let run = std::path::Path::new(&cfg.run);
    let mut stops = vec![];
    for s in scoped_stop::repo_stops(run) {
        let Some(cond) = scoped_stop::bead_condition(&s.until) else {
            continue;
        };
        let (bead, state, reached) = match cond {
            Ok((bead, state)) => {
                let reached = lc
                    .answer(&["history", bead.as_str(), "--machine", "bead"])
                    .map_err(|e| format!("cannot tell: {e}"))
                    .and_then(|o| {
                        serde_json::from_str::<Vec<serde_json::Value>>(&o)
                            .map_err(|e| format!("cannot tell: history {bead}: {e}"))
                    })
                    .map(|rows| scoped_stop::entered_state(&rows, &state, s.since));
                (bead, state, reached)
            }
            Err(e) => (String::new(), String::new(), Err(e)),
        };
        stops.push(Stop {
            repo: s.repo,
            bead,
            state,
            since: s.since,
            reached,
        });
    }
    Ok(Stops { stops })
}

/// `run/mend-watch.log`, the `mend-watch|log` read contract: the line as is, no prefix.
pub fn log_append(cfg: &Config, line: &str) -> Result<String, String> {
    use std::io::Write;
    if line.is_empty() {
        return Err("watch.mend: an empty log line is refused".into());
    }
    let path = std::path::Path::new(&cfg.run).join("mend-watch.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

/// `scoped_stop::unpause_repo` for the stop the decider found reached; a stop already gone or
/// re-set since (a different `since`) is left alone.
pub fn lift_stop(
    cfg: &Config,
    say_stop: &dyn Fn((String, Option<serde_json::Value>)),
    input: &str,
) -> Result<String, String> {
    let lift: Lift =
        serde_json::from_str(input).map_err(|e| format!("watch.mend.lift_stop: {e}"))?;
    let run = std::path::Path::new(&cfg.run);
    if !scoped_stop::repo_stops(run)
        .iter()
        .any(|s| s.repo == lift.repo && s.since == lift.since)
    {
        return Ok(format!("no stop on {} since {}", lift.repo, lift.since));
    }
    let lifted = scoped_stop::unpause_repo(run, &lift.repo, &[]);
    say_stop(spira_pub::standing::repo_stop_now(run, &lift.repo));
    lifted.map(|_| format!("lifted {}", lift.repo))
}

/// The row's observe runner: it reads the pinned config through the door.
pub fn run_observe() -> Result<String, String> {
    serde_json::to_string(&observe(&Config::pinned()?)?).map_err(|e| e.to_string())
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// Says a stop a task lifted on its `stop/` topic.
    fn say_stop(&self, stop: (String, Option<serde_json::Value>));
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["mendings/", "mends/", "history/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_STOPS,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, _| run_observe()),
            (LOG_APPEND, |_, _, s| {
                log_append(&Config::pinned()?, &s.input)
            }),
            (LIFT_STOP, |e, _, s| {
                lift_stop(&Config::pinned()?, &|stop| e.say_stop(stop), &s.input)
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| registration(Config::pinned()),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.mend.lift_stop", runtime::pools::EffectClass::Host),
    ("watch.mend.log_append", runtime::pools::EffectClass::Host),
    ("watch.mend.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            run: "nowhere/run-x".into(),
        }
    }

    #[test_id(tfuofwa)]
    #[test]
    fn an_empty_log_line_is_refused_before_any_file_is_named() {
        let err = log_append(&config(), "").unwrap_err();
        assert!(err.contains("empty log line"), "{err}");
    }

    #[test_id(tl14iq4)]
    #[test]
    fn a_lift_with_unreadable_input_is_refused_and_says_no_stop() {
        let said = std::cell::Cell::new(false);
        let err = lift_stop(&config(), &|_| said.set(true), "{").unwrap_err();
        assert!(err.starts_with("watch.mend.lift_stop"), "{err}");
        assert!(!said.get());
    }
}
