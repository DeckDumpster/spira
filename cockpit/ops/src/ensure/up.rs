//! `up`: build or repair the cockpit and resume the Concierge. It ends with a Concierge pane
//! attached, or non-zero with the reason there is none.

use super::conf::SESSION_SCOPE;
use super::ports::{ConciergePane, Ctx, UnitState};

pub const ROTATION_TASK: &str = "concierge-rotate";
const ROTATION_KEY: &str = "session";

pub fn rotation_unit() -> String {
    runtime::units::unit_name(ROTATION_TASK, ROTATION_KEY)
        .expect("a fixed task and key name a unit")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpArgs {
    pub no_attach: bool,
    pub force: bool,
}

fn running(s: UnitState) -> bool {
    matches!(
        s,
        UnitState::Active | UnitState::Activating | UnitState::Deactivating
    )
}

/// Waits out a rotation in flight: its stop/start gap is where a start would launch a session
/// without the opening prompt. `Err` is the exit code.
pub fn wait_rotation(x: &mut Ctx) -> Result<(), i32> {
    let unit = rotation_unit();
    let state = x.host.sysd.state(&unit).map_err(|e| {
        x.term.err(&format!(
            "ensure-cockpit: cannot tell whether a rotation is in flight ({unit}): {e}"
        ));
        1
    })?;
    if !running(state) {
        return Ok(());
    }
    let secs = x.deadlines.rotation.as_secs();
    x.term.out(&format!(
        "a rotation is in flight ({unit}); waiting for it to end (up to {secs} s)"
    ));
    match x.host.sysd.wait_end(&unit, x.deadlines.rotation) {
        Ok(true) => {
            x.term.out("rotation finished");
            Ok(())
        }
        Ok(false) => {
            x.term.err(&format!(
                "ensure-cockpit: rotation {unit} still running after {secs} s; not starting the Concierge under it — see {}",
                x.conf.rotation_log().display()
            ));
            Err(1)
        }
        Err(e) => {
            x.term.err(&format!(
                "ensure-cockpit: cannot wait for rotation {unit}: {e}"
            ));
            Err(1)
        }
    }
}

fn why_no_pane(x: &mut Ctx) {
    let pane = x.host.panes.concierge();
    x.term.err("== WHY THERE IS NO CONCIERGE PANE");
    match pane {
        Ok(ConciergePane::Live) => {
            x.term.err(
                "the Concierge session is running, but the cockpit pane did not attach to it.",
            );
            x.term.err(&format!(
                "  see it directly:  tmux -L {} attach -t {}",
                x.conf.socket, x.conf.session
            ));
        }
        Ok(ConciergePane::Dead { printed }) => {
            x.term
                .err("the Concierge's claude exited at launch. What it printed:");
            for l in printed {
                x.term.err(&format!("  | {l}"));
            }
        }
        Ok(ConciergePane::NoSession) => {
            x.term.err("there is no Concierge tmux session at all — concierge.sh start did not create one (output above).");
        }
        Err(e) => x
            .term
            .err(&format!("the Concierge's tmux server cannot be read: {e}")),
    }
    for l in scope_report(x) {
        x.term.err(&l);
    }
    let id = x
        .conf
        .recorded_session()
        .map(|(id, _)| id)
        .unwrap_or_else(|| "none".into());
    x.term.err(&format!("  session id on record: {id}"));
}

/// Lines saying whether a dead session still holds the session scope's name.
pub fn scope_report(x: &Ctx) -> Vec<String> {
    match x.host.sysd.state(SESSION_SCOPE) {
        Ok(s) if running(s) => match x.host.sysd.processes(SESSION_SCOPE) {
            Ok(p) if p.iter().any(|p| p.comm == "claude") => {
                vec![format!("scope {SESSION_SCOPE}: held by a live claude")]
            }
            Ok(p) => {
                let mut v = vec![format!(
                    "scope {SESSION_SCOPE}: HELD by a dead session — it holds no claude, only what an earlier session left; this blocks every new session: run `ensure-cockpit up`"
                )];
                v.extend(p.iter().map(|p| format!("  pid {}  {}", p.pid, p.comm)));
                v
            }
            Err(e) => vec![format!("scope {SESSION_SCOPE}: processes unreadable: {e}")],
        },
        Ok(_) => vec![format!("scope {SESSION_SCOPE}: free")],
        Err(e) => vec![format!("scope {SESSION_SCOPE}: unreadable: {e}")],
    }
}

fn pass(x: &mut Ctx, resume: bool, force: bool) {
    let mut args = vec!["--no-attach"];
    if resume {
        args.push("resume");
    }
    if force {
        args.push("--force");
    }
    let out = x.cockpit_sh(&args);
    for l in out.text().lines() {
        x.term.out(&format!("  {l}"));
    }
}

fn attached(x: &Ctx) -> bool {
    x.host.panes.session_pane_attached().unwrap_or(false)
}

/// The cockpit, rebuilt or healed, with a Concierge pane in it. Does not wait for a rotation
/// (a rotation calls this itself) and does not attach the operator.
pub fn heal(x: &mut Ctx, force: bool) -> bool {
    x.term.out("== world");
    let world = x.run(&x.conf.bin("world"), &["status"]); // BDQ_READ_CONSIDERED="the world program's own state, no bead"
    for l in world.stdout.lines().take(3) {
        x.term.out(l);
    }
    let resume = x.conf.reboot_marker.exists();
    if resume {
        x.term.out("drained for a planned reboot — resuming");
    }

    x.term.out("== concierge resume id");
    match x.conf.recorded_session() {
        Some((id, cwd)) => {
            x.term.out(&id);
            x.term.out(&cwd);
        }
        None => x
            .term
            .out("(none recorded — concierge.sh will start fresh)"),
    }

    x.term.out("== cockpit");
    let freed = x.concierge_sh(&["free-scope"]);
    for l in freed.text().lines() {
        x.term.out(&format!("  {l}"));
    }
    pass(x, resume, force);
    if attached(x) {
        return true;
    }
    if matches!(x.host.panes.concierge(), Ok(ConciergePane::Live)) {
        x.term.out(&format!(
            "the session is up but its pane is not open yet (the healer's reopen cooldown); waiting up to {} s for it",
            x.deadlines.healer_cooldown.as_secs()
        ));
        if !x
            .host
            .panes
            .wait_attached(x.deadlines.healer_cooldown)
            .unwrap_or(false)
        {
            pass(x, false, false);
        }
        if attached(x) {
            return true;
        }
    }
    why_no_pane(x);
    false
}

pub fn up(x: &mut Ctx, a: &UpArgs, caller_tmux: Option<&str>) -> i32 {
    if let Err(code) = wait_rotation(x) {
        return code;
    }
    attach(x, a, caller_tmux)
}

/// [`up`] once no rotation is in the way.
pub fn attach(x: &mut Ctx, a: &UpArgs, caller_tmux: Option<&str>) -> i32 {
    if !heal(x, a.force) {
        x.term
            .err("ensure-cockpit: FAILED — the cockpit has no Concierge pane (reason above)");
        return 1;
    }
    x.term.out("session pane: attached to the Concierge");
    if !super::profiles::ensure_panes(x) {
        x.term
            .err("ensure-cockpit: WARNING — a registered profile has no pane (reason above)");
    }
    if a.no_attach {
        return 0;
    }
    match x.host.panes.attach_operator(caller_tmux) {
        Ok(()) => 0,
        Err(e) => {
            x.term
                .err(&format!("ensure-cockpit: could not attach: {e}"));
            1
        }
    }
}
