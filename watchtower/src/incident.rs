//! The one seam every check and the sweep use to hand a finding to `incident.sh` — out of
//! this bead's scope (DESIGN.md §3), called exactly as the bash called it: `bash <inc> file
//! <title> -` with the body on stdin and the same `SPIRA_INCIDENT_*` environment.

use std::io::Write;
use std::process::Stdio;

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

/// Hands a detector's condition to the Concierge inbox as one deduplicated note
/// (`incident.sh alarm`), never a bead. 
pub fn alarm(incident_sh: &str, f: &Finding) -> bool {
    run_verb(incident_sh, "alarm", f).is_some()
}

/// `alarm`, started only when the intake would write a note: the intake's own state file says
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

/// Tells the intake (`incident.sh alarm --clear`) that each held reference `ended` picks has
/// ended. A detector calls it only on a positive reading: a probe that could not read ends
/// nothing. Nothing is started when none is held, and a clear that fails leaves the reference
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

/// `incident.sh alarm --clear <reference>`, held by the intake or not.
pub fn clear(incident_sh: &str, reference: &str) -> Result<(), String> {
    if !is_usable(incident_sh) {
        return Err(format!("{incident_sh} is not readable"));
    }
    // FORK-EDGE: the same shim `run_verb` runs
    let mut cmd = spira_config::bounded::bounded("bash");
    cmd.envs(spira_config::release_env::child_path_env_for_process().map_err(|e| e.to_string())?);
    let status = cmd.arg(incident_sh).args(["alarm", "--clear", reference]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|e| e.to_string())?;
    status.success().then_some(()).ok_or_else(|| format!("incident alarm --clear: {status}"))
}

#[derive(Debug, PartialEq)]
pub enum AlarmOutcome {
    Noted,
    Deduped,
    Failed,
}

/// `alarm`, reporting whether a new inbox note was written or the condition was already
/// noted within the reminder interval.
pub fn alarm_outcome(incident_sh: &str, f: &Finding) -> AlarmOutcome {
    match run_verb(incident_sh, "alarm", f) {
        None => AlarmOutcome::Failed,
        Some(out) if out.trim() == "deduped" => AlarmOutcome::Deduped,
        Some(_) => AlarmOutcome::Noted,
    }
}

fn run_verb(incident_sh: &str, verb: &str, f: &Finding) -> Option<String> {
    if let Some(cause) = f.cause.as_deref().filter(|c| crate::ctrl_gate::condition_suspended(c)) {
        crate::log::log(&format!("watchtower: {cause} is suspended in the control plane — not filing {}", f.title));
        return None;
    }
    // FORK-EDGE: needs incident::intake's alarm entry taking a Finding's fields explicitly (cmd_alarm is binary-private; file_payload has no alarm and reads type/priority/ref/cause from process env); bash only runs the incident.sh shim
    let mut cmd = spira_config::bounded::bounded("bash");
    cmd.envs(match spira_config::release_env::child_path_env_for_process() {
        Ok(e) => e,
        Err(e) => {
            crate::log::log(&format!("watchtower: not filing {}: {e}", f.title));
            return None;
        }
    });
    cmd.arg(incident_sh).arg(verb).arg(&f.title).arg("-");
    cmd.env("SPIRA_DB", &f.db);
    cmd.env("SPIRA_INCIDENT_TYPE", &f.incident_type);
    cmd.env("SPIRA_INCIDENT_PRIORITY", f.priority.to_string());
    cmd.env("SPIRA_INCIDENT_ACTOR", &f.actor);
    if f.fenrir_exempt {
        cmd.env("SPIRA_FENRIR_EXEMPT", "1");
    }
    cmd.env("SPIRA_INCIDENT_REPO", &f.repo);
    if let Some(r) = &f.reference {
        cmd.env("SPIRA_INCIDENT_REF", r);
    }
    if let Some(c) = &f.cause {
        cmd.env("SPIRA_INCIDENT_CAUSE", c);
    }
    if f.delivers_action {
        cmd.env("SPIRA_INCIDENT_DELIVERS", "action");
    }
    let child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return None,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(f.body.as_bytes());
    }
    let out = child.wait_with_output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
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
