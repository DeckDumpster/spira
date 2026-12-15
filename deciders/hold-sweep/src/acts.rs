//! What each step the sweep takes is made of: the messages, store writes and filings it asks for,
//! in the order they run. A step that must not repeat names itself, so the case records it once
//! it ran.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::history::{history_tail, text};
use super::rule::{Action, Answer, Hold, Subject, VerdictKind};

pub const ACTOR: &str = "reconciler";
const BREAKER_DEFAULT: &str = "drop or split the bead; it cannot progress with unchanged inputs";

/// One message to a mailbox, as `mail send` takes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub mailbox: String,
    pub subject: String,
    pub kind: String,
    pub default: Option<String>,
    pub class: Option<String>,
    pub bead: Option<String>,
    pub body: String,
}

/// Which diagnosis case a step belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseRef {
    pub bead: String,
    pub trigger: String,
    pub id: String,
}

impl CaseRef {
    /// The name the case's files are kept under.
    pub fn stem(&self) -> String {
        stem(&self.bead, &self.trigger, &self.id)
    }
}

pub fn stem(bead: &str, trigger: &str, id: &str) -> String {
    format!("{bead}-{trigger}-{id}")
}

/// What `hold-sweep.case` is asked to do to a case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaseOp {
    /// Record that the named step of the act was taken.
    Mark(String),
    /// Remove the case and its answer once the sweep has acted on them.
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseCall {
    pub case: CaseRef,
    pub op: CaseOp,
}

/// The session a diagnosis calls: what the worker writes into the case and files a bead from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub case: CaseRef,
    pub repo: String,
    pub reason: String,
    pub breaker: bool,
    /// The bead's history as the store printed it; the case records its claims and its lines.
    pub history: String,
    pub now: u64,
    pub deadline: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Mail(Mail),
    /// A control-store call; `wrap` leads the error when it fails.
    Store {
        argv: Vec<String>,
        wrap: Option<String>,
    },
    Mark(String),
    /// Ends the act; its own failure changes nothing.
    Close,
}

/// What the sweep knows of a bead beyond its holds, kept for the holds that may need an agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diag {
    pub history: String,
    /// What `spira-lc list --ids <bead>` printed.
    pub row: String,
    /// What `spira-lc content list --id <bead> --json` printed: an empty list for no bead.
    #[serde(default)]
    pub issue: String,
}

impl Diag {
    fn row_of(&self, bead: &str) -> Result<Value, String> {
        let rows: Value = serde_json::from_str(self.row.trim())
            .map_err(|e| format!("spira-lc list --ids {bead}: not JSON: {e}"))?;
        rows.as_array()
            .and_then(|rows| rows.first().cloned())
            .ok_or_else(|| format!("spira-lc list --ids {bead}: no row"))
    }

    pub fn repo(&self, bead: &str) -> Result<String, String> {
        text(&self.row_of(bead)?, "repo")
            .filter(|r| !r.is_empty())
            .ok_or_else(|| format!("spira-lc list --ids {bead}: the row names no repo"))
    }

    pub fn tip(&self, bead: &str) -> Result<String, String> {
        text(&self.row_of(bead)?, "tip")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("spira-lc list --ids {bead}: the row names no tip"))
    }

    /// What the bead records of its last match: `cannot-check <tip>`.
    pub fn match_verdict(&self, bead: &str) -> Result<Option<String>, String> {
        let shown = self.issue_of(bead)?;
        Ok(shown
            .get("metadata")
            .and_then(|m| text(m, "issue_match_verdict")))
    }

    fn issue_of(&self, bead: &str) -> Result<Value, String> {
        let shown: Value = serde_json::from_str(self.issue.trim())
            .map_err(|e| format!("spira-lc content list --id {bead}: not JSON: {e}"))?;
        shown
            .as_array()
            .map_or(Some(&shown), |rows| rows.first())
            .cloned()
            .ok_or_else(|| format!("spira-lc content list --id {bead}: the bead is not listed"))
    }

    /// The bead's `github:` reference; `Err` when its show answer cannot be read.
    pub fn github_ref(&self, bead: &str) -> Result<Option<String>, String> {
        let row = self.issue_of(bead)?;
        Ok(text(&row, "external_ref").filter(|r| r.starts_with("github:")))
    }

    fn row_lines(&self, bead: &str) -> String {
        match self.row_of(bead) {
            Ok(row) => serde_json::to_string_pretty(&row)
                .unwrap_or_default()
                .lines()
                .map(|l| format!("row: {l}\n"))
                .collect(),
            Err(e) => format!("row: (row unreadable: {e})\n"),
        }
    }
}

