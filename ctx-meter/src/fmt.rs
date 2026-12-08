//! Duration and clock-time formats.

/// Minutes as the coarsest unit that still says something: `48m`, `1h20m`, `3d`.
pub fn dur(minutes: f64) -> String {
    let m = (minutes.round_ties_even() as i64).max(0);
    if m < 60 {
        return format!("{m}m");
    }
    let (h, mm) = (m / 60, m % 60);
    if h < 24 {
        return if mm > 0 {
            format!("{h}h{mm}m")
        } else {
            format!("{h}h")
        };
    }
    let (d, hh) = (h / 24, h % 24);
    if hh > 0 {
        format!("{d}d{hh}h")
    } else {
        format!("{d}d")
    }
}

/// `HH:MM` in the process's local time zone.
pub fn local_hhmm(epoch: i64) -> String {
    let t = epoch as libc::time_t;
    // SAFETY: localtime_r writes only into `tm`, a zeroed plain struct this frame owns.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t6hzk5u)]
    #[test]
    fn durations_use_the_coarsest_unit_that_still_says_something() {
        for (m, want) in [
            (-5.0, "0m"),
            (47.6, "48m"),
            (0.5, "0m"),
            (1.5, "2m"),
            (60.0, "1h"),
            (80.0, "1h20m"),
            (1440.0, "1d"),
            (1500.0, "1d1h"),
        ] {
            assert_eq!(dur(m), want, "{m}");
        }
    }
}
