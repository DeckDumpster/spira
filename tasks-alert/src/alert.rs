//! The mail a watchd row sent, as one effect input; `send` is the surfaces program's runner on
//! `mail::cmds::send`. `operator.note` and `concierge_note` fix their kind and From, so neither
//! can carry these.

pub use task_kernel::alert::{Alert, AlertEffect};

/// Sends `input` (an [`Alert`]) under the Concierge's mail environment `env`, without a tracking
/// bead.
pub fn send(env: Option<&mail::env::Env>, input: &str) -> Result<String, String> {
    let a: Alert = serde_json::from_str(input).map_err(|e| format!("alert: bad input: {e}"))?;
    if a.subject.trim().is_empty() || a.mailbox.is_empty() {
        return Err("alert: an empty subject or mailbox is refused".into());
    }
    let env = env.ok_or("no mail environment configured")?;
    let args = mail::cmds::SendArgs {
        mailbox: &a.mailbox,
        from: Some(&a.from),
        subject: &a.subject,
        kind: &a.kind,
        default: "",
        class: "",
        bead: "",
        urgent: a.urgent,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, a.body.clone())
        .map(|o| o.delivered_path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tzm4lm0)]
    #[test]
    fn an_alert_is_the_prefixed_line_under_a_capitalised_heading_and_urgent_only_when_asked() {
        let a = Alert::of("box", "watch", "disk", "alert", "full");
        assert_eq!(a.subject, "disk: full");
        assert_eq!(a.body, "## Alert\nfull\n");
        assert!(!a.urgent);
        assert!(a.urgent().urgent);
    }

    #[test_id(th3ke4p)]
    #[test]
    fn an_alert_effect_carries_the_alert_as_its_input_under_its_key() {
        let spec = Alert::of("box", "watch", "p", "alert", "l").effect("mail", "k1".into(), 5);
        let back: Alert = serde_json::from_str(&spec.input).unwrap();
        assert_eq!(back.mailbox, "box");
    }

    #[test_id(ti5zr2m)]
    #[test]
    fn an_input_without_an_urgent_field_reads_as_not_urgent() {
        let a: Alert = serde_json::from_str(
            r#"{"mailbox":"m","from":"f","subject":"s","kind":"note","body":"b"}"#,
        )
        .unwrap();
        assert!(!a.urgent);
    }

    #[test_id(tqq3hta)]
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

    #[test_id(tuiqvo9)]
    #[test]
    fn the_heading_is_the_kind_with_its_first_letter_capitalised() {
        let a = Alert::of("m", "f", "p", "note", "line");
        assert_eq!(a.body, "## Note\nline\n");
        assert_eq!(a.kind, "note");
        assert_eq!(a.subject, "p: line");
    }
}
