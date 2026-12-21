//! `dwarf box-drill`: every `work` command a builder needs, run in the box a builder session gets,
//! on a scratch item and branch that are gone when it ends.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lifecycle::bead::BeadEventKind;
use spira_config::admission::{Procs, RealProcs};
use spira_config::{SignInEntry, ToolSection};
use spira_provider_sdk::env_names;
use spira_store::lc_call::LcClient;
use spira_store::session_door::{Binding, SessionDoor};

use crate::acp;
use crate::session::{Launcher, RealLauncher, SessionSpec, Stop};

pub const USAGE: &str = "usage: dwarf box-drill [--repo <name>] [--sign-in <tool>:<dir> | --stand-in] [--test \"<work test args>\"]";
const PERSONA: &str = "builder";
const DEFAULT_TEST: &str = "-p system-paths";
/// The stand-in for a tool's review, under the release's `spira/`.
pub const STAND_IN: &str = "acceptance-acp.sh";
const COMMANDS: [&str; 8] = [
    "prime", "show", "note", "checks", "test", "review", "ask", "submit",
];
const BEGIN: &str = "@@box-drill begin ";
const END: &str = "@@box-drill end ";
/// The refusal text kept on a command's line, from its end.
const SHOWN: usize = 3000;

#[derive(Debug, PartialEq)]
pub struct Args {
    pub repo: Option<String>,
    pub sign_in: Option<String>,
    pub stand_in: bool,
    pub test: Vec<String>,
}

pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args {
        repo: None,
        sign_in: None,
        stand_in: false,
        test: words(DEFAULT_TEST),
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} takes a value"));
        match flag.as_str() {
            "--repo" => out.repo = Some(value()?),
            "--sign-in" => out.sign_in = Some(value()?),
            "--test" => out.test = words(&value()?),
            "--stand-in" => out.stand_in = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if out.stand_in && out.sign_in.is_some() {
        return Err("--stand-in takes no sign-in".to_string());
    }
    Ok(out)
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(String::from).collect()
}

fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// What the box runs: each command in turn, between marks that say how it ended.
pub fn script(test: &[String]) -> String {
    let test: Vec<String> = test.iter().map(|w| quoted(w)).collect();
    let mut out = format!(
        "r() {{ n=$1; shift; echo; echo \"{BEGIN}$n\"; \"$@\" 2>&1; rc=$?; echo; echo \"{END}$n $rc\"; }}\n"
    );
    for name in COMMANDS {
        let rest = match name {
            "note" => " 'box drill'".to_string(),
            "test" => format!(" {}", test.join(" ")),
            // --dry-run: the question takes the whole path and is delivered to nobody.
            "ask" => " --subject 'Does the box drill reach the door?' --kind question --default yes --dry-run".to_string(),
            _ => String::new(),
        };
        out.push_str(&format!("r {name} work {name}{rest}\n"));
    }
    out
}

/// Each command with why it did not run, from the box's output.
pub fn report(log: &str, ended: &str) -> Vec<(&'static str, Option<String>)> {
    COMMANDS
        .iter()
        .map(|name| {
            let begin = format!("{BEGIN}{name}\n");
            let Some((_, after)) = log.split_once(&begin) else {
                return (*name, Some(format!("the box ended before it ran: {ended}")));
            };
            let Some((said, code)) = after.split_once(&format!("{END}{name} ")) else {
                return (*name, Some(one_line(&format!("{after}\n{ended}"))));
            };
            let code = code.lines().next().unwrap_or_default().trim();
            (*name, (code != "0").then(|| one_line(said)))
        })
        .collect()
}

fn one_line(text: &str) -> String {
    let all = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let skip = all.chars().count().saturating_sub(SHOWN);
    all.chars().skip(skip).collect()
}

pub fn line(name: &str, refused: Option<&str>) -> String {
    match refused {
        None => format!("work {name}: ran"),
        Some(why) => format!("work {name}: refused: {why}"),
    }
}

/// `$SPIRA_RELEASE`, else the release this program is in.
fn release() -> Result<String, String> {
    let named = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty());
    let own = || {
        let exe = std::env::current_exe().ok()?;
        Some(exe.parent()?.parent()?.display().to_string())
    };
    named
        .or_else(own)
        .ok_or_else(|| format!("{} is unset", spira_config::RELEASE_ENV))
}

