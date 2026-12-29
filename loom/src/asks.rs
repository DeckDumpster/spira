//! The questions waiting on the operator: the list, one question, his answer, which is the reply
//! mail already carries, and his question back. Loom closes nothing itself.

use crate::shell::shell;
use crate::stuck::{esc, text};
use axum::http::{header, HeaderMap, StatusCode};
use cockpit_ops::reply::{answer_message, AskMail, ASK_MAILBOXES};
use mail::{maildir, message, reconcile, sendmail, thread};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// What the reply names as its channel, and so what the ask records.
pub const CHANNEL: &str = "loom";
/// Set by Tailscale serve, which discards any the client sent.
pub const LOGIN_HEADER: &str = "tailscale-user-login";

const CSS: &str = "<style>.q{padding:.2rem .8rem;max-width:46rem;overflow-wrap:anywhere}.q p{margin:.3rem 0;white-space:pre-wrap}\
.cmd{position:relative;margin:.4rem 0}.cmd pre{margin:0;padding:.6rem;background:#0b0e13;border:1px solid #2a323d;border-radius:4px;white-space:pre-wrap;word-break:break-all}\
.q textarea{box-sizing:border-box;width:100%;min-height:5rem;font:16px system-ui,sans-serif;background:#0b0e13;color:#d8dee9;border:1px solid #2a323d;border-radius:4px;padding:.5rem}\
.q button{font:15px system-ui,sans-serif;padding:.7rem 1rem;margin:.4rem 0;background:#1f4b73;color:#fff;border:0;border-radius:4px}\
.cmd button{padding:.3rem .7rem;margin:.2rem 0;font-size:.8rem;background:#2a323d}.err{border:1px solid #ff6b6d;border-radius:4px;padding:.5rem}\
.back{position:sticky;top:0;z-index:6;padding:.3rem .8rem;background:#10141a;border-bottom:1px solid #2a323d}.back a{display:inline-flex;align-items:center;min-height:44px;padding:0 1rem;background:#1f4b73;color:#fff;border-radius:4px}</style>";

const COPY_JS: &str = "<script>document.addEventListener('click',e=>{const b=e.target.closest('[data-copy]');if(b)navigator.clipboard.writeText(b.previousElementSibling.textContent).then(()=>b.textContent='copied',()=>b.textContent='copy failed')})</script>";

const AWAIT_JS: &str = "<script>setInterval(()=>{if([...document.querySelectorAll('textarea:not([readonly])')].every(t=>!t.value&&t!==document.activeElement))location.reload()},15000)</script>";

/// What answering needs, all of it from configuration.
pub struct Answering<'a> {
    pub operator_login: &'a str,
    /// Loom's listen address: the login header is believed only from a loopback listener.
    pub addr: &'a str,
    pub mail_root: PathBuf,
    /// The reply ledger, which says what became of a sent answer.
    pub ledger: PathBuf,
    /// Where the pid files of live sessions are, to reach an asker that is still running.
    pub run: PathBuf,
    pub home: PathBuf,
    pub mute: bool,
    pub actor: &'a str,
}

fn loopback(addr: &str) -> bool {
    let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h);
    let host = host.trim_matches(['[', ']']);
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Why this request may not answer.
pub fn may_answer(a: &Answering, headers: &HeaderMap) -> Result<(), String> {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(site) = get("sec-fetch-site") {
        if site != "same-origin" {
            return Err(format!("this request was caused by another site ({site})"));
        }
    } else if let Some(origin) = get(header::ORIGIN.as_str()) {
        let from = origin.split_once("://").map(|(_, h)| h);
        if from.is_none() || from != get(header::HOST.as_str()) {
            return Err(format!(
                "this request was caused by another site ({origin})"
            ));
        }
    }
    if a.operator_login.is_empty() {
        return Err("no operator login is configured (SPIRA_OPERATOR_LOGIN)".into());
    }
    if !loopback(a.addr) {
        return Err(format!(
            "Loom listens on {}, which is not loopback, so the signed-in user it is told cannot be believed (SPIRA_LOOM_ADDR)",
            a.addr
        ));
    }
    match get(LOGIN_HEADER) {
        Some(login) if login.eq_ignore_ascii_case(a.operator_login) => Ok(()),
        Some(login) => Err(format!("{login} is not the operator's login")),
        None => Err("the request names no signed-in tailnet user".into()),
    }
}

/// One message said on a question after it was put.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    pub from: String,
    pub date: String,
    pub text: String,
    /// When, as the store writes a time, to be ordered among the ask's comments.
    pub at: String,
}

/// The question's mail: what a reply threads to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Asked {
    pub message_id: String,
    pub subject: String,
    /// The ask's recorded default: the newest revision's, else the question's own. Empty is none.
    pub default: String,
    pub said: Vec<Said>,
    /// His question back is the last word on it.
    pub asked_back: bool,
}

fn bare(id: &str) -> String {
    id.trim().trim_matches(['<', '>']).to_string()
}

