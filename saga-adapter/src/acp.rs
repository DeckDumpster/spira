//! `saga-adapter acp`: the tool as a child, its conversation, and the saga of it.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use saga::Outcome;
use saga_acp::{End, HookFences, Inbox, NoInbox, ProcessWire, Setup, SpiraInbox, HARNESS_EXIT};
use spira_provider_sdk::env_names;

/// How long the tool has to end once its input is closed.
const LEAVE: Duration = Duration::from_secs(10);
const DEFAULT_SILENCE_SECS: u64 = 600;

#[derive(Default)]
struct Args {
    saga: Option<PathBuf>,
    ask_mode: Option<String>,
    system_bytes: usize,
    cwd: Option<String>,
    work_mail: Option<PathBuf>,
    silence_secs: Option<u64>,
    fences: Vec<String>,
    tool: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        if flag == "--" {
            a.tool = rest.cloned().collect();
            break;
        }
        let value = rest.next().ok_or(format!("{flag} takes a value"))?.clone();
        match flag.as_str() {
            "--saga" => a.saga = Some(value.into()),
            "--ask-mode" => a.ask_mode = Some(value),
            "--system-bytes" => {
                a.system_bytes = value.parse().map_err(|e| format!("{flag}: {e}"))?
            }
            "--cwd" => a.cwd = Some(value),
            "--work-mail" => a.work_mail = Some(value.into()),
            "--silence-secs" => {
                a.silence_secs = Some(value.parse().map_err(|e| format!("{flag}: {e}"))?)
            }
            "--fence" => a.fences.push(value),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if a.tool.is_empty() {
        return Err("no tool to run: give it after `--`".into());
    }
    Ok(a)
}

fn end(child: &mut Child) {
    let began = Instant::now();
    while began.elapsed() < LEAVE {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn run(args: &[String]) -> std::io::Result<u8> {
    let a = match parse(args) {
        Ok(a) => a,
        Err(why) => {
            eprintln!("saga-adapter: {why}\n{}", super::USAGE);
            return Ok(2);
        }
    };
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let Some((system, task)) = input.split_at_checked(a.system_bytes) else {
        eprintln!("saga-adapter: --system-bytes names no boundary of the input");
        return Ok(2);
    };
    let system = Some(system.to_string()).filter(|s| !s.is_empty());
    let task = task.to_string();
    let here = std::env::current_dir()?;
    let work_tree = here.display().to_string();
    let mut saga: Box<dyn Write> = match &a.saga {
        Some(path) => Box::new(OpenOptions::new().create(true).append(true).open(path)?),
        None => Box::new(std::io::stdout()),
    };

    let mut command = Command::new(&a.tool[0]);
    command
        .args(&a.tool[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let set = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut inbox: Box<dyn Inbox> = Box::new(NoInbox);
    if let (Some(dir), Some(mail), Some(item)) =
        (&a.work_mail, set(env_names::MAIL), set(env_names::BEAD_ID))
    {
        // An executor's worker may not hold the run directory: the session runs without mail.
        match std::fs::create_dir_all(dir) {
            Ok(()) => {
                command.env(system_paths::boxed::MAIL_ENV, dir);
                inbox = Box::new(SpiraInbox::new(mail.as_ref(), &item, dir));
            }
            Err(e) => eprintln!("saga-adapter: no mail reaches this session: {e}"),
        }
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("saga-adapter: cannot start {}: {e}", a.tool[0]);
            return Ok(HARNESS_EXIT);
        }
    };
    super::forward_signals_to(&child);
    let setup = Setup {
        task,
        system,
        ask_mode: a.ask_mode,
        cwd: a.cwd.unwrap_or_else(|| work_tree.clone()),
        work_tree,
        silence: Duration::from_secs(a.silence_secs.unwrap_or(DEFAULT_SILENCE_SECS)),
    };
    let fences = HookFences {
        commands: a.fences,
        cwd: here,
    };
    let mut wire = ProcessWire::new(&mut child, std::io::stderr());
    let ended = saga_acp::run(&setup, &mut wire, &fences, inbox.as_mut(), saga.as_mut());
    wire.close();
    end(&mut child);
    Ok(match ended {
        End::Turns(Outcome::Done | Outcome::Stopped) => 0,
        End::Turns(_) => 1,
        End::Harness(why) => {
            eprintln!("saga-adapter: {why}");
            HARNESS_EXIT
        }
    })
}
