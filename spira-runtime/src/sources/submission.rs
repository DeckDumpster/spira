//! The real `submission` source: the SMTP listener over the event shapes
//! `tasks_cockpit::submission` defines. Dormant while unconfigured; a reload ends its listener and
//! reads the config anew.

use std::sync::{Arc, LazyLock};

use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use tasks_cockpit::submission::{DORMANT_RECHECK, NAME};
use tokio::sync::{mpsc, watch};

/// Reloads asked of the source, counted. The `submission-provision` task's restart bumps it
/// ([`reload`]); the running source ends its listener and reads its config anew when it moves.
static RELOADS: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

/// Asks the running `source` to reload. Only this source reloads; any other name is refused.
pub fn reload(source: &str) -> Result<String, String> {
    if source != NAME {
        return Err(format!(
            "no source {source:?} reloads here (only {NAME:?}) — refused"
        ));
    }
    let mut n = 0;
    RELOADS.send_modify(|count| {
        *count += 1;
        n = *count;
    });
    Ok(format!("reloaded source {NAME} (reload {n})"))
}

/// The reloads asked so far.
pub fn reloads() -> u64 {
    *RELOADS.borrow()
}

/// Serves until `closed`: each round reads the config anew (`fresh`) and serves it until the
/// channel closes or a reload is asked (`serve` is handed the reload watch, which resolves
/// `changed` for a reload asked since this round began).
pub async fn serve_reloading<C, F, G>(
    mut fresh: impl FnMut() -> F,
    mut serve: impl FnMut(C, watch::Receiver<u64>) -> G,
    closed: impl Fn() -> bool,
) where
    F: std::future::Future<Output = C>,
    G: std::future::Future<Output = ()>,
{
    while !closed() {
        let reloads = RELOADS.subscribe();
        let cfg = fresh().await;
        serve(cfg, reloads).await;
    }
}

/// The real source: the SMTP submission listener.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    pub addr: String,
    pub port: u16,
}

impl Source for Submission {
    fn name(&self) -> &str {
        NAME
    }

    /// The listener, its config (address, certificate, key, password, sender, recipient domain)
    /// and the mail environment it delivers into read anew on every reload; the certificate, key
    /// and password files themselves are read per connection. Dormant while unconfigured, reading
    /// its config again every [`DORMANT_RECHECK`].
    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(serve_source(tx, Arc::new(read_config)))
    }
}

/// The source's rounds: `read` is the config and mail environment a round serves, read anew.
async fn serve_source(tx: mpsc::Sender<Submit>, read: Arc<dyn Fn() -> Round + Send + Sync>) {
    let fresh = || on_pool(NAME, read.clone());
    let serve = |round: Result<Round, runtime::offload::OffloadError>,
                 mut reload: watch::Receiver<u64>| {
        let (cfg, usable, delivery) = round.unwrap_or((None, false, None));
        let tx = tx.clone();
        async move {
            let recheck = async {
                if usable {
                    std::future::pending::<()>().await
                } else {
                    tokio::time::sleep(DORMANT_RECHECK).await // waits-on: the config a provision run may write from outside the scheduler; cap DORMANT_RECHECK
                }
            };
            let stop = async {
                tokio::select! {
                    _ = reload.changed() => {}
                    _ = recheck => {}
                }
            };
            super::smtp::run(cfg, delivery, tx, stop).await
        }
    };
    serve_reloading(fresh, serve, || tx.is_closed()).await
}

type Round = (
    Option<spira_submission::Config>,
    bool,
    Option<super::smtp::Delivery>,
);

/// The config and the mail environment a round serves, read anew: blocking, so on the pool.
fn read_config() -> Round {
    let cfg = spira_submission::Config::from_spira_fresh().unwrap_or_else(|e| {
        eprintln!("spira-runtime: source {NAME}: {e}");
        None
    });
    let usable = cfg
        .as_ref()
        .is_some_and(|c| c.cert.is_file() && c.key.is_file());
    let delivery = cfg
        .as_ref()
        .filter(|_| usable)
        .and_then(|_| {
            mail::env::Env::load()
                .inspect_err(|e| eprintln!("spira-runtime: source {NAME}: mail: {e}"))
                .ok()
        })
        .map(|e| super::smtp::Delivery::of(&e));
    (cfg, usable, delivery)
}