/// Every question mail, by the ask it tracks.
pub fn asked(mail_root: &std::path::Path) -> BTreeMap<String, Asked> {
    let mut files: Vec<PathBuf> = ASK_MAILBOXES
        .iter()
        .flat_map(|mbox| ["new", "cur"].map(|sub| mail_root.join(mbox).join(sub)))
        .flat_map(|dir| maildir::sorted_entries(&dir))
        .collect();
    let modified = |f: &PathBuf| {
        std::fs::metadata(f)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    };
    // Across the folders: a newer revision may still be unread while an older one has been read.
    files.sort_by_key(modified);
    let head = |t: &str, name: &str| message::header_ci_before_blank(t, name);
    let mut out: BTreeMap<String, Asked> = BTreeMap::new();
    let mut threads: BTreeMap<String, String> = BTreeMap::new();
    let mut replies: Vec<(String, thread::Message)> = Vec::new();
    for f in &files {
        let Ok(t) = maildir::read_text(f) else {
            continue;
        };
        let ask = head(&t, "x-spira-bead");
        let in_reply_to = bare(&head(&t, "in-reply-to"));
        let question = matches!(head(&t, "x-spira-kind").as_str(), "question" | "decision")
            && in_reply_to.is_empty()
            && !ask.is_empty();
        if question {
            let message_id = bare(&head(&t, "message-id"));
            threads.insert(message_id.clone(), ask.clone());
            out.insert(
                ask,
                Asked {
                    message_id,
                    subject: head(&t, "subject"),
                    default: head(&t, "x-spira-default"),
                    ..Default::default()
                },
            );
        } else if !in_reply_to.is_empty() {
            let reply = thread::Message {
                text: t,
                at: modified(f),
            };
            replies.push((in_reply_to, reply));
        }
    }
    for (ask, q) in &mut out {
        // The thread's copies, and any reply that only a mailbox holds.
        let mut all = thread::messages(mail_root, ask);
        let kept: BTreeSet<String> = all
            .iter()
            .map(|m| bare(&head(&m.text, "message-id")))
            .collect();
        all.extend(
            replies
                .iter()
                .filter(|(to, m)| {
                    threads.get(to) == Some(ask)
                        && !kept.contains(&bare(&head(&m.text, "message-id")))
                })
                .map(|(_, m)| thread::Message {
                    text: m.text.clone(),
                    at: m.at,
                }),
        );
        all.sort_by_key(|m| m.at);
        for m in all {
            let revised = head(&m.text, "x-spira-default");
            if !revised.is_empty() {
                q.default = revised;
            }
            let since = m.at.duration_since(std::time::UNIX_EPOCH);
            let said = Said {
                from: head(&m.text, "from"),
                date: head(&m.text, "date"),
                text: thread::words(&m.text).trim().to_string(),
                at: mail::rfc822::format_stored(since.map_or(0, |d| d.as_secs() as i64)),
            };
            // `reply` both sends its words and copies them to him: one thing said.
            if q.said
                .last()
                .is_none_or(|l| (&l.from, &l.text) != (&said.from, &said.text))
            {
                q.said.push(said);
            }
        }
        q.asked_back = thread::asked_back(mail_root, ask);
    }
    out
}

fn reply_id(ask: &str, attempt: u32) -> String {
    match attempt {
        1 => format!("loom-{ask}"),
        n => format!("loom-{ask}.{n}"),
    }
}

/// The newest answer Loom has sent for an ask.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sent {
    pub attempt: u32,
    pub words: String,
    /// What the question held when it was sent.
    pub released: Vec<String>,
    /// Nothing more will be done with it: if the question is still open, it may be answered again.
    pub spent: bool,
    /// Each step of applying it that has failed, once per failure.
    pub failed: Vec<String>,
}

pub fn sent(mail_root: &std::path::Path, ledger: &std::path::Path, ask: &str) -> Option<Sent> {
    let find = |n| sendmail::find_message_by_id(mail_root, &format!("{}@spira", reply_id(ask, n)));
    let attempt = (1..).take_while(|n| find(*n).is_some()).last()?;
    let text = maildir::read_text(&find(attempt)?).unwrap_or_default();
    let (spent, failed) = reconcile::progress(ledger, &format!("{}@spira", reply_id(ask, attempt)));
    let released = message::header_ci_before_blank(&text, "x-spira-released");
    Some(Sent {
        attempt,
        words: sendmail::whole_body(&text),
        released: released.split_whitespace().map(str::to_string).collect(),
        spent,
        failed,
    })
}

/// The number a line or a run of text opens with: `3.`, `3)`, `(3)` or `3:`, then a space.
fn marker(s: &str) -> Option<(u32, usize)> {
    let open = s.len() - s.trim_start_matches(['(', '*']).len();
    let digits: String = s[open..].chars().take_while(char::is_ascii_digit).collect();
    let after = open + digits.len();
    let mut rest = s[after..].chars();
    if !matches!(rest.next(), Some('.' | ')' | ':')) {
        return None;
    }
    let tail = rest.as_str();
    let stars = tail.len() - tail.trim_start_matches('*').len();
    let end = after + 1 + stars;
    s[end..]
        .starts_with(char::is_whitespace)
        .then(|| digits.parse().ok().map(|n| (n, end)))
        .flatten()
}

/// The numbered parts of the question: lines numbered from 1 in the `## Question` section, or in
/// the whole text when it has none. One number alone is not a list.
pub fn parts(description: &str) -> Vec<(u32, String)> {
    let lines: Vec<&str> = description.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "## Question")
        .map_or(0, |i| i + 1);
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut open = false;
    for line in lines[start..].iter().map(|l| l.trim()) {
        if line.starts_with("## ") || line.starts_with("Default:") {
            break;
        }
        match marker(line) {
            Some((n, end)) if n as usize == out.len() + 1 => {
                out.push((n, line[end..].trim().to_string()));
                open = true;
            }
            _ if line.is_empty() => open = false,
            _ => {
                if let Some(last) = out.last_mut().filter(|_| open) {
                    last.1.push(' ');
                    last.1.push_str(line);
                }
            }
        }
    }
    if out.len() < 2 {
        out.clear();
    }
    out
}

