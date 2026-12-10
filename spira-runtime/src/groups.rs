//! The task groups the service composes. The rows themselves are declared by the groups; what the
//! host does with them is `runtime_host::Composition`.

use std::sync::OnceLock;

use runtime::units;
use runtime_host::facts::STORE_CALL;
use runtime_host::Composition;
use task_kernel::answers::WATCH_PUBLISH;

use crate::{Effects, Settings};

/// One row of the service's task table.
pub type Task = task_kernel::Task<Settings, Effects>;

include!(concat!(env!("OUT_DIR"), "/declared.rs"));

/// Effects the scheduler runs itself: the watch publish and the store call, and the reload of the
/// scheduler's own `submission` source, a counter bumped inside this process. The unit manager's
/// verbs are the host program's.
static SHARED: &[(&str, crate::effects::Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
    (STORE_CALL, |e, _, s| {
        runtime_host::facts::store_call(
            &e.world.lc_socket,
            runtime_host::facts::FETCH_BOUND,
            &s.input,
        )
    }),
    (
        tasks_sentinel::submission_provision::UNIT_RESTART,
        |_, _, s| runtime_host::sources::submission::reload(s.input.trim()),
    ),
];

/// Effects that run through a halt whichever task asks for them: a watch topic is how a stopped
/// world still reaches the Concierge.
const SIGNAL_EFFECTS: &[&str] = &[WATCH_PUBLISH];

/// The class of the effects no single group owns.
const SHARED_CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (WATCH_PUBLISH, runtime::pools::EffectClass::Host),
    (STORE_CALL, runtime::pools::EffectClass::Store),
    (units::UNIT_FACTS, runtime::pools::EffectClass::Unit),
    (units::UNIT_LIVE_DWARVES, runtime::pools::EffectClass::Unit),
    (units::UNIT_LIVE_ROUNDS, runtime::pools::EffectClass::Unit),
    (
        units::UNIT_START_INSTALLED,
        runtime::pools::EffectClass::Unit,
    ),
    (units::UNIT_RESTART, runtime::pools::EffectClass::Unit),
    (units::UNIT_START, runtime::pools::EffectClass::Unit),
    (units::UNIT_STOP, runtime::pools::EffectClass::Unit),
];

/// The groups and what the host cannot read from their rows.
pub static COMPOSITION: Composition<Settings, Effects> = Composition {
    groups: GROUPS,
    shared: SHARED,
    signal_effects: SIGNAL_EFFECTS,
    classes: GROUP_CLASSES,
    shared_classes: SHARED_CLASSES,
    declared: DECLARED,
    extra_forge_kinds: |_| Default::default(),
    unit_ran: task_kernel::unit_ran::NAME,
    repin_hold,
    routes: OnceLock::new(),
};

/// Why a re-pin of `key` waits: the batcher is driving a round on a key it pins.
fn repin_hold(engine: &runtime::Engine, key: &str) -> Option<&'static str> {
    let driving = engine
        .carry_body(
            deciders::batcher_local::NAME,
            deciders::batcher_local::STATE,
        )
        .is_some_and(|b| deciders::batcher_local::driving(&b));
    (driving && deciders::batcher_local::KEYS.contains(&key))
        .then_some("the batcher to finish the round it is driving")
}

/// Every row of every composed group.
pub fn all() -> impl Iterator<Item = &'static Task> {
    COMPOSITION.all()
}

