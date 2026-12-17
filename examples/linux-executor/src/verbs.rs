//! One function per verb of the interface. A verb answers `Ok(exit code)` or says why it failed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use spira_provider_sdk::bounded::{self, children};
use spira_provider_sdk::{adapter, compile_clock, paths, tally, toolkit};

use crate::request::Request;
use crate::state::{Attempt, Proc, State};

/// The signal this process was asked to end the session on, 0 while none has come.
static ENDED_BY_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// How long `stop` waits for the session to end on TERM before it ends the tree.
const STOP_GRACE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

pub fn answer(verb: &str, r: &Request, s: &State, adapter: &str) -> Option<Result<u8, String>> {
    Some(match verb {
        "ready" => ready(),
        "prepare" => prepare(r, s),
        "run" => run(r, s, adapter),
        "sync" => sync(r),
        "tip" => tip(r, s),
        "procs" => procs(r, s),
        "compiling" => compiling(r),
        "stop" => stop(r, s),
        "status" => status(r, s),
        _ => return None,
    })
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = bounded::bounded("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ready() -> Result<u8, String> {
    match git(Path::new(paths::ROOT), &["--version"]) {
        Ok(_) => println!("open"),
        Err(why) => println!("unavailable {why}"),
    }
    Ok(0)
}

/// The directory of `PATH` that holds the Work toolkit's `work`, if any.
fn toolkit_dir(env: &[(String, String)]) -> Option<PathBuf> {
    let path = env.iter().find(|(k, _)| k == "PATH")?;
    let work = toolkit::MODEL_BINS.first()?;
    std::env::split_paths(&path.1).find(|d| d.join(work).is_file())
}

fn fail(r: &Request, why: &str) -> Result<u8, String> {
    std::fs::write(r.path("failure_file")?, why).map_err(|e| e.to_string())?;
    Ok(3)
}

fn prepare(r: &Request, s: &State) -> Result<u8, String> {
    let attempt = s.attempt(&r.attempt_key()?);
    attempt.make()?;
    let worktree = r.path("worktree")?;
    // The tool is judged on the premise that it is boxed.
    let unboxed = r
        .wants_box()
        .then(|| "the session needs a box, and this executor makes none".to_string());
    let refusal = unboxed.or_else(|| r.item_prefix().err()).or_else(|| {
        let at = git(&worktree, &["rev-parse", "HEAD"]).err().or_else(|| {
            let head = git(&worktree, &["rev-parse", "HEAD"]).ok()?;
            let want = r.text("commit").ok()?;
            (head != want).then(|| format!("the worktree is at {head}, not at {want}"))
        });
        at.or_else(|| {
            toolkit_dir(&r.env()).is_none().then(|| {
                format!(
                    "no directory of the session's PATH holds the Work toolkit ({}'s `work`)",
                    toolkit::MODEL_BIN_DIR
                )
            })
        })
    });
    if let Some(why) = refusal {
        attempt.write("ended", "3")?;
        return fail(r, &why);
    }
    let host = std::fs::read_to_string(Path::new(paths::ETC).join("hostname")).unwrap_or_default();
    let engine = Path::new(r.text("prog")?)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let placement = serde_json::json!({
        "allocation": format!("{}:{}", host.trim(), worktree.display()),
        "engine": engine,
        "model": model_of(&r.args()),
    });
    if let Some(file) = r.optional_path("placement_file") {
        std::fs::write(file, placement.to_string()).map_err(|e| e.to_string())?;
    }
    Ok(0)
}

fn model_of(args: &[String]) -> String {
    args.iter()
        .position(|a| a == "--model")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "unspecified".to_string())
}

/// Runs the session to its end through the adapter program, so that stdout is its saga, and
/// answers its exit code. TERM to this process ends the whole session tree.
fn run(r: &Request, s: &State, program: &str) -> Result<u8, String> {
    let program = adapter::resolve(program)
        .ok_or_else(|| format!("{program} is not on this executor's PATH"))?;
    let attempt = s.attempt(&r.attempt_key()?);
    attempt.make()?;
    let me = Proc::this().ok_or("this process has no readable start time")?;
    attempt.set_runner(&me)?;
    let mut cmd = bounded::bounded_for(&program.display().to_string(), "0");
    let args = match r.adapter() {
        lead if lead.is_empty() => adapter::claude_args(r.text("prog")?, &r.args()),
        mut lead => {
            lead.push(r.text("prog")?.to_string());
            lead.extend(r.args());
            lead
        }
    };
    cmd.args(args)
        .env_clear()
        .envs(r.env())
        .current_dir(r.path("worktree")?);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let session = Proc {
        pid: child.id(),
        start: compile_clock::process_start(child.id())
            .ok_or("the session has no readable start time")?,
    };
    attempt.set_session(&session)?;
    end_on_term(child.id());
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = match ENDED_BY_SIGNAL.load(Ordering::SeqCst) {
        0 => status.code().unwrap_or(1),
        signal => 128 + signal,
    };
    let branch = r.text("branch")?;
    if let Ok(tip) = git(&r.path("repo")?, &["rev-parse", branch]) {
        attempt.write("tip", &tip)?;
    }
    attempt.write("started", &tally::started().to_string())?;
    attempt.write("ended", &code.to_string())?;
    Ok(u8::try_from(code).unwrap_or(1))
}

