//! `cockpit.ensure`'s observe: the cockpit's inputs, stat'd, and the tmux server's identity.
//! It starts no program and reads no `/proc`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use deciders::cockpit_ensure::{Conf, Observation};
use spira_config::cockpit_hooks;

fn mtime_ns(path: &Path) -> Option<u64> {
    let d = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?;
    u64::try_from(d.as_nanos()).ok()
}

pub fn observe_at(conf: &cockpit_ops::layout::Conf) -> Observation {
    let bin = Path::new(&conf.spira_release).join("bin");
    Observation {
        socket: cockpit_hooks::server_identity(),
        moved_ns: mtime_ns(&cockpit_hooks::stamp(&conf.run)),
        down: conf.down_marker().exists(),
        health_mtime_ns: mtime_ns(&bin.join(cockpit_ops::layout::HEALTH_BIN)),
        layout_mtime_ns: mtime_ns(&bin.join("layout")),
        conf: Conf {
            right_pct: conf.right_pct,
            mouse: conf.mouse_on,
            clipboard: conf.clipboard_on,
            idle_secs: conf.idle_secs,
        },
    }
}

/// The observe runner: the cockpit's own conf, as `layout` resolves it.
pub fn observe() -> Result<String, String> {
    let obs = observe_at(&cockpit_ops::layout::Conf::from_env()?);
    serde_json::to_string(&obs).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tm5d2gc)]
    #[test]
    fn the_release_the_row_watches_is_the_one_the_observe_resolves_and_refuses_without() {
        let _env = testkit::env(&[(deciders::cockpit_ensure::RELEASE_KEY, None)]);
        let why = cockpit_ops::layout::Conf::from_env()
            .err()
            .expect("no release, no conf");
        assert!(why.contains(deciders::cockpit_ensure::RELEASE_KEY), "{why}");
        assert!(observe()
            .unwrap_err()
            .contains(deciders::cockpit_ensure::RELEASE_KEY));
    }
}
