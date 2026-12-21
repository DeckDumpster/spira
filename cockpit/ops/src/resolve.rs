//! resolve — close a bead the agent established or did itself, without paging the operator.
//!
//! Replaces `cockpit/resolve.sh` (sp-llbmi). See ../DESIGN.md.
//!
//! The operator's own call: *"for beads that are machine checkable... just go machine check
//! them. i don't need to take action if you can. this is perfectly acceptable for
//! non-destructive actions"* (law-check-it-yourself-before-asking). `--force`: rig beads are
//! usually assigned to the mayor, and closing one as `claude` is refused otherwise — the
//! assignee check is right for work, and this is a verdict on an ask, not work reassignment.
//! Reasons carry their evidence: a close that says "done" is a claim with nothing behind it.

use std::path::Path;

use crate::classify::Class;

pub struct BdResult {
    pub success: bool,
    pub combined: String,
}

pub trait Closer {
    fn close(&self, db: &Path, id: &str, reason: &str) -> BdResult;
    /// `bd show <id> --json`'s text, for the `work-bead:` labels the ask carries. `Err` is a
    /// show that gave no answer: cannot tell, never "no labels".
    fn show_json(&self, db: &Path, id: &str) -> Result<String, String>;
    /// `spira-lc withdraw-ask <work-bead> claude` → its exit code and output.
    fn withdraw_ask(&self, work_bead: &str) -> (i32, String);
    /// Whether the bead has a lifecycle row (`spira-lc show` exit 0). `Err` is a cannot-tell.
    fn has_lifecycle_row(&self, id: &str) -> Result<bool, String>;
    /// Whether `id` is an ask on the ask machine (`spira-lc show-ask` exit 0): the only
    /// authority on ask-ness. `Err` is a cannot-tell.
    fn is_ask(&self, id: &str) -> Result<bool, String>;
    /// `spira-lc close-ask <id> --exit withdrawn --quote <reason>` → its exit code and output;
    /// it also lifts the `ask` hold on the work bead the ask names.
    fn withdraw_ask_row(&self, id: &str, reason: &str) -> (i32, String);
    /// `spira-lc <argv>`, an ask machine verb, → its exit code and output. A closer that records
    /// no answer leaves the default, a cannot-tell.
    fn ask_machine(&self, _argv: &[&str]) -> (i32, String) {
        (2, "this closer records no answer".into())
    }
}

/// The work beads an ask names on its own `work-bead:<id>` labels (written by `mail send` on
/// the tracking bead of a question about a work bead), read from the `labels` field of the
/// bead `id` in `bd show --json` — never a label some other bead in the show carries
/// (law-lifecycle-state-is-not-text). `Err` when the show is not a bead's JSON.
pub fn work_beads(id: &str, show_json: &str) -> Result<Vec<String>, String> {
    let v: serde_json::Value = serde_json::from_str(show_json)
        .map_err(|e| format!("bd show {id} --json is not JSON: {e}"))?;
    let bead = match &v {
        serde_json::Value::Array(rows) => rows.iter().find(|r| r["id"].as_str() == Some(id)),
        serde_json::Value::Object(_) if v["id"].as_str().is_none_or(|i| i == id) => Some(&v),
        _ => None,
    };
    let Some(bead) = bead else {
        return Ok(Vec::new());
    };
    let labels = match &bead["labels"] {
        serde_json::Value::Null => return Ok(Vec::new()),
        serde_json::Value::Array(l) => l,
        other => {
            return Err(format!(
                "bd show {id} --json: labels is not a list: {other}"
            ))
        }
    };
    let mut out: Vec<String> = labels
        .iter()
        .filter_map(|l| l.as_str()?.strip_prefix("work-bead:"))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    out.dedup();
    Ok(out)
}

pub enum Outcome {
    Closed(String),
    Failed(String),
}

pub fn usage_error(id: &str, reason: &str) -> bool {
    id.is_empty() || reason.is_empty()
}

