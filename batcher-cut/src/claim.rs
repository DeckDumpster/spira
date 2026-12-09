//! Which active `test:<id>` rows a member claims: a change to the body of the test the row names.

use spira_lint::rust_test::{test_body, test_sites};

/// One side of a member's diff: the `.rs` files it touches, as (path, bytes).
pub type Files = [(String, Vec<u8>)];

fn body_of(files: &Files, id: &str) -> Option<Vec<u8>> {
    files.iter().find_map(|(_, src)| {
        let site = test_sites(src)
            .into_iter()
            .find(|s| s.id.as_deref() == Some(id))?;
        test_body(src, &site)
    })
}

/// The `test:<id>` rows among `rows` whose test's body differs between `base` and `tip`. A test
/// found on only one side (stamped or removed by the member) claims nothing, and a body that is
/// byte-identical wherever the fn moved or whatever it was renamed to claims nothing.
pub fn claimed_rows(rows: &[String], base: &Files, tip: &Files) -> Vec<String> {
    rows.iter()
        .filter(|row| {
            let Some(id) = row.strip_prefix("test:") else {
                return false;
            };
            matches!((body_of(base, id), body_of(tip, id)), (Some(b), Some(t)) if b != t)
        })
        .cloned()
        .collect()
}

