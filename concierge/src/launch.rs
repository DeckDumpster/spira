//! `start`: one session, whoever asks and however often.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use spira_config::{proc_table, shell_quote};

use crate::tmux::Tmux;
use crate::{brief, call, ends, holders, lock, record, scope, seconds, stop, var, Said, Site};

const HELD_ELSEWHERE: i32 = 4;
const HEADLESS: i32 = 3;
const WILL_NOT_RESUME: i32 = 5;
/// How long a tmux server that has lost its last session has to go.
const LEAVE_WITHIN: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Asked {
    /// The first prompt of a session that starts afresh.
    opening: Option<String>,
    model: Option<String>,
}

impl Asked {
    pub fn read(args: &[String]) -> Said<Asked> {
        let mut asked = Asked::default();
        let mut args = args.iter();
        while let Some(a) = args.next() {
            let value = args.next().filter(|v| !v.is_empty());
            match a.as_str() {
                "--opening-prompt-file" => {
                    let flag = "--opening-prompt-file";
                    let f = value.ok_or_else(|| stop(2, format!("{flag} needs a path")))?;
                    let text = std::fs::read_to_string(f)
                        .map_err(|_| stop(2, format!("{flag}: '{f}' is not a readable file")))?;
                    let text = text.trim_end_matches('\n');
                    if text.is_empty() {
                        return Err(stop(2, format!("{flag}: '{f}' is empty")));
                    }
                    asked.opening = Some(text.to_string());
                }
                "--model" => {
                    let id = value.ok_or_else(|| stop(2, "--model needs a model id"))?;
                    asked.model = Some(id.clone());
                }
                _ => return Err(stop(2, format!("start: unexpected argument '{a}' (only --opening-prompt-file <path> and --model <id> are taken)"))),
            }
        }
        Ok(asked)
    }
}

/// The session's own hooks, and the channel plugin, which is on for no other session.
pub fn settings(release: &str) -> serde_json::Value {
    let hook = |script: &str, args: &str| {
        serde_json::json!({
            "type": "command",
            "command": format!("{release}/spira/hooks/{script}.sh{args}"),
            "timeout": 30
        })
    };
    serde_json::json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "Bash",
                "hooks": [hook("concierge-raw-pr-fence", ""), hook("statute-check-hook", "")]
            }],
            "PostCompact": [{"hooks": [hook("statute-check-hook", " --compacted")]}],
            "Stop": [{"hooks": [hook("statute-check-hook", " --stop")]}]
        },
        "enabledPlugins": {"spira-sub@spira": true}
    })
}

pub fn uuid() -> Said<String> {
    let mut b = [0u8; 16];
    std::fs::File::open(spira_provider_sdk::paths::DEV_URANDOM)
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| stop(1, format!("no random id: {e}")))?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    let parts = [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ];
    Ok(parts.join("-"))
}

/// Writes `text` beside `to` and moves it there: a pane may hold the old file open.
fn replace(to: &Path, text: &str) -> std::io::Result<()> {
    let tmp = to.with_extension(format!("tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o777)
        .open(&tmp)?;
    f.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, to)
}

/// A folder with a `tmux` that hands what the client copies on to the operator's terminal, on the
/// client's PATH alone.
fn tmux_that_copies_out(s: &Site) -> Said<PathBuf> {
    let path = var("PATH").unwrap_or_default();
    let real = std::env::split_paths(&path)
        .map(|d| d.join("tmux"))
        .find(|p| p.is_file())
        .ok_or_else(|| stop(1, "no tmux on PATH to shim load-buffer"))?;
    let real = shell_quote(&real.display().to_string());
    let dir = s.run.join("concierge-tmux-shim");
    let text = format!(
        "#!/usr/bin/env bash\nif [ \"${{SPIRA_CONCIERGE:-}}\" = 1 ] && [ \"${{1:-}}\" = load-buffer ]; then\n    shift\n    exec {real} load-buffer -w \"$@\"\nfi\nexec {real} \"$@\"\n"
    );
    std::fs::create_dir_all(&dir)
        .and_then(|()| replace(&dir.join("tmux"), &text))
        .map_err(|e| stop(1, format!("{}: {e}", dir.display())))?;
    Ok(dir)
}

/// The session a launch is for.
enum Session {
    Resumed(String),
    Fresh(String),
}

struct Launch<'a> {
    site: &'a Site,
    release: &'a str,
    toml: String,
    model: Option<String>,
    opening: Option<&'a str>,
    brief: String,
    shim: PathBuf,
}

