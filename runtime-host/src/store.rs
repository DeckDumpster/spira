//! The store's hot reads, in this process (design S7b). [`start`] builds the projection once and
//! installs it for every reader in the process, then the `store.changed` source keeps it current on the store's
//! `watch` long-poll. A reader whose projection fell behind or lost its watch is refused, never handed an
//! old picture.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use runtime::changes::{AppliedRev, Changes};
use spira_store::lc_call::LcClient;
use store_view::Projection;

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

/// The watch thread of [`run`]; dropping it asks the thread to stop.
pub struct Store {
    stop: Arc<AtomicBool>,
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
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::Builder::new()
        .name("store-watch".into())
        .spawn(move || {
            spira_store::lc_call::as_task("store-watch", || views.run(&flag, &mut |_| {}))
        })
        .map_err(|e| format!("store watch thread: {e}"))?;
    Ok(Store { stop })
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
