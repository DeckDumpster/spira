//! What is said on a question after it is put, and asking back without answering it.
//!
//! Every reply in a question's thread is copied into `<mail_root>/thread/cur`, which no reader
//! owns: a teardown or a tidy of the box it was delivered to takes nothing from the thread.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::maildir;
use crate::message;
use crate::sendmail::{find_message_by_id, from_localpart, reply_mailbox, sendmail_to};

pub const MAILBOX: &str = "thread";
/// The operator's question back. It answers nothing.
pub const ASK_BACK: &str = "ask-back";
/// An agent's reply on a question that was asked back on. It answers nothing.
pub const SAID: &str = "said";
/// Ends an ask-back's words; what follows tells its reader how to reply.
const SIGNATURE: &str = "\n-- \n";
/// The actor `reply` answers under.
const REPLY_ACTOR: &str = "claude";

fn head(text: &str, name: &str) -> String {
    message::header_ci_before_blank(text, name)
}

fn bare(id: &str) -> &str {
    id.trim().trim_matches(['<', '>'])
}

/// A reply no pass applies to the store.
pub fn answers_nothing(text: &str) -> bool {
    matches!(
        head(text, "x-spira-kind").as_str(),
        "revision" | ASK_BACK | SAID
    )
}

/// The words of a message, without an ask-back's instructions.
pub fn words(text: &str) -> String {
    let body = crate::sendmail::whole_body(text);
    match head(text, "x-spira-kind") == ASK_BACK {
        true => body
            .rsplit_once(SIGNATURE)
            .map_or(body.clone(), |(said, _)| said.to_string()),
        false => body,
    }
}

fn copy_of(mail_root: &Path, msgid: &str) -> Option<PathBuf> {
    maildir::find_named(&mail_root.join(MAILBOX), "cur", &maildir::name_of_id(msgid))
}

/// One message of one question's thread.
pub struct Message {
    pub ask: String,
    pub text: String,
    at: SystemTime,
}

/// Every thread message, oldest first.
pub fn messages(mail_root: &Path) -> Vec<Message> {
    let mut out: Vec<Message> = maildir::sorted_entries(&mail_root.join(MAILBOX).join("cur"))
        .iter()
        .filter_map(|f| {
            let text = maildir::read_text(f).ok()?;
            let at = fs::metadata(f).and_then(|m| m.modified()).ok()?;
            Some(Message {
                ask: head(&text, "x-spira-thread"),
                text,
                at,
            })
        })
        .collect();
    out.sort_by_key(|m| m.at);
    out
}

/// The asks whose last word is the operator's question back: the ask waits on the other side.
pub fn asked_back(mail_root: &Path) -> BTreeSet<String> {
    let mut last: BTreeMap<String, bool> = BTreeMap::new();
    for m in messages(mail_root) {
        last.insert(m.ask, head(&m.text, "x-spira-kind") == ASK_BACK);
    }
    last.into_iter()
        .filter_map(|(ask, back)| back.then_some(ask))
        .collect()
}

/// The ask whose thread a reply to `original` belongs to.
pub(crate) fn of(mail_root: &Path, original: &str, in_reply_to: &str) -> Option<String> {
    let question = matches!(
        head(original, "x-spira-kind").as_str(),
        "question" | "decision"
    );
    let ask = match question {
        true => head(original, "x-spira-bead"),
        false => head(
            &maildir::read_text(&copy_of(mail_root, in_reply_to)?).ok()?,
            "x-spira-thread",
        ),
    };
    (!ask.is_empty()).then_some(ask)
}

fn asked_marker(mail_root: &Path, ask: &str) -> PathBuf {
    mail_root
        .join(MAILBOX)
        .join("asked")
        .join(maildir::name_of_id(ask))
}

