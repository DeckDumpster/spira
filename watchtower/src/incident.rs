//! The one seam every check and the sweep use to hand a finding to the intake: the `incident`
//! library, in the calling process. A condition held across passes starts no program.

use ::incident::alarm::Raised;
use ::incident::intake::Env;
use ::incident::real::{RealBd, RealClock, RealMailer};
use spira_pub::report::Reporter;

/// Resolves `$SPIRA_INCIDENT_SH`, falling back to `incident.sh` on PATH — the same
/// `${SPIRA_INCIDENT_SH:-$(command -v incident.sh)}` every bash call site used.
pub fn resolve(env_override: Option<String>) -> Option<String> {
    if let Some(p) = env_override {
        if !p.is_empty() {
            return Some(p);
        }
    }
    which("incident.sh")
}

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

/// True when the resolved path exists and is either executable or readable — the bash's
/// `[ -x "$INC" ] || [ -r "$INC" ]` guard, checked right before a call, never cached.
pub fn is_usable(path: &str) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    mode & 0o111 != 0 || mode & 0o444 != 0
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
pub fn alarm(incident_sh: &str, f: &Finding) -> bool {
    alarm_outcome(incident_sh, f) != AlarmOutcome::Failed
}

/// `alarm`, raised only when the intake would write a note: the intake's own state file says
/// the reference is due. It writes nothing; the intake keeps the file.
pub fn alarm_if_due(incident_sh: &str, run_dir: &std::path::Path, now: i64, f: &Finding) -> bool {
    alarm_if_due_with(run_dir, now, f, |f| alarm(incident_sh, f))
}

fn alarm_if_due_with(run_dir: &std::path::Path, now: i64, f: &Finding, call: impl FnOnce(&Finding) -> bool) -> bool {
    let state = std::fs::read_to_string(run_dir.join("incident-alarms.tsv")).unwrap_or_default();
    let reference = f.reference.clone().unwrap_or_else(|| format!("incident:{}", f.title));
    if !::incident::alarm::decide(&state, &reference, now).0 {
        return true;
    }
    call(f)
}

/// The references the intake holds an alarm for, read from its state file.
pub fn noted(run_dir: &std::path::Path) -> Vec<String> {
    ::incident::alarm::references(&std::fs::read_to_string(run_dir.join("incident-alarms.tsv")).unwrap_or_default())
}

/// Tells the intake (`incident alarm --clear`) that each held reference `ended` picks has
/// ended. A detector calls it only on a positive reading: a probe that could not read ends
/// nothing. Nothing is asked when none is held, and a clear that fails leaves the reference
/// held, for the next pass. False when one failed.
pub fn clear_ended(incident_sh: &str, run_dir: &std::path::Path, ended: impl Fn(&str) -> bool) -> bool {
    clear_ended_with(run_dir, ended, |reference| clear(incident_sh, reference))
}

fn clear_ended_with(run_dir: &std::path::Path, ended: impl Fn(&str) -> bool, mut call: impl FnMut(&str) -> Result<(), String>) -> bool {
    let mut all = true;
    for reference in noted(run_dir).iter().filter(|r| ended(r)) {
        if let Err(e) = call(reference) {
            crate::log::log(&format!("watchtower: {reference} ended but was not cleared: {e}"));
            all = false;
        }
    }
    all
}