/// A thread that waits for TERM or INT and ends the session's tree; the signals are blocked in
/// this thread and every one started after it.
fn end_on_term(session: u32) {
    // SAFETY: plain libc signal-set calls on a local set; the mask is inherited by the thread
    // spawned next, which is the only one that reads the signals.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || {
        let mut got = 0;
        // SAFETY: `set` is initialised above and `got` is a valid out pointer.
        if unsafe { libc::sigwait(&set, &mut got) } == 0 {
            ENDED_BY_SIGNAL.store(got, Ordering::SeqCst);
            end_tree(session);
        }
    });
}

fn end_tree(session: u32) {
    for c in descendants(session) {
        // SAFETY: signalling a pid.
        unsafe { libc::kill(c as libc::pid_t, libc::SIGKILL) };
    }
    // SAFETY: signalling the session's process group, which `bounded` made.
    unsafe { libc::kill(-(session as libc::pid_t), libc::SIGKILL) };
}

fn descendants(pid: u32) -> Vec<u32> {
    children(pid)
        .into_iter()
        .flat_map(|c| descendants(c).into_iter().chain([c]))
        .collect()
}

fn sync(r: &Request) -> Result<u8, String> {
    let (worktree, branch) = (r.path("worktree")?, r.text("branch")?);
    let on = git(&worktree, &["symbolic-ref", "--short", "HEAD"])?;
    if on != branch {
        println!("invalid the worktree is on {on}, not {branch}");
        return Ok(3);
    }
    println!("{}", git(&r.path("repo")?, &["rev-parse", branch])?);
    Ok(0)
}

fn tip(r: &Request, s: &State) -> Result<u8, String> {
    match s.attempt(&r.attempt_key()?).read("tip") {
        Some(tip) => {
            println!("{tip}");
            Ok(0)
        }
        None => Err("the tip of this invocation is not known".into()),
    }
}

fn clock_ticks() -> f64 {
    // SAFETY: sysconf takes a constant and touches no memory of ours.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }
}

fn boot_time() -> Option<f64> {
    let stat = std::fs::read_to_string(Path::new(paths::PROC).join("stat")).ok()?;
    stat.lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

fn procs(r: &Request, s: &State) -> Result<u8, String> {
    let Some(session) = s
        .attempt(&r.attempt_key()?)
        .session()
        .filter(Proc::running)
        .map(|p| p.pid)
    else {
        return Ok(0);
    };
    let (boot, ticks) = (boot_time().ok_or("no boot time")?, clock_ticks());
    let mut out = std::io::stdout().lock();
    for entry in std::fs::read_dir(paths::PROC)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // The group's leader is the adapter program; what is under the agent is the rest.
        if pid == session {
            continue;
        }
        let Some(fields) = compile_clock::process_stat_fields(pid) else {
            continue;
        };
        if fields.get(2).and_then(|g| g.parse::<u32>().ok()) != Some(session) {
            continue;
        }
        let start = fields
            .get(19)
            .and_then(|t| t.parse::<f64>().ok())
            .map_or(0, |t| (boot + t / ticks) as u64);
        let wchar = std::fs::read_to_string(entry.path().join("io"))
            .ok()
            .and_then(|io| {
                io.lines()
                    .find_map(|l| l.strip_prefix("wchar: ")?.trim().parse::<u64>().ok())
            });
        let argv: Vec<String> = std::fs::read(entry.path().join("cmdline"))
            .unwrap_or_default()
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        let line = serde_json::json!({"pid": pid, "start": start, "wchar": wchar, "argv": argv});
        writeln!(out, "{line}").map_err(|e| e.to_string())?;
    }
    Ok(0)
}

fn compiling(r: &Request) -> Result<u8, String> {
    Ok(match r.optional_path("compile_marks") {
        Some(dir) if compile_clock::compiling(&dir) => 0,
        _ => 1,
    })
}

fn stop(r: &Request, s: &State) -> Result<u8, String> {
    let attempt = s.attempt(&r.attempt_key()?);
    if let Some(runner) = attempt.runner().filter(Proc::running) {
        // SAFETY: signalling the process that runs the session, which ends its tree on TERM.
        unsafe { libc::kill(runner.pid as libc::pid_t, libc::SIGTERM) };
        let until = Instant::now() + STOP_GRACE;
        while runner.running() && Instant::now() < until {
            std::thread::sleep(POLL);
        }
    }
    if let Some(session) = attempt.session().filter(Proc::running) {
        end_tree(session.pid);
    }
    Ok(0)
}

fn status(r: &Request, s: &State) -> Result<u8, String> {
    let attempt: Attempt = s.attempt(&r.attempt_key()?);
    println!("{}", if attempt.ended() { "ended" } else { "running" });
    Ok(0)
}
