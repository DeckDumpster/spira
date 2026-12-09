//! A decider's row is composed from its directory alone: the build reads the fixture directory
//! under `tests/fixtures/deciders` as it reads `deciders/`, and the row it generates is the one
//! these tests build and run.

include!(concat!(env!("OUT_DIR"), "/fixture_deciders.rs"));

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use runtime::taskrig::TaskRig;
    use task_kernel::Reads;

    use super::DeciderRows;

    struct Pins(BTreeMap<String, String>);

    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("")
        }
        fn repo_map(&self) -> &Path {
            Path::new("")
        }
        fn wiki(&self) -> &Path {
            Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    fn pins(word: &str) -> Pins {
        Pins(
            [
                ("FIXTURE_ECHO_WORD".to_string(), word.to_string()),
                ("FIXTURE_ECHO_SECS".to_string(), "7".to_string()),
            ]
            .into(),
        )
    }

    fn row() -> &'static task_kernel::Task<Pins, ()> {
        let [row] = DeciderRows::<Pins, ()>::TASKS else {
            panic!("the fixture directory holds exactly one decider");
        };
        row
    }

    #[test_id(t7e65oe)]
    #[test]
    fn a_row_composed_from_a_directory_carries_exactly_what_its_declaration_names() {
        let row = row();
        assert_eq!(row.name, "fixture-echo");
        assert_eq!(
            row.reads,
            Reads::Looks {
                wakes: &["fixture/"],
                looks: &["fixture-look/"]
            }
        );
        assert_eq!(row.effects, ["fixture.say"]);
        assert_eq!(row.keys, [&["FIXTURE_ECHO_WORD", "FIXTURE_ECHO_SECS"][..]]);
        assert_eq!((row.cadence_ms)(&pins("w")), 7_000);
        assert!(row.runners.is_empty());
        assert_eq!((row.files)(&pins("w")), Vec::<PathBuf>::new());
    }

    #[test_id(t7rbold)]
    #[test]
    fn the_turn_of_a_composed_row_receives_the_value_of_the_config_key_it_declared() {
        for word in ["gold", "silver"] {
            let row = row();
            let (_, stream, tick) = (row.boot)();
            let mut rig = TaskRig::new(1, (row.build)(&pins(word)))
                .expect("the row boots")
                .double("fixture.say", |_| Ok(String::new()));
            rig.tick(stream, tick).expect("the tick runs");
            let said: Vec<String> = rig
                .requested()
                .iter()
                .filter(|q| q.name == "fixture.say")
                .map(|q| q.input.clone())
                .collect();
            assert_eq!(said, [word]);
        }
    }

    #[test_id(trkw42j)]
    #[test]
    fn a_config_key_the_settings_lack_stops_the_row_from_building_naming_the_task_and_the_key() {
        let caught = std::panic::catch_unwind(|| (row().build)(&Pins([("FIXTURE_ECHO_SECS".to_string(), "7".to_string())].into())));
        let why = *caught.err().expect("it refuses").downcast::<String>().unwrap();
        assert!(why.contains("fixture-echo") && why.contains("FIXTURE_ECHO_WORD"), "{why}");
    }
}