impl Launch<'_> {
    /// The script the pane runs. The brief is longer than tmux takes as a command.
    fn script(&self, session: &Session) -> String {
        let s = self.site;
        let export = |k: &str, v: &str| format!("export {k}={}\n", shell_quote(v));
        let settings = settings(self.release).to_string();
        let mut argv: Vec<&str> = vec!["claude", "--remote-control", &s.session];
        // The persona's reach has no bound, and a list of allowed tools could only narrow it.
        argv.extend(["--dangerously-skip-permissions", "--settings", &settings]);
        if let Some(m) = &self.model {
            argv.extend(["--model", m]);
        }
        match session {
            Session::Resumed(id) => argv.extend(["--resume", id]),
            Session::Fresh(id) => argv.extend(["--session-id", id]),
        }
        // Another flag must follow, or the list this one takes swallows the opening prompt.
        argv.extend(["--channels", "plugin:spira-sub@spira"]);
        argv.extend(["--append-system-prompt", &self.brief]);
        if let (Session::Fresh(_), Some(opening)) = (session, self.opening) {
            argv.push(opening);
        }
        let quoted: Vec<String> = argv[1..].iter().map(|a| shell_quote(a)).collect();
        [
            "#!/usr/bin/env bash\n".to_string(),
            export(spira_config::CONCIERGE_ENV, "1"),
            format!(
                "export PATH={}:$PATH\n",
                shell_quote(&self.shim.display().to_string())
            ),
            export("SPIRA_RUN", &s.run.display().to_string()),
            export(spira_config::process::TOML_ENV, &self.toml),
            format!(
                "bash {} free-scope\n",
                shell_quote(&format!("{}/concierge.sh", self.release))
            ),
            format!(
                "exec systemd-run --user --scope --quiet --unit={} -- {} {}\n",
                scope::UNIT,
                argv[0],
                quoted.join(" ")
            ),
        ]
        .concat()
    }

    /// Starts `session` and says whether its client still runs once it has had time to fail.
    fn run(&self, session: &Session) -> Said<bool> {
        let s = self.site;
        let t = Tmux::of(s);
        let script = s.run.join("concierge-launch").with_extension("sh");
        replace(&script, &self.script(session))
            .map_err(|e| stop(1, format!("{}: {e}", script.display())))?;
        if let Session::Fresh(id) = session {
            record::write(s, id)?;
        }
        // A session opened in a server that is on its way out goes with it.
        let until = Instant::now() + LEAVE_WITHIN;
        while t.is_leaving() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let before = t.server();
        let unit = format!("spira-concierge-tmux-{}", uuid()?);
        let env = [
            (spira_config::RELEASE_ENV, self.release.to_string()),
            (spira_config::process::TOML_ENV, self.toml.clone()),
            ("PATH", var("PATH").unwrap_or_default()),
            ("HOME", var("HOME").unwrap_or_default()),
        ];
        let named = format!("--unit={unit}");
        let env: Vec<String> = env
            .iter()
            .map(|(k, v)| format!("--setenv={k}={v}"))
            .collect();
        let script = shell_quote(&script.display().to_string());
        let ended = s.run.join("concierge-claude-exited");
        let ended = format!("run-shell \"touch '{}'\"", ended.display());
        // The server needs a unit of its own: the one that starts it ends, and takes all it holds.
        let mut args = vec!["--user", "--collect", "--quiet", "--remain-after-exit"];
        args.push(&named);
        args.extend(env.iter().map(String::as_str));
        args.extend(["--", "tmux", "-L", &s.socket, "new-session", "-d"]);
        args.extend(["-s", &s.session, "-c", &s.cwd, &script]);
        // In the one call, or a client that fails at once takes its pane, and its words, with it.
        args.extend([";", "set-option", "-t", &s.session, "remain-on-exit", "on"]);
        args.extend([";", "set-hook", "-g", "pane-died", &ended]);
        match call("systemd-run", &args, 60) {
            Ok(o) => {
                let _ = std::io::stderr().write_all(&o.stderr);
            }
            Err(e) => eprintln!("concierge: systemd-run: {e}"),
        }
        let settle = var("CONCIERGE_LAUNCH_SETTLE").unwrap_or_else(|| "3".into());
        let _ = call("sleep", &[&settle], 120);
        self.keep_only_the_servers_unit(&t, before, &unit);
        Ok(t.has_session() && !t.pane_dead())
    }

    /// Stops this launch's unit, or the one before it, when it does not hold the server. A unit
    /// that holds nothing would stay up for good; stopping the one that does ends the session.
    fn keep_only_the_servers_unit(&self, t: &Tmux, before: Option<u32>, unit: &str) {
        let f = self.site.run.join("concierge-tmux.unit");
        let prior = std::fs::read_to_string(&f).unwrap_or_default();
        let prior = prior.trim();
        let now = t.server();
        if now.is_none() && t.has_session() {
            eprintln!("concierge: the tmux server does not say which process it is; leaving its units alone");
            return;
        }
        let holder = match now {
            None => "",
            _ if now == before => prior,
            _ => unit,
        };
        for u in [unit, prior] {
            if !u.is_empty() && u != holder {
                let _ = call(
                    "systemctl",
                    &["--user", "stop", &format!("{u}.service")],
                    60,
                );
            }
        }
        let _ = match holder {
            "" => std::fs::remove_file(&f),
            h => std::fs::write(&f, format!("{h}\n")),
        };
    }
}

