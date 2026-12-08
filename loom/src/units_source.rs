//! Where loom's units reading comes from, and how loom learns that the one it holds is out of date.

use crate::{units, Config};
use runtime::units::{UnitChanges, Wake};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

pub struct Taken {
    pub snap: units::Snapshot,
    /// False when part of the reading failed or is still arriving, so only another take completes it.
    pub settled: bool,
    /// The history revision `snap` was built from.
    pub history_rev: u64,
}

pub trait UnitsSource: Send + Sync {
    /// How many unit changes have been heard so far; `Err` says why they are not being followed.
    fn changes(&self) -> Result<u64, String>;

    fn take(&self) -> Pin<Box<dyn Future<Output = Taken> + Send + '_>>;

    /// The last take's units over the history as it is now, listing nothing again. `None` only when the history top-up finished and the history did not move past `after_rev`; an unfinished top-up answers unsettled.
    fn recheck(&self, after_rev: u64) -> Pin<Box<dyn Future<Output = Option<Taken>> + Send + '_>>;
}

#[derive(Default)]
struct Heard {
    count: AtomicU64,
    lost: Mutex<Option<String>>,
}

impl Heard {
    fn lose(&self, why: String) {
        *self.lost.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
    }
}

/// Counts the changes a unit manager signals, draining them on a task of its own.
pub struct Follower {
    heard: Arc<Heard>,
    task: Option<tokio::task::AbortHandle>,
}

impl Follower {
    /// Must be called inside a tokio runtime.
    pub fn start(manager: Result<Arc<dyn UnitChanges>, String>) -> Follower {
        let heard = Arc::new(Heard::default());
        let waiting = manager.and_then(|m| {
            let Wake { fd, pending } = m.follow_changes().map_err(|e| e.to_string())?;
            let fd = AsyncFd::with_interest(fd, Interest::READABLE)
                .map_err(|e| format!("cannot wait on the bus: {e}"))?;
            Ok((m, fd, pending))
        });
        let task = match waiting {
            Err(why) => {
                heard.lose(why);
                None
            }
            Ok((manager, fd, pending)) => {
                let heard = heard.clone();
                Some(
                    tokio::spawn(async move {
                        let why = loop {
                            // A drain waits for the bus connection, which other callers hold through a round trip.
                            let draining = manager.clone();
                            match tokio::task::spawn_blocking(move || draining.drain_changes())
                                .await
                            {
                                Ok(Ok(true)) => {
                                    heard.count.fetch_add(1, Ordering::AcqRel);
                                }
                                Ok(Ok(false)) => {}
                                Ok(Err(e)) => break e.to_string(),
                                Err(e) => break e.to_string(),
                            }
                            tokio::select! {
                                ready = fd.readable() => match ready {
                                    Ok(mut g) => g.clear_ready(),
                                    Err(e) => break format!("cannot wait on the bus: {e}"),
                                },
                                _ = pending.notified() => {}
                            }
                        };
                        eprintln!("loom: no longer following unit changes: {why}");
                        heard.lose(why);
                    })
                    .abort_handle(),
                )
            }
        };
        Follower { heard, task }
    }

    pub fn changes(&self) -> Result<u64, String> {
        match self
            .heard
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            Some(why) => Err(why),
            None => Ok(self.heard.count.load(Ordering::Acquire)),
        }
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

const HISTORY_WAIT: Duration = Duration::from_millis(300);

type Manager = Result<Arc<dyn UnitChanges>, String>;

/// This host's units: `systemctl`, the desired state and the metrics store, followed over the
/// user manager's bus.
pub struct HostUnitsSource {
    cfg: Config,
    installed: Arc<Mutex<Option<std::collections::BTreeSet<String>>>>,
    history: Arc<tokio::sync::Mutex<units::History>>,
    /// What the last take listed.
    listing: Mutex<Option<Arc<units::Listing>>>,
    syncing: Arc<AtomicBool>,
    manager: Box<dyn Fn() -> Manager + Send + Sync>,
    follower: OnceLock<Follower>,
}

impl HostUnitsSource {
    pub fn new(cfg: Config) -> HostUnitsSource {
        HostUnitsSource::following(cfg, Box::new(crate::host_changes))
    }