/// What the default says for each numbered part; a part it does not number has nothing.
pub fn recommended(default: &str, parts: &[(u32, String)]) -> BTreeMap<u32, String> {
    let mut found: Vec<(u32, usize, usize)> = Vec::new();
    let mut boundary = true;
    for (i, c) in default.char_indices() {
        if boundary {
            if let Some((n, end)) = marker(&default[i..]) {
                let later = found.last().is_none_or(|(last, ..)| n > *last);
                if later && parts.iter().any(|(p, _)| *p == n) {
                    found.push((n, i, i + end));
                }
            }
        }
        boundary = c.is_whitespace() || matches!(c, ';' | ',');
    }
    found
        .iter()
        .enumerate()
        .filter_map(|(k, (n, _, from))| {
            let to = found.get(k + 1).map_or(default.len(), |next| next.1);
            let said = default[*from..to]
                .trim()
                .trim_end_matches([';', ','])
                .trim();
            (!said.is_empty()).then(|| (*n, said.to_string()))
        })
        .collect()
}

pub type Fields = BTreeMap<String, String>;

/// A posted form body.
pub fn fields(body: &[u8]) -> Fields {
    form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.replace("\r\n", "\n")))
        .collect()
}

/// Blank lines dropped: the ask records a reply's first paragraph, and it must be all of it.
fn one_paragraph(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines.join("\n").trim().to_string()
}

enum Words {
    Send(String),
    Unanswered(Vec<u32>),
}