pub fn trigger(hold: &Hold, subject: &Subject) -> (&'static str, String) {
    match subject {
        Subject::Breaker { exits, .. } => (
            "breaker",
            exits.last().map(|x| x.ended_at).unwrap_or(0).to_string(),
        ),
        Subject::Poison => ("poison", hold.since.unwrap_or(0).to_string()),
    }
}

pub fn case_of(hold: &Hold, subject: &Subject) -> CaseRef {
    let (trigger, id) = trigger(hold, subject);
    CaseRef {
        bead: hold.bead.clone(),
        trigger: trigger.to_string(),
        id,
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

fn note(mailbox: &str, subject: &str, body: &str) -> Step {
    Step::Mail(Mail {
        mailbox: mailbox.into(),
        subject: subject.into(),
        kind: "note".into(),
        default: None,
        class: None,
        bead: None,
        body: format!("## Note\n{body}"),
    })
}

fn question(bead: &str, subject: &str, body: &str) -> Step {
    Step::Mail(Mail {
        mailbox: "concierge".into(),
        subject: subject.into(),
        kind: "question".into(),
        default: Some(BREAKER_DEFAULT.into()),
        class: None,
        bead: Some(bead.into()),
        body: body.into(),
    })
}

/// The verb files nothing when the tip already has its pass.
fn file_match(bead: &str) -> Step {
    Step::Store {
        argv: ["work", bead, "issue-match", "file", "--actor", ACTOR]
            .map(String::from)
            .to_vec(),
        wrap: Some(format!("the match pass of {bead} was not filed: ")),
    }
}

fn age_h(t: Option<u64>, now: u64) -> String {
    t.map(|s| format!("{}h", now.saturating_sub(s) / 3600))
        .unwrap_or_else(|| "unknown".into())
}

/// What an act needs to know besides the hold and the action.
pub struct Ctx<'a> {
    pub now: u64,
    /// Whether the hold's placer has a mailbox of its own.
    pub placer_has_mailbox: bool,
    /// Where a harness defect is filed.
    pub home_repo: &'a str,
    pub diag: Option<&'a Diag>,
    /// The steps of this act the case already records, when the case is readable.
    pub done: Option<&'a [String]>,
}

/// A step that runs once: skipped when the case records it, followed by the mark when it ran.
fn once(steps: &mut Vec<Step>, ctx: &Ctx, name: &str, step: Step) {
    if ctx.done.is_some_and(|d| d.iter().any(|x| x == name)) {
        return;
    }
    steps.push(step);
    if ctx.done.is_some() {
        steps.push(Step::Mark(name.to_string()));
    }
}

/// The steps that take `action` on `hold`, in order; `Err` when it cannot be taken at all.
pub fn steps_of(hold: &Hold, action: &Action, ctx: &Ctx) -> Result<Vec<Step>, String> {
    let bead = hold.bead.as_str();
    let reason = hold.detail.as_deref().unwrap_or("(no reason recorded)");
    let now = ctx.now;
    let mut steps = Vec::new();
    let closes = matches!(
        action,
        Action::TripBreaker { .. } | Action::DiagnosePoison { .. } | Action::Execute { .. }
    );
    match action {
        Action::TripBreaker { exits, window_secs, no_verdict } => {
            let evidence: String = exits
                .iter()
                .map(|x| format!("  epoch {} no-progress (unjudged-no-progress): {}\n", x.ended_at, x.note))
                .collect();
            let last = exits.last().map(|x| x.note.as_str()).unwrap_or("");
            let n = exits.len();
            let question_text = format!("{n} claims ended without progress inside {}m; last: {last}", window_secs / 60);
            let mins = window_secs / 60;
            let missing = no_verdict.as_ref().map(|n| format!("{}\n\n", n.line())).unwrap_or_default();
            let body = format!(
                "bead: {bead}\n\n## Question\n{bead} had {n} claims end without progress inside {mins}m. Each claim ended without a Submit and nothing it did moved the branch:\n{evidence}The last dwarf's final word: {last}\n\n{missing}The lifecycle has stopped re-calling it. Which input should change so it can progress, or should the bead be split or dropped?\n\n## Default\n{BREAKER_DEFAULT}\n\n## Class basis\nOnly the operator can change an input the dwarf was blocked on, or split or drop the bead; the lifecycle will not re-call it until then.\n"
            );
            let ask = question(
                bead,
                &format!("NO-PROGRESS BREAKER: {bead} had {n} claims end without progress inside {mins}m"),
                &body,
            );
            once(&mut steps, ctx, "fallback-question", ask);
            steps.push(Step::Store {
                argv: ["hold", bead, "ask", &question_text, ACTOR].map(String::from).to_vec(),
                wrap: Some(format!("the breaker question WAS delivered (do not ask again), but the ask hold on {bead} was not applied: ")),
            });
        }
        Action::LiftWait { .. } => {}
        Action::RaiseAsk => steps.push(note(
            "concierge",
            &format!("HOLD SWEEP: {bead} is held on an ask that was never delivered"),
            &format!(
                "bead: {bead}\nheld for {}\nquestion: {reason}\n\nThe bead is held on an ask, but no open ask names it as its work bead, so nobody has been asked. Deliver it (mail send operator --from concierge --kind question --bead {bead} --subject \"<the question>\" --default \"<what to do by default>\" --class <class>, body on stdin) or withdraw it (spira-lc withdraw-ask {bead}). The sweep does not lift an ask.\n",
                age_h(hold.since, now)
            ),
        )),
        Action::ResurfaceAsk { delivered_at, mailbox } => {
            let (subject, waited) = match delivered_at {
                Some(at) => {
                    let hours = now.saturating_sub(*at) / 3600;
                    (format!("HOLD SWEEP: {bead} has waited {hours}h for an answer"), format!("The question was delivered {hours}h ago and the bead is still held on it."))
                }
                None => (format!("HOLD SWEEP: {bead} is held on an ask with no recorded open time"), format!("The open ask on {bead} has no recorded open time, so how long it has waited is unknown.")),
            };
            steps.push(note(mailbox, &subject, &format!("bead: {bead}\nquestion: {reason}\n\n{waited} This is the one reminder; the sweep does not lift an ask.\n")));
        }
        Action::DiagnosePoison { no_verdict } => {
            let missing = no_verdict.as_ref().map(|n| format!("{}\n\n", n.line())).unwrap_or_default();
            let diag = ctx.diag.cloned().unwrap_or_default();
            let history = history_tail(&diag.history);
            let show = diag.row_lines(bead);
            steps.push(note(
                "concierge",
                &format!("HOLD SWEEP: {bead} poisoned for {} with no new tip — diagnose", age_h(hold.since, now)),
                &format!(
                    "{missing}bead: {bead}\npoisoned by {}\nreason: {reason}\n\nlast {} lifecycle events:\n{history}\ncurrent row:\n{show}\nUnpoison it (spira-lc unhold {bead} poison) or drop it. The sweep never lifts a poison.\n",
                    hold.actor.as_deref().unwrap_or("unknown"),
                    super::history::HISTORY_TAIL_LEN,
                ),
            ));
        }
        Action::FileMatch => steps.push(file_match(bead)),
        Action::ReportUnmatched => {
            let diag = ctx
                .diag
                .ok_or_else(|| format!("spira-lc list --ids {bead}: not read"))?;
            let tip = diag.tip(bead)?;
            // A pass that could not check has asked already.
            if diag.match_verdict(bead)?.as_deref() != Some(&format!("cannot-check {tip}")) {
                steps.push(note(
                    "concierge",
                    &format!("HOLD SWEEP: {bead} has no issue-match verdict by its deadline"),
                    &format!(
                        "bead: {bead}\ntip: {tip}\nsubmitted {} ago\n\nNo issue-match pass has recorded a verdict on this tip, so it is held and is not landed. Its pass is the item titled \"Issue match: {bead} at {}\"; see why that one has not finished. To file another: `spira-lc work {bead} issue-match file --again --actor concierge`. The sweep does not lift the hold: only a verdict does.\n",
                        age_h(hold.since, now),
                        tip.get(..10).unwrap_or(&tip),
                    ),
                ));
                steps.push(file_match(bead));
            }
        }
        Action::Execute { subject, answer } => execute(&mut steps, hold, subject, answer, ctx)?,
        Action::RemindManual => {
            let placer = hold.actor.as_deref().filter(|_| ctx.placer_has_mailbox).unwrap_or("concierge");
            steps.push(note(
                placer,
                &format!("HOLD SWEEP: manual hold on {bead} is {} old", age_h(hold.since, now)),
                &format!(
                    "bead: {bead}\nplaced by {}\nreason: {reason}\n\nCheck whether that condition still holds; if it does not, lift it (spira-lc unhold {bead} manual <actor> --reason <why>).\n",
                    hold.actor.as_deref().unwrap_or("unknown")
                ),
            ));
        }
    }
    if closes {
        steps.push(Step::Close);
    }
    Ok(steps)
}

fn execute(
    steps: &mut Vec<Step>,
    hold: &Hold,
    subject: &Subject,
    answer: &Answer,
    ctx: &Ctx,
) -> Result<(), String> {
    let bead = hold.bead.as_str();
    let (trigger, id) = trigger(hold, subject);
    let repo = ctx
        .diag
        .ok_or_else(|| format!("spira-lc list --ids {bead}: not read"))?
        .repo(bead)?;
    let account = format!(
        "{}\n\nDiagnosis:\n{}\n\nEvidence:\n{}\n",
        answer.detail, answer.diagnosis, answer.evidence
    );
    let note_text = format!(
        "hold diagnosis ({trigger}, {id}): {} — {}",
        answer.kind.word(),
        first_line(&answer.detail)
    );
    once(
        steps,
        ctx,
        "note",
        Step::Store {
            argv: ["work", "-", "note-on", bead, &note_text, "--actor", ACTOR]
                .map(String::from)
                .to_vec(),
            wrap: None,
        },
    );
    let said = first_line(&answer.detail);
    let held = format!("item: {bead}\nheld by its {trigger}\n\n{account}");
    let request = |steps: &mut Vec<Step>,
                   (persona, repo): (&str, &str),
                   stated: &[&str],
                   title: &str,
                   body: &str| {
        once(
            steps,
            ctx,
            "filing",
            Step::Store {
                argv: ["work", "-", "file", title, "--for", persona, "--repo", repo]
                    .into_iter()
                    .chain(stated.iter().copied())
                    .chain(["--body-file", "-", "--stdin", body, "--actor", ACTOR])
                .map(String::from)
                .collect(),
                wrap: None,
            },
        );
    };
    match answer.kind {
        VerdictKind::Split => request(
            steps,
            ("groomer", &repo),
            &[],
            &format!("split {bead}: {said}"),
            &held,
        ),
        VerdictKind::Rewrite => {
            let issue = ctx
                .diag
                .ok_or_else(|| format!("spira-lc content list --id {bead}: not read"))?
                .github_ref(bead)?;
            let stated = match issue.as_deref() {
                Some(r) => vec!["--issue", r],
                None => vec!["--no-issue"],
            };
            request(
                steps,
                ("skuld", &repo),
                &stated,
                &format!("rewrite {bead}: {said}"),
                &held,
            )
        }
        // The item's GitHub issue is not the harness's defect.
        VerdictKind::Harness => request(
            steps,
            ("skuld", ctx.home_repo),
            &["--no-issue"],
            &format!("{bead} held by its {trigger}: harness defect — {said}"),
            &format!("item: {bead}\n\ndefect: {account}"),
        ),
        VerdictKind::MissingInput => {
            let body = format!(
                "bead: {bead}\n\n## Question\n{}\n\nAn agent read the item's failed claims and its history and found an input missing. Diagnosis: {}\n\nEvidence: {}\n\nThe item is held until this is answered.\n\n## Default\n{}\n\n## What was read\nlaw-a-retry-must-change-an-input stops the claims until an input changes. It does not supply the input, and the diagnosis above found it in neither the item nor its history.\n\n## Class basis\nOnly the operator can supply the input the item was blocked on; the lifecycle will not re-call it until then.\n",
                answer.detail, answer.diagnosis, answer.evidence, answer.default
            );
            let mail = Step::Mail(Mail {
                mailbox: "operator".into(),
                subject: format!("An input a held item needs: {}", first_line(&answer.detail)),
                kind: "question".into(),
                default: Some(answer.default.clone()),
                class: Some("design".into()),
                bead: Some(bead.into()),
                body,
            });
            once(steps, ctx, "question", mail);
            steps.push(Step::Store {
                argv: ["hold", bead, "ask", &answer.detail, ACTOR].map(String::from).to_vec(),
                wrap: Some(format!("the diagnosis question WAS delivered, but the ask hold on {bead} was not applied (the retry places only the hold): ")),
            });
        }
    }
    Ok(())
}
