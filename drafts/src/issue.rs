//! What the intake trusts of a GitHub issue.

pub mod epic;

/// The intake's mark of a trusted author. `github-untrusted:` does not start with it.
pub const TRUSTED_PREFIX: &str = "github:";

pub fn trusted_ref(external_ref: &str) -> bool {
    external_ref.starts_with(TRUSTED_PREFIX)
}
