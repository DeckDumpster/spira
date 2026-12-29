//! The command surface: `send`, `list`, `read`, `count`, `done` and `ensure`. `sendmail`
//! and `tidy` are big enough to own their own
//! modules (`sendmail.rs`, `tidy.rs`); everything else lives here. Every function takes its
//! inputs explicitly (no reads of `std::env` below `main.rs`) so each is a plain unit test.

use spira_store::asks::Lookup;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::bead::{self, Bd};
use crate::env::Env;
use crate::kinds;
use crate::lc;
use crate::lint::{self, LintInput};
use crate::maildir;
use crate::message;
use crate::repeat;
use crate::rfc822;
use crate::tidy;

/// A caller whose write end never closes gets a refusal near `budget_ms`, not a hang
/// (sop-mail-send-loom-splice-hang) — mail.sh's `timeout "$budget_s" cat`.
pub fn read_body_deadline(budget_ms: u64) -> Result<String, String> {
    let budget_ms = budget_ms.max(100);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(Duration::from_millis(budget_ms)) {
        Ok(buf) => Ok(String::from_utf8_lossy(&buf).into_owned()),
        Err(_) => Err(format!(
            "stdin read exceeded {budget_ms}ms deadline (SPIRA_LOOM_BUDGET_MS) — refusing to hang; ensure the body is piped and stdin is closed"
        )),
    }
}

pub struct SendArgs<'a> {
    pub mailbox: &'a str,
    pub from: Option<&'a str>,
    pub subject: &'a str,
    pub kind: &'a str,
    pub default: &'a str,
    pub class: &'a str,
    pub bead: &'a str,
    pub urgent: bool,
    pub digest: bool,
    pub dry_run: bool,
    pub requested_by: &'a str,
}

#[derive(Debug)]
pub struct SendOutcome {
    pub delivered_path: PathBuf,
    pub x_bead: Option<String>,
    pub steps: Vec<String>,
    /// Where the message went, after any reroute or `dwarf:` mapping.
    pub mailbox: String,
    pub rerouted: Option<String>,
    /// The ask bead this send filed. `x_bead` also carries a cited bead, which is no ask.
    pub ask_bead: Option<String>,
}

/// What `mail send` prints on stdout; an error is a non-zero exit.
pub fn stdout_lines(out: &SendOutcome, dry_run: bool) -> Result<Vec<String>, String> {
    if dry_run {
        return Ok(out
            .steps
            .iter()
            .map(|s| format!("mail send --dry-run: {s}"))
            .collect());
    }
    sent_line(out).map(|line| vec![line])
}

/// The one stdout line of a delivered `mail send`. An outcome naming no message is an error:
/// success is never reported without an id.
pub fn sent_line(out: &SendOutcome) -> Result<String, String> {
    let name = out
        .delivered_path
        .file_name()
        .map(|f| f.to_string_lossy())
        .unwrap_or_default();
    let msgid = name.split(':').next().unwrap_or("");
    if msgid.trim().is_empty() {
        return Err("nothing was delivered: the send returned no message path".to_string());
    }
    let mut line = format!("mail send: sent {msgid} to {}", out.mailbox);
    if let Some(ask) = &out.ask_bead {
        line.push_str(&format!("; ask {ask}"));
    }
    if let Some(why) = &out.rerouted {
        line.push_str(&format!(" (rerouted from operator: {why})"));
    }
    Ok(line)
}

/// Each escalation class of law-escalate-decisions-not-problems with the spellings it is accepted under.
pub const ESCALATION_CLASSES: [(&str, &[&str]); 4] = [
    ("permissions", &["permission"]),
    ("policy", &[]),
    (
        "destructive",
        &[
            "destructive-on-production-data",
            "destructive-or-irreversible-on-production-data",
        ],
    ),
    ("design", &[]),
];

pub fn canonical_class(class: &str) -> Option<&'static str> {
    let c = class.trim().to_ascii_lowercase();
    ESCALATION_CLASSES
        .iter()
        .find(|(name, aliases)| *name == c || aliases.contains(&c.as_str()))
        .map(|(name, _)| *name)
}

pub fn class_names() -> String {
    ESCALATION_CLASSES
        .iter()
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The sender-side refusal for a declared class that names no escalation class.
pub fn unknown_class_refusal(class: &str) -> Option<String> {
    if class.trim().is_empty() || canonical_class(class).is_some() {
        return None;
    }
    Some(format!(
        "unknown --class '{class}'; the escalation classes are: {}",
        class_names()
    ))
}

/// A body that satisfies both the kind's required sections and the routing's class basis;
/// `send` appends the `Default:`/`Class:` lines the bead lint reads from `--default` and `--class`.
pub const ASK_EXAMPLE_BODY: &str = "## Question\n<the decision, as a question>\n\n## Default\n<what you will do if no answer comes>\n\n## Class basis\n<why this is one of the classes>\n\n## What was read\n<the approved designs, operator rulings and statutes you read, and why none of them answers this>\n";

/// Every way a dwarf's decision ask for the operator does not qualify, empty if it does. A class
/// is supported only when declared, one of `ESCALATION_CLASSES`, and argued in a non-empty
/// `## Class basis` section (law-escalate-decisions-not-problems). `## What was read` is only
/// required to be filled (law-an-approved-text-answers-the-question); nothing judges it.
pub fn ask_shape_gaps(class: &str, default: &str, body: &str) -> Vec<String> {
    let mut gaps = Vec::new();
    if default.trim().is_empty() {
        gaps.push("no --default stated".to_string());
    }
    if class.is_empty() {
        gaps.push(format!("no --class declared (one of: {})", class_names()));
    } else if let Some(why) = unknown_class_refusal(class) {
        gaps.push(why);
    }
    for section in ["Question", "Default", "Class basis", "What was read"] {
        if kinds::section_empty(section, body) {
            gaps.push(format!("body has no filled '## {section}' section"));
        }
    }
    gaps
}

/// The refusal text for `gaps`, naming the whole shape and a complete example.
pub fn ask_shape_message(gaps: &[String]) -> String {
    format!(
        "{}. An ask for the operator needs --kind question, --default, --class <{}> and a body with all of these sections, ## What was read among them:\n{ASK_EXAMPLE_BODY}",
        gaps.join("; "),
        class_names().replace(", ", "|")
    )
}

/// Why a dwarf's decision ask for the operator does not qualify, or None if it does.
pub fn class_refusal(class: &str, default: &str, body: &str) -> Option<String> {
    let routing_ok = !default.trim().is_empty()
        && canonical_class(class).is_some()
        && !kinds::section_empty("Class basis", body)
        && !kinds::section_empty("What was read", body);
    (!routing_ok).then(|| ask_shape_message(&ask_shape_gaps(class, default, body)))
}

/// Why a mail for the operator does not belong in the operator mailbox, or None if it does.
pub fn operator_refusal(
    kind: &str,
    default: &str,
    class: &str,
    body: &str,
    requested_by: &str,
) -> Option<String> {
    if kind == "report" {
        return if requested_by.trim().is_empty() {
            Some("kind 'report' is admitted only with --requested-by \"<the operator's words>\" citing his request for it".to_string())
        } else {
            None
        };
    }
    if kind != "question" && kind != "decision" {
        return Some(format!("kind '{kind}' is not a decision ask; a write-up the operator asked for goes as --kind report --requested-by \"<his words>\""));
    }
    class_refusal(class, default, body)
}

/// Why the operator's door turns a send away. The kind is judged first: a kind that asks nothing
/// is turned away whatever flag or override the sender sets.
fn door_refusal(args: &SendArgs, body: &str, overridden: bool) -> Option<String> {
    match args.kind {
        "question" | "decision" | "alert" if overridden => None,
        "question" | "decision" | "alert" | "report" => operator_refusal(args.kind, args.default, args.class, body, args.requested_by),
        kind => Some(format!("kind '{kind}' is never admitted to the operator: it reports and asks nothing (law-wake-only-for-what-must-be-decided)")),
    }
}

const PROBE_MARKERS: [&str; 4] = ["probe", "deleteme", "plumbing test", "test ping"];

/// The probe marker an operator-bound message carries in its subject or first body line.
pub fn probe_marker(subject: &str, body: &str) -> Option<&'static str> {
    let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let hay = format!("{}\n{}", subject.to_lowercase(), first.to_lowercase());
    PROBE_MARKERS.iter().copied().find(|m| hay.contains(m))
}

const ASK_KEY_WINDOW_S: u64 = 86_400;

/// The statute check on an ask or escalation's own text, before it is filed or delivered.
/// Returns the line to record in the body; an unreadable registry refuses. An empty
/// `SPIRA_STATUTE_GUARDS` is the only inert setting.
fn statute_check(env: &Env, subject: &str, body: &str) -> Result<Option<String>, String> {
    if env.statute_guards.is_empty() {
        return Ok(None);
    }
    let registry = fs::read_to_string(&env.statute_guards).map_err(|e| {
        format!(
            "refusing: cannot read the statute registry {}: {e}",
            env.statute_guards
        )
    })?;
    let judged = ::bead::statute::without_reports(&format!("{subject}\n{body}"));
    match ::bead::statute::gate(&registry, &judged, env.statute_considered.clone())? {
        Some(a) => {
            eprint!("{}", a.shown);
            Ok(Some(a.line))
        }
        None => Ok(None),
    }
}

