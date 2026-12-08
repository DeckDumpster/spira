//! The times at which the gathered readings next change with no write: a threshold crossed by
//! the clock alone, or a row leaving a window. The scheduler wakes `watch.tower` at each.

pub struct Readings {
    pub now: i64,
    pub snap_age: Option<i64>,
    pub snap_stale_s: i64,
    pub drain_mins: Option<i64>,
    pub drain_warn_mins: i64,
    pub unsent_oldest_h: Option<i64>,
    pub unsent_warn_h: i64,
    pub closed_oldest_h: Option<i64>,
    pub closed_warn_h: i64,
    pub gate_queued: Vec<i64>,
    pub gate_silence_window_s: i64,
    /// When rows leaving the gate window next flip the slow verdict (`gate_wait::slow_flips_at`).
    pub gate_slow_flips_at: Option<i64>,
    pub noverdict_mtimes: Vec<i64>,
    pub noverdict_window_s: i64,
}

/// `now` plus what a reading below `limit` still lacks, in `unit_s` seconds each.
fn crossing(now: i64, current: Option<i64>, limit: i64, unit_s: i64) -> Option<i64> {
    current
        .filter(|c| *c < limit)
        .map(|c| now + (limit - c) * unit_s)
}

/// The first of `times` to leave a window of `window_s` after `now`.
fn leaves(now: i64, times: &[i64], window_s: i64) -> Option<i64> {
    times
        .iter()
        .map(|t| t + window_s + 1)
        .filter(|at| *at > now)
        .min()
}

/// A due time and the reading whose crossing it is.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Due {
    pub at: i64,
    pub reading: String,
}

/// The cockpit writer's overdue age is 0 while it is on time or owes no wake, which is every
/// pass at idle: only an age that has started growing can reach the stale bar with no write.
fn snap_crossing(r: &Readings) -> Option<i64> {
    crossing(r.now, r.snap_age.filter(|a| *a > 0), r.snap_stale_s, 1)
}

pub fn named(r: &Readings) -> Vec<Due> {
    [
        ("snapshot age", snap_crossing(r)),
        (
            "drain minutes",
            crossing(r.now, r.drain_mins, r.drain_warn_mins, 60),
        ),
        (
            "unsent hours",
            crossing(r.now, r.unsent_oldest_h, r.unsent_warn_h, 3600),
        ),
        (
            "closed-stranded hours",
            crossing(r.now, r.closed_oldest_h, r.closed_warn_h, 3600),
        ),
        (
            "gate queue silence window",
            leaves(r.now, &r.gate_queued, r.gate_silence_window_s),
        ),
        (
            "gate slow verdict",
            r.gate_slow_flips_at.filter(|at| *at > r.now),
        ),
        (
            "no-verdict streak window",
            leaves(r.now, &r.noverdict_mtimes, r.noverdict_window_s),
        ),
    ]
    .into_iter()
    .filter_map(|(reading, at)| {
        Some(Due {
            at: at?,
            reading: reading.to_string(),
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(r: &Readings) -> Vec<i64> {
        named(r).into_iter().map(|d| d.at).collect()
    }

    fn quiet() -> Readings {
        Readings {
            now: 10_000,
            snap_age: None,
            snap_stale_s: 300,
            drain_mins: None,
            drain_warn_mins: 15,
            unsent_oldest_h: None,
            unsent_warn_h: 24,
            closed_oldest_h: None,
            closed_warn_h: 48,
            gate_queued: vec![],
            gate_silence_window_s: 3600,
            gate_slow_flips_at: None,
            noverdict_mtimes: vec![],
            noverdict_window_s: 7200,
        }
    }

    #[test_id(tlv4jbv)]
    #[test]
    fn a_reading_below_its_threshold_is_due_when_the_clock_alone_crosses_it() {
        let r = Readings {
            snap_age: Some(100),
            drain_mins: Some(5),
            unsent_oldest_h: Some(20),
            closed_oldest_h: Some(47),
            ..quiet()
        };
        let mut got = of(&r);
        got.sort_unstable();
        assert_eq!(got, [10_200, 10_600, 13_600, 24_400]);
    }

    #[test_id(tcpmr7q)]
    #[test]
    fn a_reading_already_past_its_threshold_or_unread_is_never_due() {
        let r = Readings {
            snap_age: Some(300),
            drain_mins: Some(15),
            unsent_oldest_h: Some(24),
            closed_oldest_h: None,
            ..quiet()
        };
        assert_eq!(of(&r), Vec::<i64>::new());
    }

    #[test_id(tpb1z6k)]
    #[test]
    fn the_first_job_or_streak_to_leave_each_window_is_due_one_second_after_it_does_and_a_slow_flip_at_its_own_time(
    ) {
        let r = Readings {
            gate_queued: vec![9_000, 8_000],
            gate_slow_flips_at: Some(91_401),
            noverdict_mtimes: vec![4_000, 9_500],
            ..quiet()
        };
        let mut got = of(&r);
        got.sort_unstable();
        assert_eq!(got, [11_201, 11_601, 91_401]);
    }

    #[test_id(tqm4v2t)]
    #[test]
    fn a_snapshot_on_time_at_idle_arms_nothing_and_one_already_late_still_yields_its_crossing() {
        let idle = Readings {
            snap_age: Some(0),
            snap_stale_s: 60,
            ..quiet()
        };
        assert_eq!(named(&idle), Vec::<Due>::new());
        let late = Readings {
            snap_age: Some(20),
            snap_stale_s: 60,
            ..quiet()
        };
        assert_eq!(
            named(&late),
            [Due {
                at: 10_040,
                reading: "snapshot age".into()
            }]
        );
    }
}
