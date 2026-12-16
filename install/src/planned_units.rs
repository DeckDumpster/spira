use crate::unit_drift::UnitDrift;
use crate::units_cli::Mode;
use release::deploy::{Expected, Kind, Record};

/// What a mode prints and exits with.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub lines: Vec<String>,
    pub exit: u8,
}

/// `Ok(None)` when the host names no adapter, so the built-in manifest answers. With an adapter
/// named the plan answers, or `Err` says why it cannot: the built-in manifest never stands in.
/// `drift` is the drift check for the plan; `--diff` prints what it finds.
pub fn answer(
    mode: Mode,
    expected: Result<Expected, String>,
    drift: &dyn Fn(&Record) -> UnitDrift,
) -> Result<Option<Answer>, String> {
    let record = match expected? {
        Expected::Builtin => return Ok(None),
        Expected::Planned(record) => record,
    };
    let lines = |text: &str| text.lines().map(str::to_string).collect();
    Ok(Some(match mode {
        Mode::ListEnable => Answer {
            lines: record.enabled_units(),
            exit: 0,
        },
        Mode::ListManifest | Mode::ListManifestUnion => Answer {
            lines: manifest_lines(&record),
            exit: 0,
        },
        Mode::Diff => match drift(&record) {
            UnitDrift::Clean => Answer {
                lines: Vec::new(),
                exit: 0,
            },
            UnitDrift::Drift(text) => Answer {
                lines: lines(&text),
                exit: 1,
            },
            UnitDrift::Unreadable => {
                return Err("the unit directory or the recorded plan could not be read".into())
            }
        },
        other => return Err(format!("{other:?} is not answered from a plan")),
    }))
}