/// The question's own words: subject, default and the body without its account of what was read.
fn question_words(subject: &str, default: &str, body: &str) -> String {
    let mut keep = true;
    let mut out = format!("{subject}\n{default}\n");
    for line in body.lines() {
        if let Some(head) = line.strip_prefix("## ") {
            keep = !matches!(head.trim(), "What was read" | "Class basis");
            continue;
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The rulings that may already answer a question, answers-sentences first. A failure is the
/// caller's to report; it never stops the question.
fn find_rulings(
    env: &Env,
    subject: &str,
    default: &str,
    body: &str,
) -> Result<Vec<statute_check::Ranked>, String> {
    if env.statute_dir.as_os_str().is_empty() {
        return Err("no statute directory is configured".to_string());
    }
    let shelf = statute_check::load_shelf(&env.statute_dir)?;
    let vocab = statute_check::Vocab::load(&env.home.join("statute-vocab")).unwrap_or_default();
    Ok(statute_check::candidates(
        &shelf,
        &vocab,
        &question_words(subject, default, body),
        statute_check::DEFAULT_MAX,
    ))
}

pub type DeliverFn<'a> = &'a dyn Fn(&Path, &str, &str, bool) -> Result<PathBuf, String>;

/// The delivery [`send`] makes.
pub fn deliver_to_maildir(
    dir: &Path,
    msgid: &str,
    msg: &str,
    mute: bool,
) -> Result<PathBuf, String> {
    maildir::mail_ensure(dir)
        .map_err(|e| format!("cannot create mailbox {}: {e}", dir.display()))?;
    let tmp = dir.join("tmp").join(msgid);
    if let Err(e) = fs::write(&tmp, msg) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write message: {e}"));
    }
    maildir::mail_deliver(dir, msgid, mute).map_err(|e| format!("cannot deliver message: {e}"))
}

pub fn send(bd: &dyn Bd, env: &Env, args: &SendArgs, body: String) -> Result<SendOutcome, String> {
    send_with(bd, env, args, body, &deliver_to_maildir)
}

/// [`send`] as the `mail send` CLI runs it: the send, then its alarm attempt recorded in the
/// run directory (said on stderr when the record cannot be written). An in-process sender
/// calls this where it used to spawn `mail send`.
pub fn send_recorded(
    bd: &dyn Bd,
    env: &Env,
    args: &SendArgs,
    body: String,
) -> Result<SendOutcome, String> {
    send_recorded_with(
        bd,
        env,
        args,
        body,
        &deliver_to_maildir,
        &tsd::default_host(),
    )
}

fn send_recorded_with(
    bd: &dyn Bd,
    env: &Env,
    args: &SendArgs,
    body: String,
    deliver: DeliverFn,
    host: &str,
) -> Result<SendOutcome, String> {
    let result = send_with(bd, env, args, body.clone(), deliver);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Some(a) = attempt_of_send(args, &body, &result, now) {
        if let Err(e) = a.write(&env.run_dir, host) {
            eprintln!("mail: send attempt not recorded: {e}");
        }
    }
    result
}

pub fn send_with(
    bd: &dyn Bd,
    env: &Env,
    args: &SendArgs,
    mut body: String,
    deliver: DeliverFn,
) -> Result<SendOutcome, String> {
    if body.trim().is_empty() {
        return Err(format!(
            "the message body is empty — mail send reads the body from stdin (mail send {} … < body; through work: work ask … --body-file -); nothing was sent",
            args.mailbox
        ));
    }
    let mut mailbox = args.mailbox.to_string();
    maildir::mailbox_valid(&mailbox)?;
    let mut steps = vec![format!("mailbox {mailbox}: valid")];

    if mailbox == "operator" && !args.dry_run {
        if let Some(m) = probe_marker(args.subject, &body) {
            return Err(format!(
                "refusing a probe to the operator ('{m}' in the subject or opening line) — a real ask in the queue pages a human. To exercise the plumbing, add --dry-run (work ask --dry-run): every step runs and nothing is filed or delivered."
            ));
        }
    }

    if mailbox == "operator" && env.operator_considered.is_none() {
        if let Some(why) = unknown_class_refusal(args.class) {
            return Err(why);
        }
    }

    let sent_body = body.clone();
    let mut rerouted: Option<String> = None;
    if mailbox == "operator" {
        if let Some(why) = door_refusal(args, &body, env.operator_considered.is_some()) {
            if matches!(args.kind, "question" | "decision") {
                if env.lint_considered.is_none() {
                    let from = args
                        .from
                        .map(str::to_string)
                        .or_else(|| env.mail_from.clone())
                        .unwrap_or_default();
                    let input = LintInput {
                        from: &from,
                        subject: args.subject,
                        kind: args.kind,
                        default: args.default,
                        urgent: args.urgent,
                        body: &sent_body,
                        digest: args.digest,
                    };
                    lint::lint_check(&input, &env.kinds_dir, env.id_prefix_for_regex())?;
                }
                return Err(format!("refusing an ask for the operator — {why}"));
            }
            eprintln!(
                "mail: routed to the concierge, not the operator — {why}. The operator mailbox admits only asks with a class, a default and the sections above, a requested report, and an alert from a sender that declares an operator override; everything else is the concierge's judgement, and carries no ask label."
            );
            body = format!("(Routed here from an operator mail: {why}.)\n\n{body}");
            mailbox = "concierge".to_string();
            rerouted = Some(why);
        }
    }
    if (mailbox == "operator" || mailbox == "concierge") && !args.digest {
        if let Some(line) = statute_check(env, args.subject, &body)? {
            steps.push(line.clone());
            body = format!("{line}\n\n{body}");
        }
    }
    let mut lookup: Option<Lookup> = None;
    if (mailbox == "operator" || mailbox == "concierge")
        && matches!(args.kind, "question" | "decision")
    {
        match find_rulings(env, args.subject, args.default, &body) {
            Ok(hits) if !hits.is_empty() => {
                let found: Vec<String> = hits.iter().map(|h| h.statute.slug.clone()).collect();
                eprintln!(
                    "mail: these rulings may already answer this question. If one does, withdraw it, quoting the ruling:\n\n{}",
                    statute_check::render(&hits)
                );
                let line = format!(
                    "Rulings found that may already answer this: {}",
                    found.join(", ")
                );
                steps.push(line.clone());
                body = format!("{line}\n\n{body}");
                lookup = Some(Lookup::Found(found));
            }
            Ok(_) => lookup = Some(Lookup::NoneFound),
            Err(e) => {
                eprintln!(
                    "mail: the ruling lookup failed ({e}); the question is delivered without it, so this is not \"no ruling found\""
                );
                lookup = Some(Lookup::Failed);
            }
        }
    }
    steps.push(match mailbox.as_str() {
        "concierge" if rerouted.is_some() => {
            "route: concierge (rerouted: ask does not qualify for the operator)".to_string()
        }
        m => format!("route: {m}"),
    });

    if let Some(bid) = mailbox.strip_prefix("dwarf:") {
        let bid = bid.to_string();
        mailbox = format!("dwarf-{bid}");
        if !env.mail_root.join(&mailbox).join("new").is_dir() {
            return Err(format!(
                "dwarf:{bid}: no live mailbox — bead is not claimed by a live dwarf"
            ));
        }
    }

    let from = args
        .from
        .map(str::to_string)
        .or_else(|| env.mail_from.clone())
        .unwrap_or_default();
    for (name, value) in [
        ("From", from.as_str()),
        ("Subject", args.subject),
        ("X-Spira-Kind", args.kind),
        ("X-Spira-Default", args.default),
    ] {
        message::header(name, value)?;
    }

    let is_operator = mailbox == "operator";
    // A question about a bead is guarded by (bead, exact question) alone: the mailbox's
    // normalised-subject guard would refuse a second, different question.
    let keyed = !args.bead.is_empty() && (args.kind == "question" || args.kind == "decision");
    if is_operator && !args.dry_run && !env.db.is_empty() && !env.ask_label.is_empty() {
        match bead::open_duplicate_ask(bd, &env.ask_label, args.subject, args.bead) {
            Ok(Some(open)) => {
                let about = if args.bead.is_empty() {
                    format!(" ({open})")
                } else {
                    format!(" on {} ({open})", args.bead)
                };
                return Err(repeat::same_question_refusal(&about));
            }
            Ok(None) => {}
            Err(e) => eprintln!("mail: duplicate check skipped: {e}"),
        }
    }
    let mut ask_guard = if !args.dry_run && keyed {
        Some(repeat::ask_key_check(
            &env.run_dir,
            args.bead,
            args.subject,
            ASK_KEY_WINDOW_S,
            env.lock_timeout_ms,
            env.repeat_considered.as_deref(),
        )?)
    } else {
        None
    };
    let mut repeat_guard = if is_operator && !keyed {
        Some(repeat::repeat_check(
            &env.run_dir,
            &mailbox,
            args.subject,
            env.repeat_window_s,
            env.lock_timeout_ms,
            env.repeat_considered.as_deref(),
        )?)
    } else {
        None
    };

    if env.lint_considered.is_none() {
        let input = LintInput {
            from: &from,
            subject: args.subject,
            kind: args.kind,
            default: args.default,
            urgent: args.urgent,
            body: &sent_body,
            digest: args.digest,
        };
        if let Err(e) = lint::lint_check(&input, &env.kinds_dir, env.id_prefix_for_regex()) {
            if let Some(g) = repeat_guard.take() {
                repeat::repeat_release(g);
            }
            return Err(e);
        }
    }

    steps.push(if env.lint_considered.is_none() {
        "lint: passed".to_string()
    } else {
        "lint: overridden".to_string()
    });

    let db_configured = !env.db.is_empty();
    let asks = args.kind == "question" || args.kind == "decision";
    // The bead a question is ABOUT (the asking session's own, under `work ask`), carried as
    // X-Spira-Work-Bead so whoever answers can lift its `ask` hold (sp-v62vn follow-up).
    let work_bead = if asks { args.bead } else { "" };
    // A question's thread bead is its own ask bead, never the work bead it is about: a reply
    // resolves to X-Spira-Bead, and the work bead rides X-Spira-Work-Bead alone.
    let mut x_bead = if asks {
        String::new()
    } else {
        args.bead.to_string()
    };
    let mut subject = args.subject.to_string();
    let mut body = body;

    if args.dry_run {
        if asks && db_configured && rerouted.is_none() && mailbox != "concierge" {
            if env.ask_label.is_empty() {
                return Err(
                    "ask label does not resolve — refusing to file an ask under a guessed one"
                        .to_string(),
                );
            }
            steps.push(format!(
                "tracking bead: would be filed under label {}",
                env.ask_label
            ));
        }
        steps.push(format!(
            "delivery: would write into {}",
            maildir::mail_dir(env, &mailbox).display()
        ));
        steps.push("dry run: no bead filed, no mail delivered".to_string());
        if let Some(g) = repeat_guard.take() {
            repeat::repeat_release(g);
        }
        return Ok(SendOutcome {
            delivered_path: PathBuf::new(),
            x_bead: None,
            steps,
            mailbox,
            rerouted,
            ask_bead: None,
        });
    }

    if (args.kind == "question" || args.kind == "decision")
        && db_configured
        && rerouted.is_none()
        && mailbox != "concierge"
    {
        if env.ask_label.is_empty() {
            if let Some(g) = repeat_guard.take() {
                repeat::repeat_release(g);
            }
            return Err(
                "ask label does not resolve — refusing to file an ask under a guessed one"
                    .to_string(),
            );
        }
        // The decision bead states its question, default and class, as the ask fence requires of
        // every ask; a subject with no '?' is still the question the ask puts.
        let mut decision = if args.subject.contains('?') || body.contains("## Question") {
            body.clone()
        } else {
            format!("## Question\n{}\n\n{body}", args.subject)
        };
        for (key, value) in [
            ("Default", args.default),
            ("Class", canonical_class(args.class).unwrap_or(args.class)),
        ] {
            if !value.is_empty() {
                decision.push_str(&format!("\n{key}: {value}"));
            }
        }
        let found = match &lookup {
            Some(Lookup::Found(slugs)) => slugs.as_slice(),
            _ => &[],
        };
        let created = match bead::create_tracking_bead(
            bd,
            true,
            &bead::titled_with_rulings(args.subject, found),
            &decision,
            &env.ask_label,
            work_bead,
            lookup.as_ref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                if let Some(g) = repeat_guard.take() {
                    repeat::repeat_release(g);
                }
                return Err(format!("ask not sent — {e}"));
            }
        };
        if let Some(dec_bead) = created {
            if !args.bead.is_empty() {
                if env.allow_blocking {
                    if bead::dep_add(bd, args.bead, &dec_bead, "blocks") {
                        eprintln!(
                            "mail: blocking edge wired — {} blocks on {}",
                            args.bead, dec_bead
                        );
                    }
                } else {
                    eprintln!("mail: blocking edge refused — wiring relates_to instead (override: SPIRA_MAIL_ALLOW_BLOCKING=1)");
                    bead::dep_add(bd, args.bead, &dec_bead, "relates-to");
                }
            }
            if !args.default.is_empty() {
                if let Err(e) = bead::note(bd, &dec_bead, &format!("Default: {}", args.default)) {
                    eprintln!("mail: could not record the default on {dec_bead}: {e}");
                }
            }
            subject = format!("{} [{dec_bead}]", args.subject);
            body = format!("{dec_bead}\n\n{body}");
            x_bead = dec_bead;
        }
    }

    let render_id = args.bead.to_string();
    let final_body = if render_id.is_empty() {
        body
    } else {
        format!(
            "{}\n\n{}",
            bead::render_bead_block(bd, db_configured, &render_id),
            body
        )
    };

    let dir = maildir::mail_dir(env, &mailbox);
    let msgid = maildir::mint_msgid();

    let mut msg = String::new();
    msg.push_str(&message::header("From", &from)?);
    msg.push_str(&message::header("Subject", &subject)?);
    if !args.kind.is_empty() {
        msg.push_str(&message::header("X-Spira-Kind", args.kind)?);
    }
    if !args.default.is_empty() {
        msg.push_str(&message::header("X-Spira-Default", args.default)?);
    }
    if !args.requested_by.is_empty() {
        msg.push_str(&message::header("X-Spira-Requested-By", args.requested_by)?);
    }
    if args.urgent {
        msg.push_str("X-Spira-Urgent: yes\n");
    }
    if args.digest {
        msg.push_str("X-Spira-Digest: yes\n");
    }
    if let Some(c) = &env.condition {
        msg.push_str(&message::header("X-Spira-Condition", c)?);
    }
    if !x_bead.is_empty() {
        msg.push_str(&message::header("X-Spira-Bead", &x_bead)?);
    }
    if !work_bead.is_empty() {
        msg.push_str(&format!("X-Spira-Work-Bead: {work_bead}\n"));
    }
    if let Some(lc) = &env.lint_considered {
        msg.push_str(&format!("X-Spira-Lint-Override: {lc}\n"));
    }
    if let Some(rco) = &env.repeat_considered {
        msg.push_str(&format!("X-Spira-Repeat-Override: {rco}\n"));
    }
    msg.push_str(&format!("Date: {}\n", rfc822::now()));
    msg.push_str(&format!("Message-ID: <{msgid}@spira>\n"));
    msg.push('\n');
    msg.push_str(&final_body);
    msg.push('\n');

    let delivered = bead::retry_until_deadline(|| {
        deliver(&dir, &msgid, &msg, env.mute && work_bead.is_empty())
    });
    let delivered_path = match delivered {
        Ok(p) => p,
        Err(e) => {
            let tracked = if x_bead.is_empty() || x_bead == args.bead {
                String::new()
            } else {
                format!(
                    "; {}",
                    bead::abandon_bead(bd, &x_bead, &format!("mail not delivered: {e}"))
                )
            };
            if let Some(g) = repeat_guard.take() {
                repeat::repeat_release(g);
            }
            let created = if tracked.is_empty() {
                String::new()
            } else {
                format!("ask bead {x_bead} was created but its mail was not delivered")
            };
            return Err(format!(
                "ask not sent — {e}{}{tracked}",
                if created.is_empty() {
                    String::new()
                } else {
                    format!("; {created}")
                }
            ));
        }
    };

    if let Some(g) = ask_guard.take() {
        repeat::repeat_stamp(g);
    }
    if let Some(g) = repeat_guard.take() {
        repeat::repeat_stamp(g);
    }
    if is_operator && (args.kind == "question" || args.kind == "decision") && !x_bead.is_empty() {
        let _ = index_record(
            &env.index_file,
            &mailbox,
            &format!("{msgid}@spira"),
            &x_bead,
            args.kind,
            args.default,
            work_bead,
        );
    }

    let x_bead = Some(x_bead).filter(|b| !b.is_empty());
    let ask_bead = x_bead.clone().filter(|_| asks);
    Ok(SendOutcome {
        delivered_path,
        x_bead,
        steps,
        mailbox,
        rerouted,
        ask_bead,
    })
}

/// A `mail send` as an alarm attempt: delivered as its tracking bead or message file, or failed
/// with the message kept so a retry can send it again. A dry run attempts nothing.
pub fn attempt_of_send(
    args: &SendArgs,
    body: &str,
    result: &Result<SendOutcome, String>,
    at: u64,
) -> Option<tsd::alarm::Attempt> {
    use tsd::alarm::{Attempt, Message, Outcome};
    if args.dry_run {
        return None;
    }
    let outcome = match result {
        Ok(o) => match o.x_bead.clone().or_else(|| {
            o.delivered_path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
        }) {
            Some(id) if !id.trim().is_empty() => Outcome::Delivered { id },
            _ => Outcome::Failed {
                reason: "send returned no id".into(),
            },
        },
        Err(e) => Outcome::Failed { reason: e.clone() },
    };
    let message = matches!(outcome, Outcome::Failed { .. }).then(|| Message {
        mailbox: args.mailbox.into(),
        subject: args.subject.into(),
        kind: args.kind.into(),
        class: (!args.class.is_empty()).then(|| args.class.to_string()),
        default: args.default.into(),
        body: body.into(),
    });
    Some(Attempt {
        at,
        caller: "mail".into(),
        kind: "mail".into(),
        reference: format!("mail:{}:{}", args.mailbox, args.subject),
        outcome,
        message,
    })
}

/// One TSV line: mailbox, message id, tracking bead, kind, default, and — sixth, possibly
/// empty — the work bead the question is about.
pub(crate) fn index_record(
    index_file: &Path,
    mailbox: &str,
    msgid: &str,
    bead: &str,
    kind: &str,
    default: &str,
    work_bead: &str,
) -> std::io::Result<()> {
    if let Some(parent) = index_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(index_file)?;
    writeln!(
        f,
        "{}\t{}\t{}\t{}\t{}\t{}",
        mailbox,
        msgid,
        bead,
        kind,
        default.replace('\t', " "),
        work_bead
    )
}

/// Shared by `list`/`read`/`count`/`done`: a read verb must never create the
/// mailbox it reads (mail.sh's own `_mailbox_exists`).
fn require_mailbox(env: &Env, mailbox: &str) -> Result<PathBuf, String> {
    maildir::mailbox_valid(mailbox)?;
    let dir = maildir::mail_dir(env, mailbox);
    if maildir::mailbox_exists(&dir) {
        Ok(dir)
    } else {
        Err(format!("{mailbox}: no such mailbox"))
    }
}

pub fn list(env: &Env, mailbox: &str, unread_only: bool) -> Result<String, String> {
    let dir = require_mailbox(env, mailbox)?;
    let files = if unread_only {
        maildir::unread_entries(&dir)
    } else {
        ["new", "cur"]
            .iter()
            .flat_map(|sub| maildir::sorted_entries(&dir.join(sub)))
            .collect()
    };
    let mut lines = Vec::new();
    for f in files {
        let sub = if f.parent() == Some(dir.join("cur").as_path()) {
            "cur"
        } else {
            "new"
        };
        let text = maildir::read_text(&f).unwrap_or_default();
        let from = non_empty_or_dash(message::header_line_sed(&text, "From"));
        let subject = non_empty_or_dash(message::header_line_sed(&text, "Subject"));
        let date = non_empty_or_dash(message::header_line_sed(&text, "Date"));
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = if sub == "cur" {
            name.split(':').next().unwrap_or(&name).to_string()
        } else {
            name
        };
        lines.push(format!(
            "{id}  {date}  [{sub}]  From: {from}  Subject: {subject}"
        ));
    }
    Ok(lines.join("\n"))
}

fn non_empty_or_dash(s: String) -> String {
    if s.is_empty() {
        "-".to_string()
    } else {
        s
    }
}

pub fn read_cmd(env: &Env, mailbox: &str, msg: Option<&str>) -> Result<String, String> {
    let dir = require_mailbox(env, mailbox)?;

    let path = if let Some(msg) = msg {
        maildir::find_message(&dir, msg).ok_or_else(|| format!("{msg}: not found"))?
    } else {
        let mut oldest: Option<(u64, PathBuf)> = None;
        for c in maildir::unread_entries(&dir) {
            let mt = maildir::mtime_secs(&c);
            if oldest.as_ref().map(|(m, _)| mt < *m).unwrap_or(true) {
                oldest = Some((mt, c));
            }
        }
        oldest
            .map(|(_, p)| p)
            .ok_or_else(|| format!("no unread mail in {mailbox}"))?
    };

    let content =
        maildir::read_text(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    maildir::mark_seen(&dir, &path)
        .map_err(|e| format!("cannot mark {} read: {e}", path.display()))?;
    Ok(content)
}

pub fn count(env: &Env, mailbox: &str) -> Result<usize, String> {
    let dir = require_mailbox(env, mailbox)?;
    Ok(maildir::unread_entries(&dir).len())
}

pub fn done(env: &Env, mailbox: &str, msgid: &str, note: Option<&str>) -> Result<(), String> {
    if msgid.is_empty() {
        return Err("message id required".to_string());
    }
    let dir = require_mailbox(env, mailbox)?;

    let mut path = maildir::find_message(&dir, msgid)
        .ok_or_else(|| format!("{msgid}: not found in {mailbox}"))?;

    path = maildir::mark_seen(&dir, &path).map_err(|e| format!("cannot move to cur: {e}"))?;

    if let Some(base) = path.file_name().and_then(|f| f.to_str()) {
        if let Some(new_name) = maildir::add_flag(base, 'R') {
            let dest = path.parent().unwrap().join(new_name);
            fs::rename(&path, &dest).map_err(|e| format!("cannot set R flag: {e}"))?;
            path = dest;
        }
    }

    if let Some(note) = note {
        if !note.is_empty() {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&path)
                .map_err(|e| format!("cannot append note: {e}"))?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            writeln!(f, "\n-- done: {}\n{}", rfc822::format_done(now), note)
                .map_err(|e| format!("cannot append note: {e}"))?;
        }
    }
    Ok(())
}

/// Archives one named message by hand: moved through `tidy::archive`, with who and why
/// appended to it. Refuses without a reason (law-off-path-transitions-carry-provenance).
pub fn archive(
    env: &Env,
    mailbox: &str,
    msgid: &str,
    why: &str,
    actor: &str,
) -> Result<(), String> {
    if msgid.is_empty() {
        return Err("message id required".to_string());
    }
    if why.trim().is_empty() {
        return Err("--why <text> is required: an archive by hand records who and why".to_string());
    }
    let dir = require_mailbox(env, mailbox)?;
    let path = maildir::find_message(&dir, msgid)
        .ok_or_else(|| format!("{msgid}: not found in {mailbox}"))?;
    let name = path
        .file_name()
        .map(|f| f.to_owned())
        .ok_or_else(|| format!("{msgid}: not a message"))?;
    tidy::archive(&env.mail_root, std::slice::from_ref(&path))?;
    let dest = env.mail_root.join("archive").join("cur").join(name);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let mut f = OpenOptions::new()
        .append(true)
        .open(&dest)
        .map_err(|e| format!("archived, but cannot record why: {e}"))?;
    writeln!(
        f,
        "\n-- archived: {} by {actor}: {}",
        rfc822::format_done(now),
        why.trim()
    )
    .map_err(|e| format!("archived, but cannot record why: {e}"))
}

/// The actor a hand action is recorded under: the session's `SPIRA_MAIL_FROM` identity, else
/// the operator's.
pub fn actor(env: &Env) -> String {
    lc::actor_of(env.mail_from.as_deref().unwrap_or(""), &env.operator_actor)
}

pub fn ensure(env: &Env, mailbox: &str) -> Result<(), String> {
    maildir::mailbox_valid(mailbox)?;
    maildir::mail_ensure(&maildir::mail_dir(env, mailbox)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod class_tests {
    use super::class_refusal;

    const BASIS: &str = "## Question\nq\n\n## Class basis\nneeds a credential I lack\n## What was read\nthe statutes\n";

    #[test_id(tp1xauu)]
    #[test]
    fn a_declared_supported_class_qualifies() {
        for c in [
            "permissions",
            "policy",
            "destructive",
            "design",
            "destructive-on-production-data",
            "Destructive",
        ] {
            assert_eq!(class_refusal(c, "take the safe path", BASIS), None, "{c}");
        }
    }

    #[test_id(t6ajye3)]
    #[test]
    fn an_unknown_class_is_refused_naming_the_valid_ones() {
        let why = super::super::unknown_class_refusal("architecture").unwrap();
        for n in ["permissions", "policy", "destructive", "design"] {
            assert!(why.contains(n), "{why}");
        }
        assert_eq!(super::super::unknown_class_refusal(""), None);
    }

    #[test_id(tte8xb2)]
    #[test]
    fn no_class_an_architecture_class_or_no_basis_is_refused() {
        assert!(class_refusal("", "d", BASIS).is_some());
        assert!(class_refusal("architecture", "d", BASIS).is_some());
        assert!(class_refusal("policy", "d", "## Question\nq\n").is_some());
        assert!(class_refusal("policy", "d", "## Class basis\n\n").is_some());
    }

    #[test_id(tr76fwt)]
    #[test]
    fn the_documented_example_body_is_accepted_for_every_class() {
        for (class, _) in super::super::ESCALATION_CLASSES {
            assert_eq!(
                class_refusal(class, "take the safe path", super::super::ASK_EXAMPLE_BODY),
                None,
                "{class}"
            );
        }
    }

    #[test_id(t3g4z99)]
    #[test]
    fn one_refusal_names_every_missing_part_and_carries_the_example() {
        let why = class_refusal("", "", "text only\n").unwrap();
        for part in [
            "--default",
            "--class",
            "'## Question'",
            "'## Default'",
            "'## Class basis'",
            "'## What was read'",
            "design",
            super::super::ASK_EXAMPLE_BODY,
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
    }

    #[test_id(tv8509r)]
    #[test]
    fn a_missing_default_is_refused_whatever_the_class() {
        assert!(class_refusal("policy", "  ", BASIS).is_some());
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use crate::bead::fake::FakeBd;
    use crate::bead::BdOut;

    fn env(root: &Path) -> Env {
        Env {
            mail_root: root.join("mail"),
            kinds_dir: root.join("kinds"),
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: "needs-x".into(),
            db: String::new(),
            bd_conn_retries: 0,
            operator_actor: "op".into(),
            run_dir: root.join("run"),
            home: root.to_path_buf(),
            mail_from: None,
            lint_considered: Some("test".into()),
            repeat_considered: Some("test".into()),
            operator_considered: None,
            statute_guards: String::new(),
            statute_dir: std::path::PathBuf::new(),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        }
    }

    fn args<'a>(subject: &'a str, dry_run: bool) -> SendArgs<'a> {
        SendArgs {
            mailbox: "operator",
            from: Some("A <a@spira>"),
            subject,
            kind: "question",
            default: "do it",
            class: "policy",
            bead: "",
            urgent: false,
            digest: false,
            dry_run,
            requested_by: "",
        }
    }

    fn mailbox_entries(root: &Path) -> usize {
        let new = root.join("mail/operator/new");
        std::fs::read_dir(new).map(|d| d.count()).unwrap_or(0)
    }

    /// sp-ipwlic: an in-process sender records the send's alarm attempt exactly as the
    /// `mail send` CLI it replaces did.
    #[test_id(tql72t4)]
    #[test]
    fn a_recorded_send_writes_its_alarm_attempt_to_the_run_directory() {
        let t = testkit::TempDir::new("mail-send-recorded");
        let e = env(t.path());
        let concierge = SendArgs {
            mailbox: "concierge",
            kind: "note",
            default: "",
            class: "",
            ..args("disk is filling", false)
        };
        send_recorded_with(
            &FakeBd::new(vec![]),
            &e,
            &concierge,
            "## Note\nx\n".into(),
            &deliver_to_maildir,
            "h",
        )
        .unwrap();
        let rows = tsd::alarm::read(&e.run_dir);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0].reference, "mail:concierge:disk is filling",
            "{rows:?}"
        );
        let dry = SendArgs {
            dry_run: true,
            ..concierge
        };
        send_recorded_with(
            &FakeBd::new(vec![]),
            &e,
            &dry,
            "x".into(),
            &deliver_to_maildir,
            "h",
        )
        .unwrap();
        assert_eq!(
            tsd::alarm::read(&e.run_dir).len(),
            1,
            "a dry run attempts nothing"
        );
    }

    #[test_id(twy6gzk)]
    #[test]
    fn a_probe_to_the_operator_is_refused_naming_the_dry_run_exit() {
        let t = testkit::TempDir::new("mail-probe-refused");
        let e = env(t.path());
        for subject in [
            "plumbing probe 2",
            "TEST-PROBE4-DELETEME",
            "probe-direct-mail-2",
        ] {
            let Err(msg) = send(
                &FakeBd::new(vec![]),
                &e,
                &args(subject, false),
                "body".into(),
            ) else {
                panic!("{subject} delivered")
            };
            assert!(msg.contains("--dry-run"), "{msg}");
        }
        assert_eq!(mailbox_entries(t.path()), 0);
    }

    #[test_id(tmkz779)]
    #[test]
    fn a_report_reaches_the_operator_only_with_his_request_cited_and_carries_no_ask_label() {
        let t = testkit::TempDir::new("mail-report");
        let bd = FakeBd::new(vec![]);
        let bare = SendArgs {
            kind: "report",
            default: "",
            class: "",
            ..args("Disk contention", false)
        };
        let r = send(&bd, &env(t.path()), &bare, "write-up".into()).unwrap();
        assert!(
            r.delivered_path.to_string_lossy().contains("/concierge/"),
            "{:?}",
            r.delivered_path
        );
        let cited = SendArgs {
            requested_by: "put it in my mailbox",
            ..bare
        };
        let r = send(&bd, &env(t.path()), &cited, "write-up".into()).unwrap();
        assert!(
            r.delivered_path.to_string_lossy().contains("/operator/"),
            "{:?}",
            r.delivered_path
        );
        assert!(r.x_bead.is_none());
        assert!(bd.calls().is_empty(), "{:?}", bd.calls());
        let text = written_message(t.path());
        assert!(
            text.contains("X-Spira-Requested-By: put it in my mailbox"),
            "{text}"
        );
        assert!(!text.contains("X-Spira-Urgent"), "{text}");
    }

    #[test_id(tlykz1v)]
    #[test]
    fn a_question_about_a_work_bead_never_threads_on_the_work_bead() {
        let t = testkit::TempDir::new("mail-thread-bead");
        let mut e = env(t.path());
        e.db = "db".into();
        let q = SendArgs {
            bead: "sp-work1",
            ..args("May I prove the migration on a copy?", false)
        };
        let r = send(
            &FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]),
            &e,
            &q,
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        assert_eq!(r.x_bead.as_deref(), Some("sp-new1"));
        let text = written_message(t.path());
        assert!(
            text.contains("X-Spira-Bead: sp-new1") && !text.contains("X-Spira-Bead: sp-work1"),
            "{text}"
        );
        assert!(text.contains("X-Spira-Work-Bead: sp-work1"), "{text}");
    }

    #[test_id(t5zo7vu)]
    #[test]
    fn a_note_is_still_refused_and_the_refusal_names_the_report_exit() {
        let why = operator_refusal("note", "", "", "", "").unwrap();
        assert!(why.contains("--kind report"), "{why}");
        assert!(operator_refusal("report", "", "", "", "")
            .unwrap()
            .contains("--requested-by"));
    }

    #[test_id(t9y1uxr)]
    #[test]
    fn a_probe_marker_in_the_opening_line_is_refused_too() {
        let t = testkit::TempDir::new("mail-probe-body");
        let r = send(
            &FakeBd::new(vec![]),
            &env(t.path()),
            &args("hello", false),
            "\nthis is a probe\n".into(),
        );
        assert!(r.is_err());
    }

    #[test_id(txs4ge0)]
    #[test]
    fn a_dry_run_reports_each_step_and_delivers_nothing() {
        let t = testkit::TempDir::new("mail-probe-dry");
        let bd = FakeBd::new(vec![]);
        let out = send(
            &bd,
            &env(t.path()),
            &args("probe: is the ask channel alive", true),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        let all = out.steps.join("\n");
        for want in [
            "mailbox operator: valid",
            "route: operator",
            "lint:",
            "delivery: would write",
            "no bead filed",
        ] {
            assert!(all.contains(want), "{want} missing from {all}");
        }
        assert!(bd.calls().is_empty(), "{:?}", bd.calls());
        assert_eq!(mailbox_entries(t.path()), 0);
        assert!(
            !t.path().join("mail/operator").exists(),
            "a dry run must not even create the mailbox"
        );
        assert!(out.x_bead.is_none());
    }

    #[test_id(tygb495)]
    #[test]
    fn a_lint_refused_send_leaves_every_mailbox_unchanged() {
        let t = testkit::TempDir::new("mail-lint-refused");
        std::fs::create_dir_all(t.path().join("kinds")).unwrap();
        std::fs::write(t.path().join("kinds/note.md"), "---\n---\n\n## Note\n").unwrap();
        for mb in ["concierge", "other"] {
            maildir::mail_ensure(&t.path().join("mail").join(mb)).unwrap();
        }
        let snapshot = || -> Vec<(String, Vec<String>)> {
            let mut v = Vec::new();
            for mb in ["concierge", "other", "operator"] {
                for sub in ["tmp", "new", "cur"] {
                    let d = t.path().join("mail").join(mb).join(sub);
                    let mut names: Vec<String> = std::fs::read_dir(&d)
                        .map(|r| {
                            r.flatten()
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    names.sort();
                    v.push((format!("{mb}/{sub}"), names));
                }
            }
            v
        };
        let before = snapshot();
        let mut e = env(t.path());
        e.lint_considered = None;
        for mailbox in ["concierge", "other", "operator", "fresh"] {
            let a = SendArgs {
                mailbox,
                from: Some("A <a@spira>"),
                subject: "hello",
                kind: "note",
                default: "",
                class: "",
                bead: "",
                urgent: false,
                digest: false,
                dry_run: false,
                requested_by: "",
            };
            let Err(msg) = send(&FakeBd::new(vec![]), &e, &a, "## Note\n".into()) else {
                panic!("{mailbox}: delivered")
            };
            assert!(msg.contains("is empty"), "{mailbox}: {msg}");
        }
        assert_eq!(snapshot(), before);
        assert!(!t.path().join("mail/fresh").exists());
    }

    #[test_id(tevvg0d)]
    #[test]
    fn an_empty_body_is_refused_before_lint_naming_stdin_with_nothing_filed_or_written() {
        let t = testkit::TempDir::new("mail-empty-body");
        std::fs::create_dir_all(t.path().join("kinds")).unwrap();
        std::fs::write(
            t.path().join("kinds/question.md"),
            "---\n---\n\n## Question\n\n## Default\n",
        )
        .unwrap();
        for mb in ["concierge", "operator"] {
            maildir::mail_ensure(&t.path().join("mail").join(mb)).unwrap();
        }
        let snapshot = || -> Vec<(String, Vec<String>)> {
            let mut v = Vec::new();
            for mb in ["concierge", "operator"] {
                for sub in ["tmp", "new", "cur"] {
                    let d = t.path().join("mail").join(mb).join(sub);
                    let mut names: Vec<String> = std::fs::read_dir(&d)
                        .map(|r| {
                            r.flatten()
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    names.sort();
                    v.push((format!("{mb}/{sub}"), names));
                }
            }
            v
        };
        let before = snapshot();
        let mut e = env(t.path());
        e.db = "db".into();
        e.lint_considered = None;
        e.repeat_considered = None;
        e.repeat_window_s = 3600;
        let bd = FakeBd::new(vec![]);
        for body in ["", "\n \n"] {
            for dry_run in [false, true] {
                let Err(msg) = send(&bd, &e, &args("Refresh it?", dry_run), body.into()) else {
                    panic!("{body:?} delivered")
                };
                assert!(
                    msg.contains("reads the body from stdin") && msg.contains("--body-file -"),
                    "{msg}"
                );
            }
        }
        assert!(bd.calls().is_empty(), "{:?}", bd.calls());
        assert_eq!(snapshot(), before);
        assert!(
            !t.path().join("run").exists(),
            "no repeat stamp or lock is taken"
        );
    }

    #[test_id(t3pg0i7)]
    #[test]
    fn a_delivered_ask_is_reported_with_its_message_id_mailbox_and_ask_bead() {
        let t = testkit::TempDir::new("mail-sent-ask");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
        let out = send_ask(
            t.path(),
            &bd,
            "grant it",
            "policy",
            "## Question\nq\n\n## Class basis\nit is policy\n## What was read\nthe statutes\n",
            "question",
        );
        let id = out.delivered_path.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            sent_line(&out).unwrap(),
            format!("mail send: sent {id} to operator; ask sp-new1")
        );
    }

    #[test_id(tz9a88h)]
    #[test]
    fn a_rerouted_note_is_reported_as_sent_to_the_concierge_with_the_reason() {
        let t = testkit::TempDir::new("mail-sent-rerouted");
        let mut e = env(t.path());
        e.mute = true;
        let note = SendArgs {
            kind: "note",
            default: "",
            class: "",
            ..args("Disk is filling", false)
        };
        let out = send(&FakeBd::new(vec![]), &e, &note, "## Note\nx\n".into()).unwrap();
        let name = out.delivered_path.file_name().unwrap().to_str().unwrap();
        let id = name
            .strip_suffix(":2,S")
            .expect("a muted delivery carries flags");
        let line = sent_line(&out).unwrap();
        assert!(
            line.starts_with(&format!(
                "mail send: sent {id} to concierge (rerouted from operator: kind 'note'"
            )),
            "{line}"
        );
        assert!(line.ends_with(')') && !line.contains('\n'), "{line}");
    }

    fn send_to_operator(
        t: &testkit::TempDir,
        kind: &str,
        digest: bool,
        considered: bool,
    ) -> SendOutcome {
        let mut e = env(t.path());
        e.operator_considered = considered.then(|| "a sender that states a failure".to_string());
        let a = SendArgs {
            kind,
            default: "",
            class: "",
            digest,
            ..args("Disk is filling", false)
        };
        send(
            &FakeBd::new(vec![]),
            &e,
            &a,
            "## Note\nx\n\n## Alert\nx\n".into(),
        )
        .unwrap()
    }

    fn assert_rerouted_note(t: &testkit::TempDir, out: &SendOutcome) {
        let line = sent_line(out).unwrap();
        assert!(
            line.contains(" to concierge (rerouted from operator: kind 'note'"),
            "{line}"
        );
        assert_eq!(
            (
                root_mailbox_entries(t.path(), "operator"),
                root_mailbox_entries(t.path(), "concierge")
            ),
            (0, 1)
        );
    }

    // covers: UC-operator-channel-02
    #[test_id(t83psj6)]
    #[test]
    fn a_digest_flag_does_not_carry_a_note_to_the_operator() {
        let t = testkit::TempDir::new("mail-door-digest");
        let out = send_to_operator(&t, "note", true, false);
        assert_rerouted_note(&t, &out);
    }

    // covers: UC-operator-channel-02
    #[test_id(twfovrb)]
    #[test]
    fn an_operator_override_does_not_carry_a_note_to_the_operator() {
        let t = testkit::TempDir::new("mail-door-considered");
        let out = send_to_operator(&t, "note", false, true);
        assert_rerouted_note(&t, &out);
    }

    // covers: UC-operator-channel-02
    #[test_id(t4idzgm)]
    #[test]
    fn an_alert_with_an_operator_override_reaches_the_operator() {
        let t = testkit::TempDir::new("mail-door-alert");
        let out = send_to_operator(&t, "alert", true, true);
        assert_eq!((out.mailbox.as_str(), out.rerouted), ("operator", None));
        assert!(written_message(t.path()).contains("\nX-Spira-Kind: alert\n"));
    }

    // covers: UC-operator-channel-02
    #[test_id(tpm1mx6)]
    #[test]
    fn an_alert_without_an_operator_override_goes_to_the_concierge() {
        let t = testkit::TempDir::new("mail-door-alert-bare");
        let out = send_to_operator(&t, "alert", true, false);
        assert_eq!(out.mailbox, "concierge");
        assert_eq!(
            (
                root_mailbox_entries(t.path(), "operator"),
                root_mailbox_entries(t.path(), "concierge")
            ),
            (0, 1)
        );
    }

    // covers: UC-operator-channel-02
    #[test_id(tlbzr98)]
    #[test]
    fn an_operator_override_does_not_admit_a_report_the_operator_never_asked_for() {
        let t = testkit::TempDir::new("mail-door-report");
        let out = send_to_operator(&t, "report", false, true);
        assert_eq!(out.mailbox, "concierge");
    }

    #[test_id(tnd5mxf)]
    #[test]
    fn a_note_citing_a_bead_reports_no_ask() {
        let t = testkit::TempDir::new("mail-sent-cited");
        let note = SendArgs {
            mailbox: "concierge",
            kind: "note",
            default: "",
            class: "",
            bead: "sp-work1",
            ..args("Disk is filling", false)
        };
        let out = send(
            &FakeBd::new(vec![]),
            &env(t.path()),
            &note,
            "## Note\nx\n".into(),
        )
        .unwrap();
        let line = sent_line(&out).unwrap();
        assert!(line.ends_with(" to concierge"), "{line}");
    }

    #[test_id(tfhjl3z)]
    #[test]
    fn the_cli_prints_the_sent_line_or_the_dry_run_steps_and_fails_when_nothing_was_delivered() {
        let out = |path: &str| SendOutcome {
            delivered_path: PathBuf::from(path),
            x_bead: None,
            steps: vec!["lint: passed".into()],
            mailbox: "ops".into(),
            rerouted: None,
            ask_bead: None,
        };
        assert_eq!(
            stdout_lines(&out("m/ops/new/1.2.3"), false).unwrap(),
            ["mail send: sent 1.2.3 to ops"]
        );
        assert_eq!(
            stdout_lines(&out(""), true).unwrap(),
            ["mail send --dry-run: lint: passed"]
        );
        assert!(stdout_lines(&out(""), false).is_err());
    }

    #[test_id(t8nnyce)]
    #[test]
    fn an_outcome_with_no_message_path_is_not_reported_as_sent() {
        let out = SendOutcome {
            delivered_path: PathBuf::new(),
            x_bead: Some("sp-ask1".into()),
            steps: vec![],
            mailbox: "operator".into(),
            rerouted: None,
            ask_bead: Some("sp-ask1".into()),
        };
        assert_eq!(
            sent_line(&out).unwrap_err(),
            "nothing was delivered: the send returned no message path"
        );
    }

    fn root_mailbox_entries(root: &Path, mb: &str) -> usize {
        std::fs::read_dir(root.join("mail").join(mb).join("new"))
            .map(|d| d.count())
            .unwrap_or(0)
    }

    #[test_id(t1s6c3i)]
    #[test]
    fn question_asks_that_fail_the_shape_are_refused_with_nothing_delivered() {
        let basis = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let cases = [
            ("question", "d", "", basis),
            ("question", "", "policy", basis),
            ("question", "d", "policy", "no basis"),
        ];
        for (n, (kind, default, class, body)) in cases.iter().enumerate() {
            let t = testkit::TempDir::new(&format!("mail-refuse-{n}"));
            let a = SendArgs {
                kind,
                default,
                class,
                ..args("Something happened", false)
            };
            let err = send(&FakeBd::new(vec![]), &env(t.path()), &a, (*body).into()).unwrap_err();
            assert!(err.contains("## Class basis"), "{err}");
            assert_eq!(
                root_mailbox_entries(t.path(), "operator"),
                0,
                "{kind}/{default}/{class}"
            );
            assert_eq!(
                root_mailbox_entries(t.path(), "concierge"),
                0,
                "{kind}/{default}/{class}"
            );
        }
    }

    #[test_id(tykk7dp)]
    #[test]
    fn non_ask_operator_mail_is_rerouted_to_the_concierge() {
        let basis = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let cases = [
            ("fyi", "d", "policy", basis),
            ("alert", "d", "policy", basis),
        ];
        for (n, (kind, default, class, body)) in cases.iter().enumerate() {
            let t = testkit::TempDir::new(&format!("mail-reroute-{n}"));
            let a = SendArgs {
                kind,
                default,
                class,
                ..args("Something happened", false)
            };
            send(&FakeBd::new(vec![]), &env(t.path()), &a, (*body).into()).unwrap();
            assert_eq!(
                root_mailbox_entries(t.path(), "operator"),
                0,
                "{kind}/{default}/{class}"
            );
            assert_eq!(
                root_mailbox_entries(t.path(), "concierge"),
                1,
                "{kind}/{default}/{class}"
            );
        }
    }

    #[test_id(tdrvvp4)]
    #[test]
    fn a_question_with_no_sections_of_its_own_is_refused_not_rerouted() {
        let t = testkit::TempDir::new("mail-own-sections");
        std::fs::create_dir_all(t.path().join("kinds")).unwrap();
        std::fs::write(
            t.path().join("kinds/question.md"),
            "---\nrequires: X-Spira-Default\n---\n\n## Question\n\n## Default\n",
        )
        .unwrap();
        let mut e = env(t.path());
        e.lint_considered = None;
        let a = SendArgs {
            class: "policy",
            bead: "sp-work1",
            ..args("x", false)
        };
        let msg = send(&FakeBd::new(vec![]), &e, &a, "no sections here\n".into()).unwrap_err();
        assert!(
            msg.contains("section \"Question\" is empty")
                && msg.contains("section \"Default\" is empty"),
            "{msg}"
        );
        assert_eq!(root_mailbox_entries(t.path(), "operator"), 0);
        assert_eq!(root_mailbox_entries(t.path(), "concierge"), 0);
        let msg = send(
            &FakeBd::new(vec![]),
            &e,
            &a,
            "## Question\nx?\n\n## Default\ny\n".into(),
        )
        .unwrap_err();
        assert!(
            msg.contains("## Class basis") && !msg.contains("section \"Question\" is empty"),
            "{msg}"
        );
        assert_eq!(root_mailbox_entries(t.path(), "operator"), 0);
        assert_eq!(root_mailbox_entries(t.path(), "concierge"), 0);
    }

    const THREE_PARAS: &str = "first paragraph\n\nsecond paragraph\n\nthird paragraph";

    fn written_message(root: &Path) -> String {
        let new = root.join("mail/operator/new");
        let f = std::fs::read_dir(new)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::read_to_string(f).unwrap()
    }

    #[test_id(t6mt00t)]
    #[test]
    fn multi_line_headers_are_written_folded_and_read_back_whole() {
        let t = testkit::TempDir::new("mail-fold");
        let a = SendArgs {
            default: THREE_PARAS,
            ..args("line one\nline two", false)
        };
        send(
            &FakeBd::new(vec![]),
            &env(t.path()),
            &a,
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        let text = written_message(t.path());
        let (head, _) = message::split_headers_body(&text);
        for line in head.lines() {
            assert!(
                line.starts_with(' ')
                    || line.starts_with('\t')
                    || line
                        .split_once(':')
                        .is_some_and(|(n, _)| !n.is_empty() && !n.contains(' ')),
                "illegal header line {line:?}"
            );
        }
        assert_eq!(
            message::header_ci_before_blank(&text, "x-spira-default"),
            THREE_PARAS.replace('\n', " ")
        );
        assert_eq!(
            message::header_ci_before_blank(&text, "subject"),
            "line one line two"
        );
    }

    #[test_id(ttw7m0s)]
    #[test]
    fn a_header_value_that_cannot_be_made_legal_is_refused_before_anything_is_filed() {
        let t = testkit::TempDir::new("mail-fold-refused");
        let bd = FakeBd::new(vec![]);
        let a = SendArgs {
            default: "a\rb",
            ..args("Rotate the key?", false)
        };
        let e = send(
            &bd,
            &env(t.path()),
            &a,
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap_err();
        assert!(e.contains("X-Spira-Default"), "{e}");
        assert!(bd.calls().is_empty() && mailbox_entries(t.path()) == 0);
    }

    #[test_id(t3pagev)]
    #[test]
    fn a_classed_question_with_a_default_still_reaches_the_operator() {
        let t = testkit::TempDir::new("mail-classed");
        send(
            &FakeBd::new(vec![]),
            &env(t.path()),
            &args("Rotate the key?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        assert_eq!(root_mailbox_entries(t.path(), "operator"), 1);
        assert_eq!(root_mailbox_entries(t.path(), "concierge"), 0);
    }

    #[test_id(tdfscbi)]
    #[test]
    fn a_duplicate_ask_is_refused_naming_the_open_one() {
        let t = testkit::TempDir::new("mail-dup");
        let mut e = env(t.path());
        e.db = "db".into();
        let open = r#"[{"id":"sp-open1","title":"Rotate the key 12?","labels":["needs-x","work-bead:sp-w1"]}]"#;
        let body = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let same_subject = send(
            &FakeBd::new(vec![BdOut::ok(open)]),
            &e,
            &args("Rotate the key 99?", false),
            body.into(),
        );
        assert!(same_subject.unwrap_err().contains("sp-open1"));
        let same_bead = SendArgs {
            bead: "sp-w1",
            ..args("Rotate the key 12?", false)
        };
        let refused = send(
            &FakeBd::new(vec![BdOut::ok(open)]),
            &e,
            &same_bead,
            body.into(),
        )
        .unwrap_err();
        assert!(
            refused.contains("sp-open1") && refused.contains("do not send it again"),
            "{refused}"
        );
        assert_eq!(root_mailbox_entries(t.path(), "operator"), 0);
        e.repeat_considered = None;
        for (nth, question) in ["Rotate the key 13?", "Rotate the key 14?"]
            .into_iter()
            .enumerate()
        {
            let another = SendArgs {
                bead: "sp-w1",
                ..args(question, false)
            };
            let bd = FakeBd::new(vec![BdOut::ok(open), BdOut::ok("sp-new2"), BdOut::ok("")]);
            send(&bd, &e, &another, body.into()).unwrap();
            assert_eq!(root_mailbox_entries(t.path(), "operator"), nth + 1);
        }
        let other = FakeBd::new(vec![BdOut::ok(open), BdOut::ok("sp-new1"), BdOut::ok("")]);
        assert!(send(&other, &e, &args("Wholly unrelated?", false), body.into()).is_ok());
    }

    #[test_id(to7a8z4)]
    #[test]
    fn ten_identical_asks_on_one_bead_deliver_one_mail() {
        let t = testkit::TempDir::new("mail-ask-ten");
        let mut e = ask_env(t.path());
        e.repeat_considered = None;
        std::fs::create_dir_all(t.path().join("mail/operator/new")).unwrap();
        let ask = SendArgs {
            bead: "sp-w1",
            ..ask_args()
        };
        let mut ok = 0;
        for _ in 0..10 {
            let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
            if send(&bd, &e, &ask, ASK_BODY.into()).is_ok() {
                ok += 1;
            }
        }
        assert_eq!(ok, 1);
        assert_eq!(root_mailbox_entries(t.path(), "operator"), 1);
    }

    #[test_id(tkxif37)]
    #[test]
    fn a_real_ask_still_goes_through() {
        let t = testkit::TempDir::new("mail-probe-real");
        let out = send(
            &FakeBd::new(vec![]),
            &env(t.path()),
            &args("Close sp-abcd1?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        assert!(out.delivered_path.exists());
        assert_eq!(mailbox_entries(t.path()), 1);
    }

    fn send_ask(
        root: &Path,
        bd: &FakeBd,
        default: &str,
        class: &str,
        body: &str,
        kind: &str,
    ) -> SendOutcome {
        for d in ["mail/operator/new", "mail/concierge/new", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let args = SendArgs {
            mailbox: "operator",
            from: None,
            subject: "Mute it?",
            kind,
            default,
            class,
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let mut e = env(root);
        e.db = "db".into();
        send(bd, &e, &args, body.to_string()).unwrap()
    }

    #[test_id(tfpc1ad)]
    #[test]
    fn every_send_is_one_attempt_a_failure_keeps_its_message_and_a_dry_run_is_none() {
        use tsd::alarm::Outcome;
        let args = SendArgs {
            mailbox: "operator",
            from: None,
            subject: "Mute it?",
            kind: "question",
            default: "mute",
            class: "policy",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let ok = Ok(SendOutcome {
            delivered_path: PathBuf::from("m/operator/new/1.2.3"),
            x_bead: Some("sp-ask1".into()),
            steps: vec![],
            mailbox: "operator".into(),
            rerouted: None,
            ask_bead: Some("sp-ask1".into()),
        });
        let a = attempt_of_send(&args, "body", &ok, 7).unwrap();
        assert_eq!(
            (a.at, a.reference.as_str(), &a.outcome, a.message.is_none()),
            (
                7,
                "mail:operator:Mute it?",
                &Outcome::Delivered {
                    id: "sp-ask1".into()
                },
                true
            )
        );
        let plain = Ok(SendOutcome {
            delivered_path: PathBuf::from("m/concierge/new/1.2.3"),
            x_bead: None,
            steps: vec![],
            mailbox: "operator".into(),
            rerouted: None,
            ask_bead: None,
        });
        assert_eq!(
            attempt_of_send(&args, "body", &plain, 7).unwrap().outcome,
            Outcome::Delivered { id: "1.2.3".into() }
        );
        let none = Ok(SendOutcome {
            delivered_path: PathBuf::new(),
            x_bead: None,
            steps: vec![],
            mailbox: "operator".into(),
            rerouted: None,
            ask_bead: None,
        });
        assert!(
            matches!(
                attempt_of_send(&args, "body", &none, 7).unwrap().outcome,
                Outcome::Failed { .. }
            ),
            "a send with no id failed"
        );
        let failed = attempt_of_send(&args, "body", &Err("disk full".into()), 7).unwrap();
        assert_eq!(
            failed.outcome,
            Outcome::Failed {
                reason: "disk full".into()
            }
        );
        let m = failed.message.unwrap();
        assert_eq!(
            (m.mailbox.as_str(), m.class.as_deref(), m.body.as_str()),
            ("operator", Some("policy"), "body")
        );
        assert!(attempt_of_send(
            &SendArgs {
                dry_run: true,
                ..args
            },
            "body",
            &Err("x".into()),
            7
        )
        .is_none());
    }

    #[test_id(tpipwp1)]
    #[test]
    fn a_machine_alarm_with_no_class_carries_no_ask_label_and_reaches_the_concierge() {
        let t = testkit::TempDir::new("mail-ask-alarm");
        let bd = FakeBd::new(vec![]);
        let out = send_ask(
            t.path(),
            &bd,
            "mute it",
            "",
            "## Question\nrecurred 5 times\n",
            "alert",
        );
        assert!(
            bd.calls().is_empty(),
            "no tracking bead, so no ask label: {:?}",
            bd.calls()
        );
        assert!(
            out.delivered_path.to_string_lossy().contains("/concierge/"),
            "{:?}",
            out.delivered_path
        );
    }

    #[test_id(tnihhk5)]
    #[test]
    fn a_proper_decision_ask_still_carries_the_ask_label() {
        let t = testkit::TempDir::new("mail-ask-proper");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
        let out = send_ask(
            t.path(),
            &bd,
            "grant it",
            "permissions",
            "## Question\nq\n\n## Class basis\nneeds a credential\n## What was read\nthe statutes\n",
            "question",
        );
        let calls = bd.calls();
        assert!(
            calls[1].0.iter().any(|a| a.starts_with("needs-x")),
            "{calls:?}"
        );
        assert!(
            out.delivered_path.to_string_lossy().contains("/operator/"),
            "{:?}",
            out.delivered_path
        );
    }

    fn ask_env(root: &Path) -> Env {
        for d in ["mail/operator/new", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let mut e = env(root);
        e.db = "db".into();
        e
    }

    fn ask_args() -> SendArgs<'static> {
        SendArgs {
            mailbox: "operator",
            from: None,
            subject: "Grant it?",
            kind: "question",
            default: "grant",
            class: "permissions",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        }
    }

    const ASK_BODY: &str =
        "## Question\nq\n\n## Class basis\nneeds a credential\n## What was read\nthe statutes\n";

    fn closed(bd: &FakeBd) -> bool {
        bd.calls()
            .iter()
            .any(|c| c.0[0] == "close" && c.0[1] == "sp-new1")
    }

    #[test_id(t5a5jjs)]
    #[test]
    fn the_documented_example_body_sends_to_the_operator_for_every_class() {
        for (class, _) in ESCALATION_CLASSES {
            let t = testkit::TempDir::new("mail-example-body");
            let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
            let ask = SendArgs {
                class,
                ..ask_args()
            };
            send(&bd, &ask_env(t.path()), &ask, ASK_EXAMPLE_BODY.into())
                .unwrap_or_else(|e| panic!("{class}: {e}"));
            assert_eq!(root_mailbox_entries(t.path(), "operator"), 1, "{class}");
        }
    }

    #[test_id(tkxuxkd)]
    #[test]
    fn an_ask_for_the_operator_is_sent_only_when_it_says_what_was_read() {
        let unread = "## Question\nq\n\n## Default\nd\n\n## Class basis\nit is policy\n";
        let read = "law-example covers rounds, not this case";
        for kind in ["question", "decision"] {
            for body in [
                unread.to_string(),
                format!("{unread}\n## What was read\n\n"),
            ] {
                let t = testkit::TempDir::new("mail-unread");
                let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n")]);
                let ask = SendArgs {
                    kind,
                    class: "policy",
                    ..ask_args()
                };
                let err = send(&bd, &ask_env(t.path()), &ask, body).unwrap_err();
                assert!(err.contains("'## What was read'"), "{kind}: {err}");
                assert!(err.contains(ASK_EXAMPLE_BODY), "{kind}: {err}");
                assert_eq!(root_mailbox_entries(t.path(), "operator"), 0, "{kind}");
                assert_eq!(root_mailbox_entries(t.path(), "concierge"), 0, "{kind}");
                assert!(bd.calls().is_empty(), "{kind}: {:?}", bd.calls());
            }
            let t = testkit::TempDir::new("mail-read");
            let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
            let ask = SendArgs {
                kind,
                class: "policy",
                ..ask_args()
            };
            let body = format!("{unread}\n## What was read\n{read}\n");
            send(&bd, &ask_env(t.path()), &ask, body).unwrap();
            let m = body_of(t.path());
            assert!(m.contains(&format!("## What was read\n{read}\n")), "{m}");
        }
    }

    #[test_id(tc4h32e)]
    #[test]
    fn a_concierge_question_and_an_overridden_one_need_no_account_of_what_was_read() {
        let body = "## Question\nq\n\n## Default\nd\n";
        for (mailbox, overridden) in [("concierge", None), ("operator", Some("test".to_string()))] {
            let t = testkit::TempDir::new("mail-unread-admitted");
            let mut e = env(t.path());
            e.operator_considered = overridden;
            let ask = SendArgs {
                mailbox,
                class: "",
                ..args("Dispatch the run?", false)
            };
            send(&FakeBd::new(vec![]), &e, &ask, body.into()).unwrap();
            assert_eq!(root_mailbox_entries(t.path(), mailbox), 1, "{mailbox}");
        }
    }

    #[test_id(t2natz3)]
    #[test]
    fn a_created_ask_opens_its_ask_row_naming_the_work_bead_it_holds() {
        let t = testkit::TempDir::new("mail-ask-row-at-creation");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
        let ask = SendArgs {
            bead: "sp-w1",
            ..ask_args()
        };
        send(&bd, &ask_env(t.path()), &ask, ASK_BODY.into()).unwrap();
        assert_eq!(
            *bd.ask_rows.borrow(),
            vec![(
                "sp-new1".to_string(),
                "sp-w1".to_string(),
                "Grant it?".to_string()
            )]
        );
        assert!(!closed(&bd));
    }

    #[test_id(tjm3mqf)]
    #[test]
    fn a_question_to_the_concierge_opens_no_ask_row_and_the_same_one_to_the_operator_opens_one() {
        let unclassed = "## Question\nDispatch the run?\n\n## Default\nwait\n";
        let classed =
            format!("{unclassed}\n## Class basis\nit is policy\n## What was read\nthe statutes\n");
        for (mailbox, class, body, rows) in [
            ("concierge", "", unclassed, 0),
            ("operator", "policy", classed.as_str(), 1),
        ] {
            let t = testkit::TempDir::new("mail-ask-row-by-mailbox");
            let mut e = ask_env(t.path());
            e.lint_considered = None;
            e.kinds_dir = spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("mail/kinds");
            std::fs::create_dir_all(t.path().join("mail/concierge/new")).unwrap();
            let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
            let ask = SendArgs {
                mailbox,
                class,
                from: Some("builder <builder@spira>"),
                bead: "sp-w1",
                default: "wait",
                subject: "Dispatch the run?",
                ..ask_args()
            };
            let out = send_with(&bd, &e, &ask, body.into(), &deliver_to_maildir).unwrap();
            assert_eq!(out.mailbox, mailbox);
            assert_eq!(bd.ask_rows.borrow().len(), rows, "{mailbox}");
            let filed = bd.calls().iter().any(|c| c.0[0] == "create");
            assert_eq!(filed, rows == 1, "{mailbox}: {:?}", bd.calls());
        }
    }

    #[test_id(twm9w02)]
    #[test]
    fn a_delivered_ask_names_its_bead_in_subject_and_first_body_line() {
        let t = testkit::TempDir::new("mail-ask-names-bead");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok("sp-new1\n"), BdOut::ok("")]);
        send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap();
        let m = body_of(t.path());
        assert!(m.contains("Subject: Grant it? [sp-new1]\n"), "{m}");
        let body = m.split_once("\n\n").unwrap().1;
        assert_eq!(body.lines().next(), Some("sp-new1"), "{m}");
    }

    #[test_id(teovvnm)]
    #[test]
    fn an_ask_whose_bead_create_fails_sends_no_mail() {
        let t = testkit::TempDir::new("mail-ask-create-fails");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::fail(1, "store down")]);
        let err = send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap_err();
        assert!(
            err.contains("ask not sent") && err.contains("store down"),
            "{err}"
        );
        assert_eq!(mailbox_entries(t.path()), 0);
    }

    const ASK_LIST: &str = r#"[{"id":"sp-new1","title":"Grant it?","labels":["needs-x"]}]"#;

    #[test_id(tqbaihl)]
    #[test]
    fn an_ask_whose_create_reply_was_lost_but_whose_row_exists_is_sent() {
        let t = testkit::TempDir::new("mail-ask-lost-reply");
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::fail(2, ""),
            BdOut::ok(ASK_LIST),
            BdOut::ok(""),
        ]);
        let out = send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap();
        assert_eq!(out.x_bead.as_deref(), Some("sp-new1"));
        assert_eq!(mailbox_entries(t.path()), 1);
        assert_eq!(
            *bd.ask_rows.borrow(),
            vec![(
                "sp-new1".to_string(),
                String::new(),
                "Grant it?".to_string()
            )]
        );
    }

    #[test_id(t8uhdzk)]
    #[test]
    fn an_ask_whose_create_reply_was_lost_and_whose_row_is_absent_refuses_and_says_nothing_was_recorded(
    ) {
        let t = testkit::TempDir::new("mail-ask-lost-reply-absent");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::fail(2, ""), BdOut::ok("[]")]);
        let err = send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap_err();
        assert!(err.contains("nothing was recorded"), "{err}");
        assert_eq!(mailbox_entries(t.path()), 0);
        assert!(bd.ask_rows.borrow().is_empty());
    }

    #[test_id(t3xavph)]
    #[test]
    fn a_failed_duplicate_check_does_not_stop_a_create_whose_reply_was_then_lost_from_being_reported_as_sent(
    ) {
        let t = testkit::TempDir::new("mail-ask-dupcheck-fails-lost-reply");
        let bd = FakeBd::new(vec![
            BdOut::fail(2, "dolt: connection refused"),
            BdOut::fail(2, ""),
            BdOut::ok(ASK_LIST),
            BdOut::ok(""),
        ]);
        let out = send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap();
        assert_eq!(out.x_bead.as_deref(), Some("sp-new1"));
        assert_eq!(mailbox_entries(t.path()), 1);
    }

    #[test_id(tsvngvs)]
    #[test]
    fn a_lost_create_whose_readback_also_fails_is_unknown_and_names_both_failures() {
        let t = testkit::TempDir::new("mail-ask-lost-and-unreadable");
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::fail(
                2,
                "bdq: bd create exited 2 with no output after 3 attempt(s)",
            ),
            BdOut::fail(2, "dolt: connection refused"),
        ]);
        let err = send(&bd, &ask_env(t.path()), &ask_args(), ASK_BODY.into()).unwrap_err();
        assert!(
            err.contains("bd create exited 2")
                && err.contains("dolt: connection refused")
                && err.contains("may exist"),
            "{err}"
        );
        assert!(!err.contains("no stderr"), "{err}");
        assert_eq!(mailbox_entries(t.path()), 0);
    }

    #[test_id(tm4zeg5)]
    #[test]
    fn a_created_ask_whose_mail_fails_names_the_bead_and_says_the_mail_was_not_delivered() {
        let t = testkit::TempDir::new("mail-ask-mail-fails");
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::ok("sp-new1\n"),
            BdOut::ok(""),
            BdOut::ok(""),
        ]);
        let deliver: DeliverFn = &|_, _, _, _| Err("disk full".to_string());
        let err = send_with(
            &bd,
            &ask_env(t.path()),
            &ask_args(),
            ASK_BODY.into(),
            deliver,
        )
        .unwrap_err();
        assert!(
            err.contains("sp-new1") && err.contains("mail was not delivered"),
            "{err}"
        );
    }

    #[test_id(t96xjm8)]
    #[test]
    fn a_muted_work_ask_still_lands_unseen_in_new() {
        let t = testkit::TempDir::new("mail-ask-muted-work");
        let mut e = env(t.path());
        e.mute = true;
        let ask = SendArgs {
            bead: "sp-work9",
            ..args("Which way?", false)
        };
        let body = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let out = send(&FakeBd::new(vec![]), &e, &ask, body.into()).unwrap();
        assert!(
            out.delivered_path.to_string_lossy().contains("/new/"),
            "{:?}",
            out.delivered_path
        );
        let plain = send(
            &FakeBd::new(vec![]),
            &e,
            &args("Plain?", false),
            body.into(),
        )
        .unwrap();
        assert!(
            plain.delivered_path.to_string_lossy().contains("/cur/"),
            "{:?}",
            plain.delivered_path
        );
    }

    fn guarded(root: &Path, considered: Option<&str>) -> Env {
        let reg = root.join("guards");
        std::fs::write(&reg, "law-alloc | refuse | pick \\w+ from a configured range\nlaw-touch | show | allocator\n").unwrap();
        let mut e = env(root);
        e.statute_guards = reg.to_string_lossy().into_owned();
        e.statute_considered = considered.map(str::to_string);
        e
    }

    fn body_of(root: &Path) -> String {
        let new = root.join("mail/operator/new");
        let f = std::fs::read_dir(new)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::read_to_string(f).unwrap()
    }

    fn shelved(root: &Path) -> Env {
        let dir = root.join("shelf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("law-disk-growth.txt"),
            "Proposals to grow the scratch disk are refused.",
        )
        .unwrap();
        let mut e = env(root);
        e.statute_dir = dir;
        e
    }

    #[test_id(tr8m2qv)]
    #[test]
    fn a_question_on_a_ruled_matter_names_its_rulings_on_the_message_and_an_unruled_one_does_not() {
        let t = testkit::TempDir::new("mail-rulings");
        for d in ["mail/operator/new", "mail/concierge/new", "run"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        let e = shelved(t.path());
        let body = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let ruled = SendArgs {
            class: "policy",
            default: "refuse",
            ..args("Grow the scratch disk?", false)
        };
        send(&FakeBd::new(vec![]), &e, &ruled, body.into()).unwrap();
        assert!(body_of(t.path()).contains("law-disk-growth"), "ruled");
        let to_concierge = SendArgs {
            mailbox: "concierge",
            ..ruled
        };
        send(&FakeBd::new(vec![]), &e, &to_concierge, body.into()).unwrap();
        let sent = std::fs::read_dir(t.path().join("mail/concierge/new"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(std::fs::read_to_string(sent)
            .unwrap()
            .contains("law-disk-growth"));
        let other = SendArgs {
            class: "policy",
            default: "refuse",
            ..args("Rename the zebra?", false)
        };
        let t2 = testkit::TempDir::new("mail-rulings-none");
        std::fs::create_dir_all(t2.path().join("mail/operator/new")).unwrap();
        std::fs::create_dir_all(t2.path().join("run")).unwrap();
        let e2 = shelved(t2.path());
        send(&FakeBd::new(vec![]), &e2, &other, body.into()).unwrap();
        assert!(!body_of(t2.path()).contains("Rulings found"));
    }

    #[test_id(tf5j7wn)]
    #[test]
    fn a_failed_ruling_lookup_still_delivers_the_question() {
        let t = testkit::TempDir::new("mail-rulings-fail");
        std::fs::create_dir_all(t.path().join("mail/operator/new")).unwrap();
        std::fs::create_dir_all(t.path().join("run")).unwrap();
        let mut e = env(t.path());
        e.statute_dir = t.path().join("no-such-shelf");
        let ask = SendArgs {
            class: "policy",
            default: "refuse",
            ..args("Grow the scratch disk?", false)
        };
        let body = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        send(&FakeBd::new(vec![]), &e, &ask, body.into()).unwrap();
        assert!(!body_of(t.path()).contains("Rulings found"));
        let failed = find_rulings(&e, "Grow?", "no", "q").unwrap_err();
        assert!(failed.contains("statute shelf"), "{failed}");
        e.statute_dir = PathBuf::new();
        assert!(find_rulings(&e, "Grow?", "no", "q").is_err());
    }

    #[test_id(tky36fa)]
    #[test]
    fn an_ask_contradicting_a_statute_is_refused_and_nothing_is_delivered() {
        let t = testkit::TempDir::new("mail-statute-refuse");
        let e = guarded(t.path(), None);
        let err = send(
            &FakeBd::new(vec![]),
            &e,
            &args("Pick VMIDs from a configured range?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap_err();
        assert!(
            err.contains("law-alloc") && err.contains("BEAD_STATUTE_CONSIDERED"),
            "{err}"
        );
        assert_eq!(mailbox_entries(t.path()), 0);
        let err = send(
            &FakeBd::new(vec![]),
            &e,
            &args("Which?", true),
            "pick x from a configured range\n## Class basis\np\n## What was read\nthe statutes\n"
                .into(),
        )
        .unwrap_err();
        assert!(err.contains("law-alloc"), "a dry run refuses too: {err}");
    }

    #[test_id(trjqxaa)]
    #[test]
    fn an_override_reason_admits_the_ask_and_is_recorded_in_it() {
        let t = testkit::TempDir::new("mail-statute-override");
        let e = guarded(t.path(), Some("fixture only"));
        send(
            &FakeBd::new(vec![]),
            &e,
            &args("Pick VMIDs from a configured range?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        let m = body_of(t.path());
        assert!(
            m.contains("Statute check: law-alloc (override: fixture only)"),
            "{m}"
        );
    }

    #[test_id(tfyv9vj)]
    #[test]
    fn an_alert_quoting_the_shipped_guards_own_refusal_is_delivered_and_its_own_words_are_still_judged(
    ) {
        const SHIPPED: &str = include_str!("../../spira/statute-guards");
        let refusal =
            ::bead::statute::gate(SHIPPED, "we will run the suite on the host", None).unwrap_err();
        let t = testkit::TempDir::new("mail-statute-quote");
        let reg = t.path().join("guards");
        std::fs::write(&reg, SHIPPED).unwrap();
        let mut e = env(t.path());
        e.statute_guards = reg.to_string_lossy().into_owned();
        let alert = SendArgs {
            mailbox: "concierge",
            kind: "alert",
            ..args("Merge queue: spira filing refused", false)
        };
        for lead in [
            "",
            "Fix-forward bead: not filed, the content door refused it: ",
        ] {
            let out = send(
                &FakeBd::new(vec![]),
                &e,
                &alert,
                format!("## Alert\nThe door refused a filing.\n\n{lead}{refusal}\n"),
            )
            .unwrap();
            assert!(
                std::fs::read_to_string(out.delivered_path)
                    .unwrap()
                    .contains(&refusal),
                "verbatim"
            );
        }
        let own = format!("## Alert\n{refusal}\n\nSo we will run the suite on the host.\n");
        let err = send(&FakeBd::new(vec![]), &e, &alert, own).unwrap_err();
        assert!(err.contains("law-tests-run-only-through-testenv"), "{err}");
        let unheaded =
            "## Alert\n  law-x (contradicts: \"run the suite on the host\")\n".to_string();
        assert!(
            send(&FakeBd::new(vec![]), &e, &alert, unheaded).is_err(),
            "a quoted line outside a report is judged"
        );
    }

    #[test_id(temjuft)]
    #[test]
    fn a_touching_ask_is_recorded_and_a_clean_one_is_not() {
        let t = testkit::TempDir::new("mail-statute-touch");
        let e = guarded(t.path(), None);
        send(
            &FakeBd::new(vec![]),
            &e,
            &args("Ask the allocator?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        assert!(body_of(t.path()).contains("Statute check: law-touch"));
        let t = testkit::TempDir::new("mail-statute-clean");
        send(
            &FakeBd::new(vec![]),
            &guarded(t.path(), None),
            &args("Tidy?", false),
            "## Class basis\nit is policy\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
        assert!(!body_of(t.path()).contains("Statute check"));
    }

    #[test_id(t47fwdl)]
    #[test]
    fn an_unreadable_registry_refuses_and_an_empty_key_is_inert() {
        let t = testkit::TempDir::new("mail-statute-unreadable");
        let mut e = guarded(t.path(), None);
        e.statute_guards = t.path().join("missing").to_string_lossy().into_owned();
        let err = send(
            &FakeBd::new(vec![]),
            &e,
            &args("Tidy?", false),
            "## Class basis\np\n## What was read\nthe statutes\n".into(),
        )
        .unwrap_err();
        assert!(err.contains("cannot read the statute registry"), "{err}");
        e.statute_guards = String::new();
        send(
            &FakeBd::new(vec![]),
            &e,
            &args("Pick x from a configured range", false),
            "## Class basis\np\n## What was read\nthe statutes\n".into(),
        )
        .unwrap();
    }
}
