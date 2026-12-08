/// Rune x verb for `identity-login-code`: the pilgrim and nobody else; an unknown or empty
/// rune is refused.
pub fn allows_login_code(rune: &str) -> bool {
    rune == "pilgrim"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(txpgwkb)]
    #[test]
    fn login_code_is_allowed_to_pilgrim_only() {
        assert!(allows_login_code("pilgrim"));
        for f in [
            "builder",
            "groomer",
            "concierge",
            "czar",
            "ops",
            "mender",
            "batcher",
            "warden",
            "spike",
            "mimir",
            "",
            "Pilgrim",
        ] {
            assert!(!allows_login_code(f), "{f}");
        }
    }
}
