//! The one reader of the timestamps tools and stores write.

/// `YYYY-MM-DDTHH:MM:SS[.fraction][Z|±HH:MM]` as milliseconds since the epoch; any other
/// ending is taken as UTC.
pub fn parse_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let mut rest = s.get(19..)?.trim();
    let mut ms = 0;
    if let Some(r) = rest.strip_prefix('.') {
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        ms = format!("{:0<3.3}", &r[..digits]).parse().ok()?;
        rest = &r[digits..];
    }
    let mut offset = 0;
    if rest.starts_with('+') || rest.starts_with('-') {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let oh = rest.get(1..3)?.parse::<i64>().ok()?;
        let om = rest.get(4..6)?.parse::<i64>().ok()?;
        offset = sign * (oh * 3600 + om * 60);
    }
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + se - offset) * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::parse_ms;
    use spira_test_id::test_id;

    #[test_id(tmatdpw)]
    #[test]
    fn a_stamp_keeps_its_milliseconds_and_its_offset() {
        assert_eq!(parse_ms("1970-01-01T00:00:01Z"), Some(1_000));
        assert_eq!(parse_ms("1970-01-01T00:00:01.5Z"), Some(1_500));
        assert_eq!(parse_ms("1970-01-01T01:00:00.25+01:00"), Some(250));
        assert_eq!(parse_ms("not a time"), None);
    }
}
