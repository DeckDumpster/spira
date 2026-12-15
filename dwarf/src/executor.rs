//! Where a persona's item session runs. `local` is the built-in executor (`session::RealLauncher`);
//! a registered one is an adapter program named in `[executor.<name>]`, driven through verbs
//! with the request file this module writes. Dwarf keeps the claim, the brief, the lease,
//! the trace, the verdict and the teardown whichever executor places the session.
//!
//! The adapter's verbs, request and duties are documented in dwarf/README.md.

use serde::Serialize;
use spira_config::bounded::bounded_for;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::session::{self, Launcher, Proc, SessionClock, SessionSpec, Stop, WallClock};

/// A step other than the session itself ends at this many seconds.
pub const STEP_DEADLINE_SECS: &str = "300";
const PROBE_DEADLINE_SECS: &str = "5";
const PROBE_EVERY: Duration = Duration::from_secs(1);

/// A registered executor: its name and the adapter's argv before the verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub name: String,
    pub argv: Vec<String>,
}

/// `persona.<name>.executor` from the config document: `None` for `local` (named or not). A
/// persona naming an executor the document does not register is an `Err`, never `local`.
pub fn resolve(persona: &str, spec: &str) -> Result<Option<Registered>, String> {
    if spec.is_empty() {
        return Ok(None);
    }
    let doc = spira_config::load(Path::new(spec))?;
    let Some(name) = doc.persona.get(persona).and_then(|p| p.executor.clone()) else {
        return Ok(None);
    };
    named(&doc, spec, &format!("persona.{persona}.executor"), &name)
}

/// The executor `name` resolves to in the document at `spec` now: `None` for `local`, an `Err`
/// for one the document does not register, whatever recorded the name (`what`).
pub fn resolve_named(spec: &str, what: &str, name: &str) -> Result<Option<Registered>, String> {
    let doc = spira_config::load(Path::new(spec))?;
    named(&doc, spec, what, name)
}

fn named(
    doc: &spira_config::SpiraToml,
    spec: &str,
    what: &str,
    name: &str,
) -> Result<Option<Registered>, String> {
    if name == spira_config::LOCAL_EXECUTOR {
        return Ok(None);
    }
    let section = doc.executor.get(name).ok_or_else(|| {
        format!("{what} names executor {name:?}, which is not registered in {spec}")
    })?;
    if section.command.is_empty() {
        return Err(format!("executor.{name}.command is empty in {spec}"));
    }
    Ok(Some(Registered {
        name: name.to_string(),
        argv: section.command.clone(),
    }))
}

/// What dwarf knows about the session that the adapter needs; no forge credential and no agent
/// sign-in secret is among it.
pub struct Placement {
    pub bead: String,
    pub persona: String,
    pub repo: PathBuf,
    pub branch: String,
    pub commit: String,
    pub store_address: PathBuf,
    pub run_dir: PathBuf,
    pub system_prompt: String,
    pub task: String,
    /// The attempt this session runs under, and the control store that records its executor.
    pub attempt: Option<AttemptLink>,
}

/// The attempt the dwarf was started under, with the store address that holds it.
pub struct AttemptLink {
    pub id: String,
    pub lc: spira_store::lc_call::LcClient,
}

impl AttemptLink {
    /// Records the placement the adapter reported. A store that refuses or does not answer is an `Err`.
    pub fn place(&self, [allocation, engine, model]: &[String; 3]) -> Result<(), String> {
        let r = self
            .lc
            .call(&[
                "place-attempt",
                &self.id,
                "--allocation",
                allocation,
                "--engine",
                engine,
                "--model",
                model,
            ])
            .map_err(|e| e.to_string())?;
        if r.code == 0 {
            return Ok(());
        }
        Err(format!(
            "attempt {} could not record its placement: spira-lc exited {}: {}",
            self.id,
            r.code,
            r.why()
        ))
    }

