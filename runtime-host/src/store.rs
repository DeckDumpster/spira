//! The store's hot reads, in this process (design S7b). [`start`] builds the projection once and
//! installs it for every reader in the process, then the `store.changed` source keeps it current on the store's
//! `watch` long-poll. A reader whose projection fell behind or lost its watch is refused, never handed an
//! old picture.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use runtime::changes::{AppliedRev, Changes};
use spira_store::lc_call::LcClient;
use store_view::{Polled, Projection};

/// The revision of the store the in-process copy has applied, set by the `store.changed` source.
#[derive(Default)]
pub struct ChangeTable(AppliedRev);

impl ChangeTable {
    /// Moves the table to `rev`; it never moves back.
    pub fn set(&self, rev: u64) {
        self.0.set(rev);
    }
}

impl ChangeTable {
    /// A confirmation with no event: it gives a table that holds nothing its first revision and
    /// moves no other, so a write outside every watched prefix never reads as a change.
    pub fn settle(&self, rev: u64) {
        if self.0.rev().is_none() {
            self.0.set(rev);
        }
    }
}

impl Changes for ChangeTable {
    fn rev(&self) -> Option<u64> {
        self.0.rev()
    }
}

/// Installs the projection of the store on `lc_socket` and loads it. The first load is tried
/// here so the first tick reads; a store that does not answer yet is the watch's to load once it
/// does, and readers refuse until then. The watch itself is the `store.changed` source's.
pub fn start(
    lc_socket: &Path,
    prefixes: &[&str],
) -> Result<(Arc<Projection>, Arc<ChangeTable>), String> {
    install(scheduler_projection(LcClient::socket(lc_socket), prefixes)?)
}

fn scheduler_projection(client: LcClient, prefixes: &[&str]) -> Result<Projection, String> {
    Ok(Projection::configured(client)?.with_prefixes(prefixes))
}

fn install(views: Projection) -> Result<(Arc<Projection>, Arc<ChangeTable>), String> {
    let views = Arc::new(views);
    if !Arc::ptr_eq(&store_view::install(views.clone()), &views) {
        return Err("the store views are already installed in this process".into());
    }
    if let Err(e) = views.load() {
        eprintln!("spira-runtime: store views not loaded at boot: {e}");
    }
    // The engine trusts a row's saved stream and revision only against a revision it can read.
    let table = ChangeTable::default();
    if let Some(rev) = views.loaded_rev() {
        table.set(rev);
    }
    Ok((views, Arc::new(table)))
}

/// The revision a view's watch last reported reaching; a wait on it is woken by each report.
#[derive(Default)]
pub struct Reached {
    held: std::sync::Mutex<Option<u64>>,
    moved: std::sync::Condvar,
}

impl Reached {
    /// Records `rev` as reached when it is past the one held, and wakes every wait.
    pub fn reach(&self, rev: u64) {
        let mut held = self.held.lock().unwrap_or_else(|p| p.into_inner());
        if held.is_none_or(|h| h < rev) {
            *held = Some(rev);
        }
        self.moved.notify_all();
    }

    /// Records the revision a step of the watch reached, whichever way it advanced the view.
    pub fn note(&self, polled: &Polled) {
        match polled {
            Polled::Quiet { rev } | Polled::Reloaded { rev } => self.reach(*rev),
            Polled::Applied { through, .. } => self.reach(*through),
        }
    }

    /// Returns once the view has reached `wanted`, at once when it already has; fails naming the
    /// revision held and the one wanted when it has not within `bound`.
    pub fn wait_for(&self, wanted: u64, bound: std::time::Duration) -> Result<(), String> {
        let held = self.held.lock().unwrap_or_else(|p| p.into_inner());
        // clock-safe: caps a wait that the view's report ends
        let (held, _) = self
            .moved
            .wait_timeout_while(held, bound, |h| h.is_none_or(|h| h < wanted))
            .unwrap_or_else(|p| p.into_inner());
        match *held {
            Some(h) if h >= wanted => Ok(()),
            _ => Err(format!(
                "the view holds revision {held:?}, not {wanted}, after {bound:?}"
            )),
        }
    }
}

/// The watch thread of [`run`]; dropping it asks the thread to stop.
pub struct Store {
    stop: Arc<AtomicBool>,
    reached: Arc<Reached>,
}

impl Store {
    /// Keeps `views` current on a bare watch thread, installing nothing.
    pub fn watch(views: Arc<Projection>) -> Result<Store, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let reached = Arc::new(Reached::default());
        if let Some(rev) = views.loaded_rev() {
            reached.reach(rev);
        }
        let (flag, seen) = (stop.clone(), reached.clone());
        std::thread::Builder::new()
            .name("store-watch".into())
            .spawn(move || {
                spira_store::lc_call::as_task("store-watch", || {
                    views.run(&flag, &mut |polled| seen.note(polled))
                })
            })
            .map_err(|e| format!("store watch thread: {e}"))?;
        Ok(Store { stop, reached })
    }

    /// [`Reached::wait_for`] on the revisions this watch reports.
    pub fn wait_for(&self, wanted: u64, bound: std::time::Duration) -> Result<(), String> {
        self.reached.wait_for(wanted, bound)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// [`install`] on a projection already built, with a bare watch thread and no source: for a test
/// that keeps a projection current without a host.
pub fn run(views: Projection) -> Result<Store, String> {
    let (views, _) = install(views)?;
    Store::watch(views)
}

/// Waits for the store to say it is serving: a `serve/spira-lc` publication other than the last
/// one this has seen, which the store makes each time it starts answering.
pub struct Serving {
    mirror: Option<spira_pub::Retained>,
    seen: std::sync::Mutex<Option<Vec<u8>>>,
}

impl Serving {
    /// Over `mirror`; with none, a wait is its deadline alone.
    pub fn on(mirror: Result<spira_pub::Retained, String>) -> Self {
        let mirror = mirror
            .inspect_err(|e| eprintln!("spira-runtime: the store's start goes unheard: {e}"))
            .ok();
        Serving {
            mirror,
            seen: Default::default(),
        }
    }

    /// Whether the store said it is serving within `wait`.
    pub fn wait(&self, wait: std::time::Duration) -> bool {
        let Some(mirror) = &self.mirror else {
            // waits-on: no publication can be heard, so the deadline alone; cap `wait`
            std::thread::sleep(wait);
            return false;
        };
        let topic = spira_pub::topics::SERVE_LC;
        let last = self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let said = mirror.wait_for(wait, |v| {
            v.get(topic).is_some_and(|now| Some(now) != last.as_ref())
        });
        match said {
            Ok(values) => {
                *self.seen.lock().unwrap_or_else(|p| p.into_inner()) = values.get(topic).cloned();
                true
            }
            Err(_) => false,
        }
    }

    pub fn ready(self) -> crate::composition::StoreReady {
        Arc::new(move |ms| {
            self.wait(std::time::Duration::from_millis(ms));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tuoviol)]
    #[test]
    fn every_report_the_view_makes_wakes_a_wait_for_the_revision_it_names() {
        for (rev, polled) in [
            (3, Polled::Quiet { rev: 3 }),
            (4, Polled::Reloaded { rev: 4 }),
            (
                5,
                Polled::Applied {
                    through: 5,
                    keys: vec![],
                },
            ),
        ] {
            let reached = Reached::default();
            assert!(reached.wait_for(rev, std::time::Duration::ZERO).is_err());
            reached.note(&polled);
            assert_eq!(reached.wait_for(rev, std::time::Duration::ZERO), Ok(()));
        }
    }
}
