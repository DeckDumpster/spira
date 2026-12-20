//! `cr-cadence`'s effects: the review records and the epoch the next scheduled review is due, and
//! staging that review and republishing open ones with `cr`.

use deciders::cr_cadence;
use task_kernel::world::World;

/// The epoch of `hour`:00 in zone `tz`, `days_after` local days after the local day of epoch `at`.
/// An hour the zone skips that day is read as the hour after it, and one it repeats as the earlier.
pub fn cr_open_epoch(tz: &str, hour: u32, at: u64, days_after: u32) -> Result<u64, String> {
    let zone = jiff::tz::db()
        .get(tz)
        .map_err(|e| format!("SPIRA_CR_TZ={tz:?}: {e}"))?;
    let out_of_range = |e: jiff::Error| format!("SPIRA_CR_TZ={tz:?}, epoch {at}: {e}");
    let due = jiff::Timestamp::from_second(i64::try_from(at).unwrap_or(i64::MAX))
        .map_err(out_of_range)?
        .to_zoned(zone.clone())
        .date()
        .checked_add(jiff::Span::new().days(days_after))
        .map_err(out_of_range)?
        .at(hour as i8, 0, 0, 0)
        .to_zoned(zone)
        .map_err(out_of_range)?;
    u64::try_from(due.timestamp().as_second())
        .map_err(|_| format!("SPIRA_CR_TZ={tz:?}: {due} is before the epoch"))
}

/// The review records as the decider reads them, with the blocker as `cr` names it.
fn observed(records: &[cr::record::Review], due_at: u64) -> cr_cadence::Snapshot {
    use cr::record::{Kind, State};
    let state = |s: State| match s {
        State::Staged => cr_cadence::State::Staged,
        State::Open => cr_cadence::State::Open,
        State::Published => cr_cadence::State::Published,
        State::Closed => cr_cadence::State::Closed,
    };
    cr_cadence::Snapshot {
        reviews: records
            .iter()
            .map(|r| cr_cadence::ReviewObs {
                number: r.number,
                kind: match r.kind {
                    Kind::Scheduled => cr_cadence::Kind::Scheduled,
                    Kind::OnDemand => cr_cadence::Kind::OnDemand,
                },
                state: state(r.state),
                staged_at: r.staged_at,
                closed_at: r.closed_at,
            })
            .collect(),
        due_at,
        blocker: cr::record::scheduled_blocker(records).map(|(n, s)| (n, state(s))),
    }
}

/// Every review and the epoch the next scheduled one is due, counted from `now_ms` when the carry
/// has no anchor. An unset, unknown or malformed zone or hour is an `Err` naming its key.
pub fn snapshot(world: &World, input: &str, now_ms: u64) -> Result<String, String> {
    let carry: cr_cadence::Carry = serde_json::from_str(input).unwrap_or_default();
    let (tz, hour) = (world.cr_tz.trim(), world.cr_open_hour.trim());
    if tz.is_empty() {
        return Err("SPIRA_CR_TZ is not set; the review cadence has no zone".into());
    }
    let hour: u32 = hour
        .parse()
        .ok()
        .filter(|h| *h < 24)
        .ok_or_else(|| format!("SPIRA_CR_OPEN_HOUR must be an hour 0 to 23, got {hour:?}"))?;
    let reviews = cr::record::all(&world.run_dir)?;
    let newest_closed = reviews
        .iter()
        .filter(|r| r.kind == cr::record::Kind::Scheduled)
        .max_by_key(|r| r.number)
        .and_then(|r| r.closed_at);
    let due_at = match newest_closed {
        Some(closed) => cr_open_epoch(tz, hour, closed / 1000, 1)?,
        None => {
            let base = carry.anchor.unwrap_or(now_ms / 1000);
            let today = cr_open_epoch(tz, hour, base, 0)?;
            if today > base {
                today
            } else {
                cr_open_epoch(tz, hour, base, 1)?
            }
        }
    };
    serde_json::to_string(&observed(&reviews, due_at)).map_err(|e| e.to_string())
}

