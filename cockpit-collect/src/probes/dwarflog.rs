//! Each live dwarf's saga, folded once: a pass reads only what was appended since the last.

use super::follow::FileState;
use dwarf::trace::Scan;
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

struct Followed {
    file: FileState,
    /// The length last looked at; past `file.offset` while a line is half written.
    seen: u64,
    /// Of the current attempt only.
    fold: Scan,
}

#[derive(Default)]
pub struct DwarfLogs {
    logs: HashMap<PathBuf, Followed>,
    /// Bytes read from logs over this value's life; what a test counts.
    bytes_read: u64,
}

impl DwarfLogs {
    /// The fold of `path`'s current attempt as it stands now, and the file's mtime; `None` when
    /// the log cannot be read.
    pub fn read(&mut self, path: &Path, mark: &str, tail_len: usize) -> Option<(&Scan, i64)> {
        let Ok(meta) = std::fs::metadata(path) else {
            self.logs.remove(path);
            return None;
        };
        match self.logs.get_mut(path).filter(|l| !l.file.restarts(&meta)) {
            Some(log) => {
                if meta.len() != log.seen {
                    let fold = &mut log.fold;
                    let mut at = log.file.offset;
                    let read = log
                        .file
                        .read_appended(path, &meta, &mut self.bytes_read, |line| {
                            if line.starts_with(mark.as_bytes()) {
                                *fold = Scan::new(path, at, tail_len);
                            }
                            at += line.len() as u64;
                            fold.feed_bytes(line, mark);
                        });
                    if !read {
                        // The next pass builds it again.
                        self.logs.remove(path);
                        return None;
                    }
                    log.seen = meta.len();
                }
            }
            None => {
                self.logs.remove(path);
                let (from, segment) = saga::attempt_bytes(path, 0, mark)?;
                self.bytes_read += segment.len() as u64;
                // A half-written last line is left for the pass that finds it whole.
                let whole = segment
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                let mut fold = Scan::new(path, from, tail_len);
                for line in segment[..whole].split_inclusive(|&b| b == b'\n') {
                    fold.feed_bytes(line, mark);
                }
                let file = FileState::at(&meta, from + whole as u64);
                self.logs.insert(
                    path.to_path_buf(),
                    Followed {
                        file,
                        seen: meta.len(),
                        fold,
                    },
                );
            }
        }
        self.logs.get(path).map(|l| (&l.fold, meta.mtime()))
    }

    #[cfg(test)]
    pub fn holds(&self, path: &Path) -> bool {
        self.logs.contains_key(path)
    }

