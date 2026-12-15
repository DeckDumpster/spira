//! Identifier rules of an installation.

/// Whether `p` can be an item id prefix: non-empty ASCII letters, digits and `_`, never a
/// hyphen, which separates the prefix from the rest of the id.
pub fn valid_id_prefix(p: &str) -> bool {
    !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// This process's real user id.
pub fn current_uid() -> u32 {
    // SAFETY: getuid(2) takes no arguments, cannot fail, and touches no memory of ours.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tfwx2pm)]
    #[test]
    fn an_id_prefix_is_letters_digits_and_underscore_never_a_hyphen() {
        assert!(valid_id_prefix("sp"));
        assert!(valid_id_prefix("Ab_9"));
        for bad in ["", "sp-x", "s p", "é"] {
            assert!(!valid_id_prefix(bad), "{bad:?}");
        }
    }
}