fn print_dead_pane(t: &Tmux) {
    if t.pane_dead() {
        eprintln!("concierge: output from the dead pane:");
        for l in t.capture(&["-S", "-"]) {
            eprintln!("{l}");
        }
    }
}

/// Another client under the session's name would answer the phone, and no wake would reach it.
fn refuse_strays(s: &Site) -> Said<()> {
    let strays = holders::strays(s);
    if strays.is_empty() {
        return Ok(());
    }
    let named: Vec<String> = strays
        .iter()
        .map(|p| {
            format!(
                "  pid {p}  {}\n",
                holders::ps(*p, "tty=,lstart=").unwrap_or_default()
            )
        })
        .collect();
    Err(stop(HELD_ELSEWHERE, format!(
        "refusing to start — Remote Control name '{}' is already held outside this managed session:\n{}  wakes sent by \"{} wake\" go to socket {} and never reach this pid.\n  inspect it, then either kill it and retry, or attach to it directly.",
        s.session, named.concat(), s.script(), s.socket
    )))
}

/// Two clients on one session evict each other without end.
fn refuse_a_second_client(s: &Site, id: &str) -> Said<()> {
    let Some(pid) = holders::of_session(s, id) else {
        return Ok(());
    };
    let began = proc_table::info(pid).map(|i| i.start);
    if let Some(tty) = holders::tty(pid) {
        return Err(stop(HELD_ELSEWHERE, format!(
            "session {id} is live elsewhere — pid {pid} on tty {tty} ({})\n  refusing to start a second client onto the same session.\n  attach there, or end that session, then retry.",
            holders::ps(pid, "lstart=").unwrap_or_default()
        )));
    }
    let headless = format!(
        "session {id} is held by pid {pid} but is HEADLESS — no tmux session on socket {}\n  the claude client outlived its tmux server; it cannot be attached to.\n  recover:  kill {pid} && {} start",
        s.socket, s.script()
    );
    if var("CONCIERGE_RECOVER_HEADLESS").as_deref() != Some("1") {
        return Err(stop(HEADLESS, headless));
    }
    eprintln!("concierge: {headless}\n  recovering: killing headless pid {pid}");
    let gone = began.is_none_or(|began| {
        // SAFETY: kill takes two integers and touches no memory of ours.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        ends(pid, began, Duration::from_secs(5))
    });
    match gone {
        true => Ok(()),
        false => Err(stop(
            HEADLESS,
            format!("pid {pid} did not exit; not starting a second"),
        )),
    }
}

/// What names another session must not reach the server, which keeps its environment for life: a
/// client that takes itself for a child writes no transcript.
fn forget_the_calling_session(s: &Site) {
    let script = s.root.join("cockpit/tmux-env.sh").display().to_string();
    let _ = call("bash", &[&script, "scrub", "-L", &s.socket], 20);
    if let Ok(o) = call("bash", &[&script, "names"], 20) {
        for name in String::from_utf8_lossy(&o.stdout).split_whitespace() {
            std::env::remove_var(name);
        }
    }
}

