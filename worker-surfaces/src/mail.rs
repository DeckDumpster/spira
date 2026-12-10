//! The mail the scheduler's tasks send, delivered in this program through the `mail` crate.

use crate::env::Env;

/// One message under `env`, with no tracking bead unless `bead` names one.
struct Letter<'a> {
    mailbox: &'a str,
    from: &'a str,
    subject: &'a str,
    kind: &'a str,
    default: &'a str,
    class: &'a str,
    bead: &'a str,
    digest: bool,
    body: String,
}

fn send(env: Option<&mail::env::Env>, l: Letter) -> Result<String, String> {
    let env = env.ok_or("no mail environment configured")?;
    let args = mail::cmds::SendArgs {
        mailbox: l.mailbox,
        from: Some(l.from),
        subject: l.subject,
        kind: l.kind,
        default: l.default,
        class: l.class,
        bead: l.bead,
        urgent: false,
        digest: l.digest,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, l.body).map(|o| o.delivered_path.display().to_string())
}

/// One alert to the operator, folded into a digest when `digest` says.
pub fn operator(
    env: &Env,
    from: &str,
    subject: &str,
    body: &str,
    digest: bool,
) -> Result<String, String> {
    send(
        env.mails.operator.as_ref(),
        Letter {
            mailbox: "operator",
            from,
            subject,
            kind: "alert",
            default: "",
            class: "",
            bead: "",
            digest,
            body: format!("## Alert\n{body}\n"),
        },
    )
}

/// `operator.note`: the deploy verdict `input` holds, folded into the operator's digest.
pub fn deploy_note(env: &Env, input: &str) -> Result<String, String> {
    let note: runtime_watchers::deploy_verdict::Note =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    operator(
        env,
        "Deploy Verdict <deploy-verdict@spira>",
        &note.subject,
        &note.body,
        true,
    )
    .inspect_err(|_| eprintln!("deploy.verdict: operator mail failed for: {}", note.subject))
}

/// `flow.watch.mail`: the note `input` holds, to the Concierge.
pub fn flow_note(env: &Env, input: &str) -> Result<String, String> {
    let note: runtime_watchers::flow_watch::Mail =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    send(
        env.mails.concierge.as_ref(),
        Letter {
            mailbox: "concierge",
            from: reconciler_engine::mail::FROM,
            subject: &note.subject,
            kind: "note",
            default: "",
            class: "",
            bead: "",
            digest: false,
            body: format!("## Note\n{}\n", note.body),
        },
    )
    .inspect_err(|_| eprintln!("flow.watch: concierge alert failed for: {}", note.subject))
}

/// `reconciler.mail`: one message of the reconciler's, under the operator's environment.
pub fn reconciler(env: &Env, input: &str) -> Result<String, String> {
    let m: reconciler::Mail = serde_json::from_str(input).map_err(|e| e.to_string())?;
    send(
        env.mails.operator.as_ref(),
        Letter {
            mailbox: &m.mailbox,
            from: reconciler_engine::mail::FROM,
            subject: &m.subject,
            kind: &m.kind,
            default: m.default.as_deref().unwrap_or(""),
            class: m.class.as_deref().unwrap_or(""),
            bead: m.bead.as_deref().unwrap_or(""),
            digest: false,
            body: m.body.clone(),
        },
    )
}

/// An ask or a page through the alarms' delivery: the primary path, then the maildir fallback.
pub fn alarm(env: &Env, input: &str) -> Result<String, String> {
    use tasks_reconcile::incident_alarms::{send, Delivery};
    let base = env
        .mails
        .base
        .clone()
        .ok_or("no mail environment configured")?;
    send(&Delivery::of(base, env.lc.clone(), &env.run_dir)?, input)
}

/// `mail.answers.mark`: the step the input names, marked in the reply ledger.
pub fn mark(env: &Env, input: &str) -> Result<String, String> {
    let j: tasks_reconcile::mail_reconcile::Job =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    mail::reconcile::mark(
        &tasks_reconcile::mail_reconcile::ledger_under(&env.run_dir),
        &j.key,
        &j.step,
    );
    Ok(format!("{}/{}", j.key, j.step))
}

/// `mail.answers.inbox`: the reply the input holds, filed as a row of the Concierge's inbox.
pub fn inbox(env: &Env, input: &str) -> Result<String, String> {
    let j: tasks_reconcile::mail_reconcile::Job =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    let tag = format!("{}/{}", j.key, j.step);
    mail::reconcile::inbox_row(&env.mail_root, &j.subject, &j.text)
        .map(|()| tag.clone())
        .map_err(|why| format!("{tag}: {why}"))
}

/// `duties.mail`: the operator mail for a duty that went overdue.
pub fn duty_overdue(env: &Env, input: &str) -> Result<String, String> {
    use deciders::duties::{Duty, OPERATOR_FROM};
    let d: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let item = d
        .item
        .as_deref()
        .map(|i| format!(" on {i}"))
        .unwrap_or_default();
    operator(
        env,
        OPERATOR_FROM,
        &format!("Duty overdue: {}{item}", d.duty_id),
        &format!(
            "{} owes: {}\nDeadline passed at {}; state {}.\n",
            d.owner,
            d.text,
            duty::instant::utc(d.deadline),
            d.state
        ),
        false,
    )
}
