//! `work-request list --state queued|running`: the world files no work requests.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["work-request", "list", "--state", "queued" | "running"] = argv else {
        return None;
    };
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t3zwfmz)]
    #[test]
    fn no_request_is_queued_or_running_and_another_listing_is_refused() {
        for state in ["queued", "running"] {
            assert_eq!(
                told(&["work-request", "list", "--state", state]),
                Ok("[]".to_string())
            );
        }
        assert!(told(&["work-request", "list", "--state", "done"])
            .is_err_and(|why| why.contains("not modelled")));
    }
}
