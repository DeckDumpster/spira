//! Every dwarf reader, over the recorded Claude Code sessions: the saga the adapter writes from
//! each gives the answer the same reader gave on the tool's own output.

use std::path::{Path, PathBuf};

use dwarf::trace::{self, Reach};
use dwarf::{capacity, checkpoint, decide, ledger, session};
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

/// The wiki directory the recorded sessions wrote under.
fn wiki_dir() -> PathBuf {
    let text = std::fs::read_to_string(fixtures().join("wiki-dir")).unwrap();
    PathBuf::from(text.trim())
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
        "wiki_writes": trace::wiki_write_paths(saga, &wiki_dir(), MARK).unwrap(),
        "at_boundary": checkpoint::at_boundary(saga).unwrap(),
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

#[test_id(tdres2l)]
#[test]
fn a_saga_of_another_version_or_with_a_broken_line_is_refused_by_name_by_every_dwarf_reader() {
    let dir = TempDir::new("dwarf-refused");
    let good = std::fs::read_to_string(translated(dir.path(), "done")).unwrap();
    let cases = [
        (
            "version",
            good.replacen("\"version\":1", "\"version\":9", 1),
            1,
        ),
        (
            "broken",
            format!("{good}{{\"entry\":\n"),
            good.lines().count() + 1,
        ),
    ];
    for (case, text, line) in cases {
        let saga = dir.path().join(format!("{case}.saga"));
        std::fs::write(&saga, text).unwrap();
        let named = format!("{}:{line}", saga.display());
        let mut said = vec![
            ledger::session(Some(&saga), MARK).unwrap_err().to_string(),
            ledger::session_result_fields(Some(&saga), MARK)
                .unwrap_err()
                .to_string(),
            capacity::reset_at(&saga, MARK).unwrap_err().to_string(),
            trace::wiki_write_paths(&saga, &wiki_dir(), MARK)
                .unwrap_err()
                .to_string(),
            trace::transcript(&saga, MARK, Reach::All, &mut Vec::new())
                .unwrap_err()
                .to_string(),
            trace::trace_tail(&saga, MARK, 20),
        ];
        said.push(
            trace::transcript(&saga, MARK, Reach::Last(20), &mut Vec::new())
                .unwrap_err()
                .to_string(),
        );
        for refusal in said {
            assert!(refusal.contains(&named), "{case}: {refusal}");
        }
        assert_eq!(
            trace::trace_stats(&saga, MARK, 0),
            trace::unreadable_stats()
        );
        assert!(trace::trace_last(&saga, MARK).starts_with("refused saga"));
        assert!(checkpoint::at_boundary(&saga)
            .unwrap_err()
            .to_string()
            .contains(&named));
    }
}

/// The session arrives one entry at a time, at the times it recorded: the silence watch sees each
/// write, the heartbeat each move, and the cockpit's fold each thing done.
#[test_id(tqstn76)]
#[test]
fn a_recorded_session_is_read_entry_by_entry_as_it_arrives() {
    use std::io::Write;
    let dir = TempDir::new("dwarf-live");
    let entries = saga_claude::translate_file(&fixtures().join("done.stream")).unwrap();
    let saga = dir.path().join("live.saga");
    let mut file = std::fs::File::create(&saga).unwrap();
    let mut fold = trace::Scan::new(&saga, 0, 20);
    let (mut progress, mut calls) = (0, 0);
    // The recording's clock starts where its lines first carry a time of their own.
    let start = 1_700_000_000;
    for (n, entry) in entries.iter().enumerate() {
        let at = start + n as u64;
        let line = entry.line();
        file.write_all(line.as_bytes()).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at))
            .unwrap();
        fold.feed_bytes(line.as_bytes(), MARK);

        assert_eq!(session::mtime(&saga), at as i64, "entry {n}: silence watch");
        let moved = checkpoint::trace_progress(&saga);
        let still = matches!(entry.body, saga::Body::StillWorking { moved: false, .. });
        assert_eq!(moved > progress, !still, "entry {n}: heartbeat");
        progress = moved;
        if let saga::Body::CallStarted { name, .. } = &entry.body {
            calls += 1;
            let act = trace::trace_last(&saga, MARK);
            assert!(act.starts_with(name.as_str()), "entry {n}: {act}");
            assert!(
                fold.render_tail()
                    .lines()
                    .last()
                    .unwrap()
                    .contains(name.as_str()),
                "entry {n}: {}",
                fold.render_tail()
            );
            assert!(!checkpoint::at_boundary(&saga).unwrap());
        }
        assert!(fold
            .render_stats(at as i64, at as i64)
            .starts_with("QUIET=0\n"));
    }
    assert_eq!(calls, 4);
}

/// Sessions of two other tools, written from their recordings: every reader takes them.
#[test_id(tsjrypv)]
#[test]
fn every_dwarf_reader_takes_the_sagas_of_other_tools_and_judges_nothing_untold() {
    let dir = TempDir::new("dwarf-acp");
    let cases = [
        ("agy-refused-then-told-why", "unlanded"),
        ("agy-never-answered", "killed"),
        ("codex-refused-then-told-why", "unlanded"),
    ];
    for (name, outcome) in cases {
        let from = testkit::manifest_dir().join(format!("../saga/tests/fixtures/acp/{name}.saga"));
        let saga = dir.path().join(format!("{name}.saga"));
        std::fs::copy(from, &saga).unwrap();
        let got = answers(&saga);
        assert_eq!(got["outcome"], outcome, "{name}");
        assert_eq!(got["capacity_reset_at"], Value::Null, "{name}");
        assert_eq!(got["yield_headless"], false, "{name}");
        assert_eq!(got["at_boundary"], outcome != "killed", "{name}");
        let tail = got["tail"].as_str().unwrap();
        assert!(
            tail.contains("$ run_command") || tail.contains("$ exec_command"),
            "{name}: {tail}"
        );
        let fields = got["session_fields"].as_str().unwrap();
        assert!(
            fields.contains("turns=?") && fields.contains("cost_usd=?"),
            "{name}: {fields}"
        );
        let stats = got["stats"].as_str().unwrap();
        assert!(
            stats.contains("MODEL=") && !stats.contains("=?"),
            "{name}: {stats}"
        );
    }
}
