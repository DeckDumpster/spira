//! A point of an edda: a store change number, or a time that stands for the first change at
//! or after it.

use jiff::{civil, tz::TimeZone, Timestamp};

#[derive(Debug, PartialEq, Eq)]
pub enum Point {
    Change(u64),
    /// Seconds since the epoch.
    Time(u64),
}

pub fn point(s: &str, tz: &TimeZone, today: civil::Date) -> Result<Point, String> {
    if let Ok(n) = s.parse::<u64>() {
        return Ok(Point::Change(n));
    }
    let secs = |t: Timestamp| {
        u64::try_from(t.as_second())
            .map(Point::Time)
            .map_err(|_| format!("{s}: before 1970"))
    };
    if let Ok(t) = s.parse::<Timestamp>() {
        return secs(t);
    }
    // A date and time is tried first: the time parser would take one and drop its date.
    let local = s
        .parse::<civil::DateTime>()
        .or_else(|_| s.parse::<civil::Time>().map(|t| today.to_datetime(t)))
        .map_err(|_| format!("{s:?} is neither a store change number nor a time"))?;
    let zoned = local
        .to_zoned(tz.clone())
        .map_err(|e| format!("{s}: {e}"))?;
    secs(zoned.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(t3wdj2e)]
    #[test]
    fn a_point_is_a_change_number_or_a_time_on_the_day_it_names() {
        let day = civil::date(2030, 1, 9);
        let at = |s: &str| point(s, &TimeZone::UTC, day);
        assert_eq!(at("7624128"), Ok(Point::Change(7624128)));
        assert_eq!(at("2030-01-02 09:00"), Ok(Point::Time(1_893_574_800)));
        assert_eq!(at("09:00"), Ok(Point::Time(1_893_574_800 + 7 * 86_400)));
        assert_eq!(
            at("2030-01-02T01:00:00-08:00"),
            Ok(Point::Time(1_893_574_800))
        );
        assert!(at("yesterday").is_err());
    }
}