    /// Records `executor` on the attempt, so the controller can ask that adapter whether the
    /// invocation ended. A store that refuses or does not answer is an `Err`.
    pub fn record(&self, executor: &str) -> Result<(), String> {
        let r = self
            .lc
            .call(&["executor-attempt", &self.id, "--executor", executor])
            .map_err(|e| e.to_string())?;
        if r.code == 0 {
            return Ok(());
        }
        Err(format!(
            "attempt {} could not record executor {executor}: spira-lc exited {}: {}",
            self.id,
            r.code,
            r.why()
        ))
    }
}

/// Where the adapter reports having placed the session: three non-empty strings.
#[derive(Debug, serde::Deserialize)]
struct Reported {
    allocation: Option<String>,
    engine: Option<String>,
    model: Option<String>,
}

fn reported_placement(file: &Path) -> Result<Option<[String; 3]>, String> {
    if !file.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("the placement file {} cannot be read: {e}", file.display()))?;
    let r: Reported = serde_json::from_str(&text).map_err(|e| {
        format!(
            "the placement file {} is not a placement object: {e}",
            file.display()
        )
    })?;
    let field = |name: &str, v: Option<String>| {
        v.filter(|v| !v.trim().is_empty()).ok_or_else(|| {
            format!(
                "the placement file {} holds no non-empty {name}",
                file.display()
            )
        })
    };
    Ok(Some([
        field("allocation", r.allocation)?,
        field("engine", r.engine)?,
        field("model", r.model)?,
    ]))
}

#[derive(Serialize)]
struct Request<'a> {
    executor: &'a str,
    attempt: Option<&'a str>,
    bead: &'a str,
    persona: &'a str,
    repo: &'a Path,
    branch: &'a str,
    commit: &'a str,
    worktree: &'a Path,
    run_dir: &'a Path,
    store_address: &'a Path,
    log: &'a Path,
    failure_file: &'a Path,
    placement_file: &'a Path,
    compile_marks: Option<PathBuf>,
    system_prompt: &'a str,
    task: &'a str,
    prog: &'a str,
    args: &'a [String],
    env: &'a BTreeMap<String, String>,
}

impl Registered {
    fn verb(&self, verb: &str, request: &Path, secs: &str) -> Result<std::process::Output, String> {
        let (prog, rest) = self
            .argv
            .split_first()
            .expect("resolve refuses an empty command");
        bounded_for(prog, secs)
            .kill_tree()
            .args(rest)
            .arg(verb)
            .arg(request)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .output()
            .map_err(|e| format!("cannot run executor {} `{verb}`: {e}", self.name))
    }

    fn step(&self, verb: &str, request: &Path) -> Result<(), String> {
        self.step_within(verb, request, STEP_DEADLINE_SECS)
    }

    fn step_within(&self, verb: &str, request: &Path, secs: &str) -> Result<(), String> {
        let out = self.verb(verb, request, secs)?;
        if out.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim();
        let code = out
            .status
            .code()
            .map_or("a signal".to_string(), |c| format!("exit {c}"));
        Err(format!(
            "executor {} `{verb}` failed ({code}){}{said}",
            self.name,
            if said.is_empty() { "" } else { ": " }
        ))
    }

    /// The processes under the agent, as the adapter reports them.
    pub fn procs(&self, request: &Path) -> Vec<Proc> {
        let Ok(out) = self.verb("procs", request, PROBE_DEADLINE_SECS) else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| {
                Some(Proc {
                    pid: u32::try_from(v["pid"].as_u64()?).ok()?,
                    start: v["start"].as_u64()?,
                    wchar: v["wchar"].as_u64(),
                    argv: v["argv"].as_str()?.to_string(),
                })
            })
            .collect()
    }
}

/// The verb that reports whether one attempt's invocation has ended.
pub const STATUS_VERB: &str = "status";

/// An adapter's answer to [`STATUS_VERB`]. Only `Ended` confirms; `Unanswered` is anything the
/// adapter did not say plainly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Ended,
    Running,
    Unanswered(String),
}