/// `raw` marked as answering nothing, when it is an agent speaking on a question that was asked
/// back on. The operator's own reply to the question is still his answer.
pub(crate) fn marked(
    mail_root: &Path,
    home: &Path,
    ask: &str,
    original: &str,
    raw: &str,
) -> Option<String> {
    if answers_nothing(raw) {
        return None;
    }
    let to_ask_back = head(original, "x-spira-kind") == ASK_BACK;
    let actor = from_localpart(&head(raw, "from"));
    let agent = actor == REPLY_ACTOR
        || (!actor.is_empty() && home.join("runes").join(format!("{actor}.md")).is_file());
    let said = to_ask_back || (agent && asked_marker(mail_root, ask).exists());
    said.then(|| format!("X-Spira-Kind: {SAID}\n{raw}"))
}

/// Copies a delivered reply into `ask`'s thread.
pub(crate) fn keep(mail_root: &Path, ask: &str, raw: &str) -> Result<(), String> {
    let dir = mail_root.join(MAILBOX);
    let fail = |e: std::io::Error| format!("delivered, but not kept on the question: {e}");
    maildir::mail_ensure(&dir).map_err(fail)?;
    let id = head(raw, "message-id");
    let name = match id.is_empty() {
        true => maildir::mint_msgid(),
        false => maildir::name_of_id(&id),
    };
    let date = match head(raw, "date").is_empty() {
        true => format!("Date: {}\n", crate::rfc822::now()),
        false => String::new(),
    };
    let tmp = dir.join("tmp").join(&name);
    fs::write(&tmp, format!("X-Spira-Thread: {ask}\n{date}{raw}")).map_err(fail)?;
    fs::rename(&tmp, dir.join("cur").join(&name)).map_err(fail)?;
    if head(raw, "x-spira-kind") == ASK_BACK {
        let marker = asked_marker(mail_root, ask);
        if let Some(parent) = marker.parent() {
            fs::create_dir_all(parent).map_err(fail)?;
        }
        fs::write(marker, "").map_err(fail)?;
    }
    Ok(())
}

/// Where an ask-back goes: the asker's live session when the asker is a dwarf that has one, else
/// the mailbox a reply to the question is routed to.
fn asker(mail_root: &Path, run_dir: &Path, home: &Path, question: &str) -> String {
    let from = head(question, "from");
    let actor = from_localpart(&from);
    let persona = actor != "concierge" && home.join("runes").join(format!("{actor}.md")).is_file();
    let session = persona.then(|| {
        ::bead::claimdesc::live_dwarf_mailbox(
            &head(question, "x-spira-work-bead"),
            &run_dir.to_string_lossy(),
            &mail_root.to_string_lossy(),
        )
    });
    session
        .flatten()
        .unwrap_or_else(|| reply_mailbox(&from, home, mail_root))
}

/// The operator's `said` back on the question mailed as `question_id`: delivered to whoever asked,
/// or to the Concierge, and kept on the thread. The same words before anyone else has spoken are
/// one message.
pub fn ask_back(
    mail_root: &Path,
    run_dir: &Path,
    home: &Path,
    actor: &str,
    channel: &str,
    question_id: &str,
    said: &str,
) -> Result<(), String> {
    let question = find_message_by_id(mail_root, question_id)
        .and_then(|p| maildir::read_text(&p).ok())
        .ok_or_else(|| format!("the question's mail <{question_id}> cannot be read"))?;
    let ask = head(&question, "x-spira-bead");
    let heard = messages(mail_root)
        .iter()
        .filter(|m| m.ask == ask && head(&m.text, "x-spira-kind") != ASK_BACK)
        .count();
    let id = format!(
        "back-{ask}-{}@spira",
        maildir::name_of_id(&format!("{heard}:{said}"))
    );
    if copy_of(mail_root, &id).is_some() {
        return Ok(());
    }
    let header = message::header("From", &format!("{actor} <{actor}@spira>"))?
        + &message::header(
            "Subject",
            &format!("Asked back: {}", head(&question, "subject")),
        )?
        + &message::header("X-Spira-Kind", ASK_BACK)?
        + &message::header("X-Spira-Channel", channel)?;
    let send = |to: &str| {
        let raw = format!(
            "{header}X-Spira-To: {to}\nDate: {}\nMessage-ID: <{id}>\nIn-Reply-To: <{}>\n\n{said}{SIGNATURE}{actor} asks back on {ask}. The question stays open; this is not an answer to act on.\nReply with `mail sendmail --from \"<Name> <name@spira>\" --in-reply-to \"<{id}>\"`, your reply on stdin.\nTo change the recommendation, start stdin with `X-Spira-Default: <new default>` and a blank line.\n",
            crate::rfc822::now(),
            bare(question_id),
        );
        sendmail_to(home, mail_root, false, &raw, Some(to)).map(|_| ())
    };
    let to = asker(mail_root, run_dir, home, &question);
    send(&to).or_else(|e| match to == "concierge" {
        true => Err(e),
        false => send("concierge"),
    })
}

