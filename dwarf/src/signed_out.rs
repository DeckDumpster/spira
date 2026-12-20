//! Sign-ins whose tool could not sign in. One file per entry, so every rune that lists the entry
//! skips it; only [`clear`] puts it back, never a clock.

use spira_config::SignInEntry;
use std::path::{Path, PathBuf};

pub const CLEAR_VERB: &str = "sign-in-clear";

fn dir(default_pause: &Path) -> PathBuf {
    let mut d = default_pause.as_os_str().to_owned();
    d.push(".signed-out");
    PathBuf::from(d)
}

fn file(default_pause: &Path, entry: &SignInEntry) -> PathBuf {
    dir(default_pause).join(entry.to_string().replace('/', "%"))
}

pub fn is_out(default_pause: &Path, entry: &SignInEntry) -> bool {
    file(default_pause, entry).exists()
}

/// Whether this call put the entry out of rotation; `false` when it already was.
pub fn set(default_pause: &Path, entry: &SignInEntry, why: &str) -> bool {
    let path = file(default_pause, entry);
    let _ = std::fs::create_dir_all(dir(default_pause));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, why.as_bytes()))
        .is_ok()
}

/// Whether `entry`, as listed in `persona.<rune>.sign_ins`, was out and now is not.
pub fn clear(default_pause: &Path, entry: &str) -> bool {
    std::fs::remove_file(dir(default_pause).join(entry.replace('/', "%"))).is_ok()
}

pub fn listed(default_pause: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir(default_pause))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().replace('%', "/"))
        .collect();
    out.sort();
    out
}