#[derive(Serialize)]
struct AttemptFile<'a> {
    executor: &'a str,
    attempt: &'a str,
}

/// Where the request that holds only an executor and an attempt is written.
pub fn attempt_request_path(run_dir: &Path, attempt: &str) -> PathBuf {
    run_dir.join(format!("{attempt}.status.json"))
}

impl Registered {
    /// Writes the attempt-only request (owner-only) that `status` and `stop` are asked with.
    pub fn write_attempt_request(&self, run_dir: &Path, attempt: &str) -> Result<PathBuf, String> {
        let path = attempt_request_path(run_dir, attempt);
        let body = serde_json::to_vec_pretty(&AttemptFile {
            executor: &self.name,
            attempt,
        })
        .map_err(|e| e.to_string())?;
        write_private(&path, &body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(path)
    }

    /// Asks `status` with `request`, cut at five seconds.
    pub fn status(&self, request: &Path) -> Invocation {
        let unanswered = |what: String, tail: &str| {
            let tail = tail.trim();
            Invocation::Unanswered(format!(
                "executor {} did not answer the `{STATUS_VERB}` verb ({what}){}{tail}",
                self.name,
                if tail.is_empty() { "" } else { ": " }
            ))
        };
        let out = match self.verb(STATUS_VERB, request, PROBE_DEADLINE_SECS) {
            Ok(o) => o,
            Err(e) => return Invocation::Unanswered(e),
        };
        let said = String::from_utf8_lossy(&out.stderr);
        match out.status.code() {
            Some(0) => {}
            Some(124 | 137) => return unanswered("cut at its deadline".into(), &said),
            Some(c) => return unanswered(format!("exit {c}"), &said),
            None => return unanswered("a signal".into(), &said),
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        match lines.as_slice() {
            ["ended"] => Invocation::Ended,
            ["running"] => Invocation::Running,
            [line] => unanswered(
                format!("answered {line:?}, not `ended` or `running`"),
                &said,
            ),
            _ => unanswered(format!("{} stdout lines, not one", lines.len()), &said),
        }
    }

    /// Asks `stop` with the attempt-only `request`, cut at five seconds.
    pub fn stop_attempt(&self, request: &Path) -> Result<(), String> {
        self.step_within("stop", request, PROBE_DEADLINE_SECS)
    }
}

/// The verb every registered adapter answers before a claim: whether a launch can run there.
pub const READY_VERB: &str = "ready";

/// An adapter's answer to [`READY_VERB`]. Only `open` claims; anything the adapter did not say
/// plainly is `Unreadable`, never read as open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Open,
    Unavailable(String),
    Unreadable(String),
}

/// What the adapter is asked about a launch.
pub struct ReadyRequest<'a> {
    pub persona: &'a str,
    pub profile: Option<&'a str>,
    pub agent: &'a str,
    pub model: &'a str,
}

#[derive(Serialize)]
struct ReadyFile<'a> {
    executor: &'a str,
    persona: &'a str,
    profile: Option<&'a str>,
    agent: &'a str,
    model: &'a str,
}

/// Where the readiness request for `persona`'s `profile` (the executor's name without a policy) is written.
pub fn ready_request_path(
    run_dir: &Path,
    persona: &str,
    profile: Option<&str>,
    executor: &str,
) -> PathBuf {
    run_dir.join(format!(
        "{persona}.{}.ready.json",
        profile.unwrap_or(executor)
    ))
}

