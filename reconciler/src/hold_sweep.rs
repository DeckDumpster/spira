// The hold sweep's IO seam: reads held beads and open asks from the lifecycle store, and takes each step through `spira-lc` and `mail`. The rule that picks
// the step is reconciler_engine::holds; nothing here decides.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::Mail;
use reconciler_engine::holds::{
    Action, AskMail, Diagnosis, Env, Exit, Hold, Kind, NoVerdict, Subject,
};
use serde_json::Value;
use spira_config::hold_diagnosis::{self as diagnosis, Answer, Case};
pub use spira_store::history::{claims_of, history_lines, NO_PROGRESS_ACTOR};
use spira_store::history::{epoch, field, text};

/// Where a delivered ask's reminder goes: `mail send` files an operator ask and delivers it in one act.
const ASK_MAILBOX: &str = "operator";
const HISTORY_TAIL: usize = 8;
const BREAKER_DEFAULT: &str = "drop or split the bead; it cannot progress with unchanged inputs";

/// A bead the sweep files: the diagnosing session's call, an incident, or a request to a persona.
pub enum FilingKind<'a> {
    Diagnosis { labels: &'a str, reference: &'a str },
    Incident { reference: &'a str },
    Request { persona: &'a str },
}

pub struct Filing<'a> {
    pub kind: FilingKind<'a>,
    pub title: &'a str,
    pub body: &'a str,
    pub repo: &'a str,
}

pub struct Live<'a> {
    pub lc: &'a dyn Fn(&[&str]) -> Result<String, String>,
    pub send: &'a dyn Fn(&Mail) -> Result<(), String>,
    /// Files a bead and answers its id.
    pub file: &'a dyn Fn(&Filing) -> Result<String, String>,
    /// Asks to be woken at an epoch second.
    pub arm: &'a dyn Fn(u64),
    pub mail_root: PathBuf,
    pub run: PathBuf,
    pub actor: String,
    pub now: u64,
    pub deadline_secs: u64,
    pub fallback: bool,
    /// The labels that call the diagnosing persona to a bead.
    pub call_labels: String,
}

pub fn bead_ids(list_json: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(list_json.trim())
        .map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    let rows = v.as_array().ok_or("spira-lc list: not a JSON array")?;
    Ok(rows.iter().filter_map(|r| text(r, "bead_id")).collect())
}

fn same_kind(s: &str, k: Kind) -> bool {
    s.eq_ignore_ascii_case(k.as_str())
}

