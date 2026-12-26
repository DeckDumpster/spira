//! `rotate`: replace the Concierge with a fresh session, losing nothing that matters.
//!
//! The outer call checks, writes the handoff and starts the rotation as a unit of its own, then
//! returns: a rotation run inside the session it stops dies with it. The unit stops the old
//! session, archives its id, starts the new one with the handoff as its opening prompt, reopens
//! the cockpit and waits for the new session to confirm.

use std::time::Instant;

use super::conf::SESSION_SCOPE;
use super::handoff;
use super::ports::{Cmd, ConciergePane, Ctx, Detached};
use super::provider::Provider;
use super::record::{self, Event, Outcome, Record};
use super::transcript;
use super::up::heal;

/// The programs that drive rounds; one of them in the session's scope dies with the session.
pub const ROUND_PROGRAMS: [&str; 5] = [
    "round-vm",
    "landing-pass",
    "batcher",
    "batcher-cut",
    "gate-worker",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RotateArgs {
    pub force: bool,
    pub dry_run: bool,
    pub in_unit: bool,
    /// The registered profile to rotate; none is the built-in Claude Concierge.
    pub profile: Option<String>,
    /// The caller's key for this rotation: replaying it finds the operation it started.
    pub request: Option<String>,
    /// The operation a rotation unit carries out (set by the outer call, not by an operator).
    pub operation: Option<String>,
}

/// The operation this unit carries out; one run by hand, with none named, starts its own.
pub(super) fn begun(x: &mut Ctx, a: &RotateArgs) -> String {
    if let Some(id) = &a.operation {
        return id.clone();
    }
    let id = record::new_id(x.conf, (x.host.now_unix)());
    let _ = record::append(
        x.conf,
        &Record {
            id: id.clone(),
            event: Event::Start,
            at: (x.host.now_unix)(),
            outcome: None,
            detail: String::new(),
            generation: generation(x),
            request: None,
        },
    );
    id
}

pub(super) fn say(x: &mut Ctx, line: &str) {
    let ts = record::utc((x.host.now_unix)());
    x.term.out(&format!("{ts} rotate: {line}"));
}

pub(super) fn alert(x: &mut Ctx, subject: &str, body: &str) {
    // FORK-EDGE: the mail library has no send entry point that takes the operator-considered marker.
    let mut cmd = Cmd::new(
        x.conf.bin("mail"),
        &[
            "send",
            "operator",
            "--from",
            "Concierge <concierge@spira>",
            "--subject",
            subject,
            "--kind",
            "alert",
        ],
        x.deadlines.program,
    );
    cmd.stdin = Some(format!("## Alert\n\n{body}\n"));
    cmd.env = vec![(
        mail::env::OPERATOR_CONSIDERED_ENV.into(),
        "a failed Concierge rotation can leave the operator without a session; only the operator can open it".into(),
    )];
    if !x.host.cmds.run(&cmd).ok() {
        say(x, &format!("WARN: could not mail the operator: {subject}"));
    }
}

pub(super) fn finish(x: &mut Ctx, id: &str, outcome: Outcome, detail: &str) {
    let r = Record {
        id: id.into(),
        event: Event::End,
        at: (x.host.now_unix)(),
        outcome: Some(outcome),
        detail: detail.into(),
        generation: None,
        request: None,
    };
    if let Err(e) = record::append(x.conf, &r) {
        say(x, &format!("WARN: rotation record not written: {e}"));
    }
}

/// The round programs running in the session's scope, as `pid comm`.
fn round_work(x: &Ctx) -> Result<Vec<String>, String> {
    Ok(x.host
        .sysd
        .processes(SESSION_SCOPE)?
        .into_iter()
        .filter(|p| ROUND_PROGRAMS.contains(&p.comm.as_str()))
        .map(|p| format!("pid {}  {}", p.pid, p.comm))
        .collect())
}

/// The running session's process; an error when there may be one and it cannot be named.
fn session_pid(x: &Ctx) -> Result<Option<u32>, String> {
    let held = x
        .host
        .sysd
        .processes(SESSION_SCOPE)
        .map_err(|e| format!("the processes of {SESSION_SCOPE} cannot be read: {e}"))?;
    match held.into_iter().find(|p| p.comm == "claude") {
        Some(p) => Ok(Some(p.pid)),
        None if x.host.panes.concierge()? == ConciergePane::Live => Err(format!(
            "the Concierge's tmux pane is live, but {SESSION_SCOPE} holds no claude"
        )),
        None => Ok(None),
    }
}

fn old_model(x: &Ctx, id: &str) -> String {
    x.concierge_sh(&["_session-model", id])
        .stdout
        .trim()
        .to_string()
}

pub fn rotate(x: &mut Ctx, a: &RotateArgs) -> i32 {
    rotate_op(x, a).0
}

/// The generation a rotation replaces: the id of the conversation now current.
fn generation(x: &Ctx) -> Option<String> {
    match x.conf.registered() {
        None => x.conf.recorded_session().map(|(id, _)| id),
        Some(p) => Provider { profile: p }
            .identity(x)
            .ok()
            .and_then(|i| i.session),
    }
}

fn busy(x: &Ctx) -> Result<Vec<String>, String> {
    match x.conf.registered() {
        None => round_work(x),
        Some(p) => Provider { profile: p }.status(x).map(|s| s.busy),
    }
}

/// Holds the profile's rotation lock until dropped: the handoff and the start of its unit are one step.
struct Lock {
    _held: std::fs::File,
}

impl Lock {
    fn take(x: &Ctx) -> Option<Lock> {
        use std::os::fd::AsRawFd;
        let path = x.conf.rotation_lock();
        std::fs::create_dir_all(path.parent()?).ok()?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .ok()?;
        (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(Lock { _held: f })
    }
}

/// A rotation already recorded for this call: said, and not started again.
fn known(x: &mut Ctx, l: &record::Last, how: &str) {
    match &l.ended {
        None => say(
            x,
            &format!("{how} rotation {} is in flight; following it", l.id),
        ),
        Some((_, o, d)) => say(
            x,
            &format!(
                "{how} rotation {} already ended: {}{}{d}",
                l.id,
                super::status::outcome_word(*o),
                if d.is_empty() { "" } else { " — " },
            ),
        ),
    }
}

/// [`rotate`], and the operation it started or joined.
pub fn rotate_op(x: &mut Ctx, a: &RotateArgs) -> (i32, Option<String>) {
    if a.in_unit {
        let code = if x.conf.profile.is_empty() {
            in_unit(x, a)
        } else {
            super::profiles::in_unit(x, a)
        };
        return (code, a.operation.clone());
    }
    let unit = x.conf.rotation_unit();
    let Some(_lock) = Lock::take(x) else {
        x.term.err("ensure-cockpit rotate: REFUSED: the rotation lock could not be taken; two rotations of one session must not run at once");
        return (1, None);
    };
    let running = |x: &Ctx| {
        matches!(
            x.host.sysd.state(&unit),
            Ok(super::ports::UnitState::Active | super::ports::UnitState::Activating)
        )
    };
    let replay = a
        .request
        .as_deref()
        .and_then(|k| record::by_request(x.conf, k))
        .filter(|l| l.ended.is_some() || running(x));
    if let Some(l) = replay {
        known(x, &l, "the request's");
        return (0, Some(l.id));
    }
    match busy(x) {
        Ok(work) if !work.is_empty() => {
            x.term.err("ensure-cockpit rotate: REFUSED: round work runs inside the Concierge session and would die with it:");
            for w in &work {
                x.term.err(&format!("  {w}"));
            }
            if !a.force {
                x.term.err("ensure-cockpit rotate: finish it or start it as its own unit, or re-run with --force to rotate anyway (exit 1 without it)");
                return (1, None);
            }
            x.term.err("--force given: proceeding anyway");
        }
        Ok(_) => {}
        Err(e) => say(
            x,
            &format!("no live Concierge session read ({e}); nothing to protect"),
        ),
    }

    if let Ok(s) = x.host.sysd.state(&unit) {
        if matches!(
            s,
            super::ports::UnitState::Active | super::ports::UnitState::Activating
        ) {
            if let Some(l) = record::last(x.conf).filter(|l| l.ended.is_none()) {
                known(x, &l, "the");
                return (0, Some(l.id));
            }
            x.term.err(&format!(
                "ensure-cockpit rotate: REFUSED: a rotation is already in flight ({unit})"
            ));
            return (1, None);
        }
    }

    let handoff = match handoff::write(x) {
        Ok(p) => p,
        Err(e) => {
            x.term.err(&format!("ensure-cockpit rotate: REFUSED: the handoff could not be written ({e}); not stopping a session without one"));
            return (1, None);
        }
    };
    say(x, &format!("handoff written to {}", handoff.display()));

    if a.dry_run && !x.conf.profile.is_empty() {
        say(
            x,
            &format!(
                "dry run: would stop profile {}, start a fresh conversation with the handoff, show it in the profile's pane and wait for its confirmation",
                x.conf.profile
            ),
        );
        return (0, None);
    }
    if a.dry_run {
        let model = x
            .conf
            .recorded_session()
            .map(|(id, _)| old_model(x, &id))
            .unwrap_or_default();
        let model = if model.is_empty() {
            "the persona's model".to_string()
        } else {
            model
        };
        say(
            x,
            &format!(
                "dry run: would stop the session, archive {}, start fresh on {model} with the handoff as its opening prompt, reopen the cockpit and wait for its confirmation",
                x.conf.session_record().display()
            ),
        );
        return (0, None);
    }

    let op = record::new_id(x.conf, (x.host.now_unix)());
    let started = record::append(
        x.conf,
        &Record {
            id: op.clone(),
            event: Event::Start,
            at: (x.host.now_unix)(),
            outcome: None,
            detail: String::new(),
            generation: generation(x),
            request: a.request.clone(),
        },
    );
    if let Err(e) = started {
        x.term.err(&format!(
            "ensure-cockpit rotate: REFUSED: the rotation record could not be written ({e}); an operation nobody can find again is not started"
        ));
        return (1, None);
    }
    let mut argv = vec![
        x.conf.bin("ensure-cockpit").display().to_string(),
        "rotate".into(),
        "--in-unit".into(),
        "--operation".into(),
        op.clone(),
    ];
    if !x.conf.profile.is_empty() {
        argv.extend(["--profile".into(), x.conf.profile.clone()]);
    }
    if a.force {
        argv.push("--force".into());
    }
    let mut env: Vec<(String, String)> = [
        "HOME",
        "PATH",
        spira_config::RELEASE_ENV,
        spira_config::process::TOML_ENV,
    ]
    .iter()
    .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
    .collect();
    env.retain(|(_, v)| !v.is_empty());
    let spec = Detached {
        argv,
        env,
        cwd: x.conf.run.clone(),
        log: x.conf.rotation_log(),
    };
    if let Some(dir) = spec.log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match x.host.sysd.start_detached(&unit, &spec) {
        Ok(()) => {
            x.term.out(&format!(
                "rotating the Concierge session in {unit}; progress in {}",
                spec.log.display()
            ));
            (0, Some(op))
        }
        Err(e) => {
            x.term.err(&format!(
                "ensure-cockpit rotate: could not start {unit}: {e}"
            ));
            finish(
                x,
                &op,
                Outcome::Failed,
                &format!("could not start {unit}: {e}"),
            );
            (1, None)
        }
    }
}

fn in_unit(x: &mut Ctx, a: &RotateArgs) -> i32 {
    let id = begun(x, a);
    say(x, "starting");
    let old = x.conf.recorded_session().map(|(sid, _)| sid);
    let model = old
        .as_deref()
        .map(|sid| old_model(x, sid))
        .unwrap_or_default();
    say(
        x,
        &format!(
            "old session {} was running {}",
            old.as_deref().unwrap_or("unknown"),
            if model.is_empty() {
                "no recorded model, so the persona model is used"
            } else {
                &model
            }
        ),
    );

    let running = match session_pid(x) {
        Ok(pid) => pid,
        Err(why) => {
            say(x, &format!("REFUSED: {why}"));
            finish(x, &id, Outcome::Refused, &why);
            alert(x, "Concierge rotation REFUSED", &why);
            return 1;
        }
    };
    if let Some(pid) = running {
        let stop = x.concierge_sh(&["stop"]);
        if !stop.ok() {
            let why = format!("concierge.sh stop failed: {}", stop.text().trim());
            say(x, &format!("REFUSED: {why}"));
            finish(x, &id, Outcome::Refused, &why);
            alert(x, "Concierge rotation REFUSED", &why);
            return 1;
        }
        if !x.host.events.pid_gone(pid, x.deadlines.old_session_gone) {
            let why = format!(
                "old session pid {pid} still running {} s after stop; not starting a second one",
                x.deadlines.old_session_gone.as_secs()
            );
            say(x, &format!("REFUSED: {why}"));
            finish(x, &id, Outcome::Failed, &why);
            alert(x, "Concierge rotation FAILED", &why);
            return 1;
        }
        say(x, &format!("old session pid {pid} has exited"));
    }

    let retired = x.conf.run.join(format!("concierge-session.retired.{id}"));
    if x.conf.session_record().exists() {
        match std::fs::rename(x.conf.session_record(), &retired) {
            Ok(()) => say(
                x,
                &format!("archived old session id -> {}", retired.display()),
            ),
            Err(e) => {
                let why = format!("could not archive the old session id: {e}");
                say(x, &format!("REFUSED: {why}"));
                finish(x, &id, Outcome::Failed, &why);
                alert(x, "Concierge rotation FAILED", &why);
                return 1;
            }
        }
    }

    let prompt = x.conf.opening_prompt();
    if let Err(e) = std::fs::write(&prompt, handoff::opening_prompt(x.conf)) {
        let why = format!(
            "could not write the opening prompt {}: {e}",
            prompt.display()
        );
        return restore_old(x, &id, &retired, &why);
    }
    let freed = x.concierge_sh(&["free-scope"]);
    for l in freed.text().lines() {
        say(x, l);
    }
    let prompt_arg = prompt.display().to_string();
    let mut args = vec!["start", "--opening-prompt-file", prompt_arg.as_str()];
    if !model.is_empty() {
        args.extend(["--model", model.as_str()]);
    }
    let start = x.concierge_sh(&args);
    if !start.ok() {
        let why = format!("concierge.sh start failed: {}", start.text().trim());
        return restore_old(x, &id, &retired, &why);
    }

    if !heal(x, false) {
        say(x, "WARN: the cockpit has no session pane after rotation");
        alert(
            x,
            "Concierge rotated but the cockpit has no session pane",
            "The new session started but the cockpit has no pane attached to it; run `ensure-cockpit up`.",
        );
    } else {
        say(x, "cockpit healed: session pane attached");
    }
    confirm(x, &id)
}

/// A fresh start that failed: the operator is not left sessionless. The old conversation is
/// resumed, and the rotation is recorded and reported as failed.
fn restore_old(x: &mut Ctx, id: &str, retired: &std::path::Path, why: &str) -> i32 {
    say(x, &format!("{why} — resuming the old session instead"));
    if retired.exists() {
        let _ = std::fs::rename(retired, x.conf.session_record());
    }
    let freed = x.concierge_sh(&["free-scope"]);
    if !freed.ok() {
        say(
            x,
            &format!(
                "WARN: freeing the session scope failed: {}",
                freed.text().trim()
            ),
        );
    }
    let resumed = x.concierge_sh(&["start"]);
    let healed = resumed.ok() && heal(x, false);
    let aftermath = if healed {
        "The old session was resumed instead; no rotation happened.".to_string()
    } else {
        format!(
            "The old session could NOT be resumed ({}); there may be no Concierge session — run `ensure-cockpit up`.",
            resumed.text().trim()
        )
    };
    finish(x, id, Outcome::Failed, why);
    alert(
        x,
        "Concierge rotation FAILED",
        &format!("{why}. {aftermath}"),
    );
    1
}

fn confirmation(conf: &super::conf::Conf) -> Option<(String, String)> {
    let (sid, _) = conf.recorded_session()?;
    let line = transcript::confirmation(&conf.transcript(&sid)?)?;
    Some((sid, line))
}

fn confirm(x: &mut Ctx, id: &str) -> i32 {
    let started = Instant::now();
    let mut dirs = vec![x.conf.run.clone()];
    dirs.extend(
        std::fs::read_dir(&x.conf.projects)
            .into_iter()
            .flatten()
            .flatten()
            .map(|d| d.path())
            .filter(|p| p.is_dir()),
    );
    let conf = x.conf;
    x.host
        .events
        .wait_until(&dirs, x.deadlines.confirmation, &|| {
            confirmation(conf).is_some()
        });
    if let Some((sid, line)) = confirmation(x.conf) {
        say(
            x,
            &format!(
                "new session {sid} confirmed its handoff after {} s: {line}",
                started.elapsed().as_secs()
            ),
        );
        finish(x, id, Outcome::Confirmed, &sid);
        return 0;
    }
    let sid = x
        .conf
        .recorded_session()
        .map(|(s, _)| s)
        .unwrap_or_else(|| "unknown".into());
    let why = format!(
        "new session {sid} has not confirmed its handoff after {} s",
        x.deadlines.confirmation.as_secs()
    );
    say(x, &format!("WARN: {why}"));
    finish(x, id, Outcome::Unconfirmed, &why);
    alert(
        x,
        "Concierge rotation did not confirm its handoff",
        &format!(
            "{why}. Open it on the phone (Remote Control) or `tmux -L {} attach -t {}`.",
            x.conf.socket, x.conf.session
        ),
    );
    1
}
