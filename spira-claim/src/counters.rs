//! lib.sh family L — attempt-counter writes and the small bd accessors they share
//! (wave 4.18, wave4-decomposition.md row 18, sp-sn1re). `attempts`/`requeues` need no
//! new code here: DESIGN.md §3's `events::fold` already answers them (sp-j1q6o), and
//! `main.rs`'s `attempts`/`requeues` verbs are what `lib.sh`'s `attempts_of`/`requeues_of`
//! now shim onto. This module is everything else family L still needed written down:
//! the one generic INSERT every `bump_*` lib.sh wrapper shims onto
//! (`_bump_write_event_try`), the raw per-event-type COUNT doctor's health probe and
//! `requeues_of`'s own predecessor used (`_counter_events_query`), `write_lapse_record`,
//! `bead_metadata`, `thrash_streak_bump` and `counter_label`.
//!
//! `poison_asked_clear` is NOT here: it is retired from lib.sh outright. Its one real
//! caller (groomer's work-fault triage, `groomer/src/cmds.rs::triage_poison`) now calls
//! `spira-claim ask-clear` directly — the same `World::clear_ask_history` step
//! `unpoison::one` already performs as step 2 of its own write (unpoison.rs), exposed
//! standalone because triage-poison wants exactly that write and none of unpoison's
//! threshold/label/lifecycle/note machinery around it.

use serde_json::Value;
use spira_config::fact_kind::{self, FactKind};
use spira_pub::report::Reporter;

use crate::store::Store;
use crate::unpoison::bounded_cause;

// =========================================================================================
// write-event: lib.sh's `_bump_write_event_try`, the one write every `bump_requeue`/
// `bump_lapsed`/`bump_poison_cleared` shim reaches through. The fact lands in the lifecycle
// event log (`spira-lc fact add`), never in bd's events table.
// =========================================================================================

