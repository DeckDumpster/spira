use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::gate_worker;
use batcher_cut::io;
use runtime::ports::{Clock, Proc};
use spira_store::lc_call::LcClient;

use crate::batcher_local as edge;

type Pins = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
type RepoRoot = Box<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
type Hold = Box<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
type BeadState = Box<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
type GateWait = Box<dyn Fn(&[&str]) -> Result<(), String>>;
type Make<T> = Box<dyn Fn() -> Result<T, String> + Send + Sync>;
type Said = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
type FindRepo = Box<dyn Fn(&io::Env, &str) -> Result<io::Repo, String> + Send + Sync>;
type Land = Box<dyn Fn(&io::Env, &io::Repo, &str) -> Result<io::LandRun, String> + Send + Sync>;
type Rounds = Box<dyn Fn(&str) -> Result<Vec<io::OpenRound>, String> + Send + Sync>;
type Forge = Box<
    dyn Fn(&Path, &str, &[&str], Option<&[u8]>) -> Result<forge::client::Reply, String>
        + Send
        + Sync,
>;

/// Under the door's limit, with room for the `Proc` port's grace after its SIGTERM.
const PUSH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(55);

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub queue_dir: PathBuf,
    pub lc_socket: PathBuf,
    pub lc: LcClient,
    pub clock: Arc<dyn Clock>,
    pub proc: Arc<dyn Proc>,
    pub pins: Pins,
    pub units: Option<Arc<dyn runtime::units::Units>>,
    /// The VM pool's state directory, when the host has a pool.
    pub vm_state_dir: Option<PathBuf>,
    /// Where each move of a gate job is said.
    pub say: landing_pass::gateq::Say,
    pub repo_root: RepoRoot,
    pub hold: Hold,
    pub bead_state: BeadState,
    pub gate_wait: GateWait,
    /// The VM pool's config, read again for each section read.
    pub vm_config: Make<round_vm::config::Config>,
    /// The batchers' seam, built again for each request.
    pub batcher_env: Make<io::Env>,
    pub find_repo: FindRepo,
    pub refs: spira_pub::refs::RefBus,
    pub round_land: Land,
    pub rounds: Rounds,
    pub send_ask: Said,
    /// Files one amendment ask to the operator, as a message in JSON; answers the ask's id.
    pub send_amendment: Said,
    /// The mail environment the Concierge's questions are sent under, loaded for each ask.
    pub concierge_mail: Make<mail::env::Env>,
    pub raise_alarm: Said,
    pub clear_alarm: Said,
    /// The registry of repositories, read again for each request.
    pub registry: Make<spira_config::repos::Registry>,
    /// One forge verb in a repository.
    pub forge: Forge,
    /// Whether the batch machine is served from the control store.
    pub batches_on_store: bool,
    /// What publish last read from each repo's forge, kept for the life of the program.
    pub publish_kept: crate::publish::Kept,
    pub repo_map: PathBuf,
    pub home_repo: String,
    /// The world the throughput watcher reads.
    pub alerted: crate::alerted::Alerted,
}

impl Env {
    /// The environment of the process: its pinned config, its run directory's store socket, the
    /// VM pool and the unit manager the scheduler would have used, and the configured broker.
    pub fn pinned(
        clock: Arc<dyn Clock>,
        units: Option<Arc<dyn runtime::units::Units>>,
    ) -> Result<Env, String> {
        use spira_config::process::cfg;
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let lc_socket = PathBuf::from(cfg("SPIRA_LC_SOCKET")?);
        let lc = LcClient::socket(lc_socket.clone());
        let batches_on_store =
            spira_config::process::cfg_parse::<u8>("SPIRA_LC_LIFECYCLE_ON_STORE")? != 0;
        let hold_lc = lc.within(std::time::Duration::from_secs(5));
        let state_lc = hold_lc.clone();
        let wait_lc = hold_lc.clone();
        let queue_dir = PathBuf::from(cfg("SPIRA_QUEUE_DIR")?);
        let repo_map = PathBuf::from(cfg("SPIRA_REPO_MAP")?);
        let home_repo = cfg("SPIRA_HOME_REPO")?;
        let world = task_kernel::world::World {
            run_dir: run_dir.clone(),
            queue_dir: queue_dir.clone(),
            repo_map: repo_map.clone(),
            home_repo: home_repo.clone(),
            lc_socket: lc_socket.clone(),
            metrics_endpoint: spira_config::process::metrics_endpoint(),
            batches_on_store,
            ..Default::default()
        };
        Ok(Env {
            clock,
            proc: Arc::new(runtime::ports::SysProc),
            pins: Box::new(cfg),
            units,
            vm_state_dir: round_vm::config::Config::load()
                .ok()
                .map(|c| round_vm::cli::pool_for(&c).state_dir),
            say: landing_pass::gateq::say_on(|| spira_pub::Publisher::new(gate_worker::NAME)),
            repo_root: Box::new(|repo| {
                let home = spira_config::resolve::locate_home_for_process()?;
                Ok(
                    spira_config::repos::Registry::from_env(std::env::vars().collect(), &home)
                        .root(repo),
                )
            }),
            hold: Box::new(move |bead, why| {
                let r = hold_lc
                    .call(&["hold", bead, "wait", why, gate_worker::NAME])
                    .map_err(|e| e.to_string())?;
                if r.code == 0 {
                    Ok(())
                } else {
                    Err(format!("spira-lc hold exited {}: {}", r.code, r.why()))
                }
            }),
            gate_wait: Box::new(move |args| {
                let argv: Vec<&str> = std::iter::once("gate-wait")
                    .chain(args.iter().copied())
                    .collect();
                let r = wait_lc.call(&argv).map_err(|e| e.to_string())?;
                if r.code == 0 {
                    Ok(())
                } else {
                    Err(format!("spira-lc gate-wait exited {}: {}", r.code, r.why()))
                }
            }),
            bead_state: Box::new(move |bead| {
                spira_store::lc_state::row_on(&state_lc, bead).map(|r| r.map(|r| r.state))
            }),
            vm_config: Box::new(round_vm::config::Config::load),
            batcher_env: Box::new(edge::env),
            find_repo: Box::new(batcher_cut::find_repo),
            refs: spira_pub::refs::RefBus::configured("ref-moves"),
            round_land: Box::new(io::round_land),
            rounds: Box::new(edge::fresh_rounds),
            send_ask: ask_delivery(&lc, &run_dir),
            send_amendment: amendment_delivery(),
            concierge_mail: Box::new(|| {
                mail::env::Env::load()
                    .map(mail::env::Env::for_concierge)
                    .map_err(|e| format!("mail environment: {e}"))
            }),
            raise_alarm: Box::new(edge::alarm),
            clear_alarm: Box::new(edge::clear),
            registry: Box::new(crate::queue_step::registry),
            forge: Box::new(crate::queue_step::forge_call),
            batches_on_store,
            publish_kept: Default::default(),
            alerted: crate::alerted::Alerted::new(world),
            repo_map,
            home_repo,
            queue_dir,
            run_dir,
            lc_socket,
            lc,
        })
    }

