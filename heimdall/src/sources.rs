//! What tells the program something it reads has changed: the kernel on the run directory, and
//! the store's own watch feed. Each runs on a thread of its own and sends a [`Cause`].

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use file_watch::{Inotify, WatchDescriptor, WatchMask};
use spira_store::lc_call::LcClient;

use crate::serve::Cause;

const STAMPS: [&str; 2] = ["world.halted", "world.draining"];
const DWARF_DIR: &str = "dwarf";
const STILL: &str = ".still";
/// The longest the store holds one watch before answering with its progress.
const HOLD_MS: u64 = 25_000;
/// The prefixes the store watch covers: the gate section and heimdall's own conditions move the
/// readings; the runtime's journal moves the scheduler's status.
const READS: [&str; 2] = ["telemetry/sections/Gate/", "conditions/heimdall/"];
const JOURNAL: [&str; 2] = ["runtime/state/", "runtime/schedule/"];

/// Watches the run directory for the stamps and its `dwarf` directory for still files.
pub fn watch_files(run_dir: &Path, tx: Sender<Cause>) -> Result<(), String> {
    let mut inotify = Inotify::init().map_err(|e| format!("inotify: {e}"))?;
    let dir_mask =
        WatchMask::CREATE | WatchMask::DELETE | WatchMask::MOVED_TO | WatchMask::MOVED_FROM;
    let still_mask = WatchMask::CLOSE_WRITE | dir_mask;
    let run_wd = inotify
        .watches()
        .add(run_dir, dir_mask)
        .map_err(|e| format!("cannot watch {}: {e}", run_dir.display()))?;
    let dwarf: PathBuf = run_dir.join(DWARF_DIR);
    let mut dwarf_wd = watch_if_there(&mut inotify, &dwarf, still_mask);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let Ok(events) = inotify.read_events_blocking(&mut buf) else {
                let _ = tx.send(Cause::Lost);
                return;
            };
            let mut moved = false;
            let mut appeared = false;
            for ev in events {
                let name = ev.name.and_then(|n| n.to_str()).unwrap_or_default();
                if ev.wd == run_wd {
                    appeared |= name == DWARF_DIR;
                    moved |= STAMPS.contains(&name);
                } else {
                    moved |= name.ends_with(STILL);
                }
            }
            if appeared && dwarf_wd.is_none() {
                dwarf_wd = watch_if_there(&mut inotify, &dwarf, still_mask);
                moved = true;
            }
            if moved && tx.send(Cause::Files).is_err() {
                return;
            }
        }
    });
    Ok(())
}

/// A directory not made yet is no failure; any other is said.
fn watch_if_there(inotify: &mut Inotify, dir: &Path, mask: WatchMask) -> Option<WatchDescriptor> {
    match inotify.watches().add(dir, mask) {
        Ok(wd) => Some(wd),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                let why = file_watch::explain(&e);
                eprintln!("heimdall: cannot watch {}: {why}", dir.display());
            }
            None
        }
    }
}

/// Which cause a changed key is: the runtime's journal for the scheduler, anything else the store.
fn cause_of(key: &str) -> Cause {
    if JOURNAL.iter().any(|p| key.starts_with(p)) {
        Cause::Sched
    } else {
        Cause::Store
    }
}

/// What one answer of the watch verb says: the revision to ask from next and the causes heard.
pub fn heard(answer: &str, from: u64) -> (u64, Vec<Cause>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(answer) else {
        return (from, Vec::new());
    };
    if let Some(head) = v["future_rev"]["head"].as_u64() {
        return (head, vec![Cause::Store]);
    }
    if let Some(list_rev) = v["list_rev"].as_u64() {
        return (list_rev, vec![Cause::Store, Cause::Sched]);
    }
    if let Some(rev) = v["progress_rev"].as_u64() {
        return (rev, Vec::new());
    }
    let mut causes: Vec<Cause> = v["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["key"].as_str().map(cause_of))
        .collect();
    causes.sort();
    causes.dedup();
    (v["through"].as_u64().unwrap_or(from), causes)
}

/// Holds the store's watch over the prefixes the program reads. A store that does not answer is
/// asked again after `backoff`, and what changed meanwhile is read in full by the look that the
/// first answer of a new watch asks for.
pub fn watch_store(lc: LcClient, backoff: Duration, tx: Sender<Cause>) {
    std::thread::spawn(move || {
        let mut from = u64::MAX;
        loop {
            let mut argv: Vec<String> = vec!["watch".into()];
            argv.extend(READS.iter().chain(&JOURNAL).map(|p| p.to_string()));
            argv.extend([
                "--from-rev".into(),
                from.to_string(),
                "--wait-ms".into(),
                HOLD_MS.to_string(),
            ]);
            match lc.answer(&argv) {
                Ok(text) => {
                    let (next, causes) = heard(&text, from);
                    from = next;
                    for c in causes {
                        if tx.send(c).is_err() {
                            return;
                        }
                    }
                }
                Err(_) => {
                    from = u64::MAX;
                    std::thread::sleep(backoff); // clock-safe: the wait before asking a store that did not answer again
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tx3k8dp)]
    #[test]
    fn a_future_revision_names_the_head_to_watch_from_and_asks_for_one_look_of_what_it_missed() {
        let (from, causes) = heard(r#"{"future_rev":{"rev":1,"head":42}}"#, u64::MAX);
        assert_eq!((from, causes), (42, vec![Cause::Store]));
    }

    #[test_id(tm9r2gc)]
    #[test]
    fn a_gate_event_is_a_store_cause_and_a_journal_event_a_scheduler_cause() {
        let (from, causes) = heard(
            r#"{"events":[{"key":"runtime/state/t/k"},{"key":"telemetry/sections/Gate/gate"},{"key":"runtime/schedule/x"}],"through":9}"#,
            5,
        );
        assert_eq!(from, 9);
        assert_eq!(causes, vec![Cause::Store, Cause::Sched]);
    }

    #[test_id(tn7w5ha)]
    #[test]
    fn a_progress_answer_moves_the_revision_and_hears_nothing() {
        assert_eq!(heard(r#"{"progress_rev":11}"#, 5), (11, vec![]));
    }

    #[test_id(tj4v1se)]
    #[test]
    fn a_compacted_revision_is_heard_as_every_cause_since_nothing_says_what_moved() {
        let (from, causes) = heard(r#"{"too_old":{"compacted":1},"items":[],"list_rev":30}"#, 5);
        assert_eq!((from, causes), (30, vec![Cause::Store, Cause::Sched]));
    }
}
