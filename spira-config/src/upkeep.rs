//! Keeping a product brief current: what a landing leaves wrong in it, judged from the brief's
//! text and two trees. It proposes brief text and edits nothing. A Surfaces path the landing made
//! untrue is corrected by the steward with no ask; every other change commits on the operator's answer.

use serde::{Deserialize, Serialize};

use crate::brief;
use crate::change_pass::under;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Pointer,
    /// A pointer only Surfaces names, which the steward corrects itself.
    Surfaces,
    Surface,
    Departure,
    Ruling,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Pointer => "pointer",
            Kind::Surfaces => "surfaces",
            Kind::Surface => "surface",
            Kind::Departure => "departure",
            Kind::Ruling => "ruling",
        }
    }
}

/// One change to the brief a landing calls for. `key` names it for as long as it stands, so the
/// same fault seen by a later landing is the same amendment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amendment {
    pub kind: Kind,
    pub key: String,
    pub subject: String,
    pub why: String,
    /// The whole brief as proposed; `None` when the fix is a judgement.
    pub text: Option<String>,
    /// The paths of the surfaces it concerns, which stay under the change pass while it is open.
    pub covers: Vec<String>,
}

/// Which pointer faults the brief has in `exists`' tree, each with the corrected text when
/// `renames` (old path, new path) say where the pointed-at path went.
pub fn broken_pointers(
    text: &str,
    exists: &dyn Fn(&str) -> bool,
    renames: &[(String, String)],
) -> Vec<Amendment> {
    let mut out: Vec<Amendment> = Vec::new();
    let pointers = brief::pointers(text);
    for (section, path) in &pointers {
        if exists(path) || out.iter().any(|a| a.subject == *path) {
            continue;
        }
        let moved = renames
            .iter()
            .find(|(old, _)| old == path)
            .map(|(_, new)| new);
        let corrected = moved.and_then(|new| {
            let fixed = renamed(text, path, new);
            (fixed != text).then_some(fixed)
        });
        let surfaces_only = pointers.iter().all(|(s, p)| p != path || s == "Surfaces");
        out.push(Amendment {
            kind: if surfaces_only {
                Kind::Surfaces
            } else {
                Kind::Pointer
            },
            key: format!("pointer:{path}"),
            why: match moved {
                Some(new) => format!("{section} points at {path}, which was renamed to {new}"),
                None => format!("{section} points at {path}, which is not in the tree"),
            },
            subject: path.clone(),
            text: corrected,
            covers: vec![path.clone()],
        });
    }
    out
}

fn renamed(text: &str, old: &str, new: &str) -> String {
    text.replace(&format!("`./{old}`"), &format!("`{new}`"))
        .replace(&format!("`{old}`"), &format!("`{new}`"))
}

/// What becomes of the [`Kind::Surfaces`] faults of one pass.
#[derive(Debug, PartialEq, Eq)]
pub enum Correction {
    /// Every one follows a rename, and this brief passes the check.
    Renamed(String),
    /// What some surface is served by now is the steward's to judge, and nothing else stands in
    /// the way of a brief that passes.
    Judged,
    /// No corrected brief would pass, or there is nothing to correct: the faults stay amendments.
    Left,
}

pub fn surfaces_correction(
    text: &str,
    found: &[Amendment],
    exists: &dyn Fn(&str) -> bool,
    renames: &[(String, String)],
) -> Correction {
    let mut fixed = text.to_string();
    let mut unrenamed: Vec<&str> = Vec::new();
    let mut any = false;
    for a in found.iter().filter(|a| a.kind == Kind::Surfaces) {
        any = true;
        match renames.iter().find(|(old, _)| *old == a.subject) {
            Some((old, new)) => fixed = renamed(&fixed, old, new),
            None => unrenamed.push(&a.subject),
        }
    }
    if !any {
        return Correction::Left;
    }
    let faults = brief::check(&fixed, exists);
    if faults.is_empty() {
        return Correction::Renamed(fixed);
    }
    let judged = !unrenamed.is_empty()
        && faults.iter().all(|f| {
            f.section == "Surfaces" && unrenamed.iter().any(|p| f.what == brief::not_in_tree(p))
        });
    if judged {
        Correction::Judged
    } else {
        Correction::Left
    }
}

/// Whether Surfaces or Conventions already list `path` or something above it.
pub fn is_listed(text: &str, path: &str) -> bool {
    brief::listed(text).iter().any(|l| under(l, path))
}

