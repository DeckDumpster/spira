//! `concierge`: the one interactive session the operator talks to. `concierge.sh` is the name its
//! callers use; it loads the configuration and hands over to this program.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod brief;
mod holders;
mod launch;
mod record;
mod scope;
mod tmux;
mod wake;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use spira_config::proc_table;

/// Why a verb did not do what was asked: its exit code, and what it says.
#[derive(Debug, PartialEq, Eq)]
pub struct Stop {
    pub code: i32,
    pub say: String,
}

pub fn stop(code: i32, say: impl Into<String>) -> Stop {
    Stop {
        code,
        say: say.into(),
    }
}

pub type Said<T> = Result<T, Stop>;

/// What the caller's environment says.
pub struct Site {
    /// Where `concierge.sh` stands.
    pub root: PathBuf,
    /// Named through the release link: it is written into what outlives this call.
    pub release: String,
    pub home: PathBuf,
    pub run: PathBuf,
    /// The directory the session works in.
    pub cwd: String,
    pub wiki: bool,
    pub projects: PathBuf,
    pub session: String,
    pub socket: String,
    pub rune: String,
}

pub fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn var_or(key: &str, default: &str) -> String {
    var(key).unwrap_or_else(|| default.into())
}

impl Site {
    fn read(at: At) -> Said<Site> {
        let need = |value: String, what: &str| match value.is_empty() {
            true => Err(stop(
                1,
                format!("{what} is not given; run concierge.sh, which gives it"),
            )),
            false => Ok(value),
        };
        let wiki = var("SPIRA_WIKI");
        let cwd = match &wiki {
            Some(w) => w.clone(),
            None => need(at.repo, "--repo")?,
        };
        Ok(Site {
            root: at.root.into(),
            release: var_or(spira_config::RELEASE_ENV, ""),
            home: need(at.home, "--home")?.into(),
            run: need(var_or("SPIRA_RUN", ""), "SPIRA_RUN")?.into(),
            cwd,
            wiki: wiki.is_some(),
            projects: var_or("SPIRA_TOKEN_PROJECTS", "").into(),
            session: var_or("CONCIERGE_SESSION", "concierge"),
            socket: var_or("CONCIERGE_SOCKET", "concierge"),
            rune: var_or("CONCIERGE_RUNE", "concierge"),
        })
    }

    pub fn script(&self) -> String {
        self.root.join("concierge.sh").display().to_string()
    }

    pub fn released(&self) -> Said<&str> {
        match self.release.as_str() {
            "" => Err(stop(
                1,
                "SPIRA_RELEASE is not set — start it from concierge.service, whose unit sets it",
            )),
            r => Ok(r),
        }
    }
}

/// Runs `program` to its end within `secs`.
pub fn call(program: &str, args: &[&str], secs: u32) -> std::io::Result<std::process::Output> {
    spira_config::bounded::bounded_for(program, &format!("{secs}s"))
        .args(args)
        .stdin(Stdio::null())
        .output()
}

pub fn seconds(key: &str, default: f64) -> Duration {
    let given = var(key).and_then(|v| v.parse::<f64>().ok());
    Duration::from_secs_f64(given.filter(|s| *s >= 0.0).unwrap_or(default))
}

