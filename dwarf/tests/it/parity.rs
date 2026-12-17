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
        // The stream named no tool in a transcript; the line that does is left out of the parity.
        "transcript_all": String::from_utf8(transcript)
            .unwrap()
            .split_inclusive('\n')
            .filter(|l| !l.starts_with("tool: "))
            .collect::<String>(),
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

/// The heartbeat's view of a session whose saga grows by one entry a beat, on a clock that
/// reads what the entry recorded. After the last entry the clock runs on in silence.
struct Arriving {
    saga: PathBuf,
    state: PathBuf,
    entries: Vec<saga::Entry>,
    lease_s: i64,
    seen: std::sync::Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    next: usize,
    clock: i64,
    lapsed: Option<String>,
}

impl Arriving {
    fn write_next(&self, seen: &mut Seen) {
        use std::io::Write;
        let entry = &self.entries[seen.next];
        seen.next += 1;
        seen.clock = seen.clock.max(entry.at / 1000);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.saga)
            .unwrap();
        file.write_all(entry.line().as_bytes()).unwrap();
        file.set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(seen.clock as u64),
        )
        .unwrap();
        if let saga::Body::CallStarted { name, .. } = &entry.body {
            let act = trace::trace_last(&self.saga, MARK);
            assert!(act.starts_with(name.as_str()), "{act}");
        }
    }

    fn written(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.state.join("dwarf").join(path)).ok()
    }
}

impl session::Beat for Arriving {
    fn now(&self) -> i64 {
        self.seen.lock().unwrap().clock
    }
    fn trace_mtime(&self) -> i64 {
        session::mtime(&self.saga)
    }
    fn trace_progress(&self) -> u64 {
        checkpoint::trace_progress(&self.saga)
    }
    fn trace_last(&self, _: usize) -> String {
        trace::trace_last(&self.saga, MARK)
    }
    fn fuse(&self) -> String {
        "0".into()
    }
    /// One command that writes nothing, so that only the saga says whether the session moves.
    fn descendants(&self, _: i32) -> Vec<session::Proc> {
        vec![session::Proc {
            pid: 7,
            start: 7,
            wchar: Some(0),
            argv: "agent-command".into(),
        }]
    }
    fn age_secs(&self, _: &session::Proc, _: i64) -> Option<i64> {
        Some(1)
    }
    /// Called at the end of each beat: judges what the beat did with the entry before it, then
    /// lets the next one arrive.
    fn renew(&self, _: i64) -> bool {
        let mut seen = self.seen.lock().unwrap();
        let n = seen.next;
        let still = self.written("sp-x.still").is_some();
        let lease: i64 = self.written("sp-x.lease").unwrap().parse().unwrap();
        // The first entry is there before the watch starts, so its beat has nothing to judge.
        if n > 1 && n <= self.entries.len() {
            let entry = &self.entries[n - 1];
            let beat_only = matches!(entry.body, saga::Body::StillWorking { moved: false, .. });
            if !beat_only {
                assert!(
                    !still,
                    "entry {n} is a move, and the silence watch saw none"
                );
            }
            if entry.at / 1000 > self.entries[n - 2].at / 1000 {
                assert_eq!(lease, seen.clock + self.lease_s, "entry {n}: lease renewed");
            }
        }
        if n < self.entries.len() {
            self.write_next(&mut seen);
        } else {
            if n == self.entries.len() {
                seen.next += 1;
            } else {
                assert!(still, "a silent session is seen still");
            }
            seen.clock += self.lease_s / 4;
        }
        true
    }
    fn sent_back(&self) -> Option<String> {
        None
    }
    fn disposition(&self, status: &str, note: &str) {
        let mut seen = self.seen.lock().unwrap();
        assert!(
            seen.next > self.entries.len(),
            "lapsed while entries arrived"
        );
        seen.lapsed = Some(format!("{status} {note}"));
    }
    fn log(&self, _: &str) {}
}

#[test_id(tqstn76)]
#[test]
fn a_recorded_session_is_read_entry_by_entry_as_it_arrives() {
    let dir = TempDir::new("dwarf-live");
    let entries = saga_claude::translate_file(&fixtures().join("done.stream")).unwrap();
    let gap = entries
        .windows(2)
        .map(|w| (w[1].at - w[0].at) / 1000)
        .max()
        .unwrap();
    let lease_s = 4 * gap.max(1) + 4;
    let beat = Arriving {
        saga: dir.path().join("live.saga"),
        state: dir.path().to_path_buf(),
        entries,
        lease_s,
        seen: Default::default(),
    };
    beat.write_next(&mut beat.seen.lock().unwrap());
    let stop = session::Stop::default();
    // A group no process can be in: the lapse's signal reaches nothing.
    stop.pgid
        .store(i32::MAX - 1, std::sync::atomic::Ordering::SeqCst);
    let heartbeat = session::Heartbeat {
        bead: "sp-x".into(),
        rune: "builder".into(),
        run: dir.path().to_path_buf(),
        lease_s,
        every: std::time::Duration::from_millis(1),
        wall_min: 1_000_000,
    };
    let ended = heartbeat.run(&beat, &stop, &Default::default());
    assert_eq!(ended, Some(dwarf::decide::HbTick::Lapse));
    let seen = beat.seen.lock().unwrap();
    assert!(seen.lapsed.as_deref().unwrap().starts_with("lapsed "));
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
