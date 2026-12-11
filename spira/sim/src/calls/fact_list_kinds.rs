//! `fact list --raw --kinds <kinds> --since <secs>`: the world records no facts, so every kind is
//! answered with none.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["fact", "list", "--raw", "--kinds", _, "--since", since] = argv else {
        return None;
    };
    Some(
        since
            .parse::<u64>()
            .map(|_| "[]".to_string())
            .map_err(|e| format!("fact list --since {since}: {e}")),
    )
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t2v03ti)]
    #[test]
    fn every_kind_is_answered_with_no_facts_and_another_shape_is_refused() {
        let asked = ["fact", "list", "--raw", "--kinds", "steward-verdict", "--since", "0"];
        assert_eq!(told(&asked), Ok("[]".to_string()));
        assert!(told(&["fact", "list", "--raw", "--kinds", "k", "--since", "x"]).is_err());
        assert!(told(&["fact", "list", "--ids", "sp-a", "--kinds", "k"])
            .is_err_and(|why| why.contains("not modelled")));
    }
}
