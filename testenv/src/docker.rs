//! The rootless-Docker backend behind [`ContainerRuntime`]. Every call goes to the one endpoint
//! `SPIRA_DOCKER_HOST` names; a tier runs on the image ID the fitness check resolved, and the
//! daemon and image it finds when it starts must be the ones the check recorded.

use crate::runtime::{
    self, ContainerRuntime, ExecOutcome, ExecRequest, RunRequest, TreeRemover, RC_BACKEND,
    RC_CANCELLED, RC_DEADLINE, RC_TIMEOUT,
};
use serde_json::json;
use spira_config::bounded::Counted as _;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Labels every container and volume `testenv` makes with the container name of its run, so a
/// removal takes this run's and nobody else's.
pub const OWNER_LABEL: &str = "spira.testenv.owner";
/// What a tier's record is named, beside its log.
pub const TIER_RECORD: &str = "container-backend";
const CHECK_RECORD: &str = "container-backend.check.json";
// not a path: the mount point inside the throwaway container that removes a run directory
const HELPER_MOUNT: &str = "/d";
pub(crate) const INFO: [&str; 3] = ["info", "--format", "{{json .}}"];
const EXIT_FORMAT: &str = "{{.State.Status}} {{.State.ExitCode}}";
const CPU_PROBE_CPUS: &str = "0.5";
/// What the container's `cpu.max` reads when [`CPU_PROBE_CPUS`] is applied.
const CPU_PROBE_QUOTA: &str = "50000 100000";
const CPU_PROBE_TIMEOUT: Duration = Duration::from_secs(60);
// A `wait` on a container not yet started returns at once, so the start is waited for first. How
// it ended is written down before the removal: the parent may only read after it.
const WATCHDOG: &str = r#"timeout "$1" sh -c '
while [ "$(docker -H "$1" container inspect --format "{{.State.Status}}" "$2")" = created ]; do sleep 1; done
docker -H "$1" wait "$2"' sh "$2" "$3" >/dev/null 2>&1
docker -H "$2" container inspect --format "$5" "$3" >"$4" 2>/dev/null
docker -H "$2" rm -f "$3" >/dev/null 2>&1"#;

/// The Docker client, bound to one endpoint.
pub trait DockerCli: Send + Sync {
    fn endpoint(&self) -> &str;
    /// `docker <args>`: stdout on rc 0, the error text otherwise; rc 127 when the client is missing.
    fn query(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome;
    /// `docker <args>` with its output in `out`, cut at `timeout` (rc 124), `deadline`
    /// (rc [`RC_DEADLINE`]) or cancellation (rc 130).
    fn run(
        &self,
        args: &[String],
        out: &Path,
        timeout: Option<Duration>,
        deadline: Option<Instant>,
    ) -> i32;
    /// `docker exec` for `req`, bounded by its timeout and its live deadline.
    fn exec(&self, req: &ExecRequest) -> ExecOutcome;
    /// Removes `container` once it ends or `bound` passes, from a process of its own that outlives
    /// `testenv`, leaving how it ended in `ended` first.
    fn watchdog(&self, container: &str, bound: Duration, ended: &Path) -> Result<(), String>;
}

/// The client on `PATH`. Nothing but the endpoint it is given chooses the daemon.
pub struct ProcDocker {
    endpoint: String,
    config_dir: PathBuf,
}

use spira_config::container_backend::CLIENT_ENV;

impl ProcDocker {
    pub fn new(endpoint: &str, scratch_root: &Path) -> Result<ProcDocker, String> {
        let config_dir = scratch_root.join("docker-config");
        fs::create_dir_all(&config_dir).map_err(|e| {
            format!(
                "cannot make the Docker client's config dir {}: {e}",
                config_dir.display()
            )
        })?;
        Ok(ProcDocker {
            endpoint: endpoint.into(),
            config_dir,
        })
    }

    pub fn command(&self, args: &[String]) -> Command {
        // batch-job: a tier's container runs for as long as the tier does; each query is cut at its caller's deadline
        let mut c = Command::new("docker");
        c.arg("-H").arg(&self.endpoint).args(args);
        for k in CLIENT_ENV {
            c.env_remove(k);
        }
        c.env("DOCKER_CONFIG", &self.config_dir);
        c
    }