pub const USAGE: &str = "usage: resolve <bead-id> \"<reason with evidence>\"   (or - to read stdin)\n       resolve --ask <ask-id> --chat-answer \"<his words>\" --account \"<what you did>\" [<class>]\n       resolve --ask <ask-id> <class>   (an answer already recorded, by any route)\n       <class>: --becomes <slug> [-- enact|point <rule.sh arguments after the slug>] | --one-off \"<why>\" | --was-governed-by <slug>";

pub const HELP: &str = "\
  <bead-id> \"<reason>\"   close an ask without the operator's answer: its record reads WITHDRAWN
  --ask <ask-id>           with the next two: record the answer the operator gave in chat
  --chat-answer <words>    his words, verbatim and nothing else: the record's quote
  --account <text>         what you did about them: the bead's close reason
  --becomes <slug>         the answer is law: the question's words become a case of the ruling,
                           which `-- enact ...` or `-- point ...` enters in the same step
  --one-off <why>          the answer does not generalise, and why
  --was-governed-by <slug> the ruling had already answered this: a miss, a repeat if it had a case
                           with none of the three, the answer counts as a one-off with no reason
  -                        as the reason, the words or the account: read it from standard input
  -h, --help               this text
exit: 0 closed; 1 refused or failed (the message says what clears it); 2 usage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Close {
        id: String,
        reason: String,
    },
    ChatAnswer {
        id: String,
        words: String,
        account: String,
        class: Option<Class>,
    },
    Classify {
        id: String,
        class: Class,
    },
    Help,
}

pub fn parse(args: &[String]) -> Result<Invocation, String> {
    let first = args.first().map(String::as_str).unwrap_or("");
    if matches!(first, "-h" | "--help") {
        return Ok(Invocation::Help);
    }
    if !first.starts_with("--") {
        let reason = args.get(1).cloned().unwrap_or_default();
        return if usage_error(first, &reason) {
            Err(USAGE.into())
        } else {
            Ok(Invocation::Close {
                id: first.into(),
                reason,
            })
        };
    }
    let (flags, write) = match args.iter().position(|a| a == "--") {
        Some(at) => (&args[..at], Some(args[at + 1..].to_vec())),
        None => (args, None),
    };
    let (mut id, mut words, mut account) = (None, None, None);
    let (mut becomes, mut one_off, mut governed) = (None, None, None);
    let mut rest = flags.iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.as_str() {
            "--ask" => &mut id,
            "--chat-answer" => &mut words,
            "--account" => &mut account,
            "--becomes" => &mut becomes,
            "--one-off" => &mut one_off,
            "--was-governed-by" => &mut governed,
            other => {
                return Err(format!(
                    "resolve: unexpected argument {other:?}; name each value with a flag\n{USAGE}"
                ))
            }
        };
        *slot = Some(rest.next().cloned().unwrap_or_default());
    }
    let required = |flag: &str, value: Option<String>| match value {
        Some(v) if !v.trim().is_empty() => Ok(v),
        _ => Err(format!(
            "resolve: {flag} is required and takes a value\n{USAGE}"
        )),
    };
    if [&becomes, &one_off, &governed]
        .iter()
        .filter(|c| c.is_some())
        .count()
        > 1
    {
        return Err(format!(
            "resolve: give one of --becomes, --one-off and --was-governed-by\n{USAGE}"
        ));
    }
    if let Some(w) = &write {
        if w.iter().any(|a| a == "--dry-run") {
            return Err(format!(
                "resolve: --dry-run writes no ruling, so the answer would be classed as law with none\n{USAGE}"
            ));
        }
        if becomes.is_none() || !matches!(w.first().map(String::as_str), Some("enact" | "point")) {
            return Err(format!(
                "resolve: `-- enact ...` or `-- point ...` follows --becomes\n{USAGE}"
            ));
        }
    }
    let class = if becomes.is_some() {
        Some(Class::Becomes {
            slug: required("--becomes", becomes)?,
            write: write.unwrap_or_default(),
        })
    } else if one_off.is_some() {
        Some(Class::OneOff(required("--one-off", one_off)?))
    } else if governed.is_some() {
        Some(Class::Governed(required("--was-governed-by", governed)?))
    } else {
        None
    };
    let id = required("--ask", id)?;
    if words.is_none() && account.is_none() {
        if let Some(class) = class {
            return Ok(Invocation::Classify { id, class });
        }
    }
    let words = required("--chat-answer", words)?;
    let account = required("--account", account)?;
    if words == "-" && account == "-" {
        return Err("resolve: only one of --chat-answer and --account can be read from standard input; pass the other as an argument".into());
    }
    Ok(Invocation::ChatAnswer {
        id,
        words,
        account,
        class,
    })
}

