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
const DEFAULT_TEST: &str = "-p bias-pure";
/// The stand-in for a tool's review, under the release's `spira/`.
pub const STAND_IN: &str = "acceptance-acp.sh";
const COMMANDS: [&str; 8] = [
    "prime", "show", "note", "checks", "test", "review", "ask", "submit",
];
const BEGIN: &str = "@@box-drill begin ";
const END: &str = "@@box-drill end ";
/// The refusal text kept on a command's line, from its end.
const SHOWN: usize = 3000;
/// The box's cap and the claim's lease: `checks` and `submit` each run the repository's rows.
const DRILL_SECS: u64 = 4 * 3600;
/// An ask that the mail door takes, so that a refusal of it is the box's.
const ASK_CLASS: &str = "policy";
const ASK_DEFAULT: &str = "yes";
const ASK_BODY: &str = "## Question\nDoes the box drill reach the door?\n\n## Default\nyes\n\n\
## Class basis\nNone is needed: this is the box drill's probe and it is delivered to nobody.\n\n\
## What was read\nThe box drill's own description; the probe asks for no decision.\n";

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
            "ask" => format!(
                " --subject 'Does the box drill reach the door?' --kind question --default {ASK_DEFAULT} --class {ASK_CLASS} --body-file - --dry-run <<'ASK'\n{ASK_BODY}ASK"
            ),
            _ => String::new(),
        };
        out.push_str(&format!("r {name} work {name}{rest}\n"));
    }
    out
}

