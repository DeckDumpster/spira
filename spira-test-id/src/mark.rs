//! The reason that marks a test as needing nested containers, a plain module so a test can include it.

pub const NESTED_CONTAINERS: &str = "needs nested containers";

/// The module a marked test is listed under: `…::<name>::needs_nested_containers::<id>`.
pub const MODULE: &str = "needs_nested_containers";

/// Whether an `#[ignore = "<reason>"]` is the mark; an error when it is close to the mark and not it.
pub fn marks(reason: &str) -> Result<bool, String> {
    if reason == NESTED_CONTAINERS {
        return Ok(true);
    }
    let lower = reason.to_ascii_lowercase();
    if lower.contains("nested") || lower.contains("container") {
        return Err(format!(
            "the ignore reason {reason:?} is close to {NESTED_CONTAINERS:?} but is not it: a test that needs nested containers is marked #[ignore = {NESTED_CONTAINERS:?}] and nothing else is"
        ));
    }
    Ok(false)
}
