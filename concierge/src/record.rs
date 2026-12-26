//! Which session is the Concierge's: its id, then the directory it runs in.

use std::path::PathBuf;

use crate::{stop, Said, Site};

/// The rows of a transcript a model is looked for in.
const TAIL: usize = 500;

pub fn file(s: &Site) -> PathBuf {
    s.run.join("concierge-session")
}

pub fn id(s: &Site) -> Option<String> {
    let text = std::fs::read_to_string(file(s)).ok()?;
    let id = text.lines().next()?;
    (!id.is_empty()).then(|| id.to_string())
}

/// The recorded id when it can be resumed here; says why when it is not.
pub fn resumable(s: &Site) -> Option<String> {
    let f = file(s);
    let Ok(text) = std::fs::read_to_string(&f) else {
        eprintln!(
            "concierge: no session file ({}) — starting fresh",
            f.display()
        );
        return None;
    };
    let mut lines = text.lines();
    let (id, cwd) = (lines.next()?, lines.next()?);
    if id.is_empty() {
        return None;
    }
    if cwd != s.cwd {
        eprintln!(
            "concierge: last session was in {cwd} (now {}) — starting empty",
            s.cwd
        );
        return None;
    }
    Some(id.to_string())
}

/// Names `new` in the record, and the id it replaces as `previous:`. The hook that hears of a
/// session starting never writes it.
pub fn write(s: &Site, new: &str) -> Said<()> {
    let mut text = format!("{new}\n{}\n", s.cwd);
    if let Some(old) = id(s).filter(|old| old != new) {
        text.push_str(&format!("previous:{old}\n"));
    }
    let to = file(s);
    let tmp = to.with_extension(std::process::id().to_string());
    let done = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &to));
    done.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        stop(1, format!("cannot write the session record: {e}"))
    })
}

/// Found by id in whichever project directory holds it, so the client's rule for naming those
/// directories is not repeated here.
pub fn transcript(s: &Site, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let name = format!("{id}.jsonl");
    std::fs::read_dir(&s.projects)
        .ok()?
        .flatten()
        .map(|d| d.path().join(&name))
        .find(|f| f.is_file())
}

/// The model of the session's last real answer.
pub fn model(s: &Site, id: &str) -> Option<String> {
    /// What the client names itself in the rows it writes for errors and interrupts.
    const CLIENT: &str = "<synthetic>";
    let whole = std::fs::read(transcript(s, id)?).ok()?;
    whole
        .rsplit(|b| *b == b'\n')
        .take(TAIL)
        .filter_map(|row| serde_json::from_slice::<serde_json::Value>(row).ok())
        .filter(|row| row["type"] == "assistant")
        .filter_map(|row| Some(row["message"]["model"].as_str()?.to_string()))
        .find(|m| m != CLIENT)
}
