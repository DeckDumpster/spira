//! An item's notes with who wrote each, and what the intake trusts of an issue.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use sha2::{Digest, Sha256};

pub mod issue;
pub mod notes;

pub use notes::{Flaw, Session, Unreadable};

pub fn is_bead_token(t: &str) -> bool {
    t.strip_prefix("sp-")
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
}

/// The start of the note dwarf/src/teardown.rs writes on a submit; bead cannot depend on dwarf.
pub const HARNESS_SUBMIT_NOTE: &str = "Submitted: work committed on branch";
/// The start of the two-paragraph note teardown writes on a no-progress exit.
pub const HARNESS_NO_PROGRESS_NOTE: &str = "No progress (";

/// The item-metadata key naming the Skuld request an item was drafted from.
pub const DRAFTED_BY_KEY: &str = "drafted_by";

/// The item-metadata key naming the item a fix, remainder or mender item was filed from.
pub const CAME_FROM_KEY: &str = "came_from";

pub fn digest(body: &str) -> String {
    Sha256::digest(body.trim().as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}
