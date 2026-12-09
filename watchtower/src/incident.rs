//! The one seam every check and the sweep use to hand a finding to the intake: the `incident`
//! library, in the calling process. A condition held across passes starts no program.

use ::incident::alarm::Raised;
use ::incident::intake::Env;
use ::incident::real::{RealBd, RealClock, RealMailer};
use spira_pub::report::Reporter;

/// A `$PATH` search for `name`, first match wins — the bash's `command -v <name>`, but done
/// directly rather than shelled out. Scar: `sh -c 'command -v lib.sh'` resolves to `dash` on
/// this host, and dash's PATH search for `command -v` skips a regular file with no
/// executable bit — lib.sh ships `-r--r--r--` in a release, so every caller that only needs
/// to *find* it (never to run it directly — it is always `. sourced` or invoked via `bash
/// <path>`) silently got `None` and every seam built on it failed closed with no error.
/// bash's own `command -v` tolerates this; dash's does not. Searching `$PATH` ourselves
/// needs no shell and is the same answer regardless of which `/bin/sh` a host points at.
pub fn which(name: &str) -> Option<String> {
    which_in(name, &std::env::var("PATH").ok()?)
}

fn which_in(name: &str, path: &str) -> Option<String> {
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = std::path::Path::new(dir).join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub db: String,
    pub incident_type: String,
    pub priority: u32,
    pub actor: String,
    pub fenrir_exempt: bool,
    pub repo: String,
    pub reference: Option<String>,
    pub cause: Option<String>,
    pub delivers_action: bool,
    pub title: String,
    pub body: String,
}

impl Finding {
    pub fn new(db: &str, repo: &str, title: &str, body: &str) -> Self {
        Finding {
            db: db.to_string(),
            incident_type: "task".to_string(),
            priority: 2,
            actor: "watchtower".to_string(),
            fenrir_exempt: true,
            repo: repo.to_string(),
            reference: None,
            cause: None,
            delivers_action: false,
            title: title.to_string(),
            body: body.to_string(),
        }
    }
    pub fn priority(mut self, p: u32) -> Self {
        self.priority = p;
        self
    }
    pub fn reference(mut self, r: impl Into<String>) -> Self {
        self.reference = Some(r.into());
        self
    }
    pub fn cause(mut self, c: impl Into<String>) -> Self {
        self.cause = Some(c.into());
        self
    }
    pub fn delivers_action(mut self) -> Self {
        self.delivers_action = true;
        self
    }
}

/// Holds a detector's condition on its alarm topic (`incident alarm`), never a bead.
pub fn alarm(f: &Finding) -> bool {
    alarm_outcome(f) != AlarmOutcome::Failed
}

/// `alarm_outcome`, asked only when the intake would write a note: the intake's own state file
/// says the reference is due, and one not due is `Deduped`. It writes nothing; the intake keeps
/// the file.
pub fn alarm_if_due(run_dir: &std::path::Path, now: i64, f: &Finding) -> AlarmOutcome {
    alarm_if_due_with(run_dir, now, f, alarm_outcome)
}

fn alarm_if_due_with(
    run_dir: &std::path::Path,
    now: i64,
    f: &Finding,
    call: impl FnOnce(&Finding) -> AlarmOutcome,
) -> AlarmOutcome {
    let state = std::fs::read_to_string(run_dir.join("incident-alarms.tsv")).unwrap_or_default();
    let reference = f
        .reference
        .clone()
        .unwrap_or_else(|| format!("incident:{}", f.title));
    if !::incident::alarm::decide(&state, &reference, now).0 {
        return AlarmOutcome::Deduped;
    }
    call(f)
}

/// The references the intake holds an alarm for, read from its state file.
pub fn noted(run_dir: &std::path::Path) -> Vec<String> {
    ::incident::alarm::references(
        &std::fs::read_to_string(run_dir.join("incident-alarms.tsv")).unwrap_or_default(),
    )
}

/// Tells the intake (`incident alarm --clear`) that each held reference `ended` picks has
/// ended. A detector calls it only on a positive reading: a probe that could not read ends
/// nothing. Nothing is asked when none is held, and a clear that fails leaves the reference
/// held, for the next pass. False when one failed.
pub fn clear_ended(run_dir: &std::path::Path, ended: impl Fn(&str) -> bool) -> bool {
    clear_ended_with(run_dir, ended, clear)
}

fn clear_ended_with(
    run_dir: &std::path::Path,
    ended: impl Fn(&str) -> bool,
    mut call: impl FnMut(&str) -> Result<(), String>,
) -> bool {
    let mut all = true;
    for reference in noted(run_dir).iter().filter(|r| ended(r)) {
        if let Err(e) = call(reference) {
            crate::log::log(&format!(
                "watchtower: {reference} ended but was not cleared: {e}"
            ));
            all = false;
        }
    }
    all
}

/// `incident alarm --clear <reference>`, held by the intake or not.
pub fn clear(reference: &str) -> Result<(), String> {
    ::incident::alarm::clear_held(&Env::load(), &Reporter::new("incident"), reference)
}

#[derive(Debug, PartialEq)]
pub enum AlarmOutcome {
    Noted,
    Deduped,
    Failed,
}

/// `alarm`, reporting whether the condition was newly noted or was already noted within the
/// reminder interval.
pub fn alarm_outcome(f: &Finding) -> AlarmOutcome {
    if let Some(cause) = f
        .cause
        .as_deref()
        .filter(|c| crate::ctrl_gate::condition_suspended(c))
    {
        crate::log::log(&format!(
            "watchtower: {cause} is suspended in the control plane — not filing {}",
            f.title
        ));
        return AlarmOutcome::Failed;
    }
    let raised = RealBd::from_env().and_then(|bd| {
        ::incident::alarm::raise(
            &intake_env(f),
            &Reporter::new("incident"),
            Some(&bd),
            &RealMailer,
            &RealClock,
            &f.title,
            f.body.as_bytes(),
        )
    });
    match raised {
        Ok(Raised::Noted) => AlarmOutcome::Noted,
        Ok(Raised::Deduped) => AlarmOutcome::Deduped,
        Err(e) => {
            crate::log::log(&format!("watchtower: not filing {}: {e}", f.title));
            AlarmOutcome::Failed
        }
    }
}

/// The intake's configured environment with the finding's own fields over it.
fn intake_env(f: &Finding) -> Env {
    let mut env = Env::load();
    set_finding(&mut env, f);
    env
}

fn set_finding(env: &mut Env, f: &Finding) {
    let given = |s: &str| (!s.is_empty()).then(|| s.to_string());
    env.db = given(&f.db);
    env.kind = f.incident_type.clone();
    env.priority = f.priority.to_string();
    env.actor = given(&f.actor);
    env.fenrir_exempt = f.fenrir_exempt;
    env.repo = given(&f.repo);
    env.reference = f.reference.as_deref().and_then(given);
    env.cause = ::incident::decide::sanitize_cause(f.cause.as_deref().unwrap_or_default());
    if f.delivers_action {
        env.delivers_pref = Some("action".to_string());
    }
}