    /// `new`, hearing changes from the manager `manager` opens.
    pub fn following(
        cfg: Config,
        manager: Box<dyn Fn() -> Manager + Send + Sync>,
    ) -> HostUnitsSource {
        HostUnitsSource {
            cfg,
            installed: Default::default(),
            history: Default::default(),
            listing: Default::default(),
            syncing: Default::default(),
            manager,
            follower: OnceLock::new(),
        }
    }

    /// Tops the execution history up from the store in the background, waiting a bounded moment for it: a store slower than that is served as the history held. True when the top-up finished in time.
    async fn sync_history(&self) -> bool {
        if self.syncing.swap(true, Ordering::AcqRel) {
            return false;
        }
        let (endpoint, history, syncing) = (
            self.cfg.metrics_endpoint.clone(),
            self.history.clone(),
            self.syncing.clone(),
        );
        let task = tokio::spawn(async move {
            units::sync_history(endpoint, &history, crate::now_s()).await;
            syncing.store(false, Ordering::Release);
        });
        tokio::time::timeout(HISTORY_WAIT, task).await.is_ok()
    }

    /// `listing` over the history held; `synced` is whether the top-up before it finished.
    fn built(listing: &units::Listing, synced: bool, history: &units::History) -> Taken {
        let snap = units::snapshot(listing, crate::now_s(), history);
        let settled = synced && snap.errors.is_empty();
        Taken {
            snap,
            settled,
            history_rev: history.revision(),
        }
    }
}

impl UnitsSource for HostUnitsSource {
    fn changes(&self) -> Result<u64, String> {
        self.follower
            .get_or_init(|| Follower::start((self.manager)()))
            .changes()
    }

    fn take(&self) -> Pin<Box<dyn Future<Output = Taken> + Send + '_>> {
        Box::pin(async move {
            let src = units::Sources {
                run: self.cfg.run.clone(),
                systemctl: self.cfg.systemctl.clone(),
                metrics_endpoint: self.cfg.metrics_endpoint.clone(),
                path: self.cfg.path.clone(),
                budget: self.cfg.budget,
                units_install: self.cfg.units_install.clone(),
                installed: self.installed.clone(),
            };
            let synced = self.sync_history().await;
            let listing = Arc::new(units::list(&src).await);
            *self.listing.lock().unwrap_or_else(PoisonError::into_inner) = Some(listing.clone());
            Self::built(&listing, synced, &*self.history.lock().await)
        })
    }