/// How the box ended, in its own words where it gave any.
fn ended(stop: &Stop, rc: i32, log: &str) -> String {
    let refused = stop
        .usage_refusal()
        .map(|gate| crate::teardown::usage_why(Some(&gate)));
    if let Some(why) = refused.or_else(|| stop.executor_failure()) {
        return why;
    }
    let mut out = format!("rc={rc}");
    if let Some(sig) = stop.signalled() {
        out.push_str(&format!(", the drill got signal {sig}"));
    }
    let said = one_line(log);
    if !log.contains(BEGIN) && !said.is_empty() {
        out.push_str(&format!("; it had said: {said}"));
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
                let said = match one_line(after) {
                    s if s.is_empty() => "nothing".to_string(),
                    s => s,
                };
                let why = format!("the box was ended while it ran ({ended}); it had said: {said}");
                return (*name, Some(why));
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

/// One host command: program, arguments, stdin.
pub type Sh<'a> = &'a dyn Fn(&str, &[&str], Option<&str>) -> Result<String, String>;

/// The scratch item and branch. Cleaning ends the item as won't-do, which lands nothing, and
/// removes every file named for it, and the branch when it holds only what the drill put there.
pub struct Scratch<'a> {
    sh: Sh<'a>,
    lc: String,
    hel: String,
    item: String,
    /// Where the drill left its branch; a branch anywhere else holds work that is not the drill's.
    tip: Option<String>,
    /// Whether the item has its lifecycle row: without one it is only content, closed as that.
    row: bool,
    repo: PathBuf,
    work: PathBuf,
    run: PathBuf,
    cleaned: bool,
}

impl<'a> Scratch<'a> {
    pub fn create(
        sh: Sh<'a>,
        lc: &str,
        hel: &str,
        name: &str,
        repo: &Path,
        run: &Path,
    ) -> Result<Scratch<'a>, String> {
        let said = sh(
            lc,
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
            Some(
                "The box drill runs each `work` command against this item. Nothing is to be built.\n",
            ),
        )?;
        let item = created(&said).ok_or_else(|| format!("content create named no item: {said}"))?;
        let mut scratch = Scratch {
            sh,
            lc: lc.to_string(),
            hel: hel.to_string(),
            tip: None,
            work: run.join("worktree").join(&item),
            item,
            row: false,
            repo: repo.to_path_buf(),
            run: run.to_path_buf(),
            cleaned: false,
        };
        sh(
            lc,
            &["create-bead", &scratch.item, "--repo", name, "--ready"],
            None,
        )?;
        scratch.row = true;
        Ok(scratch)
    }

    /// A held item is in no landing pool, so the drill's submit can never land, however it ends.
    fn hold(&self) -> Result<(), String> {
        (self.sh)(
            &self.lc,
            &[
                "hold",
                &self.item,
                "manual",
                "--reason",
                "box drill scratch item: never lands, dropped by the drill",
                "--purpose",
                "sequence",
            ],
            None,
        )
        .map(drop)
    }

    /// The drill's branch and worktree at `landing`, with the drill's one commit on it.
    pub fn cut(&mut self, landing: &str) -> Result<(), String> {
        let repo = self.repo.display().to_string();
        let work = self.work.display().to_string();
        let branch = format!("spira/{}", self.item);
        let git = |args: &[&str]| (self.sh)("git", args, None);
        let commit = format!("{landing}^{{commit}}");
        let base = git(&["-C", &repo, "rev-parse", "--verify", &commit])?;
        let base = base.trim().to_string();
        self.tip = Some(base.clone());
        git(&[
            "-C", &repo, "worktree", "add", "-q", "-b", &branch, &work, &base,
        ])?;
        let file = self.work.join("box-drill.txt");
        std::fs::write(&file, format!("{}\n", self.item))
            .map_err(|e| format!("{}: {e}", file.display()))?;
        git(&["-C", &work, "add", "box-drill.txt"])?;
        // A source file too, or the plain build skips without asking for what it builds with. One
        // of a crate with no library, which nothing depends on.
        let mains = git(&["-C", &work, "ls-files", ":(glob)*/src/main.rs"])?;
        let main = mains
            .lines()
            .find(|p| !self.work.join(p).with_file_name("lib.rs").exists());
        if let Some(main) = main {
            let path = self.work.join(main);
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, b"\n// box drill\n"))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            git(&["-C", &work, "add", main])?;
        }
        let message = format!("{}: box drill", self.item);
        git(&[
            "-C",
            &work,
            "-c",
            "user.name=box-drill",
            "-c",
            "user.email=box-drill@spira.local",
            "commit",
            "-q",
            "-m",
            &message,
        ])?;
        self.tip = Some(git(&["-C", &work, "rev-parse", "HEAD"])?.trim().to_string());
        Ok(())
    }

    /// What could not be removed.
    pub fn clean(&mut self) -> Vec<String> {
        if std::mem::replace(&mut self.cleaned, true) {
            return Vec::new();
        }
        let mut left = Vec::new();
        let mut run = |program: &str, args: &[&str]| {
            (self.sh)(program, args, None)
                .map_err(|why| left.push(why))
                .ok()
        };
        let reason = "the box drill ended";
        if self.row {
            run(&self.lc, &["drop-bead", &self.item, "--reason", reason]);
        } else {
            run(
                &self.lc,
                &["content", "close", &self.item, "--reason", reason],
            );
        }
        let repo = self.repo.display().to_string();
        let work = self.work.display().to_string();
        let branch = format!("spira/{}", self.item);
        if self.work.exists() {
            run(
                "git",
                &["-C", &repo, "worktree", "remove", "--force", &work],
            );
        }
        let name = format!("refs/heads/{branch}");
        let found = run(
            "git",
            &["-C", &repo, "for-each-ref", "--format=%(objectname)", &name],
        );
        let kept = match found.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(at) if self.tip.as_deref() == Some(at) => {
                // The caller argument skips the content fence: the drill's commit never lands.
                run(
                    &self.hel,
                    &[
                        "destroy-branch",
                        &self.item,
                        &branch,
                        &repo,
                        reason,
                        "box-drill",
                    ],
                );
                None
            }
            Some(at) => Some(format!(
                "{branch} in {repo} is kept: it is at {at}, which holds commits the drill did not make"
            )),
        };
        left.extend(kept);
        let prefix = format!("{}.", self.item);
        for entry in std::fs::read_dir(&self.run).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let path = entry.path();
                if let Err(e) =
                    std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path))
                {
                    left.push(format!("{}: {e}", path.display()));
                }
            }
        }
        left
    }
}

fn left_behind(left: &[String]) {
    for why in left {
        eprintln!("box-drill: left behind: {why}");
    }
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        left_behind(&self.clean());
    }
}

