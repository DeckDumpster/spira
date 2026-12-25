//! `OnCalendar=`: when a timer next elapses, in the host's own time zone.

/// Which values of one field match; none given is every one.
type Field = Option<Vec<i32>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calendar {
    /// Sunday is 0.
    weekdays: Field,
    date: [Field; 3],
    time: [Vec<i32>; 3],
}

const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
/// No calendar the harness uses is quiet for longer.
const LOOK_DAYS: i64 = 366 * 5;

fn field(s: &str, low: i32, high: i32) -> Option<Field> {
    if s == "*" {
        return Some(None);
    }
    let mut out = Vec::new();
    for part in s.split(',') {
        let (span, step) = match part.split_once('/') {
            Some((a, b)) => (a, Some(b.parse::<i32>().ok().filter(|n| *n > 0)?)),
            None => (part, None),
        };
        let number = |n: &str| n.parse::<i32>().ok().filter(|n| (low..=high).contains(n));
        let (from, to) = match span.split_once("..") {
            Some((a, b)) => (number(a)?, number(b)?),
            None if span == "*" => (low, high),
            None => (
                number(span)?,
                if step.is_some() { high } else { number(span)? },
            ),
        };
        out.extend((from..=to).step_by(step.unwrap_or(1) as usize));
    }
    out.sort_unstable();
    out.dedup();
    Some(Some(out))
}

fn weekdays(s: &str) -> Option<Vec<i32>> {
    let day = |d: &str| {
        let d = d.to_ascii_lowercase();
        DAYS.iter().position(|n| d.starts_with(n)).map(|n| n as i32)
    };
    let mut out = Vec::new();
    for part in s.split(',') {
        match part.split_once("..") {
            Some((a, b)) => {
                let (mut at, end) = (day(a)?, day(b)?);
                out.push(at);
                while at != end {
                    at = (at + 1) % 7;
                    out.push(at);
                }
            }
            None => out.push(day(part)?),
        }
    }
    Some(out)
}

impl Calendar {
    pub fn parse(s: &str) -> Option<Calendar> {
        let whole = match s {
            "minutely" => "*-*-* *:*:00",
            "hourly" => "*-*-* *:00:00",
            "daily" => "*-*-* 00:00:00",
            "weekly" => "Mon *-*-* 00:00:00",
            "monthly" => "*-*-01 00:00:00",
            other => other,
        };
        let mut c = Calendar {
            weekdays: None,
            date: [None, None, None],
            time: [vec![0], vec![0], vec![0]],
        };
        for word in whole.split_whitespace() {
            if word.contains(':') {
                let highest = [23, 59, 59];
                let parts: Vec<&str> = word.split(':').collect();
                if !(2..=3).contains(&parts.len()) {
                    return None;
                }
                for (i, p) in parts.iter().enumerate() {
                    let f = field(p, 0, highest[i])?;
                    c.time[i] = f.unwrap_or_else(|| (0..=highest[i]).collect());
                }
            } else if word.contains('-') {
                let parts: Vec<&str> = word.split('-').collect();
                let [y, m, d] = parts[..] else { return None };
                c.date = [field(y, 1970, 9999)?, field(m, 1, 12)?, field(d, 1, 31)?];
            } else {
                c.weekdays = Some(weekdays(word)?);
            }
        }
        Some(c)
    }

    /// The first elapse after `after`, both in seconds since the epoch.
    pub fn next(&self, after: i64) -> Option<i64> {
        let today = local(after)?;
        for ahead in 0..LOOK_DAYS {
            // Noon, which no change of the clocks moves to another day.
            let mut day = today;
            day.tm_mday += ahead as libc::c_int;
            (day.tm_hour, day.tm_min, day.tm_sec, day.tm_isdst) = (12, 0, 0, -1);
            let day = local(epoch(day))?;
            let is = |f: &Field, v: i32| f.as_ref().is_none_or(|f| f.contains(&v));
            if !is(&self.weekdays, day.tm_wday)
                || !is(&self.date[0], day.tm_year + 1900)
                || !is(&self.date[1], day.tm_mon + 1)
                || !is(&self.date[2], day.tm_mday)
            {
                continue;
            }
            for h in &self.time[0] {
                for m in &self.time[1] {
                    for s in &self.time[2] {
                        let mut at = day;
                        (at.tm_hour, at.tm_min, at.tm_sec, at.tm_isdst) = (*h, *m, *s, -1);
                        let at = epoch(at);
                        if at > after {
                            return Some(at);
                        }
                    }
                }
            }
        }
        None
    }
}

fn local(at: i64) -> Option<libc::tm> {
    // SAFETY: plain data, valid zeroed; both pointers are to this frame's own.
    unsafe {
        let mut out: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&at, &mut out).is_null()).then_some(out)
    }
}

fn epoch(mut t: libc::tm) -> i64 {
    // SAFETY: the pointer is to this frame's own.
    unsafe { libc::mktime(&mut t) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(at: i64) -> (i32, i32, i32, i32) {
        let t = local(at).unwrap();
        (t.tm_wday, t.tm_hour, t.tm_min, t.tm_sec)
    }

    #[test_id(tmti2lj)]
    #[test]
    fn the_harnesses_own_calendars_elapse_when_they_say() {
        let c = Calendar::parse("*-*-* 02,14:35:00").unwrap();
        let first = c.next(1_800_000_000).unwrap();
        let second = c.next(first).unwrap();
        let hours: Vec<i32> = [first, second].iter().map(|t| said(*t).1).collect();
        assert!(hours == [2, 14] || hours == [14, 2], "{hours:?}");
        assert!(second - first <= 13 * 3600);
        let c = Calendar::parse("Sun *-*-* 04:50:00").unwrap();
        let at = c.next(1_800_000_000).unwrap();
        assert_eq!(said(at), (0, 4, 50, 0));
        assert!(at - 1_800_000_000 <= 7 * 86_400 + 3_600);
        assert_eq!(said(c.next(at).unwrap()), (0, 4, 50, 0));
    }

    #[test_id(tlvtuzm)]
    #[test]
    fn steps_ranges_and_words_are_read_and_nonsense_is_not() {
        let c = Calendar::parse("Mon..Fri *:0/15").unwrap();
        assert_eq!(c.time[1], [0, 15, 30, 45]);
        assert_eq!(c.weekdays, Some(vec![1, 2, 3, 4, 5]));
        assert_eq!(Calendar::parse("daily"), Calendar::parse("*-*-* 00:00"));
        for bad in ["25:00", "Someday", "*-*", "*-*-* 1:2:3:4", "*-13-* 00:00"] {
            assert_eq!(Calendar::parse(bad), None, "{bad}");
        }
    }
}
