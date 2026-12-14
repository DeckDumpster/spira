//! Whether a Skuld request's source is a GitHub issue the intake trusted. The operator's issue then
//! takes precedence: its drafts file unheld, and the steward and source check only note on them.

use crate::review::review_filed_from;
use crate::source_check::redraft_of;

/// The intake's mark of a trusted author. `github-untrusted:` does not start with it.
pub const TRUSTED_PREFIX: &str = "github:";

/// A request's description and external ref.
pub type Named = (String, String);

pub fn trusted_ref(external_ref: &str) -> bool {
    external_ref.starts_with(TRUSTED_PREFIX)
}

/// Whether the request is issue-sourced by its own ref or its redraft origin's. A filed
/// follow-up's review is sourced by its filer's text, whatever ref it carries.
pub fn sourced(description: &str, external_ref: &str, origin: Option<&Named>) -> bool {
    let filed = |d: &str| review_filed_from(d).is_some();
    if filed(description) || origin.is_some_and(|(d, _)| filed(d)) {
        return false;
    }
    trusted_ref(external_ref) || origin.is_some_and(|(_, r)| trusted_ref(r))
}

/// [`sourced`], reading the redraft origin through `read`.
pub fn sourced_by<E>(
    description: &str,
    external_ref: &str,
    read: impl FnOnce(&str) -> Result<Named, E>,
) -> Result<bool, E> {
    let origin = redraft_of(description).map(read).transpose()?;
    Ok(sourced(description, external_ref, origin.as_ref()))
}

/// The request-metadata key recording which verdicts `item` was noted with.
pub fn noted_key(item: &str) -> String {
    format!("skuld_noted.{item}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqd8e4c)]
    #[test]
    fn only_the_intakes_trusted_ref_makes_a_request_issue_sourced() {
        let origin = |r: &str| Some(("the request".to_string(), r.to_string()));
        assert!(sourced("x", "github:o/r#7", None));
        assert!(sourced(
            "Redraft of: sp-o",
            "",
            origin("github:o/r#7").as_ref()
        ));
        assert!(!sourced("x", "github-untrusted:o/r#7", None));
        assert!(!sourced("Source: words\ngithub:o/r#7", "", None));
        let review = "Review sp-f (\"T\"), a follow-up x filed from sp-b. The follow-up waits on this request.";
        assert!(!sourced(review, "github:o/r#7", None));
        assert!(!sourced(
            "Redraft of: sp-o",
            "github:o/r#7",
            Some(&(review.into(), String::new()))
        ));
    }
}