/// What the event log says about the live hold of `kind`: when and by whom it was placed, and
/// its reason text. A hold lifted since (or never recorded) is `None`.
pub fn live_hold_from_history(history_json: &str, kind: Kind) -> Result<Option<Hold>, String> {
    let v: Value = serde_json::from_str(history_json.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    let events = v.as_array().ok_or("spira-lc history: not a JSON array")?;
    let mut live: Option<Hold> = None;
    for e in events {
        if text(e, "applied").is_some_and(|a| a == "0" || a == "false") {
            continue;
        }
        let evidence = match field(e, "evidence") {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
            Some(other) => other.clone(),
            None => Value::Null,
        };
        let name = text(e, "event").unwrap_or_default();
        let body = evidence.get(&name).cloned().unwrap_or(Value::Null);
        let hit = text(&body, "kind").is_some_and(|k| same_kind(&k, kind));
        match name.as_str() {
            "Hold" if hit => {
                live = Some(Hold {
                    bead: text(e, "lc_key").unwrap_or_default(),
                    kind,
                    since: epoch(e, "at"),
                    detail: text(&body, "detail"),
                    actor: text(e, "actor"),
                });
            }
            "Unhold" if hit => live = None,
            "Reply" | "AskWithdrawn" if kind == Kind::Ask => live = None,
            _ => {}
        }
    }
    Ok(live)
}

/// The claims on a bead that ended in a no-progress snooze since its last Submit or answer,
/// oldest first. A session the machinery could not judge leaves no snooze, so it is not here.
/// Empty while an ask on the bead is live.
pub fn exits_from_history(history_json: &str) -> Result<Vec<Exit>, String> {
    let v: Value = serde_json::from_str(history_json.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    let events = v.as_array().ok_or("spira-lc history: not a JSON array")?;
    let (mut exits, mut ask_live) = (Vec::new(), false);
    for e in events {
        if text(e, "applied").is_some_and(|a| a == "0" || a == "false") {
            continue;
        }
        let evidence = match field(e, "evidence") {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
            Some(other) => other.clone(),
            None => Value::Null,
        };
        let name = text(e, "event").unwrap_or_default();
        let body = evidence.get(&name).cloned().unwrap_or(Value::Null);
        let kind = text(&body, "kind").unwrap_or_default();
        match name.as_str() {
            "Submit" => exits.clear(),
            "Reply" | "AskWithdrawn" => {
                exits.clear();
                ask_live = false;
            }
            "Hold" if same_kind(&kind, Kind::Ask) => ask_live = true,
            "Unhold" if same_kind(&kind, Kind::Ask) => ask_live = false,
            "Hold"
                if same_kind(&kind, Kind::Wait)
                    && text(e, "actor").is_some_and(|a| a == NO_PROGRESS_ACTOR) =>
            {
                let detail = text(&body, "detail").unwrap_or_default();
                if spira_store::lc_state::snooze_until(&detail).is_some()
                    && !spira_store::lc_state::is_checkpoint(&detail)
                {
                    exits.push(Exit {
                        ended_at: epoch(e, "at").unwrap_or(0),
                        note: detail,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(if ask_live { Vec::new() } else { exits })
}

/// True when the last applied event left the bead in a terminal state: the machine refuses
/// every Unhold there, so a hold it still lists is not the sweep's to lift.
pub fn ends_terminal(history_json: &str) -> Result<bool, String> {
    let v: Value = serde_json::from_str(history_json.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    let events = v.as_array().ok_or("spira-lc history: not a JSON array")?;
    let last = events
        .iter()
        .rev()
        .find(|e| !text(e, "applied").is_some_and(|a| a == "0" || a == "false"));
    Ok(last
        .and_then(|e| text(e, "to_state"))
        .is_some_and(|s| TERMINAL_STATES.iter().any(|t| s.eq_ignore_ascii_case(t))))
}

const TERMINAL_STATES: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

/// The newest open ask per work bead, from `spira-lc list-asks`; a dated ask is newer than an
/// undated one. An unreadable list is `Err`:
/// "cannot tell", never "no asks".
pub fn open_asks(list_asks_json: &str) -> Result<BTreeMap<String, AskMail>, String> {
    let mut out: BTreeMap<String, AskMail> = BTreeMap::new();
    for ask in spira_store::asks::parse(list_asks_json)? {
        if ask.work_bead.is_empty() {
            continue;
        }
        let at = ask.opened_at.and_then(|t| u64::try_from(t).ok());
        if out.get(&ask.work_bead).is_none_or(|m| at > m.delivered_at) {
            out.insert(
                ask.work_bead,
                AskMail {
                    delivered_at: at,
                    mailbox: ASK_MAILBOX.to_string(),
                },
            );
        }
    }
    Ok(out)
}

fn lift_wait_result(
    unhold: Result<String, String>,
    until: impl std::fmt::Display,
) -> Result<(), String> {
    match unhold {
        Ok(_) => Ok(()),
        Err(e) if e.contains("Terminal") => Ok(()),
        Err(e) => Err(format!("{e} (snooze expired at {until})")),
    }
}

fn history_tail(history_json: &str) -> String {
    let Ok(Value::Array(events)) = serde_json::from_str::<Value>(history_json.trim()) else {
        return "(history unreadable)\n".into();
    };
    let start = events.len().saturating_sub(HISTORY_TAIL);
    let mut out = String::new();
    for e in &events[start..] {
        out.push_str(&format!(
            "  #{} {} {}->{} applied={} actor={} refusal={}\n",
            text(e, "seq").unwrap_or_default(),
            text(e, "event").unwrap_or_default(),
            text(e, "from_state").unwrap_or_default(),
            text(e, "to_state").unwrap_or_default(),
            text(e, "applied").unwrap_or_default(),
            text(e, "actor").unwrap_or_default(),
            text(e, "refusal").unwrap_or_else(|| "-".into()),
        ));
    }
    out
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

impl Live<'_> {
    fn trigger(&self, hold: &Hold, subject: &Subject) -> (&'static str, String) {
        match subject {
            Subject::Breaker { exits, .. } => (
                "breaker",
                exits.last().map(|x| x.ended_at).unwrap_or(0).to_string(),
            ),
            Subject::Poison => ("poison", hold.since.unwrap_or(0).to_string()),
        }
    }

    fn repo_of(&self, bead: &str) -> Result<String, String> {
        let row: Value = serde_json::from_str(self.lc(&["show", bead])?.trim())
            .map_err(|e| format!("spira-lc show {bead}: not JSON: {e}"))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        text(&row, "repo")
            .filter(|r| !r.is_empty())
            .ok_or_else(|| format!("spira-lc show {bead}: the row names no repo"))
    }

    fn start(
        &self,
        hold: &Hold,
        subject: &Subject,
        path: &Path,
        id: &str,
        trigger: &str,
    ) -> Result<String, String> {
        let history = self.lc(&["history", &hold.bead, "--machine", "bead"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        let repo = self.repo_of(&hold.bead)?;
        let deadline = self.now + self.deadline_secs;
        let case = Case {
            kind: diagnosis::CASE_KIND.into(),
            bead: hold.bead.clone(),
            repo: repo.clone(),
            trigger: trigger.into(),
            id: id.into(),
            started: self.now,
            deadline,
            reason: hold.detail.clone().unwrap_or_default(),
            transcript: self
                .run
                .join(format!("{}.log", hold.bead))
                .display()
                .to_string(),
            claims: claims_of(&history, matches!(subject, Subject::Breaker { .. }))?,
            history: history_lines(&history),
            session: String::new(),
            done: Vec::new(),
        };
        diagnosis::write_case(path, &case)?;
        let title = format!("diagnose {} held by its {trigger}", hold.bead);
        let body = format!(
            "{} is held ({trigger}). Read its failed claims' notes and transcripts and its lifecycle history, and say which of four things is true: the item must be split, an input is missing, the harness has a defect, or the item is wrongly written.\n\nspec: {}\nKind: {}\nDeadline: unix {deadline}; an answer after it is not read.\nRead the case with `work mender hold read <spec>`. Answer once with `work mender hold verdict <spec> split|missing-input|harness|rewrite --detail <the split | the question | the defect | what the item gets wrong> [--default <what happens if nobody answers; missing-input only>] --evidence <what you relied on>`, the diagnosis on stdin.\n",
            hold.bead,
            path.display(),
            diagnosis::CASE_KIND
        );
        let reference = format!("hold-diagnosis:{}:{trigger}:{id}", hold.bead);
        let session = (self.file)(&Filing {
            kind: FilingKind::Diagnosis {
                labels: &self.call_labels,
                reference: &reference,
            },
            title: &title,
            body: &body,
            repo: &repo,
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(path);
        })?;
        diagnosis::write_case(
            path,
            &Case {
                session: session.clone(),
                ..case
            },
        )?;
        (self.arm)(deadline + 1);
        Ok(session)
    }

    fn diagnose(&self, hold: &Hold, subject: &Subject) -> Diagnosis {
        let (trigger, id) = self.trigger(hold, subject);
        let path = diagnosis::case_path(&self.run, &hold.bead, trigger, &id);
        if !path.exists() {
            return match self.start(hold, subject, &path, &id, trigger) {
                Ok(session) => Diagnosis::Started(session),
                Err(e) => Diagnosis::Missing(NoVerdict {
                    reason: format!("the diagnosing session could not be started: {e}"),
                    session: None,
                }),
            };
        }
        let case = match diagnosis::read_case(&path) {
            Ok(c) => c,
            Err(e) => {
                return Diagnosis::Missing(NoVerdict {
                    reason: format!("the case could not be read: {e}"),
                    session: None,
                })
            }
        };
        let session = Some(case.session.clone()).filter(|s| !s.is_empty());
        match diagnosis::read_answer(&path) {
            Ok(Some(answer)) => Diagnosis::Answered(answer),
            Err(e) => Diagnosis::Missing(NoVerdict {
                reason: format!("the verdict could not be read: {e}"),
                session,
            }),
            Ok(None) if self.now > case.deadline => Diagnosis::Missing(NoVerdict {
                reason: format!(
                    "no verdict by the deadline ({}s after the session was called)",
                    self.deadline_secs
                ),
                session,
            }),
            Ok(None) => {
                (self.arm)(case.deadline + 1);
                Diagnosis::Pending
            }
        }
    }

    fn execute(&self, hold: &Hold, subject: &Subject, answer: &Answer) -> Result<(), String> {
        let bead = hold.bead.as_str();
        let (trigger, id) = self.trigger(hold, subject);
        let case = diagnosis::case_path(&self.run, bead, trigger, &id);
        let repo = self.repo_of(bead)?;
        let account = format!(
            "{}\n\nDiagnosis:\n{}\n\nEvidence:\n{}\n",
            answer.detail, answer.diagnosis, answer.evidence
        );
        let note = format!(
            "hold diagnosis ({trigger}, {id}): {} — {}",
            answer.kind.word(),
            first_line(&answer.detail)
        );
        diagnosis::once(&case, "note", || {
            self.lc(&["work", "-", "note-on", bead, &note, "--actor", &self.actor])
                .map(drop)
        })?;
        let reference = format!("hold-diagnosis:{bead}:{trigger}:{id}");
        let request = |persona: &str, verb: &str| {
            let title = format!("{verb} {bead}: {}", first_line(&answer.detail));
            let body = format!("item: {bead}\nheld by its {trigger}\n\n{account}");
            diagnosis::once(&case, "filing", || {
                (self.file)(&Filing {
                    kind: FilingKind::Request { persona },
                    title: &title,
                    body: &body,
                    repo: &repo,
                })
                .map(drop)
            })
        };
        match answer.kind {
            diagnosis::Kind::Split => request("groomer", "split"),
            diagnosis::Kind::Rewrite => request("skuld", "rewrite"),
            diagnosis::Kind::Harness => {
                let title = format!(
                    "{bead} held by its {trigger}: harness defect — {}",
                    first_line(&answer.detail)
                );
                let body = format!("item: {bead}\n\ndefect: {account}");
                diagnosis::once(&case, "filing", || {
                    (self.file)(&Filing {
                        kind: FilingKind::Incident {
                            reference: &reference,
                        },
                        title: &title,
                        body: &body,
                        repo: &repo,
                    })
                    .map(drop)
                })
            }
            diagnosis::Kind::MissingInput => {
                let body = format!(
                    "bead: {bead}\n\n## Question\n{}\n\nAn agent read the item's failed claims and its history and found an input missing. Diagnosis: {}\n\nEvidence: {}\n\nThe item is held until this is answered.\n\n## Default\n{}\n\n## What was read\nlaw-a-retry-must-change-an-input stops the claims until an input changes. It does not supply the input, and the diagnosis above found it in neither the item nor its history.\n\n## Class basis\nOnly the operator can supply the input the item was blocked on; the lifecycle will not re-call it until then.\n",
                    answer.detail, answer.diagnosis, answer.evidence, answer.default
                );
                let question = Mail {
                    mailbox: "operator".into(),
                    subject: format!("An input a held item needs: {}", first_line(&answer.detail)),
                    kind: "question".into(),
                    default: Some(answer.default.clone()),
                    class: Some("design".into()),
                    bead: Some(bead.into()),
                    body,
                };
                diagnosis::once(&case, "question", || (self.send)(&question))?;
                self.lc(&["hold", bead, "ask", &answer.detail, &self.actor]).map(drop).map_err(|e| format!("the diagnosis question WAS delivered, but the ask hold on {bead} was not applied (the retry places only the hold): {e}"))
            }
        }
    }

    fn lc(&self, args: &[&str]) -> Result<String, String> {
        (self.lc)(args)
    }

    fn send(&self, mailbox: &str, subject: &str, body: &str) -> Result<(), String> {
        (self.send)(&Mail {
            mailbox: mailbox.into(),
            subject: subject.into(),
            kind: "note".into(),
            default: None,
            class: None,
            bead: None,
            body: format!("## Note\n{body}"),
        })
    }

    fn send_question(&self, bead: &str, subject: &str, body: &str) -> Result<(), String> {
        (self.send)(&Mail {
            mailbox: "concierge".into(),
            subject: subject.into(),
            kind: "question".into(),
            default: Some(BREAKER_DEFAULT.into()),
            class: None,
            bead: Some(bead.into()),
            body: body.into(),
        })
    }

    fn mailbox_exists(&self, mailbox: &str) -> bool {
        self.mail_root.join(mailbox).join("new").is_dir()
    }
}

impl Live<'_> {
    /// Every live hold of `kind` on a bead that has not ended.
    pub fn holds_of(&self, kind: Kind) -> Result<Vec<Hold>, String> {
        let mut out = Vec::new();
        for id in bead_ids(&self.lc(&["list", "--hold", kind.as_str(), "--live"])?)? {
            let history = self.lc(&["history", &id, "--machine", "bead"])?;
            if ends_terminal(&history)? {
                continue;
            }
            let placed = live_hold_from_history(&history, kind)?;
            out.push(
                placed
                    .map(|h| Hold {
                        bead: id.clone(),
                        ..h
                    })
                    .unwrap_or(Hold {
                        bead: id,
                        kind,
                        since: None,
                        detail: None,
                        actor: None,
                    }),
            );
        }
        Ok(out)
    }
}

impl Env for Live<'_> {
    fn holds(&mut self) -> Result<Vec<Hold>, String> {
        let mut out = Vec::new();
        for kind in Kind::ALL {
            out.extend(self.holds_of(kind)?);
        }
        Ok(out)
    }

    fn asks(&mut self) -> Result<BTreeMap<String, AskMail>, String> {
        open_asks(&self.lc(&["list-asks", "--state", "OPEN"])?)
    }

    fn exits(&mut self, bead: &str) -> Result<Vec<Exit>, String> {
        exits_from_history(&self.lc(&["history", bead, "--machine", "bead"])?)
    }

    fn diagnosis(&mut self, hold: &Hold, subject: &Subject) -> Diagnosis {
        self.diagnose(hold, subject)
    }

    fn fallback_allowed(&self) -> bool {
        self.fallback
    }

    fn act(&mut self, hold: &Hold, action: &Action) -> Result<(), String> {
        let done = self.act_on(hold, action);
        if done.is_ok() {
            let subject = match action {
                Action::TripBreaker {
                    exits, window_secs, ..
                } => Some(Subject::Breaker {
                    exits: exits.clone(),
                    window_secs: *window_secs,
                }),
                Action::DiagnosePoison { .. } => Some(Subject::Poison),
                Action::Execute { subject, .. } => Some(subject.clone()),
                _ => None,
            };
            if let Some(subject) = subject {
                let (trigger, id) = self.trigger(hold, &subject);
                diagnosis::remove(&diagnosis::case_path(&self.run, &hold.bead, trigger, &id));
            }
        }
        done
    }
}

impl Live<'_> {
    fn act_on(&mut self, hold: &Hold, action: &Action) -> Result<(), String> {
        let bead = hold.bead.as_str();
        let reason = hold.detail.as_deref().unwrap_or("(no reason recorded)");
        let age_h = |t: Option<u64>, now: u64| {
            t.map(|s| format!("{}h", now.saturating_sub(s) / 3600))
                .unwrap_or_else(|| "unknown".into())
        };
        let now = self.now;
        match action {
            Action::TripBreaker { exits, window_secs, no_verdict } => {
                let evidence: String = exits
                    .iter()
                    .map(|x| format!("  epoch {} no-progress (unjudged-no-progress): {}\n", x.ended_at, x.note))
                    .collect();
                let last = exits.last().map(|x| x.note.as_str()).unwrap_or("");
                let n = exits.len();
                let question = format!("{n} claims ended without progress inside {}m; last: {last}", window_secs / 60);
                let mins = window_secs / 60;
                let missing = no_verdict.as_ref().map(|n| format!("{}\n\n", n.line())).unwrap_or_default();
                let body = format!(
                    "bead: {bead}\n\n## Question\n{bead} had {n} claims end without progress inside {mins}m. Each claim ended without a Submit and nothing it did moved the branch:\n{evidence}The last dwarf's final word: {last}\n\n{missing}The lifecycle has stopped re-calling it. Which input should change so it can progress, or should the bead be split or dropped?\n\n## Default\n{BREAKER_DEFAULT}\n\n## Class basis\nOnly the operator can change an input the dwarf was blocked on, or split or drop the bead; the lifecycle will not re-call it until then.\n"
                );
                let subject = Subject::Breaker { exits: exits.clone(), window_secs: *window_secs };
                let (trigger, id) = self.trigger(hold, &subject);
                let case = diagnosis::case_path(&self.run, bead, trigger, &id);
                let ask = || self.send_question(bead, &format!("NO-PROGRESS BREAKER: {bead} had {n} claims end without progress inside {mins}m"), &body);
                if case.exists() {
                    diagnosis::once(&case, "fallback-question", ask)?;
                } else {
                    ask()?;
                }
                self.lc(&["hold", bead, "ask", &question, &self.actor])
                    .map(drop)
                    .map_err(|e| format!("the breaker question WAS delivered (do not ask again), but the ask hold on {bead} was not applied: {e}"))
            }
            Action::LiftWait { until } => lift_wait_result(self.lc(&["unhold", bead, "wait", &self.actor]), *until),
            Action::RaiseAsk => self.send(
                "concierge",
                &format!("HOLD SWEEP: {bead} is held on an ask that was never delivered"),
                &format!(
                    "bead: {bead}\nheld for {}\nquestion: {reason}\n\nThe bead is held on an ask, but no open ask names it as its work bead, so nobody has been asked. Deliver it (mail send operator --from concierge --kind question --bead {bead} --subject \"<the question>\" --default \"<what to do by default>\" --class <class>, body on stdin) or withdraw it (spira-lc withdraw-ask {bead}). The sweep does not lift an ask.\n",
                    age_h(hold.since, now)
                ),
            ),
            Action::ResurfaceAsk { delivered_at, mailbox } => {
                let (subject, waited) = match delivered_at {
                    Some(at) => {
                        let hours = now.saturating_sub(*at) / 3600;
                        (format!("HOLD SWEEP: {bead} has waited {hours}h for an answer"), format!("The question was delivered {hours}h ago and the bead is still held on it."))
                    }
                    None => (format!("HOLD SWEEP: {bead} is held on an ask with no recorded open time"), format!("The open ask on {bead} has no recorded open time, so how long it has waited is unknown.")),
                };
                self.send(mailbox, &subject, &format!("bead: {bead}\nquestion: {reason}\n\n{waited} This is the one reminder; the sweep does not lift an ask.\n"))
            }
            Action::DiagnosePoison { no_verdict } => {
                let missing = no_verdict.as_ref().map(|n| format!("{}\n\n", n.line())).unwrap_or_default();
                let history = self.lc(&["history", bead, "--machine", "bead"]).map(|h| history_tail(&h)).unwrap_or_else(|e| format!("(history unreadable: {e})\n"));
                let show = self.lc(&["show", bead]).unwrap_or_else(|e| format!("(show unreadable: {e})")).lines().map(|l| format!("row: {l}\n")).collect::<String>();
                self.send(
                    "concierge",
                    &format!("HOLD SWEEP: {bead} poisoned for {} with no new tip — diagnose", age_h(hold.since, now)),
                    &format!(
                        "{missing}bead: {bead}\npoisoned by {}\nreason: {reason}\n\nlast {HISTORY_TAIL} lifecycle events:\n{history}\ncurrent row:\n{show}\nUnpoison it (spira-lc unhold {bead} poison) or drop it. The sweep never lifts a poison.\n",
                        hold.actor.as_deref().unwrap_or("unknown")
                    ),
                )
            }
            Action::Execute { subject, answer } => self.execute(hold, subject, answer),
            Action::NoVerdictFault { .. } => Ok(()),
            Action::RemindManual => {
                let placer = hold.actor.as_deref().filter(|a| self.mailbox_exists(a)).unwrap_or("concierge");
                self.send(
                    placer,
                    &format!("HOLD SWEEP: manual hold on {bead} is {} old", age_h(hold.since, now)),
                    &format!(
                        "bead: {bead}\nplaced by {}\nreason: {reason}\n\nCheck whether that condition still holds; if it does not, lift it (spira-lc unhold {bead} manual <actor> --reason <why>).\n",
                        hold.actor.as_deref().unwrap_or("unknown")
                    ),
                )
            }
        }
    }
}

