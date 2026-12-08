//! The queue's side of the steward's change pass (`spira_config::change_pass`): no tip the
//! brief selects lands here without a fits at that tip.

use std::path::Path;

use spira_config::change_pass::{self, Admission, Facts, Selection};
use spira_config::fact_kind::{self, FactKind};

use super::{actor, Ctx, World};

/// A selected tip with no fits, the commit it forked from and its facts.
struct Held {
    from: String,
    selection: Selection,
    facts: Facts,
}

fn held(w: &World, c: &Ctx, path: &Path, id: &str, tip: &str) -> Result<Option<Held>, String> {
    let Some(base) = c.r.landref.as_deref() else {
        return Err("no landing ref".into());
    };
    let from = w
        .git
        .merge_base(path, base, tip)
        .unwrap_or_else(|| base.to_string());
    let admitted = change_pass::admit(
        tip,
        w.git.read_at(path, tip, spira_config::BRIEF_PATH),
        || Ok(w.git.numstat(path, &from, tip)?.into_iter().map(|(p, ..)| p).collect()),
        || w.lc.facts(id, &change_pass::KINDS),
    )?;
    Ok(match admitted {
        Admission::Held { selection, facts } => Some(Held {
            from,
            selection,
            facts,
        }),
        Admission::Unselected | Admission::Fits => None,
    })
}

/// Records `kind` for `tip` once: the scheduler's steward-change task reads it.
fn record(w: &World, id: &str, held: &Held, kind: FactKind, tip: &str, rest: &str) {
    if change_pass::at(&held.facts, kind, tip).is_some() {
        return;
    }
    let cause = format!("{tip} {} {rest}", held.from);
    if let Err((rc, e)) = w.lc.fact(id, kind, &actor(w), cause.trim_end()) {
        w.err(format!(
            "queue: {id}: {kind} was not recorded (rc={rc}): {e}"
        ));
    }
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
) -> Result<(), String> {
    let held = held(w, c, path, id, tip).map_err(|e| {
        format!("{id}: cannot tell whether {tip} owes the steward a verdict: {e} — not landed")
    })?;
    let Some(held) = held else {
        return Ok(());
    };
    let express = || {
        w.lc.express_ids()
            .is_ok_and(|ids| ids.iter().any(|i| i == id))
    };
    match bypass.or_else(|| express().then_some("express")) {
        Some(why) => {
            record(w, id, &held, fact_kind::STEWARD_SKIPPED, tip, why);
            Ok(())
        }
        None => {
            record(w, id, &held, fact_kind::STEWARD_WANTED, tip, "");
            Err(change_pass::held_line(id, tip, &held.selection))
        }
    }
}

/// Whether the brief selects `tip`, judged or not. A read that fails counts as selected.
pub fn selected(w: &World, c: &Ctx, path: &Path, tip: &str) -> bool {
    let Some(base) = c.r.landref.as_deref() else {
        return false;
    };
    let from = w
        .git
        .merge_base(path, base, tip)
        .unwrap_or_else(|| base.to_string());
    match w.git.read_at(path, tip, spira_config::BRIEF_PATH) {
        Ok(None) => false,
        Ok(Some(brief)) => w.git.numstat(path, &from, tip).map_or(true, |stat| {
            let changed: Vec<String> = stat.into_iter().map(|(p, ..)| p).collect();
            change_pass::select(&brief, &changed).is_some()
        }),
        Err(_) => true,
    }
}
