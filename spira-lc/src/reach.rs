//! What this process has itself seen of a content store's connection. The unreachable window
//! opens at a failed or lost connection and ends when a query is answered; a request whose content
//! work overlaps it carries that on its recorder, and its slow-query line says so.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use state_store::phases::Recorder;

type Servers = HashMap<(String, u16), Arc<Reach>>;

#[derive(Default)]
struct State {
    unreachable: bool,
    working: Vec<Arc<Recorder>>,
}

#[derive(Default)]
pub(crate) struct Reach(Mutex<State>);

impl Reach {
    /// The one window of the server at `host:port`, shared by every connection to it.
    pub(crate) fn of(host: &str, port: u16) -> Arc<Reach> {
        static SERVERS: Mutex<Option<Servers>> = Mutex::new(None);
        let mut servers = SERVERS.lock().unwrap_or_else(|e| e.into_inner());
        servers
            .get_or_insert_with(Servers::new)
            .entry((host.to_string(), port))
            .or_default()
            .clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// This thread's request is doing content work until the guard drops.
    pub(crate) fn working(&self) -> Working<'_> {
        let request = state_store::phases::tracked();
        if let Some(r) = &request {
            let mut s = self.state();
            if s.unreachable {
                r.note_content_unreachable();
            }
            s.working.push(r.clone());
        }
        Working {
            reach: self,
            request,
        }
    }

    /// A connection was refused, absent or lost.
    pub(crate) fn lost(&self) {
        let mut s = self.state();
        s.unreachable = true;
        s.working.iter().for_each(|r| r.note_content_unreachable());
    }

    /// The server answered a query.
    pub(crate) fn answered(&self) {
        self.state().unreachable = false;
    }
}

pub(crate) struct Working<'a> {
    reach: &'a Reach,
    request: Option<Arc<Recorder>>,
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        let Some(request) = &self.request else { return };
        let mut s = self.reach.state();
        if let Some(i) = s.working.iter().position(|r| Arc::ptr_eq(r, request)) {
            s.working.swap_remove(i);
        }
    }
}
