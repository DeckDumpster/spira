//! What a Skuld request's review still holds is released once nothing of the request is left to
//! apply or file. Every step that can settle a request ends here.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// What releasing reads and writes.
pub trait Releasing {
    /// The live lifecycle rows, as `list --live` prints them.
    fn live(&self) -> Result<String, String>;
    /// The requests carrying on from `request`, oldest first.
    fn successors(&self, request: &str) -> Result<Vec<String>, String>;
    fn noted(&self, id: &str, text: &str) -> Result<bool, String>;
    fn note(&self, id: &str, text: &str) -> Result<(), String>;
    /// Re-reasons the manual hold `id` stands under.
    fn rehold(&self, id: &str, why: String) -> Result<(), String>;
    fn unhold(&self, id: &str) -> Result<(), String>;
}

fn declined_whole(request: &str) -> String {
    format!("The Skuld review {request} was declined whole: this item stands as filed.")
}

fn declined_one(request: &str) -> String {
    format!("This item's review in the Skuld request {request} was declined: it stands as filed.")
}

/// The items the request applied a review or an amendment to, or filed a draft as.
fn applied(session: &crate::Session, metadata: &Map<String, Value>) -> BTreeSet<String> {
    let filed = metadata
        .iter()
        .filter(|(k, _)| k.starts_with("skuld_filed."))
        .filter_map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let amended = crate::amend_notes(session)
        .into_iter()
        .filter(|a| crate::declined_reason(metadata, &a.title).is_none())
        .map(|a| a.survivor);
    filed.chain(amended).collect()
}

/// Releases each item whose review hold names `request`, unless a title of it is outstanding; the
/// ids unheld. While a redraft carrying on from it is live the hold moves to the newest instead.
/// An error names the item it met; repeating finishes, writing no second note. `read` gives the
/// request's notes and metadata, and is asked only where a hold names it.
pub fn release_settled(
    request: &str,
    w: &(impl Releasing + ?Sized),
    read: impl FnOnce() -> Result<(crate::Session, Map<String, Value>), String>,
) -> Result<Vec<String>, String> {
    let listed = w.live()?;
    let held: Vec<String> = crate::hold_review::manual_raises(&listed)
        .into_iter()
        .filter(|(_, why)| crate::source_check::held_for(why) == Some(request))
        .map(|(id, _)| id)
        .collect();
    if held.is_empty() {
        return Ok(Vec::new());
    }
    let (session, metadata) = read()?;
    if crate::source_check::outstanding(&session, &metadata) {
        return Ok(Vec::new());
    }
    let successors = w.successors(request)?;
    let live: Vec<Value> = serde_json::from_str(listed.trim()).map_err(|e| e.to_string())?;
    let redraft = successors.iter().rev().find(|id| {
        live.iter()
            .any(|r| r["bead_id"].as_str() == Some(id.as_str()))
    });
    let applied = applied(&session, &metadata);
    let mut released = Vec::new();
    for id in held {
        let failed = |e: String| format!("{id}: {e}");
        if let Some(next) = redraft {
            w.rehold(&id, crate::source_check::hold_why(next))
                .map_err(failed)?;
            continue;
        }
        if !applied.contains(&id) {
            // Noted before the unhold, so a run cut between them is finished by a repeat.
            let (whole, one) = (declined_whole(request), declined_one(request));
            if !w.noted(&id, &whole).map_err(failed)? && !w.noted(&id, &one).map_err(failed)? {
                let note = if applied.is_empty() { whole } else { one };
                w.note(&id, &note).map_err(failed)?;
            }
        }
        w.unhold(&id).map_err(failed)?;
        released.push(id);
    }
    Ok(released)
}