/// The first sign-in of the builder's that is not Claude Code's.
fn builder_sign_in(spec: &str) -> Result<SignInEntry, String> {
    crate::conf::persona_sign_ins(PERSONA, spec)?
        .into_iter()
        .find(|e| !e.is_claude())
        .ok_or_else(|| {
            format!("persona.{PERSONA}.sign_ins lists no boxed tool; name one with --sign-in <tool>:<dir>")
        })
}

fn output(program: &str, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
    use std::io::Write;
    let mut child = spira_config::bounded::bounded_for(program, "300")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if let Some(mut to) = child.stdin.take() {
        let _ = to.write_all(stdin.unwrap_or_default().as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{program} {}` failed ({}): {}{}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The id in `content create`'s "Created issue: <id>" line.
fn created(said: &str) -> Option<String> {
    let after = said.split_once("Created issue: ")?.1;
    after.split_whitespace().next().map(String::from)
}

/// The scratch item and branch. Dropping it ends the item as won't-do, which lands nothing, and
/// removes the branch and every file named for it.
struct Scratch {
    lc: String,
    item: String,
    repo: PathBuf,
    work: PathBuf,
    run: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let say = |r: Result<String, String>| {
            if let Err(why) = r {
                eprintln!("box-drill: left behind: {why}");
            }
        };
        say(output(
            &self.lc,
            &["drop-bead", &self.item, "--reason", "the box drill ended"],
            None,
        ));
        let repo = self.repo.display().to_string();
        let work = self.work.display().to_string();
        let branch = format!("spira/{}", self.item);
        if self.work.exists() {
            say(output(
                "git",
                &["-C", &repo, "worktree", "remove", "--force", &work],
                None,
            ));
            say(output("git", &["-C", &repo, "branch", "-D", &branch], None));
        }
        let prefix = format!("{}.", self.item);
        for entry in std::fs::read_dir(&self.run).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let path = entry.path();
                let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
            }
        }
    }
}

/// Runs the drill and returns what each command did.
fn drill(args: &Args, stop: &Stop) -> Result<Vec<(&'static str, Option<String>)>, String> {
    let cfg = spira_config::process::cfg;
    let tool_path = spira_config::release_env::tool;
    let spec = spira_config::process::spec()?;
    let run = PathBuf::from(cfg("SPIRA_RUN")?);
    let prefix = cfg("SPIRA_ID_PREFIX")?;
    let service = cfg("SPIRA_LC_SOCKET")?;
    let release = release()?;
    let home = Path::new(&release).join("spira");
    let mut base_env: BTreeMap<String, String> = std::env::vars().collect();
    base_env.insert(spira_config::RELEASE_ENV.to_string(), release.clone());
    let registry = spira_config::repos::Registry::from_env(base_env.clone(), &home);
    let name = args
        .repo
        .clone()
        .unwrap_or_else(|| registry.home_repo().to_string());
    let repo = PathBuf::from(
        registry
            .root(&name)
            .ok_or_else(|| format!("{name} is not a registered repository"))?,
    );
    let landing = spira_config::repos::landref(&registry, &repo.to_string_lossy())
        .ok_or_else(|| format!("{name} has no landing ref"))?;

    let signin_dir;
    let (tool_name, tool, signin) = if args.stand_in {
        signin_dir = run.join(format!("box-drill-{}.signin", std::process::id()));
        std::fs::create_dir_all(&signin_dir)
            .map_err(|e| format!("{}: {e}", signin_dir.display()))?;
        let script = home.join(STAND_IN).display().to_string();
        let tool = ToolSection {
            command: vec![system_paths::BIN_BASH.to_string(), script],
            dirs: vec![home.display().to_string()],
            ..ToolSection::default()
        };
        ("stand-in".to_string(), tool, signin_dir.clone())
    } else {
        let entry = match &args.sign_in {
            Some(text) => SignInEntry::parse(text)
                .filter(|e| !e.is_claude())
                .ok_or_else(|| format!("{text:?} is not <tool>:<dir> of a boxed tool"))?,
            None => builder_sign_in(&spec)?,
        };
        let tool = spira_config::load(Path::new(&spec))?
            .tool
            .get(&entry.tool)
            .cloned()
            .ok_or_else(|| format!("tool {:?} is not declared in {spec}", entry.tool))?;
        (entry.tool, tool, entry.path)
    };

    let lc = tool_path("spira-lc")?;
    let pid = std::process::id();
    let said = output(
        &lc,
        &[
            "content",
            "create",
            "--title",
            "box drill: a scratch item, dropped when the drill ends",
            "--type",
            "task",
            "--body-file",
            "-",
        ],
        Some("The box drill runs each `work` command against this item. Nothing is to be built.\n"),
    )?;
    let item = created(&said).ok_or_else(|| format!("content create named no item: {said}"))?;
    let work = run.join("worktree").join(&item);
    let scratch = Scratch {
        lc: lc.clone(),
        item: item.clone(),
        repo: repo.clone(),
        work: work.clone(),
        run: run.clone(),
    };
    output(
        &lc,
        &["create-bead", &item, "--repo", &name, "--ready"],
        None,
    )?;

    let start = RealProcs
        .start_of(pid)
        .ok_or("cannot read this process's start")?;
    let holder = format!("dwarf-drill@{pid}.{start}");
    let claim = BeadEventKind::Claim {
        holder: holder.clone(),
        lease_until: crate::util::now_epoch() + 3600,
        stack: Default::default(),
        stack_depth: 0,
        stack_max_depth: 4,
        persona: None,
        directed: None,
        account: None,
        launch: None,
    };
    spira_store::lifecycle_row::bead_event_on(&LcClient::configured()?, &item, &claim, &holder)
        .map_err(|e| format!("cannot claim the scratch item: {e}"))?;

    let (repo_s, work_s) = (repo.display().to_string(), work.display().to_string());
    let branch = format!("spira/{item}");
    output(
        "git",
        &[
            "-C", &repo_s, "worktree", "add", "-q", "-b", &branch, &work_s, &landing,
        ],
        None,
    )?;
    let file = work.join("box-drill.txt");
    std::fs::write(&file, format!("{item}\n")).map_err(|e| format!("{}: {e}", file.display()))?;
    output("git", &["-C", &work_s, "add", "box-drill.txt"], None)?;
    let identity = [
        "-c",
        "user.name=box-drill",
        "-c",
        "user.email=box-drill@spira.local",
    ];
    let mut commit = vec!["-C", work_s.as_str()];
    commit.extend(identity);
    let message = format!("{item}: box drill");
    commit.extend(["commit", "-q", "-m", &message]);
    output("git", &commit, None)?;

    let door = {
        let prefix = prefix.clone();
        SessionDoor::open_asking(
            &run.join(format!("{item}.door.sock")),
            Path::new(&service),
            Binding {
                item: item.clone(),
                persona: PERSONA.to_string(),
                is_item_id: Box::new(move |s| bead::looks_like_bead_id(&prefix, s)),
            },
            None,
            None,
            Some(spira_store::askers::path(&run, &item)),
        )?
    };

    let path = base_env.get("PATH").cloned().unwrap_or_default();
    let exe = |p: &Path| p.is_file();
    let model_bin = crate::restrict::model_bin_dir(&base_env, &path, exe)?;
    let mut env = crate::restrict::restricted_env(&item, &base_env, &model_bin);
    for (k, v) in [
        (env_names::LC_SOCKET, door.path().display().to_string()),
        (env_names::WORK_BEAD_ID, item.clone()),
        (env_names::RUNE, PERSONA.to_string()),
        (env_names::DWARF, "drill".to_string()),
        (env_names::WORK, work_s.clone()),
        ("BEADS_ACTOR", holder.clone()),
        ("GIT_AUTHOR_NAME", "box-drill".to_string()),
        ("GIT_AUTHOR_EMAIL", "box-drill@spira.local".to_string()),
        ("GIT_COMMITTER_NAME", "box-drill".to_string()),
        ("GIT_COMMITTER_EMAIL", "box-drill@spira.local".to_string()),
    ] {
        env.insert(k.to_string(), v);
    }

    let log = run.join(format!("{item}.drill.log"));
    let launch = acp::Launch::new(acp::Ask {
        name: &tool_name,
        tool: &tool,
        signin: &signin,
        bead: &item,
        id_prefix: &prefix,
        run: &run,
        home: &home,
        prod: cfg("SPIRA_PROD")
            .ok()
            .filter(|p| !p.is_empty())
            .as_deref()
            .map(Path::new),
        work: &work,
        rules: None,
        system_bytes: 0,
        silence_secs: 600,
        saga: Some(&run.join(format!("{item}.saga"))),
        adapter: tool_path("saga-adapter")?,
        init: tool_path("dwarf")?,
    })?;
    // The box of a session, with the commands run where the tool would be.
    let mut boxed = launch.boxed.clone();
    boxed.outer = Vec::new();
    let stdin = run.join(format!("{item}.drill.in"));
    std::fs::write(&stdin, "").map_err(|e| format!("{}: {e}", stdin.display()))?;
    let session = SessionSpec {
        prog: system_paths::BIN_SH.to_string(),
        args: vec!["-c".to_string(), script(&args.test)],
        stdin_file: stdin,
        log: log.clone(),
        cwd: work.clone(),
        env,
        timeout: Some(3600),
        halted: None,
        boxed: Some(boxed),
    };
    let rc = RealLauncher.run(&session, stop);
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    let ended = stop
        .executor_failure()
        .unwrap_or_else(|| format!("rc={rc}"));
    drop((door, scratch));
    if args.stand_in {
        let _ = std::fs::remove_dir_all(&signin);
    }
    Ok(report(&said, &ended))
}

/// Exit 0 every command ran, 1 one was refused, 2 the drill could not be set up.
pub fn main(argv: &[String]) -> i32 {
    let args = match parse(argv) {
        Ok(a) => a,
        Err(why) => {
            eprintln!("dwarf box-drill: {why}\n{USAGE}");
            return 2;
        }
    };
    // A signal ends the box, so that the scratch item and branch are still removed.
    let stop = Arc::new(Stop::default());
    let signal = Arc::new(AtomicUsize::new(0));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        let _ = signal_hook::flag::register_usize(sig, Arc::clone(&signal), sig as usize);
    }
    let done = Arc::new(AtomicBool::new(false));
    let watch = {
        let (stop, signal, done) = (Arc::clone(&stop), Arc::clone(&signal), Arc::clone(&done));
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let sig = signal.load(Ordering::SeqCst);
                if sig != 0 {
                    stop.trip(sig as i32);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    };
    let ran = drill(&args, &stop);
    done.store(true, Ordering::SeqCst);
    let _ = watch.join();
    match ran {
        Ok(lines) => {
            for (name, refused) in &lines {
                println!("{}", line(name, refused.as_deref()));
            }
            i32::from(lines.iter().any(|(_, refused)| refused.is_some()))
        }
        Err(why) => {
            eprintln!("dwarf box-drill: cannot set the drill up: {why}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tdr5m2a)]
    #[test]
    fn every_command_gets_one_line_with_the_refusals_text_and_an_unrun_one_is_refused() {
        let log = format!(
            "{BEGIN}prime\nmanual\n\n{END}prime 0\n{BEGIN}show\nwork show: refused:\n  no registry\n\n{END}show 3\n{BEGIN}note\nhalf\n"
        );
        let lines = report(&log, "rc=137");
        assert_eq!(lines.len(), COMMANDS.len());
        assert_eq!(line(lines[0].0, lines[0].1.as_deref()), "work prime: ran");
        assert_eq!(
            line(lines[1].0, lines[1].1.as_deref()),
            "work show: refused: work show: refused: | no registry"
        );
        assert_eq!(lines[2].1.as_deref(), Some("half | rc=137"));
        assert!(lines[7]
            .1
            .as_deref()
            .unwrap()
            .contains("before it ran: rc=137"));
    }

    #[test_id(tdr8k4q)]
    #[test]
    fn the_script_runs_the_eight_commands_and_delivers_the_question_to_nobody() {
        let script = script(&words("-p a it's"));
        let ran: Vec<&str> = script
            .lines()
            .skip(1)
            .filter_map(|l| l.split(' ').nth(1))
            .collect();
        assert_eq!(ran, COMMANDS);
        assert!(script.contains(r"work test '-p' 'a' 'it'\''s'"), "{script}");
        let ask = script.lines().find(|l| l.starts_with("r ask ")).unwrap();
        assert!(ask.ends_with(" --dry-run"), "{ask}");
    }

    #[test_id(tdr2p7n)]
    #[test]
    fn the_created_item_is_read_past_a_warning_and_the_arguments_parse() {
        assert_eq!(
            created("warning\nCreated issue: sp-ab1 \n").as_deref(),
            Some("sp-ab1")
        );
        assert_eq!(created("nothing"), None);
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse(&argv(&[])).unwrap().test, ["-p", "system-paths"]);
        assert!(parse(&argv(&["--stand-in", "--sign-in", "a:b"])).is_err());
        assert!(parse(&argv(&["--repo"])).is_err());
    }
}
