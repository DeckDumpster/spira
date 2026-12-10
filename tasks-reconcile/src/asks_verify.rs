//! `asks.verify`'s row: its decision is the `asks.verify` decider's, called on the decider
//! contract; here are the runners that run an ask's check, close it and withdraw it for the
//! decider.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::asks_verify::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the open asks it declares read by the scheduler.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let decide = Decide::labelled(&config.label);
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "asks.verify.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("asks.verify/boot", STREAM, EventKind::new(TICK, ""))
}

/// The runner of [`CLOSE`]. A close lost at a restart is asked again though it may have run,
/// so a refused close of an ask whose bead reads closed is success.
fn close(lc: &spira_store::lc_call::LcClient, j: &Job) -> Result<String, String> {
    let r = lc
        .call_stdin(
            &[
                "close",
                j.id.as_str(),
                "--reason-file",
                "-",
                "--actor",
                "claude",
            ],
            &j.reason,
        )
        .map_err(|why| format!("{}: {why}", j.id))?;
    if r.code == 0 || shows_closed(lc, &j.id) {
        Ok(j.id.clone())
    } else {
        Err(format!("{}: close exited {}: {}", j.id, r.code, r.why()))
    }
}

/// `content show`, not `show`: an ask has no lifecycle row.
fn shows_closed(lc: &spira_store::lc_call::LcClient, id: &str) -> bool {
    let Ok(text) = lc.answer(&["content", "show", id, "--json"]) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let row = doc.as_array().and_then(|a| a.first()).unwrap_or(&doc);
    spira_config::nonwork::row_closed(spira_config::nonwork::Kind::Ask, row)
}

/// The runner of [`CHECK`]: the operator's `bash -c <cmd>`, bounded, through `proc`. A command
/// that could not run reads as the bound's exit, 124.
pub fn check(proc: &dyn runtime::ports::Proc, input: &str) -> Result<String, String> {
    let j: Job = serde_json::from_str(input).unwrap_or_default();
    if j.cmd.trim().is_empty() {
        return Err(format!("{}: an empty VERIFY command is refused", j.id));
    }
    let out = proc.run(&runtime::ports::ProcSpec {
        prog: "bash".into(),
        args: vec!["-c".into(), j.cmd.clone()],
        stdin: vec![],
        deadline: std::time::Duration::from_secs(j.timeout_secs.max(1)),
    });
    let (rc, output) = match out {
        Ok(o) => (
            o.code.unwrap_or(124),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(why) => (124, why),
    };
    serde_json::to_string(&CheckOutcome {
        id: j.id,
        rc,
        output,
    })
    .map_err(|e| e.to_string())
}

/// The store requests' runner, by `spec.name`. A work bead already past the builder's hands is
/// left alone by the withdraw.
pub fn run(e: &impl crate::Host, spec: &runtime::EffectSpec) -> Result<String, String> {
    let j: Job = serde_json::from_str(&spec.input).unwrap_or_default();
    match spec.name.as_str() {
        CLOSE => close(&crate::lc(e), &j),
        WITHDRAW => {
            let client = crate::lc(e);
            let lc = mail::lc::Routed {
                client: Ok(&client),
                unserved: &mail::lc::LcProgram,
            };
            match mail::lc::lift_ask(&lc, &j.work, mail::lc::Lift::Withdraw, "claude") {
                None => Ok(format!("{}/{}", j.id, j.work)),
                Some(w) => Err(format!("{}/{}: {w}", j.id, j.work)),
            }
        }
        other => Err(format!("{NAME}: no runner for {other}")),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "asks",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "checks",
        drop: &[],
    },
    runtime::rows::Part::Field("watch"),
];

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (CLOSE, |e, _, s| run(e, s)),
            (WITHDRAW, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("asks.verify.check", runtime::pools::EffectClass::Host),
    ("asks.verify.close", runtime::pools::EffectClass::Store),
    ("asks.verify.withdraw", runtime::pools::EffectClass::Store),
];
