//! `watch.refusals`'s row: its decision is the `watch.refusals` decider's, called on the decider
//! contract with the store's refused events read by the scheduler; here is the runner that files
//! the incident it asks for.

use decider::Decider;
pub use deciders::watch_refusals::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the refused events it declares read by the scheduler.
pub fn registration() -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "watch.refusals.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, Config::pinned(), wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.refusals/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "filed",
    drop: &[],
}];

/// The filing: an incident, in-process, exactly as `incident file <title> -` files it.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), declare)
        .map(|_| format!("filed {}", f.title))
}

/// A refusal class over its baseline is a count in a window, with no reading kept to end it.
pub fn declare(e: &mut incident::intake::Env) {
    e.clear = incident::clear::no_clear();
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["refusals/"],
            looks: &[
                "lifecycle/",
                "locks/lifecycle/",
                "planning/",
                "readiness/",
                "incidents/",
            ],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(FILE, |_, _, s| file(&s.input))],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("watch.refusals.file", runtime::pools::EffectClass::Store)];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tdz08wg)]
    #[test]
    fn a_filing_with_unreadable_input_is_refused() {
        let err = file("{").unwrap_err();
        assert!(err.starts_with(FILE), "{err}");
    }

    #[test_id(txdfafg)]
    #[test]
    fn a_refusal_class_incident_declares_it_has_no_clear() {
        assert_eq!(
            incident::intake::declaration_of(declare),
            incident::clear::no_clear()
        );
    }
}
