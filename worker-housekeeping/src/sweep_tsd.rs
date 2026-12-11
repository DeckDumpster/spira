//! The runners of `sweep.tsd`: every family under `<run>/tsd/` with its oldest row, and the rewrite of
//! one family's file without its old rows.

use std::path::Path;

use deciders::sweep_tsd::{Family, Prune, Snapshot};
pub use deciders::sweep_tsd::{BY_FAMILY_KEY, KEEP_DAYS_KEY, OBSERVE, PRUNE};

/// The runner of [`OBSERVE`]: the families with their oldest row, and the retention bounds from the
/// pinned config.
pub fn observe(run: &Path, default_days: &str, by_family: &str) -> Result<String, String> {
    if run.as_os_str().is_empty() {
        return Err("SPIRA_RUN is empty — refusing".into());
    }
    let default_days: u32 = default_days
        .trim()
        .parse()
        .map_err(|_| format!("{KEEP_DAYS_KEY} must be a whole number, got {default_days:?}"))?;
    let overrides =
        tsd::prune::parse_overrides(by_family).map_err(|e| format!("{BY_FAMILY_KEY}: {e}"))?;
    let families = tsd::prune::families(run)
        .into_iter()
        .map(|(family, bytes)| Family {
            oldest_ts: tsd::prune::oldest_ts(&tsd::family_path(run, &family)).map(|t| t * 1000),
            family,
            bytes,
        })
        .collect();
    serde_json::to_string(&Snapshot {
        families,
        default_days,
        overrides,
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`PRUNE`]: `tsd::prune::prune_file` on one family's file.
pub fn prune(run: &Path, input: &str) -> Result<String, String> {
    if run.as_os_str().is_empty() {
        return Err("SPIRA_RUN is empty — refusing".into());
    }
    let p: Prune = serde_json::from_str(input).map_err(|e| e.to_string())?;
    if !tsd::valid_family(&p.family) {
        return Err(format!("{:?} is not a family name — refusing", p.family));
    }
    let done = tsd::prune::prune_file(&tsd::family_path(run, &p.family), p.cutoff)?;
    Ok(format!(
        "{}: kept {}, dropped {}",
        p.family, done.kept, done.dropped
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test_id(t5048h7)]
    #[test]
    fn the_deciders_retention_is_the_writers_for_every_family_and_default() {
        let overrides: BTreeMap<String, u32> = [("zz".to_string(), 3)].into();
        let families = deciders::sweep_tsd::READER_WINDOW_DAYS
            .iter()
            .map(|(f, _)| *f)
            .chain(tsd::prune::READER_WINDOW_DAYS.iter().map(|(f, _)| *f))
            .chain(["zz", "unlisted"]);
        for family in families {
            for default in [0, 1, 7, 30, 90] {
                assert_eq!(
                    deciders::sweep_tsd::keep_days(family, default, &overrides),
                    tsd::prune::keep_days(family, default, &overrides),
                    "{family} at {default}"
                );
            }
        }
    }

    #[test_id(tjzgeix)]
    #[test]
    fn an_empty_run_directory_refuses_both_runners() {
        for e in [observe(Path::new(""), "7", ""), prune(Path::new(""), "{}")] {
            assert!(e.unwrap_err().contains("SPIRA_RUN"));
        }
    }

    #[test_id(tcclx55)]
    #[test]
    fn an_unreadable_retention_refuses_the_observe_naming_its_key() {
        let run = testkit::TempDir::new("tsd-observe-config");
        let e = observe(run.path(), "soon", "").unwrap_err();
        assert!(e.contains(KEEP_DAYS_KEY), "{e}");
        let e = observe(run.path(), "7", "nonsense").unwrap_err();
        assert!(e.contains(BY_FAMILY_KEY), "{e}");
    }

    #[test_id(tt62ax3)]
    #[test]
    fn a_name_that_is_not_a_family_is_refused_unpruned() {
        let run = testkit::TempDir::new("tsd-prune-name");
        let input = serde_json::to_string(&Prune {
            family: "../x".into(),
            keep_days: 1,
            cutoff: 1,
        })
        .unwrap();
        assert!(prune(run.path(), &input)
            .unwrap_err()
            .contains("not a family"));
    }

    #[test_id(t6rghr3)]
    #[test]
    fn a_family_file_is_rewritten_at_most_once_a_day_and_keeps_nothing_past_its_bound() {
        use decider::{Asked, Decider, Effect, Event, Input, Outcome, Values};
        use deciders::sweep_tsd::{due, Carry, Decide};
        use std::os::unix::fs::MetadataExt;
        const DAY: u64 = 86_400;
        let run = testkit::TempDir::new("sweep-tsd-daily");
        let start = 1_790_000_000u64;
        let path = tsd::family_path(run.path(), "zz");
        for m in 0..33 * 24 * 60u64 {
            let ts = tsd::iso_utc(start - 33 * DAY + m * 60);
            tsd::append_line(&path, &format!("{{\"ts\":\"{ts}\",\"n\":{m}}}")).unwrap();
        }
        let config = Decide::configure(&Values::of([
            (deciders::sweep_tsd::CALENDAR_KEY, "*-*-* 04:20:00"),
            (KEEP_DAYS_KEY, "30"),
            (BY_FAMILY_KEY, ""),
        ]))
        .unwrap();
        let snapshot = |run: &Path| -> Snapshot {
            serde_json::from_str(&observe(run, "30", "").unwrap()).unwrap()
        };
        let (mut now_ms, end_ms) = (start * 1000, (start + 2 * DAY) * 1000);
        let mut rewrites: Vec<u64> = vec![];
        loop {
            let snap = snapshot(run.path());
            let event = Event::Answered {
                asked: Asked { name: OBSERVE.into(), input: String::new() },
                outcome: Outcome::Succeeded(serde_json::to_string(&snap).unwrap()),
            };
            let carried = Carry::default();
            let d = Decide.decide(&Input {
                event: &event,
                now_ms,
                facts: Ok(&decider::Facts::default()),
                delivered: &[],
                carried: &carried,
                config: &config,
            });
            for e in d.effects {
                let Effect::Request(r) = e else { panic!("{e:?}") };
                let before = std::fs::metadata(&path).unwrap().ino();
                prune(run.path(), &r.input).unwrap();
                if std::fs::metadata(&path).unwrap().ino() != before {
                    rewrites.push(now_ms);
                }
                let oldest = snapshot(run.path()).families[0].oldest_ts.unwrap() / 1000;
                assert!(oldest >= now_ms / 1000 - 30 * DAY);
            }
            match due(&snapshot(run.path()), now_ms) {
                Some(at) if at < end_ms => now_ms = at,
                _ => break,
            }
        }
        assert!(!rewrites.is_empty() && rewrites.len() <= 2, "{rewrites:?}");
        for w in rewrites.windows(2) {
            assert!(w[1] - w[0] >= DAY * 1000, "{rewrites:?}");
        }
    }
}
