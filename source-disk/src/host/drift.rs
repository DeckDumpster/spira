//! `drift.read`, for `drift-check`: the unit drift probe's verdict, and the series the
//! `spira-unit-drift` rule reads.

use std::collections::BTreeSet;

use deciders::drift_check::{Probed, Seen};
use install::unit_drift::UnitDrift;
use spira_otel::metrics::{MetricsSink, Point};

use crate::sentinel::Env;

pub const FACT: &str = "drift.read";

const SERIES: &str = "spira_unit_drift_files";

/// The verbs a drift report starts a line with, and the `kind` label each is counted under.
const KINDS: [(&str, &str); 4] = [
    ("UNSHIPPED ", "unshipped"),
    ("RETIRE-NOW ", "retire-now"),
    ("MISSING ", "missing"),
    ("DIFFERS ", "differs"),
];

/// Distinct files the report starts with `verb`, a drop-in named with its `.d` directory: a count
/// of things, not of lines.
fn files(report: &str, verb: &str) -> usize {
    report
        .lines()
        .filter_map(|l| l.strip_prefix(verb))
        .map(|l| l.split_once(" (").map_or(l, |(path, _)| path))
        .collect::<BTreeSet<_>>()
        .len()
}

/// A process that is not the release in force gives no unit verdict; one whose own release
/// cannot be placed (not run from a release tree) judges as it always has.
pub fn units_verdict(
    own: Option<&str>,
    in_force: Option<&str>,
    judge: impl FnOnce() -> UnitDrift,
) -> Probed {
    match (own, in_force) {
        (_, None) => Probed::Unreadable,
        (Some(own), Some(force)) if own != force => Probed::Outgoing,
        _ => match judge() {
            UnitDrift::Clean => Probed::Clean,
            UnitDrift::Drift(t) => Probed::Drift(t),
            UnitDrift::Unreadable => Probed::Unreadable,
        },
    }
}

/// The verdict on the unit files, each kind's count pushed whenever there is one.
fn units_read(
    sink: &MetricsSink,
    own: Option<&str>,
    in_force: Option<&str>,
    judge: impl FnOnce() -> UnitDrift,
) -> Probed {
    let probed = units_verdict(own, in_force, judge);
    let report = match &probed {
        Probed::Clean => Some(""),
        Probed::Drift(report) => Some(report.as_str()),
        _ => None,
    };
    if let Some(report) = report {
        for (verb, kind) in KINDS {
            sink.push(
                &[Point::Gauge {
                    name: SERIES,
                    value: files(report, verb) as f64,
                }],
                &[("kind", kind)],
            );
        }
    }
    probed
}

fn units(sink: &MetricsSink) -> Probed {
    use install::unit_drift::{default_unit_dir, units_drift};
    use release::config::{process_env, Config, Flags};
    let Ok(cfg) = Config::resolve(&Flags::default(), &process_env()) else {
        return Probed::Unreadable;
    };
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| release::activate::release_of_exe(&cfg, &exe));
    units_read(
        sink,
        own.as_deref(),
        release::activate::current(&cfg).as_deref(),
        || units_drift(&default_unit_dir()),
    )
}

pub fn read(env: &Env) -> Result<String, String> {
    read_with(env, units)
}

