//! The mail a watchd row sent, as one effect input; `send` is the in-process runner on
//! `mail::cmds::send`. `operator.note` and `concierge_note` fix their kind and From, so neither
//! can carry these.

pub use task_kernel::alert::Alert;

/// Sends `input` (an [`Alert`]) under the service's mail environment, without a tracking bead.
pub fn send(e: &impl crate::Host, input: &str) -> Result<String, String> {
    let a: Alert = serde_json::from_str(input).map_err(|e| format!("alert: bad input: {e}"))?;
    if a.subject.trim().is_empty() || a.mailbox.is_empty() {
        return Err("alert: an empty subject or mailbox is refused".into());
    }
    let env = e.concierge_mail().ok_or("no mail environment configured")?;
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
}
