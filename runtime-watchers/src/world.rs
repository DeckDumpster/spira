//! Where the watchers' snapshots come from: files under the run directory and the lifecycle
//! store through spira-lc's socket. No process is launched here; the wiki's git is `wiki_git`.

use std::ops::Deref;
use std::path::Path;

use serde_json::Value;
use spira_config::nonwork::{status_args, Kind, Which};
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

/// What the publish and deploy watchers take from the landing group.
pub trait Landing: Sync {
    /// The commit a ref names in `repo` (`unpublished::rev`).
    fn rev(&self, git: &Path, repo: &Path, name: &str) -> Result<String, String>;
    /// `git` in `dir`, run as the landing group runs it, under `deadline` (`edge::git_through`).
    fn fetch(
        &self,
        git: &Path,
        dir: &Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<String, String>;
    /// How far the forge trails `name`'s landing ref (`unpublished::measure`).
    fn measure(&self, git: &Path, name: &str, now: u64) -> Result<Measurement, String>;
}

/// One repo's unpublished measurement: the body lc-serve keeps, and what the snapshot reads of it.
pub struct Measurement {
    pub record: String,
    /// `None` for a repo declared to publish nowhere.
    pub measured: Option<Measured>,
}

pub struct Measured {
    pub count: u64,
    pub oldest_arrival: Option<u64>,
    pub read_at: u64,
}

pub(crate) fn registry() -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(spira_config::repos::Registry::from_env(
        Default::default(),
        &home,
    ))
}

/// A top-level frontmatter value, unquoted; empty when the page has none.
pub(crate) fn frontmatter(text: &str, key: &str) -> String {
    let mut lines = text.split('\n');
    if lines.next() != Some("---") {
        return String::new();
    }
    for l in lines.take_while(|l| *l != "---") {
        if let Some(v) = l.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return v
                .trim_start_matches([' ', '\t', '"', '\''])
                .trim_end_matches([' ', '\t', '"', '\'', '\r'])
                .to_string();
        }
    }
    String::new()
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

    /// The open asks as a JSON list; lines before the list (a notice the store printed) are skipped.
    pub(crate) fn open_asks_json(&self) -> Result<String, String> {
        let [flag, filter] = status_args(Kind::Ask, Which::Open);
        let argv = [
            "plan",
            "items",
            "--label",
            &self.ask_label,
            &flag,
            &filter,
            "--full",
        ];
        let out = self.lc_named(&argv)?;
        match plan_items(&out) {
            Some(list) => Ok(Value::Array(list).to_string()),
            None => Err(format!(
                "spira-lc {} exited 0 but printed no item list: {:?}",
                argv.join(" "),
                out.chars().take(200).collect::<String>()
            )),
        }
    }

}