impl Registered {
    /// Writes `ask` to `request` (owner-only) and runs the readiness verb through `exec`, cut at
    /// `secs`. A request that cannot be written is unreadable, never open.
    pub fn ask_ready(
        &self,
        exec: &dyn crate::ports::Exec,
        request: &Path,
        path: &str,
        secs: u64,
        ask: &ReadyRequest,
    ) -> Readiness {
        let body = serde_json::to_vec_pretty(&ReadyFile {
            executor: &self.name,
            persona: ask.persona,
            profile: ask.profile,
            agent: ask.agent,
            model: ask.model,
        })
        .map_err(|e| e.to_string())
        .and_then(|b| write_private(request, &b).map_err(|e| e.to_string()));
        if let Err(e) = body {
            return Readiness::Unreadable(format!(
                "executor {} was not asked the `{READY_VERB}` verb: cannot write {}: {e}",
                self.name,
                request.display()
            ));
        }
        let (prog, args) = self.ready_command(request, path, secs);
        self.readiness(&exec.exec(&prog, &args, None, None))
    }

    /// The program and arguments that run the readiness verb for `request`, cut at `secs`.
    pub fn ready_command(&self, request: &Path, path: &str, secs: u64) -> (String, Vec<String>) {
        let mut args = vec![
            "-i".to_string(),
            format!("PATH={path}"),
            "timeout".to_string(),
            "-k".to_string(),
            "5".to_string(),
            secs.to_string(),
        ];
        args.extend(self.argv.iter().cloned());
        args.push(READY_VERB.to_string());
        args.push(request.display().to_string());
        (system_paths::USR_BIN_ENV.to_string(), args)
    }

    /// The adapter's answer from its run: exit 0 and exactly one stdout line, `open` or
    /// `unavailable <why>`.
    pub fn readiness(&self, out: &crate::util::Out) -> Readiness {
        let said = out.stderr.trim();
        let tail = if said.is_empty() {
            String::new()
        } else {
            format!(": {said}")
        };
        let unread = |what: String| {
            Readiness::Unreadable(format!(
                "executor {} did not answer the `{READY_VERB}` verb ({what}){tail}",
                self.name
            ))
        };
        if out.code != 0 {
            return unread(match out.code {
                124 | 137 => "cut at its deadline".to_string(),
                c if c < 0 => "a signal".to_string(),
                c => format!("exit {c}"),
            });
        }
        let lines: Vec<&str> = out.stdout.lines().collect();
        let [line] = lines.as_slice() else {
            return unread(format!("{} stdout lines, not one", lines.len()));
        };
        if *line == "open" {
            return Readiness::Open;
        }
        match line.strip_prefix("unavailable ").map(str::trim) {
            Some(why) if !why.is_empty() => Readiness::Unavailable(why.to_string()),
            _ => unread(format!(
                "answered {line:?}, not `open` or `unavailable <why>`"
            )),
        }
    }
}

/// Where the request for `bead`'s session is written.
pub fn request_path(run_dir: &Path, bead: &str) -> PathBuf {
    run_dir.join(format!("{bead}.executor.json"))
}

pub struct AdapterLauncher {
    pub exec: Registered,
    pub place: Placement,
}

/// The wall clock, with the adapter asked whether a compile runs (at most once a second).
struct AdapterClock<'a> {
    base: &'a dyn SessionClock,
    exec: &'a Registered,
    request: &'a Path,
    last: std::cell::Cell<Option<(Duration, bool)>>,
}

impl SessionClock for AdapterClock<'_> {
    fn now(&self) -> Duration {
        self.base.now()
    }
    fn compiling(&self, _marks: &Path) -> bool {
        let now = self.base.now();
        if let Some((_, was)) = self.last.get().filter(|(at, _)| now < *at + PROBE_EVERY) {
            return was;
        }
        let compiling = self
            .exec
            .verb("compiling", self.request, PROBE_DEADLINE_SECS)
            .is_ok_and(|o| o.status.success());
        self.last.set(Some((now, compiling)));
        compiling
    }
    fn pause(&self, d: Duration) {
        self.base.pause(d);
    }
}

