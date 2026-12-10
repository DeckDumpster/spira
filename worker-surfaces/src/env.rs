use std::path::PathBuf;
use std::sync::Arc;

use runtime::ports::{Clock, Proc};
use spira_store::lc_call::LcClient;

type Pins = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// The mail environments the program delivers under: the process's own, and the operator's and
/// the Concierge's derived from it. None of them fails the mail that needs it, naming why.
#[derive(Clone, Default)]
pub struct Mails {
    pub base: Option<mail::env::Env>,
    pub operator: Option<mail::env::Env>,
    pub concierge: Option<mail::env::Env>,
}

impl Mails {
    pub fn over(base: mail::env::Env) -> Mails {
        Mails {
            operator: Some(runtime_watchers::effects::operator_env(base.clone())),
            concierge: Some(runtime_watchers::effects::concierge_env(base.clone())),
            base: Some(base),
        }
    }
}

/// Everything a runner reaches outside itself through, so a test hands it fakes.
pub struct Env {
    pub run_dir: PathBuf,
    pub mail_root: PathBuf,
    pub lc: LcClient,
    pub pins: Pins,
    pub home: Option<PathBuf>,
    pub clock: Arc<dyn Clock>,
    pub proc: Arc<dyn Proc>,
    /// The unit manager, or why there is none: a read that needs it refuses with that reason
    /// rather than reading every unit as absent.
    pub units: Result<Arc<dyn runtime::units::Units>, String>,
    pub mails: Mails,
    pub world: task_kernel::world::World,
    /// How the program reaches the broker.
    pub dial: runtime_host::dial::Dial,
}

impl Env {
    /// The environment of the process: its pinned config, its run directory's store socket, its
    /// mail environment, the unit manager the scheduler would have used, and the real clock.
    pub fn pinned(
        clock: Arc<dyn Clock>,
        units: Result<Arc<dyn runtime::units::Units>, String>,
    ) -> Result<Env, String> {
        use spira_config::process::cfg;
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let lc_socket = PathBuf::from(cfg("SPIRA_LC_SOCKET")?);
        let mail_root = PathBuf::from(cfg("SPIRA_MAIL")?);
        let world = task_kernel::world::World {
            run_dir: run_dir.clone(),
            lc_socket: lc_socket.clone(),
            mail: mail_root.clone(),
            cr_tz: cfg("SPIRA_CR_TZ")?,
            cr_open_hour: cfg("SPIRA_CR_OPEN_HOUR")?,
            ..Default::default()
        };
        let mails =
            Mails::over(mail::env::Env::load().map_err(|e| format!("mail environment: {e}"))?);
        Ok(Env {
            run_dir,
            mail_root,
            lc: LcClient::socket(lc_socket),
            pins: Box::new(cfg),
            home: std::env::var_os("HOME").map(PathBuf::from),
            clock,
            proc: Arc::new(runtime::ports::SysProc),
            units,
            mails,
            world,
            dial: runtime_host::dial::Dial::configured(),
        })
    }
}
