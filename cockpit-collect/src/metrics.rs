//! The reap-log key: one log file in, `SP_SENT_FAILED` out. Pure over its input so fixtures can
//! drive it; a source that cannot be read renders `?`, never 0.

use std::collections::{BTreeMap, BTreeSet};

use crate::timeutil::parse_strict;

pub type Keys = BTreeMap<String, String>;

/// Distinct beads with a `FAILED` line in `reap.log` inside the window.
pub fn reap_metrics(lines: &[&str], since: i64) -> Keys {
    let mut failed = BTreeSet::new();
    for line in lines {
        let mut f = line.split_whitespace();
        let (Some(ts), Some("FAILED"), Some(id)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if parse_strict(ts).is_some_and(|t| t >= since) {
            failed.insert(id);
        }
    }
    [("SP_SENT_FAILED".to_string(), failed.len().to_string())].into()
}

pub fn collect(reap_log: &str, hours: f64, now: i64) -> Keys {
    let since = now - (hours * 3600.0) as i64;
    match std::fs::read(reap_log)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
    {
        Some(t) => reap_metrics(&t.lines().collect::<Vec<_>>(), since),
        None => [("SP_SENT_FAILED".to_string(), "?".to_string())].into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1788998400 + 3600;

    fn ts(off: i64) -> String {
        let t = NOW + off;
        let days = t.div_euclid(86400);
        let s = t.rem_euclid(86400);
        let (y, m, d) = civil_from_days(days);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            s / 3600,
            s % 3600 / 60,
            s % 60
        )
    }

    fn civil_from_days(z: i64) -> (i64, i64, i64) {
        let z = z + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + i64::from(m <= 2), m, d)
    }

    #[test_id(tbq1iq2)]
    #[test]
    fn failed_deletes_count_distinct_beads_inside_the_window_() {
        let l = |off: i64, verb: &str, id: &str| {
            format!(
                "{} {verb:<9} {id:<22} branch b survived deletion: x [by hel]",
                ts(off)
            )
        };
        let lines = [
            l(-7200, "FAILED", "sp-a"),
            l(-3000, "FAILED", "sp-a"),
            l(-600, "FAILED", "sp-b"),
            l(-90000, "FAILED", "sp-old"),
            l(-60, "REMOVED", "sp-c"),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let k = reap_metrics(&refs, NOW - 86400);
        assert_eq!(k["SP_SENT_FAILED"], "2");
        assert_eq!(reap_metrics(&[], NOW - 86400)["SP_SENT_FAILED"], "0");
    }

    #[test_id(tk2x1jt)]
    #[test]
    fn unreadable_sources_render_question_marks() {
        let k = collect("nonexistent/a", 24.0, NOW);
        assert_eq!(k["SP_SENT_FAILED"], "?");
        assert_eq!(k.len(), 1);
    }
}