impl AdapterLauncher {
    /// The request file for `spec`, written owner-only.
    fn write_request(&self, spec: &SessionSpec) -> Result<(PathBuf, PathBuf, PathBuf), String> {
        let path = request_path(&self.place.run_dir, &self.place.bead);
        let failure = spec.log.with_extension("executor-failure");
        let _ = std::fs::remove_file(&failure);
        let placement = spec.log.with_extension("executor-placement");
        let _ = std::fs::remove_file(&placement);
        let marks = spec.timeout.map(|_| spec.log.with_extension("compiling"));
        let mut env = spec.env.clone();
        if let Some(m) = &marks {
            env.insert(
                spira_config::compile_clock::DIR_ENV.to_string(),
                m.display().to_string(),
            );
        }
        let request = Request {
            executor: &self.exec.name,
            attempt: self.place.attempt.as_ref().map(|a| a.id.as_str()),
            bead: &self.place.bead,
            persona: &self.place.persona,
            repo: &self.place.repo,
            branch: &self.place.branch,
            commit: &self.place.commit,
            worktree: &spec.cwd,
            run_dir: &self.place.run_dir,
            store_address: &self.place.store_address,
            log: &spec.log,
            failure_file: &failure,
            placement_file: &placement,
            compile_marks: marks,
            system_prompt: &self.place.system_prompt,
            task: &self.place.task,
            prog: &spec.prog,
            args: &spec.args,
            env: &env,
        };
        let body = serde_json::to_vec_pretty(&request).map_err(|e| e.to_string())?;
        write_private(&path, &body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok((path, failure, placement))
    }

    fn lost(&self, stop: &Stop, request: &Path, why: &str) -> i32 {
        match self.exec.step("stop", request) {
            Ok(()) => stop.fail_executor(why),
            Err(e) => stop.fail_executor(&format!("{why}; the remote stop was not confirmed: {e}")),
        }
        1
    }
}

pub fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(body)
}

impl Launcher for AdapterLauncher {
    fn run(&self, spec: &SessionSpec, stop: &Stop) -> i32 {
        self.run_on(spec, stop, &WallClock::default())
    }
}

impl AdapterLauncher {
    /// [`Launcher::run`] with the cap measured on `base`.
    pub fn run_on(&self, spec: &SessionSpec, stop: &Stop, base: &dyn SessionClock) -> i32 {
        use std::os::unix::process::CommandExt;
        if let Some(a) = &self.place.attempt {
            if let Err(e) = a.record(&self.exec.name) {
                stop.fail_executor(&e);
                return 1;
            }
        }
        let (request, failure, placement) = match self.write_request(spec) {
            Ok(r) => r,
            Err(e) => {
                stop.fail_executor(&e);
                return 1;
            }
        };
        if let Err(e) = self.exec.step("prepare", &request) {
            return self.lost(stop, &request, &failure_text(&failure).unwrap_or(e));
        }
        match reported_placement(&placement) {
            Err(e) => return self.lost(stop, &request, &e),
            Ok(Some(p)) => {
                if let Some(Err(e)) = self.place.attempt.as_ref().map(|a| a.place(&p)) {
                    return self.lost(stop, &request, &e);
                }
            }
            Ok(None) => {}
        }
        let (Ok(stdin), Ok(out)) = (
            std::fs::File::open(&spec.stdin_file),
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&spec.log),
        ) else {
            stop.fail_executor("cannot open the session's task or trace");
            return 1;
        };
        let Ok(err) = out.try_clone() else {
            stop.fail_executor("cannot open the session's trace");
            return 1;
        };
        let (prog, rest) = self
            .exec
            .argv
            .split_first()
            .expect("resolve refuses an empty command");
        let mut cmd = std::process::Command::new(prog);
        cmd.args(rest)
            .arg("run")
            .arg(&request)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .current_dir(&spec.cwd)
            .stdin(stdin)
            .stdout(out)
            .stderr(err)
            .process_group(0);
        let marks = spec.timeout.map(|_| spec.log.with_extension("compiling"));
        if let Some(m) = &marks {
            let _ = std::fs::create_dir_all(m);
        }
        let clock = AdapterClock {
            base,
            exec: &self.exec,
            request: &request,
            last: std::cell::Cell::new(None),
        };
        let rc = session::supervise(spec, stop, &clock, cmd, marks);
        if let Some(why) = failure_text(&failure) {
            return self.lost(stop, &request, &why);
        }
        if rc == 127 {
            return self.lost(
                stop,
                &request,
                &format!("executor {} adapter could not be started", self.exec.name),
            );
        }
        if let Err(e) = self.exec.step("sync", &request) {
            return self.lost(stop, &request, &e);
        }
        rc
    }
}