    pub fn watchdog_command(
        &self,
        container: &str,
        bound: Duration,
        ended: &Path,
        env: Vec<(String, String)>,
    ) -> Command {
        // batch-job: bounded by `timeout`, which ends it when the container ends or `bound` passes
        let mut c = Command::new("sh");
        c.envs(env);
        c.args([
            "-c",
            WATCHDOG,
            "sh",
            &bound.as_secs().max(1).to_string(),
            &self.endpoint,
            container,
        ]);
        c.arg(ended).arg(EXIT_FORMAT);
        for k in CLIENT_ENV {
            c.env_remove(k);
        }
        c.env("DOCKER_CONFIG", &self.config_dir);
        c
    }
}

impl DockerCli for ProcDocker {
    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn query(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome {
        runtime::query(self.command(args), deadline)
    }

    fn run(
        &self,
        args: &[String],
        out: &Path,
        timeout: Option<Duration>,
        deadline: Option<Instant>,
    ) -> i32 {
        runtime::run_bounded(self.command(args), out, timeout, deadline)
    }

    fn exec(&self, req: &ExecRequest) -> ExecOutcome {
        runtime::exec_via(self.command(&runtime::engine_exec_args(req)), req)
    }

    fn watchdog(&self, container: &str, bound: Duration, ended: &Path) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        let env = spira_config::release_env::child_path_env_for_process()?;
        self.watchdog_command(container, bound, ended, env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .counted()
            .spawn()
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

/// What tells one daemon from another in a `docker info` answer, or None when it does not say.
/// Not `ID`: podman's Docker API makes a new one on every call.
pub fn daemon_identity(endpoint: &str, info: &str) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(info.trim()).ok()?;
    let field = |k: &str| info[k].as_str().filter(|v| !v.is_empty());
    Some(format!(
        "name={} root={} endpoint={endpoint}",
        field("Name")?,
        field("DockerRootDir")?
    ))
}

#[derive(Default)]
struct State {
    daemon_id: String,
    images: BTreeMap<String, String>,
}

pub struct Docker {
    cli: Arc<dyn DockerCli>,
    state: Arc<Mutex<State>>,
    exe: PathBuf,
    harness: PathBuf,
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

impl Docker {
    pub fn new(
        endpoint: &str,
        scratch_root: &Path,
        exe: PathBuf,
        harness: PathBuf,
    ) -> Result<Docker, String> {
        Ok(Docker {
            exe,
            harness,
            ..Docker::with_cli(Arc::new(ProcDocker::new(endpoint, scratch_root)?))
        })
    }

    pub fn with_cli(cli: Arc<dyn DockerCli>) -> Docker {
        Docker {
            cli,
            state: Arc::default(),
            exe: PathBuf::new(),
            harness: PathBuf::new(),
        }
    }

    fn unfit(&self, cause: &str, fix: &str) -> String {
        format!(
            "container backend docker at {}: {cause}. {fix}",
            self.cli.endpoint()
        )
    }

    fn ask(&self, a: &[&str]) -> ExecOutcome {
        self.cli.query(&args(a), None)
    }

    fn ok(&self, a: &[&str]) -> bool {
        self.ask(a).ok()
    }

    /// `docker info`, or the line saying why the daemon did not answer.
    fn info(&self) -> Result<String, String> {
        let o = self.ask(&INFO);
        match o.rc {
            0 => Ok(o.output),
            127 => Err(self.unfit(
                &format!("the docker client is not runnable ({})", o.output.trim()),
                "Put the pinned environment's docker client on PATH",
            )),
            _ => Err(self.unfit(
                &format!("the endpoint does not answer ({})", last_line(&o.output)),
                &format!(
                    "Start the rootless daemon and set {} to its socket",
                    spira_config::container_backend::DOCKER_HOST_KEY
                ),
            )),
        }
    }

    fn identity(&self, info: &str) -> Result<String, String> {
        daemon_identity(self.cli.endpoint(), info).ok_or_else(|| {
            self.unfit(
                "the daemon reports no Name and DockerRootDir",
                "Check the daemon",
            )
        })
    }

    /// The daemon's identity, and whether `info` vouches for its CPU quota.
    fn fit(&self) -> Result<(String, bool), String> {
        let answer = self.info()?;
        let info: serde_json::Value = serde_json::from_str(answer.trim()).map_err(|e| {
            self.unfit(
                &format!("`docker info` did not answer JSON ({e})"),
                "Check the daemon's version",
            )
        })?;
        let rootless = info["SecurityOptions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("name=rootless")));
        if !rootless {
            return Err(self.unfit(
                "the daemon is not rootless",
                "Run a rootless daemon: a rootful one gives the tier a host root",
            ));
        }
        if info["PidsLimit"].as_bool() != Some(true) {
            return Err(self.cannot_limit("pids", ""));
        }
        let quota = info["CpuCfsQuota"].as_bool() == Some(true);
        Ok((self.identity(&answer)?, quota))
    }

    fn cannot_limit(&self, what: &str, found: &str) -> String {
        self.unfit(
            &format!("the daemon cannot enforce the {what} limit"),
            &format!("{found}Rootless limits need cgroup v2 with systemd and the cpu and pids controllers delegated to the daemon's user"),
        )
    }

    /// podman's Docker API answers `CpuCfsQuota: false` on cgroup v2 whatever it enforces, so a
    /// daemon that does not vouch for itself is asked what a `--cpus` container really got.
    fn applies_cpus(&self, image_id: &str) -> Result<(), String> {
        let label = format!("{OWNER_LABEL}=cpu-limit-probe");
        let cpu_max = format!("{}/cpu.max", system_paths::SYS_FS_CGROUP);
        let answer = self.cli.query(
            &args(&[
                "run",
                "--rm",
                "--label",
                &label,
                "--network",
                "none",
                "--cpus",
                CPU_PROBE_CPUS,
                "--entrypoint",
                "cat",
                image_id,
                &cpu_max,
            ]),
            Some(Instant::now() + CPU_PROBE_TIMEOUT),
        );
        if answer.ok() && answer.output.trim() == CPU_PROBE_QUOTA {
            return Ok(());
        }
        Err(self.cannot_limit(
            "CPU",
            &format!(
                "A --cpus {CPU_PROBE_CPUS} probe container answered rc={} ({}), not {CPU_PROBE_QUOTA}. ",
                answer.rc,
                last_line(&answer.output)
            ),
        ))
    }

    /// The ID `image` has on the daemon; an absent one is pulled first when `pull` allows it.
    fn image_id(&self, image: &str, pull: bool) -> Result<String, String> {
        let inspect = |s: &Self| s.ask(&["image", "inspect", "--format", "{{.Id}}", image]);
        let mut o = inspect(self);
        if !o.ok() && !pull {
            return Err(self.unfit(
                &format!(
                    "the image {image} is not on the host ({}), and the offline profile never pulls",
                    last_line(&o.output)
                ),
                "Load it on the daemon first",
            ));
        }
        if !o.ok() {
            let pulled = self.ask(&["pull", image]);
            if !pulled.ok() {
                return Err(self.unfit(
                    &format!("cannot pull {image} ({})", last_line(&pulled.output)),
                    "Make the image available to the daemon",
                ));
            }
            o = inspect(self);
        }
        let id = o.output.trim().to_string();
        if o.ok() && !id.is_empty() {
            Ok(id)
        } else {
            Err(self.unfit(
                &format!(
                    "cannot resolve {image} to an image ID ({})",
                    last_line(&o.output)
                ),
                "Make the image available to the daemon",
            ))
        }
    }

    fn record(&self, daemon_id: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut v = json!({
            "backend": "docker",
            "endpoint": self.cli.endpoint(),
            "daemon_id": daemon_id,
        });
        if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        v
    }

    fn checked(&self, images: &[String], results: &Path, pull: bool) -> Result<(), String> {
        let (daemon_id, quota_reported) = self.fit()?;
        let mut ids = BTreeMap::new();
        for image in images {
            ids.insert(image.clone(), self.image_id(image, pull)?);
        }
        if !quota_reported {
            let Some(id) = ids.values().next() else {
                return Err(self.cannot_limit("CPU", "No image to probe it with. "));
            };
            self.applies_cpus(id)?;
        }
        let record = self.record(&daemon_id, json!({ "stage": "check", "images": ids }));
        fs::write(results.join(CHECK_RECORD), format!("{record}\n")).map_err(|e| {
            format!(
                "cannot record the backend check in {}: {e}",
                results.display()
            )
        })?;
        let mut s = self.state.lock().unwrap();
        s.daemon_id = daemon_id;
        s.images.extend(ids);
        Ok(())
    }

    fn volume_name(name: &str, i: usize) -> String {
        format!("{name}-ov{i}")
    }

    fn remove_volumes_of(&self, name: &str) {
        let filter = format!("label={OWNER_LABEL}={name}");
        let listed = self.ask(&["volume", "ls", "-q", "--filter", &filter]);
        for v in listed
            .output
            .lines()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            self.ask(&["volume", "rm", "-f", v]);
        }
    }

    /// A tier that ran: the container's exit code, or None when the daemon no longer says.
    fn exit_code(&self, name: &str) -> Option<i32> {
        let o = self.ask(&["container", "inspect", "--format", EXIT_FORMAT, name]);
        exited_code(&o.ok().then_some(o.output)?)
    }

    /// Starts the tier's container; the rc is the tier's, or one of the fault rcs.
    fn tier(&self, req: &RunRequest) -> Result<i32, String> {
        let name = &req.name;
        let (checked_daemon, image_id) = {
            let s = self.state.lock().unwrap();
            (s.daemon_id.clone(), s.images.get(&req.image).cloned())
        };
        let Some(image_id) = image_id.filter(|_| !checked_daemon.is_empty()) else {
            return Err(self.unfit(
                &format!(
                    "{} was not resolved by the check before the tier started",
                    req.image
                ),
                "Run the tier through a run, which checks the backend first",
            ));
        };
        let daemon = self.identity(&self.info()?)?;
        if daemon != checked_daemon {
            return Err(self.unfit(
                &format!("the daemon is {daemon}, not {checked_daemon} the check found"),
                "One run uses one daemon",
            ));
        }
        for (i, o) in req.overlay_mounts().iter().enumerate() {
            let volume = Self::volume_name(name, i);
            let opts = format!(
                "lowerdir={},upperdir={},workdir={},userxattr",
                o.lower.display(),
                o.upper.display(),
                o.work.display()
            );
            let label = format!("{OWNER_LABEL}={name}");
            let made = self.ask(&[
                "volume",
                "create",
                "--driver",
                "local",
                "--opt",
                "type=overlay",
                "--opt",
                "device=overlay",
                "--opt",
                &format!("o={opts}"),
                "--label",
                &label,
                &volume,
            ]);
            if !made.ok() {
                return Ok(crate::foreign::RC_PODMAN);
            }
        }
        let created = self.cli.query(&create_args(req, &image_id), None);
        if !created.ok() {
            return Ok(crate::foreign::RC_PODMAN);
        }
        let found = self.ask(&["container", "inspect", "--format", "{{.Image}}", name]);
        let found = found.output.trim();
        if found != image_id {
            return Err(self.unfit(
                &format!(
                    "{} is {found} in the container, not {image_id} the check found",
                    req.image
                ),
                "One run uses one image",
            ));
        }
        let tier_record = self.record(
            &daemon,
            json!({ "stage": "tier", "container": name, "image": req.image, "image_id": found }),
        );
        let record_file = req.output.with_extension(format!("{TIER_RECORD}.json"));
        let _ = fs::write(record_file, format!("{tier_record}\n"));
        let ended = req.output.with_extension(format!("{TIER_RECORD}.exit"));
        let _ = fs::remove_file(&ended);
        if req.ends_itself {
            if let Some(end) = req.container_end(Instant::now()) {
                if let Err(e) = self.cli.watchdog(name, end, &ended) {
                    self.ask(&["rm", "-f", name]);
                    return Err(self.unfit(
                        &format!("cannot arm the container's end ({e})"),
                        "A tier that cannot end itself is not started",
                    ));
                }
            }
        }
        let rc = self.cli.run(
            &args(&["start", "-a", name]),
            &req.output,
            req.timeout,
            req.deadline,
        );
        if matches!(rc, RC_TIMEOUT | RC_DEADLINE | RC_CANCELLED) {
            self.ask(&["rm", "-f", name]);
            return Ok(rc);
        }
        Ok(self
            .exit_code(name)
            .or_else(|| exited_code(&fs::read_to_string(&ended).ok()?))
            .unwrap_or(crate::foreign::RC_PODMAN))
    }
}

/// The code in an [`EXIT_FORMAT`] answer, when it is of a container that exited.
fn exited_code(text: &str) -> Option<i32> {
    let (status, code) = text.trim().split_once(' ')?;
    (status == "exited").then(|| code.parse().ok())?
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_string()
}

/// `docker create` for a tier: the mounts, environment, CPU share and pids limit a Podman tier
/// gets, on the image ID the check resolved, and nothing added.
pub fn create_args(req: &RunRequest, image_id: &str) -> Vec<String> {
    let mut a = args(&["create", "--name", &req.name, "--label"]);
    a.push(format!("{OWNER_LABEL}={}", req.name));
    a.push("-v".into());
    a.push(format!("{}:{}:Z", req.mount.display(), req.workdir));
    for (host, ctr) in req.shared_mounts() {
        a.push("-v".into());
        a.push(format!("{}:{ctr}:z", host.display()));
    }
    for (host, ctr) in &req.ro_mounts {
        a.push("-v".into());
        a.push(format!("{}:{ctr}:ro,z", host.display()));
    }
    for (i, o) in req.overlay_mounts().iter().enumerate() {
        a.push("-v".into());
        a.push(format!("{}:{}", Docker::volume_name(&req.name, i), o.ctr));
    }
    if let Some(c) = &req.cpus {
        a.push("--cpus".into());
        a.push(c.clone());
    }
    if let Some(n) = req.pids_limit {
        a.push(runtime::PIDS_LIMIT_FLAG.into());
        a.push(n.to_string());
    }
    if req.offline {
        a.extend(runtime::OFFLINE_FLAGS.map(String::from));
    }
    a.push("-w".into());
    a.push(req.workdir.clone());
    for (k, v) in &req.env {
        a.push("-e".into());
        a.push(format!("{k}={v}"));
    }
    a.push(image_id.into());
    a.extend(req.argv.iter().cloned());
    a
}

impl ContainerRuntime for Docker {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        let rc = match self.tier(req) {
            Ok(rc) => rc,
            Err(line) => {
                let _ = fs::write(&req.output, format!("{line}\n"));
                return ExecOutcome {
                    rc: RC_BACKEND,
                    output: line,
                };
            }
        };
        ExecOutcome {
            rc,
            output: runtime::read_lossy(&req.output),
        }
    }

    fn exec(&self, req: &ExecRequest) -> ExecOutcome {
        self.cli.exec(req)
    }

    fn inspect(&self, name: &str, format: &str) -> Option<String> {
        let o = self.ask(&["container", "inspect", "--format", format, name]);
        let s = o.output.trim().to_string();
        (o.ok() && !s.is_empty()).then_some(s)
    }

    fn daemon(&self) -> Option<spira_config::container_backend::Backend> {
        Some(spira_config::container_backend::Backend::Docker {
            endpoint: self.cli.endpoint().to_string(),
        })
    }

    fn gone(&self, id: &str) -> bool {
        crate::runtime::answers_gone(&self.ask(&[
            "container",
            "inspect",
            "--format",
            "{{.Id}}",
            id,
        ]))
    }

    fn exists(&self, name: &str) -> bool {
        let filter = format!("name=^/{name}$");
        let o = self.ask(&["ps", "-a", "-q", "--filter", &filter]);
        !o.ok() || !o.output.trim().is_empty()
    }

    fn names_with_prefix(&self, prefix: &str) -> Vec<String> {
        let filter = format!("name=^/{prefix}");
        let o = self.ask(&["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"]);
        if !o.ok() {
            return Vec::new();
        }
        o.output
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(prefix))
            .map(str::to_string)
            .collect()
    }

    fn list_containers(&self) -> Result<Vec<String>, String> {
        runtime::listed(&self.ask(&["ps", "-a", "--format", "{{.Names}}"]))
    }

    fn inspect_container(&self, name: &str) -> Result<Option<crate::whose::Container>, String> {
        runtime::inspected(&self.ask(&["container", "inspect", name]))
    }

    fn purge(&self, name: &str) {
        self.ok(&["rm", "-f", name]);
        self.remove_volumes_of(name);
        let base = crate::fixture::volume_base(name);
        for suffix in ["cargo-reg", "cargo-git"] {
            self.ok(&["volume", "rm", &format!("{base}-{suffix}")]);
        }
    }

    fn rename(&self, from: &str, to: &str) -> bool {
        self.ok(&["rename", from, to])
    }

    fn testenv_detached(&self, args: &[String]) {
        runtime::testenv_detached(&self.exe, &self.harness, args)
    }

    fn testenv(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome {
        runtime::testenv_container(&self.exe, &self.harness, args, deadline)
    }

    fn copy_out(
        &self,
        name: &str,
        from: &str,
        to: &Path,
        deadline: Option<Instant>,
    ) -> Result<(), String> {
        let out = self.cli.query(
            &args(&["cp", &format!("{name}:{from}"), &to.display().to_string()]),
            deadline,
        );
        if out.ok() {
            Ok(())
        } else {
            Err(format!("docker cp {name}:{from} rc={}", out.rc))
        }
    }

    fn check_backend(&self, images: &[String], results: &Path) -> Result<(), String> {
        self.checked(images, results, true)
    }

    fn check_offline(&self, images: &[String], results: &Path) -> Result<(), String> {
        self.checked(images, results, false)
    }

    fn check_access(&self, req: &RunRequest) -> ExecOutcome {
        let probe = crate::offline::probe(req);
        let Some(image_id) = self.state.lock().unwrap().images.get(&probe.image).cloned() else {
            return ExecOutcome {
                rc: RC_BACKEND,
                output: self.unfit(
                    &format!("{} was not resolved by the check", probe.image),
                    "Run the tier through a run, which checks the backend first",
                ),
            };
        };
        let mut a = create_args(&probe, &image_id);
        a[0] = "run".into();
        a.insert(1, "--rm".into());
        let answer = self.cli.query(
            &crate::offline::with_sh_entrypoint(a),
            runtime::probe_deadline(&probe),
        );
        if !answer.ok() {
            self.ask(&["rm", "-f", &probe.name]);
        }
        answer
    }

    fn tree_remover(&self) -> TreeRemover {
        let (cli, state) = (self.cli.clone(), self.state.clone());
        Arc::new(move |dir| {
            let _ = fs::remove_dir_all(dir);
            if !dir.exists() {
                return true;
            }
            let image = state
                .lock()
                .unwrap()
                .images
                .values()
                .next()
                .cloned()
                .or_else(|| {
                    let o = cli.query(&args(&["image", "ls", "-q"]), None);
                    o.ok()
                        .then(|| o.output.lines().next().map(|l| l.trim().to_string()))
                        .flatten()
                        .filter(|l| !l.is_empty())
                });
            if let Some(image) = image {
                let mount = format!("{}:{HELPER_MOUNT}", dir.display());
                let (upper, work) = (
                    format!("{HELPER_MOUNT}/upper"),
                    format!("{HELPER_MOUNT}/work"),
                );
                cli.query(
                    &args(&[
                        "run",
                        "--rm",
                        "--label",
                        &format!("{OWNER_LABEL}=run-dir-removal"),
                        "--network",
                        "none",
                        "--entrypoint",
                        "rm",
                        "-v",
                        &mount,
                        &image,
                        "-rf",
                        &upper,
                        &work,
                    ]),
                    None,
                );
            }
            let _ = fs::remove_dir_all(dir);
            !dir.exists()
        })
    }
}

#[cfg(test)]
pub mod scripted {
    //! A Docker client answering from an in-memory daemon: it keeps every call it was given and
    //! runs no program.
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Tier {
        Exit(i32),
        Timeout,
        Deadline,
        Cancelled,
        LosesTheDaemon,
    }

    #[derive(Clone, Debug)]
    pub struct Ctr {
        pub name: String,
        pub owner: String,
        pub image_id: String,
        pub exit: i32,
    }

    pub struct Daemon {
        pub calls: Vec<Vec<String>>,
        pub info: serde_json::Value,
        /// Answer a new `ID` on every `info`, as podman's Docker API does.
        pub fresh_ids: bool,
        pub images: BTreeMap<String, String>,
        pub pullable: BTreeMap<String, String>,
        pub containers: Vec<Ctr>,
        /// What `container inspect` describes a container as, by name; unset is its name alone.
        pub described: BTreeMap<String, serde_json::Value>,
        /// Names `rm` leaves standing.
        pub stuck: Vec<String>,
        pub volumes: Vec<(String, String)>,
        pub tiers: BTreeMap<String, Tier>,
        pub watchdogs: Vec<(String, Duration)>,
        /// Where each armed watchdog leaves how its container ended.
        pub ended: BTreeMap<String, PathBuf>,
        pub down: Option<i32>,
        pub starts: Vec<(String, Option<Duration>)>,
        pub create_reports_image: Option<String>,
        pub exec_rc: i32,
        pub exec_output: String,
        /// What a started tier does, given its `create` arguments; its answer is the exit code.
        pub on_start: Option<StartHook>,
        /// What the daemon answers the offline profile's access probe with; None = granted.
        pub probe_refusal: Option<String>,
        /// What `cpu.max` reads in a container run with `--cpus`; None = the daemon rejects it.
        pub cpu_max: Option<String>,
    }

    pub type StartHook = Arc<dyn Fn(&[String]) -> i32 + Send + Sync>;

    pub struct Scripted {
        pub endpoint: String,
        pub daemon: Mutex<Daemon>,
    }

    pub const ENDPOINT: &str = "unix:///run/user/1000/docker.sock";
    pub fn identity() -> String {
        format!("name=host root=store endpoint={ENDPOINT}")
    }

    pub fn fit_info(id: &str) -> serde_json::Value {
        json!({
            "ID": id,
            "Name": "host",
            "DockerRootDir": "store",
            "SecurityOptions": ["name=seccomp,profile=builtin", "name=rootless", "name=cgroupns"],
            "CpuCfsQuota": true,
            "PidsLimit": true,
        })
    }

    impl Scripted {
        pub fn new() -> Arc<Scripted> {
            Arc::new(Scripted {
                endpoint: ENDPOINT.into(),
                daemon: Mutex::new(Daemon {
                    calls: vec![],
                    info: fit_info("daemon-1"),
                    fresh_ids: false,
                    images: [("i".to_string(), "sha256:aaaa".to_string())].into(),
                    pullable: BTreeMap::new(),
                    containers: vec![],
                    described: BTreeMap::new(),
                    stuck: vec![],
                    volumes: vec![],
                    tiers: BTreeMap::new(),
                    watchdogs: vec![],
                    ended: BTreeMap::new(),
                    down: None,
                    starts: vec![],
                    create_reports_image: None,
                    exec_rc: 0,
                    exec_output: String::new(),
                    on_start: None,
                    probe_refusal: None,
                    cpu_max: None,
                }),
            })
        }
        pub fn with(&self, f: impl FnOnce(&mut Daemon)) {
            f(&mut self.daemon.lock().unwrap());
        }
        pub fn calls(&self) -> Vec<Vec<String>> {
            self.daemon.lock().unwrap().calls.clone()
        }
        pub fn called(&self, verb: &[&str]) -> bool {
            self.calls()
                .iter()
                .any(|c| c.len() >= verb.len() && c.iter().zip(verb).all(|(a, b)| a == b))
        }
        pub fn container_names(&self) -> Vec<String> {
            let d = self.daemon.lock().unwrap();
            d.containers.iter().map(|c| c.name.clone()).collect()
        }
    }

    fn ok(output: &str) -> ExecOutcome {
        ExecOutcome {
            rc: 0,
            output: output.into(),
        }
    }

    fn fail(output: &str) -> ExecOutcome {
        ExecOutcome {
            rc: 1,
            output: output.into(),
        }
    }

    fn flag<'a>(a: &'a [String], name: &str) -> Option<&'a str> {
        a.iter()
            .position(|x| x == name)
            .and_then(|i| a.get(i + 1))
            .map(String::as_str)
    }

