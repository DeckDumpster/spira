use crate::effects::operator_mail;

/// Mails the operator the deploy verdict `input` holds, folded into a digest.
pub fn operator_note(env: Option<&mail::env::Env>, input: &str) -> Result<String, String> {
    let note: super::Note =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    operator_mail(
        env,
        "Deploy Verdict <deploy-verdict@spira>",
        &note.subject,
        &note.body,
        true,
    )
    .inspect_err(|_| eprintln!("deploy.verdict: operator mail failed for: {}", note.subject))
}
