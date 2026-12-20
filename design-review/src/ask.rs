//! The design's approval ask: the post files it, the verdict answers it.

use crate::{store_call, Ports};
use deciders::design_asks::{artifact_urls, open_asks};
use mail::bead::Bd;
use mail::cmds::{send_recorded, SendArgs};
use mail::env::Env;
use serde_json::Value;

/// What files an ask: the configuration `mail send` runs under and its bead store.
pub struct Mailer {
    pub env: Env,
    pub bd: Box<dyn Bd>,
}

/// The line a filed ask carries, so that it answers for its own page and no page it cites.
const MARK: &str = "Design page: ";
const FROM: &str = "Concierge <concierge@spira>";

/// Whether `text` holds `slug` as a whole word: `plan` is not named by `plan-v2`.
fn has_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
    text.match_indices(word).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(part)
            && !text[i + word.len()..].chars().next().is_some_and(part)
    })
}

fn slug(page: &str) -> &str {
    let name = page.rsplit('/').next().unwrap_or(page);
    name.strip_suffix(".md").unwrap_or(name)
}

/// Whether `ask` is a design ask for `page`. A page cited under `## What was read` is not asked about.
fn asks_about(ask: &Value, page: &str, urls: &[String]) -> bool {
    let body = ask["description"].as_str().unwrap_or("");
    if !body.lines().any(|l| l.trim() == "Class: design") {
        return false;
    }
    if let Some(marked) = body.lines().find_map(|l| l.strip_prefix(MARK)) {
        return marked.split_whitespace().next() == Some(page);
    }
    let mut read = false;
    let mut said = vec![ask["title"].as_str().unwrap_or("")];
    for line in body.lines() {
        if line.starts_with("## ") {
            read = line.trim() == "## What was read";
        }
        if !read {
            said.push(line);
        }
    }
    let said = said.join("\n");
    said.contains(page)
        || urls.iter().any(|u| said.contains(u.as_str()))
        || has_word(&said, slug(page))
}

fn mailer(ports: &Ports) -> Result<&Mailer, String> {
    ports.mail.as_ref().map_err(Clone::clone)
}

/// The ids of the open design asks for `page`.
fn open_for(page: &str, text: &str, ports: &Ports) -> Result<Vec<String>, String> {
    let label = &mailer(ports)?.env.ask_label;
    let [flag, live] = spira_config::nonwork::status_args(
        spira_config::nonwork::Kind::Ask,
        spira_config::nonwork::Which::Live,
    );
    let printed = store_call(
        ports,
        &["plan", "items", "--label", label, &flag, &live, "--full"],
    )?;
    let urls = artifact_urls(text);
    Ok(open_asks(&printed)?
        .iter()
        .filter(|a| asks_about(a, page, &urls))
        .filter_map(|a| a["id"].as_str().map(str::to_string))
        .collect())
}

/// The text of the body's `## Default` section, on one line.
fn default_of(body: &str) -> String {
    body.lines()
        .skip_while(|l| l.trim_end() != "## Default")
        .skip(1)
        .take_while(|l| !l.starts_with("##"))
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Leaves an open design ask for `page`, filing one from `body` unless one is already open.
pub fn ensure(page: &str, text: &str, link: &str, body: &str, ports: &Ports) -> Result<(), String> {
    if !open_for(page, text, ports)?.is_empty() {
        return Ok(());
    }
    let m = mailer(ports)?;
    if m.env.db.is_empty() || m.env.ask_label.is_empty() {
        return Err("SPIRA_DB and SPIRA_ASK_LABEL must be set to file an ask".into());
    }
    let mut env = m.env.clone();
    // The open-ask read above is this send's repeat guard, and no override opens the door.
    env.repeat_considered = Some("design-review post files one ask per open design".into());
    env.operator_considered = None;
    env.lint_considered = None;
    let title = text
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map_or(slug(page), str::trim);
    let subject = format!("Approve the design {}: {title}?", slug(page));
    let default = default_of(body);
    let args = SendArgs {
        mailbox: "operator",
        from: env.mail_from.is_none().then_some(FROM),
        subject: &subject,
        kind: "question",
        default: &default,
        class: "design",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let body = format!("{MARK}{page} is up for review in {link}\n\n{body}");
    let sent = send_recorded(m.bd.as_ref(), &env, &args, body)?;
    match sent.ask_bead {
        Some(_) => Ok(()),
        None => Err("the mail was sent but it filed no ask".into()),
    }
}

/// Records the verdict as the operator's answer on every open design ask for `page`. An ask
/// already closed keeps the answer it has.
pub fn answer(
    page: &str,
    text: &str,
    verdict: &str,
    link: &str,
    ports: &Ports,
) -> Result<(), String> {
    for id in open_for(page, text, ports)? {
        let account = format!("design-review verdict on {page} ({link})");
        let argv = [
            "close-ask",
            &id,
            "--exit",
            "answered",
            "--channel",
            "chat",
            "--quote",
            verdict,
            "--actor",
            "concierge",
            "--account",
            &account,
        ];
        let store = ports.store.as_ref().map_err(Clone::clone)?;
        let reply = store.call(&argv).map_err(String::from)?;
        // A refusal is an ask someone else closed since it was listed.
        if reply.code != 0 && !spira_store::lc_call::is_refusal(reply.code) {
            return Err(format!(
                "the ask {id} was not answered (exit {}): {}{}",
                reply.code, reply.out, reply.err
            ));
        }
    }
    Ok(())
}
