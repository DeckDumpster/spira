//! `mend-watch --times`: the world runs no mend, so it has no mend times.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["mend-watch", "--times"] = argv else {
        return None;
    };
    Some(Ok(String::new()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tbmdhul)]
    #[test]
    fn the_times_are_empty_and_what_was_seen_is_refused() {
        assert_eq!(told(&["mend-watch", "--times"]), Ok(String::new()));
        assert!(told(&["mend-watch", "--seen", "f"]).is_err_and(|why| why.contains("not modelled")));
    }
}
