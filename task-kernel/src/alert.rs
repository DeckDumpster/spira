//! A watchd row's mail as the effect its runner sends.

use runtime::event::EffectSpec;

pub use watcher_pure::alert::Alert;

/// An [`Alert`] as the effect whose runner sends it.
pub trait AlertEffect {
    fn effect(&self, name: &str, key: String, deadline_ms: u64) -> EffectSpec;
}

impl AlertEffect for Alert {
    fn effect(&self, name: &str, key: String, deadline_ms: u64) -> EffectSpec {
        EffectSpec::keyed(
            name,
            key,
            serde_json::to_string(self).unwrap_or_default(),
            deadline_ms,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tjlwui8)]
    #[test]
    fn an_alert_is_the_prefixed_line_under_a_capitalised_heading_and_urgent_only_when_asked() {
        let a = Alert::of("box", "watch", "disk", "alert", "full");
        assert_eq!(a.subject, "disk: full");
        assert_eq!(a.body, "## Alert\nfull\n");
        assert!(!a.urgent);
        assert!(a.urgent().urgent);
    }

    #[test_id(tpjbf0y)]
    #[test]
    fn an_alert_effect_carries_the_alert_as_its_input_under_its_key() {
        let spec = Alert::of("box", "watch", "p", "alert", "l").effect("mail", "k1".into(), 5);
        let back: Alert = serde_json::from_str(&spec.input).unwrap();
        assert_eq!(back.mailbox, "box");
    }

    #[test_id(trrpus9)]
    #[test]
    fn an_input_without_an_urgent_field_reads_as_not_urgent() {
        let a: Alert = serde_json::from_str(
            r#"{"mailbox":"m","from":"f","subject":"s","kind":"note","body":"b"}"#,
        )
        .unwrap();
        assert!(!a.urgent);
    }

    #[test_id(tykka9p)]
    #[test]
    fn an_urgent_alert_keeps_its_urgency_through_its_effect_input() {
        let spec =
            Alert::of("box", "watch", "p", "note", "l")
                .urgent()
                .effect("mail", "k".into(), 9);
        let back: Alert = serde_json::from_str(&spec.input).unwrap();
        assert!(back.urgent);
        assert_eq!(
            (spec.name.as_str(), spec.key.as_str(), spec.deadline_ms),
            ("mail", "k", 9)
        );
    }

    #[test_id(tn4w424)]
    #[test]
    fn the_heading_is_the_kind_with_its_first_letter_capitalised() {
        let a = Alert::of("m", "f", "p", "note", "line");
        assert_eq!(a.body, "## Note\nline\n");
        assert_eq!(a.kind, "note");
        assert_eq!(a.subject, "p: line");
    }
}
