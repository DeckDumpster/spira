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
#[macro_use]
extern crate spira_test_id;

#[cfg(test)]
mod tests {
    use super::*;

    fn idle(now: i64) -> Readings {
        Readings {
            now,
            snap_age: None,
            snap_stale_s: 60,
            drain_mins: None,
            drain_warn_mins: 10,
            unsent_oldest_h: None,
            unsent_warn_h: 4,
            closed_oldest_h: None,
            closed_warn_h: 6,
            gate_queued: vec![],
            gate_silence_window_s: 100,
            gate_slow_flips_at: None,
            noverdict_mtimes: vec![],
            noverdict_window_s: 200,
        }
    }

    fn at(dues: &[Due], reading: &str) -> Option<i64> {
        dues.iter().find(|d| d.reading == reading).map(|d| d.at)
    }

    #[test_id(tlxsntq)]
    #[test]
    fn nothing_is_due_when_no_reading_is_pending() {
        assert!(named(&idle(1000)).is_empty());
    }

    #[test_id(tjifxhe)]
    #[test]
    fn a_reading_below_its_limit_is_due_when_the_clock_alone_crosses_it() {
        let r = Readings {
            drain_mins: Some(4),
            unsent_oldest_h: Some(3),
            ..idle(1000)
        };
        let dues = named(&r);
        assert_eq!(at(&dues, "drain minutes"), Some(1000 + 6 * 60));
        assert_eq!(at(&dues, "unsent hours"), Some(1000 + 3600));
    }

    #[test_id(tthkqb5)]
    #[test]
    fn a_reading_already_at_its_limit_is_not_due() {
        let r = Readings {
            drain_mins: Some(10),
            closed_oldest_h: Some(9),
            ..idle(1000)
        };
        assert!(named(&r).is_empty());
    }

    #[test_id(ti08xyw)]
    #[test]
    fn a_snapshot_that_is_on_time_owes_no_wake() {
        let r = Readings {
            snap_age: Some(0),
            ..idle(1000)
        };
        assert!(named(&r).is_empty());
        let r = Readings {
            snap_age: Some(20),
            ..idle(1000)
        };
        assert_eq!(at(&named(&r), "snapshot age"), Some(1040));
    }

    #[test_id(tog3m6p)]
    #[test]
    fn the_gate_window_is_due_when_its_earliest_row_leaves() {
        let r = Readings {
            gate_queued: vec![950, 900, 100],
            ..idle(1000)
        };
        assert_eq!(at(&named(&r), "gate queue silence window"), Some(1001));
    }

    #[test_id(tgtpclf)]
    #[test]
    fn a_slow_verdict_flip_in_the_past_is_not_due() {
        let r = Readings {
            gate_slow_flips_at: Some(999),
            ..idle(1000)
        };
        assert!(named(&r).is_empty());
        let r = Readings {
            gate_slow_flips_at: Some(1500),
            ..idle(1000)
        };
        assert_eq!(at(&named(&r), "gate slow verdict"), Some(1500));
    }
}