fn words(form: &Fields, default: &str, parts: &[(u32, String)]) -> Result<Words, String> {
    if form.contains_key("take") {
        if default.is_empty() {
            return Err("this question has no recommendation".into());
        }
        if form.get("default").is_some_and(|shown| shown != default) {
            return Err(
                "the recommendation changed since the page was drawn; read it again".into(),
            );
        }
        return Ok(Words::Send(one_paragraph(default)));
    }
    let given = |key: &str| one_paragraph(form.get(key).map_or("", String::as_str));
    if parts.is_empty() || form.contains_key("answer") {
        let answer = given("answer");
        return match answer.is_empty() {
            true => Err("nothing to send: the answer is empty".into()),
            false => Ok(Words::Send(answer)),
        };
    }
    let mut lines = Vec::new();
    let mut empty = Vec::new();
    for (n, _) in parts {
        match given(&format!("part{n}")) {
            a if a.is_empty() => empty.push(*n),
            a => lines.push(format!("{n}. {}", a.replace('\n', "\n   "))),
        }
    }
    if lines.is_empty() {
        return Err("nothing to send: every part is empty".into());
    }
    if !empty.is_empty() && !form.contains_key("anyway") {
        return Ok(Words::Unanswered(empty));
    }
    Ok(Words::Send(lines.join("\n")))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Submitted {
    /// Delivered now, or by an earlier send: either way there is one reply.
    Sent,
    /// The question takes no answer; the page shows how it closed.
    Closed,
    Unanswered(Vec<u32>),
    Failed(StatusCode, String),
}

/// Takes one posted answer to `ask` (a `show-ask` row) whose text is `description` and which
/// holds `held`. Every
/// refusal returns before anything is written.
pub fn submit(
    a: &Answering,
    headers: &HeaderMap,
    ask: &Value,
    description: &str,
    held: &[String],
    form: &Fields,
) -> Submitted {
    if let Err(why) = may_answer(a, headers) {
        return Submitted::Failed(StatusCode::FORBIDDEN, format!("refused: {why}"));
    }
    let id = text(&ask["ask_id"]);
    if text(&ask["state"]) != "OPEN" {
        return Submitted::Closed;
    }
    let back = form.get("back").map(|b| b.trim());
    let before = sent(&a.mail_root, &a.ledger, &id);
    if back.is_none() && before.as_ref().is_some_and(|s| !s.spent) {
        return Submitted::Sent;
    }
    let attempt = before.map_or(1, |s| s.attempt + 1);
    let Some(q) = asked(&a.mail_root).remove(&id) else {
        return Submitted::Failed(
            StatusCode::CONFLICT,
            format!("there is no mail for {id} to reply to; answer it in chat"),
        );
    };
    if let Some(said) = back {
        if said.is_empty() {
            return Submitted::Failed(
                StatusCode::BAD_REQUEST,
                "nothing to send: the message is empty".into(),
            );
        }
        return match thread::ask_back(
            &a.mail_root,
            &a.run,
            &a.home,
            a.actor,
            CHANNEL,
            &q.message_id,
            said,
        ) {
            Ok(()) => Submitted::Sent,
            Err(why) => Submitted::Failed(StatusCode::INTERNAL_SERVER_ERROR, why),
        };
    }
    let body = match words(form, &q.default, &parts(description)) {
        Ok(Words::Send(body)) => body,
        Ok(Words::Unanswered(n)) => return Submitted::Unanswered(n),
        Err(why) => return Submitted::Failed(StatusCode::BAD_REQUEST, why),
    };
    match deliver(a, &reply_id(&id, attempt), &q, held, &body) {
        Ok(()) => Submitted::Sent,
        Err(why) => Submitted::Failed(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

/// The reply the pane sends, saying also that it came from Loom and what it releases.
fn deliver(a: &Answering, id: &str, q: &Asked, held: &[String], body: &str) -> Result<(), String> {
    let ask = AskMail {
        message_id: q.message_id.clone(),
        subject: q.subject.clone(),
        bead: String::new(),
    };
    let headers = message::header("X-Spira-Channel", CHANNEL)?
        + &message::header("X-Spira-Released", &held.join(" "))?;
    let raw = headers + &answer_message(&ask, body, id, a.actor);
    sendmail::sendmail(&a.home, &a.mail_root, a.mute, &raw).map(|_| ())
}

fn copy_block(code: &str) -> String {
    format!(
        "<div class=cmd><pre>{}</pre><button type=button data-copy>copy</button></div>",
        esc(code)
    )
}

fn line_html(line: &str) -> String {
    if let Some(head) = line.strip_prefix("## ") {
        return format!("<h2>{}</h2>", esc(head));
    }
    if line.trim().is_empty() {
        return String::new();
    }
    let (mut out, mut commands) = (String::from("<p>"), String::new());
    for (i, piece) in line.split('`').enumerate() {
        if i % 2 == 0 {
            out.push_str(&esc(piece));
            continue;
        }
        out.push_str(&format!("<code>{}</code>", esc(piece)));
        if piece.contains(' ') {
            commands.push_str(&copy_block(piece));
        }
    }
    out.push_str("</p>");
    out + &commands
}

/// The question's text for a phone: fenced, indented and `$ ` lines, and any quoted command with
/// arguments, are blocks with a copy button.
pub fn prose(body: &str) -> String {
    let mut out = String::new();
    let mut block: Vec<&str> = Vec::new();
    let mut fenced = false;
    let flush = |out: &mut String, block: &mut Vec<&str>| {
        if !block.is_empty() {
            out.push_str(&copy_block(&block.join("\n")));
            block.clear();
        }
    };
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            flush(&mut out, &mut block);
            fenced = !fenced;
        } else if fenced {
            block.push(line);
        } else if let Some(code) = line
            .strip_prefix("    ")
            .or_else(|| line.trim_start().strip_prefix("$ "))
        {
            block.push(code);
        } else {
            flush(&mut out, &mut block);
            out.push_str(&line_html(line));
        }
    }
    flush(&mut out, &mut block);
    out
}

/// One row of the list, as the ops pane's WAITING ON YOU has it.
pub struct Waiting<'a> {
    pub item: &'a cockpit_ops::lcview::Item,
    pub recommendation: &'a str,
    pub asked_back: bool,
}

pub fn render_list(rows: &[Waiting], error: Option<&str>) -> String {
    let mut b = String::from("<header><h1>Waiting on you</h1></header><main class=q>");
    match error {
        Some(e) => b.push_str(&format!("<p class=\"err red\">cannot tell: {}</p>", esc(e))),
        None if rows.is_empty() => b.push_str("<p class=dim>Nothing is waiting on you.</p>"),
        None => {}
    }
    for w in rows {
        let i = w.item;
        let title = spira_store::asks::without_rulings(&i.title);
        // A tree the pane counts has no question to open.
        let question = i.class != "tree";
        let (open, close) = match question {
            true => (
                format!("<a class=card href=\"/beads/{}\">", esc(&i.id)),
                "</a>",
            ),
            false => ("<div class=card>".to_string(), "</div>"),
        };
        b.push_str(&format!(
            "{open}<div><b>{}</b></div><div class=dim>{} · {}{}</div>",
            esc(title),
            esc(&i.id),
            esc(&i.age),
            if i.work_bead.is_empty() {
                String::new()
            } else {
                format!(" · holds {}", esc(&i.work_bead))
            }
        ));
        if w.asked_back {
            b.push_str("<div class=dim>you asked something back</div>");
        }
        if !w.recommendation.is_empty() {
            b.push_str(&format!(
                "<div>Recommended: {}</div>",
                esc(w.recommendation)
            ));
        }
        b.push_str(close);
    }
    b.push_str("</main>");
    shell("waiting", "Waiting on you", 30, &format!("{CSS}{b}"))
}

/// Everything one question's page shows.
pub struct Question<'a> {
    pub id: &'a str,
    /// The `show-ask` row; `Null` when it could not be read.
    pub ask: &'a Value,
    pub title: &'a str,
    pub description: &'a str,
    pub comments: &'a Value,
    pub notes: &'a str,
    pub held: &'a [String],
    pub asked: Option<&'a Asked>,
    pub sent: Option<&'a Sent>,
    /// What he typed, kept in its fields.
    pub form: &'a Fields,
    pub outcome: Option<&'a Submitted>,
    /// Questions still to answer, this one aside; `None` when that cannot be read.
    pub left: Option<usize>,
}

fn left_line(left: Option<usize>) -> String {
    let said = match left {
        None => "Questions left: ?".to_string(),
        Some(0) => "No questions left.".to_string(),
        Some(1) => "1 question left.".to_string(),
        Some(n) => format!("{n} questions left."),
    };
    format!("<p><b>{said}</b></p>")
}

fn links(ids: &[String]) -> String {
    let each: Vec<String> = ids
        .iter()
        .map(|i| {
            format!(
                "<a class=id href=\"/beads/{0}\" style=\"text-decoration:underline\">{0}</a>",
                esc(i)
            )
        })
        .collect();
    each.join(" ")
}

