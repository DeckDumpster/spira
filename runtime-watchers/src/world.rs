//! Where the watchers' snapshots come from: files under the run directory and the lifecycle
//! store through spira-lc's socket. No process is launched here; the wiki's git is `wiki_git`.

use std::ops::Deref;

use task_kernel::world::{lc_call, World};

/// The revisions one `event-seq --since` reads, here and in the readiness look.
pub use task_kernel::shape::EVENT_SEQ_SPAN;

/// The configured world, as the watcher rows' effects read it.
pub struct Watched<'a>(pub &'a World);

impl Deref for Watched<'_> {
    type Target = World;

    fn deref(&self) -> &World {
        self.0
    }
}

impl Watched<'_> {
    pub(crate) fn lc(&self, argv: &[&str]) -> Option<String> {
        match store_view::held_read(argv) {
            Some(held) => held.ok(),
            None => lc_call(&self.lc_socket, argv).ok(),
        }
    }
}
