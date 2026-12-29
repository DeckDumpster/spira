//! The host round slot, as anyone but its holder reads it: a round placed on this host keeps an
//! exclusive `flock` on [`FILE`] and writes `pid <n> repo <name>` in it.

use std::fs::{File, TryLockError};
use std::path::Path;

pub const FILE: &str = "host-round.lock";

/// Whether a host round holds the slot now. Holds nothing past the call and writes nothing; an
/// unreadable slot reads as free.
pub fn is_held(state_dir: &Path) -> bool {
    File::open(state_dir.join(FILE))
        .is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Whether a round holds the slot, and the repository it recorded; `None` there is a holder
/// that named none, which holds back every repository.
pub fn state(state_dir: &Path) -> (bool, Option<String>) {
    if !is_held(state_dir) {
        return (false, None);
    }
    let text = std::fs::read_to_string(state_dir.join(FILE)).unwrap_or_default();
    let repo = text
        .split_once(" repo ")
        .map(|(_, r)| r.trim().to_string())
        .filter(|r| !r.is_empty());
    (true, repo)
}
