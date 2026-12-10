//! UTC time as text, the way the sweep has always said it.

/// `date -u +%Y-%m-%dT%H:%M:%SZ` for an arbitrary epoch — used both for `log()` and for the
/// several timestamp fields the sweep renders the same way.
pub fn fmt_iso(epoch_secs: i64) -> String {
    // A tiny civil-from-days calculation (Howard Hinnant's algorithm) so this crate needs no
    // chrono dependency for what is, everywhere it is used, UTC-only formatting.
    let z = epoch_secs.div_euclid(86400);
    let secs_of_day = epoch_secs.rem_euclid(86400);
    let (h, m, s) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    let z2 = z + 719468;
    let era = if z2 >= 0 { z2 } else { z2 - 146096 } / 146097;
    let doe = (z2 - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i64;
    let m_ = (if mp < 10 { mp + 3 } else { mp - 9 }) as i64;
    let year = if m_ <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", year, m_, d, h, m, s)
}

/// `date -u +%Y%m%dT%H%M%SZ` — the compact form lapse-record filenames sort chronologically
/// by (sp-fhzib): same instant as `fmt_iso`, punctuation stripped.
pub fn fmt_compact(epoch_secs: i64) -> String {
    fmt_iso(epoch_secs).replace(['-', ':'], "")
}