fn answer_forms(q: &Question, default: &str) -> String {
    // A spent answer's words come back into the field that can send them again.
    let mut form = q.form.clone();
    if let Some(spent) = q.sent.filter(|s| s.spent) {
        form.entry("answer".into())
            .or_insert_with(|| spent.words.clone());
    }
    let action = format!("<form method=post action=\"/beads/{}/answer\">", esc(q.id));
    let typed = |key: &str| esc(form.get(key).map_or("", String::as_str));
    let mut b = String::new();
    if !default.is_empty() {
        b.push_str(&format!(
            "<h2>Recommendation</h2><p>{}</p>{action}<input type=hidden name=default value=\"{}\"><button name=take value=1>Take the recommendation</button></form>",
            esc(default),
            esc(default)
        ));
    }
    b.push_str(&format!("<h2>Answer</h2>{action}"));
    let parts = parts(q.description);
    let said = recommended(default, &parts);
    if parts.is_empty() {
        b.push_str(&format!(
            "<textarea name=answer>{}</textarea>",
            typed("answer")
        ));
    }
    for (n, part) in &parts {
        b.push_str(&format!("<p><b>{n}.</b> {}</p>", esc(part)));
        if let Some(r) = said.get(n) {
            b.push_str(&format!("<p class=dim>Recommended: {}</p>", esc(r)));
        }
        b.push_str(&format!(
            "<textarea name=part{n}>{}</textarea>",
            typed(&format!("part{n}"))
        ));
    }
    match q.outcome {
        Some(Submitted::Unanswered(n)) => {
            let n: Vec<String> = n.iter().map(u32::to_string).collect();
            b.push_str(&format!(
                "<p class=\"err red\">Unanswered: {}. Nothing has been sent.</p><button name=anyway value=1>Send with those unanswered</button> <button>Answer</button></form>",
                n.join(", ")
            ));
        }
        _ => b.push_str("<button>Answer</button></form>"),
    }
    b.push_str(&format!(
        "<h2>Ask back</h2>{action}<textarea name=back>{}</textarea><p class=dim>The question stays open.</p><button>Ask back</button></form>",
        typed("back")
    ));
    b
}

fn closed_section(q: &Question, state: &str) -> String {
    let mut held = q.sent.map_or_else(Vec::new, |s| s.released.clone());
    held.extend(
        q.held
            .iter()
            .filter(|h| !held.contains(h))
            .cloned()
            .collect::<Vec<_>>(),
    );
    let released = match held.is_empty() {
        true => "It held no item.".to_string(),
        false => format!("Released {}", links(&held)),
    };
    format!(
        "<h2>Closed: {}</h2><p>by {} via {}</p><p>{}</p><p>{released}</p>",
        esc(state),
        esc(&text(&q.ask["closed_by"])),
        esc(&text(&q.ask["channel"])),
        esc(&text(&q.ask["quote"]))
    )
}

fn said_section(q: &Question) -> String {
    let thread = q.asked.map_or(&[][..], |a| &a.said);
    let comments = q.comments.as_array().map_or(&[][..], Vec::as_slice);
    if thread.is_empty() && comments.is_empty() && q.notes.is_empty() {
        return String::new();
    }
    let by = |who: &str, at: &str, said: &str| {
        format!("<p class=dim>{} · {}</p>{}", esc(who), esc(at), prose(said))
    };
    let mut each: Vec<(String, String)> = comments
        .iter()
        .map(|c| {
            let at = text(&c["created_at"]);
            let said = by(&text(&c["author"]), &at, &text(&c["text"]));
            (at, said)
        })
        .collect();
    each.extend(
        thread
            .iter()
            .map(|s| (s.at.clone(), by(&s.from, &s.date, &s.text))),
    );
    // Stable: what shares a time keeps its own source's order.
    each.sort_by(|a, b| a.0.cmp(&b.0));
    let each: String = each.into_iter().map(|(_, said)| said).collect();
    format!("<h2>Said so far</h2>{}{each}", prose(q.notes))
}

/// An answer sent to a question that is still open: on its way, or spent without closing it.
fn sent_section(sent: &Sent) -> String {
    let mut steps = sent.failed.clone();
    steps.sort();
    steps.dedup();
    let failed = match steps.is_empty() {
        true => String::new(),
        false => format!(
            "<p class=\"err red\">Failed {} time(s) applying it, at: {}</p>",
            sent.failed.len(),
            esc(&steps.join(", "))
        ),
    };
    let (head, then) = match sent.spent {
        true => (
            "Sent, but the question did not close",
            "Send it again below.",
        ),
        false => ("Sent", "Waiting for the reply to close the question."),
    };
    format!(
        "<h2>{head}</h2>{failed}<textarea readonly>{}</textarea><p class=dim>{then}</p>",
        esc(&sent.words)
    )
}

fn kept(form: &Fields) -> String {
    form.iter()
        .filter(|(k, v)| (*k == "answer" || *k == "back" || k.starts_with("part")) && !v.is_empty())
        .map(|(_, v)| format!("<textarea readonly>{}</textarea>", esc(v)))
        .collect()
}

