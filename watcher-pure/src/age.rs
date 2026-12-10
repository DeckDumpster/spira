//! An age as words.

/// An age in its coarsest non-zero unit, whitespace-free for a whitespace-delimited table. A
/// negative one (a clock that moved backwards, a file from the future) reads as zero.
pub fn format_age(seconds: i64) -> String {
    let s = seconds.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tszajx2)]
    #[test]
    fn an_age_reads_in_its_coarsest_nonzero_unit_and_a_negative_one_as_zero() {
        assert_eq!(
            [-5, 59, 60, 3599, 3600, 86399, 86400].map(format_age),
            ["0s", "59s", "1m", "59m", "1h", "23h", "1d"]
        );
    }
}
