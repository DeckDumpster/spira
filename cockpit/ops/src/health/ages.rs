//! The snapshot stores the time each age counts from; a reader turns it into the age here, at
//! the moment it renders. Every key keeps its name, and a value that is not a time (`?`, `-`,
//! `0`, `gate`, empty) passes through as written.

use crate::lcview::age;

/// No age is this large, so anything below is not a time.
pub(crate) const EPOCH_FLOOR: i64 = 1_000_000_000;

/// The header's loop-task keys. These tasks fire for as long as the scheduler runs, so their
/// times are read from its status and never stored: a stored one would rewrite an idle snapshot.
pub const LOOP_PULSE: [(&str, &str); 3] = [
    ("SP_SENTINEL_AGE", "sentinel-pass"),
    ("SP_OPS_AGE", "persona.ops"),
    ("SP_HEIMDALL_AGE", "heimdall.watch"),
];

/// `content` (a cockpit snapshot body) with [`LOOP_PULSE`]'s times from a `scheduler tasks`
/// reply; a task the reply does not time, or no reply, is `?`.
pub fn with_loop_pulse(content: &str, reply: Option<&str>) -> String {
    let ours = |line: &str| {
        line.split_once('=')
            .is_some_and(|(k, _)| LOOP_PULSE.iter().any(|(key, _)| *key == k))
    };
    let mut out: String = content
        .lines()
        .filter(|l| !ours(l))
        .map(|l| format!("{l}\n"))
        .collect();
    for (key, task) in LOOP_PULSE {
        let at = reply
            .and_then(|r| spira_config::scheduler_link::last_fired_secs(r, task))
            .map_or("?".to_string(), |t| t.to_string());
        out.push_str(&format!("{key}='{at}'\n"));
    }
    out
}

/// The tasks [`with_scheduler`] reads, for a `scheduler tasks` request.
pub fn reply_tasks() -> Vec<&'static str> {
    LOOP_PULSE
        .iter()
        .map(|(_, task)| *task)
        .chain([spira_config::scheduler_link::COCKPIT_WRITER_TASK])
        .collect()
}

/// What a live view takes from one `scheduler tasks` reply of [`reply_tasks`] (`None`: no answer) over a
/// cockpit snapshot body: the body with the loop times, and how far the cockpit writer's owed wake
/// is overdue at `now`.
pub fn with_scheduler(content: &str, reply: Option<&str>, now: i64) -> (String, Option<i64>) {
    (
        with_loop_pulse(content, reply),
        spira_config::scheduler_link::cockpit_writer_overdue(reply, now),
    )
}

#[derive(Clone, Copy)]
enum Shape {
    /// Seconds since the time.
    Since,
    /// Whole units of this many seconds since.
    SinceIn(i64),
    /// Whole minutes until, never negative.
    CountdownMinutes,
    /// Whole minutes until, negative once past.
    LeaseMinutes,
    /// `42s`, `3m`, `5h`, `2d`.
    Short,
    /// `id=time` pairs.
    Pairs,
}

/// The suffix of an `<prefix><i>_<suffix>` key.
fn field<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    let (i, suffix) = key.strip_prefix(prefix)?.split_once('_')?;
    (!i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())).then_some(suffix)
}

fn shape(key: &str) -> Option<Shape> {
    use Shape::*;
    Some(match key {
        "SP_SENTINEL_AGE" | "SP_OPS_AGE" | "SP_HEIMDALL_AGE" | "SP_RATELIM_AGE" => Since,
        "SP_RATELIM_7D_MIN" => CountdownMinutes,
        "SP_UNSENT_OLDEST_H" | "SP_CLOSED_STRANDED_OLDEST_H" => SinceIn(3600),
        "SP_AWAITING_AGE" => Short,
        "SP_BATCHED_STRANDED_AGES" => Pairs,
        _ => match field(key, "SP_DWARF")? {
            "MIN" => SinceIn(60),
            "LEASE" => LeaseMinutes,
            "QUIET" => Since,
            _ => return None,
        },
    })
}

fn epoch(value: &str) -> Option<i64> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse::<i64>().ok())
        .flatten()
        .filter(|t| *t >= EPOCH_FLOOR)
}

