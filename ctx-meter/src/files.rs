//! Write-by-rename.

use std::path::Path;

/// `body` to `path` by rename from a pid-named sibling, creating the directory; a reader never
/// sees a partial file.
pub fn try_write_by_rename(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = format!("{}.{}", path.display(), std::process::id());
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}