/// What `id` is to this tool: whether the ask machine holds it, and the work beads a legacy ask
/// names. A work bead, or a question the store cannot answer, is refused before any write.
fn look(id: &str, db: &Path, closer: &dyn Closer) -> Result<(bool, Vec<String>), Outcome> {
    let on_ask_machine = match closer.is_ask(id) {
        Ok(a) => a,
        Err(e) => {
            return Err(Outcome::Failed(format!(
                "resolve: cannot tell whether {id} is an ask ({}); nothing was changed",
                e.trim()
            )))
        }
    };
    let named = if on_ask_machine {
        Ok(Vec::new())
    } else {
        closer.show_json(db, id).and_then(|j| work_beads(id, &j))
    };
    let named = match named {
        Ok(n) => n,
        Err(e) => {
            return Err(Outcome::Failed(format!(
                "resolve: cannot tell which work beads {id} names ({}); nothing was changed",
                e.trim()
            )))
        }
    };
    let legacy_ask = !named.is_empty();
    match closer.has_lifecycle_row(id) {
        Ok(false) => {}
        Ok(true) if legacy_ask || on_ask_machine => {}
        Ok(true) => {
            return Err(Outcome::Failed(format!(
                "resolve: {id} is a work bead (it has a lifecycle row and is no ask); resolve closes an ask bead. \
To lift an ask hold on a work bead use `reply`; nothing was changed"
            )))
        }
        Err(e) => return Err(Outcome::Failed(format!("resolve: cannot tell whether {id} is a work bead ({}); nothing was changed", e.trim()))),
    }
    Ok((on_ask_machine, named))
}

