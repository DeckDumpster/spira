use std::path::PathBuf;
use std::sync::Arc;

use gh_intake::ports::{Bd, Closeouts, Gh, Git, Http, Lifecycle, Mail, Repo};
use runtime::ports::{Clock, Proc};
use spira_config::repos::Registry;
use spira_store::lc_call::LcClient;

type Make<T> = Box<dyn Fn() -> Result<T, String> + Send + Sync>;
type Of<A, T> = Box<dyn Fn(A) -> Result<T, String> + Send + Sync>;

/// The ports one closeout drain runs on.
pub struct ClosePorts {
    pub bd: Box<dyn Bd>,
    pub gh: Box<dyn Gh>,
    pub git: Box<dyn Git>,
    pub repo: Box<dyn Repo>,
    pub mail: Box<dyn Mail>,
    pub lc: Box<dyn Lifecycle>,
    pub co: Box<dyn Closeouts>,
}

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub lc_socket: PathBuf,
    pub clock: Arc<dyn Clock>,
    pub proc: Arc<dyn Proc>,
    /// The home checkout the repositories are registered under.
    pub home: Make<PathBuf>,
    /// The registry `who` reads, built again only when what it reads moved.
    pub held_registry: Of<&'static str, Registry>,
    pub registry: Make<Registry>,
    /// A key that changes when any of the files does.
    pub stamp: fn(&[PathBuf]) -> String,
    /// What `intake.gh`'s observe has read since this process started.
    pub intake_read: std::sync::Mutex<crate::intake_gh::ReadRecord>,
    /// Held while this process is one of the instances that record shares.
    pub intake_instance: Option<std::fs::File>,
    /// GitHub, as `intake.gh` reads it: one credential per observe.
    pub gh_http: Box<dyn Fn() -> Box<dyn Http> + Send + Sync>,
    /// The closeout ports, mailing through the program the request pins.
    pub closeout: Of<Option<String>, ClosePorts>,
    pub world: task_kernel::world::World,
    pub forge: crate::forge::Forge,
}

impl Env {
    /// The environment of the process: its pinned config, its run directory's store socket, and
    /// the real GitHub, git, mail and clock.
    pub fn pinned(clock: Arc<dyn Clock>) -> Result<Env, String> {
        use spira_config::process::cfg;
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let lc = LcClient::socket(PathBuf::from(cfg("SPIRA_LC_SOCKET")?));
        let world = task_kernel::world::World {
            run_dir: run_dir.clone(),
            repo_map: PathBuf::from(cfg("SPIRA_REPO_MAP")?),
            home_repo: cfg("SPIRA_HOME_REPO")?,
            lc_socket: PathBuf::from(cfg("SPIRA_LC_SOCKET")?),
            ..Default::default()
        };
        let forge = crate::forge::Forge {
            api: cfg("SPIRA_GH_API")?,
            token: cfg("SPIRA_BROKER_GH_TOKEN")?,
            gh_config_dir: cfg("SPIRA_BROKER_GH_CONFIG_DIR")?,
            gh: cfg("SPIRA_GH")?,
            metrics_endpoint: spira_config::process::metrics_endpoint(),
            ..Default::default()
        };
        let held_run = run_dir.clone();
        let close_lc = lc.clone();
        let intake_instance = crate::intake_gh::join(&run_dir, std::os::unix::process::parent_id())
            .map_err(|e| format!("intake.gh's read record cannot be joined: {e}"))?;
        Ok(Env {
            intake_instance: Some(intake_instance),
            lc_socket: PathBuf::from(cfg("SPIRA_LC_SOCKET")?),
            run_dir,
            clock,
            intake_read: Default::default(),
            proc: Arc::new(runtime::ports::SysProc),
            home: Box::new(spira_config::resolve::locate_home_for_process),
            held_registry: Box::new(move |who| {
                let home = spira_config::resolve::locate_home_for_process()?;
                Ok(runtime_host::held_inputs::held_registry(
                    &held_run,
                    who,
                    std::env::vars().collect(),
                    &home,
                ))
            }),
            registry: Box::new(|| {
                let home = spira_config::resolve::locate_home_for_process()?;
                Ok(Registry::from_env(std::env::vars().collect(), &home))
            }),
            stamp: |files| {
                runtime_host::held_inputs::stamp(|i| files.iter().for_each(|f| i.file(f)))
            },
            gh_http: Box::new(|| Box::new(gh_intake::real::RealHttp::from_broker())),
            closeout: Box::new(move |mail_bin| {
                use gh_intake::real::*;
                let home = spira_config::resolve::locate_home_for_process()?
                    .to_string_lossy()
                    .into_owned();
                Ok(ClosePorts {
                    bd: Box::new(RealBd {
                        lc: Some(close_lc.clone()),
                    }),
                    gh: Box::new(RealGh),
                    git: Box::new(RealGit),
                    repo: Box::new(RealRepo::new(home)),
                    mail: Box::new(RealMail::new(mail_bin)),
                    lc: Box::new(RealLifecycle::over(close_lc.clone())),
                    co: Box::new(RealCloseouts::over(close_lc.clone())),
                })
            }),
            world,
            forge,
        })
    }
}

/// The commit `name` names in `repo`: the ref file when it holds one, else `git rev-parse`.
pub fn rev(git: &std::path::Path, repo: &std::path::Path, name: &str) -> Result<String, String> {
    use runtime::ports::{Proc, ProcSpec, SysProc};
    if let Some(sha) = spira_config::git_refs::sha_of(repo, name) {
        return Ok(sha);
    }
    let out = SysProc.run(&ProcSpec {
        prog: git.display().to_string(),
        args: [
            "-C",
            &repo.display().to_string(),
            "rev-parse",
            "-q",
            "--verify",
            name,
        ]
        .map(String::from)
        .to_vec(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(5),
    })?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Some(sha)
        .filter(|s| out.code == Some(0) && !s.is_empty())
        .ok_or_else(|| format!("cannot resolve {name}"))
}