/// `value` as today's age text for `key` at `now`.
pub fn age_form(key: &str, value: &str, now: i64) -> String {
    let rendered = shape(key).and_then(|shape| match shape {
        Shape::Pairs => Some(
            value
                .split_whitespace()
                .map(|pair| {
                    match pair
                        .split_once('=')
                        .and_then(|(id, at)| Some((id, epoch(at)?)))
                    {
                        Some((id, at)) => format!("{id}={}", now - at),
                        None => pair.to_string(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => {
            let t = epoch(value)?;
            Some(match shape {
                Shape::Since => (now - t).to_string(),
                Shape::SinceIn(unit) => ((now - t) / unit).to_string(),
                Shape::CountdownMinutes => ((t - now) / 60).max(0).to_string(),
                Shape::LeaseMinutes => ((t - now) / 60).to_string(),
                Shape::Short => age((now - t).max(0)),
                Shape::Pairs => return None,
            })
        }
    });
    rendered.unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test_id(t3ztb4c)]
    #[test]
    fn each_stored_time_reads_as_the_age_text_the_snapshot_used_to_carry() {
        let ago = |s: i64| (NOW - s).to_string();
        let ahead = |s: i64| (NOW + s).to_string();
        for (key, stored, shown) in [
            ("SP_SENTINEL_AGE", ago(5), "5"),
            ("SP_RATELIM_7D_MIN", ahead(3_600), "60"),
            ("SP_RATELIM_7D_MIN", ago(90), "0"),
            ("SP_UNSENT_OLDEST_H", ago(7_300), "2"),
            ("SP_CLOSED_STRANDED_OLDEST_H", ago(441 * 3600), "441"),
            ("SP_AWAITING_AGE", ago(180), "3m"),
            ("SP_DWARF0_MIN", ago(1_100), "18"),
            ("SP_DWARF12_LEASE", ago(130), "-2"),
            ("SP_DWARF3_QUIET", ago(8), "8"),
        ] {
            assert_eq!(age_form(key, &stored, NOW), shown, "{key}");
        }
        assert_eq!(
            age_form(
                "SP_BATCHED_STRANDED_AGES",
                &format!("sp-a={} sp-b={}", ago(360), ago(5)),
                NOW
            ),
            "sp-a=360 sp-b=5"
        );
    }

    #[test_id(t0y1tol)]
    #[test]
    fn a_value_that_is_not_a_time_and_a_key_that_holds_no_age_pass_through() {
        for (key, value) in [
            ("SP_RATELIM_AGE", "?"),
            ("SP_AWAITING_AGE", "-"),
            ("SP_AWAITING_N", "1"),
            ("SP_DWARF0_BEAD", "sp-a"),
        ] {
            assert_eq!(age_form(key, value, NOW), value, "{key}");
        }
    }

    #[test_id(td2kb12)]
    #[test]
    fn the_loop_times_come_from_the_scheduler_and_replace_any_the_file_holds() {
        let reply = r#"{"tasks":[{"name":"sentinel-pass","last_fired_at":1799999995000},{"name":"persona.ops","last_fired_at":null}]}"#;
        let out = with_loop_pulse("SP_SENTINEL_AGE='7'\nSP_X='1'\n", Some(reply));
        assert_eq!(
            out,
            "SP_X='1'\nSP_SENTINEL_AGE='1799999995'\nSP_OPS_AGE='?'\nSP_HEIMDALL_AGE='?'\n"
        );
        assert!(with_loop_pulse("", None).contains("SP_SENTINEL_AGE='?'"));
    }

    #[test_id(tsa8nyj)]
    #[test]
    fn a_reply_of_only_the_requested_tasks_gives_the_same_view_as_a_full_status() {
        let row = |name: &str| {
            format!(
                r#"{{"name":"{name}","next_due_at":{},"last_fired_at":{},"observed_at":{}}}"#,
                (NOW - 9) * 1000,
                (NOW - 40) * 1000,
                (NOW - 30) * 1000
            )
        };
        let wanted = reply_tasks()
            .iter()
            .map(|t| row(t))
            .collect::<Vec<_>>()
            .join(",");
        let named = format!(r#"{{"at":{},"tasks":[{wanted}]}}"#, NOW * 1000);
        let full = format!(
            r#"{{"at":{},"tasks":[{},{wanted}],"classes":[]}}"#,
            NOW * 1000,
            row("unrelated")
        );
        let content = "SP_AT='1000000000'\n";
        assert_eq!(
            with_scheduler(content, Some(&named), NOW),
            with_scheduler(content, Some(&full), NOW)
        );
        let (view, age) = with_scheduler(content, Some(&named), NOW);
        assert_eq!(age, Some(9));
        assert!(
            !view.contains("'?'"),
            "every task the view reads is in the requested set: {view}"
        );
    }

    #[test_id(t8dqjn2)]
    #[test]
    fn a_live_view_takes_the_writers_age_and_the_loop_times_from_one_reply() {
        let reply = format!(
            r#"{{"tasks":[{{"name":"cockpit-tier-5s","next_due_at":{}}},{{"name":"sentinel-pass","last_fired_at":{}}}]}}"#,
            (NOW - 3) * 1000,
            (NOW - 40) * 1000
        );
        let (content, age) = with_scheduler("SP_AT='1000000000'\n", Some(&reply), NOW);
        assert_eq!(age, Some(3));
        let idle = r#"{"tasks":[{"name":"cockpit-tier-5s","next_due_at":null,"last_fired_at":1}]}"#;
        assert_eq!(
            with_scheduler("", Some(idle), NOW).1,
            Some(0),
            "a writer owed no wake is idle, not late"
        );
        assert_eq!(
            crate::health::model::Snapshot::parse_at(&content, NOW).get("SP_SENTINEL_AGE"),
            Some("40")
        );
        assert_eq!(with_scheduler("", None, NOW).1, None);
    }
}
