//! The mail a watchd row sent, as one effect input; `send` runs `mail::cmds::send`. `operator.note`
//! and `concierge_note` fix their kind and From, so neither can carry these.

use task_kernel::alert::Alert;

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