    fn recheck(&self, after_rev: u64) -> Pin<Box<dyn Future<Output = Option<Taken>> + Send + '_>> {
        Box::pin(async move {
            let synced = self.sync_history().await;
            let listing = self
                .listing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()?;
            let history = self.history.lock().await;
            (!synced || history.revision() > after_rev)
                .then(|| Self::built(&listing, synced, &history))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::RuntimeError;
    use std::collections::VecDeque;
    use std::os::unix::net::UnixStream;
    use tokio::sync::{mpsc, Notify};

    /// A manager whose drains answer from a queue, each reported once it has been taken.
    struct Fake {
        answers: Mutex<VecDeque<Result<bool, String>>>,
        wire: (UnixStream, UnixStream),
        pending: Arc<Notify>,
        drained: mpsc::UnboundedSender<()>,
    }

    impl UnitChanges for Fake {
        fn follow_changes(&self) -> runtime::Result<Wake> {
            Ok(Wake {
                fd: self
                    .wire
                    .0
                    .try_clone()
                    .map_err(|e| RuntimeError::new(e.to_string()))?
                    .into(),
                pending: self.pending.clone(),
            })
        }

        fn drain_changes(&self) -> runtime::Result<bool> {
            let next = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(false));
            let _ = self.drained.send(());
            next.map_err(RuntimeError::new)
        }
    }

    #[test_id(tnvgv4n)]
    #[tokio::test]
    async fn each_signalled_change_is_counted_and_a_failed_drain_loses_the_source_naming_why() {
        let (tx, mut drained) = mpsc::unbounded_channel();
        let fake = Arc::new(Fake {
            answers: Default::default(),
            wire: UnixStream::pair().unwrap(),
            pending: Arc::default(),
            drained: tx,
        });
        let follower = Follower::start(Ok(fake.clone()));
        drained.recv().await.unwrap();
        assert_eq!(follower.changes(), Ok(0));
        fake.answers.lock().unwrap().push_back(Ok(true));
        fake.pending.notify_one();
        drained.recv().await.unwrap();
        while follower.changes() == Ok(0) {
            tokio::task::yield_now().await;
        }
        assert_eq!(follower.changes(), Ok(1));
        fake.answers
            .lock()
            .unwrap()
            .push_back(Err("bus closed the connection".into()));
        fake.pending.notify_one();
        drained.recv().await.unwrap();
        while follower.changes().is_ok() {
            tokio::task::yield_now().await;
        }
        assert!(follower
            .changes()
            .unwrap_err()
            .contains("bus closed the connection"));
    }

    #[test_id(tn78lfw)]
    #[tokio::test]
    async fn a_host_recheck_rereads_the_history_over_the_held_listing_and_starts_no_process() {
        let d = testkit::TempDir::new("loom-units-recheck");
        std::fs::create_dir(d.join("desired")).unwrap();
        let starts = d.join("starts");
        // Real scripts, because a nonexistent program cannot show it was never run. Each fails, so
        // neither answer is held and any second listing would run it again.
        for name in ["systemctl", "units-install"] {
            testkit::write_exe(
                d.join(name),
                &format!("#!/bin/sh\necho {name} >> '{}'\nexit 3\n", starts.display()),
            );
        }
        let cfg = Config {
            systemctl: d.join("systemctl").display().to_string(),
            units_install: d.join("units-install").display().to_string(),
            ..crate::in_process_tests::test_config()
        };
        let source = HostUnitsSource::following(cfg, Box::new(|| Err("none".into())));
        let started = || std::fs::read_to_string(&starts).unwrap();
        let taken = source.take().await;
        let by_the_take = started();
        assert!(
            by_the_take.contains("systemctl") && by_the_take.contains("units-install"),
            "{by_the_take}"
        );
        while source.syncing.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        assert!(
            source.recheck(taken.history_rev).await.is_none(),
            "the history has not moved"
        );
        while source.syncing.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        {
            let mut history = source.history.lock().await;
            history.error = None;
            history.insert(&units::store_row("job.service", crate::now_s()));
        }
        let again = source
            .recheck(taken.history_rev)
            .await
            .expect("the history moved");
        while source.syncing.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        let synced = source.history.lock().await.error.clone();
        assert!(
            synced.is_some_and(|e| e.starts_with("unit-run:")),
            "the recheck syncs: with no store configured, a sync records its failure"
        );
        assert_eq!(started(), by_the_take);
        assert!(again.history_rev > taken.history_rev);
        assert!(
            again
                .snap
                .errors
                .iter()
                .any(|e| e.starts_with("unit list:")),
            "the held listing's errors: {:?}",
            again.snap.errors
        );
    }

    #[test_id(tw79qac)]
    #[tokio::test]
    async fn a_host_recheck_whose_top_up_is_unfinished_answers_unsettled_though_nothing_moved() {
        let d = testkit::TempDir::new("loom-units-recheck-unfinished");
        std::fs::create_dir(d.join("desired")).unwrap();
        let cfg = Config {
            systemctl: d.join("no-systemctl").display().to_string(),
            units_install: d.join("no-installer").display().to_string(),
            ..crate::in_process_tests::test_config()
        };
        let source = HostUnitsSource::following(cfg, Box::new(|| Err("none".into())));
        let taken = source.take().await;
        while source.syncing.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        // An error-free reading, so only the top-up can leave it unsettled.
        *source.listing.lock().unwrap() = Some(Arc::new(units::Listing {
            names: vec![],
            live: Default::default(),
            declared: None,
            errors: vec![],
        }));
        {
            let mut history = source.history.lock().await;
            (history.error, history.synced) = (None, true);
        }
        source.syncing.store(true, Ordering::Release);
        let unfinished = source
            .recheck(taken.history_rev)
            .await
            .expect("an unfinished top-up is not nothing new");
        assert!(
            unfinished.snap.errors.is_empty(),
            "{:?}",
            unfinished.snap.errors
        );
        assert!(!unfinished.settled);
        assert_eq!(unfinished.history_rev, taken.history_rev);
        source.syncing.store(false, Ordering::Release);
        assert!(
            source.recheck(taken.history_rev).await.is_none(),
            "a finished top-up over an unmoved history"
        );
    }

    #[test_id(t2p1009)]
    #[tokio::test]
    async fn no_connection_is_a_lost_source_from_the_start() {
        let follower = Follower::start(Err("no user manager".into()));
        assert_eq!(follower.changes(), Err("no user manager".to_string()));
    }
}
