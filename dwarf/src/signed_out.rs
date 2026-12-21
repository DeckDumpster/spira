//! Sign-ins whose tool could not sign in. One file per entry, so every rune that lists the entry
//! skips it; only [`clear`] puts it back, never a clock.

use spira_config::SignInEntry;
use std::path::{Path, PathBuf};

pub const CLEAR_VERB: &str = "sign-in-clear";

/// Holds one file per entry that is out.
pub fn dir(default_pause: &Path) -> PathBuf {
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

/// `Ok(true)` when this call put the entry out of rotation, `Ok(false)` when it already was.
pub fn set(default_pause: &Path, entry: &SignInEntry, why: &str) -> std::io::Result<bool> {
    std::fs::create_dir_all(dir(default_pause))?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file(default_pause, entry))
    {
        Ok(mut f) => std::io::Write::write_all(&mut f, why.as_bytes()).map(|()| true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether `entry`, as listed in `persona.<rune>.sign_ins`, was out and now is not.
pub fn clear(default_pause: &Path, entry: &str) -> bool {
    std::fs::remove_file(dir(default_pause).join(entry.replace('/', "%"))).is_ok()
}