    /// The batchers' ports.
    pub fn batcher(&self) -> edge::Ports<'_> {
        edge::Ports {
            run: &self.run_dir,
            env: &*self.batcher_env,
            repo: &*self.find_repo,
            units: self.units.as_deref(),
            refs: &self.refs,
            land: &*self.round_land,
            rounds: &*self.rounds,
            send_ask: &*self.send_ask,
            raise_alarm: &*self.raise_alarm,
            clear_alarm: &*self.clear_alarm,
        }
    }

    /// sift's ports.
    pub fn sift(&self) -> crate::sift::Ports<'_> {
        crate::sift::Ports {
            lc_socket: &self.lc_socket,
            run_dir: &self.run_dir,
            refs: &self.refs,
        }
    }

    /// The gate worker's ports, read at this request's time.
    pub fn gate(&self) -> gate_worker::Ports<'_> {
        gate_worker::Ports {
            run_dir: &self.run_dir,
            say: self.say.clone(),
            pins: &*self.pins,
            units: self.units.as_deref(),
            vm_state_dir: self.vm_state_dir.as_deref(),
            now_ms: self.clock.now_ms(),
            proc: &*self.proc,
            repo_root: &*self.repo_root,
            hold: &*self.hold,
            bead_state: &*self.bead_state,
            gate_wait: &*self.gate_wait,
        }
    }
}

/// Files an ask through the alarms delivery, built for each ask over the mail environment as it
/// is then, so one that could not be loaded is tried again with the next ask.
fn ask_delivery(lc: &LcClient, run_dir: &std::path::Path) -> Said {
    let (lc, run_dir) = (lc.clone(), run_dir.to_path_buf());
    Box::new(move |input| {
        let env = mail::env::Env::load().map_err(|e| format!("mail environment: {e}"))?;
        let delivery = incident::alarms_pass::Delivery::of(env, lc.clone(), &run_dir)?;
        incident::alarms_pass::send(&delivery, input)
    })
}

/// Files an amendment ask through the mail the Concierge's asks go by.
fn amendment_delivery() -> Said {
    Box::new(|input| {
        use incident::alarms_pass::{MailPrimary, Message, Primary};
        let message: Message = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let env = mail::env::Env::load().map_err(|e| format!("mail environment: {e}"))?;
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        MailPrimary { env, bd }.send(&message)
    })
}

impl Env {
    /// Starts one unit leg of `task`.
    pub fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        edge::start_unit(self.units.as_deref(), task, key, argv, vars, cwd)
    }

    pub fn publish_kept(&self) -> &crate::publish::Kept {
        &self.publish_kept
    }

    pub fn registry(&self) -> Result<spira_config::repos::Registry, String> {
        (self.registry)()
    }

    /// One forge verb in `repo`.
    pub fn forge(
        &self,
        repo: &Path,
        verb: &str,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<forge::client::Reply, String> {
        (self.forge)(repo, verb, args, input)
    }

    /// One git command in `dir`: its stdout, or why it failed.
    pub fn git(
        &self,
        dir: &Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<String, String> {
        crate::queue_step::git_through(&*self.proc, Path::new("git"), dir, args, deadline)
    }

    /// `git push <args>` in `dir`, through the door (`spira_config::outside`).
    pub fn push(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let args: Vec<&str> = std::iter::once("push")
            .chain(args.iter().copied())
            .collect();
        let what = format!("git -C {} {}", dir.display(), args.join(" "));
        spira_config::outside::within(&what, PUSH_DEADLINE, |limit| self.git(dir, &args, limit))
            .map_err(|e| e.to_string())?
    }
}
