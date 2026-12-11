//! Epoch seconds as a UTC stamp, computed here so a judgement can name an instant without a clock.

/// `YYYY-MM-DDTHH:MM:SSZ` for a UTC epoch-seconds value.
pub fn iso_of(secs: u64) -> String {
    let days = (secs / 86_400) as i64 + 719_468;
    let rem = secs % 86_400;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The epoch seconds of a UTC `YYYY-MM-DDTHH:MM:SS` stamp (any fraction or zone suffix is ignored); `None` when it is not one.
pub fn epoch_of_iso(iso: &str) -> Option<u64> {
    let b = iso.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> { iso.get(from..to)?.parse().ok() };
    if b.len() < 19
        || !matches!(
            (b[4], b[7], b[10], b[13], b[16]),
            (b'-', b'-', b'T' | b' ', b':', b':')
        )
    {
        return None;
    }
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    use super::iso_of;

    #[test_id(tjz3ydi)]
    #[test]
    fn epoch_seconds_read_as_a_utc_stamp_across_leap_days_and_centuries() {
        assert_eq!(iso_of(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_of(1_709_164_799), "2024-02-28T23:59:59Z");
        assert_eq!(iso_of(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(iso_of(951_782_400 + 5), "2000-02-29T00:00:05Z");
        assert_eq!(iso_of(4_102_444_799), "2099-12-31T23:59:59Z");
        assert_eq!(iso_of(4_107_542_400), "2100-03-01T00:00:00Z");
        assert_eq!(iso_of(86_400 * 365 + 3_661), "1971-01-01T01:01:01Z");
    }
}