/// Sends the Concierge every unreplied ask-back whose dwarf session no longer holds it. Returns
/// how many were sent.
pub fn carry(mail_root: &Path, run_dir: &Path) -> Result<usize, String> {
    let thread = messages(mail_root);
    let mut carried = 0;
    for (i, m) in thread.iter().enumerate() {
        let to = head(&m.text, "x-spira-to");
        let Some(bead) = to.strip_prefix("dwarf-") else {
            continue;
        };
        let replied = thread[i + 1..]
            .iter()
            .any(|l| l.ask == m.ask && head(&l.text, "x-spira-kind") != ASK_BACK);
        if replied || head(&m.text, "x-spira-kind") != ASK_BACK {
            continue;
        }
        let name = maildir::name_of_id(&head(&m.text, "message-id"));
        let marker = mail_root.join(MAILBOX).join("carried").join(&name);
        if marker.exists() {
            continue;
        }
        let session = mail_root.join(&to);
        let held = ["new", "cur"]
            .iter()
            .any(|sub| maildir::find_named(&session, sub, &name).is_some())
            && ::bead::claimdesc::live_dwarf_mailbox(
                bead,
                &run_dir.to_string_lossy(),
                &mail_root.to_string_lossy(),
            )
            .is_some();
        if held {
            continue;
        }
        let dir = mail_root.join("concierge");
        let fail = |e: std::io::Error| format!("cannot carry an ask-back to the Concierge: {e}");
        maildir::mail_ensure(&dir).map_err(fail)?;
        fs::write(dir.join("tmp").join(&name), &m.text).map_err(fail)?;
        maildir::mail_deliver(&dir, &name, false).map_err(fail)?;
        fs::create_dir_all(mail_root.join(MAILBOX).join("carried")).map_err(fail)?;
        fs::write(marker, "").map_err(fail)?;
        carried += 1;
    }
    Ok(carried)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile;
    use crate::sendmail::sendmail;

    struct Fx(testkit::TempDir);

    impl Fx {
        /// A question `asker` put about `sp-work`, in the operator's box.
        fn new(asker: &str) -> Fx {
            let fx = Fx(testkit::TempDir::new("mail-thread"));
            fs::create_dir_all(fx.home().join("runes")).unwrap();
            for persona in ["builder", "concierge"] {
                fs::write(fx.home().join("runes").join(format!("{persona}.md")), "").unwrap();
            }
            for mbox in ["operator", "concierge"] {
                maildir::mail_ensure(&fx.root().join(mbox)).unwrap();
            }
            fs::create_dir_all(fx.run()).unwrap();
            fs::write(
                fx.root().join("operator/new/q1"),
                format!("From: {asker} <{asker}@spira>\nSubject: May I? [sp-ask]\nX-Spira-Kind: question\nX-Spira-Bead: sp-ask\nX-Spira-Work-Bead: sp-work\nMessage-ID: <q1@spira>\n\nq\n"),
            )
            .unwrap();
            fx
        }
        fn root(&self) -> PathBuf {
            self.0.path().join("mail")
        }
        fn run(&self) -> PathBuf {
            self.0.path().join("run")
        }
        fn home(&self) -> PathBuf {
            self.0.path().join("home")
        }
        fn session(&self) -> PathBuf {
            let pid = self.run().join("dwarf-builder-sp-work.pid");
            fs::write(&pid, std::process::id().to_string()).unwrap();
            fs::write(pid.with_extension("lease"), "99999999999").unwrap();
            maildir::mail_ensure(&self.root().join("dwarf-sp-work")).unwrap();
            pid
        }
        fn back(&self, said: &str) {
            ask_back(
                &self.root(),
                &self.run(),
                &self.home(),
                "boss",
                "loom",
                "q1@spira",
                said,
            )
            .unwrap();
        }
        fn reply(&self, from: &str, to: &str, extra: &str) {
            let raw = format!(
                "From: {from}\n{extra}Message-ID: <{}@spira>\nIn-Reply-To: <{to}>\n\nbecause\n",
                maildir::mint_msgid()
            );
            sendmail(&self.home(), &self.root(), false, &raw).unwrap();
        }
        fn count(&self, mbox: &str) -> usize {
            ["new", "cur"]
                .iter()
                .map(|s| maildir::sorted_entries(&self.root().join(mbox).join(s)).len())
                .sum()
        }
        fn answers(&self) -> Vec<String> {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            reconcile::pending(&self.root(), &self.0.path().join("ledger"), now)
                .into_iter()
                .map(|p| p.actor)
                .collect()
        }
        fn last_back(&self) -> String {
            let back = messages(&self.root())
                .into_iter()
                .rfind(|m| head(&m.text, "x-spira-kind") == ASK_BACK)
                .unwrap();
            bare(&head(&back.text, "message-id")).to_string()
        }
    }

    // covers: UC-operator-channel-15
    #[test_id(t3kq7wd)]
    #[test]
    fn asking_back_answers_nothing_and_agents_reply_without_closing_until_he_answers() {
        let fx = Fx::new("concierge");
        fx.back("why?");
        fx.back("why?");
        assert_eq!(fx.count("concierge"), 1, "one message sent twice is one");
        assert!(asked_back(&fx.root()).contains("sp-ask"));
        fx.reply("Concierge <concierge@spira>", &fx.last_back(), "");
        fx.reply("claude <claude@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), Vec::<String>::new());
        assert!(asked_back(&fx.root()).is_empty());
        fx.back("why?");
        assert!(
            asked_back(&fx.root()).contains("sp-ask"),
            "after a reply it is asked again"
        );
        fx.reply("boss <boss@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), ["boss"], "his mail reply is still his answer");
    }

    // covers: UC-operator-channel-15
    #[test_id(t8mz2ch)]
    #[test]
    fn an_agents_reply_to_a_question_nobody_asked_back_on_answers_it_as_before() {
        let fx = Fx::new("concierge");
        fx.reply("claude <claude@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), ["claude"]);
    }

    // covers: UC-operator-channel-12
    #[test_id(tq4n9xe)]
    #[test]
    fn a_live_asker_gets_the_ask_back_and_the_concierge_gets_it_if_the_session_ends_unreplied() {
        let fx = Fx::new("builder");
        let pid = fx.session();
        fx.back("why?");
        assert_eq!((fx.count("dwarf-sp-work"), fx.count("concierge")), (1, 0));
        assert_eq!(carry(&fx.root(), &fx.run()), Ok(0));
        fs::remove_file(pid).unwrap();
        fs::remove_dir_all(fx.root().join("dwarf-sp-work")).unwrap();
        assert_eq!(carry(&fx.root(), &fx.run()), Ok(1));
        assert_eq!(carry(&fx.root(), &fx.run()), Ok(0));
        assert_eq!(fx.count("concierge"), 1);

        let ended = Fx::new("builder");
        ended.back("why?");
        assert_eq!(ended.count("concierge"), 1, "no session: the Concierge");

        let replied = Fx::new("builder");
        let pid = replied.session();
        replied.back("why?");
        replied.reply("Builder <builder@spira>", &replied.last_back(), "");
        fs::remove_file(pid).unwrap();
        assert_eq!(carry(&replied.root(), &replied.run()), Ok(0));
    }
}
