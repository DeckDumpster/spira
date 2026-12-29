//! `sendmail`: RFC 5322 mail on stdin. Routes the reply to the sender's mailbox (or
//! `concierge` for a runes persona, or when there is nobody to route to) and delivers the
//! message as given; [`compose`] adds the headers a caller names apart from it. Its bead
//! side effects belong to `reconcile`.

use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::maildir;
use crate::message;
use crate::reconcile::{self, Orig};
use crate::thread;

/// The first paragraph of the body: mail.sh's own awk skips the header/body blank line,
/// then any further leading blank lines, then collects lines up to the next blank line.
pub fn first_paragraph(raw: &str) -> String {
    let (_, body) = message::split_headers_body(raw);
    let mut lines = Vec::new();
    let mut started = false;
    for line in body.lines() {
        if line.trim().is_empty() {
            if started {
                break;
            }
            continue;
        }
        started = true;
        lines.push(line);
    }
    lines.join("\n")
}

/// The whole body, leading and trailing blank lines trimmed, inner blank lines kept.
pub fn whole_body(raw: &str) -> String {
    let (_, body) = message::split_headers_body(raw);
    let lines: Vec<&str> = body.lines().collect();
    let first = lines.iter().position(|l| !l.trim().is_empty());
    let last = lines.iter().rposition(|l| !l.trim().is_empty());
    match (first, last) {
        (Some(f), Some(l)) => lines[f..=l].join("\n"),
        _ => String::new(),
    }
}

/// Saves the message under `run_dir/spira-sendmail` before delivery; the caller removes it on
/// success, so what remains is exactly the messages that failed to send.
pub fn spool_message(run_dir: &Path, raw: &str) -> Option<PathBuf> {
    let dir = run_dir.join("spira-sendmail");
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.eml", maildir::mint_msgid()));
    fs::write(&path, raw).ok()?;
    Some(path)
}

fn strip_angle_brackets(s: &str) -> String {
    s.chars().filter(|c| *c != '<' && *c != '>').collect()
}

/// The message to deliver for `raw` under the caller's `--from` and `--in-reply-to`. Stdin
/// that does not open with a header is all body. A header stdin already carries is never
/// overridden, and a message with a `Message-ID` and no flag comes back byte for byte.
pub fn compose(raw: &str, from: Option<&str>, in_reply_to: Option<&str>) -> Result<String, String> {
    let headed = raw.lines().next().is_some_and(message::is_header_line);
    let carried = |name: &str| headed.then(|| message::header_ci_opt(raw, name)).flatten();
    // An answer read as headers would lift the hold and leave its text nowhere.
    let has_mail_header = || {
        let (headers, _) = message::split_headers_body(raw);
        headers.lines().any(message::is_mail_header)
    };
    if headed
        && (from.is_some() || in_reply_to.is_some())
        && (whole_body(raw).is_empty() || !has_mail_header())
    {
        return Err(format!(
            "stdin's first line ({:?}) reads as a header, so the text would not reach the answer; put a blank line before the answer",
            raw.lines().next().unwrap_or_default()
        ));
    }

    let in_reply_to = in_reply_to.map(|v| format!("<{}>", strip_angle_brackets(v.trim())));
    let mut added = String::new();
    for (flag, name, value) in [
        ("--from", "From", from.map(str::to_string)),
        ("--in-reply-to", "In-Reply-To", in_reply_to),
    ] {
        let Some(value) = value else { continue };
        let value = value.trim();
        if value.is_empty() || value == "<>" {
            return Err(format!("{flag} is empty; give it a value or drop it"));
        }
        match carried(&name.to_ascii_lowercase()) {
            None => added.push_str(&message::header(name, value)?),
            Some(own) if strip_angle_brackets(own.trim()) == strip_angle_brackets(value) => {}
            Some(own) => {
                return Err(format!(
                "{flag} says {value:?} but stdin's {name} header says {own:?}; drop one of the two"
            ))
            }
        }
    }
    if carried("message-id").is_none_or(|id| id.trim().is_empty()) {
        added.push_str(&format!("Message-ID: <{}@spira>\n", maildir::mint_msgid()));
    }

    if added.is_empty() {
        return Ok(raw.to_string());
    }
    let separator = if headed { "" } else { "\n" };
    Ok(format!("{added}{separator}{raw}"))
}

