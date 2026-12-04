//! The snapshot stores the time each age counts from; a reader turns it into the age here, at
//! the moment it renders. Every key keeps its name, and a value that is not a time (`?`, `-`,
//! `0`, `gate`, empty) passes through as written.

use crate::lcview::age;

/// No age is this large, so anything below is not a time.
pub(crate) const EPOCH_FLOOR: i64 = 1_000_000_000;

/// The header's loop-task keys. These tasks fire for as long as the scheduler runs, so their
/// times are read from its status and never stored: a stored one would rewrite an idle snapshot.
pub const LOOP_PULSE: [(&str, &str); 3] = [("SP_SENTINEL_AGE", "sentinel-pass"), ("SP_OPS_AGE", "persona.ops"), ("SP_HEIMDALL_AGE", "reconcile.heimdall")];

/// `content` (a `cockpit.env` body) with [`LOOP_PULSE`]'s times from a `scheduler tasks`
/// reply; a task the reply does not time, or no reply, is `?`.
pub fn with_loop_pulse(content: &str, reply: Option<&str>) -> String {
    let ours = |line: &str| line.split_once('=').is_some_and(|(k, _)| LOOP_PULSE.iter().any(|(key, _)| *key == k));
    let mut out: String = content.lines().filter(|l| !ours(l)).map(|l| format!("{l}\n")).collect();
    for (key, task) in LOOP_PULSE {
        let at = reply.and_then(|r| spira_config::scheduler_link::last_fired_secs(r, task)).map_or("?".to_string(), |t| t.to_string());
        out.push_str(&format!("{key}='{at}'\n"));
    }
    out
}

pub const GOODPUT_TASK: &str = "reconcile.goodput";

/// The tasks [`with_scheduler`] reads, for a `scheduler tasks` request.
pub fn reply_tasks() -> Vec<&'static str> {
    LOOP_PULSE.iter().map(|(_, task)| *task).chain([GOODPUT_TASK, spira_config::scheduler_link::COCKPIT_WRITER_TASK]).collect()
}

/// `content` with `SP_GP_OVERDUE` set to how many seconds the goodput task's earliest owed wake is
/// overdue at `now` (0 when it is owed none), and `SP_GP_PASS_AT` to when the task last observed;
/// each is `?` with no reply, no such task, or no such time.
pub fn with_goodput_wake(content: &str, reply: Option<&str>, now: i64) -> String {
    let mut out: String = content.lines().filter(|l| !l.starts_with("SP_GP_OVERDUE=") && !l.starts_with("SP_GP_PASS_AT=")).map(|l| format!("{l}\n")).collect();
    let observed = reply.and_then(|r| spira_config::ticked::observed_at_secs(r, GOODPUT_TASK)).map_or("?".to_string(), |s| s.to_string());
    out.push_str(&format!("SP_GP_PASS_AT='{observed}'\n"));
    let overdue = reply
        .and_then(|r| spira_config::ticked::overdue_secs(r, GOODPUT_TASK, now.max(0) as u64 * 1000))
        .map_or("?".to_string(), |s| s.to_string());
    out.push_str(&format!("SP_GP_OVERDUE='{overdue}'\n"));
    out
}

/// What a live view takes from one `scheduler tasks` reply of [`reply_tasks`] (`None`: no answer) over a
/// `cockpit.env` body: the body with the loop times, and how far the cockpit writer's owed wake
/// is overdue at `now`.
pub fn with_scheduler(content: &str, reply: Option<&str>, now: i64) -> (String, Option<i64>) {
    (with_goodput_wake(&with_loop_pulse(content, reply), reply, now), spira_config::scheduler_link::cockpit_writer_overdue(reply, now))
}

#[derive(Clone, Copy)]
enum Shape {
    /// Seconds since the time.
    Since,
    /// Seconds since, never negative.
    SinceFloored,
    /// Whole units of this many seconds since.
    SinceIn(i64),
    /// Seconds until the time, never negative.
    Until,
    /// Whole minutes until, never negative.
    CountdownMinutes,
    /// Whole minutes until, negative once past.
    LeaseMinutes,
    /// `42s`, `3m`, `5h`, `2d`.
    Short,
    /// [`Shape::Short`] with `now` for anything under 90 s.
    ShortOrNow,
    /// A row whose n-th word is the time, shown short in a column of four.
    Word(usize),
    /// A mail row, `time|state|subject`.
    Mail,
    /// `id=time` pairs.
    Pairs,
    /// Every `(@time)` in a line, as whole minutes since, or hours from one.
    Dwells,
}

fn indexed(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix).is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
}

