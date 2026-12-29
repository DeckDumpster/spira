//! Which session is the Concierge's: its id, then the directory it runs in.

use std::path::PathBuf;

use spira_config::concierge_record;

use crate::{stop, Said, Site};

/// The rows of a transcript a model is looked for in.
const TAIL: usize = 500;

pub fn file(s: &Site) -> PathBuf {
    concierge_record::file(&s.run)
}

pub fn id(s: &Site) -> Option<String> {
    let text = std::fs::read_to_string(file(s)).ok()?;
    concierge_record::read(&text).map(|(id, _)| id.to_string())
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

pub fn transcript(s: &Site, id: &str) -> Option<PathBuf> {
    concierge_record::transcript(&s.projects, id)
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