    impl DockerCli for Scripted {
        fn endpoint(&self) -> &str {
            &self.endpoint
        }

        fn query(&self, a: &[String], _: Option<Instant>) -> ExecOutcome {
            let mut d = self.daemon.lock().unwrap();
            d.calls.push(a.to_vec());
            if let Some(rc) = d.down {
                return ExecOutcome {
                    rc,
                    output: "Cannot connect to the Docker daemon".into(),
                };
            }
            let w: Vec<&str> = a.iter().map(String::as_str).collect();
            match w.as_slice() {
                ["info", "--format", format] => {
                    if d.fresh_ids {
                        d.info["ID"] = json!(format!("daemon-{}", d.calls.len()));
                    }
                    match *format {
                        "{{.ID}}" => ok(d.info["ID"].as_str().unwrap_or_default()),
                        _ => ok(&d.info.to_string()),
                    }
                }
                ["image", "inspect", "--format", _, image] => match d.images.get(*image) {
                    Some(id) => ok(id),
                    None => fail("No such image"),
                },
                ["pull", image] => match d.pullable.get(*image).cloned() {
                    Some(id) => {
                        d.images.insert(image.to_string(), id);
                        ok("")
                    }
                    None => fail("pull access denied"),
                },
                ["volume", "create", ..] => {
                    let owner = flag(a, "--label").unwrap_or("").to_string();
                    let name = a.last().cloned().unwrap_or_default();
                    d.volumes.push((name, owner));
                    ok("")
                }
                ["create", ..] => {
                    let name = flag(a, "--name").unwrap_or("").to_string();
                    let owner = flag(a, "--label").unwrap_or("").to_string();
                    let image_id = a
                        .iter()
                        .find(|x| x.starts_with("sha256:"))
                        .cloned()
                        .unwrap_or_default();
                    let image_id = d.create_reports_image.clone().unwrap_or(image_id);
                    d.containers.push(Ctr {
                        name,
                        owner,
                        image_id,
                        exit: -1,
                    });
                    ok("")
                }
                ["container", "inspect", "--format", "{{.Image}}", name] => {
                    match d.containers.iter().find(|c| c.name == *name) {
                        Some(c) => ok(&c.image_id),
                        None => fail("No such container"),
                    }
                }
                ["container", "inspect", "--format", _, name] => {
                    match d.containers.iter().find(|c| c.name == *name) {
                        Some(c) if c.exit >= 0 => ok(&format!("exited {}", c.exit)),
                        Some(_) => ok("running 0"),
                        None => fail("No such container"),
                    }
                }
                ["ps", "-a", "--format", _] => {
                    let names: Vec<&str> = d.containers.iter().map(|c| c.name.as_str()).collect();
                    ok(&names.join("\n"))
                }
                ["container", "inspect", name] => {
                    match d.containers.iter().find(|c| c.name == *name) {
                        Some(c) => {
                            let described = d.described.get(*name).cloned();
                            ok(&json!([described
                                .unwrap_or_else(|| json!({"Name": format!("/{}", c.name)}))])
                            .to_string())
                        }
                        None => fail("Error: No such container"),
                    }
                }
                ["rm", "-f", name] => {
                    let stuck = d.stuck.iter().any(|s| s == name);
                    d.containers.retain(|c| stuck || c.name != *name);
                    ok("")
                }
                ["ps", "-a", "-q", "--filter", f] => {
                    let name = f.trim_start_matches("name=^/").trim_end_matches('$');
                    let hits: Vec<&str> = d
                        .containers
                        .iter()
                        .filter(|c| c.name == name)
                        .map(|c| c.name.as_str())
                        .collect();
                    ok(&hits.join("\n"))
                }
                ["ps", "-a", "--filter", f, "--format", _] => {
                    let prefix = f.trim_start_matches("name=^/");
                    let hits: Vec<&str> = d
                        .containers
                        .iter()
                        .filter(|c| c.name.starts_with(prefix))
                        .map(|c| c.name.as_str())
                        .collect();
                    ok(&hits.join("\n"))
                }
                ["volume", "ls", "-q", "--filter", f] => {
                    let owner = f.trim_start_matches("label=");
                    let hits: Vec<&str> = d
                        .volumes
                        .iter()
                        .filter(|(_, o)| o == owner)
                        .map(|(n, _)| n.as_str())
                        .collect();
                    ok(&hits.join("\n"))
                }
                ["run", "--entrypoint", "sh", "--rm", ..] => match &d.probe_refusal {
                    Some(why) => fail(why),
                    None => ok(""),
                },
                ["run", "--rm", ..] if w.contains(&"--cpus") => match &d.cpu_max {
                    Some(read) => ok(read),
                    None => fail("NanoCPUs can not be set"),
                },
                ["run", "--rm", ..] => {
                    let mount = flag(a, "-v").unwrap_or("");
                    let host = Path::new(mount.split(':').next().unwrap_or(""));
                    for sub in ["upper", "work"] {
                        let dir = host.join(sub);
                        if let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) {
                            // SAFETY: a NUL-terminated path; the mode is the daemon's namespace giving the directory back.
                            unsafe { libc::chmod(c.as_ptr(), 0o700) };
                        }
                        let _ = fs::remove_dir_all(&dir);
                    }
                    ok("")
                }
                ["image", "ls", "-q"] => {
                    ok(&d.images.values().cloned().collect::<Vec<_>>().join("\n"))
                }
                ["volume", "rm", "-f", name] => {
                    d.volumes.retain(|(n, _)| n != name);
                    ok("")
                }
                _ => fail(&format!("scripted daemon: no answer for {w:?}")),
            }
        }