/// Stages the next scheduled review.
pub fn open() -> Result<String, String> {
    run_cr(&["open", "--count", "1", "--scheduled"])
}

/// Moves each open review to the landing ref.
pub fn republish() -> Result<String, String> {
    run_cr(&["republish"])
}

/// Runs `cr`; its stdout is the answer and its stderr the failure.
fn run_cr(args: &[&str]) -> Result<String, String> {
    let cr = spira_config::release_env::tool("cr")?;
    let out = spira_config::bounded::bounded_for(cr, &cr_cadence::OPEN_CALL_SECS.to_string())
        .args(args)
        .output()
        .map_err(|e| format!("cr: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!("cr exited {}: {}", out.status, err.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(tz: &str, hour: &str) -> World {
        World {
            run_dir: std::path::PathBuf::from("no-such-run-dir"),
            cr_tz: tz.into(),
            cr_open_hour: hour.into(),
            ..World::default()
        }
    }

    #[test_id(t98jtmt)]
    #[test]
    fn an_unset_zone_or_a_malformed_hour_is_refused_naming_its_key() {
        let zone = snapshot(&world(" ", "6"), "", 0).unwrap_err();
        assert!(zone.contains("SPIRA_CR_TZ"), "{zone}");
        for bad in ["24", "x", ""] {
            let hour = snapshot(&world("UTC", bad), "", 0).unwrap_err();
            assert!(hour.contains("SPIRA_CR_OPEN_HOUR"), "{hour}");
        }
    }

    #[test_id(ttj5qti)]
    #[test]
    fn with_no_anchor_the_first_review_is_due_after_the_now_the_read_was_asked_with() {
        let said = snapshot(&world("UTC", "6"), "", 1_000_000_000_000).unwrap();
        let snap: cr_cadence::Snapshot = serde_json::from_str(&said).unwrap();
        assert_eq!(snap.due_at, 1_000_015_200, "2001-09-09 06:00 UTC");
    }

    #[test_id(tmka19u)]
    #[test]
    fn a_review_is_due_at_the_local_hour_on_both_sides_of_a_clock_change_and_an_unknown_zone_is_refused(
    ) {
        // Each epoch is what `TZ=<zone> date -d '<day> 06:00' +%s` prints.
        for (zone, from, days_after, due) in [
            ("UTC", 1_772_863_200, 1, 1_772_949_600),
            ("UTC", 1_772_949_600, 1, 1_773_036_000),
            ("UTC", 1_793_426_400, 1, 1_793_512_800),
            ("UTC", 1_793_512_800, 1, 1_793_599_200),
            ("America/Los_Angeles", 1_772_892_000, 0, 1_772_892_000),
            ("America/Los_Angeles", 1_772_892_000, 1, 1_772_974_800),
            ("America/Los_Angeles", 1_772_974_800, 1, 1_773_061_200),
            ("America/Los_Angeles", 1_793_451_600, 0, 1_793_451_600),
            ("America/Los_Angeles", 1_793_451_600, 1, 1_793_541_600),
            ("America/Los_Angeles", 1_793_541_600, 1, 1_793_628_000),
        ] {
            assert_eq!(
                cr_open_epoch(zone, 6, from, days_after),
                Ok(due),
                "{zone} {days_after} days after {from}"
            );
        }
        // 02:00 is skipped on 2026-03-08 and read as 03:00; 01:00 comes twice on 2026-11-01.
        let zone = "America/Los_Angeles";
        assert_eq!(cr_open_epoch(zone, 2, 1_772_974_800, 0), Ok(1_772_964_000));
        assert_eq!(cr_open_epoch(zone, 1, 1_793_541_600, 0), Ok(1_793_520_000));
        let unknown = cr_open_epoch("Mars/Olympus_Mons", 6, 0, 0).unwrap_err();
        assert!(unknown.contains("SPIRA_CR_TZ"), "{unknown}");
    }
}
