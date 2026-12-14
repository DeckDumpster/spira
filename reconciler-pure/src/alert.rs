//! Which three classes an operator escalation is allowed to name.

/// The three classes an operator escalation may name (law-escalate-decisions-not-problems,
/// amended 2026-09-25 to add DESTRUCTIVE). Anything else is refused by construction —
/// [`classify_escalation`] returns `None` and the caller routes the ask back to the
/// Concierge instead of the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationClass {
    Permissions,
    Policy,
    Destructive,
}

pub fn classify_escalation(label: &str) -> Option<EscalationClass> {
    match label.trim().to_ascii_lowercase().as_str() {
        "permissions" => Some(EscalationClass::Permissions),
        "policy" => Some(EscalationClass::Policy),
        "destructive" => Some(EscalationClass::Destructive),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tka7ila)]
    #[test]
    fn classify_escalation_accepts_exactly_the_three_named_classes() {
        assert_eq!(
            classify_escalation("permissions"),
            Some(EscalationClass::Permissions)
        );
        assert_eq!(classify_escalation("policy"), Some(EscalationClass::Policy));
        assert_eq!(
            classify_escalation("destructive"),
            Some(EscalationClass::Destructive)
        );
    }

    #[test_id(tjsk1jb)]
    #[test]
    fn classify_escalation_is_case_and_whitespace_insensitive() {
        assert_eq!(
            classify_escalation(" Permissions \n"),
            Some(EscalationClass::Permissions)
        );
        assert_eq!(classify_escalation("POLICY"), Some(EscalationClass::Policy));
    }

    // law-a-control-that-cannot-check-must-refuse, applied to the operator path itself:
    // anything not one of the three named classes is refused by construction, not passed
    // through on a best-effort guess.
    #[test_id(t3eyzlv)]
    #[test]
    fn classify_escalation_refuses_everything_else() {
        for label in [
            "urgent",
            "queue-stall",
            "",
            "permission",
            "destructive action",
            "tech-debt",
        ] {
            assert_eq!(classify_escalation(label), None, "must refuse: {label}");
        }
    }
}
