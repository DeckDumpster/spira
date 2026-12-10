use std::path::Path;

use crate::effects::Standing;
use deciders::hold_sweep::{
    stem, Answer, CaseCall, CaseOp, CaseState, CaseView, Filing, Observed, Record, Start, Sweep,
    VerdictKind,
};
use reconciler::hold_sweep::{Filing as Bead, FilingKind};
use spira_config::hold_diagnosis::{self as diagnosis, Case, Kind};
use spira_store::history::{claims_of, history_lines};

/// What an earlier release kept of the sweep, in a file under the run directory.
const STATE_FILE: &str = "hold-sweep.json";
const CASE_SUFFIX: &str = ".case.json";

fn verdict_kind(k: Kind) -> VerdictKind {
    match k {
        Kind::Split => VerdictKind::Split,
        Kind::MissingInput => VerdictKind::MissingInput,
        Kind::Harness => VerdictKind::Harness,
        Kind::Rewrite => VerdictKind::Rewrite,
    }
}

fn view_of(path: &Path) -> CaseView {
    let case = diagnosis::read_case(path).map(|c| CaseState {
        session: c.session,
        deadline: c.deadline,
        done: c.done,
    });
    let answer = match &case {
        Ok(_) => diagnosis::read_answer(path).map(|a| {
            a.map(|a| Answer {
                kind: verdict_kind(a.kind),
                detail: a.detail,
                default: a.default,
                diagnosis: a.diagnosis,
                evidence: a.evidence,
            })
        }),
        Err(_) => Ok(None),
    };
    CaseView { case, answer }
}

fn names_under(dir: &Path, wanted: impl Fn(&Path) -> Option<String>) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| wanted(&e.path()))
        .collect();
    names.sort();
    names
}