        fn run(
            &self,
            a: &[String],
            out: &Path,
            timeout: Option<Duration>,
            _: Option<Instant>,
        ) -> i32 {
            let mut d = self.daemon.lock().unwrap();
            d.calls.push(a.to_vec());
            let name = a.last().cloned().unwrap_or_default();
            d.starts.push((name.clone(), timeout));
            let tier = d
                .tiers
                .iter()
                .find(|(t, _)| name.ends_with(&format!("-{t}")))
                .map(|(_, b)| b.clone())
                .unwrap_or(Tier::Exit(0));
            let _ = fs::write(out, "tier output\n");
            let tier = match &d.on_start {
                Some(hook) => {
                    let create = d
                        .calls
                        .iter()
                        .find(|c| c[0] == "create" && flag(c, "--name") == Some(&name));
                    Tier::Exit(hook(create.map_or(&[], Vec::as_slice)))
                }
                None => tier,
            };
            let set = |d: &mut Daemon, exit: i32| {
                if let Some(c) = d.containers.iter_mut().find(|c| c.name == name) {
                    c.exit = exit;
                }
            };
            match tier {
                Tier::Exit(rc) => {
                    set(&mut d, rc);
                    // The armed watchdog wins the race with the parent's read.
                    if let Some(ended) = d.ended.get(&name) {
                        let _ = fs::write(ended, format!("exited {rc}\n"));
                        d.containers.retain(|c| c.name != name);
                    }
                    rc
                }
                Tier::Timeout => RC_TIMEOUT,
                Tier::Deadline => RC_DEADLINE,
                Tier::Cancelled => RC_CANCELLED,
                Tier::LosesTheDaemon => {
                    d.down = Some(1);
                    1
                }
            }
        }