fn read_with(env: &Env, units: impl FnOnce(&MetricsSink) -> Probed) -> Result<String, String> {
    let sink = spira_otel::metrics::sink_for(
        (env.cfg)("SPIRA_METRICS_ENDPOINT").ok().as_deref(),
        crate::NAME,
    );
    super::said(
        FACT,
        &Seen {
            units: units(&sink),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    #[test_id(tw5k1zc)]
    #[test]
    fn only_the_release_in_force_gives_a_unit_verdict_and_an_unreadable_current_is_unreadable() {
        let drift = || UnitDrift::Drift("UNSHIPPED u/x.service (y)\n".into());
        let never = || -> UnitDrift { panic!("an outgoing process judges nothing") };
        assert_eq!(units_verdict(Some("a"), Some("b"), never), Probed::Outgoing);
        assert_eq!(
            units_verdict(Some("b"), Some("b"), drift),
            Probed::Drift("UNSHIPPED u/x.service (y)\n".into())
        );
        assert_eq!(
            units_verdict(None, Some("b"), || UnitDrift::Clean),
            Probed::Clean
        );
        assert_eq!(units_verdict(Some("a"), None, never), Probed::Unreadable);
    }

    #[test_id(tz8m4rj)]
    #[test]
    fn an_activation_that_adds_a_unit_pages_nothing_from_either_side_and_a_stray_unit_still_pages()
    {
        use install::unit_drift::units_drift_with;
        let dir = testkit::TempDir::new("drift-activation");
        let (outgoing_ships, incoming_ships) = (["old.service"], ["old.service", "new.service"]);
        let ships = |names: &[&str]| Ok(names.iter().map(|n| n.to_string()).collect());
        let judge = |ships_now: &[&str], own: &str, in_force: &str| {
            units_verdict(Some(own), Some(in_force), || {
                units_drift_with(dir.path(), ships(ships_now), "", "", &|_| false)
            })
        };
        std::fs::write(dir.path().join("old.service"), "").unwrap();
        std::fs::write(dir.path().join("new.service"), "").unwrap();
        for _point in ["installed", "flipped before the restart"] {
            assert_eq!(judge(&outgoing_ships, "a", "b"), Probed::Outgoing);
        }
        assert_eq!(judge(&incoming_ships, "b", "b"), Probed::Clean);
        std::fs::write(dir.path().join("stray.service"), "").unwrap();
        let Probed::Drift(text) = judge(&incoming_ships, "b", "b") else {
            panic!("a unit no release ships must still be drift")
        };
        assert!(text.contains("stray.service"), "{text}");
        assert!(!text.contains("new.service"), "{text}");
        assert_eq!(judge(&outgoing_ships, "a", "b"), Probed::Outgoing);
    }

    /// The series a whole read over `dir` pushes to the endpoint its configuration names.
    fn pushed(
        own: &str,
        shipped: Result<&[&str], &str>,
        dir: &Path,
    ) -> Vec<spira_otel::metrics::fixture::Sample> {
        use install::unit_drift::units_drift_with;
        let shipped = shipped
            .map(|names| names.iter().map(|n| n.to_string()).collect())
            .map_err(String::from);
        let local = "[[unit]]\npath = \"mine.service\"\npermanent = true\n\
                     [[unit]]\npath = \"over.service\"\nbead = \"gone\"\n";
        let capture = spira_otel::metrics::fixture::Capture::start();
        let cfg = |key: &str| {
            Ok(match key {
                "SPIRA_METRICS_ENDPOINT" => capture.addr.clone(),
                _ => String::new(),
            })
        };
        let env = Env {
            cfg: &cfg,
            getenv: &|_| None,
            repos: &crate::Real,
            git: &crate::Real,
        };
        read_with(&env, |sink| {
            units_read(sink, Some(own), Some("b"), || {
                units_drift_with(dir, shipped, local, "", &|_| true)
            })
        })
        .unwrap();
        // Each push is answered once recorded, so the control's arrival ends the read's too.
        MetricsSink::new(Some(&capture.addr), "t", std::time::Duration::from_secs(5)).push(
            &[Point::Gauge {
                name: "control",
                value: 1.0,
            }],
            &[],
        );
        let samples = capture.samples(1);
        assert!(samples.iter().any(|s| s.name == "control"), "{samples:?}");
        samples.into_iter().filter(|s| s.name == SERIES).collect()
    }

    fn fixture_units(files: &[&str]) -> testkit::TempDir {
        let dir = testkit::TempDir::new("drift-count");
        for f in files {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        dir
    }

    #[test_id(tx4jfuv)]
    #[test]
    fn a_completed_read_pushes_the_number_of_unit_files_of_each_kind() {
        let count = |files: &[&str]| -> BTreeMap<String, f64> {
            let dir = fixture_units(files);
            let got = pushed("b", Ok(&["a.service"]), dir.path());
            assert_eq!(got.len(), 4, "{got:?}");
            got.iter()
                .map(|s| (s.labels["kind"].clone(), s.value))
                .collect()
        };
        let files_on_disk = [
            "a.service",
            "stray.service",
            "stray.timer",
            "mine.service",
            "over.service",
        ];
        assert_eq!(count(&files_on_disk)["unshipped"], 2.0);
        assert!(count(&["a.service"]).values().all(|v| *v == 0.0));
    }

    #[test_id(tspbrwu)]
    #[test]
    fn every_verb_of_a_report_is_counted_under_its_own_kind_once_a_file() {
        let report = "MISSING /u/a.timer (planned)\nDIFFERS /u/b.service (changed)\nDIFFERS /u/c.service (changed)\nRETIRE-NOW /u/x.service.d/o.conf (landed)\nUNSHIPPED /u/d (x)\nUNSHIPPED /u/d (y)\ndrift: to accept a file\n";
        let counted: Vec<_> = KINDS
            .iter()
            .map(|(verb, kind)| (*kind, files(report, verb)))
            .collect();
        assert_eq!(
            counted,
            [
                ("unshipped", 1),
                ("retire-now", 1),
                ("missing", 1),
                ("differs", 2)
            ]
        );
    }

    #[test_id(tntbsfj)]
    #[test]
    fn a_read_with_no_unit_verdict_pushes_no_count() {
        let dir = fixture_units(&["stray.service"]);
        for (own, shipped) in [("b", Err("no manifest")), ("a", Ok(&["a.service"][..]))] {
            assert_eq!(pushed(own, shipped, dir.path()), [], "{own} {shipped:?}");
        }
    }
}