/// `incident alarm --clear <reference>`, held by the intake or not.
pub fn clear(_incident_sh: &str, reference: &str) -> Result<(), String> {
    #[cfg(test)]
    if recorder::took(|| recorder::Call::Cleared(reference.to_string())) {
        return Ok(());
    }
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
pub fn alarm_outcome(_incident_sh: &str, f: &Finding) -> AlarmOutcome {
    if let Some(cause) = f.cause.as_deref().filter(|c| crate::ctrl_gate::condition_suspended(c)) {
        crate::log::log(&format!("watchtower: {cause} is suspended in the control plane — not filing {}", f.title));
        return AlarmOutcome::Failed;
    }
    #[cfg(test)]
    if recorder::took(|| recorder::Call::Raised(f.clone())) {
        return AlarmOutcome::Noted;
    }
    let raised = RealBd::from_env().and_then(|bd| {
        ::incident::alarm::raise(&intake_env(f), &Reporter::new("incident"), Some(&bd), &RealMailer, &RealClock, &f.title, f.body.as_bytes())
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

/// A detector's unit test reads what it raised and cleared here instead of from a broker. Per
/// thread, and only once [`recorder::start`] has been called on it.
#[cfg(test)]
pub(crate) mod recorder {
    use super::Finding;
    use std::cell::RefCell;

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum Call {
        Raised(Finding),
        Cleared(String),
    }

    thread_local! {
        static CALLS: RefCell<Option<Vec<Call>>> = const { RefCell::new(None) };
    }

    pub(crate) fn start() {
        CALLS.with(|c| *c.borrow_mut() = Some(Vec::new()));
    }

    pub(crate) fn calls() -> Vec<Call> {
        CALLS.with(|c| c.borrow().clone().expect("recorder::start was not called on this thread"))
    }

    /// Each raise as its reference, priority, title and body.
    pub(crate) fn raised_text() -> String {
        calls()
            .iter()
            .filter_map(|c| match c {
                Call::Raised(f) => Some(format!("{}|{}|{}\n{}\n", f.reference.as_deref().unwrap_or_default(), f.priority, f.title, f.body)),
                Call::Cleared(_) => None,
            })
            .collect()
    }

    pub(super) fn took(call: impl FnOnce() -> Call) -> bool {
        CALLS.with(|c| c.borrow_mut().as_mut().map(|calls| calls.push(call())).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn due_call(state: Option<&str>, reference: &str, now: i64) -> bool {
        let d = testkit::TempDir::new("alarm-if-due");
        if let Some(s) = state {
            std::fs::write(d.path().join("incident-alarms.tsv"), s).unwrap();
        }
        let f = Finding::new("db", "repo", "t", "b").reference(reference);
        let called = std::cell::Cell::new(false);
        alarm_if_due_with(d.path(), now, &f, |_| {
            called.set(true);
            true
        });
        called.get()
    }

    #[test_id(tr5423t)]
    #[test]
    fn a_reference_noted_within_the_reminder_interval_is_not_handed_to_the_intake() {
        let r = ::incident::alarm::REMINDER_S;
        assert!(!due_call(Some("incident:x\t1000\n"), "incident:x", 1000 + r - 1));
        assert!(due_call(Some("incident:x\t1000\n"), "incident:x", 1000 + r));
        assert!(due_call(Some("incident:x\t1000\n"), "incident:y", 1001));
        assert!(due_call(None, "incident:x", 1001));
    }

    #[test_id(tzu6yge)]
    #[test]
    fn every_field_of_a_finding_reaches_the_intake_over_what_it_loaded() {
        let mut env = Env::load();
        env.fenrir_exempt = true;
        let mut f = Finding::new("a-db", "a-repo", "t", "b").priority(4).reference("incident:r").cause("a cause!").delivers_action();
        (f.incident_type, f.actor, f.fenrir_exempt) = ("chore".into(), "an-actor".into(), false);

        set_finding(&mut env, &f);

        assert_eq!((env.db.as_deref(), env.repo.as_deref(), env.actor.as_deref()), (Some("a-db"), Some("a-repo"), Some("an-actor")));
        assert_eq!((env.kind.as_str(), env.priority.as_str(), env.fenrir_exempt), ("chore", "4", false));
        assert_eq!((env.reference.as_deref(), env.cause.as_str(), env.delivers_pref.as_deref()), (Some("incident:r"), "a-cause", Some("action")));
        set_finding(&mut env, &Finding::new("", "", "t", "b"));
        assert_eq!((env.db, env.repo, env.reference), (None, None, None), "an empty field is unset, never an empty name");
    }

    /// The scar, reproduced: lib.sh ships non-executable in a release (`-r--r--r--`), and
    /// this must still be found — `which` is used to LOCATE the file, never to run it
    /// directly.
    #[test_id(tksldr6)]
    #[test]
    fn which_finds_a_non_executable_regular_file_on_path() {
        let d = testkit::TempDir::new("wt-which-nonexec");
        let target = d.join("lib.sh");
        std::fs::write(&target, "# not executable\n").unwrap();
        let mut perms = std::fs::metadata(&target).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o444);
        std::fs::set_permissions(&target, perms).unwrap();

        let found = which_in("lib.sh", &format!("does/not/exist:{}", d.display()));
        assert_eq!(found, Some(target.to_string_lossy().into_owned()));
    }

    #[test_id(teqi609)]
    #[test]
    fn which_returns_none_when_not_on_any_path_entry() {
        let found = which_in("definitely-not-a-real-tool-name.sh", "does/not/exist:/also/not/here");
        assert_eq!(found, None);
    }

    #[test_id(ttn3rr5)]
    #[test]
    fn resolve_prefers_the_override() {
        assert_eq!(
            resolve(Some("x/incident.sh".to_string())),
            Some("x/incident.sh".to_string())
        );
    }

    #[test_id(tr27qsn)]
    #[test]
    fn resolve_falls_back_to_path_lookup_when_override_is_empty() {
        // An empty override (unset env var) must not short-circuit to Some("").
        let r = resolve(Some(String::new()));
        assert_ne!(r, Some(String::new()));
    }

    #[test_id(tbd2q25)]
    #[test]
    fn is_usable_true_for_a_readable_file() {
        let d = testkit::TempDir::new("wt-inc");
        let p = d.join("inc.sh");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        assert!(is_usable(p.to_str().unwrap()));
    }

    #[test_id(tkc543a)]
    #[test]
    fn is_usable_false_for_a_missing_path() {
        assert!(!is_usable("does/not/exist/incident.sh"));
    }

    #[test_id(teul6ln)]
    #[test]
    fn only_a_held_reference_that_ended_is_cleared_and_a_failed_clear_is_said() {
        let d = testkit::TempDir::new("wt-clear-ended");
        std::fs::write(d.join("incident-alarms.tsv"), "incident:a\t1\t1\ta\nincident:b\t1\t1\tb\n").unwrap();
        let mut asked = Vec::new();
        let mut ask = |ended: &str, answer: Result<(), String>| {
            clear_ended_with(d.path(), |r| r == ended, |r| {
                asked.push(r.to_string());
                answer.clone()
            })
        };
        assert!(ask("incident:never-held", Ok(())));
        assert!(ask("incident:b", Ok(())));
        assert!(!ask("incident:a", Err("broker down".into())));
        assert_eq!(asked, ["incident:b", "incident:a"], "nothing is started for a reference the intake does not hold");
    }
}