        fn exec(&self, req: &ExecRequest) -> ExecOutcome {
            let mut d = self.daemon.lock().unwrap();
            d.calls.push(runtime::engine_exec_args(req));
            ExecOutcome {
                rc: d.exec_rc,
                output: d.exec_output.clone(),
            }
        }

        fn watchdog(&self, container: &str, bound: Duration, ended: &Path) -> Result<(), String> {
            let mut d = self.daemon.lock().unwrap();
            d.watchdogs.push((container.into(), bound));
            d.ended.insert(container.into(), ended.into());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scripted::{self, Scripted, Tier};
    use super::*;
    use spira_config::session_containers::{self as record, Owner, Reaped, Who};
    use spira_test_id::test_id;

    fn docker(s: &Arc<Scripted>) -> Docker {
        Docker::with_cli(s.clone())
    }

    fn checked(s: &Arc<Scripted>, results: &Path) -> Result<(), String> {
        docker(s).check_backend(&["i".to_string()], results)
    }

    fn argv(c: &Command) -> Vec<String> {
        c.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test_id(tjcq1s7)]
    #[test]
    fn a_container_is_gone_only_when_the_daemon_answers_that_it_holds_none() {
        let s = Scripted::new();
        s.with(|d| {
            d.containers.push(scripted::Ctr {
                name: "held".into(),
                owner: String::new(),
                image_id: String::new(),
                exit: -1,
            })
        });
        assert!(!docker(&s).gone("held"));
        assert!(docker(&s).gone("absent"));
        s.with(|d| d.down = Some(1));
        assert!(!docker(&s).gone("absent"), "a failed call says nothing");
    }

    #[test_id(t017348)]
    #[test]
    fn every_client_call_names_the_configured_endpoint_whatever_the_environment_holds() {
        let _env = testkit::env(&[
            ("DOCKER_HOST", Some("unix:///elsewhere.sock")),
            ("DOCKER_CONTEXT", Some("other")),
        ]);
        let root = testkit::TempDir::new("docker-client-endpoint");
        let cli = ProcDocker::new(scripted::ENDPOINT, root.path()).unwrap();
        let a = args(&["info"]);
        for c in [
            cli.command(&a),
            cli.watchdog_command("c", Duration::from_secs(9), Path::new("r"), vec![]),
        ] {
            let envs: BTreeMap<_, _> = c
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.is_some()))
                .collect();
            for k in CLIENT_ENV {
                assert_eq!(envs.get(k), Some(&false), "{k} is removed from the child");
            }
            assert_eq!(envs.get("DOCKER_CONFIG"), Some(&true));
            assert!(
                argv(&c).contains(&scripted::ENDPOINT.to_string()),
                "{:?}",
                argv(&c)
            );
        }
        assert_eq!(
            argv(&cli.command(&a))[..3],
            ["-H", scripted::ENDPOINT, "info"]
        );
    }

