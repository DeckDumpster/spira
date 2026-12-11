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
}

#[derive(Serialize)]
struct Request<'a> {
    executor: &'a str,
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
        let out = self.verb(verb, request, STEP_DEADLINE_SECS)?;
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
    fn write_request(&self, spec: &SessionSpec) -> Result<(PathBuf, PathBuf), String> {
        let path = request_path(&self.place.run_dir, &self.place.bead);
        let failure = spec.log.with_extension("executor-failure");
        let _ = std::fs::remove_file(&failure);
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
            compile_marks: marks,
            system_prompt: &self.place.system_prompt,
            task: &self.place.task,
            prog: &spec.prog,
            args: &spec.args,
            env: &env,
        };
        let body = serde_json::to_vec_pretty(&request).map_err(|e| e.to_string())?;
        write_private(&path, &body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok((path, failure))
    }

    fn lost(&self, stop: &Stop, request: &Path, why: &str) -> i32 {
        stop.fail_executor(why);
        let _ = self.exec.step("stop", request);
        1
    }
}

fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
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
        let (request, failure) = match self.write_request(spec) {
            Ok(r) => r,
            Err(e) => {
                stop.fail_executor(&e);
                return 1;
            }
        };
        if let Err(e) = self.exec.step("prepare", &request) {
            return self.lost(stop, &request, &failure_text(&failure).unwrap_or(e));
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
        let (_d, s) = spec("[persona.builder]\nmodel = \"m\"\n[persona.ops]\nmodel = \"m\"\nexecutor = \"local\"\n");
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
