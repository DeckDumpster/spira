//! The wall clock, read in-process — no `date` child.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `YYYY-MM-DDTHH:MM:SSZ`, UTC, the way `date -u +%Y-%m-%dT%H:%M:%SZ` printed it.
pub fn now_iso() -> String {
    iso_of(now_secs())
}

pub use reconciler_pure::clock::{epoch_of_iso, iso_of};

#[cfg(test)]
mod tests {
    use super::{epoch_of_iso, iso_of, now_iso, now_secs};

    #[test_id(tnymlf5)]
    #[test]
    fn a_stamp_reads_back_to_the_epoch_it_was_rendered_from() {
        for secs in [0, 1_793_166_343, 951_782_400, 4_102_444_799] {
            assert_eq!(epoch_of_iso(&iso_of(secs)), Some(secs));
        }
        assert_eq!(
            epoch_of_iso("2026-10-28T05:45:43.123456789Z"),
            Some(1_793_166_343)
        );
        assert_eq!(epoch_of_iso("2026-05-05"), None);
        assert_eq!(epoch_of_iso("not a stamp at all!!"), None);
    }

    #[test_id(tf8ugyq)]
    #[test]
    fn epoch_seconds_render_as_utc() {
        assert_eq!(iso_of(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_of(1_793_166_343), "2026-10-28T05:45:43Z");
    }

    #[test_id(t6iedls)]
    #[test]
    fn the_clock_is_read_without_a_date_program() {
        let (before, iso, after) = (now_secs(), now_iso(), now_secs());
        assert!((iso_of(before)..=iso_of(after)).contains(&iso), "{iso}");
        assert!(before > 1_700_000_000);
    }
}