/// What each command did, and what the drill could not remove.
type Ran = (Vec<(&'static str, Option<String>)>, Vec<String>);

/// Runs the drill.
fn drill(args: &Args, stop: &Stop) -> Result<Ran, String> {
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

    let (tool_name, tool, sign_in) = if args.stand_in {
        let script = home.join(STAND_IN).display().to_string();
        let tool = ToolSection {
            command: vec![system_paths::BIN_BASH.to_string(), script],
            dirs: vec![home.display().to_string()],
            ..ToolSection::default()
        };
        ("stand-in".to_string(), tool, None)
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
        (entry.tool, tool, Some(entry.path))
    };

    let lc = tool_path("spira-lc")?;
    let hel = tool_path("hel")?;
    let pid = std::process::id();
    let mut scratch = Scratch::create(&output, &lc, &hel, &name, &repo, &run)?;
    let (item, work) = (scratch.item.clone(), scratch.work.clone());
    let signin = match sign_in {
        Some(dir) => dir,
        None => {
            let dir = run.join(format!("{item}.signin"));
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            dir
        }
    };

    let start = RealProcs
        .start_of(pid)
        .ok_or("cannot read this process's start")?;
    let holder = format!("dwarf-drill@{pid}.{start}");
    let claim = BeadEventKind::Claim {
        holder: holder.clone(),
        lease_until: crate::util::now_epoch() + DRILL_SECS as i64,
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
    scratch
        .hold()
        .map_err(|e| format!("cannot hold the scratch item off the landing pool: {e}"))?;

    scratch.cut(&landing)?;
    let work_s = work.display().to_string();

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
    // A session's TMPDIR is inside its worktree, which the box hands to its second user.
    let tmp = crate::run::Run::make_session_tmpdir(&work)
        .map_err(|(dir, e)| format!("{}: {e}", dir.display()))?;
    env.insert("TMPDIR".to_string(), tmp.display().to_string());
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
    boxed.builds = Some(crate::boxed::Builds {
        bases: spira_config::build_dir::configured_bases(),
        repo: name.clone(),
        ceiling: spira_config::process::cfg_parse(spira_config::build_dir::CEILING_ENV)?,
    });
    let stdin = run.join(format!("{item}.drill.in"));
    std::fs::write(&stdin, "").map_err(|e| format!("{}: {e}", stdin.display()))?;
    let session = SessionSpec {
        prog: system_paths::BIN_SH.to_string(),
        args: vec!["-c".to_string(), script(&args.test)],
        stdin_file: stdin,
        log: log.clone(),
        cwd: work.clone(),
        env,
        timeout: Some(DRILL_SECS),
        halted: None,
        boxed: Some(boxed),
    };
    let rc = RealLauncher.run(&session, stop);
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    let ended = ended(stop, rc, &said);
    drop(door);
    Ok((report(&said, &ended), scratch.clean()))
}

/// Exit 0 every command ran and nothing is left, 1 otherwise, 2 the drill could not be set up.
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
    for sig in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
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
        Ok((lines, left)) => {
            for (name, refused) in &lines {
                println!("{}", line(name, refused.as_deref()));
            }
            left_behind(&left);
            i32::from(!left.is_empty() || lines.iter().any(|(_, refused)| refused.is_some()))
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
        assert_eq!(
            lines[2].1.as_deref(),
            Some("the box was ended while it ran (rc=137); it had said: half")
        );
        assert!(lines[7]
            .1
            .as_deref()
            .unwrap()
            .contains("before it ran: rc=137"));
    }

    #[test_id(tdr4u6s)]
    #[test]
    fn a_box_that_ends_before_a_command_runs_gives_its_own_reason() {
        let stop = Stop::default();
        let said = ended(&stop, 1, "box: cannot listen\n");
        assert_eq!(said, "rc=1; it had said: box: cannot listen");
        stop.fail_executor("the box could not be set up: no engine");
        let said = ended(&stop, 1, "");
        assert_eq!(said, "the box could not be set up: no engine");
        stop.refuse_usage(spira_config::tool_usage::Gate::Unreadable(
            "Please sign in".to_string(),
        ));
        let lines = report("", &ended(&stop, crate::boxed::USAGE_REFUSED, ""));
        assert_eq!(
            line(lines[0].0, lines[0].1.as_deref()),
            "work prime: refused: the box ended before it ran: its usage could not be read (Please sign in)"
        );
    }

    #[test_id(tdr8k4q)]
    #[test]
    fn the_script_runs_the_eight_commands_and_delivers_the_question_to_nobody() {
        let script = script(&words("-p a it's"));
        let ran: Vec<&str> = script
            .lines()
            .filter_map(|l| l.strip_prefix("r "))
            .filter_map(|l| l.split(' ').next())
            .collect();
        assert_eq!(ran, COMMANDS);
        assert!(script.contains(r"work test '-p' 'a' 'it'\''s'"), "{script}");
        let ask = script.lines().find(|l| l.starts_with("r ask ")).unwrap();
        assert!(ask.contains(" --dry-run <<"), "{ask}");
        assert!(script.contains(ASK_BODY), "{script}");
        assert_eq!(
            mail::cmds::ask_shape_gaps(ASK_CLASS, ASK_DEFAULT, ASK_BODY),
            Vec::<String>::new()
        );
    }

    /// Answers each host command, records it, and fails those holding `fails`.
    fn host<'a>(
        ran: &'a std::cell::RefCell<Vec<String>>,
        fails: &'static str,
    ) -> impl Fn(&str, &[&str], Option<&str>) -> Result<String, String> + 'a {
        move |program, args, _| {
            let line = format!("{program} {}", args.join(" "));
            ran.borrow_mut().push(line.clone());
            if !fails.is_empty() && line.contains(fails) {
                return Err(format!("`{line}` failed"));
            }
            Ok(match line {
                l if l.starts_with("lc content create") => "Created issue: sp-ab1\n".to_string(),
                l if l.contains("for-each-ref") => "abc123\n".to_string(),
                _ => String::new(),
            })
        }
    }

    #[test_id(tdr6c1w)]
    #[test]
    fn a_scratch_item_is_held_off_landing_and_cleaned_with_what_is_left_named() {
        let dir = testkit::TempDir::new("drill");
        std::fs::write(dir.path().join("sp-ab1.drill.log"), "").unwrap();
        std::fs::write(dir.path().join("sp-ab10.log"), "").unwrap();
        let ran = std::cell::RefCell::new(Vec::new());
        let sh = host(&ran, "drop-bead");
        let mut scratch =
            Scratch::create(&sh, "lc", "hel", "r", Path::new("r.git"), dir.path()).unwrap();
        scratch.hold().unwrap();
        scratch.tip = Some("abc123".to_string());
        let left = scratch.clean();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].contains("drop-bead sp-ab1"), "{left:?}");
        let said = ran.borrow().join("\n");
        assert!(said.contains("lc hold sp-ab1 manual --reason"), "{said}");
        assert!(
            said.contains("hel destroy-branch sp-ab1 spira/sp-ab1 r.git"),
            "{said}"
        );
        assert!(!dir.path().join("sp-ab1.drill.log").exists());
        assert!(dir.path().join("sp-ab10.log").exists());
    }

    #[test_id(tq6wn3d)]
    #[test]
    fn the_drills_commit_changes_a_source_file_of_a_crate_nothing_depends_on() {
        let dir = testkit::TempDir::new("drill-cut");
        let repo = dir.join("repo");
        for file in ["a/src/lib.rs", "a/src/main.rs", "b/src/main.rs"] {
            std::fs::create_dir_all(repo.join(file).parent().unwrap()).unwrap();
            std::fs::write(repo.join(file), "\n").unwrap();
        }
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        testkit::git(&repo, &["add", "-A"]);
        testkit::git(&repo, &["commit", "-qm", "base"]);
        let sh = |program: &str, args: &[&str], stdin: Option<&str>| match program {
            "git" => output(program, args, stdin),
            _ => Ok("Created issue: sp-ab1\n".to_string()),
        };
        let mut scratch = Scratch::create(&sh, "lc", "hel", "r", &repo, dir.path()).unwrap();
        scratch.cut("main").unwrap();
        assert_eq!(
            testkit::git(&repo, &["diff", "--name-only", "main", "spira/sp-ab1"]),
            "b/src/main.rs\nbox-drill.txt"
        );
    }

    #[test_id(tdr3n9x)]
    #[test]
    fn an_item_with_no_lifecycle_row_is_closed_as_content() {
        let dir = testkit::TempDir::new("drill");
        let ran = std::cell::RefCell::new(Vec::new());
        let sh = host(&ran, "create-bead");
        assert!(Scratch::create(&sh, "lc", "hel", "r", Path::new("r.git"), dir.path()).is_err());
        let said = ran.borrow().join("\n");
        assert!(said.contains("lc content close sp-ab1 --reason"), "{said}");
        assert!(!said.contains("drop-bead"), "{said}");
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
        assert_eq!(parse(&argv(&[])).unwrap().test, ["-p", "bias-pure"]);
        assert!(parse(&argv(&["--stand-in", "--sign-in", "a:b"])).is_err());
        assert!(parse(&argv(&["--repo"])).is_err());
    }
}