/// The rows whose declaration names a module of crate `krate`.
pub fn rows_of(krate: &'static str) -> impl Iterator<Item = &'static Task> {
    all().filter(move |t| ROW_CRATES.iter().any(|(n, c)| *n == t.name && *c == krate))
}

/// How many of `tables` give `request` a class.
#[cfg(test)]
fn classed_in(tables: &[&[(&str, runtime::pools::EffectClass)]], request: &str) -> usize {
    tables
        .iter()
        .flat_map(|t| t.iter())
        .filter(|(name, _)| *name == request)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0vwr50)]
    #[test]
    fn a_request_a_decider_pools_is_classed_by_no_one_else_and_a_second_statement_is_found() {
        let pooled = [("x.fetch", runtime::pools::EffectClass::Store)];
        assert_eq!(classed_in(&[&pooled, &pooled], "x.fetch"), 2);
        let tables: Vec<&[(&str, runtime::pools::EffectClass)]> = GROUP_CLASSES
            .iter()
            .copied()
            .chain([SHARED_CLASSES])
            .collect();
        for (request, _) in DECIDER_CLASSES {
            assert_eq!(classed_in(&tables, request), 1, "{request}");
        }
    }

    fn batchers_with(
        round: deciders::batcher_local::State,
        settings: &crate::Settings,
    ) -> runtime::Engine {
        use deciders::batcher_local as bl;
        let carry = bl::Kept {
            carry: bl::Carry {
                repos: [(
                    "r".to_string(),
                    bl::RepoCarry {
                        state: round,
                        ..Default::default()
                    },
                )]
                .into(),
            },
            ..Default::default()
        };
        let journal = runtime::MemJournal::new();
        let rows =
            task_kernel::decide::split::<bl::Decide>(&serde_json::to_string(&carry).unwrap());
        runtime::journal::Journal::commit(
            &*journal,
            &runtime::journal::Turn {
                state: rows
                    .into_iter()
                    .map(|(skey, value)| runtime::journal::StateRow {
                        task: bl::NAME.into(),
                        skey,
                        value,
                        at: 0,
                    })
                    .collect(),
                tasks: [bl::NAME.to_string()].into(),
                ..Default::default()
            },
        )
        .unwrap();
        let regs = all()
            .filter(|t| t.name.starts_with("batcher."))
            .map(|t| (t.build)(settings))
            .collect();
        runtime::Engine::open(
            journal,
            std::sync::Arc::new(runtime::ports::VirtualClock::new(0)),
            regs,
            1,
        )
        .unwrap()
    }

    #[test_id(tms8bxe)]
    #[test]
    fn a_re_pin_of_a_batcher_key_is_held_while_a_round_is_mid_act_and_taken_once_it_is_not() {
        const KEY: &str = "SPIRA_BATCHER_PAUSE_LIFT_SECS";
        let settings = crate::Settings::from_lookup(&crate::fixture::lookup("7")).unwrap();
        let repin = runtime_host::repin::Repin::new(
            &COMPOSITION,
            settings.clone(),
            std::sync::Arc::new(|keys: &[String]| {
                Ok(keys
                    .iter()
                    .map(|k| (k.clone(), "4242".to_string()))
                    .collect())
            }),
            std::sync::Arc::new(crate::fixture::lookup("7")),
            std::sync::Arc::new(|lookup| crate::Settings::from_lookup(lookup)),
        );
        let before = repin.held(KEY).expect("the batcher pins the key");
        assert_ne!(before, "4242");
        let state = |hold| repin.document()["waits"].as_str().map(|w| w.contains(hold));

        repin.request(KEY).unwrap();
        let mut mid_round = batchers_with(deciders::batcher_local::State::Certifying, &settings);
        repin.apply(&mut mid_round);
        assert_eq!(repin.held(KEY).as_deref(), Some(before.as_str()));
        assert_eq!(
            state("the batcher to finish the round it is driving"),
            Some(true)
        );

        let mut idle = batchers_with(deciders::batcher_local::State::Idle, &settings);
        repin.apply(&mut idle);
        assert_eq!(repin.held(KEY).as_deref(), Some("4242"));
    }

    #[test_id(t7t5qtj)]
    #[test]
    fn the_submission_restart_is_the_schedulers_own_reload_of_that_source_and_of_no_other() {
        use tasks_sentinel::submission_provision::{SUBMISSION_SOURCE, UNIT_RESTART};
        let ask = |source: &str| {
            COMPOSITION.run(
                &Effects::default(),
                "restart/2026-12-09",
                &runtime::EffectSpec::keyed(UNIT_RESTART, "restart/2026-12-09", source, 30_000),
            )
        };
        let reloaded = ask(SUBMISSION_SOURCE).expect("the source reloads");
        assert!(reloaded.contains(SUBMISSION_SOURCE), "{reloaded}");
        assert!(ask("mail.arrived").unwrap_err().contains("refused"));
    }

    #[test_id(tgwmzml)]
    #[test]
    fn a_task_that_names_its_own_module_has_its_row_under_its_crate_and_a_class_for_each_effect() {
        assert!(!ROW_CRATES.is_empty());
        let classed = |effect: &str| {
            GROUP_CLASSES
                .iter()
                .flat_map(|c| c.iter())
                .chain(SHARED_CLASSES)
                .any(|(e, _)| *e == effect)
        };
        for (name, krate) in ROW_CRATES {
            let row = rows_of(krate)
                .find(|t| t.name == *name)
                .unwrap_or_else(|| panic!("{name} has no row under {krate}"));
            for effect in row.effects {
                assert!(classed(effect), "{name}: {effect} has no class");
            }
        }
        assert_eq!(rows_of("no_such_crate").count(), 0);
    }

    #[test_id(t4dfol6)]
    #[test]
    fn a_store_call_has_a_runner_and_the_store_class_and_the_store_rows_declare_it() {
        assert!(SHARED.iter().any(|(e, _)| *e == STORE_CALL));
        assert!(SHARED_CLASSES.contains(&(STORE_CALL, runtime::pools::EffectClass::Store)));
        for name in ["junk-row", "hold-lift", "epic-edges"] {
            let row = all()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("no row {name}"));
            assert!(row.effects.contains(&STORE_CALL), "{name}");
        }
    }

    #[test_id(tpo7wq2)]
    #[test]
    fn the_ops_persona_is_composed_from_its_decider_directory_and_woken_by_what_it_declares() {
        let row = all()
            .find(|t| t.name == "persona.ops")
            .expect("the decider's directory composes the row");
        assert!(ROW_CRATES.iter().all(|(name, _)| *name != "persona.ops"));
        let (_, stream, tick) = (row.boot)();
        assert_eq!(
            (stream, tick.tag.as_str()),
            ("task.persona.ops", "ops.tick")
        );
        assert_eq!(row.topics, ["world/state", "stop/#", "persona/ops/pass"]);
        assert_eq!(row.period.map(|p| p.why), None);
        for effect in [
            "persona.ops.observe",
            "persona.ops.brief",
            "unit.start",
            "unit.stop",
        ] {
            assert!(row.effects.contains(&effect), "{effect}");
        }
    }
}