/// The suffix of an `<prefix><i>_<suffix>` key.
fn field<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    let (i, suffix) = key.strip_prefix(prefix)?.split_once('_')?;
    (!i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())).then_some(suffix)
}

fn shape(key: &str) -> Option<Shape> {
    use Shape::*;
    Some(match key {
        "SP_SENTINEL_AGE" | "SP_OPS_AGE" | "SP_HEIMDALL_AGE" | "SP_RATELIM_AGE" | "SP_MAIL_OLDEST_AGE" => Since,
        "SP_SWEEP_AGE" | "SP_LC_STALE_S" => SinceFloored,
        "SP_CAPACITY_LEFT" => Until,
        "SP_RATELIM_5H_MIN" | "SP_RATELIM_7D_MIN" => CountdownMinutes,
        "SP_SENT_FAILED_AGE_M" => SinceIn(60),
        "SP_UNSENT_OLDEST_H" | "SP_CLOSED_STRANDED_OLDEST_H" => SinceIn(3600),
        "SP_AWAITING_AGE" | "SP_FUNNEL_DONE_AGE" | "SP_QUEUE_BATCH_AGE" => Short,
        "SP_FUNNEL_CERTIFY_AGE" | "SP_FUNNEL_RED_AGE" | "SP_FUNNEL_CERT_AGE" => ShortOrNow,
        "SP_BATCHED_STRANDED_AGES" => Pairs,
        "SP_TSD_WHERE" => Dwells,
        _ if indexed(key, "SP_INFLOW") || indexed(key, "SP_EVENT") => Word(0),
        _ if indexed(key, "SP_AWAITING") => Word(1),
        _ if indexed(key, "SP_MAIL") => Mail,
        _ if key.starts_with("SP_ADM_") && key.ends_with("_OLDEST") => Since,
        _ if field(key, "SP_RATELIM") == Some("AGE") => Since,
        _ if matches!(field(key, "SP_RATELIM"), Some("5H_MIN" | "7D_MIN")) => CountdownMinutes,
        _ => match field(key, "SP_DWARF")? {
            "MIN" | "WALL" | "FUSE" => SinceIn(60),
            "LEASE" => LeaseMinutes,
            "QUIET" => Since,
            _ => return None,
        },
    })
}

fn epoch(value: &str) -> Option<i64> {
    value.bytes().all(|b| b.is_ascii_digit()).then(|| value.parse::<i64>().ok()).flatten().filter(|t| *t >= EPOCH_FLOOR)
}

fn row_word(value: &str, n: usize, now: i64) -> Option<String> {
    let mut start = 0;
    for _ in 0..n {
        start += value[start..].find(' ')?;
        start += value[start..].find(|c| c != ' ')?;
    }
    let end = value[start..].find(' ').map_or(value.len(), |i| start + i);
    let t = epoch(&value[start..end])?;
    Some(format!("{}{:<4}{}", &value[..start], age((now - t).max(0)), &value[end..]))
}

fn dwells(value: &str, now: i64) -> String {
    let mut parts = value.split("(@");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        match part.split_once(')').and_then(|(at, rest)| Some((epoch(at)?, rest))) {
            Some((at, rest)) => {
                let secs = now - at;
                let dwell = if secs >= 3600 { format!("{}h", secs / 3600) } else { format!("{}m", secs / 60) };
                out.push_str(&format!("({dwell}){rest}"));
            }
            None => out.push_str(&format!("(@{part}")),
        }
    }
    out
}

