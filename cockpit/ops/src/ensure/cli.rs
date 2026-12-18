//! Arguments, exit codes and the report of each mode's outcome.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

use super::conf::Conf;
use super::ports::{Ctx, Deadlines, Term};
use super::rotate::RotateArgs;
use super::up::UpArgs;
use super::{real, rotate, status, up};

pub const HELP: &str = "\
usage: ensure-cockpit <mode> [args]

  up [--no-attach] [--force]
        Build or repair the cockpit and resume the Concierge session; idempotent, run it
        whenever the machine comes back. Waits for a rotation in flight to end first. Resumes
        a world drained for a planned reboot. Ends with a Concierge pane attached to the
        cockpit, or says why there is none.
        --no-attach   leave the terminal where it is
        --force       also clear a wedged tmux server (passed to cockpit.sh)
  rotate [--profile NAME] [--request KEY] [--force] [--dry-run]
        --profile     rotate the registered profile NAME ([concierge.NAME]) instead of the built-in one
        --request     the caller's key: running it again after a lost reply finds the same rotation
        Replace the Concierge with a FRESH session: the handoff is written first, the old
        session id is archived, the new session confirms its handoff, and the cockpit is
        relaunched around it. Returns as soon as the rotation unit has started; progress is in
        the rotation log. Never follow it with `up`.
        --force       rotate even while round work runs inside the session (it will die)
        --dry-run     write the handoff and print what would be done; change nothing else
  status
        Say what is there and change nothing: release, world, resume id, cockpit, a dead
        Concierge pane's last lines, whether a dead session holds the session scope, and the
        last rotation.
  -h, --help
        This text.

Runs from the operator's login environment: SPIRA_TOML and SPIRA_RELEASE must be set.

Exit codes: 0 done; 1 refused or failed (the reason is printed); 2 usage.
";

struct Stdio;

impl Term for Stdio {
    fn out(&mut self, line: &str) {
        println!("{line}");
    }
    fn err(&mut self, line: &str) {
        eprintln!("{line}");
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Up(UpArgs),
    Rotate(RotateArgs),
    Status,
    Help,
}

pub fn parse(args: &[String]) -> Result<Mode, String> {
    let (mode, rest) = args.split_first().ok_or("no mode given")?;
    let unknown = |a: &str| format!("unknown argument '{a}' for {mode}");
    match mode.as_str() {
        "-h" | "--help" | "help" => Ok(Mode::Help),
        "status" => match rest.first() {
            None => Ok(Mode::Status),
            Some(a) => Err(unknown(a)),
        },
        "up" => {
            let mut u = UpArgs::default();
            for a in rest {
                match a.as_str() {
                    "--no-attach" => u.no_attach = true,
                    "--force" => u.force = true,
                    other => return Err(unknown(other)),
                }
            }
            Ok(Mode::Up(u))
        }
        "rotate" => rotate_args(rest, true)
            .map(Mode::Rotate)
            .map_err(|a| unknown(&a)),
        other => Err(format!("unknown mode '{other}'")),
    }
}

/// The words after `rotate`; `Err` names the one it does not take. `unit` admits the ones only the
/// rotation's own unit passes.
pub fn rotate_args(words: &[String], unit: bool) -> Result<RotateArgs, String> {
    let mut r = RotateArgs::default();
    let mut it = words.iter();
    while let Some(w) = it.next() {
        let mut value = |slot: &mut Option<String>| match it.next() {
            Some(v) => {
                *slot = Some(v.clone());
                Ok(())
            }
            None => Err(format!("{w} needs a value")),
        };
        match w.as_str() {
            "--force" => r.force = true,
            "--dry-run" => r.dry_run = true,
            "--profile" => value(&mut r.profile)?,
            "--request" => value(&mut r.request)?,
            "--in-unit" if unit => r.in_unit = true,
            "--operation" if unit => value(&mut r.operation)?,
            other => return Err(other.to_string()),
        }
    }
    Ok(r)
}

pub fn dispatch(mode: Mode, x: &mut Ctx, caller_tmux: Option<&str>) -> i32 {
    match mode {
        Mode::Help => {
            x.term.out(HELP.trim_end());
            0
        }
        Mode::Status => status::status(x),
        Mode::Up(a) => up::up(x, &a, caller_tmux),
        Mode::Rotate(a) => in_profile(x, a.profile.as_deref(), |x| rotate::rotate(x, &a)),
    }
}

/// Runs `body` for the registered profile `name`, or for the built-in Concierge when none is named.
pub fn in_profile(x: &mut Ctx, name: Option<&str>, body: impl FnOnce(&mut Ctx) -> i32) -> i32 {
    let Some(name) = name else {
        return body(x);
    };
    if !x.conf.profiles.iter().any(|p| p.name == name) {
        let known: Vec<&str> = x.conf.profiles.iter().map(|p| p.name.as_str()).collect();
        x.term.err(&format!(
            "ensure-cockpit: no Concierge profile {name:?} is registered (registered: {known:?}); add [concierge.{name}] to {}",
            x.conf.toml
        ));
        return 1;
    }
    let conf = x.conf.for_profile(name);
    let mut inner = Ctx {
        conf: &conf,
        host: x.host,
        term: &mut *x.term,
        deadlines: x.deadlines,
    };
    body(&mut inner)
}

fn name(m: &Mode) -> &'static str {
    match m {
        Mode::Up(_) => "up",
        Mode::Rotate(r) if r.in_unit => "rotate-unit",
        Mode::Rotate(_) => "rotate",
        Mode::Status => "status",
        Mode::Help => "help",
    }
}

pub fn main_exit() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args) {
        Ok(Mode::Help) => {
            print!("{HELP}");
            std::process::ExitCode::SUCCESS
        }
        Ok(mode) => run(mode, &std::env::vars().collect()),
        Err(e) => {
            eprintln!("ensure-cockpit: {e}");
            eprint!("{HELP}");
            std::process::ExitCode::from(2)
        }
    }
}

/// Runs `mode` against the configuration `env` resolves to.
pub fn run(mode: Mode, env: &BTreeMap<String, String>) -> std::process::ExitCode {
    let label = name(&mode);
    let caller_tmux = env.get("TMUX").map(String::as_str);
    with_ctx(env, "ensure-cockpit", label, |x| {
        dispatch(mode, x, caller_tmux)
    })
}

/// Runs `body` against the configuration `env` resolves to, and reports it as `program.label`.
pub fn with_ctx(
    env: &BTreeMap<String, String>,
    program: &str,
    label: &str,
    body: impl FnOnce(&mut Ctx) -> i32,
) -> std::process::ExitCode {
    let conf = match Conf::from_env(env) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{program}: {e}");
            return std::process::ExitCode::from(1);
        }
    };
    let host = real::host(&conf);
    let mut term = Stdio;
    let mut x = Ctx {
        conf: &conf,
        host: &host,
        term: &mut term,
        deadlines: Deadlines::default(),
    };
    let (begun, wall) = (Instant::now(), SystemTime::now());
    let code = body(&mut x);
    spira_otel::ops::emit(
        &conf.collector,
        program,
        &spira_otel::ops::Op {
            operation: format!("{program}.{label}"),
            phase: None,
            subject: conf.release.display().to_string(),
            repo: None,
            start: wall,
            duration: Duration::from_millis(begun.elapsed().as_millis() as u64),
            result: if code == 0 {
                "ok".into()
            } else {
                format!("exit {code}")
            },
            cost: None,
            tests: None,
            place: None,
        },
    );
    std::process::ExitCode::from(code.clamp(0, 255) as u8)
}