pub fn start(s: &Site, asked: &Asked) -> Said<()> {
    let release = s.released()?;
    // At every start, a running session's included: without the hook the first compaction leaves a
    // session that nothing is delivered to, and until then it looks like any other.
    let hook = spira_config::bounded::bounded_for("release", "60s")
        .args(["session-hook", "install"])
        .status();
    if !hook.is_ok_and(|h| h.success()) {
        return Err(stop(
            1,
            "could not register the SessionStart hook — refusing to start without it",
        ));
    }
    let wait = seconds("CONCIERGE_START_LOCK_WAIT", 30.0);
    let at = s.run.join("concierge-start.lock");
    let held = lock(&at, Some(wait)).map_err(|e| stop(1, format!("{}: {e}", at.display())))?;
    let Some(_one) = held else {
        return Err(stop(
            1,
            format!(
                "another start still held {} after {} seconds",
                at.display(),
                wait.as_secs_f64()
            ),
        ));
    };
    let t = Tmux::of(s);
    let attach = format!("tmux -L {} attach -t {}", s.socket, s.session);
    if t.has_session() {
        if !t.pane_dead() {
            println!("concierge: already running ({attach})");
            return Ok(());
        }
        println!("concierge: pane is dead — clearing it and starting again");
        t.kill_session();
    }
    refuse_strays(s)?;
    let resume = record::resumable(s);
    if let Some(id) = &resume {
        refuse_a_second_client(s, id)?;
    }
    forget_the_calling_session(s);
    let written = brief::compose(s)?;
    let brief = std::fs::read_to_string(&written)
        .map_err(|e| stop(1, format!("{}: {e}", written.display())))?;
    // A resumed conversation goes on under the model it had.
    let model = match asked
        .model
        .clone()
        .or_else(|| record::model(s, resume.as_deref()?))
    {
        Some(m) => Some(m),
        None => Some(brief::persona_model(s)?),
    };
    println!(
        "concierge: {} statutes in full, {} bytes{}",
        brief.lines().filter(|l| l.starts_with("## law-")).count(),
        brief.len(),
        model.iter().map(|m| format!(", {m}")).collect::<String>()
    );
    let launch = Launch {
        site: s,
        release,
        toml: var(spira_config::process::TOML_ENV).unwrap_or_default(),
        model,
        opening: asked.opening.as_deref(),
        brief: brief.trim_end_matches('\n').to_string(),
        shim: tmux_that_copies_out(s)?,
    };
    let by_hand = format!("cd {} && claude --remote-control {}", s.cwd, s.session);
    let Some(id) = resume else {
        if launch.run(&Session::Fresh(uuid()?))? {
            say_started(s, &attach);
            return Ok(());
        }
        print_dead_pane(&t);
        return Err(stop(
            1,
            format!("failed to stay up — run it in the foreground to see why:\n  {by_hand}"),
        ));
    };
    if asked.opening.is_some() {
        eprintln!("concierge: resuming {id} — --opening-prompt-file ignored (used only if the session must start fresh)");
    }
    if launch.run(&Session::Resumed(id.clone()))? {
        say_started(s, &attach);
        return Ok(());
    }
    if let Some(transcript) = record::transcript(s, &id) {
        // The conversation is whole, so its id is never given up for an empty session.
        eprintln!("concierge: --resume {id} exited without starting, but its transcript is intact — refusing to discard it");
        print_dead_pane(&t);
        let held: Vec<String> = holders::of_file(&transcript)
            .iter()
            .map(|p| {
                format!(
                    "\n  pid {p}  {}",
                    holders::ps(*p, "args=").unwrap_or_default()
                )
            })
            .collect();
        let held = match held.is_empty() {
            true => "nothing currently has the transcript open.".to_string(),
            false => format!("the transcript is held open by:{}", held.concat()),
        };
        return Err(stop(
            WILL_NOT_RESUME,
            format!(
                "{held}\n  recover by hand:  cd {} && claude --resume {id}",
                s.cwd
            ),
        ));
    }
    eprintln!("concierge: --resume {id} has no transcript any more — starting fresh");
    t.kill_session();
    if launch.run(&Session::Fresh(uuid()?))? {
        println!("concierge: started FRESH (the recorded session could not be resumed)\n  attach locally:  {attach}");
        return Ok(());
    }
    print_dead_pane(&t);
    Err(stop(
        1,
        format!("failed to stay up even without --resume — run it in the foreground:\n  {by_hand}"),
    ))
}

fn say_started(s: &Site, attach: &str) {
    println!(
        "concierge: started as Remote Control session '{n}'\n  attach locally:  {attach}\n  on the phone:    Claude app -> Remote Control -> {n}",
        n = s.session
    );
}
