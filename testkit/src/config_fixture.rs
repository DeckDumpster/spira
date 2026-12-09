//! A complete config file for a test that starts a built program: every key declared from the
//! harness tree's `testlib/complete.toml`, with the test's own values laid over it by the
//! `spira-config` binary, the only writer of that file.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Writes `<dir>/config.toml` from the harness tree `home` and returns its path. Each `SPIRA_<KEY>` in `declare` becomes
/// `spira.<key>`. The test crate lists `spira-config` among its `test-bins`.
pub fn fixture(home: &Path, dir: &Path, declare: &[(&str, &str)]) -> PathBuf {
    let from = home.join("testlib/complete.toml");
    let to = dir.join("config.toml");
    std::fs::copy(&from, &to).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    for (key, value) in declare {
        let name = key
            .strip_prefix("SPIRA_")
            .unwrap_or(key)
            .to_ascii_lowercase();
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let out = Command::new(crate::bin_exe("spira-config"))
            .arg("set")
            .arg(format!("spira.{name}"))
            .arg(value)
            .arg(&to)
            .output()
            .expect("spira-config runs");
        assert!(
            out.status.success(),
            "spira-config set {key}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    to
}
