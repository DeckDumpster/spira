//! Epoch seconds as civil dates.

use crate::civil::civil;

/// `YYYY-MM-DDTHH:MM:SSZ` for a UTC epoch-seconds value.
pub fn iso8601(secs: u64) -> String {
    let (y, m, d) = civil((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tzsmxc9)]
    #[test]
    fn epoch_seconds_read_as_a_utc_stamp_across_a_leap_day() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_709_164_799), "2024-02-28T23:59:59Z");
        assert_eq!(iso8601(1_709_164_800), "2024-02-29T00:00:00Z");
    }

    #[test_id(tce1mjy)]
    #[test]
    fn a_stamp_zero_pads_every_field_and_rolls_a_year_over() {
        assert_eq!(iso8601(86_400 * 365 + 3_661), "1971-01-01T01:01:01Z");
        assert_eq!(iso8601(1_800), "1970-01-01T00:30:00Z");
        assert_eq!(iso8601(951_782_400 + 5), "2000-02-29T00:00:05Z");
    }
}