/// Holds the lock file at `path`; none when another holder kept it for all of `within`.
pub fn lock(path: &Path, within: Option<Duration>) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let until = within.map(|w| Instant::now() + w);
    loop {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(f));
        }
        if until.is_some_and(|u| Instant::now() >= u) {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid`, the process that began at `start`, has ended by the end of `within`.
pub fn ends(pid: u32, start: u64, within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        if proc_table::info(pid).is_none_or(|i| i.ended || i.start != start) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

const USAGE: &str = "usage: concierge.sh <verb>

  start [--opening-prompt-file F] [--model M]
                    launch the session in tmux; does nothing when it runs already. F is the
                    opening prompt of a session that starts afresh; M replaces the resumed
                    session's own model, or the persona's
  here              start it if it is not running, then attach
  attach            attach to it
  designate <id>    record that session as the Concierge's (from the operator's terminal only)
  brief             render the system prompt and print its path; change nothing
  status            is it up
  wake \"<text>\"     one try to type a prompt into the session; exits 75 if the input line is busy
  stop              end it, and wait until it has ended";

/// How long an ended session has to go.
const STOP_WITHIN: Duration = Duration::from_secs(20);

fn cmd_stop(s: &Site) -> Said<()> {
    let t = tmux::Tmux::of(s);
    if !t.has_session() {
        return Err(stop(1, "not running"));
    }
    let clients = holders::of_panes(s);
    t.kill_session();
    for (pid, start) in clients {
        if !ends(pid, start, STOP_WITHIN) {
            return Err(stop(
                1,
                format!(
                    "the session is closed, but its process {pid} still runs after {} seconds",
                    STOP_WITHIN.as_secs()
                ),
            ));
        }
    }
    println!("concierge: stopped");
    Ok(())
}

fn cmd_status(s: &Site) -> Said<()> {
    let t = tmux::Tmux::of(s);
    let start = format!("{} start", s.script());
    if !t.has_session() {
        println!("concierge: not running  (start with: {start})");
        return Err(stop(1, ""));
    }
    let last = |n: usize| {
        let lines = t.capture(&[]);
        for l in &lines[lines.len().saturating_sub(n)..] {
            println!("    {l}");
        }
    };
    if t.pane_dead() {
        println!("concierge: pane dead  (restart with: {start})");
        last(5);
        return Err(stop(1, ""));
    }
    println!("concierge: running");
    for p in t.panes("  pane #{pane_id} pid=#{pane_pid} #{pane_current_command}") {
        println!("{p}");
    }
    println!("  last 15 lines:");
    last(15);
    Ok(())
}

fn cmd_designate(s: &Site, rest: &[String]) -> Said<()> {
    let [id] = rest else {
        return Err(stop(2, "usage: concierge.sh designate <session-id>"));
    };
    let inside = match holders::claude_ancestor() {
        Ok(None) => None,
        Ok(Some((pid, argv0))) => Some(format!(
            "refusing to designate {id}: ancestor pid {pid} runs {argv0}"
        )),
        Err(pid) => Some(format!(
            "refusing to designate {id}: the ancestry of this process cannot be read (stopped at pid {pid})"
        )),
    };
    if let Some(mut why) = inside {
        if let Err(e) = tell_operator(id, &why) {
            why = format!("{why}; the alert to the operator could not be sent: {e}");
        }
        return Err(stop(
            1,
            format!("{why}\n  exit: run it from your own terminal, outside any Claude session"),
        ));
    }
    if record::id(s).as_ref() == Some(id) {
        println!("concierge: {id} is already recorded as the Concierge's session; nothing written");
        return Ok(());
    }
    if record::transcript(s, id).is_none() {
        return Err(stop(1, format!(
            "refusing to designate {id}: it has no transcript under {}\n  exit: designate an id that exists, as `claude --resume` would find it",
            s.projects.display()
        )));
    }
    record::write(s, id)?;
    println!("concierge: recorded {id}");
    for l in std::fs::read_to_string(record::file(s))
        .unwrap_or_default()
        .lines()
    {
        println!("  {l}");
    }
    Ok(())
}

fn tell_operator(id: &str, why: &str) -> Result<(), String> {
    use std::io::Write as _;
    let subject = format!("concierge.sh designate {id} refused");
    let mut child = spira_config::bounded::bounded_for("mail", "5s")
        .args(["send", "operator"])
        .args(["--from", "Concierge designate <concierge@spira>"])
        .args(["--subject", &subject, "--kind", "alert"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut to) = child.stdin.take() {
        let _ = writeln!(
            to,
            "{why}\nA designation of {id} was attempted from inside a Claude session."
        );
    }
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    if o.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&o.stderr);
    Err(said.lines().next().unwrap_or_default().to_string())
}

/// Takes this process's place; returns only why it could not.
fn attach(s: &Site) -> Said<()> {
    use std::os::unix::process::CommandExt as _;
    // batch-job: exec-replaced
    let e = Command::new("tmux")
        .args(["-L", &s.socket, "attach", "-t", &s.session])
        .exec();
    Err(stop(1, format!("tmux: {e}")))
}

/// Where the harness's parts are, as `concierge.sh` found them.
#[derive(Default)]
struct At {
    root: String,
    home: String,
    repo: String,
}

impl At {
    /// Takes the leading options out of `args`.
    fn take(args: &mut Vec<String>) -> At {
        let mut at = At::default();
        while args.len() > 1 {
            let to = match args[0].as_str() {
                "--root" => &mut at.root,
                "--home" => &mut at.home,
                "--repo" => &mut at.repo,
                _ => break,
            };
            *to = args.remove(1);
            args.remove(0);
        }
        at
    }
}

fn run(at: At, args: &[String]) -> Said<()> {
    let (verb, rest) = match args.split_first() {
        Some((v, rest)) => (v.as_str(), rest),
        None => ("status", args),
    };
    if matches!(verb, "-h" | "--help" | "help") {
        println!("{USAGE}");
        return Ok(());
    }
    let s = Site::read(at)?;
    std::fs::create_dir_all(&s.run).map_err(|e| stop(1, format!("{}: {e}", s.run.display())))?;
    let first = || rest.first().map_or("", String::as_str);
    match verb {
        "start" => launch::start(&s, &launch::Asked::read(rest)?),
        "here" => {
            if !tmux::Tmux::of(&s).has_session() {
                launch::start(&s, &launch::Asked::default()).map_err(|e| Stop { code: 1, ..e })?;
            }
            attach(&s)
        }
        "attach" => attach(&s),
        "wake" => wake::wake(&s, first()),
        "brief" if rest.is_empty() => {
            println!("{}", brief::compose(&s)?.display());
            Ok(())
        }
        "brief" => Err(stop(2, "brief takes no arguments\n  to use the overlay without cd: claude ... --append-system-prompt-file \"$(concierge.sh brief)\"")),
        "status" => cmd_status(&s),
        "stop" => cmd_stop(&s),
        "designate" => cmd_designate(&s, rest),
        "free-scope" => scope::free(),
        "_resume-id" => {
            print!("{}", record::resumable(&s).unwrap_or_default());
            Ok(())
        }
        "_live-pid" => match holders::of_session(&s, first()) {
            Some(pid) => {
                print!("{pid}");
                Ok(())
            }
            None => Err(stop(1, "")),
        },
        "_session-model" => {
            print!("{}", record::model(&s, first()).unwrap_or_default());
            Ok(())
        }
        "_settings" => {
            println!("{}", launch::settings(&s.release));
            Ok(())
        }
        "_stray-holders" => {
            for pid in holders::strays(&s) {
                println!("{pid}");
            }
            Ok(())
        }
        _ => Err(stop(2, USAGE)),
    }
}

const VERBS: &[&str] = &[
    "start",
    "here",
    "attach",
    "designate",
    "brief",
    "status",
    "wake",
    "stop",
    "free-scope",
];

fn main() {
    if spira_config::verbs::answered(VERBS.iter().copied()) {
        return;
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let at = At::take(&mut args);
    let verb = args.first().map_or("status", String::as_str);
    let known = VERBS.iter().find(|v| **v == verb);
    if let Some(verb) = known {
        let to = spira_config::process::metrics_endpoint();
        spira_otel::metrics::process::begin(to.as_deref(), "concierge", verb);
    }
    let code = match run(at, &args) {
        Ok(()) => 0,
        Err(e) => {
            if !e.say.is_empty() {
                eprintln!("concierge: {}", e.say);
            }
            e.code
        }
    };
    spira_otel::metrics::process::finish_and_exit(code);
}
