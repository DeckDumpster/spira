//! Where the Concierge's session is recorded, for the Concierge and for a move to another machine.

use std::path::{Path, PathBuf};

/// The session record: its id, then the directory it runs in.
pub fn file(run: &Path) -> PathBuf {
    run.join("concierge-session")
}

/// `(id, directory)` of a record's text; the directory is empty when it names none.
pub fn read(text: &str) -> Option<(&str, &str)> {
    let mut lines = text.lines();
    let id = lines.next().filter(|id| !id.is_empty())?;
    Some((id, lines.next().unwrap_or("")))
}

/// Found by id in whichever project directory holds it.
pub fn transcript(projects: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let name = format!("{id}.jsonl");
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|d| d.path().join(&name))
        .find(|f| f.is_file())
}