/// The message whose Message-ID is `msgid`, found by its filename ([`maildir::name_of_id`]):
/// every mailbox's `new/` (mailbox-name order), then every mailbox's `cur/`. Mail not delivered
/// under its id's name is not found, and is answered as an unknown id is.
pub fn find_message_by_id(mail_root: &Path, msgid: &str) -> Option<PathBuf> {
    let msgid = msgid.strip_prefix('<').unwrap_or(msgid);
    let msgid = msgid.strip_suffix('>').unwrap_or(msgid);
    if msgid.is_empty() {
        return None;
    }
    let name = maildir::name_of_id(msgid);
    let mut mailboxes: Vec<String> = fs::read_dir(mail_root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    mailboxes.sort();

    ["new", "cur"].into_iter().find_map(|sub| {
        mailboxes
            .iter()
            .find_map(|mbox| maildir::find_named(&mail_root.join(mbox), sub, &name))
    })
}

pub(crate) fn from_localpart(from: &str) -> String {
    let angled = Regex::new(r"<([^@>]+)@").unwrap();
    let bare = Regex::new(r"^([^@\s]+)@").unwrap();
    angled
        .captures(from)
        .or_else(|| bare.captures(from))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

/// `_reply_mailbox`: the sender's own mailbox, unless the local part names a runes
/// persona (transient — nobody would read it), or no such mailbox exists — either way,
/// `concierge`.
pub fn reply_mailbox(from: &str, home: &Path, mail_root: &Path) -> String {
    let localpart = from_localpart(from);

    if !localpart.is_empty() && home.join("runes").join(format!("{localpart}.md")).is_file() {
        return "concierge".to_string();
    }
    if !localpart.is_empty() && maildir::mail_dir_exists_dir(mail_root, &localpart) {
        return localpart;
    }
    "concierge".to_string()
}

pub struct SendmailOutcome {
    pub dest_mailbox: String,
    pub delivered_path: PathBuf,
    pub answered: Option<Answered>,
    pub revision: bool,
    pub answers_nothing: bool,
}

/// What a message's `In-Reply-To` named; `original` is `None` when no mail carries that id.
pub struct Answered {
    pub in_reply_to: String,
    pub original: Option<Orig>,
}

impl SendmailOutcome {
    /// The one line `mail sendmail` prints. It promises only what `reconcile` does for the
    /// original's headers, and at the next pass: nothing has been lifted yet.
    pub fn summary(&self) -> String {
        let to = format!("delivered to {}", self.dest_mailbox);
        let Some(Answered {
            in_reply_to,
            original,
        }) = &self.answered
        else {
            return format!("{to}; answers nothing: no ask hold is lifted");
        };
        let Some(Orig {
            work_bead,
            bead,
            kind,
            ..
        }) = original
        else {
            return format!("{to}; In-Reply-To <{in_reply_to}> matches no mail: no bead changes");
        };
        let named = match (work_bead.as_str(), bead.as_str()) {
            ("", "") => "names no bead".to_string(),
            (w, "") => format!("work bead {w}"),
            ("", b) => format!("bead {b}"),
            (w, b) => format!("work bead {w}, bead {b}"),
        };
        let next = "the next mail.answers pass";
        let effect = match (work_bead.as_str(), bead.as_str()) {
            _ if self.revision => "a revision copy, no bead changes".to_string(),
            _ if self.answers_nothing => "the question stays open, no bead changes".to_string(),
            ("", "") => "no bead changes".to_string(),
            (_, "") => format!("{next} notes the answer and lifts its ask hold"),
            // No work-bead header, so there is no ask hold the pass knows to lift.
            ("", _) => match kind.as_str() {
                "suit" => format!("{next} closes it with the verdict"),
                k if reconcile::tracked(k) => format!("{next} closes it with the answer"),
                _ => format!("{next} notes the answer on it and lifts no ask hold"),
            },
            (w, _) => format!("{next} notes the answer and lifts the ask hold on {w}"),
        };
        format!("{to}; answers <{in_reply_to}> ({named}): {effect}")
    }
}

/// Runs the `sendmail` pipeline against raw RFC 5322 text already read from stdin: routes the
/// reply and delivers it. Nothing here touches the bead store; `reconcile::pass` applies what
/// a delivered reply means to the beads it answers.
pub fn sendmail(
    home: &Path,
    mail_root: &Path,
    mute: bool,
    raw: &str,
) -> Result<SendmailOutcome, String> {
    sendmail_to(home, mail_root, mute, raw, None)
}

/// `sendmail` with the destination named by the caller instead of routed from the original's
/// sender: the same message delivered a second time, to a reader the routing would not reach.
pub fn sendmail_to(
    home: &Path,
    mail_root: &Path,
    mute: bool,
    raw: &str,
    to: Option<&str>,
) -> Result<SendmailOutcome, String> {
    if raw.trim().is_empty() {
        return Err("empty message — nothing to deliver".to_string());
    }
    let in_reply_to = strip_angle_brackets(&message::header_ci_before_blank(raw, "in-reply-to"));
    let mut dest_mailbox = "concierge".to_string();
    let mut orig_file: Option<PathBuf> = None;
    let mut original: Option<Orig> = None;
    let mut threaded: Option<(String, String)> = None;

    if !in_reply_to.is_empty() {
        if let Some(path) = find_message_by_id(mail_root, &in_reply_to) {
            let text = maildir::read_text(&path).unwrap_or_default();
            let orig_from = message::header_ci_before_blank(&text, "from");
            dest_mailbox = reply_mailbox(&orig_from, home, mail_root);
            original = Some(Orig::read(&text));
            threaded = thread::of(mail_root, &text, &in_reply_to).map(|ask| (ask, text));
            if to.is_none() {
                orig_file = Some(path);
            }
        }
    }

    if let Some(mailbox) = to {
        dest_mailbox = mailbox.to_string();
    }
    if let Some(path) = &orig_file {
        mark_replied(path);
    }
    let marked = threaded
        .as_ref()
        .and_then(|(ask, text)| thread::marked(mail_root, home, ask, text, raw));
    let raw = marked.as_deref().unwrap_or(raw);

    let dir = mail_root.join(&dest_mailbox);
    maildir::mail_ensure(&dir).map_err(|e| format!("cannot ensure mailbox {dest_mailbox}: {e}"))?;
    let carried_id = message::header_ci_before_blank(raw, "message-id");
    let named = maildir::name_of_id(&carried_id);
    let msgid = if carried_id.trim().is_empty()
        || ["new", "cur"]
            .iter()
            .any(|sub| maildir::find_named(&dir, sub, &named).is_some())
    {
        maildir::mint_msgid()
    } else {
        named
    };
    fs::write(dir.join("tmp").join(&msgid), raw)
        .map_err(|e| format!("cannot write message: {e}"))?;
    let own_mailbox = to.is_none()
        && from_localpart(&message::header_ci_before_blank(raw, "from")) == dest_mailbox;
    let delivered_path = maildir::mail_deliver(&dir, &msgid, mute || own_mailbox)
        .map_err(|e| format!("cannot deliver message: {e}"))?;

    if let Some((ask, _)) = &threaded {
        thread::keep(mail_root, ask, raw)?;
    }

    let revision = reconcile::is_revision(raw);
    let answers_nothing = thread::answers_nothing(raw);
    let answered = (!in_reply_to.is_empty()).then_some(Answered {
        in_reply_to,
        original,
    });

    Ok(SendmailOutcome {
        dest_mailbox,
        delivered_path,
        answered,
        revision,
        answers_nothing,
    })
}

/// The whole `mail sendmail` verb in-process, for a caller holding the message (the scheduler's
/// `submission` source): spooled under `run_dir` first, so a failed delivery leaves the message on
/// disk and says where, then delivered by [`sendmail_to`], then the spool dropped.
pub fn deliver(
    run_dir: &Path,
    home: &Path,
    mail_root: &Path,
    mute: bool,
    raw: &str,
    to: Option<&str>,
) -> Result<SendmailOutcome, String> {
    if raw.trim().is_empty() {
        return Err("empty message — nothing to deliver".to_string());
    }
    let spool = spool_message(run_dir, raw);
    match sendmail_to(home, mail_root, mute, raw, to) {
        Ok(out) => {
            if let Some(p) = spool {
                let _ = fs::remove_file(p);
            }
            Ok(out)
        }
        Err(e) => Err(format!(
            "{e}{}",
            spool
                .map(|p| format!(" (message kept at {})", p.display()))
                .unwrap_or_default()
        )),
    }
}

const CHECK_SAMPLE: &str = "From: Operator <operator@spira>\nSubject: Re: probe\nIn-Reply-To: <probe@spira>\n\nNoted.\n\nIgnored.\n";

/// The health probe: every step of the send path except delivery. Names the failing step.
pub fn check(mail_root: &Path) -> Result<(), String> {
    let from = message::header_ci_before_blank(CHECK_SAMPLE, "from");
    let reply = strip_angle_brackets(&message::header_ci_before_blank(
        CHECK_SAMPLE,
        "in-reply-to",
    ));
    if !from.contains("operator@spira")
        || reply != "probe@spira"
        || first_paragraph(CHECK_SAMPLE) != "Noted."
    {
        return Err("parse: the sample message was not parsed".to_string());
    }
    if !mail_root.is_dir() {
        return Err(format!(
            "mailbox: {} is not a directory",
            mail_root.display()
        ));
    }
    let dir = mail_root.join("concierge");
    for sub in ["tmp", "new", "cur"] {
        if !dir.join(sub).is_dir() {
            return Err(format!("mailbox: {} is missing", dir.join(sub).display()));
        }
    }
    let probe = dir
        .join("tmp")
        .join(format!(".check-{}", maildir::mint_msgid()));
    fs::write(&probe, "").map_err(|e| format!("mailbox: cannot write {}: {e}", probe.display()))?;
    fs::remove_file(&probe).map_err(|e| format!("mailbox: cannot remove {}: {e}", probe.display()))
}

/// Replying to a message is having seen it: the original moves out of `new/` into `cur/`
/// carrying `S` and `R` in one rename. Flagging it in place left it in `new/` unread, and a
/// client's own seen-rename of the old name then failed against it.
pub fn mark_replied(path: &Path) {
    if !path.is_file() {
        return;
    }
    let Some(base) = path.file_name().and_then(|f| f.to_str()) else {
        return;
    };
    let Some(mbox) = path.parent().and_then(|sub| sub.parent()) else {
        return;
    };
    let named = maildir::add_flag(base, 'R').unwrap_or_else(|| base.to_string());
    let name = maildir::add_flag(&named, 'S').unwrap_or(named);
    let _ = fs::rename(path, mbox.join("cur").join(name));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_plain(mail_root: &Path, mailbox: &str, from: &str, subject: &str) -> String {
        maildir::mail_ensure(&mail_root.join(mailbox)).unwrap();
        let msgid = maildir::mint_msgid();
        let raw =
            format!("From: {from}\nSubject: {subject}\nMessage-ID: <{msgid}@spira>\n\nbody\n");
        fs::write(mail_root.join(mailbox).join("tmp").join(&msgid), raw).unwrap();
        maildir::mail_deliver(&mail_root.join(mailbox), &msgid, false).unwrap();
        msgid
    }

    fn send_question(mail_root: &Path, headers: &str) -> String {
        maildir::mail_ensure(&mail_root.join("concierge")).unwrap();
        let msgid = maildir::mint_msgid();
        let raw = format!("From: Builder <builder@spira>\nSubject: May I?\n{headers}Message-ID: <{msgid}@spira>\n\nq\n");
        fs::write(mail_root.join("concierge").join("tmp").join(&msgid), raw).unwrap();
        maildir::mail_deliver(&mail_root.join("concierge"), &msgid, false).unwrap();
        msgid
    }

    fn concierge_reply(msgid: &str) -> String {
        format!("From: Concierge <concierge@spira>\nSubject: Re: May I?\nIn-Reply-To: <{msgid}@spira>\n\nGo ahead.\n")
    }

    fn reply_raw(in_reply_to: Option<&str>) -> String {
        let mut s = "From: Operator <operator@spira>\nSubject: Re: routing test\n".to_string();
        if let Some(id) = in_reply_to {
            s.push_str(&format!("In-Reply-To: <{id}@spira>\n"));
        }
        s.push_str("\nNoted.\n");
        s
    }

    #[test_id(tqxsgn1)]
    #[test]
    fn a_reply_to_a_routed_question_says_which_bead_the_next_pass_lifts() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        fs::write(home.join("runes/builder.md"), "# builder persona\n").unwrap();
        let msgid = send_question(
            d.path(),
            "X-Spira-Kind: question\nX-Spira-Work-Bead: sp-work1\n",
        );
        let out = sendmail(&home, d.path(), false, &concierge_reply(&msgid)).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
        assert_eq!(
            out.summary(),
            format!("delivered to concierge; answers <{msgid}@spira> (work bead sp-work1): the next mail.answers pass notes the answer and lifts its ask hold")
        );
    }

    #[test_id(tx1e5c0)]
    #[test]
    fn the_line_promises_only_what_the_pass_does_for_the_originals_headers() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        for (headers, tail) in [
            ("X-Spira-Kind: question\nX-Spira-Bead: sp-ask1\nX-Spira-Work-Bead: sp-work1\n", " (work bead sp-work1, bead sp-ask1): the next mail.answers pass notes the answer and lifts the ask hold on sp-work1"),
            ("X-Spira-Kind: decision\nX-Spira-Bead: sp-dec1\n", " (bead sp-dec1): the next mail.answers pass closes it with the answer"),
            ("X-Spira-Kind: suit\nX-Spira-Bead: sp-suit1\n", " (bead sp-suit1): the next mail.answers pass closes it with the verdict"),
            ("X-Spira-Kind: alert\nX-Spira-Bead: sp-note1\n", " (bead sp-note1): the next mail.answers pass notes the answer on it and lifts no ask hold"),
            ("", " (names no bead): no bead changes"),
        ] {
            let msgid = send_question(d.path(), headers);
            let out = sendmail(&home, d.path(), false, &concierge_reply(&msgid)).unwrap();
            assert_eq!(out.summary(), format!("delivered to {}; answers <{msgid}@spira>{tail}", out.dest_mailbox), "{headers:?}");
        }
    }

    #[test_id(t3zox7k)]
    #[test]
    fn a_revision_copy_says_no_bead_changes() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let msgid = send_question(d.path(), "X-Spira-Work-Bead: sp-work1\n");
        let raw = format!("X-Spira-Kind: revision\n{}", concierge_reply(&msgid));
        let line = sendmail(&home, d.path(), false, &raw).unwrap().summary();
        assert_eq!(line, format!("delivered to concierge; answers <{msgid}@spira> (work bead sp-work1): a revision copy, no bead changes"));
    }

    #[test_id(tc00w0d)]
    #[test]
    fn a_reply_to_no_known_mail_says_no_bead_changes() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let out = sendmail(&home, d.path(), false, &reply_raw(Some("nosuch"))).unwrap();
        assert_eq!(
            out.summary(),
            "delivered to concierge; In-Reply-To <nosuch@spira> matches no mail: no bead changes"
        );
    }

    #[test_id(tau9b6a)]
    #[test]
    fn a_message_answering_nothing_says_no_hold_is_lifted() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let raw =
            "From: Operator <operator@spira>\nSubject: S\nX-Spira-Work-Bead: sp-work1\n\nbody\n";
        let out = sendmail(&home, d.path(), false, raw).unwrap();
        assert_eq!(
            out.summary(),
            "delivered to concierge; answers nothing: no ask hold is lifted"
        );
    }

    #[test_id(t0ro428)]
    #[test]
    fn empty_message_is_refused_and_leaves_every_mailbox_untouched() {
        let d = testkit::TempDir::new("mail-sendmail");
        let root = d.path().join("mail");
        send_plain(&root, "concierge", "A <a@spira>", "seed");
        let snap = |sub: &str| {
            fs::read_dir(root.join("concierge").join(sub))
                .unwrap()
                .count()
        };
        let before = (snap("tmp"), snap("new"), snap("cur"));
        for raw in [
            "", "

  
",
        ] {
            assert!(sendmail(d.path(), &root, false, raw).is_err());
        }
        assert_eq!((snap("tmp"), snap("new"), snap("cur")), before);
    }

    #[test_id(tzrtqej)]
    #[test]
    fn the_flags_add_headers_only_where_stdin_has_none() {
        let id = Some("a@spira");
        let out = compose("X-Spira-Kind: note\n\nbody\n", None, id).unwrap();
        assert!(out.starts_with("In-Reply-To: <a@spira>\n"), "{out}");
        let out = compose("http://x is up\n", None, id).unwrap();
        assert!(out.ends_with("\n\nhttp://x is up\n"), "{out}");
        let raw = "From: A <a@a>\nIn-Reply-To: <a@spira>\nMessage-ID: <m@spira>\n\nb\n";
        assert_eq!(compose(raw, Some("A <a@a>"), id).unwrap(), raw);
        assert!(compose(raw, Some("B <b@b>"), None).is_err());
        assert!(compose("b\n", None, Some("")).is_err());
        let tight = "From:a@b\nIn-Reply-To:<a@spira>\nMessage-ID:<m@spira>\n\nb\n";
        assert_eq!(compose(tight, None, None).unwrap(), tight);
        assert_eq!(compose(tight, None, id).unwrap(), tight);
    }

    #[test_id(tiow8wm)]
    #[test]
    fn an_answer_that_would_be_read_as_headers_alone_is_refused() {
        for raw in [
            "Yes: go ahead.\n",
            "Yes: go ahead.\n\nDetails.\n",
            "Subject: s\n",
        ] {
            assert!(compose(raw, None, Some("a@spira")).is_err(), "{raw:?}");
        }
    }

    #[test_id(t81q3bg)]
    #[test]
    fn first_paragraph_stops_at_the_next_blank_line() {
        let raw =
            "From: A\nSubject: S\n\n\nFirst line.\nSecond line.\n\nIgnored third paragraph.\n";
        assert_eq!(first_paragraph(raw), "First line.\nSecond line.");
    }

    #[test_id(t2j4ej6)]
    #[test]
    fn a_spooled_message_is_readable_back() {
        let d = testkit::TempDir::new("mail-spool");
        let p = spool_message(d.path(), "hello").unwrap();
        assert_eq!(fs::read_to_string(p).unwrap(), "hello");
    }

    #[test_id(t44ltkv)]
    #[test]
    fn a_crlf_reply_body_is_found() {
        let raw = "From: A\r\nSubject: S\r\n\r\nApprove it.\r\nMore.\r\n\r\nIgnored.\r\n";
        assert_eq!(first_paragraph(raw), "Approve it.\nMore.");
    }

    // covers: UC-operator-channel-17

    #[test_id(tp0jp21)]
    #[test]
    fn reply_routes_to_the_senders_mailbox_when_one_exists() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        maildir::mail_ensure(&d.path().join("gate")).unwrap();
        let msgid = send_plain(d.path(), "uc17-orig1", "Gate <gate@spira>", "routing test");
        let out = sendmail(&home, d.path(), false, &reply_raw(Some(&msgid))).unwrap();
        assert_eq!(out.dest_mailbox, "gate");
    }

    // covers: UC-operator-channel-17

    #[test_id(tp3jefs)]
    #[test]
    fn reply_to_a_runes_persona_routes_to_concierge_even_with_a_same_named_mailbox() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        fs::write(home.join("runes/builder.md"), "# builder persona\n").unwrap();
        maildir::mail_ensure(&d.path().join("builder")).unwrap();
        let msgid = send_plain(
            d.path(),
            "uc17-orig2",
            "Builder <builder@spira>",
            "routing test",
        );
        let out = sendmail(&home, d.path(), false, &reply_raw(Some(&msgid))).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
    }

    // covers: UC-operator-channel-17

    #[test_id(ttswmoh)]
    #[test]
    fn reply_with_no_sender_mailbox_and_no_persona_routes_to_concierge() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let msgid = send_plain(
            d.path(),
            "uc17-orig3",
            "Landing gate <nobox@spira>",
            "routing test",
        );
        let out = sendmail(&home, d.path(), false, &reply_raw(Some(&msgid))).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
    }

    // covers: UC-operator-channel-17

    #[test_id(tc6khhx)]
    #[test]
    fn reply_with_no_in_reply_to_routes_to_concierge() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let out = sendmail(&home, d.path(), false, &reply_raw(None)).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
    }

    #[test_id(tw78bfu)]
    #[test]
    fn a_reply_routed_to_its_own_senders_mailbox_is_filed_read() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        fs::write(home.join("runes/builder.md"), "# builder persona\n").unwrap();
        let msgid = send_plain(d.path(), "builder", "Builder <builder@spira>", "ask");
        let raw = format!("From: Concierge <concierge@spira>\nSubject: Re: ask\nIn-Reply-To: <{msgid}@spira>\n\nDone.\n");
        let out = sendmail(&home, d.path(), false, &raw).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
        let names = |mb: &str, sub: &str| -> Vec<String> {
            fs::read_dir(d.path().join(mb).join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        assert!(names("concierge", "new").is_empty());
        let cur = names("concierge", "cur");
        assert_eq!(cur.len(), 1);
        assert!(cur[0].ends_with(":2,S"), "{cur:?}");
        assert_eq!(names("builder", "cur"), vec![format!("{msgid}:2,RS")]);
    }

    #[test_id(ttkk0bp)]
    #[test]
    fn a_reply_from_another_sender_routed_to_concierge_stays_new() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        fs::write(home.join("runes/builder.md"), "# builder persona\n").unwrap();
        let msgid = send_plain(d.path(), "builder", "Builder <builder@spira>", "ask");
        sendmail(&home, d.path(), false, &reply_raw(Some(&msgid))).unwrap();
        assert_eq!(
            fs::read_dir(d.path().join("concierge/new"))
                .unwrap()
                .count(),
            1
        );
    }

    // covers: UC-operator-channel-07

    #[test_id(t7t0k0z)]
    #[test]
    fn a_reply_marks_the_original_seen_and_replied_in_cur_and_touches_no_bead() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let msgid = send_plain(d.path(), "gate", "Gate <gate@spira>", "Enable feature?");
        let raw = format!("From: Operator <operator@spira>\nSubject: Re: Enable feature?\nIn-Reply-To: <{msgid}@spira>\n\nApprove it.\n");
        sendmail(&home, d.path(), false, &raw).unwrap();
        let names = |sub: &str| -> Vec<String> {
            fs::read_dir(d.path().join("gate").join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        assert_eq!(
            names("new").len(),
            1,
            "the original left new/: {:?}",
            names("new")
        );
        assert!(
            names("new").iter().all(|n| !n.contains(":2,")),
            "the delivered reply stays unflagged in new/"
        );
        assert_eq!(names("cur"), vec![format!("{msgid}:2,RS")]);
    }

    // covers: UC-operator-channel-07

    #[test_id(teyc660)]
    #[test]
    fn a_reply_to_an_already_seen_original_keeps_it_in_cur_with_s_and_gains_r() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let msgid = send_plain(d.path(), "gate", "Gate <gate@spira>", "Enable feature?");
        let gate = d.path().join("gate");
        fs::rename(
            gate.join("new").join(&msgid),
            gate.join("cur").join(format!("{msgid}:2,S")),
        )
        .unwrap();
        let raw = format!("From: Operator <operator@spira>\nSubject: Re: x\nIn-Reply-To: <{msgid}@spira>\n\nOk.\n");
        sendmail(&home, d.path(), false, &raw).unwrap();
        assert!(gate.join("cur").join(format!("{msgid}:2,RS")).is_file());
        assert_eq!(fs::read_dir(gate.join("new")).unwrap().count(), 1);
    }

    #[test_id(tqts9sw)]
    #[test]
    fn a_named_destination_overrides_routing_and_leaves_the_original_unflagged() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let msgid = send_plain(d.path(), "gate", "Gate <gate@spira>", "Enable feature?");
        let out = sendmail_to(
            &home,
            d.path(),
            false,
            &reply_raw(Some(&msgid)),
            Some("operator"),
        )
        .unwrap();
        assert_eq!(out.dest_mailbox, "operator");
        assert_eq!(
            fs::read_dir(d.path().join("operator").join("new"))
                .unwrap()
                .count(),
            1
        );
        assert!(d.path().join("gate").join("new").join(&msgid).is_file());
    }

    #[test_id(t876kmc)]
    #[test]
    fn mute_sendmail_delivers_straight_into_cur_already_seen() {
        let d = testkit::TempDir::new("mail-sendmail");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("runes")).unwrap();
        let raw = "From: Someone <s@s>\nSubject: raw muted\n\nbody\n";
        let out = sendmail(&home, d.path(), true, raw).unwrap();
        assert_eq!(out.dest_mailbox, "concierge");
        assert!(out.delivered_path.to_string_lossy().contains("/cur/"));
        assert!(out.delivered_path.to_string_lossy().ends_with(":2,S"));
    }
}

#[cfg(test)]
mod empty_stdin_tests {
    use super::*;

    #[test_id(t8sfc0c)]
    #[test]
    fn sendmail_of_an_empty_message_delivers_nothing() {
        let d = testkit::TempDir::new("sendmail-empty");
        let root = d.path().join("mail");
        assert!(sendmail(d.path(), &root, false, "").is_err());
        let n = |sub: &str| maildir::sorted_entries(&root.join("concierge").join(sub)).len();
        assert_eq!(n("new") + n("cur"), 0);
    }
}
