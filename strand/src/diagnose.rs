//! A stranded row that names one bead, handed to an agent to diagnose before anything reaches the
//! operator. The case, the answer and the verbs that write it are `spira_config::hold_diagnosis`'s.

use std::path::{Path, PathBuf};

use spira_config::hold_diagnosis::{self as diagnosis, Answer, Case, Kind};
use spira_store::history::{claims_of, history_lines};
use spira_store::lc_call::LcClient;

use crate::config::Config;
use crate::probe;

const ACTOR: &str = "strand";
const TRIGGER: &str = "strand";
const CLAIMS_SHOWN: usize = 5;

type Door = Result<LcClient, String>;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The verdict was acted on in full.
    Acted,
    /// A session is out, or the act did not finish: the next pass looks again.
    Pending,
    /// No verdict will come, and why.
    Missing(String),
}

pub fn names_a_bead(id_prefix: &str, id: &str) -> bool {
    id.strip_prefix(id_prefix)
        .and_then(|r| r.strip_prefix('-'))
        .is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        })
}

pub struct Episode<'a> {
    pub part: &'a str,
    pub kind: &'a str,
    pub bead: &'a str,
    pub detail: &'a str,
    pub action: &'a str,
    /// When the episode was first seen: what tells one episode of a row from the next.
    pub first: i64,
}

impl Episode<'_> {
    fn id(&self) -> String {
        let kind: String = self
            .kind
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("{kind}-{}", self.first)
    }

    fn case(&self, run: &Path) -> PathBuf {
        diagnosis::case_path(run, self.bead, TRIGGER, &self.id())
    }

    fn what(&self) -> String {
        format!(
            "stranded ({}) in [{}]: {}",
            self.kind, self.part, self.detail
        )
    }
}

fn lc(door: &Door, args: &[&str]) -> Result<String, String> {
    door.as_ref()
        .map_err(Clone::clone)?
        .answer(args)
        .map_err(|e| e.to_string())
}

fn file(
    door: &Door,
    (persona, issue): (&str, &[&str]),
    title: &str,
    body: &str,
    repo: &str,
) -> Result<String, String> {
    let mut argv = vec!["work", "-", "file", title, "--for", persona, "--repo", repo];
    argv.extend(issue);
    argv.extend(["--body-file", "-", "--stdin", body, "--actor", ACTOR]);
    lc(door, &argv).map(|id| id.trim().to_string())
}

/// `--issue <ref>` when the bead carries a GitHub reference, else `--no-issue`.
fn issue_flags(door: &Door, bead: &str) -> Result<Vec<String>, String> {
    let shown = lc(door, &["content", "show", bead, "--json"])?; // BDQ_READ_CONSIDERED="the spira-lc content door, not a bd read"
    let shown: serde_json::Value = serde_json::from_str(shown.trim())
        .map_err(|e| format!("spira-lc content show {bead}: not JSON: {e}"))?;
    let row = shown
        .as_array()
        .and_then(|rows| rows.first())
        .unwrap_or(&shown);
    Ok(match row.get("external_ref").and_then(|r| r.as_str()) {
        Some(r) if r.starts_with("github:") => vec!["--issue".into(), r.into()],
        _ => vec!["--no-issue".into()],
    })
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

fn repo_of(door: &Door, bead: &str) -> Result<String, String> {
    let row: serde_json::Value = serde_json::from_str(lc(door, &["show", bead])?.trim())
        .map_err(|e| format!("spira-lc show {bead}: not JSON: {e}"))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    row.get("repo")
        .and_then(|r| r.as_str())
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("spira-lc show {bead}: the row names no repo"))
}

