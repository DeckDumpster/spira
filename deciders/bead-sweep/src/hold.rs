//! The review date a manual hold carries, as `bead::hold_review` reads it; the row's parity test
//! holds the two to the same answers.

/// The epoch second a `review-by:<date | instant> <text>` hold falls due, and its text.
/// A bare date is due at the end of that UTC day.
pub fn review(reason: &str) -> Option<(i64, String)> {
    let rest = reason.strip_prefix("review-by:")?;
    let (token, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let due = review_due(token)?;
    Some((due, tail.trim_start().chars().take(70).collect()))
}

/// When the manual hold a row stands under is due for review, and its text: from the row's own
/// reason, else from the detail the hold was raised with.
pub fn hold_review_of(
    holds: &[String],
    reason: &str,
    raised: Option<&str>,
) -> Option<(i64, String)> {
    if !holds.iter().any(|h| h == "manual") {
        return None;
    }
    review(reason).or_else(|| raised.and_then(review))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// An instant `YYYY-MM-DDTHH:MM:SSZ`, or a bare date due at the end of that UTC day.
fn review_due(token: &str) -> Option<i64> {
    let b = token.as_bytes();
    let instant = match b.len() {
        10 => false,
        20 => true,
        _ => return None,
    };
    let punctuated = |i: usize| match i {
        4 | 7 => Some(b'-'),
        10 => Some(b'T'),
        13 | 16 => Some(b':'),
        19 => Some(b'Z'),
        _ => None,
    };
    if !(0..b.len()).all(|i| punctuated(i).map_or(b[i].is_ascii_digit(), |p| b[i] == p)) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| token[r].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if y < 1 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    if !instant {
        return Some((days_from_civil(y, m, 1) + d) * 86_400);
    }
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
}
