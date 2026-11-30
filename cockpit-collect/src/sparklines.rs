//! The BEADS section's opened/closed counts and sparklines, from bead JSON and the store's
//! day counts. The landed count is the Lifecycle section's, written by the goodput probe.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::counts::DayCounts;
use crate::timeutil::parse_iso;

const BUCKETS: usize = 8;
const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn spark(b: &[i64]) -> String {
    let (lo, hi) = (*b.iter().min().unwrap(), *b.iter().max().unwrap());
    if hi == lo {
        return std::iter::repeat_n(BLOCKS[if hi == 0 { 0 } else { 3 }], b.len()).collect();
    }
    b.iter().map(|v| BLOCKS[(((v - lo) as f64 / (hi - lo) as f64 * 7.999) as usize).min(7)]).collect()
}

fn bucket(ts: f64, cut: f64) -> usize {
    (((ts - cut) / (86400.0 / BUCKETS as f64)) as usize).min(BUCKETS - 1)
}

fn field<'a>(row: &'a Value, k: &str) -> Option<&'a str> {
    row.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn when(row: &Value, k: &str) -> Option<f64> {
    field(row, k).and_then(parse_iso)
}

fn closed_when(row: &Value) -> Option<f64> {
    when(row, "closed_at")
}

/// `None` when stdin is not JSON: nothing is emitted, as before.
pub fn render(stdin: &str, now: i64, counts: &Result<DayCounts, String>) -> Option<String> {
    let d: Value = serde_json::from_str(stdin).ok()?;
    let rows: Vec<&Value> = match &d {
        Value::Array(a) => a.iter().collect(),
        v => vec![v],
    };
    let cut = now as f64;
    let cut = cut - 86400.0;
    let is_closed = |r: &&Value| field(r, "closed_at").is_some();
    let closed: Vec<&&Value> = rows.iter().filter(|r| is_closed(r) && closed_when(r).unwrap_or(cut) >= cut).collect();
    let opened = rows.iter().filter(|r| when(r, "created_at").unwrap_or(cut - 86400.0) >= cut).count();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for r in &closed {
        *kinds.entry(field(r, "issue_type").unwrap_or("task")).or_default() += 1;
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|e| std::cmp::Reverse(e.1));
    let kinds_s = kinds.iter().take(4).map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ");

    let shown = |pick: fn(&DayCounts) -> u64| counts.as_ref().map_or("?".to_string(), |c| pick(c).to_string());
    let mut out = format!("SP_CLOSED_24H={}\nSP_OPENED_24H={opened}\n", shown(|c| c.closed));
    out += &format!("SP_CLAIMS_24H={}\nSP_SUBMITS_24H={}\nSP_CUTS_24H={}\n", shown(|c| c.claims), shown(|c| c.submits), shown(|c| c.cuts));
    if let Err(e) = counts {
        out += &format!("SP_COUNTS_ERR={}\n", e.replace('\n', " "));
    }
    out += &format!("SP_CLOSED_KINDS={}\n", if kinds_s.is_empty() { "-" } else { &kinds_s });

    let mut ob = [0i64; BUCKETS];
    let mut cb = [0i64; BUCKETS];
    for r in &rows {
        if let Some(t) = when(r, "created_at").filter(|t| *t >= cut) {
            ob[bucket(t, cut)] += 1;
        }
        if is_closed(r) {
            if let Some(t) = closed_when(r).filter(|t| *t >= cut) {
                cb[bucket(t, cut)] += 1;
            }
        }
    }
    out += &format!("SP_BEADS_SPARK_OPENED={}\nSP_BEADS_SPARK_CLOSED={}\n", spark(&ob), spark(&cb));

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t346squ)]
    #[test]
    fn spark_flat_rules() {
        assert_eq!(spark(&[0; 8]), "▁▁▁▁▁▁▁▁");
        assert_eq!(spark(&[2; 8]), "▄▄▄▄▄▄▄▄");
        assert_eq!(spark(&[0, 0, 2, 0, 0, 1, 0, 0]).chars().nth(2), Some('█'));
    }

    // covers: UC-cockpit-observability-19
    #[test_id(temu5q5)]
    #[test]
    fn opened_and_closed_sparklines_bucket_by_timestamp_and_render_empty_buckets() {
        let now = 1_800_000_000;
        let at = |off: i64| {
            let t = now - 86400 + off;
            let (d, s) = (t.div_euclid(86400), t.rem_euclid(86400));
            let (y, m, day) = civil(d);
            format!("{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}Z", s / 3600, s % 3600 / 60, s % 60)
        };
        let row = |c: i64, closed: Option<i64>| match closed {
            Some(x) => format!(r#"{{"issue_type":"task","created_at":"{}","closed_at":"{}"}}"#, at(c), at(x)),
            None => format!(r#"{{"status":"open","created_at":"{}"}}"#, at(c)),
        };
        let json = format!("[{},{},{},{}]", row(3600, Some(14400)), row(25200, Some(48600)), row(56700, Some(68400)), row(57000, None));
        let out = render(&json, now, &Ok(DayCounts { closed: 3, claims: 0, submits: 0, cuts: 0, newest: None })).unwrap();
        let line = |k: &str| out.lines().find_map(|l| l.strip_prefix(k)).unwrap_or_default().chars().collect::<Vec<_>>();
        let opened = line("SP_BEADS_SPARK_OPENED=");
        assert_eq!(opened.len(), 8, "{out}");
        assert_eq!(opened[5], '█', "the busiest bucket renders tallest: {out}");
        assert_eq!(opened[1], '▁', "an empty bucket renders lowest, not dropped: {out}");
        let closed = line("SP_BEADS_SPARK_CLOSED=");
        assert_eq!((closed[1], closed[4], closed[6], closed[0]), ('█', '█', '█', '▁'), "{out}");
        assert!(out.contains("SP_OPENED_24H=4\n"), "{out}");
        assert!(out.contains("SP_CLOSED_KINDS=task 3\n"), "{out}");
    }

    fn civil(z: i64) -> (i64, i64, i64) {
        let z = z + 719468;
        let era = z.div_euclid(146097);
        let doe = z.rem_euclid(146097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + (m <= 2) as i64, m, d)
    }

    #[test_id(tocm4b5)]
    #[test]
    fn counts_and_no_landed_series() {
        let now = 1788998400 + 86400;
        let at = |off: i64| {
            let t = now - 86400 + off;
            let s = t.rem_euclid(86400);
            format!("2026-09-{:02}T{:02}:{:02}:{:02}Z", 10 + t.div_euclid(86400) - 1788998400 / 86400, s / 3600, s % 3600 / 60, s % 60)
        };
        let json = format!(
            r#"[{{"issue_type":"bug","created_at":"{}","closed_at":"{}"}},{{"status":"open","created_at":"{}"}}]"#,
            at(3600),
            at(14400),
            at(57000)
        );
        let counts = Ok(DayCounts { closed: 41, claims: 50, submits: 44, cuts: 40, newest: None });
        let out = render(&json, now, &counts).unwrap();
        assert!(out.contains("SP_CLOSED_24H=41\nSP_OPENED_24H=2\nSP_CLAIMS_24H=50\nSP_SUBMITS_24H=44\nSP_CUTS_24H=40\nSP_CLOSED_KINDS=bug 1\n"), "{out}");
        assert!(!out.contains("LANDED"), "the landed count is the Lifecycle section's, not this probe's: {out}");
        assert!(render("not json", now, &counts).is_none());
    }

    // covers: UC-cockpit-observability-19
    #[test_id(tzwtkvj)]
    #[test]
    fn unreadable_counts_are_unknown_with_the_error_not_zero() {
        let out = render("[]", 1_000_000, &Err("victorialogs-unreachable: refused".into())).unwrap();
        for k in ["SP_CLOSED_24H", "SP_CLAIMS_24H", "SP_SUBMITS_24H", "SP_CUTS_24H"] {
            assert!(out.contains(&format!("{k}=?\n")), "{k}: {out}");
        }
        assert!(out.contains("SP_COUNTS_ERR=victorialogs-unreachable: refused\n"), "{out}");
    }
}