fn start(cfg: &Config, door: &Door, run: &Path, ep: &Episode, now: u64) -> Result<(), String> {
    let path = ep.case(run);
    let history = lc(door, &["history", ep.bead, "--machine", "bead"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    let repo = repo_of(door, ep.bead)?;
    let deadline = now + cfg.diagnosis_deadline_secs;
    let mut claims = claims_of(&history, false)?;
    claims.drain(..claims.len().saturating_sub(CLAIMS_SHOWN));
    let case = Case {
        kind: diagnosis::CASE_KIND.into(),
        bead: ep.bead.into(),
        repo: repo.clone(),
        trigger: TRIGGER.into(),
        id: ep.id(),
        started: now,
        deadline,
        reason: format!("{}; partition {}", ep.what(), ep.part),
        transcript: run.join(format!("{}.log", ep.bead)).display().to_string(),
        claims,
        history: history_lines(&history),
        session: String::new(),
        done: Vec::new(),
    };
    diagnosis::write_case(&path, &case)?;
    let title = format!("diagnose {}, {}", ep.bead, ep.what());
    let body = format!(
        "{} is {}. Read its lifecycle history and the notes and transcripts of its recent claims, and say which of four things is true: the item must be split, an input is missing, the harness has a defect, or the item is wrongly written.\n\nspec: {}\nKind: {}\nDeadline: unix {deadline}; an answer after it is not read.\nRead the case with `work mender hold read <spec>`. Answer once with `work mender hold verdict <spec> split|missing-input|harness|rewrite --detail <the split | the question | the defect | what the item gets wrong> [--default <what happens if nobody answers; missing-input only>] --evidence <what you relied on>`, the diagnosis on stdin.\n",
        ep.bead,
        ep.what(),
        path.display(),
        diagnosis::CASE_KIND
    );
    let session = file(door, ("mender", &[]), &title, &body, &repo)
        .inspect_err(|_| diagnosis::remove(&path))?;
    diagnosis::write_case(&path, &Case { session, ..case })
}

const SPLIT_DEFAULT: &str = "the Concierge files the split as a Skuld redraft";

fn mail_question(
    cfg: &Config,
    to: &str,
    subject: &str,
    default: &str,
    bead: &str,
    body: &str,
    extra: &[&str],
) -> Result<(), String> {
    let mut args = vec![
        "send",
        to,
        "--from",
        "Strand check <strand@spira>",
        "--subject",
        subject,
        "--kind",
        "question",
        "--default",
        default,
        "--bead",
        bead,
    ];
    args.extend_from_slice(extra);
    let sent = probe::run(&cfg.mail_bin, &args, Some(body.as_bytes()), &[]);
    if sent.ok {
        Ok(())
    } else {
        Err(format!(
            "the question to the {to} was not sent: {}",
            sent.stderr.trim()
        ))
    }
}

fn execute(
    cfg: &Config,
    door: &Door,
    case: &Path,
    ep: &Episode,
    repo: &str,
    answer: &Answer,
) -> Result<(), String> {
    let bead = ep.bead;
    let account = format!(
        "{}\n\nDiagnosis:\n{}\n\nEvidence:\n{}\n",
        answer.detail, answer.diagnosis, answer.evidence
    );
    let note = format!(
        "strand diagnosis ({}, {}): {} — {}",
        ep.kind,
        ep.id(),
        answer.kind.word(),
        first_line(&answer.detail)
    );
    diagnosis::once(case, "note", || {
        lc(
            door,
            &["work", "-", "note-on", bead, &note, "--actor", ACTOR],
        )
        .map(drop)
    })?;
    type Stated<'s> = &'s dyn Fn() -> Result<Vec<String>, String>;
    let request = |persona: &str, repo: &str, stated: Stated, title: String, body: String| {
        diagnosis::once(case, "filing", || {
            let issue = stated()?;
            let issue: Vec<&str> = issue.iter().map(String::as_str).collect();
            file(door, (persona, &issue), &title, &body, repo).map(drop)
        })
    };
    let said = first_line(&answer.detail);
    match answer.kind {
        Kind::Split => {
            let body = format!(
                "bead: {bead}\n\n## Question\n{bead} ({}) should be split. Redraft it as the pieces proposed below?\n\nSplit: {}\n\nDiagnosis: {}\n\nEvidence: {}\n\nThe item is held until this is answered.\n\n## Default\n{SPLIT_DEFAULT}\n",
                ep.what(),
                answer.detail,
                answer.diagnosis,
                answer.evidence
            );
            let subject = format!("Split a stranded item: {said}");
            diagnosis::once(case, "question", || {
                mail_question(cfg, "concierge", &subject, SPLIT_DEFAULT, bead, &body, &[])
            })?;
            lc(door, &["hold", bead, "ask", &answer.detail, ACTOR]).map(drop).map_err(|e| format!("the question WAS delivered, but the ask hold on {bead} was not applied (the retry places only the hold): {e}"))
        }
        Kind::Rewrite => request(
            "skuld",
            repo,
            &|| issue_flags(door, bead),
            format!("rewrite {bead}: {said}"),
            format!("item: {bead}\n{}\n\n{account}", ep.what()),
        ),
        // The item's GitHub issue is not the harness's defect.
        Kind::Harness => request(
            "skuld",
            &cfg.home_repo,
            &|| Ok(vec!["--no-issue".into()]),
            format!("{bead} {}: harness defect — {said}", ep.what()),
            format!("item: {bead}\n\ndefect: {account}"),
        ),
        Kind::MissingInput => {
            let body = format!(
                "bead: {bead}\n\n## Question\n{}\n\nAn agent read the item's history and its recent claims and found an input missing. It is {}.\n\nDiagnosis: {}\n\nEvidence: {}\n\nThe item is held until this is answered.\n\n## Default\n{}\n\n## What was read\nlaw-a-retry-must-change-an-input stops the claims until an input changes. It does not supply the input, and the diagnosis above found it in neither the item nor its history.\n\n## Class basis\nOnly the operator can supply the input the item was blocked on; the lifecycle will not re-call it until then.\n",
                answer.detail,
                ep.what(),
                answer.diagnosis,
                answer.evidence,
                answer.default
            );
            let subject = format!("An input a stranded item needs: {said}");
            diagnosis::once(case, "question", || {
                mail_question(
                    cfg,
                    "operator",
                    &subject,
                    &answer.default,
                    bead,
                    &body,
                    &["--class", "design"],
                )
            })?;
            lc(door, &["hold", bead, "ask", &answer.detail, ACTOR]).map(drop).map_err(|e| format!("the question WAS delivered, but the ask hold on {bead} was not applied (the retry places only the hold): {e}"))
        }
    }
}

/// One look at the episode's diagnosis: a first look starts the session; a later one reads its
/// verdict. Never waits: an unanswered session is [`Outcome::Pending`] until its deadline.
pub fn look(cfg: &Config, door: &Door, ep: &Episode, now: u64) -> Outcome {
    let Some(run) = cfg.run.as_ref() else {
        return Outcome::Missing("SPIRA_RUN is unknown, so no case can be kept".into());
    };
    let path = ep.case(run);
    if !path.exists() {
        return match start(cfg, door, run, ep, now) {
            Ok(()) => Outcome::Pending,
            Err(e) => Outcome::Missing(format!("the diagnosing session could not be started: {e}")),
        };
    }
    let case = match diagnosis::read_case(&path) {
        Ok(c) => c,
        Err(e) => return Outcome::Missing(format!("the case could not be read: {e}")),
    };
    match diagnosis::read_answer(&path) {
        Ok(Some(answer)) => {
            match execute(cfg, door, &path, ep, &case.repo, &answer) {
                Ok(()) => {
                    diagnosis::remove(&path);
                    Outcome::Acted
                }
                Err(e) => {
                    crate::check::warn(&format!("check: the verdict on {} was not acted on in full, and is tried again: {e}", ep.bead));
                    Outcome::Pending
                }
            }
        }
        Err(e) => Outcome::Missing(format!("the verdict could not be read: {e}")),
        Ok(None) if now > case.deadline => Outcome::Missing(format!(
            "no verdict by the deadline ({}s after the session was called)",
            cfg.diagnosis_deadline_secs
        )),
        Ok(None) => Outcome::Pending,
    }
}

/// The row cleared before a verdict: the episode ends with its case.
pub fn drop_ended(cfg: &Config, key: &str, first: i64) {
    let mut parts = key.splitn(3, ':');
    let (Some(part), Some(kind), Some(bead)) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    close(
        cfg,
        &Episode {
            part,
            kind,
            bead,
            detail: "",
            action: "",
            first,
        },
    );
}

/// The alert went out in place of a verdict: the episode is done with its case.
pub fn close(cfg: &Config, ep: &Episode) {
    if let Some(run) = cfg.run.as_ref() {
        diagnosis::remove(&ep.case(run));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{escalate, Escalation, Raised};
    use crate::model::Disposition;
    use crate::state;
    use spira_store::lc_call::{Reply, Transport};
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct Store {
        seen: Mutex<Vec<Vec<String>>>,
        external_ref: Mutex<Option<String>>,
    }

    impl Transport for Store {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            self.seen.lock().unwrap().push(argv.to_vec());
            let out = match argv.first().map(String::as_str) {
                Some("history") => "[]".to_string(),
                Some("show") => r#"{"repo":"fixture-repo"}"#.to_string(),
                Some("content") => match self.external_ref.lock().unwrap().as_deref() {
                    Some(r) => format!(r#"[{{"id":"sp-x","external_ref":"{r}"}}]"#),
                    None => r#"[{"id":"sp-x"}]"#.to_string(),
                },
                Some("work") if argv.get(2).map(String::as_str) == Some("file") => {
                    "sp-filed\n".to_string()
                }
                _ => String::new(),
            };
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    struct Rig {
        run: testkit::TempDir,
        cfg: Config,
        store: Arc<Store>,
        mail_log: PathBuf,
        /// When the episode the passes look at was first seen.
        first: Cell<i64>,
        escalated: Cell<usize>,
    }

    impl Rig {
        fn new() -> Rig {
            let run = testkit::TempDir::new("strand-diagnose");
            let mail = run.join("mail");
            let mail_log = run.join("mail.log");
            testkit::write_exe(
                &mail,
                &format!(
                    "#!/bin/sh\n{{ echo \"ARGS $*\"; cat; }} >> {}\n",
                    mail_log.display()
                ),
            );
            let cfg = Config {
                run: Some(run.to_path_buf()),
                strand_grace: 0,
                mail_bin: mail.to_string_lossy().into_owned(),
                diagnosis_deadline_secs: 137,
                ..Config::test_fixture()
            };
            Rig {
                run,
                cfg,
                store: Arc::new(Store {
                    seen: Mutex::new(Vec::new()),
                    external_ref: Mutex::new(None),
                }),
                mail_log,
                first: Cell::new(100),
                escalated: Cell::new(0),
            }
        }

        fn pass(&self) {
            self.pass_row(Disposition::Escalate, 0);
        }

        /// One turn over the row as the strand-check decider takes it: an escalated episode is
        /// left alone, and an act row whose fix ran escalates saying so.
        fn pass_row(&self, disp: Disposition, acted: i64) {
            self.pass_through(&Ok(LcClient::over(self.store.clone(), true)), disp, acted);
        }

        fn pass_through(&self, door: &Door, disp: Disposition, acted: i64) {
            if self.escalated.get() != 0 {
                return;
            }
            let detail = if disp == Disposition::Act && acted != 0 {
                "nothing moves it (the mechanical fix ran and did not clear it)"
            } else {
                "nothing moves it"
            };
            let row = Escalation {
                part: "spira,plan",
                kind: "stuck",
                id: "sp-x",
                title: "Spira: sp-x is stranded (stuck)",
                detail,
                action: "look at it",
                first: self.first.get(),
            };
            if let Raised::Escalated(_) = escalate(&self.cfg, door, &row) {
                self.escalated.set(self.escalated.get() + 1);
            }
        }

        fn calls(&self) -> Vec<String> {
            self.store
                .seen
                .lock()
                .unwrap()
                .iter()
                .map(|a| a.join(" "))
                .collect()
        }

        fn sessions(&self) -> usize {
            self.calls()
                .iter()
                .filter(|c| c.starts_with("work - file") && c.contains("--for mender"))
                .count()
        }

        fn mail(&self) -> String {
            std::fs::read_to_string(&self.mail_log).unwrap_or_default()
        }

        fn case(&self) -> Option<PathBuf> {
            std::fs::read_dir(diagnosis::dir(&self.run))
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|p| p.to_string_lossy().ends_with(".case.json"))
        }

        fn escalated(&self) -> usize {
            self.escalated.get()
        }

        fn answer(&self, kind: Kind, default: &str) {
            let now = crate::timefmt::now() as u64;
            diagnosis::write_answer(
                &self.case().expect("a case"),
                now,
                kind,
                "the detail",
                default,
                "the diagnosis",
                "claim 2's note",
            )
            .unwrap();
        }

        fn answered(kind: Kind, default: &str) -> Rig {
            let rig = Rig::new();
            rig.pass();
            assert_eq!(
                rig.sessions(),
                1,
                "positive control: the first pass called the session"
            );
            assert!(
                rig.mail().is_empty() && rig.escalated() == 0,
                "the first pass sends nothing and marks nothing"
            );
            rig.answer(kind, default);
            rig.pass();
            rig
        }
    }

    fn files_for(rig: &Rig, persona: &str) -> usize {
        rig.calls()
            .iter()
            .filter(|c| c.starts_with("work - file") && c.contains(&format!("--for {persona}")))
            .count()
    }

    fn acted_without_mail(rig: &Rig) {
        assert!(
            !rig.mail().contains("Spira: sp-x is stranded"),
            "{}",
            rig.mail()
        );
        assert!(rig.mail().is_empty(), "{}", rig.mail());
        assert_eq!(rig.escalated(), 1);
        assert!(rig.case().is_none(), "the acted case is removed");
        assert!(
            rig.calls()
                .iter()
                .any(|c| c.starts_with("work - note-on sp-x strand diagnosis")),
            "{:?}",
            rig.calls()
        );
    }

    #[test_id(tgmdrzy)]
    #[test]
    fn a_split_verdict_holds_the_item_and_asks_the_concierge_and_files_nothing() {
        let rig = Rig::answered(Kind::Split, "");
        let mail = rig.mail();
        assert_eq!(mail.matches("ARGS send concierge").count(), 1, "{mail}");
        assert!(
            mail.contains("--kind question")
                && mail.contains("--bead sp-x")
                && !mail.contains("--class"),
            "{mail}"
        );
        assert!(!mail.contains("ARGS send operator"), "{mail}");
        assert!(
            rig.calls()
                .iter()
                .any(|c| c == "hold sp-x ask the detail strand"),
            "{:?}",
            rig.calls()
        );
        let filed = rig
            .calls()
            .iter()
            .filter(|c| c.starts_with("work - file"))
            .count();
        assert_eq!(
            filed,
            1,
            "only the diagnosis session is filed: {:?}",
            rig.calls()
        );
        assert_eq!(rig.escalated(), 1);
    }

    #[test_id(tqx2vns)]
    #[test]
    fn a_harness_verdict_files_the_defect_for_skuld_in_the_home_repo_and_sends_no_mail() {
        let rig = Rig::new();
        *rig.store.external_ref.lock().unwrap() = Some("github:o/r#7".into());
        rig.pass();
        rig.answer(Kind::Harness, "");
        rig.pass();
        acted_without_mail(&rig);
        assert_eq!(files_for(&rig, "skuld"), 1);
        assert_eq!(files_for(&rig, "ops"), 0);
        let calls = rig.calls();
        let filed = calls
            .iter()
            .find(|c| c.contains("--for skuld"))
            .expect("the skuld filing");
        assert!(
            filed.starts_with("work - file sp-x ")
                && filed.contains("--repo home-repo --no-issue --body-file -")
                && filed.contains("item: sp-x")
                && filed.contains("the detail")
                && filed.contains("the diagnosis"),
            "{filed}"
        );
    }

    #[test_id(tw5bk3a)]
    #[test]
    fn a_rewrite_verdict_files_the_account_for_skuld_and_sends_no_mail() {
        let rig = Rig::answered(Kind::Rewrite, "");
        acted_without_mail(&rig);
        assert_eq!(files_for(&rig, "skuld"), 1);
        let filed = rig.calls();
        let filed = filed
            .iter()
            .find(|c| c.contains("--for skuld"))
            .expect("the skuld filing");
        assert!(
            filed.contains("--repo fixture-repo --no-issue --body-file -"),
            "{filed}"
        );
    }

    #[test_id(t7wq76m)]
    #[test]
    fn a_rewrite_request_for_an_item_with_an_issue_states_that_issue() {
        let rig = Rig::new();
        *rig.store.external_ref.lock().unwrap() = Some("github:o/r#7".into());
        rig.pass();
        rig.answer(Kind::Rewrite, "");
        rig.pass();
        let filed = rig.calls();
        let filed = filed
            .iter()
            .find(|c| c.contains("--for skuld"))
            .expect("the skuld filing");
        assert!(
            filed.contains("--repo fixture-repo --issue github:o/r#7 --body-file -"),
            "{filed}"
        );
    }

    #[test_id(tn8hc4e)]
    #[test]
    fn a_missing_input_verdict_is_one_operator_question_with_the_diagnosis_and_holds_on_it() {
        let rig = Rig::answered(Kind::MissingInput, "drop it");
        let mail = rig.mail();
        assert_eq!(mail.matches("ARGS send operator").count(), 1, "{mail}");
        assert!(
            mail.contains("--kind question")
                && mail.contains("--default drop it")
                && mail.contains("--bead sp-x"),
            "{mail}"
        );
        assert!(
            mail.contains("the diagnosis") && mail.contains("claim 2's note"),
            "{mail}"
        );
        assert!(mail.contains("## What was read\n"), "{mail}");
        assert!(!mail.contains("Spira: sp-x is stranded"), "{mail}");
        assert!(
            rig.calls()
                .iter()
                .any(|c| c == "hold sp-x ask the detail strand"),
            "{:?}",
            rig.calls()
        );
        assert_eq!(rig.escalated(), 1);
    }

    #[test_id(tj3rv6m)]
    #[test]
    fn a_standing_row_calls_one_session_however_many_passes_look_at_it() {
        let rig = Rig::new();
        rig.pass();
        rig.pass();
        assert_eq!(
            rig.sessions(),
            1,
            "an unanswered session is waited for, not called again"
        );
        rig.answer(Kind::Split, "");
        rig.pass();
        rig.pass();
        assert_eq!(
            rig.sessions(),
            1,
            "a row escalated by its verdict calls no second session"
        );
        assert_eq!(rig.mail().matches("ARGS send concierge").count(), 1);
    }

    #[test_id(tjl4icb)]
    #[test]
    fn an_act_row_whose_fix_did_not_clear_it_is_diagnosed_not_mailed() {
        let rig = Rig::new();
        rig.pass();
        rig.pass_row(Disposition::Act, 1);
        assert_eq!(rig.sessions(), 1);
        assert!(rig.mail().is_empty(), "{}", rig.mail());
        let case = diagnosis::read_case(&rig.case().unwrap()).unwrap();
        assert_eq!(
            case.deadline - case.started,
            137,
            "the configured deadline, not the default"
        );
    }

    #[test_id(te5i9gl)]
    #[test]
    fn a_row_that_clears_before_a_verdict_leaves_no_case_and_a_pending_pass_marks_nothing() {
        let rig = Rig::new();
        rig.pass();
        assert!(
            rig.case().is_some() && rig.escalated() == 0,
            "pending: a case, nothing marked"
        );
        drop_ended(
            &rig.cfg,
            &state::key("spira,plan", "stuck", "sp-x"),
            rig.first.get(),
        );
        assert!(
            rig.case().is_none(),
            "the cleared episode's case is removed"
        );
        rig.first.set(200);
        rig.pass();
        assert_eq!(
            rig.sessions(),
            2,
            "a returning row is a fresh episode with its own session"
        );
    }

    #[test_id(ty7pd2k)]
    #[test]
    fn a_row_with_no_verdict_by_the_deadline_sends_the_alert_with_the_reason_added_once() {
        let rig = Rig::new();
        rig.pass();
        let path = rig.case().unwrap();
        let case = diagnosis::read_case(&path).unwrap();
        diagnosis::write_case(
            &path,
            &Case {
                deadline: 0,
                ..case
            },
        )
        .unwrap();
        rig.pass();
        let mail = rig.mail();
        assert!(
            mail.contains("--subject Spira: sp-x is stranded (stuck)")
                && mail.contains("--kind alert"),
            "{mail}"
        );
        assert!(
            mail.contains(
                "No diagnosis: no verdict by the deadline (137s after the session was called)"
            ),
            "{mail}"
        );
        assert_eq!(rig.escalated(), 1);
        rig.pass();
        assert_eq!(
            rig.mail().matches("ARGS send operator").count(),
            1,
            "the alert is sent once"
        );
        assert_eq!(rig.sessions(), 1);
    }

    #[test_id(tr4wq9h)]
    #[test]
    fn with_the_fallback_off_a_missing_verdict_sends_no_alert_and_marks_nothing() {
        let mut rig = Rig::new();
        rig.cfg.diagnosis_fallback = false;
        rig.pass();
        let path = rig.case().unwrap();
        let case = diagnosis::read_case(&path).unwrap();
        diagnosis::write_case(
            &path,
            &Case {
                deadline: 0,
                ..case
            },
        )
        .unwrap();
        rig.pass();
        assert!(rig.mail().is_empty(), "{}", rig.mail());
        assert_eq!(rig.escalated(), 0);
    }

    #[test_id(tp5ek8d)]
    #[test]
    fn a_session_that_cannot_be_started_and_a_verdict_that_cannot_be_read_each_send_the_alert_saying_so(
    ) {
        let rig = Rig::new();
        rig.pass_through(&Err("no door".into()), Disposition::Escalate, 0);
        assert!(
            rig.mail()
                .contains("No diagnosis: the diagnosing session could not be started: no door"),
            "{}",
            rig.mail()
        );
        assert_eq!(rig.escalated(), 1);

        let rig = Rig::new();
        rig.pass();
        let path = rig.case().unwrap();
        std::fs::write(
            path.to_string_lossy().replace(".case.json", ".answer.json"),
            "{",
        )
        .unwrap();
        rig.pass();
        assert!(
            rig.mail()
                .contains("No diagnosis: the verdict could not be read"),
            "{}",
            rig.mail()
        );
        assert!(rig.case().is_none());
    }

    #[test_id(t6cm1ze)]
    #[test]
    fn only_an_id_with_the_bead_prefix_names_a_bead() {
        assert!(names_a_bead("sp", "sp-x") && names_a_bead("sp", "sp-z3f725.1"));
        assert!(
            !names_a_bead("sp", "gate.worker")
                && !names_a_bead("sp", "-")
                && !names_a_bead("sp", "sp-")
                && !names_a_bead("sp", "spx-1")
        );
    }
}