    /// Forgets every log not among `live`.
    pub fn retain(&mut self, live: &[PathBuf]) {
        self.logs.retain(|path, _| live.contains(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const MARK: &str = "=== attempt-under-test";
    const NOW: i64 = 9_000;

    fn said(text: &str) -> String {
        saga::make::said(text)
    }

    /// An attempt's saga as it starts.
    fn opened() -> String {
        saga::make::opened()
    }

    fn append(path: &Path, text: &str) {
        std::fs::File::options()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// What the follower renders, checked against a whole read of the same file.
    fn followed(logs: &mut DwarfLogs, path: &Path) -> String {
        let (fold, mtime) = logs.read(path, MARK, 5).unwrap();
        let (stats, tail) = (fold.render_stats(mtime, NOW), fold.render_tail());
        assert_eq!(stats, dwarf::trace::trace_stats(path, MARK, NOW));
        assert_eq!(tail, dwarf::trace::trace_tail(path, MARK, 5));
        tail
    }

    #[test_id(t7474pj)]
    #[test]
    fn a_pass_reads_only_the_bytes_appended_since_the_last_one() {
        let dir = testkit::TempDir::new("dwarflog-appended");
        let log = dir.join("sp-a.saga");
        append(
            &log,
            &(opened()
                + &said("an earlier attempt")
                + &format!("{MARK} 2\n")
                + &opened()
                + &said("one")),
        );
        let mut logs = DwarfLogs::default();
        assert_eq!(followed(&mut logs, &log), "  one");
        let built = logs.bytes_read;
        assert_eq!(
            built,
            (format!("{MARK} 2\n").len() + opened().len() + said("one").len()) as u64,
            "only the last attempt"
        );

        followed(&mut logs, &log);
        assert_eq!(logs.bytes_read, built);

        append(&log, &said("two"));
        assert_eq!(followed(&mut logs, &log), "  one\n  two");
        assert_eq!(logs.bytes_read, built + said("two").len() as u64);
    }

    #[test_id(ttbu6jy)]
    #[test]
    fn a_saga_of_another_version_or_with_a_broken_line_is_shown_refused_by_name() {
        let dir = testkit::TempDir::new("dwarflog-refused");
        let version = opened().replace("\"version\":1", "\"version\":2");
        for (name, text, line) in [
            ("version.saga", version, 1),
            ("broken.saga", opened() + "{not an entry\n", 2),
        ] {
            let log = dir.join(name);
            append(&log, &text);
            let tail = followed(&mut DwarfLogs::default(), &log);
            let named = format!("refused saga {}:{line}:", log.display());
            assert!(tail.contains(&named), "{tail}");
        }
    }

    #[test_id(t2jye4k)]
    #[test]
    fn a_recorded_session_of_each_tool_reaches_the_pane_entry_by_entry() {
        let sessions = [
            (
                "claude",
                include_str!("../../../saga-claude/tests/fixtures/claude/done.saga"),
            ),
            (
                "agy-never-answered",
                include_str!("../../../saga/tests/fixtures/acp/agy-never-answered.saga"),
            ),
            (
                "agy-refused",
                include_str!("../../../saga/tests/fixtures/acp/agy-refused-then-told-why.saga"),
            ),
            (
                "codex-refused",
                include_str!("../../../saga/tests/fixtures/acp/codex-refused-then-told-why.saga"),
            ),
        ];
        let dir = testkit::TempDir::new("dwarflog-recorded");
        for (name, text) in sessions {
            let log = dir.join(format!("{name}.saga"));
            let mut logs = DwarfLogs::default();
            for line in text.split_inclusive('\n') {
                append(&log, line);
                let tail = followed(&mut logs, &log);
                assert!(!tail.contains("refused saga"), "{name}: {tail}");
                let entry = saga::Entry::parse(line.trim_end()).unwrap();
                if let saga::Body::CallStarted { name: call, .. } = entry.body {
                    let last = tail.lines().last().unwrap_or_default();
                    assert!(last.contains(&call), "{name}: {call}: {tail}");
                }
            }
        }
    }

    #[test_id(t1m91mh)]
    #[test]
    fn a_new_attempt_mark_starts_the_fold_again() {
        let dir = testkit::TempDir::new("dwarflog-mark");
        let log = dir.join("sp-a.saga");
        append(&log, &(format!("{MARK} 1\n") + &opened() + &said("one")));
        let mut logs = DwarfLogs::default();
        followed(&mut logs, &log);
        append(
            &log,
            &(said("two") + &format!("{MARK} 2\n") + &opened() + &said("three")),
        );
        assert_eq!(followed(&mut logs, &log), "  three");
    }

    #[test_id(tk6kqwo)]
    #[test]
    fn a_line_half_written_at_either_kind_of_read_is_taken_once_it_is_whole() {
        let dir = testkit::TempDir::new("dwarflog-torn");
        let log = dir.join("sp-a.saga");
        let mut logs = DwarfLogs::default();
        append(&log, &opened());
        for text in ["found at the first read", "found at a later read"] {
            let line = said(text);
            let (head, rest) = line.split_at(30);
            append(&log, head);
            logs.read(&log, MARK, 5).unwrap();
            append(&log, rest);
            assert!(followed(&mut logs, &log).ends_with(text));
        }
    }

    #[test_id(tbyevg2)]
    #[test]
    fn an_append_that_cannot_be_read_is_unreadable_and_the_next_pass_builds_again() {
        let dir = testkit::TempDir::new("dwarflog-failed");
        let log = dir.join("sp-a.saga");
        append(&log, &(opened() + &said("one")));
        let mut logs = DwarfLogs::default();
        followed(&mut logs, &log);
        // A directory in the log's place, under the held identity, opens and then fails to read.
        let not_a_file = dir.join("dir");
        std::fs::create_dir(&not_a_file).unwrap();
        let meta = std::fs::metadata(&not_a_file).unwrap();
        logs.logs.get_mut(&log).unwrap().file = FileState::at(&meta, 0);
        std::fs::rename(&log, dir.join("aside")).unwrap();
        std::fs::rename(&not_a_file, &log).unwrap();
        assert!(logs.read(&log, MARK, 5).is_none());

        std::fs::remove_dir(&log).unwrap();
        std::fs::rename(dir.join("aside"), &log).unwrap();
        assert_eq!(followed(&mut logs, &log), "  one");
    }

    #[test_id(tuydrkz)]
    #[test]
    fn a_replaced_or_shortened_log_is_folded_again_from_its_last_attempt() {
        let dir = testkit::TempDir::new("dwarflog-replaced");
        let log = dir.join("sp-a.saga");
        append(&log, &(opened() + &said("one") + &said("two")));
        let mut logs = DwarfLogs::default();
        followed(&mut logs, &log);

        std::fs::write(&log, opened() + &said("cut")).unwrap();
        assert_eq!(followed(&mut logs, &log), "  cut");

        let next = dir.join("next");
        append(
            &next,
            &(opened()
                + &said("an earlier attempt, and longer than what it replaces")
                + &format!("{MARK} 2\n")
                + &opened()
                + &said("new file")),
        );
        std::fs::rename(&next, &log).unwrap();
        assert_eq!(followed(&mut logs, &log), "  new file");
    }

    #[test_id(tlpsy1x)]
    #[test]
    fn a_log_that_is_gone_or_no_longer_live_is_forgotten() {
        let dir = testkit::TempDir::new("dwarflog-forgotten");
        let (a, b) = (dir.join("sp-a.saga"), dir.join("sp-b.saga"));
        append(&a, &(opened() + &said("one")));
        append(&b, &(opened() + &said("one")));
        let mut logs = DwarfLogs::default();
        followed(&mut logs, &a);
        followed(&mut logs, &b);
        logs.retain(std::slice::from_ref(&a));
        assert_eq!(logs.logs.keys().collect::<Vec<_>>(), [&a]);
        std::fs::remove_file(&a).unwrap();
        assert!(logs.read(&a, MARK, 5).is_none());
        assert!(logs.logs.is_empty());
    }
}
