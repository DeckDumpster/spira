//! A complete config file for a test that starts a built program: every key declared from the
//! harness tree's `testlib/complete.toml`, with the test's own values laid over it by the
//! `spira-config` binary, the only writer of that file.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The harness tree: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`.
pub fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match (var("SPIRA_HOME"), var("SPIRA_RELEASE")) {
        (Some(h), _) => PathBuf::from(h),
        (None, Some(r)) => PathBuf::from(r).join("spira"),
        _ => panic!("neither SPIRA_HOME nor SPIRA_RELEASE is set: run under `work test`"),
    }
}

/// Writes `<dir>/config.toml` and returns its path. Each `SPIRA_<KEY>` in `declare` becomes
/// `spira.<key>`. The test crate lists `spira-config` among its `test-bins`.
pub fn fixture(dir: &Path, declare: &[(&str, &str)]) -> PathBuf {
    let from = home().join("testlib/complete.toml");
    let to = dir.join("config.toml");
    std::fs::copy(&from, &to).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    for (key, value) in declare {
        let name = key
            .strip_prefix("SPIRA_")
            .unwrap_or(key)
            .to_ascii_lowercase();
        let out = Command::new(crate::bin_exe("spira-config"))
            .env_clear()
            .env("SPIRA_HOME", home())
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
