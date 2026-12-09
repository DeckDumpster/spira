/// Sends the note `input` holds to the Concierge, under `env`.
pub fn concierge_note(env: Option<&mail::env::Env>, input: &str) -> Result<String, String> {
    let env = env.ok_or("no concierge mail environment configured")?;
    let note: super::Mail =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    let args = mail::cmds::SendArgs {
        mailbox: "concierge",
        from: Some(reconciler_engine::mail::FROM),
        subject: &note.subject,
        kind: "note",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, format!("## Note\n{}\n", note.body))
        .map(|o| o.delivered_path.display().to_string())
        .inspect_err(|_| eprintln!("flow.watch: concierge alert failed for: {}", note.subject))
}
