//! `gh-closeout pending`: the world opens no forge issue, so none waits to be closed.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["gh-closeout", "pending"] = argv else {
        return None;
    };
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(txkhc38)]
    #[test]
    fn no_closeout_is_pending_and_showing_one_is_refused() {
        assert_eq!(told(&["gh-closeout", "pending"]), Ok("[]".to_string()));
        assert!(told(&["gh-closeout", "show", "b"]).is_err_and(|why| why.contains("not modelled")));
    }
}
