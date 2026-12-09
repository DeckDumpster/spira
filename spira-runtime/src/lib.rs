//! The wiring crate: it composes the task groups, binds what each needs of its host to the
//! host's machinery (`runtime_host`), and holds the service's `main`. No task logic lives here.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod compose;
pub mod effects;
#[cfg(test)]
mod fixture;
pub mod groups;
pub mod hosts;
pub mod settings;

pub use effects::{Effects, Runner};
pub use settings::Settings;

use groups::COMPOSITION;

/// Every task of the composed groups, in boot order, in the mode `SPIRA_TASK_MODES` gives it.
pub fn registrations(s: &Settings) -> Vec<runtime::Registration> {
    COMPOSITION.registrations(s)
}

/// What a start gives an engine under its sweep, for a driver with no sources to give it.
pub fn start_causes(engine: &mut runtime::Engine, s: &Settings, rev: u64) {
    COMPOSITION.start_causes(engine, s, rev)
}

/// The `unit.ran` source over the simulator's units, routed to the streams of the composed tasks.
pub fn scripted_unit_ran(
    units: std::sync::Arc<runtime::units::ScriptedUnits>,
    clock: std::sync::Arc<dyn runtime::ports::Clock>,
) -> runtime::sources::UnitRanSource {
    runtime_host::sources::units::scripted(
        COMPOSITION.unit_ran,
        units,
        clock,
        std::sync::Arc::new(|task| COMPOSITION.stream_of(task)),
    )
}

#[cfg(test)]
mod tests {
    use crate::fixture::lookup;
    use crate::Settings;

    fn shipped_default() -> String {
        let home = spira_config::resolve::locate_home_for_process().expect("this tree's home");
        let text = std::fs::read_to_string(home.join("conf.d").join(runtime_host::modes::KEY))
            .expect("the shipped key");
        let (_, after) = text.split_once(":=\n").expect("the shipped default opens");
        let (table, _) = after
            .split_once("\n}\"")
            .expect("the shipped default closes");
        table.to_string()
    }

    #[test_id(tfb9h6k)]
    #[test]
    fn the_composed_groups_register_exactly_the_tasks_the_shipped_modes_table_names() {
        let shipped = shipped_default();
        let base = lookup("7");
        let settings = Settings::from_lookup(&|k| {
            if k == runtime_host::modes::KEY {
                Ok(shipped.clone())
            } else {
                base(k)
            }
        })
        .expect("the shipped table names every task the groups register and no other");
        let mut registered: Vec<String> = crate::registrations(&settings)
            .into_iter()
            .map(|r| r.name)
            .collect();
        registered.sort();
        let named: Vec<String> = runtime_host::modes::parse(&shipped)
            .expect("the shipped table parses")
            .into_keys()
            .collect();
        assert_eq!(registered, named);
    }

    #[test_id(tdu3f1n)]
    #[test]
    fn a_group_left_out_of_the_composition_leaves_the_shipped_table_naming_a_task_no_group_registers(
    ) {
        let base = lookup("7");
        let settings = Settings::from_lookup(&base).expect("the fixture's own table loads");
        let kept = &crate::groups::GROUPS[1..];
        let regs: Vec<_> = kept
            .iter()
            .flat_map(|g| g.iter())
            .map(|t| crate::groups::COMPOSITION.registration(t, &settings))
            .collect();
        let table =
            runtime_host::modes::parse(&shipped_default()).expect("the shipped table parses");
        let Err(err) = runtime_host::modes::apply(regs, &table) else {
            panic!("a group is missing, and the table still applied");
        };
        assert!(err.contains("which no task registers"), "{err}");
    }
}