/// `value` as today's age text for `key` at `now`.
pub fn age_form(key: &str, value: &str, now: i64) -> String {
    let rendered = shape(key).and_then(|shape| match shape {
        Shape::Word(n) => row_word(value, n, now),
        Shape::Mail => {
            let (at, rest) = value.split_once('|')?;
            Some(format!("{}|{rest}", now - epoch(at)?))
        }
        Shape::Pairs => Some(
            value
                .split_whitespace()
                .map(|pair| match pair.split_once('=').and_then(|(id, at)| Some((id, epoch(at)?))) {
                    Some((id, at)) => format!("{id}={}", now - at),
                    None => pair.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
        Shape::Dwells => Some(dwells(value, now)),
        _ => {
            let t = epoch(value)?;
            Some(match shape {
                Shape::Since => (now - t).to_string(),
                Shape::SinceFloored => (now - t).max(0).to_string(),
                Shape::SinceIn(unit) => ((now - t) / unit).to_string(),
                Shape::Until => (t - now).max(0).to_string(),
                Shape::CountdownMinutes => ((t - now) / 60).max(0).to_string(),
                Shape::LeaseMinutes => ((t - now) / 60).to_string(),
                Shape::Short => age((now - t).max(0)),
                Shape::ShortOrNow if now - t < 90 => "now".to_string(),
                Shape::ShortOrNow => age(now - t),
                Shape::Word(_) | Shape::Mail | Shape::Pairs | Shape::Dwells => return None,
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
            ("SP_LC_STALE_S", ago(14), "14"),
            ("SP_CAPACITY_LEFT", ahead(595), "595"),
            ("SP_RATELIM_5H_MIN", ahead(3_600), "60"),
            ("SP_RATELIM_7D_MIN", ago(90), "0"),
            ("SP_SENT_FAILED_AGE_M", ago(600), "10"),
            ("SP_UNSENT_OLDEST_H", ago(7_300), "2"),
            ("SP_CLOSED_STRANDED_OLDEST_H", ago(441 * 3600), "441"),
            ("SP_FUNNEL_CERT_AGE", ago(30), "now"),
            ("SP_FUNNEL_RED_AGE", ago(7_300), "2h"),
            ("SP_QUEUE_BATCH_AGE", ago(180), "3m"),
            ("SP_DWARF0_MIN", ago(1_100), "18"),
            ("SP_DWARF12_LEASE", ago(130), "-2"),
            ("SP_DWARF3_QUIET", ago(8), "8"),
            ("SP_ADM_GATE_OLDEST", ago(12), "12"),
        ] {
            assert_eq!(age_form(key, &stored, NOW), shown, "{key}");
        }
        assert_eq!(age_form("SP_TSD_WHERE", &format!("WORKING 3 (@{}) \u{b7} REWORK 1 (@{})", ago(720), ago(7_300)), NOW), "WORKING 3 (12m) \u{b7} REWORK 1 (2h)");
        assert_eq!(age_form("SP_EVENT0", &format!("{} builder  claimed sp-a", ago(25)), NOW), "25s  builder  claimed sp-a");
        assert_eq!(age_form("SP_INFLOW12", &format!("{} task     P2 sp-b title", ago(2_220)), NOW), "37m  task     P2 sp-b title");
        assert_eq!(age_form("SP_AWAITING0", &format!("sp-gate    {} gate overdue", ago(7_200)), NOW), "sp-gate    2h   gate overdue");
        assert_eq!(age_form("SP_MAIL0", &format!("{}|NEW|hi|there", ago(60)), NOW), "60|NEW|hi|there");
        assert_eq!(age_form("SP_MAIL4", &format!("{}|READ|hi", ago(60)), NOW), "60|READ|hi");
        assert_eq!(age_form("SP_BATCHED_STRANDED_AGES", &format!("sp-a={} sp-b={}", ago(360), ago(5)), NOW), "sp-a=360 sp-b=5");
    }

    #[test_id(t0ie1dh)]
    #[test]
    fn each_accounts_indexed_rate_limit_keys_read_as_the_unindexed_ones_do() {
        assert_eq!(age_form("SP_RATELIM1_AGE", &(NOW - 5).to_string(), NOW), "5");
        assert_eq!(age_form("SP_RATELIM0_7D_MIN", &(NOW + 3_600).to_string(), NOW), "60");
        assert_eq!(age_form("SP_RATELIM1_5H_MIN", "-", NOW), "-");
        assert_eq!(age_form("SP_RATELIM1_ACCT", "builder2", NOW), "builder2");
    }

    #[test_id(t0y1tol)]
    #[test]
    fn a_value_that_is_not_a_time_and_a_key_that_holds_no_age_pass_through() {
        for (key, value) in [("SP_MAIL_OLDEST_AGE", "-"), ("SP_DWARF0_FUSE", "?"), ("SP_RATELIM_AGE", "?"), ("SP_FUNNEL_DONE_AGE", ""), ("SP_QUEUE_BATCH_AGE", "0"), ("SP_CAPACITY_LEFT", "0"), ("SP_EVENT0", "?    builder x"), ("SP_ACCEPT_AT", "1800000000"), ("SP_GP_PASS_AT", "1800000000"), ("SP_AWAITING_N", "1"), ("SP_MAIL_N", "5"), ("SP_DWARF0_BEAD", "sp-a")] {
            assert_eq!(age_form(key, value, NOW), value, "{key}");
        }
    }

    #[test_id(td2kb12)]
    #[test]
    fn the_loop_times_come_from_the_scheduler_and_replace_any_the_file_holds() {
        let reply = r#"{"tasks":[{"name":"sentinel-pass","last_fired_at":1799999995000},{"name":"persona.ops","last_fired_at":null}]}"#;
        let out = with_loop_pulse("SP_SENTINEL_AGE='7'\nSP_X='1'\n", Some(reply));
        assert_eq!(out, "SP_X='1'\nSP_SENTINEL_AGE='1799999995'\nSP_OPS_AGE='?'\nSP_HEIMDALL_AGE='?'\n");
        assert!(with_loop_pulse("", None).contains("SP_SENTINEL_AGE='?'"));
    }

    #[test_id(t3m9wp4)]
    #[test]
    fn the_goodput_wake_is_the_overdue_seconds_of_the_tasks_earliest_owed_wake() {
        let at = |row: &str| with_goodput_wake("SP_GP_OVERDUE='9'\nSP_X='1'\n", Some(&format!(r#"{{"tasks":[{row}]}}"#)), NOW);
        assert_eq!(at(r#"{"name":"reconcile.goodput","next_due_at":null}"#), "SP_X='1'\nSP_GP_PASS_AT='?'\nSP_GP_OVERDUE='0'\n");
        assert!(at(&format!(r#"{{"name":"reconcile.goodput","next_due_at":{}}}"#, (NOW - 200) * 1000)).contains("SP_GP_OVERDUE='200'"));
        assert!(at(r#"{"name":"other"}"#).contains("SP_GP_OVERDUE='?'"));
        assert!(with_goodput_wake("", None, NOW).contains("SP_GP_OVERDUE='?'"));
    }

    #[test_id(tw3p8ka)]
    #[test]
    fn the_pass_age_counts_from_the_tasks_last_observe_whatever_the_content_holds() {
        let at = |row: &str| with_goodput_wake("SP_GP_PASS_AT='1000000000'\nSP_X='1'\n", Some(&format!(r#"{{"tasks":[{row}]}}"#)), NOW);
        let seen = at(&format!(r#"{{"name":"reconcile.goodput","observed_at":{}}}"#, (NOW - 30) * 1000));
        assert_eq!(seen.matches("SP_GP_PASS_AT=").count(), 1, "{seen}");
        assert!(seen.contains(&format!("SP_GP_PASS_AT='{}'", NOW - 30)), "{seen}");
        assert!(at(r#"{"name":"reconcile.goodput"}"#).contains("SP_GP_PASS_AT='?'"));
        assert!(with_goodput_wake("SP_GP_PASS_AT='1000000000'\n", None, NOW).contains("SP_GP_PASS_AT='?'"));
    }

    #[test_id(tsa8nyj)]
    #[test]
    fn a_reply_of_only_the_requested_tasks_gives_the_same_view_as_a_full_status() {
        let row = |name: &str| format!(r#"{{"name":"{name}","next_due_at":{},"last_fired_at":{},"observed_at":{}}}"#, (NOW - 9) * 1000, (NOW - 40) * 1000, (NOW - 30) * 1000);
        let wanted = reply_tasks().iter().map(|t| row(t)).collect::<Vec<_>>().join(",");
        let named = format!(r#"{{"at":{},"tasks":[{wanted}]}}"#, NOW * 1000);
        let full = format!(r#"{{"at":{},"tasks":[{},{wanted}],"classes":[]}}"#, NOW * 1000, row("unrelated"));
        let content = "SP_AT='1000000000'\n";
        assert_eq!(with_scheduler(content, Some(&named), NOW), with_scheduler(content, Some(&full), NOW));
        let (view, age) = with_scheduler(content, Some(&named), NOW);
        assert_eq!(age, Some(9));
        assert!(!view.contains("'?'"), "every task the view reads is in the requested set: {view}");
    }

    #[test_id(t8dqjn2)]
    #[test]
    fn a_live_view_takes_the_writers_age_and_the_loop_times_from_one_reply() {
        let reply = format!(r#"{{"tasks":[{{"name":"cockpit-tier-5s","next_due_at":{}}},{{"name":"sentinel-pass","last_fired_at":{}}}]}}"#, (NOW - 3) * 1000, (NOW - 40) * 1000);
        let (content, age) = with_scheduler("SP_AT='1000000000'\n", Some(&reply), NOW);
        assert_eq!(age, Some(3));
        assert!(content.contains("SP_GP_OVERDUE='?'"), "no goodput row in the reply: {content}");
        let idle = r#"{"tasks":[{"name":"cockpit-tier-5s","next_due_at":null,"last_fired_at":1}]}"#;
        assert_eq!(with_scheduler("", Some(idle), NOW).1, Some(0), "a writer owed no wake is idle, not late");
        assert_eq!(crate::health::model::Snapshot::parse_at(&content, NOW).get("SP_SENTINEL_AGE"), Some("40"));
        assert_eq!(with_scheduler("", None, NOW).1, None);
    }
}
