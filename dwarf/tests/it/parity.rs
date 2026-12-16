//! Every dwarf reader, over the recorded Claude Code sessions: the saga the adapter writes from
//! each gives the answer the same reader gave on the tool's own output.

use std::path::{Path, PathBuf};

use dwarf::trace::{self, Reach};
use dwarf::{capacity, checkpoint, decide, ledger};
use serde_json::{json, Value};
use testkit::TempDir;

const MARK: &str = "=== spira attempt";

pub const RECORDED: [&str; 6] = [
    "done",
    "fence-refused",
    "stopped",
    "silent",
    "unfinished",
    "account-refused",
];

pub fn fixtures() -> PathBuf {
    testkit::manifest_dir().join("../saga-claude/tests/fixtures/claude")
}

/// The saga the adapter writes from the recorded session `name`, in `dir`.
fn translated(dir: &Path, name: &str) -> PathBuf {
    let entries = saga_claude::translate_file(&fixtures().join(format!("{name}.stream"))).unwrap();
    let saga = dir.join(format!("{name}.saga"));
    let text: String = entries.iter().map(saga::Entry::line).collect();
    std::fs::write(&saga, text).unwrap();
    saga
}

fn answers(saga: &Path) -> Value {
    use std::os::unix::fs::MetadataExt;
    let written = std::fs::metadata(saga).unwrap().mtime();
    let session = ledger::session(Some(saga), MARK).unwrap();
    let session = session.as_deref();
    let mut transcript = Vec::new();
    trace::transcript(saga, MARK, Reach::All, &mut transcript).unwrap();
    json!({
        "last": trace::trace_last(saga, MARK),
        "stats": trace::trace_stats(saga, MARK, written),
        "tail": trace::trace_tail(saga, MARK, 20),
        "transcript_all": String::from_utf8(transcript).unwrap(),
        "wiki_writes": trace::wiki_write_paths(saga, Path::new("/work"), MARK).unwrap(),
        "at_boundary": checkpoint::at_boundary(&checkpoint::trace_tail(saga)),
        "session_fields": ledger::session_result_fields(Some(saga), MARK).unwrap().render(),
        "outcome": decide::session_outcome(session),
        "yield_headless": session.is_some_and(decide::session_yield_headless),
        "last_text": decide::last_assistant_text(session),
        "capacity_reset_at": capacity::reset_at(saga, MARK).unwrap(),
    })
}

#[test_id(tbgppjb)]
#[test]
fn every_dwarf_reader_answers_of_a_saga_what_it_answered_of_the_stream() {
    let dir = TempDir::new("dwarf-parity");
    let mut differ = Vec::new();
    for name in RECORDED {
        let expected = std::fs::read(fixtures().join(format!("{name}.expected.json"))).unwrap();
        let mut expected: Value = serde_json::from_slice(&expected).unwrap();
        // The stream's reader of the last act looked only at its final 100 000 bytes, which in
        // this cut-off session are all partial deltas; the saga holds no such bulk.
        if name == "unfinished" {
            assert_eq!(expected["last"], "");
            expected["last"] = "Bash echo begin".into();
        }
        let got = answers(&translated(dir.path(), name));
        for (reader, want) in expected.as_object().unwrap() {
            if &got[reader] != want {
                differ.push(format!(
                    "{name} {reader}:\n  want {want}\n  got  {}",
                    got[reader]
                ));
            }
        }
        assert_eq!(
            got.as_object().unwrap().len(),
            expected.as_object().unwrap().len(),
            "{name}"
        );
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}