/// The `spira-lc` argv that appends one fact. Actor and cause are bounded the way the bd
/// INSERT bounded them, so a hostile cause cannot reshape the argv or the stored record.
pub fn fact_args(actor: &str, id: &str, etype: FactKind, cause: &str) -> Vec<String> {
    [
        "fact",
        "add",
        id,
        "--kind",
        etype.as_str(),
        "--actor",
        &bounded_cause(actor),
        "--cause",
        &bounded_cause(cause),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// One fact. Callers (the lib.sh shims) enforce `_bump_write_event_try`'s own no-op early
/// return on an empty `id`/`etype` before ever reaching this — this function always writes.
pub fn write_event(
    store: &Store,
    actor: &str,
    id: &str,
    etype: FactKind,
    cause: &str,
) -> Result<(), String> {
    let args = fact_args(actor, id, etype, cause);
    store.lc_run(&args).map(|_| ())
}

// =========================================================================================
// count-events: a raw count of one fact kind for one bead — no exemption, no floor. Doctor's
// events-substrate probe writes a reserved `__doctor_probe__` fact and reads this count
// straight back.
// =========================================================================================

pub fn count_events(store: &Store, id: &str, etype: &str) -> Result<u64, String> {
    let args = [
        "fact".to_string(),
        "list".to_string(),
        "--ids".into(),
        id.to_string(),
        "--kinds".into(),
        etype.to_string(),
    ];
    let out = store.lc_run(&args)?;
    Ok(crate::events::parse_rows(&out)?.len() as u64)
}

// =========================================================================================
// write_lapse_record
// =========================================================================================

/// The exact record format `watchtower` parses — lib.sh's own comment: "written in the
/// same format dwarf.sh uses".
pub fn lapse_record_content(bead: &str, quiet: &str, last: &str, tip: &str) -> String {
    format!("bead: {bead}\nquiet: {quiet}s\nlast: {last}\nbranch: spira/{bead}\ntip: {tip}\n")
}

/// `date -u +%Y%m%dT%H%M%SZ`, shelled out rather than hand-rolled: this fires once per
/// lapse, never on a hot path, and must match the format `watchtower`'s reader already
/// expects from the real writer (`watchtower::lapsed::tests` reads one back).
fn utc_stamp() -> String {
    spira_config::bounded::bounded("date")
        .args(["-u", "+%Y%m%dT%H%M%SZ"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// `$run_dir/lapsed/<bead>-<ts>`, best-effort: a `run_dir` that cannot be created, or a
/// write that fails, is silent — bash's own `mkdir -p ... || return 0`. A record written is also
/// said on the bead's [`spira_pub::topics::LAPSES`] topic.
pub fn write_lapse_record(
    to: &Reporter,
    run_dir: &std::path::Path,
    bead: &str,
    quiet: &str,
    last: &str,
    tip: &str,
) {
    let dir = run_dir.join("lapsed");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let ts = utc_stamp();
    let written = std::fs::write(
        dir.join(format!("{bead}-{ts}")),
        lapse_record_content(bead, quiet, last, tip),
    );
    if written.is_ok() {
        let value = serde_json::json!({"quiet": quiet, "last": last, "tip": tip, "at": ts});
        to.say(&spira_pub::topics::lapsed(bead), Some(&value));
    }
}

// =========================================================================================
// bead_metadata / thrash_streak_bump
// =========================================================================================

/// `bd show <id> --long --json`'s metadata object — `--long` is required, `bd show
/// --json` omits metadata by default (sp-4rzlw). `bd` sometimes prints a warning line
/// before the JSON payload, same as every other `bd show`/`bd list` caller in this
/// crate, so this starts at the first `[` or `{`.
fn parse_metadata(text: &str) -> serde_json::Map<String, Value> {
    let empty = serde_json::Map::new();
    let Some(start) = text.find(['[', '{']) else {
        return empty;
    };
    let Ok(v) = serde_json::from_str::<Value>(text[start..].trim()) else {
        return empty;
    };
    let first = match v {
        Value::Array(a) => a.into_iter().next(),
        other => Some(other),
    };
    match first.and_then(|b| b.get("metadata").cloned()) {
        Some(Value::Object(m)) => m,
        _ => empty,
    }
}

/// The value `bd update --set-metadata` wrote, or empty when unset or unreadable —
/// bash's own fail-open (a parse error there printed "" too).
pub fn bead_metadata(store: &Store, id: &str, key: &str) -> String {
    if id.is_empty() || key.is_empty() {
        return String::new();
    }
    // The content read goes through the lifecycle service's `content` verb, never a bdq child.
    let Ok(text) = store.lc_run(&["content", "show", id, "--long", "--json"]) else {
        return String::new();
    };
    parse_metadata(&text)
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

/// The streak AFTER this bump: the same tip as last time increments it; any other tip
/// (including the first thrash ever, an empty tip, or `"?"`, or one that moved) resets
/// it to 1.
pub fn next_streak(prev_tip: &str, prev_streak: u32, tip: &str) -> u32 {
    if !tip.is_empty() && tip != "?" && tip == prev_tip {
        prev_streak.saturating_add(1)
    } else {
        1
    }
}

/// What a no-progress or thrash end is counted against: the item's own tip, or one fixed
/// identity when the branch has no commit beyond `base` (its tip is then only the main tip it
/// was cut from, which moves between claims without changing the item's input).
pub fn work_identity(tip: &str, base: &str) -> String {
    let known = |t: &str| !t.is_empty() && t != "?";
    if known(tip) && known(base) && tip == base {
        NO_OWN_COMMITS.to_string()
    } else {
        tip.to_string()
    }
}

pub const NO_OWN_COMMITS: &str = "no-own-commits";

/// bash's `tr '\n\r' '  ' | cut -c1-300` — folded into one pass.
pub fn truncate_note(note: &str) -> String {
    note.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(300)
        .collect()
}

/// The streak AFTER this bump. Each bump appends a `no-progress` fact whose cause is the
/// tip; the streak is the number of such facts at this tip, so it survives a metadata
/// read that comes back empty. `thrash_tip`/`thrash_streak`/`thrash_last` are still
/// written for the brief; when the fact log cannot be written or read the metadata
/// arithmetic decides, as before.
pub fn thrash_streak_bump(store: &Store, id: &str, tip: &str, base: &str, note: &str) -> u32 {
    let identity = work_identity(tip, base);
    let tip = identity.as_str();
    let prev_tip = bead_metadata(store, id, "thrash_tip");
    let prev_streak: u32 = bead_metadata(store, id, "thrash_streak")
        .trim()
        .parse()
        .unwrap_or(0);
    let mut streak = next_streak(&prev_tip, prev_streak, tip);
    if !tip.is_empty() && tip != "?" {
        let counted = write_event(store, "harness", id, fact_kind::NO_PROGRESS, tip)
            .and_then(|()| count_events_at(store, id, fact_kind::NO_PROGRESS.as_str(), tip));
        if let Ok(n) = counted {
            streak = n.max(1);
        }
    }
    let note = truncate_note(note);
    let tip_arg = format!("thrash_tip={tip}");
    let streak_arg = format!("thrash_streak={streak}");
    let last_arg = format!("thrash_last={note}");
    let args = [
        "content",
        "update",
        id,
        "--set-metadata",
        &tip_arg,
        "--set-metadata",
        &streak_arg,
        "--set-metadata",
        &last_arg,
    ];
    let _ = store.lc_full(&args);
    streak
}

fn count_events_at(store: &Store, id: &str, etype: &str, cause: &str) -> Result<u32, String> {
    let args = [
        "fact".to_string(),
        "list".to_string(),
        "--ids".into(),
        id.to_string(),
        "--kinds".into(),
        etype.to_string(),
    ];
    let out = store.lc_run(&args)?;
    let rows = crate::events::parse_rows(&out)?;
    Ok(rows
        .iter()
        .filter(|r| r.new_value.as_deref() == Some(bounded_cause(cause).as_str()))
        .count() as u32)
}

// =========================================================================================
// counter_label — read-only, for whatever historical sp-attempt-N/sp-reclaim-N/
// sp-requeue-N label a bead still carries. `bump_counter` stopped writing these at
// sp-lzt; nothing production writes any more, but capacity.sh still renders one if found.
// =========================================================================================

/// `grep -xE "<prefix>-<n>(-.*)?"`'s first match, in label order.
pub fn counter_label(labels: &[String], prefix: &str, n: &str) -> Option<String> {
    let exact = format!("{prefix}-{n}");
    let with_suffix = format!("{exact}-");
    labels
        .iter()
        .find(|l| l.as_str() == exact || l.starts_with(&with_suffix))
        .cloned()
}

/// The bead's plan-row labels, for [`counter_label`].
pub fn bead_labels(store: &Store, id: &str) -> Result<Vec<String>, String> {
    let text = store.plan(&["items", "--ids", id])?;
    Ok(crate::unpoison::parse_bead(&text)?
        .map(|b| b.labels)
        .unwrap_or_default())
}

#[cfg(test)]
#[path = "counters_tests.rs"]
mod tests;