impl Standing<'_> {
    fn hold_sweep_config(&self, at_secs: u64) -> Result<::reconciler::Config, String> {
        self.standing_config(at_secs)
    }

    /// What the sweep decides from besides the store: whether the world is halted, the cases and
    /// answers of diagnosing agents, the mailboxes, and the state an earlier release kept.
    pub fn hold_sweep_observe(&self) -> Result<String, String> {
        let run = &self.world.run_dir;
        if let Some(why) = ::reconciler::held_in(run) {
            self.log_line(&why);
            return serde_json::to_string(&Observed {
                halted: true,
                ..Observed::default()
            })
            .map_err(|e| e.to_string());
        }
        let cases = names_under(&diagnosis::dir(run), |p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            name.ends_with(CASE_SUFFIX).then_some(name)
        })
        .into_iter()
        .map(|name| {
            let path = diagnosis::dir(run).join(&name);
            (name.trim_end_matches(CASE_SUFFIX).to_string(), view_of(&path))
        })
        .collect();
        let seed: Option<Sweep> = std::fs::read_to_string(run.join(STATE_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let mailboxes = names_under(&self.world.mail, |p| {
            p.join("new")
                .is_dir()
                .then(|| p.file_name().map(|n| n.to_string_lossy().into_owned()))?
        });
        serde_json::to_string(&Observed {
            halted: false,
            seed,
            mailboxes,
            cases,
        })
        .map_err(|e| e.to_string())
    }

    /// Writes the diagnosis case of a hold, files the bead that calls the session, and records its
    /// number in the case; the answer is the session's bead.
    pub fn hold_sweep_start(&self, input: &str) -> Result<String, String> {
        let s: Start = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let cfg = self.hold_sweep_config(s.now)?;
        let run = &self.world.run_dir;
        let (bead, trigger, id) = (&s.case.bead, &s.case.trigger, &s.case.id);
        let path = diagnosis::case_path(run, bead, trigger, id);
        let case = Case {
            kind: diagnosis::CASE_KIND.into(),
            bead: bead.clone(),
            repo: s.repo.clone(),
            trigger: trigger.clone(),
            id: id.clone(),
            started: s.now,
            deadline: s.deadline,
            reason: s.reason.clone(),
            transcript: run.join(format!("{bead}.log")).display().to_string(),
            claims: claims_of(&s.history, s.breaker)?,
            history: history_lines(&s.history),
            session: String::new(),
            done: Vec::new(),
        };
        diagnosis::write_case(&path, &case)?;
        let title = format!("diagnose {bead} held by its {trigger}");
        let body = format!(
            "{bead} is held ({trigger}). Read its failed claims' notes and transcripts and its lifecycle history, and say which of four things is true: the item must be split, an input is missing, the harness has a defect, or the item is wrongly written.\n\nspec: {}\nKind: {}\nDeadline: unix {}; an answer after it is not read.\nRead the case with `work mender hold read <spec>`. Answer once with `work mender hold verdict <spec> split|missing-input|harness|rewrite --detail <the split | the question | the defect | what the item gets wrong> [--default <what happens if nobody answers; missing-input only>] --evidence <what you relied on>`, the diagnosis on stdin.\n",
            path.display(),
            diagnosis::CASE_KIND,
            s.deadline
        );
        let reference = format!("hold-diagnosis:{bead}:{trigger}:{id}");
        let labels = [cfg.scope_label.as_str(), cfg.warden_label.as_str()]
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        let session = cfg
            .file_bead(&Bead {
                kind: FilingKind::Diagnosis {
                    labels: &labels,
                    reference: &reference,
                },
                title: &title,
                body: &body,
                repo: &s.repo,
            })
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&path);
            })?;
        diagnosis::write_case(
            &path,
            &Case {
                session: session.clone(),
                ..case
            },
        )?;
        Ok(session)
    }

    /// Records a step of a case's act as taken, or removes the case and its answer.
    pub fn hold_sweep_case(&self, input: &str) -> Result<String, String> {
        let call: CaseCall = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let path = diagnosis::case_path(
            &self.world.run_dir,
            &call.case.bead,
            &call.case.trigger,
            &call.case.id,
        );
        match call.op {
            CaseOp::Close => {
                diagnosis::remove(&path);
                Ok(stem(&call.case.bead, &call.case.trigger, &call.case.id))
            }
            CaseOp::Mark(step) => {
                diagnosis::once(&path, &step, || Ok(()))?;
                Ok(step)
            }
        }
    }

    /// Files a bead through the incident intake.
    pub fn hold_sweep_file(&self, input: &str) -> Result<String, String> {
        let f: Filing = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.hold_sweep_config(at)?.file_bead(&Bead {
            kind: FilingKind::Incident {
                reference: &f.reference,
            },
            title: &f.title,
            body: &f.body,
            repo: &f.repo,
        })
    }

    pub fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let rec: Record = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let endpoint = r
            .values
            .get("SPIRA_METRICS_ENDPOINT")
            .cloned()
            .filter(|e| !e.trim().is_empty());
        let store = tsd::store::Pusher::new(endpoint);
        let now_iso = reconciler_engine::clock::iso_of(rec.at / 1000);
        let release = ::reconciler::release_of(&r.home);
        for e in &rec.events {
            reconciler_engine::effect::append_event(
                &store,
                &reconciler_engine::effect::RemedyEvent {
                    ts: &now_iso,
                    event: &e.event,
                    kind: reconciler_engine::effect::kind_of(&e.key),
                    key: &e.key,
                    action: &e.action,
                    metric: "gap",
                    before: 1.0,
                    after: None,
                    release: &release,
                },
            );
        }
        rec.log.iter().for_each(|l| self.log_line(l));
        Ok(format!("{} events", rec.events.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(session: &str) -> Case {
        Case {
            kind: diagnosis::CASE_KIND.into(),
            bead: "sp-x".into(),
            repo: "spira".into(),
            trigger: "breaker".into(),
            id: "7".into(),
            started: 1,
            deadline: 900,
            reason: "r".into(),
            transcript: String::new(),
            claims: vec![],
            history: String::new(),
            session: session.into(),
            done: vec!["note".into()],
        }
    }

    #[test_id(tf74pxt)]
    #[test]
    fn a_case_file_is_viewed_with_its_session_and_marks_and_no_answer_yet() {
        let dir = testkit::TempDir::new("hold-sweep-view");
        let path = diagnosis::case_path(dir.path(), "sp-x", "breaker", "7");
        diagnosis::write_case(&path, &case("sp-diag")).unwrap();
        let view = view_of(&path);
        assert_eq!(
            view.case,
            Ok(CaseState {
                session: "sp-diag".into(),
                deadline: 900,
                done: vec!["note".into()]
            })
        );
        assert_eq!(view.answer, Ok(None));
    }

    #[test_id(t5hdzws)]
    #[test]
    fn a_case_file_that_is_not_a_case_is_viewed_as_unreadable_with_no_answer_sought() {
        let dir = testkit::TempDir::new("hold-sweep-junk");
        let path = diagnosis::case_path(dir.path(), "sp-x", "breaker", "7");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{").unwrap();
        let view = view_of(&path);
        assert!(view.case.unwrap_err().contains("not a hold-diagnosis case"));
        assert_eq!(view.answer, Ok(None));
    }

    #[test_id(t5frzx3)]
    #[test]
    fn names_under_lists_what_the_filter_names_in_order_and_nothing_for_a_missing_directory() {
        let dir = testkit::TempDir::new("hold-sweep-names");
        for n in ["b.case.json", "a.case.json", "c.txt"] {
            std::fs::write(dir.path().join(n), "").unwrap();
        }
        let names = names_under(dir.path(), |p| {
            let n = p.file_name()?.to_string_lossy().into_owned();
            n.ends_with(CASE_SUFFIX).then_some(n)
        });
        assert_eq!(names, ["a.case.json", "b.case.json"]);
        assert!(names_under(&dir.path().join("absent"), |_| Some(String::new())).is_empty());
    }
}
