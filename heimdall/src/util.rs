//! The clock and the trimming of a store answer.

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `json_only`: drop anything before the first line starting with `[` or `{` — bd's own
/// warnings can precede its JSON payload on stdout.
pub fn json_only(text: &str) -> String {
    let mut out = Vec::new();
    let mut on = false;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if !on && (t.starts_with('[') || t.starts_with('{')) {
            on = true;
        }
        if on {
            out.push(l);
        }
    }
    out.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tdcntjb)]
    #[test]
    fn json_only_drops_a_warning_banner() {
        assert_eq!(json_only("warning: noise\n{\"a\":1}\n"), "{\"a\":1}\n");
    }

    #[test_id(trp97ae)]
    #[test]
    fn json_only_passes_clean_json_through() {
        assert_eq!(json_only("[1,2]\n"), "[1,2]\n");
    }

    #[test_id(tt535uk)]
    #[test]
    fn json_only_empty_when_nothing_matches() {
        assert_eq!(json_only("just text\nmore text\n"), "");
    }
}
