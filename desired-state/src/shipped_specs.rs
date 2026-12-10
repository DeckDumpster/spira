//! The section kinds' shipped specs, composed from `examples/` as `spira apply` composes them.

mod alarms {
    use serde_json::json;

    use crate::sections::alarms::*;

    #[test_id(tbiseez)]
    #[test]
    fn the_shipped_alarms_spec_seeds_zero_undelivered_under_its_statute() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/alarms.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let a = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("an Alarms spec is seeded");
        assert_eq!(a["metadata"]["name"], SECTION);
        assert_eq!(
            a["spec"][UNDELIVERED_OPEN],
            json!({ "value": 0, "statute": "law-answers-need-a-delivery-path" })
        );
        assert!(
            (KIND.check_spec)(&json!({ "undelivered": { "value": 0.0, "statute": "x" } })).is_err()
        );
        assert!(
            !KIND.condition(RECONCILER_PASS_STALE).unwrap().page_on_raise,
            "the dead-man condition is declared for decoding only"
        );
        assert!(!KIND.condition(UNDELIVERED).unwrap().page_on_raise);
    }
}

mod dwarf_fleet {
    use serde_json::json;

    use crate::sections::dwarf_fleet::*;

    #[test_id(t76ba16)]
    #[test]
    fn the_shipped_spec_seeds_the_utilisation_target_under_its_statute() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/dwarf-fleet.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let s = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a DwarfFleet spec is seeded");
        assert_eq!(s["metadata"]["name"], SECTION);
        assert_eq!(
            s["spec"][UTILISATION_SPEC],
            json!({ "value": 0.85, "statute": "law-a-concurrency-ceiling-names-its-measurement" })
        );
        assert!(
            (KIND.check_spec)(&json!({ "utilisation": { "value": 0.85, "statute": "x" } }))
                .is_err()
        );
        let target = s["spec"][UTILISATION_SPEC]["value"].as_f64().unwrap();
        assert!(
            DISTANCE.contains(&target.to_string()),
            "the distance literal {DISTANCE:?} follows the spec's {target}"
        );
    }
}

mod gate {
    use serde_json::json;

    use crate::sections::gate::*;

    #[test_id(t52hd58)]
    #[test]
    fn the_shipped_spec_seeds_the_target_and_the_distance_follows_it() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/gate.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let s = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a Gate spec is seeded");
        assert_eq!(s["metadata"]["name"], SECTION);
        let target = s["spec"][NO_VERDICT_SHARE_SPEC]["value"].as_f64().unwrap();
        assert_eq!(target, 0.05);
        assert!(
            DISTANCE.contains(&target.to_string()),
            "the distance literal {DISTANCE:?} follows the spec's {target}"
        );
        assert!((KIND.check_spec)(&json!({ "share": { "value": 0.05, "statute": "x" } })).is_err());
    }
}

mod host {
    use serde_json::json;

    use crate::sections::host::*;

    #[test_id(to0h4w4)]
    #[test]
    fn the_shipped_spec_seeds_the_three_targets_and_the_distance_follows_them() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/host.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let s = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a Host spec is seeded");
        assert_eq!(s["metadata"]["name"], SECTION);
        for (key, want) in [
            (SCRATCH_SPEC, 0.30),
            (WORKTREES_SPEC, 0.20),
            (IO_SPEC, 40.0),
        ] {
            let target = s["spec"][key]["value"].as_f64().unwrap();
            assert_eq!(target, want);
            assert!(
                DISTANCE.contains(&target.to_string()),
                "the distance literal {DISTANCE:?} follows the spec's {target}"
            );
        }
        assert!(
            (KIND.check_spec)(&json!({ "scratch_free": { "value": 0.3, "statute": "x" } }))
                .is_err()
        );
    }
}

mod lifecycle {
    use serde_json::json;

    use crate::sections::lifecycle::*;

    #[test_id(t6ocu5c)]
    #[test]
    fn the_shipped_lifecycle_spec_seeds_the_floor_and_the_dwell_target() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/lifecycle.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let lc = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a Lifecycle spec is seeded");
        assert_eq!(lc["metadata"]["name"], SECTION);
        assert_eq!(
            lc["spec"]["goodput_rate_floor"],
            json!({ "value": 150, "statute": "law-throughput-floor" })
        );
        assert_eq!(lc["spec"]["certified_dwell_p95_secs"]["value"], 1800);
    }
}

mod supply {
    use serde_json::json;

    use crate::sections::supply::*;

    #[test_id(tgx7ktz)]
    #[test]
    fn the_shipped_spec_seeds_the_target_and_the_distance_follows_it() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/supply.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let s = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a Supply spec is seeded");
        assert_eq!(s["metadata"]["name"], SECTION);
        let target = s["spec"][LANDABLE_SPEC]["value"].as_f64().unwrap();
        assert_eq!(target, TARGET_PER_DAY);
        assert!(
            DISTANCE.contains(&target.to_string()[..3]),
            "the distance literal {DISTANCE:?} follows the spec's {target}"
        );
        assert!((KIND.check_spec)(
            &json!({ "landable_per_day": { "value": 1.0, "statute": "x" } })
        )
        .is_err());
    }
}

mod vm_pool {
    use serde_json::json;

    use crate::sections::vm_pool::*;

    #[test_id(tdh01xd)]
    #[test]
    fn the_shipped_spec_seeds_both_targets_and_the_distance_follows_them() {
        let fragment =
            crate::producer::parse_fragment(include_str!("../examples/vm-pool.toml")).unwrap();
        let composite = crate::compose::compose(&[fragment]).unwrap();
        let specs = crate::compose::section_specs(&composite);
        let s = specs
            .iter()
            .find(|s| s["kind"] == NAME)
            .expect("a VmPool spec is seeded");
        assert_eq!(s["metadata"]["name"], SECTION);
        for key in [INFRA_INCOMPLETE_SPEC, OVER_CAP_SPEC] {
            let target = s["spec"][key]["value"].as_f64().unwrap();
            assert_eq!(target, 0.05);
            assert!(
                DISTANCE.contains(&target.to_string()),
                "the distance literal {DISTANCE:?} follows the spec's {target}"
            );
        }
        assert!(
            (KIND.check_spec)(&json!({ "infra_share": { "value": 0.05, "statute": "x" } }))
                .is_err()
        );
    }
}
