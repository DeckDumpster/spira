//! The tmux hooks that stamp a cockpit change ending no process: `layout ensure` installs them,
//! and the reconciler holds no answer about a server that lacks one.

use std::path::{Path, PathBuf};

/// Each hook with the `set-hook` flag naming its scope.
pub const HOOKS: [(&str, &str); 5] = [
    ("session-closed", "-g"),
    ("session-renamed", "-g"),
    ("window-unlinked", "-g"),
    ("after-set-option", "-g"),
    ("window-layout-changed", "-gw"),
];

/// The one tmux invocation listing both scopes.
pub const SHOW: [&str; 5] = ["show-hooks", "-g", ";", "show-hooks", "-gw"];

/// The file whose modification time moves on every such change.
pub fn stamp(run: &Path) -> PathBuf {
    run.join("cockpit.moved")
}

pub fn command(run: &Path) -> String {
    format!("run-shell -b \"touch {}\"", stamp(run).display())
}

/// The hooks `listing` (what `SHOW` prints) does not set to `command`. An unset hook is listed
/// by its bare name, a set one as `name[index] command` with tmux's own quoting.
pub fn missing(listing: &str, run: &Path) -> Vec<(&'static str, &'static str)> {
    let unquoted = |s: &str| s.replace('"', "");
    let want = unquoted(&command(run));
    HOOKS
        .into_iter()
        .filter(|(name, _)| {
            !listing.lines().any(|line| {
                line.split_once(' ').is_some_and(|(slot, set)| {
                    slot.strip_prefix(name).is_some_and(|index| index.starts_with('[')) && unquoted(set) == want
                })
            })
        })
        .collect()
}
