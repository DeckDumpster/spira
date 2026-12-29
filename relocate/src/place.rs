//! Carried files put where this machine keeps them. What they replace is moved aside.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// `rel` under `root`; refuses one that would leave it.
pub fn under(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if rel.is_empty() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!(
            "the backup names a path outside its place: {rel:?}"
        ));
    }
    Ok(root.join(p))
}

/// Moves `from` to `to`, across disks too; an earlier `to` is left and the new one numbered.
pub fn move_aside(host: &dyn crate::host::Host, from: &Path, to: &Path) -> Result<(), String> {
    if fs::symlink_metadata(from).is_err() {
        return Ok(());
    }
    let mut at = to.to_path_buf();
    let mut n = 1;
    while fs::symlink_metadata(&at).is_ok() {
        n += 1;
        at = PathBuf::from(format!("{}.{n}", to.display()));
    }
    move_to(host, from, &at)
}

pub fn move_to(host: &dyn crate::host::Host, from: &Path, to: &Path) -> Result<(), String> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            let (from, to) = (from.display().to_string(), to.display().to_string());
            host.must(&["mv", &from, &to], None, crate::host::LONG)
                .map(drop)
        }
        Err(e) => Err(format!("{} to {}: {e}", from.display(), to.display())),
    }
}

/// `to` made to hold `bytes`; a different file there goes to `aside` first.
pub fn put(
    host: &dyn crate::host::Host,
    to: &Path,
    bytes: &[u8],
    aside: &Path,
) -> Result<(), String> {
    let at = |e: std::io::Error| format!("{}: {e}", to.display());
    match fs::read(to) {
        Ok(had) if had == bytes => return Ok(()),
        Ok(_) => move_aside(host, to, aside)?,
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(at(e)),
    }
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir).map_err(at)?;
    }
    fs::write(to, bytes).map_err(at)
}