pub fn render_question(q: &Question) -> String {
    let state = text(&q.ask["state"]);
    let open = state == "OPEN";
    let mut b = format!(
        "<div class=back><a href=/waiting>← All questions</a></div><header><h1>{}</h1><div>{}</div></header><main class=q>",
        esc(q.id),
        esc(spira_store::asks::without_rulings(q.title))
    );
    if let Some(Submitted::Failed(_, why)) = q.outcome {
        b.push_str(&format!("<p class=\"err red\">{}</p>", esc(why)));
    }
    if open && !q.held.is_empty() {
        b.push_str(&format!("<p>holds {}</p>", links(q.held)));
    }
    if !open && !state.is_empty() {
        b.push_str(&closed_section(q, &state));
    }
    if let Some(sent) = q.sent.filter(|_| open) {
        b.push_str(&sent_section(sent));
    }
    let answered = match open {
        true => q.sent.is_some_and(|s| !s.spent),
        false => !state.is_empty(),
    };
    if answered {
        b.push_str(&left_line(q.left));
    }
    b.push_str(&prose(q.description));
    b.push_str(&said_section(q));
    let asked_back = open && q.asked.is_some_and(|a| a.asked_back);
    if asked_back {
        b.push_str("<p class=dim>you asked something back</p>");
    }
    let mut refresh = 0;
    match (open, q.sent.filter(|s| !s.spent), q.asked) {
        (true, Some(_), _) => refresh = 3,
        (true, None, Some(a)) => b.push_str(&answer_forms(q, &a.default)),
        (true, None, None) => {
            b.push_str("<p>No mail carries this question; answer it in chat.</p>")
        }
        _ => {}
    }
    // What he typed outlives a send that failed where no form could be drawn around it.
    let formless = refresh > 0 || !open || q.asked.is_none();
    if formless && matches!(q.outcome, Some(Submitted::Failed(..))) {
        b.push_str(&kept(q.form));
    }
    b.push_str("</main>");
    // While a reply is awaited the page reloads itself, but never over something being typed.
    if asked_back && q.outcome.is_none() {
        b.push_str(AWAIT_JS);
    }
    shell("waiting", q.id, refresh, &format!("{CSS}{b}{COPY_JS}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use serde_json::json;

    const BODY: &str = "## Question\nTwo things:\n1. Keep the key?\n2. Rotate it\n   weekly?\n3. Tell anyone?\n\n## Default\nx\n\n## Class basis\n1. no\n";

    struct Fx(testkit::TempDir);

    impl Fx {
        fn new(default: &str) -> Fx {
            let d = testkit::TempDir::new("loom-asks");
            let root = d.path().join("mail");
            for mbox in ["operator", "concierge"] {
                maildir::mail_ensure(&root.join(mbox)).unwrap();
            }
            let fx = Fx(d);
            fx.mail(
                "q1",
                &format!("X-Spira-Kind: question\nX-Spira-Default: {default}\nX-Spira-Bead: sp-ask\nX-Spira-Work-Bead: sp-work\nSubject: May I? [sp-ask]\n"),
            );
            fx
        }
        fn mail(&self, id: &str, headers: &str) {
            let raw = format!("From: concierge <concierge@spira>\n{headers}Message-ID: <{id}@spira>\n\nbody of {id}\n");
            std::fs::write(self.root().join("operator/new").join(id), raw).unwrap();
        }
        fn root(&self) -> PathBuf {
            self.0.path().join("mail")
        }
        fn answering(&self) -> Answering<'static> {
            Answering {
                operator_login: "op@example.org",
                addr: "127.0.0.1:1",
                mail_root: self.root(),
                ledger: reconcile::ledger_under(self.0.path()),
                run: self.0.path().join("run"),
                home: self.0.path().to_path_buf(),
                mute: false,
                actor: "boss",
            }
        }
        fn replies(&self) -> Vec<mail::reconcile::Pending> {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            reconcile::pending(&self.root(), &reconcile::ledger_under(self.0.path()), now)
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| {
                (
                    header::HeaderName::from_static(k),
                    HeaderValue::from_str(v).unwrap(),
                )
            })
            .collect()
    }

    fn operator() -> HeaderMap {
        headers(&[
            (LOGIN_HEADER, "op@example.org"),
            ("sec-fetch-site", "same-origin"),
        ])
    }

    fn open() -> Value {
        json!({"ask_id": "sp-ask", "state": "OPEN", "work_bead": "sp-work"})
    }

    fn form(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    // covers: UC-operator-channel-15
    #[test_id(tqsbuym)]
    #[test]
    fn taking_the_recommendation_and_answering_in_words_are_the_reply_mail_carries() {
        for (posted, words) in [
            (form(&[("take", "1")]), "yes, keep it"),
            (form(&[("answer", "no.\r\n\r\nBurn it")]), "no.\nBurn it"),
        ] {
            let fx = Fx::new("yes, keep it");
            let posted = fields(
                form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(&posted)
                    .finish()
                    .as_bytes(),
            );
            let got = submit(&fx.answering(), &operator(), &open(), "q", &[], &posted);
            assert_eq!(got, Submitted::Sent);
            let r = fx.replies().remove(0);
            let o = r.orig.expect("threaded to the question");
            assert_eq!(
                (o.bead.as_str(), o.work_bead.as_str(), o.kind.as_str()),
                ("sp-ask", "sp-work", "question")
            );
            assert_eq!(
                (r.channel.as_str(), r.actor.as_str(), r.para.as_str()),
                ("loom", "boss", words)
            );
        }
    }

    // covers: UC-operator-channel-15
    #[test_id(tkzdsts)]
    #[test]
    fn a_second_send_and_a_closed_question_write_nothing() {
        let fx = Fx::new("d");
        let send = |ask: &Value, words: &str| {
            submit(
                &fx.answering(),
                &operator(),
                ask,
                "q",
                &["sp-other".to_string()],
                &form(&[("answer", words)]),
            )
        };
        assert_eq!(send(&open(), "first"), Submitted::Sent);
        assert_eq!(send(&open(), "second"), Submitted::Sent);
        assert_eq!(fx.replies().len(), 1);
        let ledger = fx.answering().ledger;
        let first = sent(&fx.root(), &ledger, "sp-ask").unwrap();
        assert_eq!((first.words.as_str(), first.spent), ("first", false));
        assert_eq!(first.released, ["sp-other"]);

        // Given up on: the words come back, and may be sent again.
        for line in ["fail:close", "complete"] {
            reconcile::mark(&ledger, "loom-sp-ask@spira", line);
        }
        let spent = sent(&fx.root(), &ledger, "sp-ask").unwrap();
        assert!(spent.spent && spent.failed == ["close"], "{spent:?}");
        assert_eq!(send(&open(), "again"), Submitted::Sent);
        assert_eq!(sent(&fx.root(), &ledger, "sp-ask").unwrap().words, "again");

        let closed = Fx::new("d");
        let got = submit(
            &closed.answering(),
            &operator(),
            &json!({"ask_id": "sp-ask", "state": "ANSWERED"}),
            "q",
            &[],
            &form(&[("answer", "late")]),
        );
        assert_eq!(got, Submitted::Closed);
        assert!(closed.replies().is_empty());
    }

    // covers: UC-operator-channel-15
    #[test_id(twqrhdf)]
    #[test]
    fn only_the_operators_own_page_may_answer_and_a_refusal_writes_nothing() {
        let fx = Fx::new("d");
        let ok = fx.answering();
        let unset = Answering {
            operator_login: "",
            ..fx.answering()
        };
        let exposed = Answering {
            addr: "0.0.0.0:1",
            ..fx.answering()
        };
        let login = (LOGIN_HEADER, "op@example.org");
        for (a, h, why) in [
            (&ok, headers(&[]), "no signed-in"),
            (
                &ok,
                headers(&[(LOGIN_HEADER, "eve@example.org")]),
                "not the operator",
            ),
            (
                &ok,
                headers(&[login, ("sec-fetch-site", "cross-site")]),
                "another site",
            ),
            (
                &ok,
                headers(&[
                    login,
                    ("origin", "https://evil.example"),
                    ("host", "box.example"),
                ]),
                "another site",
            ),
            (&unset, operator(), "no operator login is configured"),
            (&exposed, operator(), "not loopback"),
        ] {
            let got = submit(a, &h, &open(), "q", &[], &form(&[("answer", "x")]));
            assert!(
                matches!(&got, Submitted::Failed(StatusCode::FORBIDDEN, e) if e.contains(why)),
                "{why}: {got:?}"
            );
        }
        assert!(fx.replies().is_empty());
        let same = headers(&[
            login,
            ("origin", "https://box.example"),
            ("host", "box.example"),
        ]);
        assert!(may_answer(&ok, &same).is_ok());
    }

    // covers: UC-operator-channel-15
    #[test_id(t92zc9k)]
    #[test]
    fn numbered_parts_go_as_one_answer_after_the_empty_ones_are_named() {
        let got = parts(BODY);
        assert_eq!(
            got.iter().map(|p| p.1.as_str()).collect::<Vec<_>>(),
            ["Keep the key?", "Rotate it weekly?", "Tell anyone?"]
        );
        let said = recommended("1. keep it; 3) nobody, not even at 10:30", &got);
        assert_eq!(said.get(&1).map(String::as_str), Some("keep it"));
        assert_eq!(said.get(&2), None);
        assert_eq!(
            said.get(&3).map(String::as_str),
            Some("nobody, not even at 10:30")
        );

        let fx = Fx::new("d");
        let mut f = form(&[("part1", "yes"), ("part2", " "), ("part3", "Ann\n\nand Bo")]);
        let send = |f: &Fields| submit(&fx.answering(), &operator(), &open(), BODY, &[], f);
        assert_eq!(send(&f), Submitted::Unanswered(vec![2]));
        assert!(fx.replies().is_empty());
        f.insert("anyway".into(), "1".into());
        assert_eq!(send(&f), Submitted::Sent);
        assert_eq!(fx.replies()[0].para, "1. yes\n3. Ann\n   and Bo");
    }

    #[test_id(tg7229n)]
    #[test]
    fn a_revision_revises_the_recommendation_and_is_part_of_what_was_said() {
        let fx = Fx::new("old");
        fx.mail(
            "r1",
            "In-Reply-To: <q1@spira>\nX-Spira-Kind: revision\nX-Spira-Default: new\n",
        );
        // An older revision, already read: the newer unread one still wins.
        fx.mail(
            "r0",
            "In-Reply-To: <q1@spira>\nX-Spira-Kind: revision\nX-Spira-Default: older\n",
        );
        let root = fx.root().join("operator");
        std::fs::rename(root.join("new/r0"), root.join("cur/r0:2,S")).unwrap();
        std::fs::File::open(root.join("cur/r0:2,S"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        let q = asked(&fx.root()).remove("sp-ask").unwrap();
        assert_eq!((q.default.as_str(), q.said.len()), ("new", 2));
        let stale = form(&[("take", "1"), ("default", "old")]);
        let got = submit(&fx.answering(), &operator(), &open(), "q", &[], &stale);
        assert!(matches!(got, Submitted::Failed(..)), "{got:?}");
        assert!(fx.replies().is_empty());
    }

    // covers: UC-operator-channel-15
    #[test_id(t9rb4kf)]
    #[test]
    fn asking_back_leaves_the_question_open_and_the_page_shows_the_reply_and_new_recommendation() {
        let fx = Fx::new("old");
        std::fs::create_dir_all(fx.0.path().join("runes")).unwrap();
        std::fs::write(fx.0.path().join("runes/concierge.md"), "").unwrap();
        let send = |f: &Fields| submit(&fx.answering(), &operator(), &open(), "q", &[], f);
        let shown = || asked(&fx.root()).remove("sp-ask").unwrap();

        let got = send(&form(&[("back", "  ")]));
        assert!(
            matches!(&got, Submitted::Failed(_, why) if why.contains("empty")),
            "{got:?}"
        );
        assert_eq!(send(&form(&[("back", "why old?")])), Submitted::Sent);
        assert!(shown().asked_back);
        assert!(sent(&fx.root(), &fx.answering().ledger, "sp-ask").is_none());
        assert!(fx.replies().is_empty(), "nothing to apply: it stays open");

        let back = maildir::sorted_entries(&fx.root().join("concierge/new"));
        let back = maildir::read_text(&back[0]).unwrap();
        let id = bare(&message::header_ci_before_blank(&back, "message-id"));
        let reply = format!("From: Concierge <concierge@spira>\nX-Spira-Default: new\nIn-Reply-To: <{id}>\nMessage-ID: <r1@spira>\n\nbecause\n");
        let answering = fx.answering();
        sendmail::sendmail(&answering.home, &fx.root(), false, &reply).unwrap();
        assert!(fx.replies().is_empty(), "an agent's reply closes nothing");

        let q = shown();
        assert!(!q.asked_back);
        assert_eq!(q.default, "new");
        assert_eq!(
            q.said.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            ["why old?", "because"]
        );
        assert!(q
            .said
            .iter()
            .all(|s| !s.from.is_empty() && !s.date.is_empty()));

        assert_eq!(send(&form(&[("take", "1")])), Submitted::Sent);
        assert_eq!(fx.replies()[0].para, "new");
    }

    #[test_id(t2nc7vh)]
    #[test]
    fn a_question_asked_back_on_says_so_in_order_and_a_failed_send_keeps_the_text() {
        let said = |at: &str, text: &str| Said {
            from: "boss".into(),
            date: at.into(),
            text: text.into(),
            at: at.into(),
        };
        let asked = Asked {
            asked_back: true,
            said: vec![said("2026-01-02T00:00:00Z", "my question back")],
            ..Default::default()
        };
        let comments = json!([
            {"author": "a", "created_at": "2026-01-03T00:00:00Z", "text": "later comment"},
            {"author": "a", "created_at": "2026-01-01T00:00:00Z", "text": "earlier comment"},
        ]);
        let failed = Submitted::Failed(StatusCode::INTERNAL_SERVER_ERROR, "disk full".into());
        let typed = form(&[("back", "kept words")]);
        let html = render_question(&Question {
            id: "sp-ask",
            ask: &open(),
            title: "t",
            description: "d",
            comments: &comments,
            notes: "",
            held: &[],
            asked: Some(&asked),
            sent: None,
            form: &typed,
            outcome: Some(&failed),
            left: None,
        });
        let at = |what: &str| html.find(what).unwrap_or_else(|| panic!("{what}: {html}"));
        assert!(at("earlier comment") < at("my question back"));
        assert!(at("my question back") < at("later comment"));
        at("you asked something back");
        at("disk full");
        at(">kept words</textarea>");

        let item = cockpit_ops::lcview::Item {
            id: "sp-ask".into(),
            ..Default::default()
        };
        let row = |asked_back| {
            render_list(
                &[Waiting {
                    item: &item,
                    recommendation: "",
                    asked_back,
                }],
                None,
            )
        };
        assert!(row(true).contains("you asked something back"));
        assert!(!row(false).contains("you asked something back"));
    }

    fn page(default: &str, ask: Value, form: &Fields, outcome: Option<&Submitted>) -> String {
        let asked = Asked {
            default: default.into(),
            ..Default::default()
        };
        render_question(&Question {
            id: "sp-ask",
            ask: &ask,
            title: "May I?",
            description: "Run `work test -p loom` then:\n```\nls <x>\n```",
            comments: &Value::Null,
            notes: "",
            held: &["sp-work".to_string()],
            asked: Some(&asked),
            sent: None,
            form,
            outcome,
            left: None,
        })
    }

    #[test_id(t7kf647)]
    #[test]
    fn the_question_page_offers_what_can_be_done_and_keeps_what_was_typed() {
        let typed = form(&[("answer", "my <words>")]);
        let failed = Submitted::Failed(StatusCode::INTERNAL_SERVER_ERROR, "disk full".into());
        let html = page("yes", open(), &typed, Some(&failed));
        for want in [
            "Take the recommendation",
            "<pre>work test -p loom</pre>",
            "<pre>ls &lt;x&gt;</pre>",
            "disk full",
            ">my &lt;words&gt;</textarea>",
            "href=\"/beads/sp-work\"",
        ] {
            assert!(html.contains(want), "{want}: {html}");
        }
        assert!(!html.contains("http-equiv=refresh"), "{html}");
        assert!(!page("", open(), &Fields::new(), None).contains("Take the recommendation"));
        let closed =
            json!({"state": "ANSWERED", "closed_by": "boss", "channel": "chat", "quote": "done"});
        let html = page("yes", closed, &Fields::new(), None);
        assert!(
            html.contains("via chat") && html.contains("Released"),
            "{html}"
        );
        assert!(!html.contains("<form"), "{html}");
    }
}