/// A surface the landing added that the brief does not list: `name` is what it is called, `kind`
/// what sort of thing it is, `path` the path that serves it.
pub fn unlisted_surface(text: &str, kind: &str, name: &str, path: &str) -> Option<Amendment> {
    if is_listed(text, path) || text.to_lowercase().contains(&name.to_lowercase()) {
        return None;
    }
    let entry = format!("{name} ({kind}): served by `{path}`");
    Some(Amendment {
        kind: Kind::Surface,
        key: format!("surface:{kind}:{name}"),
        subject: name.to_string(),
        why: format!(
            "the landing added the {kind} {name}, served by {path}, and Surfaces does not list it"
        ),
        text: brief::with_entry(text, "Surfaces", &entry),
        covers: vec![path.to_string()],
    })
}

/// Removes the line of `text` that holds `entry`.
fn without(text: &str, entry: &str) -> Option<String> {
    let first = entry.split_whitespace().next()?;
    let mut lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| {
        let l = l.trim_start_matches(['-', '*', ' ']);
        l.starts_with(first) && l.split_whitespace().eq(entry.split_whitespace())
    })?;
    lines.remove(at);
    Some(format!("{}\n", lines.join("\n")))
}

fn needle_of(entry: &str) -> Option<(String, String)> {
    let at = entry.to_lowercase().find("still:")?;
    let mut spans = entry[at..].split('`').skip(1).step_by(2);
    Some((spans.next()?.to_string(), spans.next()?.to_string()))
}

/// The Known departures entry for `item`'s departure from the brief line `line`, naming the
/// operator's `issue` it was built for, if there is one.
pub fn departure_entry(item: &str, issue: Option<&str>, line: &str) -> String {
    match issue {
        Some(issue) => format!("introduced by {item} for {issue}: departs from \"{line}\" (accepted, because the operator's issue takes precedence)"),
        None => format!("introduced by {item}: departs from \"{line}\" (accepted, because the steward advises and never blocks)"),
    }
}

/// Whether `entry` says `item` introduced the departure, so `item` landing does not fix it.
pub fn introduces(entry: &str, item: &str) -> bool {
    entry.contains(&format!("introduced by {item} for "))
        || entry.contains(&format!("introduced by {item}: "))
}

/// The departures whose fixing item is among `landed` and which are gone from the tree: every path
/// one points at is absent, or the `still: \`needle\` in \`path\`` it carries no longer holds.
pub fn fixed_departures(
    text: &str,
    landed: &[String],
    exists: &dyn Fn(&str) -> bool,
    contains: &dyn Fn(&str, &str) -> bool,
) -> Vec<Amendment> {
    brief::departures(text)
        .into_iter()
        .filter(|d| {
            d.items
                .iter()
                .any(|i| landed.contains(i) && !introduces(&d.entry, i))
        })
        .filter(|d| match needle_of(&d.entry) {
            Some((needle, path)) => !exists(&path) || !contains(&path, &needle),
            None => !d.paths.is_empty() && d.paths.iter().all(|p| !exists(p)),
        })
        .map(|d| Amendment {
            kind: Kind::Departure,
            key: format!("departure:{}", d.items.join(",")),
            subject: d.entry.chars().take(60).collect(),
            why: format!(
                "{} landed and the departure's check finds it gone: {}",
                d.items.join(", "),
                d.entry
            ),
            text: without(text, &d.entry),
            covers: d.paths.clone(),
        })
        .collect()
}

/// The rulings a landing may have made obsolete, or that stand on the same line as another: a
/// ruling that points at a path the landing changed, and each pair that points at one same path.
pub fn rulings_to_judge(text: &str, changed: &[String]) -> Vec<String> {
    let rulings = brief::rulings(text);
    let pointed = |r: &str| -> Vec<String> {
        r.split('`')
            .skip(1)
            .step_by(2)
            .filter(|s| s.contains('/') || s.contains('.'))
            .map(|s| s.trim_start_matches("./").to_string())
            .collect()
    };
    let mut out = Vec::new();
    for (i, r) in rulings.iter().enumerate() {
        let mine = pointed(r);
        if let Some(p) = mine.iter().find(|p| changed.iter().any(|c| under(p, c))) {
            out.push(format!(
                "the landing changed {p}, which this ruling points at: {r}"
            ));
        }
        for other in &rulings[i + 1..] {
            if let Some(p) = pointed(other).into_iter().find(|p| mine.contains(p)) {
                out.push(format!("two rulings point at {p}: {r} | {other}"));
            }
        }
    }
    out
}

/// [`rulings_to_judge`] as amendments with no text to propose: what to judge is the steward's, and
/// the same line is the same amendment however many landings see it.
pub fn ruling_amendments(text: &str, changed: &[String]) -> Vec<Amendment> {
    rulings_to_judge(text, changed)
        .into_iter()
        .map(|why| {
            let hash = why.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
            Amendment {
                kind: Kind::Ruling,
                key: format!("ruling:{hash:016x}"),
                subject: why.chars().take(60).collect(),
                why,
                text: None,
                covers: vec![],
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
