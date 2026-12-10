//! Where the watchers' snapshots come from: files under the run directory and the lifecycle
//! store through spira-lc's socket. No process is launched here; the wiki's git is `wiki_git`.

use std::ops::Deref;
use std::path::Path;

use serde_json::Value;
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

/// What the deploy watcher takes from the landing group.
pub trait Landing: Sync {
    /// The commit a ref names in `repo` (`unpublished::rev`).
    fn rev(&self, git: &Path, repo: &Path, name: &str) -> Result<String, String>;
}

pub(crate) fn registry() -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(spira_config::repos::Registry::from_env(
        Default::default(),
        &home,
    ))
}

/// The `items` of the `{watermark, items}` object a `spira-lc plan items` door printed, skipping
/// any notice lines the store printed before it.
pub(crate) fn plan_items(out: &str) -> Option<Vec<Value>> {
    out.char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || out.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| {
            match serde_json::from_str::<Value>(&out[i..])
                .ok()?
                .get_mut("items")?
                .take()
            {
                Value::Array(list) => Some(list),
                _ => None,
            }
        })
}

impl Watched<'_> {
    pub(crate) fn lc(&self, argv: &[&str]) -> Option<String> {
        match store_view::held_read(argv) {
            Some(held) => held.ok(),
            None => lc_call(&self.lc_socket, argv).ok(),
        }
    }
}
