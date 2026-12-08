//! The queue's side of the steward's change pass (`spira_config::change_pass`): no tip the
//! brief selects lands here without a fits at that tip.

use std::path::Path;

use spira_config::change_pass::{self, Passed};

use super::{actor, Ctx, World};

fn forked(w: &World, c: &Ctx, path: &Path, tip: &str) -> Option<String> {
    let base = c.r.landref.as_deref()?;
    Some(
        w.git
            .merge_base(path, base, tip)
            .unwrap_or_else(|| base.to_string()),
    )
}

/// `Ok` when `id` at `tip` may land; `Err` is why it may not. `bypass` names a break-glass
/// landing, which like an express item is never held and is read after it lands.
pub fn admit(
    w: &World,
    c: &Ctx,
    path: &Path,
    id: &str,
    tip: &str,
    bypass: Option<&str>,
) -> Result<Passed, String> {
    let unread = |e: String| {
        format!("{id}: cannot tell whether {tip} owes the steward a verdict: {e} — not landed")
    };
    let from = forked(w, c, path, tip).ok_or_else(|| unread("no landing ref".into()))?;
    let admission = change_pass::admit(
        tip,
        w.git.read_at(path, tip, spira_config::BRIEF_PATH),
        || {
            let stat = w.git.numstat(path, &from, tip)?;
            Ok(stat.into_iter().map(|(p, ..)| p).collect())
        },
        || w.lc.facts(id, &change_pass::KINDS),
    )
    .map_err(unread)?;
    let express = || {
        w.lc.express_ids()
            .is_ok_and(|ids| ids.iter().any(|i| i == id))
    };
    let (passed, record) = change_pass::settle(id, tip, &from, admission, || {
        bypass.or_else(|| express().then_some("express"))
    });
    if let Some((kind, cause)) = record {
        if let Err((rc, e)) = w.lc.fact(id, kind, &actor(w), &cause) {
            w.err(format!(
                "queue: {id}: {kind} was not recorded (rc={rc}): {e}"
            ));
        }
    }
    passed
}

/// Whether the brief selects `tip`, judged or not. A read that fails counts as selected.
pub fn selected(w: &World, c: &Ctx, path: &Path, tip: &str) -> bool {
    let Some(from) = forked(w, c, path, tip) else {
        return false;
    };
    match w.git.read_at(path, tip, spira_config::BRIEF_PATH) {
        Ok(None) => false,
        Ok(Some(brief)) => w.git.numstat(path, &from, tip).map_or(true, |stat| {
            let changed: Vec<String> = stat.into_iter().map(|(p, ..)| p).collect();
            change_pass::select(&brief, &changed).is_some()
        }),
        Err(_) => true,
    }
}
