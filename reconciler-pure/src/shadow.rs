//! The kill switch: which invariant kinds are judged and recorded but not acted on.

/// The kind of an invariant key: everything before the first `:` (`disk:/var` is kind `disk`).
pub fn kind_of(key: &str) -> &str {
    key.split(':').next().unwrap_or(key)
}

/// True when the kill switch names this kind. `*` names every kind. A shadowed kind is
/// observed and recorded but its remedy does not run.
pub fn is_shadowed(shadow_kinds: &[String], kind: &str) -> bool {
    shadow_kinds.iter().any(|k| k == "*" || k == kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tefk53a)]
    #[test]
    fn kind_is_the_key_prefix() {
        assert_eq!(kind_of("disk:/var"), "disk");
        assert_eq!(kind_of("release"), "release");
    }

    #[test_id(tv9we0s)]
    #[test]
    fn the_kill_switch_names_kinds_or_everything() {
        let some = vec!["disk".to_string()];
        assert!(is_shadowed(&some, "disk"));
        assert!(!is_shadowed(&some, "units-timer"));
        assert!(is_shadowed(&["*".to_string()], "units-timer"));
        assert!(!is_shadowed(&[], "disk"));
    }
}
