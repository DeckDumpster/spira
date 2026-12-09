//! The mail a watchd row sent with `mail send <mailbox> --from … --subject … --kind …` and a
//! `## <Kind>\n<line>` body, as one effect input and one in-process runner on `mail::cmds::send`.
//! `operator.note` and `concierge_note` fix their kind and From, so neither can carry these.

pub use task_kernel::alert::Alert;

use crate::Effects;

/// Sends `input` (an [`Alert`]) under the service's mail environment, without a tracking bead.
pub fn send(e: &Effects, input: &str) -> Result<String, String> {
    let a: Alert = serde_json::from_str(input).map_err(|e| format!("alert: bad input: {e}"))?;
    if a.subject.trim().is_empty() || a.mailbox.is_empty() {
        return Err("alert: an empty subject or mailbox is refused".into());
    }
    let env = e
        .concierge_mail
        .as_deref()
        .ok_or("no mail environment configured")?;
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