/// `unit <installed-name>` per planned unit, `environment <path>` per planned environment file and `drop-in <path>` per planned drop-in.
pub fn manifest_lines(record: &Record) -> Vec<String> {
    record
        .files
        .iter()
        .map(|f| match f.kind {
            Kind::Unit => format!("unit {}", f.name()),
            Kind::Environment => format!("environment {}", f.path.display()),
            Kind::DropIn => format!("drop-in {}", f.path.display()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit_drift::{plan_drift_with, units_drift_for, UnitDrift};
    use release::deploy::{self, Entry, Plan};
    use std::path::PathBuf;

    const SECRET: &str = "TOKEN=hunter2-never-printed";
    const UNIT: &str = "[Service]\nExecStart=/bin/true\n";

    /// A host an activation of a synthetic adapter's plan has finished: its units share no name
    /// with the built-in ones, and its record is written by the activation's own writer.
    struct Host {
        dir: testkit::TempDir,
        adapter: PathBuf,
        units: PathBuf,
        state: PathBuf,
    }

    impl Host {
        fn activated() -> Host {
            let dir = testkit::TempDir::new("planned-units");
            let (units, state) = (dir.join("units"), dir.join("run/release"));
            std::fs::create_dir_all(&units).unwrap();
            std::fs::create_dir_all(&state).unwrap();
            let adapter = dir.join("adapter");
            testkit::write_exe(&adapter, "#!/bin/sh\nexit 1\n");
            let entry = |path: PathBuf, kind, content: &str, mode, enabled| Entry {
                path,
                kind,
                content: content.into(),
                mode,
                enabled,
            };
            let plan = Plan {
                entries: vec![
                    entry(
                        units.join("shop-web.service"),
                        deploy::Kind::Unit,
                        UNIT,
                        0o644,
                        true,
                    ),
                    entry(
                        units.join("shop-sweep.timer"),
                        deploy::Kind::Unit,
                        UNIT,
                        0o644,
                        false,
                    ),
                    entry(
                        dir.join("etc/web.env"),
                        deploy::Kind::Environment,
                        SECRET,
                        0o600,
                        false,
                    ),
                ],
            };
            std::fs::create_dir_all(dir.join("etc")).unwrap();
            for e in &plan.entries {
                deploy::write_file(&e.path, e.content.as_bytes(), e.mode).unwrap();
            }
            deploy::Record::of_plan(&plan).save(&state).unwrap();
            Host {
                dir,
                adapter,
                units,
                state,
            }
        }

        fn expected(&self) -> Result<Expected, String> {
            deploy::expected(&self.adapter.display().to_string(), &self.state)
        }

        fn record(&self) -> Record {
            match self.expected().unwrap() {
                Expected::Planned(r) => r,
                Expected::Builtin => panic!("an adapter is named"),
            }
        }

        fn answer(&self, mode: Mode) -> Result<Option<Answer>, String> {
            answer(mode, self.expected(), &|r| {
                plan_drift_with(&self.units, r, "", "", &|_| false)
            })
        }

        fn drift(&self) -> UnitDrift {
            plan_drift_with(&self.units, &self.record(), "", "", &|_| false)
        }
    }

    #[test_id(t8l1ed0)]
    #[test]
    fn after_an_activation_the_drift_check_is_clean_and_the_enable_list_is_the_plans_enabled_units()
    {
        let h = Host::activated();

        assert_eq!(h.drift(), UnitDrift::Clean);
        let enabled = h.answer(Mode::ListEnable).unwrap().unwrap();
        assert_eq!(enabled.lines, ["shop-web.service"]);
        let diff = h.answer(Mode::Diff).unwrap().unwrap();
        assert_eq!((diff.lines, diff.exit), (vec![], 0));
    }

    #[test_id(t6sq8md)]
    #[test]
    fn a_deleted_unit_an_edited_unit_an_edited_environment_file_and_an_unplanned_unit_are_each_drift_by_path(
    ) {
        let h = Host::activated();
        assert_eq!(h.drift(), UnitDrift::Clean, "positive control: clean first");
        let env = h.dir.join("etc/web.env");
        std::fs::remove_file(h.units.join("shop-sweep.timer")).unwrap();
        std::fs::write(
            h.units.join("shop-web.service"),
            "[Service]\nExecStart=/bin/false\n",
        )
        .unwrap();
        std::fs::write(&env, "TOKEN=hunter2-changed-by-hand").unwrap();
        std::fs::write(h.units.join("spira-stray-prod.service"), UNIT).unwrap();

        let UnitDrift::Drift(drift) = h.drift() else {
            panic!("expected drift")
        };
        let diff = h.answer(Mode::Diff).unwrap().unwrap();

        for said in [drift, diff.lines.join("\n")] {
            for path in [
                h.units.join("shop-sweep.timer"),
                h.units.join("shop-web.service"),
                env.clone(),
                h.units.join("spira-stray-prod.service"),
            ] {
                let line = said.lines().find(|l| l.contains(&*path.to_string_lossy()));
                assert!(line.is_some(), "{} not named in {said}", path.display());
            }
            assert!(
                !said.contains("hunter2") && !said.contains("TOKEN"),
                "{said}"
            );
        }
        assert_eq!(diff.exit, 1);
        let record = std::fs::read_to_string(h.state.join("deployed")).unwrap();
        assert!(
            !record.contains("hunter2") && !record.contains("TOKEN"),
            "{record}"
        );
    }

    #[test_id(tk051rv)]
    #[test]
    fn an_environment_file_whose_mode_was_widened_is_drift() {
        let h = Host::activated();
        let env = h.dir.join("etc/web.env");
        std::fs::set_permissions(&env, std::os::unix::fs::PermissionsExt::from_mode(0o644))
            .unwrap();

        let UnitDrift::Drift(drift) = h.drift() else {
            panic!("expected drift")
        };

        assert!(drift.contains(&*env.to_string_lossy()), "{drift}");
    }

    #[test_id(t67bt70)]
    #[test]
    fn the_removal_list_has_every_planned_unit_and_environment_file() {
        let h = Host::activated();
        let env = h.dir.join("etc/web.env");

        for mode in [Mode::ListManifest, Mode::ListManifestUnion] {
            let said = h.answer(mode).unwrap().unwrap();
            assert_eq!(
                said.lines,
                [
                    "unit shop-web.service".to_string(),
                    "unit shop-sweep.timer".to_string(),
                    format!("environment {}", env.display()),
                ]
            );
        }
    }

    #[test_id(t887pab)]
    #[test]
    fn with_an_adapter_named_and_no_readable_record_each_reader_says_so_naming_the_record() {
        let h = Host::activated();
        let record = h.state.join("deployed");
        let good = std::fs::read_to_string(&record).unwrap();
        let broken = [
            ("missing", None),
            ("empty", Some("")),
            ("unreadable", Some("unit nope\n")),
        ];
        for (what, content) in broken {
            match content {
                None => std::fs::remove_file(&record).unwrap(),
                Some(text) => std::fs::write(&record, text).unwrap(),
            }
            for mode in [
                Mode::ListManifest,
                Mode::ListManifestUnion,
                Mode::ListEnable,
                Mode::Diff,
            ] {
                let e = h.answer(mode).unwrap_err();
                assert!(
                    e.contains(&*record.to_string_lossy()),
                    "{what} {mode:?}: {e}"
                );
            }
            let (drift, why) = units_drift_for(&h.units, h.expected());
            assert_eq!(drift, UnitDrift::Unreadable, "{what}");
            assert!(why.unwrap().contains(&*record.to_string_lossy()), "{what}");
            std::fs::write(&record, &good).unwrap();
        }
    }

    #[test_id(tjqc9k4)]
    #[test]
    fn with_no_adapter_named_nothing_is_answered_from_a_plan() {
        let h = Host::activated();
        let none = deploy::expected("", &h.state);

        assert_eq!(none, Ok(Expected::Builtin));
        assert_eq!(
            answer(Mode::ListEnable, none, &|_| UnitDrift::Clean),
            Ok(None)
        );
    }

    #[test_id(tmhuzq6)]
    #[test]
    fn diff_says_what_the_drift_check_says_including_a_declared_local_unit() {
        let h = Host::activated();
        let local = "[[unit]]\npath = \"spira-local-prod.service\"\npermanent = true\n";
        std::fs::write(h.units.join("spira-local-prod.service"), UNIT).unwrap();
        let with = |local: &str| {
            answer(Mode::Diff, h.expected(), &|r| {
                plan_drift_with(&h.units, r, local, "", &|_| false)
            })
            .unwrap()
            .unwrap()
        };

        let undeclared = with("");
        let declared = with(local);

        assert_eq!(undeclared.exit, 1, "positive control: undeclared is drift");
        assert!(undeclared
            .lines
            .iter()
            .any(|l| l.contains("spira-local-prod.service")));
        assert_eq!(
            declared,
            Answer {
                lines: vec![],
                exit: 0
            }
        );
    }

    #[test_id(tdwvn7b)]
    #[test]
    fn a_mode_that_is_not_answered_from_a_plan_is_refused_not_given_the_manifest() {
        let h = Host::activated();

        for mode in [
            Mode::Drift,
            Mode::ListOptional,
            Mode::Render,
            Mode::ListUnion,
        ] {
            assert!(h.answer(mode).is_err(), "{mode:?}");
        }
    }

    #[test_id(t6wvnfy)]
    #[test]
    fn the_production_drift_check_judges_the_plan_when_an_adapter_is_named() {
        let _env = testkit::env(&[("SPIRA_TOML", None)]);
        let h = Host::activated();
        assert_eq!(
            units_drift_for(&h.units, h.expected()),
            (UnitDrift::Clean, None)
        );

        std::fs::write(
            h.units.join("shop-web.service"),
            "[Service]\nExecStart=/bin/false\n",
        )
        .unwrap();

        let (drift, why) = units_drift_for(&h.units, h.expected());
        let UnitDrift::Drift(text) = drift else {
            panic!("expected drift")
        };
        assert!(text.contains("shop-web.service"), "{text}");
        assert_eq!(why, None);
    }
}