    #[test_id(tqg85si)]
    #[test]
    fn the_watchdog_is_a_process_of_its_own_that_ends_the_container_at_its_bound() {
        let root = testkit::TempDir::new("docker-watchdog");
        let cli = ProcDocker::new(scripted::ENDPOINT, root.path()).unwrap();
        let c = cli.watchdog_command("tier-1", Duration::from_secs(95), Path::new("e"), vec![]);
        assert_eq!(c.get_program(), "sh");
        let a = argv(&c);
        assert!(a[1].starts_with(r#"timeout "$1" sh -c '"#), "{a:?}");
        assert!(
            a[1].contains(r#"docker -H "$1" wait "$2"' sh "$2" "$3" >/dev/null"#),
            "the wait is inside the bound: {a:?}"
        );
        assert!(a[1].contains(r#"rm -f "$3""#), "{a:?}");
        assert_eq!(
            a[3..],
            ["95", scripted::ENDPOINT, "tier-1", "e", EXIT_FORMAT]
        );
    }

    #[test_id(td3ybz0)]
    #[test]
    fn a_daemon_that_answers_a_new_id_on_every_info_call_starts_its_tier() {
        let s = Scripted::new();
        s.with(|d| d.fresh_ids = true);
        let root = testkit::TempDir::new("docker-fresh-id");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        let out = d.run_once(&request("t-gate", root.path()));
        assert_eq!(out.rc, 0, "{}", out.output);
        assert_eq!(s.daemon.lock().unwrap().starts.len(), 1);
    }

    #[test_id(tfhg8f7)]
    #[test]
    fn a_daemon_that_does_not_say_which_it_is_is_refused_at_the_check() {
        for missing in ["Name", "DockerRootDir"] {
            let s = Scripted::new();
            s.with(|d| d.info[missing] = json!(""));
            let root = testkit::TempDir::new("docker-anonymous");
            let e = checked(&s, root.path()).unwrap_err();
            assert!(e.contains("reports no Name and DockerRootDir"), "{e}");
            assert!(!root.join(CHECK_RECORD).exists(), "{missing}");
        }
    }

    #[test_id(tcd8nyq)]
    #[test]
    fn a_fit_daemon_is_recorded_with_its_id_and_each_images_id() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-check-record");
        checked(&s, root.path()).unwrap();
        let rec: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join(CHECK_RECORD)).unwrap()).unwrap();
        assert_eq!(rec["backend"], "docker");
        assert_eq!(rec["endpoint"], scripted::ENDPOINT);
        assert_eq!(rec["daemon_id"], scripted::identity());
        assert_eq!(rec["images"]["i"], "sha256:aaaa");
    }

    #[test_id(tblh7c4)]
    #[test]
    fn an_absent_image_is_pulled_and_an_unpullable_one_is_a_fault_naming_it() {
        let s = Scripted::new();
        s.with(|d| {
            d.images.clear();
            d.pullable.insert("i".into(), "sha256:bbbb".into());
        });
        let root = testkit::TempDir::new("docker-pull");
        checked(&s, root.path()).unwrap();
        assert!(s.called(&["pull", "i"]));
        s.with(|d| {
            d.images.clear();
            d.pullable.clear();
        });
        let e = checked(&s, root.path()).unwrap_err();
        assert!(
            e.contains("cannot pull i") && e.contains(scripted::ENDPOINT),
            "{e}"
        );
    }

    #[test_id(tkybd8u)]
    #[test]
    fn every_unfit_daemon_is_refused_naming_backend_endpoint_cause_and_fix_before_a_container_starts(
    ) {
        type Break = Box<dyn Fn(&mut scripted::Daemon)>;
        let cases: Vec<(&str, Break)> = vec![
            ("not runnable", Box::new(|d| d.down = Some(127))),
            ("does not answer", Box::new(|d| d.down = Some(1))),
            (
                "not rootless",
                Box::new(|d| d.info["SecurityOptions"] = json!(["name=seccomp"])),
            ),
            (
                "CPU limit",
                Box::new(|d| d.info["CpuCfsQuota"] = json!(false)),
            ),
            (
                "pids limit",
                Box::new(|d| d.info["PidsLimit"] = json!(false)),
            ),
        ];
        for (cause, brk) in cases {
            let s = Scripted::new();
            s.with(|d| brk(d));
            let root = testkit::TempDir::new("docker-unfit");
            let e = checked(&s, root.path()).unwrap_err();
            assert!(
                e.contains("docker") && e.contains(scripted::ENDPOINT) && e.contains(cause),
                "{cause}: {e}"
            );
            assert!(e.contains(". "), "the line says what to fix: {e}");
            assert!(!s.called(&["create"]) && !s.called(&["pull"]), "{cause}");
            assert!(
                !root.join(CHECK_RECORD).exists(),
                "{cause}: nothing recorded"
            );
        }
    }

    /// podman's Docker API looks for the cgroup v1 quota file, so on v2 it answers false while
    /// applying `--cpus`.
    #[test_id(twe36hf)]
    #[test]
    fn a_daemon_that_reports_no_cpu_quota_but_applies_cpus_passes_the_check() {
        let s = Scripted::new();
        s.with(|d| {
            d.info["CpuCfsQuota"] = json!(false);
            d.cpu_max = Some("50000 100000\n".into());
        });
        let root = testkit::TempDir::new("docker-cpu-unreported");
        checked(&s, root.path()).unwrap();
        assert!(root.join(CHECK_RECORD).exists());
        let probe = s.calls().into_iter().find(|c| c[0] == "run").unwrap();
        let cpu_max = format!("{}/cpu.max", system_paths::SYS_FS_CGROUP);
        assert_eq!(
            probe[probe.len() - 6..],
            [
                "--cpus",
                "0.5",
                "--entrypoint",
                "cat",
                "sha256:aaaa",
                &cpu_max
            ]
        );
    }

    #[test_id(tzmri3k)]
    #[test]
    fn a_daemon_that_starts_the_container_but_ignores_cpus_is_refused() {
        let s = Scripted::new();
        s.with(|d| {
            d.info["CpuCfsQuota"] = json!(false);
            d.cpu_max = Some("max 100000\n".into());
        });
        let root = testkit::TempDir::new("docker-cpu-ignored");
        let e = checked(&s, root.path()).unwrap_err();
        assert!(
            e.contains("the daemon cannot enforce the CPU limit. ")
                && e.contains(scripted::ENDPOINT),
            "{e}"
        );
        assert!(e.contains("answered rc=0 (max 100000)"), "{e}");
        assert!(!root.join(CHECK_RECORD).exists());
    }

    fn request(name: &str, results: &Path) -> RunRequest {
        RunRequest {
            name: name.into(),
            image: "i".into(),
            mount: "tree".into(),
            workdir: "w".into(),
            env: vec![("K".into(), "V".into())],
            mounts: vec![("cargo".into(), "c".into())],
            ro_mounts: vec![("fix".into(), "f".into())],
            overlays: vec![runtime::Overlay {
                lower: "low".into(),
                upper: "up".into(),
                work: "wk".into(),
                ctr: "t".into(),
            }],
            argv: vec!["x".into()],
            timeout: Some(Duration::from_secs(30)),
            deadline: None,
            output: results.join("gate.log"),
            cpus: Some("3".into()),
            pids_limit: Some(777),
            ends_itself: true,
            offline: false,
            rootfs: false,
            tmpfs: Vec::new(),
        }
    }

    #[test_id(tmz0pb8)]
    #[test]
    fn a_tier_is_created_with_the_limits_and_mounts_and_nothing_added() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-create");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        assert_eq!(d.run_once(&request("t-gate", root.path())).rc, 0);
        let create = s
            .calls()
            .into_iter()
            .find(|c| c[0] == "create")
            .expect("a create call");
        let at = |f: &str| {
            create
                .iter()
                .position(|x| x == f)
                .map(|i| create[i + 1].clone())
        };
        assert_eq!(at("--pids-limit").as_deref(), Some("777"));
        assert_eq!(at("--cpus").as_deref(), Some("3"));
        assert_eq!(at("-w").as_deref(), Some("w"));
        for want in ["tree:w:Z", "cargo:c:z", "fix:f:ro,z", "t-gate-ov0:t", "K=V"] {
            assert!(create.contains(&want.to_string()), "{want} in {create:?}");
        }
        assert!(
            create.contains(&"sha256:aaaa".to_string()),
            "the image ID, not its name"
        );
        assert!(!create.contains(&"i".to_string()));
        for banned in [
            "--privileged",
            "--cap-add",
            "--network",
            "--net",
            "--pid",
            "--userns",
            "--security-opt",
            "--device",
        ] {
            assert!(!create.iter().any(|x| x == banned), "{banned}");
        }
        assert!(
            !create.iter().any(|x| x.contains("docker.sock")),
            "{create:?}"
        );
        let overlay = s
            .calls()
            .into_iter()
            .find(|c| c[0] == "volume" && c[1] == "create")
            .unwrap();
        assert!(overlay
            .iter()
            .any(|x| x.starts_with("o=lowerdir=low,upperdir=up,workdir=wk")));
    }

    fn profiled(name: &str, results: &Path) -> RunRequest {
        RunRequest {
            offline: true,
            ..request(name, results)
        }
    }

    #[test_id(tl0i5ma)]
    #[test]
    fn a_profiled_tier_is_created_without_network_or_capability_and_mounts_only_its_two_things() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-offline-create");
        let d = docker(&s);
        d.check_offline(&["i".to_string()], root.path()).unwrap();
        assert_eq!(d.run_once(&profiled("t-gate", root.path())).rc, 0);
        let create = s
            .calls()
            .into_iter()
            .find(|c| c[0] == "create")
            .expect("a create call");
        let at = |f: &str| {
            create
                .iter()
                .position(|x| x == f)
                .map(|i| create[i + 1].clone())
        };
        assert_eq!(at("--network").as_deref(), Some("none"));
        assert_eq!(at("--cap-drop").as_deref(), Some("ALL"));
        assert_eq!(at("--security-opt").as_deref(), Some("no-new-privileges"));
        let mounts: Vec<_> = create
            .windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| w[1].clone())
            .collect();
        assert_eq!(mounts, ["tree:w:Z", "fix:f:ro,z"]);
        assert!(!s.called(&["volume", "create"]), "{:?}", s.calls());
    }

    #[test_id(tz6r3qw)]
    #[test]
    fn a_profiled_run_never_pulls_an_absent_image_and_names_it() {
        let s = Scripted::new();
        s.with(|d| {
            d.images.clear();
            d.pullable.insert("i".into(), "sha256:bbbb".into());
        });
        let root = testkit::TempDir::new("docker-offline-absent");
        let d = docker(&s);
        let e = d
            .check_offline(&["i".to_string()], root.path())
            .unwrap_err();
        assert!(
            e.contains("image i is not on the host") && e.contains(scripted::ENDPOINT),
            "{e}"
        );
        assert!(!s.called(&["pull"]), "{:?}", s.calls());
        assert_eq!(d.run_once(&profiled("t-gate", root.path())).rc, RC_BACKEND);
        assert!(!s.called(&["create"]));
    }

    #[test_id(tr0579t)]
    #[test]
    fn a_profiled_run_on_a_daemon_that_is_not_rootless_starts_nothing() {
        let s = Scripted::new();
        s.with(|d| d.info["SecurityOptions"] = json!(["name=seccomp"]));
        let root = testkit::TempDir::new("docker-offline-rootful");
        let d = docker(&s);
        let e = d
            .check_offline(&["i".to_string()], root.path())
            .unwrap_err();
        assert!(e.contains("not rootless"), "{e}");
        assert_eq!(d.run_once(&profiled("t-gate", root.path())).rc, RC_BACKEND);
        assert!(!s.called(&["create"]) && s.daemon.lock().unwrap().starts.is_empty());
    }

    #[test_id(tsyi68i)]
    #[test]
    fn a_tier_that_finds_another_image_or_daemon_than_the_check_did_never_starts() {
        type Break = fn(&mut scripted::Daemon);
        let cases: [(&str, Break); 3] = [
            ("image", |d: &mut scripted::Daemon| {
                d.create_reports_image = Some("sha256:cccc".into())
            }),
            ("daemon", |d: &mut scripted::Daemon| {
                d.info["DockerRootDir"] = json!("other-store")
            }),
            ("daemon", |d: &mut scripted::Daemon| {
                d.info["Name"] = json!("other-host")
            }),
        ];
        for (what, brk) in cases {
            let s = Scripted::new();
            let root = testkit::TempDir::new("docker-differs");
            let d = docker(&s);
            d.check_backend(&["i".to_string()], root.path()).unwrap();
            s.with(brk);
            let out = d.run_once(&request("t-gate", root.path()));
            assert_eq!(out.rc, RC_BACKEND, "{what}: {}", out.output);
            assert!(out.output.contains(what), "{}", out.output);
            assert!(
                s.daemon.lock().unwrap().starts.is_empty(),
                "{what}: nothing started"
            );
        }
    }

    #[test_id(ta90ci1)]
    #[test]
    fn a_tier_the_check_did_not_resolve_is_refused() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-unchecked");
        let out = docker(&s).run_once(&request("t-gate", root.path()));
        assert_eq!(out.rc, RC_BACKEND, "{}", out.output);
        assert!(!s.called(&["create"]));
    }

    #[test_id(t69lspe)]
    #[test]
    fn the_tier_record_repeats_the_check_for_its_own_container() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-tier-record");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        d.run_once(&request("t-gate", root.path()));
        let rec: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(root.join("gate.container-backend.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            (
                rec["backend"].as_str(),
                rec["endpoint"].as_str(),
                rec["daemon_id"].as_str(),
                rec["image_id"].as_str()
            ),
            (
                Some("docker"),
                Some(scripted::ENDPOINT),
                Some(scripted::identity().as_str()),
                Some("sha256:aaaa")
            )
        );
    }

    #[test_id(t8olood)]
    #[test]
    fn a_tier_ends_as_its_exit_its_cut_or_the_lost_daemon_says() {
        for (tier, want) in [
            (Tier::Exit(0), 0),
            (Tier::Exit(3), 3),
            (Tier::Exit(125), crate::foreign::RC_PODMAN),
            (Tier::Timeout, RC_TIMEOUT),
            (Tier::Deadline, RC_DEADLINE),
            (Tier::Cancelled, RC_CANCELLED),
            (Tier::LosesTheDaemon, crate::foreign::RC_PODMAN),
        ] {
            let s = Scripted::new();
            s.with(|d| {
                d.tiers.insert("gate".into(), tier.clone());
            });
            let root = testkit::TempDir::new("docker-endings");
            let d = docker(&s);
            d.check_backend(&["i".to_string()], root.path()).unwrap();
            let got = d.run_once(&request("t-gate", root.path())).rc;
            assert_eq!(got, want, "{tier:?}");
            if matches!(tier, Tier::Timeout | Tier::Deadline | Tier::Cancelled) {
                assert!(
                    s.container_names().is_empty(),
                    "{tier:?}: a cut tier's container is removed"
                );
            }
        }
    }

    #[test_id(t0v0yd6)]
    #[test]
    fn a_tier_the_watchdog_removed_before_the_read_still_reports_its_own_exit_code() {
        let got = [0, 3].map(|code| {
            let s = Scripted::new();
            s.with(|d| {
                d.tiers.insert("gate".into(), Tier::Exit(code));
            });
            let root = testkit::TempDir::new("docker-reaped-exit");
            let d = docker(&s);
            d.check_backend(&["i".to_string()], root.path()).unwrap();
            let rc = d.run_once(&request("t-gate", root.path())).rc;
            d.purge("t-gate");
            assert!(s.container_names().is_empty(), "{code}");
            assert!(s.daemon.lock().unwrap().volumes.is_empty(), "{code}");
            rc
        });
        assert_eq!(got, [0, 3]);
    }

    #[test_id(t45x35p)]
    #[test]
    fn an_earlier_runs_exit_record_never_stands_in_for_a_lost_daemon() {
        let s = Scripted::new();
        s.with(|d| {
            d.tiers.insert("gate".into(), Tier::LosesTheDaemon);
        });
        let root = testkit::TempDir::new("docker-stale-exit");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        fs::write(root.join("gate.container-backend.exit"), "exited 0\n").unwrap();
        let got = d.run_once(&request("t-gate", root.path())).rc;
        assert_eq!(got, crate::foreign::RC_PODMAN);
    }

    #[test_id(tzh4jan)]
    #[test]
    fn a_container_still_there_reports_its_exit_code_with_no_record() {
        let s = Scripted::new();
        s.with(|d| {
            d.tiers.insert("gate".into(), Tier::Exit(3));
        });
        let root = testkit::TempDir::new("docker-standing-exit");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        let mut req = request("t-gate", root.path());
        req.ends_itself = false;
        assert_eq!(d.run_once(&req).rc, 3);
    }

    #[test_id(t8eolrf)]
    #[test]
    fn a_tier_that_ends_itself_has_a_watchdog_past_its_bound_and_one_that_does_not_has_none() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-watchdog-bound");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        d.run_once(&request("t-gate", root.path()));
        let mut quiet = request("t-quiet", root.path());
        quiet.ends_itself = false;
        d.run_once(&quiet);
        let dogs = s.daemon.lock().unwrap().watchdogs.clone();
        assert_eq!(dogs.len(), 1, "{dogs:?}");
        assert_eq!(dogs[0].0, "t-gate");
        assert_eq!(
            dogs[0].1,
            Duration::from_secs(30) + runtime::CONTAINER_END_GRACE
        );
    }

    #[test_id(tadg44c)]
    #[test]
    fn purge_removes_the_named_container_and_its_volumes_and_no_other_owners() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-purge");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        d.run_once(&request("t-gate", root.path()));
        s.with(|dm| {
            dm.containers.push(scripted::Ctr {
                name: "someone-else".into(),
                owner: format!("{OWNER_LABEL}=someone-else"),
                image_id: "x".into(),
                exit: 0,
            });
            dm.volumes
                .push(("theirs".into(), format!("{OWNER_LABEL}=someone-else")));
        });
        d.purge("t-gate");
        assert_eq!(s.container_names(), ["someone-else"]);
        assert_eq!(
            s.daemon.lock().unwrap().volumes,
            [("theirs".to_string(), format!("{OWNER_LABEL}=someone-else"))]
        );
        assert!(!d.exists("t-gate") && d.exists("someone-else"));
    }

    #[test_id(t6f8z0l)]
    #[test]
    fn a_daemon_that_does_not_answer_leaves_a_container_standing() {
        let s = Scripted::new();
        s.with(|d| d.down = Some(1));
        assert!(docker(&s).exists("anything"));
    }

    #[test_id(ttt69ij)]
    #[test]
    fn session_reap_on_docker_removes_the_sessions_containers_and_no_others() {
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-session-reap");
        let run = root.path();
        let d = docker(&s);
        s.with(|dm| {
            for n in ["mine-1", "mine-2", "theirs"] {
                dm.containers.push(scripted::Ctr {
                    name: n.into(),
                    owner: format!("{OWNER_LABEL}={n}"),
                    image_id: "x".into(),
                    exit: 0,
                });
            }
        });
        let owner = |bead: &str| Owner {
            bead: bead.into(),
            unit: format!("unit-{bead}"),
        };
        for n in ["mine-1", "mine-2"] {
            record::register(run, &owner("sp-a"), n).unwrap();
        }
        record::register(run, &owner("sp-b"), "theirs").unwrap();
        let got = crate::session_reap::Reap {
            rt: &d,
            run,
            live: &crate::whose::fake::Host::default(),
        }
        .reap(Who::Bead("sp-a"), None);
        assert_eq!(
            got,
            [
                Reaped::Removed("mine-1".into()),
                Reaped::Removed("mine-2".into())
            ]
        );
        assert_eq!(s.container_names(), ["theirs"]);
    }

    #[test_id(tztt9b3)]
    #[test]
    fn a_fixture_exec_runs_on_the_daemon_and_a_purge_takes_its_cargo_volumes_with_it() {
        let s = Scripted::new();
        let d = docker(&s);
        let req = ExecRequest::new("spira-testenv", &["true"]).user("spirauser");
        assert_eq!(d.exec(&req).rc, 0);
        assert!(s.called(&["exec", "--user", "spirauser", "spira-testenv", "true"]));
        d.purge("spira-testenv-reap-7");
        assert!(s.called(&["rm", "-f", "spira-testenv-reap-7"]));
        assert!(s.called(&["volume", "rm", "spira-testenv-cargo-reg"]));
        assert!(s.called(&["volume", "rm", "spira-testenv-cargo-git"]));
    }

    #[test_id(tyswv9q)]
    #[test]
    fn a_run_directory_a_mapped_user_owns_is_removed_through_the_daemon_and_never_podman() {
        use std::os::unix::fs::PermissionsExt;
        let s = Scripted::new();
        let root = testkit::TempDir::new("docker-tree-remover");
        let d = docker(&s);
        d.check_backend(&["i".to_string()], root.path()).unwrap();
        let plain = root.join("runs/plain");
        fs::create_dir_all(&plain).unwrap();
        assert!((d.tree_remover())(&plain));
        assert!(
            !s.calls().iter().any(|c| c[0] == "run"),
            "a directory the host can remove needs no helper container"
        );
        let owned = root.join("runs/owned");
        fs::create_dir_all(owned.join("upper/sub")).unwrap();
        fs::write(owned.join("upper/sub/f"), "x").unwrap();
        fs::set_permissions(owned.join("upper"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!((d.tree_remover())(&owned), "removed through the daemon");
        assert!(!owned.exists());
        let helper = s
            .calls()
            .into_iter()
            .find(|c| c[0] == "run")
            .expect("a helper container");
        assert!(
            helper.contains(&format!("{OWNER_LABEL}=run-dir-removal")),
            "{helper:?}"
        );
        assert!(helper.contains(&"sha256:aaaa".to_string()), "{helper:?}");
        assert_eq!(
            crate::util::PODMAN_COMMANDS.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }
}
