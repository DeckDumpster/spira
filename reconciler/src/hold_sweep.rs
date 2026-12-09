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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const HISTORY: &str = r#"[
      {"seq":1,"event":"Claim","applied":1,"actor":"dwarf","at":100,"evidence":{"Claim":{}}},
      {"seq":2,"event":"Hold","applied":1,"actor":"sentinel","at":200,"evidence":{"Hold":{"kind":"Poison","cause":"attempts-exhausted","detail":"3 attempts"}}},
      {"seq":3,"event":"Hold","applied":0,"actor":"x","at":250,"evidence":{"Hold":{"kind":"Operator","cause":"manual-hold"}}},
      {"seq":4,"event":"Hold","applied":1,"actor":"concierge","at":300,"evidence":"{\"Hold\":{\"kind\":\"Operator\",\"cause\":\"manual-hold\",\"detail\":\"until publishing resumes\"}}"}
    ]"#;

    #[test_id(tmwy005)]
    #[test]
    fn the_live_hold_is_read_from_its_own_event() {
        let p = live_hold_from_history(HISTORY, Kind::Poison)
            .unwrap()
            .unwrap();
        assert_eq!(
            (p.since, p.actor.as_deref(), p.detail.as_deref()),
            (Some(200), Some("sentinel"), Some("3 attempts"))
        );
        let m = live_hold_from_history(HISTORY, Kind::Operator)
            .unwrap()
            .unwrap();
        assert_eq!(
            (m.since, m.actor.as_deref(), m.detail.as_deref()),
            (
                Some(300),
                Some("concierge"),
                Some("until publishing resumes")
            )
        );
    }

    #[test_id(tocnorx)]
    #[test]
    fn a_refused_hold_event_is_not_a_hold_and_a_kind_never_placed_is_none() {
        assert_eq!(live_hold_from_history(HISTORY, Kind::Wait).unwrap(), None);
        assert_eq!(live_hold_from_history(HISTORY, Kind::Ask).unwrap(), None);
    }

    #[test_id(tix1ctp)]
    #[test]
    fn a_dropped_bead_still_holding_wait_is_terminal_and_a_live_one_is_not() {
        let dropped = r#"[
          {"seq":1,"event":"Hold","applied":1,"to_state":"READY","evidence":{"Hold":{"kind":"Wait"}}},
          {"seq":2,"event":"Drop","applied":1,"to_state":"DROPPED","evidence":{}},
          {"seq":3,"event":"Unhold","applied":0,"to_state":"DROPPED","refusal":"Terminal","evidence":{}}
        ]"#;
        assert!(ends_terminal(dropped).unwrap());
        assert!(!ends_terminal(HISTORY).unwrap());
        assert!(!ends_terminal(
            r#"[{"seq":1,"event":"Hold","applied":1,"to_state":"READY","evidence":{}}]"#
        )
        .unwrap());
    }

    #[test_id(tgui1z3)]
    #[test]
    fn an_unhold_or_a_reply_ends_the_hold() {
        let h = r#"[
          {"seq":1,"event":"Hold","applied":1,"actor":"a","at":1,"evidence":{"Hold":{"kind":"Poison"}}},
          {"seq":2,"event":"Unhold","applied":1,"actor":"a","at":2,"evidence":{"Unhold":{"kind":"Poison"}}},
          {"seq":3,"event":"Hold","applied":1,"actor":"a","at":3,"evidence":{"Hold":{"kind":"Ask","detail":"q"}}},
          {"seq":4,"event":"Reply","applied":1,"actor":"a","at":4,"evidence":{"Reply":{"message_id":"m"}}}
        ]"#;
        assert_eq!(live_hold_from_history(h, Kind::Poison).unwrap(), None);
        assert_eq!(live_hold_from_history(h, Kind::Ask).unwrap(), None);
    }

    #[test_id(tqwz7h1)]
    #[test]
    fn a_wait_on_a_finished_bead_is_not_a_failure_to_lift() {
        let refused =
            Err("spira-lc unhold sp-a wait reconciler: exit 3: refused: Terminal".to_string());
        assert_eq!(lift_wait_result(refused, 5), Ok(()));
        assert_eq!(lift_wait_result(Ok(String::new()), 5), Ok(()));
        let other = lift_wait_result(Err("refused: StaleVersion".to_string()), 5).unwrap_err();
        assert!(other.contains("StaleVersion") && other.contains("snooze expired at 5"));
    }

    #[test_id(tkglkt6)]
    #[test]
    fn unparseable_history_is_an_error_not_no_hold() {
        assert!(live_hold_from_history("garbage", Kind::Poison).is_err());
        assert!(bead_ids("{}").is_err());
        assert_eq!(
            bead_ids(r#"[{"bead_id":"sp-1"},{"bead_id":"sp-2"}]"#).unwrap(),
            vec!["sp-1", "sp-2"]
        );
    }

    const OPEN_ASKS: &str = r#"[
      {"ask_id":"sp-ask-old","opened_at":"100","title":"q","class":"design","work_bead":"sp-a"},
      {"ask_id":"sp-ask-new","opened_at":"300","title":"q","class":"design","work_bead":"sp-a"},
      {"ask_id":"sp-ask-free","opened_at":"50","title":"q","class":"design","work_bead":""}
    ]"#;

    #[test_id(toemfhu)]
    #[test]
    fn an_open_ask_is_asked_from_its_newest_row_and_one_with_no_work_bead_names_nothing() {
        let asks = open_asks(OPEN_ASKS).unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(
            asks["sp-a"],
            AskMail {
                delivered_at: Some(300),
                mailbox: "operator".into()
            }
        );
    }

    #[test_id(t2m1g54)]
    #[test]
    fn a_dated_ask_is_kept_over_an_undated_one_for_the_same_bead_in_either_order() {
        let dated = r#"{"ask_id":"d","opened_at":"300","work_bead":"sp-a"}"#;
        let undated = r#"{"ask_id":"u","work_bead":"sp-a"}"#;
        for rows in [[dated, undated], [undated, dated]] {
            assert_eq!(
                open_asks(&format!("[{}]", rows.join(","))).unwrap()["sp-a"].delivered_at,
                Some(300),
                "{rows:?}"
            );
        }
    }

    #[test_id(tuj5wwe)]
    #[test]
    fn an_unreadable_ask_list_is_cannot_tell_and_an_empty_one_is_none() {
        assert!(open_asks("{}").is_err());
        assert!(open_asks("").is_err());
        assert!(open_asks("[]").unwrap().is_empty());
    }

    fn ev(seq: usize, event: &str, actor: &str, at: u64, body: &str) -> String {
        format!(
            r#"{{"seq":{seq},"event":"{event}","applied":1,"actor":"{actor}","at":{at},"evidence":{{"{event}":{body}}}}}"#
        )
    }

    /// One claim that ends in the no-progress snooze the dwarf places, as sp-6rejya's history recorded them.
    fn no_progress_cycle(events: &mut Vec<String>, at: u64) {
        let n = events.len();
        events.push(ev(
            n + 1,
            "Claim",
            "dwarf",
            at,
            r#"{"holder":"dwarf-nordri"}"#,
        ));
        events.push(ev(n + 2, "Release", "dwarf", at + 60, "null"));
        let hold = format!(
            r#"{{"kind":"Wait","cause":"unlanded-blocker","detail":"snooze-until:{} no-progress: needs the Concierge"}}"#,
            at + 1800
        );
        events.push(ev(n + 3, "Hold", "dwarf", at + 61, &hold));
        events.push(ev(
            n + 4,
            "Unhold",
            "reconciler",
            at + 1900,
            r#"{"kind":"Wait"}"#,
        ));
    }

    fn breaker() -> reconciler_engine::holds::Breaker {
        reconciler_engine::holds::Breaker::new(4, 180).unwrap()
    }

    fn trips(events: &[String]) -> bool {
        let history = format!("[{}]", events.join(","));
        breaker()
            .tripped(&exits_from_history(&history).unwrap())
            .is_some()
    }

    #[test_id(tbdyhbf)]
    #[test]
    fn replaying_a_history_of_no_progress_claims_trips_on_the_fourth_and_not_before() {
        let mut events = Vec::new();
        let mut first_trip = None;
        for cycle in 0..8u64 {
            no_progress_cycle(&mut events, 1_000_000 + cycle * 2000);
            if first_trip.is_none() && trips(&events) {
                first_trip = Some(cycle + 1);
            }
        }
        assert_eq!(first_trip, Some(4));
    }

    #[test_id(t3pibzo)]
    #[test]
    fn once_the_ask_is_placed_the_same_history_trips_no_more() {
        let mut events = Vec::new();
        for cycle in 0..4u64 {
            no_progress_cycle(&mut events, 1_000_000 + cycle * 2000);
        }
        assert!(trips(&events));
        events.push(ev(
            events.len() + 1,
            "Hold",
            "reconciler",
            1_010_000,
            r#"{"kind":"Ask","cause":"operator-question","detail":"q"}"#,
        ));
        assert!(!trips(&events));
        events.push(ev(
            events.len() + 1,
            "Reply",
            "concierge",
            1_011_000,
            r#"{"message_id":"m"}"#,
        ));
        assert!(!trips(&events), "an answer clears the count it answered");
    }

    #[test_id(t8i80gs)]
    #[test]
    fn a_harness_fault_exit_is_not_a_no_progress_claim() {
        let mut events = Vec::new();
        for cycle in 0..3u64 {
            no_progress_cycle(&mut events, 1_000_000 + cycle * 2000);
        }
        let n = events.len();
        events.push(ev(n + 1, "Claim", "dwarf", 1_006_000, "{}"));
        events.push(ev(n + 2, "Release", "dwarf", 1_006_060, "null"));
        assert!(!trips(&events));
        no_progress_cycle(&mut events, 1_007_000);
        assert!(
            trips(&events),
            "positive control: a fourth no-progress exit does trip"
        );
    }

    #[test_id(ta37whj)]
    #[test]
    fn four_claims_spread_over_more_than_the_window_do_not_trip() {
        let mut events = Vec::new();
        for cycle in 0..4u64 {
            no_progress_cycle(&mut events, 1_000_000 + cycle * 4000);
        }
        assert!(!trips(&events));
    }

    #[test_id(tskkxvi)]
    #[test]
    fn a_submit_ends_the_count() {
        let mut events = Vec::new();
        for cycle in 0..3u64 {
            no_progress_cycle(&mut events, 1_000_000 + cycle * 2000);
        }
        events.push(ev(
            events.len() + 1,
            "Submit",
            "dwarf",
            1_006_000,
            r#"{"tip":"t"}"#,
        ));
        no_progress_cycle(&mut events, 1_007_000);
        assert!(!trips(&events));
    }

    fn nofile(_: &Filing) -> Result<String, String> {
        Err("no filing in this test".into())
    }

    fn noarm(_: u64) {}

    fn live<'a>(
        lc: &'a dyn Fn(&[&str]) -> Result<String, String>,
        send: &'a dyn Fn(&Mail) -> Result<(), String>,
    ) -> Live<'a> {
        Live {
            lc,
            send,
            file: &nofile,
            arm: &noarm,
            mail_root: PathBuf::from("nonexistent"),
            run: PathBuf::from("nonexistent"),
            actor: "reconciler".into(),
            now: 100_000,
            deadline_secs: 900,
            fallback: true,
            call_labels: String::new(),
        }
    }

    fn exits_of(notes: &[&str]) -> Vec<Exit> {
        notes
            .iter()
            .enumerate()
            .map(|(i, n)| Exit {
                ended_at: i as u64 + 1,
                note: (*n).into(),
            })
            .collect()
    }

    fn missing(reason: &str) -> Option<NoVerdict> {
        Some(NoVerdict {
            reason: reason.into(),
            session: Some("sp-diag".into()),
        })
    }

    fn actions() -> Vec<Action> {
        let breaker = Subject::Breaker {
            exits: exits_of(&["gave up", "blocked on x"]),
            window_secs: 10_800,
        };
        let verdict = |kind| Action::Execute {
            subject: breaker.clone(),
            answer: Answer {
                kind,
                detail: "which schema?".into(),
                default: "drop it".into(),
                diagnosis: "the item names no schema".into(),
                evidence: "every claim note".into(),
            },
        };
        vec![
            Action::TripBreaker {
                exits: exits_of(&["gave up", "blocked on x"]),
                window_secs: 10_800,
                no_verdict: None,
            },
            Action::TripBreaker {
                exits: exits_of(&["gave up", "blocked on x"]),
                window_secs: 10_800,
                no_verdict: missing("no verdict by the deadline"),
            },
            Action::RaiseAsk,
            Action::ResurfaceAsk {
                delivered_at: Some(1_000),
                mailbox: "concierge".into(),
            },
            Action::ResurfaceAsk {
                delivered_at: None,
                mailbox: "concierge".into(),
            },
            Action::DiagnosePoison { no_verdict: None },
            Action::DiagnosePoison {
                no_verdict: missing("the verdict could not be read"),
            },
            Action::RemindManual,
            verdict(diagnosis::Kind::MissingInput),
        ]
    }

    fn held(bead: &str) -> Hold {
        Hold {
            bead: bead.into(),
            kind: Kind::Ask,
            since: Some(500),
            detail: Some("a question about sp-k1qi8v".into()),
            actor: Some("reconciler".into()),
        }
    }

    #[test_id(tkq6xx2)]
    #[test]
    fn every_hold_sweep_mail_passes_the_mail_lint() {
        let kinds = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("mail/kinds");
        let lc = |a: &[&str]| -> Result<String, String> {
            match a[0] {
                "history" => Ok(HISTORY.into()),
                "show" => Ok(r#"{"bead_id":"sp-k1qi8v","repo":"spira"}"#.into()),
                _ => Ok(String::new()),
            }
        };
        for action in actions() {
            let sent = std::cell::RefCell::new(Vec::new());
            let send = |m: &Mail| -> Result<(), String> {
                sent.borrow_mut().push(Mail {
                    mailbox: m.mailbox.clone(),
                    subject: m.subject.clone(),
                    kind: m.kind.clone(),
                    default: m.default.clone(),
                    class: m.class.clone(),
                    bead: m.bead.clone(),
                    body: m.body.clone(),
                });
                Ok(())
            };
            let run = testkit::TempDir::new("hold-sweep-lint");
            let mut live = live(&lc, &send);
            live.run = run.path().to_path_buf();
            let case = Case {
                kind: diagnosis::CASE_KIND.into(),
                bead: "sp-k1qi8v".into(),
                repo: "spira".into(),
                trigger: "breaker".into(),
                id: "2".into(),
                started: 0,
                deadline: 0,
                reason: String::new(),
                transcript: String::new(),
                claims: vec![],
                history: String::new(),
                session: String::new(),
                done: vec![],
            };
            diagnosis::write_case(
                &diagnosis::case_path(run.path(), "sp-k1qi8v", "breaker", "2"),
                &case,
            )
            .unwrap();
            live.act(&held("sp-k1qi8v"), &action).unwrap();
            let sent = sent.borrow();
            assert_eq!(sent.len(), 1, "{}", action.name());
            let m = &sent[0];
            let input = mail::lint::LintInput {
                from: "reconciler <reconciler@spira>",
                subject: &m.subject,
                kind: &m.kind,
                default: m.default.as_deref().unwrap_or(""),
                urgent: false,
                body: &m.body,
                digest: false,
            };
            if let Err(e) = mail::lint::lint_check(&input, &kinds, "sp") {
                panic!("{} mail refused by lint: {e}\n{}", action.name(), m.body);
            }
        }
    }

    #[test_id(t7sbwui)]
    #[test]
    fn the_manual_hold_reminder_names_the_command_that_lifts_it() {
        let lc = |_: &[&str]| -> Result<String, String> { Ok(String::new()) };
        let body = std::cell::RefCell::new(String::new());
        let send = |m: &Mail| -> Result<(), String> {
            body.replace(m.body.clone());
            Ok(())
        };
        let mut live = live(&lc, &send);
        live.act(&held("sp-k1qi8v"), &Action::RemindManual).unwrap();
        assert!(
            body.borrow()
                .contains("lift it (spira-lc unhold sp-k1qi8v manual <actor> --reason <why>)"),
            "{}",
            body.borrow()
        );
    }

    #[test_id(tmqxm4u)]
    #[test]
    fn a_refused_breaker_question_places_no_ask_hold() {
        let calls = std::cell::RefCell::new(Vec::<String>::new());
        let lc = |a: &[&str]| -> Result<String, String> {
            calls.borrow_mut().push(a.join(" "));
            Ok(String::new())
        };
        let send = |_: &Mail| -> Result<(), String> { Err("mail: lint: refused".into()) };
        let mut live = live(&lc, &send);
        let err = live.act(&held("sp-k1qi8v"), &actions()[0]).unwrap_err();
        assert!(err.contains("refused"), "{err}");
        assert!(
            calls.borrow().iter().all(|c| !c.starts_with("hold ")),
            "{:?}",
            calls.borrow()
        );
    }

    #[test_id(tbd8ni0)]
    #[test]
    fn a_breaker_hold_that_fails_after_the_question_was_delivered_says_so() {
        let lc = |_: &[&str]| -> Result<String, String> { Err("store down".into()) };
        let send = |_: &Mail| -> Result<(), String> { Ok(()) };
        let mut live = live(&lc, &send);
        let err = live.act(&held("sp-k1qi8v"), &actions()[0]).unwrap_err();
        assert!(
            err.contains("WAS delivered") && err.contains("store down"),
            "{err}"
        );
    }

    use reconciler_engine::holds::{sweep, Breaker, Outcome, Report, SweepState};
    use std::cell::RefCell;

    const BEAD: &str = "sp-k1qi8v";
    const T0: u64 = 1_000_000;

    /// A sweep over a real case directory with the store, mail and filing doubled and recorded.
    struct Rig {
        run: testkit::TempDir,
        history: String,
        kind: Kind,
        calls: RefCell<Vec<String>>,
        mail: RefCell<Vec<Mail>>,
        filed: RefCell<Vec<(String, String, String, String)>>,
        armed: RefCell<Vec<u64>>,
        filing_refused: bool,
        fail_hold: bool,
        asks: Option<String>,
        state: SweepState,
    }

    impl Rig {
        fn breaker() -> Rig {
            let mut events = Vec::new();
            for cycle in 0..4u64 {
                no_progress_cycle(&mut events, T0 + cycle * 2000);
            }
            Rig::with(Kind::Wait, format!("[{}]", events.join(",")))
        }

        fn poison() -> Rig {
            let events = [
                ev(1, "Claim", "dwarf", T0, "{}"),
                ev(
                    2,
                    "Hold",
                    "sentinel",
                    T0 + 100,
                    r#"{"kind":"Poison","cause":"attempts-exhausted","detail":"3 attempts"}"#,
                ),
            ];
            Rig::with(Kind::Poison, format!("[{}]", events.join(",")))
        }

        fn with(kind: Kind, history: String) -> Rig {
            Rig {
                run: testkit::TempDir::new("hold-sweep-diagnosis"),
                history,
                kind,
                calls: RefCell::default(),
                mail: RefCell::default(),
                filed: RefCell::default(),
                armed: RefCell::default(),
                filing_refused: false,
                fail_hold: false,
                asks: Some("[]".into()),
                state: SweepState::default(),
            }
        }

        fn pass(&mut self, now: u64, fallback: bool) -> Report {
            let lc = |a: &[&str]| -> Result<String, String> {
                self.calls.borrow_mut().push(a.join(" "));
                if self.fail_hold && a[0] == "hold" {
                    return Err("store down".into());
                }
                match a[0] {
                    "list" if a.contains(&self.kind.as_str()) => {
                        Ok(format!(r#"[{{"bead_id":"{BEAD}"}}]"#))
                    }
                    "list" => Ok("[]".into()),
                    "list-asks" => self.asks.clone().ok_or_else(|| "store down".to_string()),
                    "history" => Ok(self.history.clone()),
                    "show" => Ok(format!(r#"{{"bead_id":"{BEAD}","repo":"spira"}}"#)),
                    _ => Ok(String::new()),
                }
            };
            let send = |m: &Mail| -> Result<(), String> {
                self.mail.borrow_mut().push(Mail {
                    mailbox: m.mailbox.clone(),
                    subject: m.subject.clone(),
                    kind: m.kind.clone(),
                    default: m.default.clone(),
                    class: m.class.clone(),
                    bead: m.bead.clone(),
                    body: m.body.clone(),
                });
                Ok(())
            };
            let file = |f: &Filing| -> Result<String, String> {
                if self.filing_refused {
                    return Err("intake down".into());
                }
                let kind = match &f.kind {
                    FilingKind::Diagnosis { labels, .. } => format!("diagnosis[{labels}]"),
                    FilingKind::Incident { reference } => format!("incident[{reference}]"),
                    FilingKind::Request { persona } => format!("request[{persona}]"),
                };
                self.filed
                    .borrow_mut()
                    .push((kind, f.title.into(), f.body.into(), f.repo.into()));
                Ok(format!("sp-filed{}", self.filed.borrow().len()))
            };
            let arm = |at: u64| self.armed.borrow_mut().push(at);
            let mut live = Live {
                lc: &lc,
                send: &send,
                file: &file,
                arm: &arm,
                mail_root: self.run.join("mail"),
                run: self.run.path().to_path_buf(),
                actor: "reconciler".into(),
                now,
                deadline_secs: 900,
                fallback,
                call_labels: "scope-x,warden-x".into(),
            };
            let mut state = std::mem::take(&mut self.state);
            let report = sweep(
                now,
                &mut live,
                &mut state,
                false,
                Some(Breaker::new(4, 180).unwrap()),
            )
            .unwrap();
            self.state = state;
            report
        }

        fn ask_held(asks: Option<String>) -> Rig {
            let events = [
                ev(1, "Claim", "dwarf", T0, "{}"),
                ev(
                    2,
                    "Hold",
                    "builder",
                    T0 + 100,
                    r#"{"kind":"Ask","cause":"operator-question","detail":"which schema?"}"#,
                ),
            ];
            Rig {
                asks,
                ..Rig::with(Kind::Ask, format!("[{}]", events.join(",")))
            }
        }

        fn open_ask_at(opened_at: u64) -> String {
            format!(
                r#"[{{"ask_id":"sp-ask","opened_at":"{opened_at}","title":"q","class":"design","work_bead":"{BEAD}"}}]"#
            )
        }

        fn subjects(&self) -> Vec<String> {
            self.mail
                .borrow()
                .iter()
                .map(|m| m.subject.clone())
                .collect()
        }

        fn case(&self) -> PathBuf {
            let mut cases: Vec<PathBuf> = fs::read_dir(diagnosis::dir(self.run.path()))
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".case.json"))
                .collect();
            assert_eq!(cases.len(), 1, "{cases:?}");
            cases.remove(0)
        }

        fn answer(&self, now: u64, kind: diagnosis::Kind) {
            diagnosis::write_answer(
                &self.case(),
                now,
                kind,
                "the detail of it",
                "drop the item",
                "what the claims show",
                "claim 2's note",
            )
            .unwrap();
        }

        fn mailboxes(&self) -> Vec<String> {
            self.mail
                .borrow()
                .iter()
                .map(|m| m.mailbox.clone())
                .collect()
        }

        fn placed_ask(&self) -> bool {
            self.calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("hold ") && c.contains(" ask "))
        }
    }

    fn rigs() -> Vec<Rig> {
        vec![Rig::breaker(), Rig::poison()]
    }

    #[test_id(t8x7a12)]
    #[test]
    fn a_first_sighting_starts_one_session_with_the_claims_and_history_and_sends_nothing() {
        for mut rig in rigs() {
            let report = rig.pass(T0 + 20_000, true);
            assert_eq!(report.started.len(), 1, "{report:?}");
            assert!(rig.mail.borrow().is_empty() && !rig.placed_ask());
            let filed = rig.filed.borrow();
            assert_eq!(filed.len(), 1);
            assert_eq!(filed[0].0, "diagnosis[scope-x,warden-x]");
            let case = diagnosis::read_case(&rig.case()).unwrap();
            assert_eq!(
                (
                    case.bead.as_str(),
                    case.repo.as_str(),
                    case.session.as_str(),
                    case.deadline
                ),
                (BEAD, "spira", "sp-filed1", T0 + 20_000 + 900)
            );
            assert_eq!(
                case.transcript,
                rig.run.join(format!("{BEAD}.log")).display().to_string()
            );
            assert!(!case.claims.is_empty() && !case.history.is_empty());
            assert!(
                filed[0]
                    .2
                    .contains(&format!("spec: {}", rig.case().display())),
                "{}",
                filed[0].2
            );
            assert_eq!(*rig.armed.borrow(), vec![case.deadline + 1]);
        }
    }

    #[test_id(trkmsyl)]
    #[test]
    fn a_breaker_case_carries_the_no_progress_claims_each_with_its_note_and_holder() {
        let rig = Rig::breaker();
        let claims = claims_of(&rig.history, true).unwrap();
        assert_eq!(claims.len(), 4);
        assert!(
            claims
                .iter()
                .all(|c| c.note.contains("needs the Concierge")),
            "{claims:?}"
        );
        assert!(
            claims.iter().all(|c| c.holder == "dwarf-nordri"),
            "{claims:?}"
        );
    }

    #[test_id(t5tolnb)]
    #[test]
    fn a_second_pass_over_a_hold_with_a_live_or_answered_session_starts_no_second_one() {
        for mut rig in rigs() {
            rig.pass(T0 + 20_000, true);
            rig.pass(T0 + 20_600, true);
            assert_eq!(
                rig.filed.borrow().len(),
                1,
                "a live session is not started again"
            );
            assert_eq!(
                *rig.armed.borrow(),
                vec![T0 + 20_000 + 901; 2],
                "each look at a live session arms its deadline again"
            );
            rig.answer(T0 + 20_700, diagnosis::Kind::Split);
            rig.pass(T0 + 20_800, true);
            rig.pass(T0 + 21_400, true);
            let diagnoses = rig
                .filed
                .borrow()
                .iter()
                .filter(|f| f.0.starts_with("diagnosis"))
                .count();
            assert_eq!(diagnoses, 1, "an answered one is not started again");
            assert_eq!(
                rig.filed
                    .borrow()
                    .iter()
                    .filter(|f| f.0.starts_with("request"))
                    .count(),
                1,
                "and its verdict is executed once"
            );
        }
    }

    fn answered(rig: &mut Rig, kind: diagnosis::Kind) -> Report {
        rig.pass(T0 + 20_000, true);
        rig.answer(T0 + 20_100, kind);
        rig.pass(T0 + 20_200, true)
    }

    #[test_id(txtj65z)]
    #[test]
    fn a_split_verdict_goes_to_the_groomer_with_the_split_and_mails_and_holds_nothing_more() {
        for mut rig in rigs() {
            let report = answered(&mut rig, diagnosis::Kind::Split);
            assert!(
                matches!(report.taken[0].outcome, Outcome::Done),
                "{report:?}"
            );
            assert!(rig.mail.borrow().is_empty() && !rig.placed_ask());
            let filed = rig.filed.borrow();
            let request = filed
                .iter()
                .find(|f| f.0 == "request[groomer]")
                .expect("a groom request");
            assert!(
                request.1.contains(BEAD)
                    && request.2.contains("the detail of it")
                    && request.2.contains("what the claims show")
                    && request.2.contains("claim 2's note"),
                "{request:?}"
            );
            assert!(
                rig.calls
                    .borrow()
                    .iter()
                    .any(|c| c.starts_with(&format!("work - note-on {BEAD} "))
                        && c.contains("split")),
                "the verdict is recorded on the item: {:?}",
                rig.calls.borrow()
            );
        }
    }

    #[test_id(t878ec5)]
    #[test]
    fn a_harness_verdict_raises_an_incident_naming_the_item_and_the_defect_and_mails_nothing() {
        for mut rig in rigs() {
            answered(&mut rig, diagnosis::Kind::Harness);
            assert!(rig.mail.borrow().is_empty() && !rig.placed_ask());
            let filed = rig.filed.borrow();
            let incident = filed
                .iter()
                .find(|f| f.0.starts_with("incident[hold-diagnosis:"))
                .expect("an incident");
            assert!(
                incident.1.contains(BEAD)
                    && incident.2.contains(BEAD)
                    && incident.2.contains("the detail of it")
                    && incident.2.contains("claim 2's note"),
                "{incident:?}"
            );
        }
    }

    #[test_id(tgqbthy)]
    #[test]
    fn a_rewrite_verdict_files_a_skuld_request_naming_the_item_and_what_it_gets_wrong() {
        for mut rig in rigs() {
            answered(&mut rig, diagnosis::Kind::Rewrite);
            assert!(rig.mail.borrow().is_empty() && !rig.placed_ask());
            let filed = rig.filed.borrow();
            let request = filed
                .iter()
                .find(|f| f.0 == "request[skuld]")
                .expect("a Skuld request");
            assert!(
                request.1.contains(BEAD) && request.2.contains("the detail of it"),
                "{request:?}"
            );
        }
    }

    #[test_id(tdcx9ln)]
    #[test]
    fn a_missing_input_verdict_is_one_operator_question_with_the_default_and_the_diagnosis_and_holds_on_it(
    ) {
        for mut rig in rigs() {
            answered(&mut rig, diagnosis::Kind::MissingInput);
            assert_eq!(rig.mailboxes(), vec!["operator"]);
            let mail = &rig.mail.borrow()[0];
            assert_eq!(
                (
                    mail.kind.as_str(),
                    mail.default.as_deref(),
                    mail.bead.as_deref()
                ),
                ("question", Some("drop the item"), Some(BEAD))
            );
            assert!(
                mail.body.contains("the detail of it")
                    && mail.body.contains("what the claims show")
                    && mail.body.contains("## Default")
                    && mail.body.contains("## What was read\n"),
                "{}",
                mail.body
            );
            assert!(rig.placed_ask());
            assert!(
                rig.filed
                    .borrow()
                    .iter()
                    .all(|f| f.0.starts_with("diagnosis")),
                "no request or incident beside the question"
            );
        }
    }

    #[test_id(t3lgr4i)]
    #[test]
    fn a_hold_with_no_verdict_by_its_deadline_gets_todays_message_with_the_reason_added() {
        for (mut rig, today) in [
            (Rig::breaker(), "NO-PROGRESS BREAKER"),
            (Rig::poison(), "poisoned for"),
        ] {
            rig.pass(T0 + 20_000, true);
            let report = rig.pass(T0 + 20_000 + 901, true);
            assert_eq!(report.fallbacks.len(), 1, "{report:?}");
            let mail = rig.mail.borrow();
            assert_eq!(mail.len(), 1);
            assert_eq!(mail[0].mailbox, "concierge");
            assert!(mail[0].subject.contains(today), "{}", mail[0].subject);
            assert!(
                mail[0]
                    .body
                    .contains("No agent verdict was read: no verdict by the deadline")
                    && mail[0].body.contains("sp-filed1"),
                "{}",
                mail[0].body
            );
        }
    }

    #[test_id(t4bjsiw)]
    #[test]
    fn a_breaker_question_is_sent_once_while_its_hold_keeps_failing() {
        let mut rig = Rig::breaker();
        rig.fail_hold = true;
        rig.pass(T0 + 20_000, true);
        for at in [T0 + 20_000 + 901, T0 + 20_000 + 902] {
            let report = rig.pass(at, true);
            assert!(
                matches!(report.taken[..], [ref t] if matches!(t.outcome, Outcome::Failed(_))),
                "{report:?}"
            );
        }
        assert_eq!(rig.mail.borrow().len(), 1, "{:?}", rig.subjects());
        rig.fail_hold = false;
        rig.pass(T0 + 20_000 + 903, true);
        assert_eq!(rig.mail.borrow().len(), 1, "{:?}", rig.subjects());
        assert!(rig.calls.borrow().last().unwrap().starts_with("hold "));
    }

    #[test_id(tac2bqt)]
    #[test]
    fn a_verdict_that_cannot_be_read_and_a_session_that_cannot_start_each_say_so_in_todays_message()
    {
        let mut rig = Rig::poison();
        rig.pass(T0 + 20_000, true);
        fs::write(
            rig.case()
                .to_string_lossy()
                .replace(".case.json", ".answer.json"),
            "{",
        )
        .unwrap();
        rig.pass(T0 + 20_100, true);
        assert!(
            rig.mail.borrow()[0]
                .body
                .contains("the verdict could not be read"),
            "{}",
            rig.mail.borrow()[0].body
        );
        let mut rig = Rig::breaker();
        rig.filing_refused = true;
        rig.pass(T0 + 20_000, true);
        assert!(
            rig.mail.borrow()[0]
                .body
                .contains("the diagnosing session could not be started: intake down"),
            "{}",
            rig.mail.borrow()[0].body
        );
        assert!(
            !diagnosis::dir(rig.run.path()).join("x").exists()
                && fs::read_dir(diagnosis::dir(rig.run.path()))
                    .map(|d| d.count())
                    .unwrap_or(0)
                    == 0,
            "a case with no session is not kept"
        );
    }

    #[test_id(tqxwqd2)]
    #[test]
    fn with_the_fallback_off_a_missing_verdict_sends_no_message_and_is_a_fault_every_pass() {
        for mut rig in rigs() {
            rig.pass(T0 + 20_000, false);
            for at in [901, 1500] {
                let report = rig.pass(T0 + 20_000 + at, false);
                assert!(
                    matches!(&report.taken[0].outcome, Outcome::Failed(why) if why.contains("no verdict by the deadline")),
                    "{report:?}"
                );
                assert!(report.fallbacks.is_empty());
            }
            assert!(rig.mail.borrow().is_empty() && !rig.placed_ask());
        }
    }

    #[test_id(t7wzu5s)]
    #[test]
    fn an_act_that_fails_part_way_is_retried_without_repeating_the_steps_it_took() {
        for (kind, repeated_step) in [
            (diagnosis::Kind::Split, "note"),
            (diagnosis::Kind::MissingInput, "mail"),
        ] {
            let mut rig = Rig::breaker();
            rig.pass(T0 + 20_000, true);
            rig.answer(T0 + 20_100, kind);
            rig.filing_refused = kind == diagnosis::Kind::Split;
            rig.fail_hold = kind == diagnosis::Kind::MissingInput;
            let first = rig.pass(T0 + 20_200, true);
            assert!(
                matches!(first.taken[0].outcome, Outcome::Failed(_)),
                "{first:?}"
            );
            rig.filing_refused = false;
            rig.fail_hold = false;
            let again = rig.pass(T0 + 20_800, true);
            assert!(matches!(again.taken[0].outcome, Outcome::Done), "{again:?}");
            let notes = rig
                .calls
                .borrow()
                .iter()
                .filter(|c| c.starts_with("work - note-on"))
                .count();
            let questions = rig.mail.borrow().len();
            match repeated_step {
                "note" => assert_eq!(
                    (
                        notes,
                        rig.filed
                            .borrow()
                            .iter()
                            .filter(|f| f.0.starts_with("request"))
                            .count()
                    ),
                    (1, 1)
                ),
                _ => assert_eq!(
                    (
                        notes,
                        questions,
                        rig.calls
                            .borrow()
                            .iter()
                            .filter(|c| c.starts_with("hold "))
                            .count()
                    ),
                    (1, 1, 2)
                ),
            }
        }
    }

    struct NoOpenAsk;

    impl mail::bead::Bd for NoOpenAsk {
        fn run(&self, _: &[String], _: Option<&str>) -> mail::bead::BdOut {
            mail::bead::BdOut::ok("[]")
        }
        fn close(&self, _: &str, _: &str) -> Result<(), spira_store::lc_call::LcError> {
            unreachable!()
        }
        fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }

    const DAY: u64 = 24 * 3600;

    #[test_id(tu67234)]
    #[test]
    fn an_open_ask_with_both_mailboxes_empty_is_not_reported_as_never_delivered() {
        let mut rig = Rig::ask_held(Some(Rig::open_ask_at(T0 + 100)));
        rig.pass(T0 + 200, false);
        assert!(rig.mail.borrow().is_empty(), "{:?}", rig.subjects());
    }

    #[test_id(tlkxip8)]
    #[test]
    fn an_open_ask_that_has_waited_a_day_gets_one_reminder_to_the_operator_with_no_mail_on_disk() {
        let mut rig = Rig::ask_held(Some(Rig::open_ask_at(T0 + 100)));
        rig.pass(T0 + 100 + DAY + 3600, false);
        assert_eq!(rig.mailboxes(), vec!["operator"]);
        assert!(
            rig.subjects()[0].contains(&format!("{BEAD} has waited 25h for an answer")),
            "{:?}",
            rig.subjects()
        );
        rig.pass(T0 + 100 + DAY + 7200, false);
        assert_eq!(rig.mail.borrow().len(), 1);
    }

    #[test_id(t68qtfy)]
    #[test]
    fn an_ask_is_reminded_a_day_after_the_open_time_list_asks_prints_and_not_before() {
        let mut rig = Rig::ask_held(Some(Rig::open_ask_at(T0 + 100)));
        rig.pass(T0 + 100 + 300, false);
        assert!(rig.mail.borrow().is_empty(), "{:?}", rig.subjects());
        rig.pass(T0 + 100 + DAY + 3600, false);
        assert_eq!(rig.mailboxes(), vec!["operator"]);
        assert!(
            rig.subjects()[0].contains("has waited 25h for an answer"),
            "{:?}",
            rig.subjects()
        );
    }

    #[test_id(t2ebtj7)]
    #[test]
    fn an_ask_with_no_open_time_is_reported_once_as_undated_and_counts_no_hours() {
        let asks =
            format!(r#"[{{"ask_id":"sp-ask","title":"q","class":"design","work_bead":"{BEAD}"}}]"#);
        let mut rig = Rig::ask_held(Some(asks));
        rig.pass(T0 + 200, false);
        rig.pass(T0 + 200 + 2 * DAY, false);
        assert_eq!(rig.mailboxes(), vec!["operator"], "{:?}", rig.subjects());
        let mail = &rig.mail.borrow()[0];
        let said = format!("{}\n{}", mail.subject, mail.body);
        assert!(
            mail.subject.contains(BEAD) && mail.subject.contains("no recorded open time"),
            "{said}"
        );
        assert!(
            mail.body.contains(BEAD) && mail.body.contains("no recorded open time"),
            "{said}"
        );
        let counts_hours = |text: &str| {
            text.as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_digit() && w[1] == b'h')
        };
        assert!(counts_hours("has waited 25h"), "positive control");
        assert!(!counts_hours(&said), "{said}");
    }

    #[test_id(tlnogcj)]
    #[test]
    fn an_ask_hold_with_no_open_ask_is_never_delivered_and_its_remedy_is_one_mail_send_admits() {
        let mut rig = Rig::ask_held(Some("[]".into()));
        rig.pass(T0 + 200, false);
        let mail = rig.mail.borrow();
        assert_eq!(mail.len(), 1);
        assert_eq!(
            mail[0].subject,
            format!("HOLD SWEEP: {BEAD} is held on an ask that was never delivered")
        );
        let body = &mail[0].body;
        assert!(
            body.contains("mail send operator")
                && body.contains(&format!("--bead {BEAD}"))
                && !body.contains("work ask"),
            "{body}"
        );
        assert!(
            body.contains(&format!("spira-lc withdraw-ask {BEAD}")),
            "{body}"
        );
        assert_eq!(
            mail::bead::open_duplicate_ask(&NoOpenAsk, "ask", "which schema?", BEAD).unwrap(),
            None
        );
    }

    #[test_id(txdbqwl)]
    #[test]
    fn unreadable_asks_send_no_ask_note_for_that_pass() {
        for asks in [None, Some("not json".to_string())] {
            let mut rig = Rig::ask_held(asks);
            let report = rig.pass(T0 + 100 + 3 * DAY, false);
            assert!(rig.mail.borrow().is_empty(), "{:?}", rig.subjects());
            assert_eq!(report.skipped.len(), 1);
        }
    }
}