fn db_name(db: &Path) -> String {
    db.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn close_failed(id: &str, db: &Path, r: &BdResult) -> String {
    // Unlike the bash original, bd's own output is included in the returned message
    // rather than printed separately — see ../DESIGN.md Decisions.
    let mut msg = format!("resolve: failed to close {id} in {}\n", db.display());
    for line in r.combined.lines() {
        msg.push_str("  bd: ");
        msg.push_str(line);
        msg.push('\n');
    }
    msg.pop();
    msg
}

/// Records the answer the operator gave in chat, then closes the ask's bead. The record is
/// written first because closing the bead of an OPEN ask withdraws it, which is terminal.
pub fn answer_from_chat(
    id: &str,
    words: &str,
    account: &str,
    db: &Path,
    closer: &dyn Closer,
) -> Outcome {
    // Checked here as well as in `parse`, which sees only the `-` of a text read from stdin.
    if words.trim().is_empty() || account.trim().is_empty() {
        return Outcome::Failed("resolve: --chat-answer and --account may not be empty; nothing was changed. Exit: pass his words and what you did".into());
    }
    match look(id, db, closer) {
        Err(refused) => return refused,
        Ok((false, _)) => {
            return Outcome::Failed(format!(
                "resolve: {id} is not an ask on the ask machine, which alone records a chat answer; nothing was changed. \
Exit: put the question to the operator in a new ask and record his answer on that one, or close this bead with `resolve {id} \"<reason>\"`, which records no answer"
            ))
        }
        Ok((true, _)) => {}
    }
    let argv = [
        "close-ask",
        id,
        "--exit",
        "answered",
        "--channel",
        "chat",
        "--quote",
        words,
        "--actor",
        "claude",
        "--account",
        account,
    ];
    let said = match closer.ask_machine(&argv) {
        (0, out) => out,
        (3, out) => {
            return Outcome::Failed(format!(
                "resolve: ask {id} would not take the answer ({}); nothing was changed. \
Exit: `spira-lc show-ask {id}`: while it reads OPEN, run this again. A closed ask is not answered again: one reading ANSWERED is classed by `resolve --ask {id}` with --becomes, --one-off or --was-governed-by alone",
                out.trim()
            ))
        }
        (code, out) => {
            return Outcome::Failed(format!(
                "resolve: could not record the answer on {id} (spira-lc close-ask exit {code}): {}. \
Exit: `spira-lc show-ask {id}` says whether it was recorded; while it reads OPEN, run this again",
                out.trim()
            ))
        }
    };
    let r = closer.close(db, id, account);
    if !r.success {
        return Outcome::Failed(format!(
            "{}\nThe answer is recorded on {id}. Exit: `resolve {id} \"<what you did>\"` closes the bead and leaves the answer as recorded",
            close_failed(id, db, &r)
        ));
    }
    let mut msg = format!(
        "resolved {id} ({}): recorded the operator's answer from chat",
        db_name(db)
    );
    if !said.trim().is_empty() {
        msg.push('\n');
        msg.push_str(said.trim());
    }
    Outcome::Closed(msg)
}

pub fn run(id: &str, reason: &str, db: &Path, closer: &dyn Closer) -> Outcome {
    let (on_ask_machine, named) = match look(id, db, closer) {
        Ok(seen) => seen,
        Err(refused) => return refused,
    };
    let r = closer.close(db, id, reason);
    if r.success {
        // A RESOLVED ASK IS A QUESTION CLOSED WITHOUT THE OPERATOR'S ANSWER (sp-v62vn
        // follow-up): the agent established it.
        // `work ask` held the asking bead and only a Reply or an AskWithdrawn lifts it, so a
        // resolve emits withdraw-ask for every work bead the ask names. Exit 1 (no row) and 3
        // (no ask hold) are not failures; a cannot-tell fails the resolve: the ask is closed but the bead is still held.
        let mut msg = format!("resolved {id} ({})", db_name(db));
        let mut unlifted = false;
        if on_ask_machine {
            return match closer.withdraw_ask_row(id, reason) {
                (0, _) | (3, _) => Outcome::Closed(msg),
                (code, out) => {
                    msg.push_str(&format!("\nFAILED: the ask row of {id} was not closed (spira-lc close-ask exit {code}): {}", out.trim()));
                    Outcome::Failed(msg)
                }
            };
        }
        for w in named {
            match closer.withdraw_ask(&w) {
                (0, _) => msg.push_str(&format!("\nwithdrew the ask hold on {w}")),
                (1, _) | (3, _) => {}
                (code, out) => {
                    unlifted = true;
                    msg.push_str(&format!("\nFAILED: the ask hold on {w} was not lifted (spira-lc withdraw-ask exit {code}): {}", out.trim()));
                }
            }
        }
        if unlifted {
            return Outcome::Failed(msg);
        }
        Outcome::Closed(msg)
    } else {
        Outcome::Failed(close_failed(id, db, &r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        success: bool,
        combined: &'static str,
    }
    impl Closer for Fake {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            BdResult {
                success: self.success,
                combined: self.combined.to_string(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok("[]".into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("no work bead, no withdraw")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("not an ask")
        }
    }

    struct AskFake {
        labels: &'static str,
        code: i32,
        withdrawn: std::cell::RefCell<Vec<String>>,
    }
    impl Closer for AskFake {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok(format!(
                r#"[{{"id":"sp-ask1","labels":[{}]}}]"#,
                self.labels
            ))
        }
        fn withdraw_ask(&self, w: &str) -> (i32, String) {
            self.withdrawn.borrow_mut().push(w.to_string());
            (self.code, "cannot tell: socket".into())
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("a legacy ask is not on the ask machine")
        }
    }

    struct WorkFake {
        closed: std::cell::Cell<bool>,
    }
    impl Closer for WorkFake {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            self.closed.set(true);
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok("[]".into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("refused before any write")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("refused before any write")
        }
    }

    struct AskRowFake;
    impl Closer for AskRowFake {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok(r#"{"labels":["work-bead:sp-w1"]}"#.into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            (0, String::new())
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("a legacy ask is not on the ask machine")
        }
    }

    /// An ask on the ask machine: no work-bead label, no bead row, and (sp-wry7rt) it is
    /// still an ask — decided by the machine, not by a label.
    struct MachineAsk {
        code: i32,
        closed: std::cell::RefCell<Vec<(String, String)>>,
    }
    impl Closer for MachineAsk {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok(r#"[{"id":"sp-ask1","labels":["overseer"]}]"#.into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("the ask row names its work bead; close-ask lifts the hold")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn withdraw_ask_row(&self, id: &str, reason: &str) -> (i32, String) {
            self.closed
                .borrow_mut()
                .push((id.to_string(), reason.to_string()));
            (self.code, "cannot tell".into())
        }
    }

    /// A work bead whose show carries a `work-bead:` label only on a bead it depends on: that
    /// label is not the bead's own, so it is no ask, and resolve must refuse it.
    struct DependsOnAnAsk {
        closed: std::cell::Cell<bool>,
    }
    impl Closer for DependsOnAnAsk {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            self.closed.set(true);
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok(r#"[{"id":"sp-w1","labels":["builder"],"dependencies":[{"id":"sp-ask9","labels":["work-bead:sp-w1"]}]}]"#.into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("a work bead withdraws nothing")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("no ask row")
        }
    }

    #[test_id(tb85ivd)]
    #[test]
    fn a_work_bead_is_no_ask_for_a_label_another_bead_in_its_show_carries() {
        let c = DependsOnAnAsk {
            closed: Default::default(),
        };
        let Outcome::Failed(s) = run("sp-w1", "moot", Path::new("db"), &c) else {
            panic!("a work bead was closed as an ask")
        };
        assert!(s.contains("is a work bead"), "{s}");
        assert!(!c.closed.get());
    }

    #[test_id(tvsi6ug)]
    #[test]
    fn an_ask_with_no_work_bead_label_resolves_cleanly_through_the_ask_machine() {
        let c = MachineAsk {
            code: 0,
            closed: Default::default(),
        };
        let Outcome::Closed(s) = run(
            "sp-ask1",
            "statute question answered in the pane",
            Path::new("db"),
            &c,
        ) else {
            panic!()
        };
        assert_eq!(s, "resolved sp-ask1 (db)");
        assert_eq!(
            *c.closed.borrow(),
            vec![(
                "sp-ask1".to_string(),
                "statute question answered in the pane".to_string()
            )]
        );
    }

    #[test_id(td1apej)]
    #[test]
    fn an_ask_row_left_open_fails_the_resolve_and_a_closed_one_is_quiet() {
        let Outcome::Failed(s) = run(
            "sp-ask1",
            "moot",
            Path::new("db"),
            &MachineAsk {
                code: 2,
                closed: Default::default(),
            },
        ) else {
            panic!()
        };
        assert!(
            s.contains("FAILED: the ask row of sp-ask1 was not closed"),
            "{s}"
        );
        assert!(matches!(
            run(
                "sp-ask1",
                "moot",
                Path::new("db"),
                &MachineAsk {
                    code: 3,
                    closed: Default::default()
                }
            ),
            Outcome::Closed(_)
        ));
    }

    #[test_id(toqd0g4)]
    #[test]
    fn an_ask_bead_with_a_lifecycle_row_still_closes() {
        assert!(matches!(
            run("sp-a1", "moot", Path::new("db"), &AskRowFake),
            Outcome::Closed(_)
        ));
    }

    #[test_id(t0cbcsc)]
    #[test]
    fn a_work_bead_is_refused_naming_reply_and_nothing_is_written() {
        let c = WorkFake {
            closed: Default::default(),
        };
        let Outcome::Failed(s) = run("sp-w1", "moot", Path::new("db"), &c) else {
            panic!("expected Failed")
        };
        assert!(s.contains("`reply`"), "{s}");
        assert!(!c.closed.get());
    }

    /// THE GAP THIS CLOSES (sp-v62vn follow-up): resolving an ask about a work bead —
    /// the question closed without the operator's answer — withdraws that bead's ask hold.
    #[test_id(tongh1h)]
    #[test]
    fn resolving_an_ask_about_a_work_bead_withdraws_its_ask_hold() {
        let c = AskFake {
            labels: r#""overseer","work-bead:sp-w1""#,
            code: 0,
            withdrawn: Default::default(),
        };
        let Outcome::Closed(s) = run("sp-ask1", "moot", Path::new("db"), &c) else {
            panic!()
        };
        assert_eq!(*c.withdrawn.borrow(), vec!["sp-w1".to_string()]);
        assert!(s.contains("withdrew the ask hold on sp-w1"), "{s}");
    }

    #[test_id(t8m3usc)]
    #[test]
    fn a_refused_withdraw_is_quiet_and_a_cannot_tell_is_reported() {
        let c = AskFake {
            labels: r#""work-bead:sp-w1""#,
            code: 3,
            withdrawn: Default::default(),
        };
        let Outcome::Closed(s) = run("sp-ask1", "moot", Path::new("db"), &c) else {
            panic!()
        };
        assert_eq!(s, "resolved sp-ask1 (db)");
        let c = AskFake {
            labels: r#""work-bead:sp-w1""#,
            code: 2,
            withdrawn: Default::default(),
        };
        let Outcome::Failed(s) = run("sp-ask1", "moot", Path::new("db"), &c) else {
            panic!("a hold left in place is a failed resolve")
        };
        assert!(
            s.contains("FAILED: the ask hold on sp-w1 was not lifted"),
            "{s}"
        );
        let c = AskFake {
            labels: r#""overseer""#,
            code: 0,
            withdrawn: Default::default(),
        };
        run("sp-ask1", "moot", Path::new("db"), &c);
        assert!(c.withdrawn.borrow().is_empty());
    }

    /// An ask on the ask machine that records every write, answering `close-ask` with `code`.
    #[derive(Default)]
    struct ChatAsk {
        code: i32,
        writes: std::cell::RefCell<Vec<Vec<String>>>,
    }
    impl Closer for ChatAsk {
        fn close(&self, _db: &Path, id: &str, reason: &str) -> BdResult {
            self.writes
                .borrow_mut()
                .push(vec!["close".into(), id.into(), reason.into()]);
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok("[]".into())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("close-ask lifts the hold")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("an answered ask is not withdrawn")
        }
        fn ask_machine(&self, argv: &[&str]) -> (i32, String) {
            self.writes
                .borrow_mut()
                .push(argv.iter().map(|a| a.to_string()).collect());
            (
                self.code,
                if self.code == 0 {
                    String::new()
                } else {
                    "refused: Terminal".into()
                },
            )
        }
    }

    #[test_id(txrwsx6)]
    #[test]
    fn a_chat_answer_records_his_words_alone_before_the_bead_closes_with_the_account() {
        let c = ChatAsk::default();
        let Outcome::Closed(s) = answer_from_chat(
            "sp-ask1",
            "yes, approved.",
            "landed the brief",
            Path::new("db"),
            &c,
        ) else {
            panic!()
        };
        assert!(s.starts_with("resolved sp-ask1 (db)"), "{s}");
        assert_eq!(
            *c.writes.borrow(),
            [
                vec![
                    "close-ask",
                    "sp-ask1",
                    "--exit",
                    "answered",
                    "--channel",
                    "chat",
                    "--quote",
                    "yes, approved.",
                    "--actor",
                    "claude",
                    "--account",
                    "landed the brief"
                ],
                vec!["close", "sp-ask1", "landed the brief"],
            ]
        );
    }

    #[test_id(t0m0ggi)]
    #[test]
    fn a_chat_answer_on_a_closed_ask_is_refused_and_nothing_else_is_written() {
        let c = ChatAsk {
            code: 3,
            ..Default::default()
        };
        let Outcome::Failed(s) = answer_from_chat("sp-ask1", "yes", "did it", Path::new("db"), &c)
        else {
            panic!("a closed ask took an answer")
        };
        assert!(
            s.contains("nothing was changed") && s.contains("while it reads OPEN, run this again"),
            "{s}"
        );
        assert_eq!(c.writes.borrow().len(), 1, "only the refused close-ask");
    }

    #[test_id(tno4ylh)]
    #[test]
    fn a_chat_answer_the_store_cannot_record_leaves_the_bead_open() {
        let c = ChatAsk {
            code: 2,
            ..Default::default()
        };
        let Outcome::Failed(s) = answer_from_chat("sp-ask1", "yes", "did it", Path::new("db"), &c)
        else {
            panic!()
        };
        assert!(s.contains("Exit:"), "{s}");
        assert_eq!(c.writes.borrow().len(), 1);
    }

    #[test_id(thiv6jj)]
    #[test]
    fn an_empty_chat_answer_or_account_is_refused_before_any_write() {
        for (words, account) in [("", "did it"), ("yes", " \n")] {
            let c = ChatAsk::default();
            let Outcome::Failed(s) =
                answer_from_chat("sp-ask1", words, account, Path::new("db"), &c)
            else {
                panic!()
            };
            assert!(
                s.contains("nothing was changed") && s.contains("Exit:"),
                "{s}"
            );
            assert!(c.writes.borrow().is_empty());
        }
    }

    #[test_id(t8xs7ii)]
    #[test]
    fn a_chat_answer_on_a_work_bead_is_refused_naming_reply_and_nothing_is_written() {
        let c = WorkFake {
            closed: Default::default(),
        };
        let Outcome::Failed(s) = answer_from_chat("sp-w1", "yes", "did it", Path::new("db"), &c)
        else {
            panic!("expected Failed")
        };
        assert!(s.contains("`reply`"), "{s}");
        assert!(!c.closed.get());
    }

    #[test_id(t4kyq9z)]
    #[test]
    fn a_chat_answer_on_a_bead_the_ask_machine_does_not_hold_is_refused() {
        let c = AskFake {
            labels: r#""work-bead:sp-w1""#,
            code: 0,
            withdrawn: Default::default(),
        };
        let Outcome::Failed(s) = answer_from_chat("sp-ask1", "yes", "did it", Path::new("db"), &c)
        else {
            panic!()
        };
        assert!(
            s.contains("not an ask on the ask machine") && s.contains("Exit:"),
            "{s}"
        );
        assert!(c.withdrawn.borrow().is_empty());
    }

    #[test_id(ts4hxk3)]
    #[test]
    fn the_command_line_takes_the_chat_answer_by_name_and_the_bare_form_as_before() {
        let parsed = |a: &[&str]| parse(&a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        let chat = Invocation::ChatAnswer {
            id: "sp-a".into(),
            words: "yes".into(),
            account: "did it".into(),
            class: None,
        };
        assert_eq!(
            parsed(&["--ask", "sp-a", "--one-off", "this once"]),
            Ok(Invocation::Classify {
                id: "sp-a".into(),
                class: Class::OneOff("this once".into())
            })
        );
        assert_eq!(
            parsed(&["--ask", "sp-a", "--becomes", "disks", "--", "enact", "No."]),
            Ok(Invocation::Classify {
                id: "sp-a".into(),
                class: Class::Becomes {
                    slug: "disks".into(),
                    write: vec!["enact".into(), "No.".into()]
                }
            })
        );
        assert_eq!(
            parsed(&[
                "--ask",
                "sp-a",
                "--chat-answer",
                "yes",
                "--account",
                "did it"
            ]),
            Ok(chat.clone())
        );
        assert_eq!(
            parsed(&[
                "--account",
                "did it",
                "--chat-answer",
                "yes",
                "--ask",
                "sp-a"
            ]),
            Ok(chat)
        );
        assert_eq!(
            parsed(&["sp-a", "moot"]),
            Ok(Invocation::Close {
                id: "sp-a".into(),
                reason: "moot".into()
            })
        );
        assert_eq!(parsed(&["--help"]), Ok(Invocation::Help));
        for (args, names) in [
            (&["--ask", "sp-a", "--chat-answer", "yes"][..], "--account"),
            (
                &["--ask", "sp-a", "--account", "did it"][..],
                "--chat-answer",
            ),
            (
                &["--chat-answer", "yes", "--account", "did it"][..],
                "--ask",
            ),
            (
                &["--ask", "sp-a", "--chat-answer", " ", "--account", "did it"][..],
                "--chat-answer",
            ),
            (&["--ask", "sp-a", "yes"][..], "yes"),
            (
                &["--ask", "sp-a", "--chat-answer", "-", "--account", "-"][..],
                "standard input",
            ),
            (&["sp-a"][..], "usage:"),
            (
                &["--ask", "sp-a", "--one-off", "x", "--becomes", "y"][..],
                "one of",
            ),
            (
                &["--ask", "sp-a", "--one-off", "x", "--", "enact"][..],
                "follows --becomes",
            ),
            (
                &[
                    "--ask",
                    "sp-a",
                    "--becomes",
                    "y",
                    "--",
                    "enact",
                    "--dry-run",
                ][..],
                "writes no ruling",
            ),
        ] {
            let e = parsed(args).expect_err(&format!("{args:?}"));
            assert!(e.contains(names), "{args:?}: {e}");
        }
    }

    #[test_id(tuoikls)]
    #[test]
    fn usage_error_when_id_or_reason_missing() {
        assert!(usage_error("", "why"));
        assert!(usage_error("sp-1", ""));
        assert!(!usage_error("sp-1", "why"));
    }

    #[test_id(tzm0309)]
    #[test]
    fn success_message_names_id_and_db_basename() {
        let c = Fake {
            success: true,
            combined: "",
        };
        let out = run(
            "sp-abc",
            "did the thing, see diff",
            Path::new("var/spira/db"),
            &c,
        );
        match out {
            Outcome::Closed(s) => assert_eq!(s, "resolved sp-abc (db)"),
            Outcome::Failed(s) => panic!("expected Closed, got Failed({s})"),
        }
    }

    #[test_id(turdg7p)]
    #[test]
    fn failure_message_includes_bds_combined_output() {
        // The schema-mismatch scar this guards: bd's refusal text must survive, not just
        // a generic "failed to close" line.
        let c = Fake {
            success: false,
            combined: "refused: schema mismatch on write",
        };
        let out = run("sp-abc", "why", Path::new("db"), &c);
        match out {
            Outcome::Failed(s) => {
                assert!(s.starts_with("resolve: failed to close sp-abc in db\n"));
                assert!(s.contains("  bd: refused: schema mismatch on write"));
            }
            Outcome::Closed(s) => panic!("expected Failed, got Closed({s})"),
        }
    }
}
