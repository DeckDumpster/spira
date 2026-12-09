//! What an acceptance test of a task shares: the checks on a rig and its journal.

use runtime::event::*;
use runtime::journal::Journal;
use runtime::taskrig::TaskRig;
use serde::de::DeserializeOwned;
use serde::Serialize;

/// Panics with the quarantine message when a handler on `stream` panicked or was refused. A
/// poisoned stream stops handling, so without this check a stub that panics on its first
/// answer would pass every silence and determinism check by doing nothing.
pub fn assert_unpoisoned(rig: &TaskRig, stream: &str) {
    if let Some(p) = rig
        .journal
        .poisoned(&StreamKey(stream.into()))
        .expect("read poison")
    {
        panic!("{stream} was quarantined by {}: {}", p.handler, p.message);
    }
}

/// T3's read-back: the carry last recorded under `state` is the carry the next observe probe was
/// handed. Panics when nothing was recorded, so a task that never records fails it.
pub fn assert_read_equals_record<C: DeserializeOwned + PartialEq + std::fmt::Debug>(
    rig: &TaskRig,
    state: &str,
    observe: &str,
) {
    let recorded = rig
        .journaled()
        .into_iter()
        .rev()
        .find(|e| e.kind.tag == state)
        .unwrap_or_else(|| panic!("nothing was recorded under {state}"));
    let recorded: C = serde_json::from_str(&recorded.kind.body)
        .unwrap_or_else(|e| panic!("{state} does not read back: {e}"));
    let read = rig
        .requested()
        .iter()
        .rev()
        .find(|q| q.name == observe)
        .unwrap_or_else(|| panic!("{observe} was never asked"));
    let read: C = serde_json::from_str(&read.input)
        .unwrap_or_else(|e| panic!("{observe} input does not read back: {e}"));
    assert_eq!(read, recorded, "the carry read is not the carry recorded");
}

/// The rows `task` holds after `rig` ran: keyed, and none under the whole-carry key.
pub fn assert_kept_as_rows(rig: &TaskRig, task: &str) -> Vec<String> {
    let rows: Vec<String> = rig
        .journal
        .state()
        .into_iter()
        .filter(|((t, _), v)| t == task && !v.is_empty())
        .map(|((_, k), _)| k)
        .collect();
    assert!(!rows.is_empty(), "{task} kept no rows");
    assert!(
        !rows.iter().any(|k| k == runtime::journal::CARRY_KEY),
        "{task} kept its whole carry under one key: {rows:?}"
    );
    rows
}

/// A boot repeats no side effect and misses nothing: the first tick after a restart on the same
/// store asks for exactly what the same tick asks of a process that never stopped. `make` builds a
/// rig and drives it to a carry worth keeping, the same way each time.
pub fn assert_boot_matches_an_unstopped_run(
    make: impl Fn() -> TaskRig,
    registration: impl Fn() -> runtime::event::Registration,
    stream: &str,
    tick: EventKind,
) {
    assert_boot_matches_but_for(&[], make, registration, stream, tick)
}

/// [`assert_boot_matches_an_unstopped_run`] for a carry with fields kept in memory only: each of
/// `memory_only` is left out of an input before the two runs are compared.
pub fn assert_boot_matches_but_for(
    memory_only: &[&str],
    make: impl Fn() -> TaskRig,
    registration: impl Fn() -> runtime::event::Registration,
    stream: &str,
    tick: EventKind,
) {
    let stored = |input: &str| match serde_json::from_str::<serde_json::Value>(input) {
        Ok(serde_json::Value::Object(mut o)) => {
            memory_only.iter().for_each(|f| {
                o.remove(*f);
            });
            serde_json::Value::Object(o).to_string()
        }
        _ => input.to_string(),
    };
    let after = |restart: bool| {
        let mut r = make();
        if restart {
            r.reopen(registration()).expect("restart");
        }
        let mark = r.requested().len();
        r.tick(stream, tick.clone()).expect("first tick");
        let mut asked = r.requested()[mark..]
            .iter()
            .map(|q| (q.name.clone(), stored(&q.input)))
            .collect::<Vec<_>>();
        asked.sort();
        asked
    };
    let (rebooted, unstopped) = (after(true), after(false));
    assert!(
        !unstopped.is_empty(),
        "the control tick asked for nothing: the scenario proves nothing"
    );
    assert_eq!(
        rebooted, unstopped,
        "the first tick after a restart is not the tick of a process that never stopped"
    );
}

/// An observe double answering each of `worlds` in turn for `every` answers, round and round:
/// a world that changes on a fixed beat, the same on every run.
pub fn cycling<S: Serialize + Send + Sync + 'static>(
    worlds: Vec<S>,
    every: usize,
) -> impl Fn(&str) -> Result<String, String> + Send + Sync + 'static {
    let answered = std::sync::atomic::AtomicUsize::new(0);
    move |_| {
        let n = answered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        serde_json::to_string(&worlds[(n / every.max(1)) % worlds.len()]).map_err(|e| e.to_string())
    }
}
