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
}