fn failure_text(file: &Path) -> Option<String> {
    let t = std::fs::read_to_string(file).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The before-submit step of a registered executor's door: commits reach the controller first.
pub fn sync_before_submit(
    exec: Registered,
    request: PathBuf,
) -> spira_store::session_door::BeforeSubmit {
    Box::new(move || exec.step("sync", &request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn spec(text: &str) -> (testkit::TempDir, String) {
        let dir = testkit::TempDir::new("dwarf-executor");
        let p = dir.join("doc.toml");
        std::fs::write(&p, text).unwrap();
        let spec = p.display().to_string();
        (dir, spec)
    }

    #[test_id(t0c4n8r)]
    #[test]
    fn a_persona_naming_no_executor_or_local_runs_on_local() {
        let (_d, s) = spec("[persona.builder]\nmodel = \"m\"\n[persona.czar]\nmodel = \"m\"\nexecutor = \"local\"\n");
        assert_eq!(resolve("builder", &s), Ok(None));
        assert_eq!(resolve("ops", &s), Ok(None));
        assert_eq!(resolve("absent", &s), Ok(None));
    }

    #[test_id(t8w2m5j)]
    #[test]
    fn a_registered_executor_resolves_to_its_adapter_and_an_unregistered_one_is_an_error_not_local()
    {
        let adapter = testkit::TempDir::new("dwarf-adapter").join("adapter");
        let adapter = adapter.display().to_string();
        let (_d, s) = spec(&format!("[executor.far]\ncommand = [\"{adapter}\", \"--zone\", \"b\"]\n[persona.builder]\nmodel = \"m\"\nexecutor = \"far\"\n"));
        assert_eq!(
            resolve("builder", &s),
            Ok(Some(Registered {
                name: "far".into(),
                argv: vec![adapter, "--zone".into(), "b".into()],
            }))
        );
        let (_d, s) = spec("[persona.builder]\nmodel = \"m\"\nexecutor = \"far\"\n");
        let e = resolve("builder", &s).unwrap_err();
        assert!(
            e.contains("persona.builder.executor") && e.contains("\"far\""),
            "{e}"
        );
    }

    #[test_id(tp9m3zc)]
    #[test]
    fn the_processes_an_adapter_reports_are_the_sessions_and_a_failing_probe_reports_none() {
        let dir = testkit::TempDir::new("dwarf-procs");
        let adapter = dir.join("adapter");
        testkit::write_exe(
            &adapter,
            "#!/bin/sh\n[ \"$1\" = procs ] || exit 1\n[ -e \"$0.down\" ] && exit 3\necho '{\"pid\":7,\"start\":100,\"wchar\":12,\"argv\":\"cargo build\"}'\necho 'not json'\necho '{\"pid\":8,\"start\":101,\"wchar\":null,\"argv\":\"sleep 5\"}'\n",
        );
        let exec = Registered {
            name: "far".into(),
            argv: vec![adapter.display().to_string()],
        };
        let got = exec.procs(&dir.join("request.json"));
        assert_eq!(
            got,
            vec![
                Proc {
                    pid: 7,
                    start: 100,
                    wchar: Some(12),
                    argv: "cargo build".into()
                },
                Proc {
                    pid: 8,
                    start: 101,
                    wchar: None,
                    argv: "sleep 5".into()
                },
            ]
        );
        std::fs::write(dir.join("adapter.down"), "").unwrap();
        assert!(exec.procs(&dir.join("request.json")).is_empty());
    }
}
