//! What a landing added to Spira that the brief's Surfaces do not list: `machinery` read at the
//! tree before and at the tree after, from the code alone.

use std::path::Path;

use spira_config::upkeep::{unlisted_surface, Amendment};

use crate::answer::{machinery, Entry, Kind};
use crate::live::Absent;

/// The kinds a Surfaces entry can name; configuration keys have no path that serves them.
const SURFACE_KINDS: [Kind; 4] = [Kind::Tables, Kind::Topics, Kind::Tasks, Kind::Verbs];

fn code_only() -> Absent {
    Absent("not asked: the answer is from the code".into())
}

fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Tables => "table",
        Kind::Topics => "topic",
        Kind::Tasks => "task",
        Kind::Verbs => "verb",
        Kind::Keys => "key",
    }
}

/// Each entry of a surface kind the tree at `new` has and the tree at `old` has not.
pub fn added(old: &Path, new: &Path) -> Result<Vec<(Kind, Entry)>, String> {
    let mut out = Vec::new();
    for kind in SURFACE_KINDS {
        let before = machinery(kind, old, &code_only())?;
        let after = machinery(kind, new, &code_only())?;
        out.extend(
            after
                .entries
                .into_iter()
                .filter(|e| !before.entries.iter().any(|b| b.name == e.name))
                .map(|e| (kind, e)),
        );
    }
    Ok(out)
}

/// An amendment for each added entry that `brief`'s Surfaces do not list.
pub fn unlisted(brief: &str, added: &[(Kind, Entry)]) -> Vec<Amendment> {
    added
        .iter()
        .filter_map(|(kind, entry)| {
            let path = entry.facts.get("declared in")?.first()?;
            unlisted_surface(brief, word(*kind), &entry.name, path)
        })
        .collect()
}

#[cfg(test)]
mod tests;
