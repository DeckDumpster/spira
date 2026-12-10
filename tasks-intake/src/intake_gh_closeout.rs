//! `intake.gh_closeout`'s row: the decision is the `intake-gh-closeout` decider's, called on the
//! decider contract with the store's pending close-outs as a declared fact. Here are the halt
//! probe and the drain's runner body, which the GitHub worker calls.

use std::collections::BTreeMap;

use crate::Host;
use decider::{Decider, Values};
pub use deciders::intake_gh_closeout::*;
use gh_intake::closeout::{self, Deps};
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

use super::trigger_groom::halted;

/// The decider on its own stream, with the pending read it declares made by the scheduler.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "intake.gh_closeout.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring)).with_facts(&asks)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("intake.gh_closeout/boot", STREAM, EventKind::new(TICK, ""))
}

/// `intake.gh_closeout.observe`: whether the world is halted.
pub fn run_observe<E: Host>(e: &E, _key: &str, _s: &EffectSpec) -> Result<String, String> {
    serde_json::to_string(&Halt { halted: halted(e) }).map_err(|e| e.to_string())
}

/// `intake.gh_closeout.drain`: one drain over `d`, its log as the answer. `input` is the pinned
/// config the task asked with.
pub fn drain(d: &Deps, run: &std::path::Path, input: &str) -> Result<String, String> {
    let config: BTreeMap<String, String> =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let skuld_label = config
        .get("SPIRA_SKULD_LABEL")
        .cloned()
        .ok_or("SPIRA_SKULD_LABEL is not in the pinned config — refusing")?;
    Ok(closeout::drain(
        d,
        &closeout::Ctx {
            run: run.to_path_buf(),
            skuld_label,
        },
    )
    .join("\n"))
}

/// The mail program a drain's input pins, if it names one.
pub fn mail_bin(input: &str) -> Option<String> {
    serde_json::from_str::<BTreeMap<String, String>>(input)
        .ok()?
        .remove("SPIRA_MAIL_BIN")
        .filter(|m| !m.is_empty())
}


// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["gh-closeout/"],
            looks: &[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "intake.gh_closeout.drain",
        runtime::pools::EffectClass::Forge,
    ),
    (
        "intake.gh_closeout.observe",
        runtime::pools::EffectClass::Store,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t26ibaj)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build()
    {
        use crate::tests::{pins, Nowhere, Pins};
        let row = Row::<Pins, Nowhere>::TASK;
        let keys = row.keys.concat();
        let s = pins(&keys, &[(CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove(CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }
}
