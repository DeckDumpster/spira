//! A saga file's attempts: each headed by its mark line, the last one being the session now.

use crate::{Body, Entry};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// A saga that cannot be read, naming the file and the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub path: PathBuf,
    pub line: usize,
    pub why: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refused saga {}:{}: {}",
            self.path.display(),
            self.line,
            self.why
        )
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    /// A refusal of the line starting at byte `offset` of `path`.
    pub fn at(path: &Path, offset: u64, why: impl Into<String>) -> Refusal {
        let mut before = Vec::new();
        if let Ok(f) = std::fs::File::open(path) {
            let _ = f.take(offset).read_to_end(&mut before);
        }
        Refusal {
            path: path.to_path_buf(),
            line: before.iter().filter(|&&b| b == b'\n').count() + 1,
            why: why.into(),
        }
    }
}

/// The bytes from the last `\n<mark>` (or a leading mark) to the end, with the offset in the file
/// they start at; the whole file when it holds no mark; at most `cap` trailing bytes when
/// `cap` > 0. Read backwards in 64 KiB chunks so the cost does not grow with the item's history.
/// `None` when the file cannot be opened.
pub fn attempt_bytes(path: &Path, cap: u64, mark: &str) -> Option<(u64, Vec<u8>)> {
    let mut fh = std::fs::File::open(path).ok()?;
    let size = fh.metadata().map(|m| m.len()).unwrap_or(0);
    let mark = mark.as_bytes();
    const CH: u64 = 1 << 16;
    let keep = mark.len() + 1;
    let (mut start, mut pos, mut carry) = (0u64, size, Vec::<u8>::new());
    let mut nl_mark = vec![b'\n'];
    nl_mark.extend_from_slice(mark);
    while pos > 0 {
        let step = CH.min(pos);
        pos -= step;
        let mut buf = vec![0u8; step as usize];
        if fh.seek(SeekFrom::Start(pos)).is_err() || fh.read_exact(&mut buf).is_err() {
            break;
        }
        buf.extend_from_slice(&carry);
        if let Some(i) = rfind(&buf, &nl_mark) {
            start = pos + i as u64 + 1;
            break;
        }
        if pos == 0 && buf.starts_with(mark) {
            start = 0;
            break;
        }
        carry = buf[..keep.min(buf.len())].to_vec();
    }
    let from = if cap > 0 {
        start.max(size.saturating_sub(cap))
    } else {
        start
    };
    let mut out = Vec::new();
    if fh.seek(SeekFrom::Start(from)).is_ok() {
        let _ = fh.read_to_end(&mut out);
    }
    Some((from, out))
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .rev()
        .find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Every whole line of `bytes` as an entry, mark lines and blank lines passed over. A last line
/// not yet ended is still being written and waits. `Err` is the offset of the line and why.
pub fn entries(bytes: &[u8], mark: &str) -> Result<Vec<Entry>, (u64, String)> {
    let mut out = Vec::new();
    let mut at = 0u64;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let here = at;
        at += line.len() as u64;
        let Some(line) = line.strip_suffix(b"\n") else {
            break;
        };
        if line.is_empty() || (!mark.is_empty() && line.starts_with(mark.as_bytes())) {
            continue;
        }
        let text = std::str::from_utf8(line).map_err(|e| (here, format!("not UTF-8: {e}")))?;
        out.push(Entry::parse(text).map_err(|why| (here, why))?);
    }
    Ok(out)
}

const HEADERLESS: &str = "the saga does not open with a session-opened entry";

fn opens(entries: &[Entry]) -> bool {
    entries
        .first()
        .is_none_or(|e| matches!(e.body, Body::SessionOpened { .. }))
}

/// The current attempt's saga. `Ok(None)` when there is no file to read; `Ok(Some(empty))` for
/// an attempt whose session wrote nothing.
pub fn read_attempt(path: &Path, mark: &str) -> Result<Option<Vec<Entry>>, Refusal> {
    let Some((from, bytes)) = attempt_bytes(path, 0, mark) else {
        return Ok(None);
    };
    let got = entries(&bytes, mark).map_err(|(o, why)| Refusal::at(path, from + o, why))?;
    if !opens(&got) {
        let skip = if bytes.starts_with(mark.as_bytes()) {
            bytes.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1)
        } else {
            0
        };
        return Err(Refusal::at(path, from + skip as u64, HEADERLESS));
    }
    Ok(Some(got))
}

/// The tool and model the attempt in `bytes` names ([`crate::ran`]); `None` before it opens.
fn ran_of(bytes: &[u8]) -> Option<String> {
    let mut ran: Option<(String, Option<String>)> = None;
    let opened = bytes.split(|&b| b == b'\n').filter_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        line.contains("\"session_opened\"")
            .then(|| Entry::parse(line).ok())?
    });
    for e in opened {
        if let Body::SessionOpened { tool, model, .. } = e.body {
            let model = model.value().cloned();
            let known = ran.take().and_then(|(_, m)| m);
            ran = Some((tool, model.or(known)));
        }
    }
    ran.map(|(tool, model)| crate::ran(&tool, model.as_deref()))
}

/// The tool and model of the current attempt ([`crate::ran`]).
pub fn read_ran(path: &Path, mark: &str) -> Option<String> {
    ran_of(&attempt_bytes(path, 0, mark)?.1)
}

/// The entries within the last `cap` bytes of the current attempt, after checking the attempt
/// opens as a saga of this version.
pub fn read_tail(path: &Path, mark: &str, cap: u64) -> Result<Option<Vec<Entry>>, Refusal> {
    Ok(read_tail_ran(path, mark, cap)?.map(|(_, entries)| entries))
}

/// [`read_tail`] with the attempt's tool and model, which its head names and the tail may not.
#[allow(clippy::type_complexity)]
pub fn read_tail_ran(
    path: &Path,
    mark: &str,
    cap: u64,
) -> Result<Option<(Option<String>, Vec<Entry>)>, Refusal> {
    let mut ran = None;
    let Some((start, mut head)) = attempt_bytes(path, 0, mark).map(|(from, b)| {
        ran = ran_of(&b);
        let lines = if b.starts_with(mark.as_bytes()) { 2 } else { 1 };
        let end = b
            .iter()
            .enumerate()
            .filter(|(_, &c)| c == b'\n')
            .nth(lines - 1)
            .map_or(b.len(), |(i, _)| i + 1);
        ((from, b.len() as u64), (from, b[..end].to_vec()))
    }) else {
        return Ok(None);
    };
    let first = entries(&head.1, mark).map_err(|(o, why)| Refusal::at(path, head.0 + o, why))?;
    if !opens(&first) {
        return Err(Refusal::at(path, head.0, HEADERLESS));
    }
    head.1.clear();
    let (attempt_from, len) = start;
    let want = attempt_from.max((attempt_from + len).saturating_sub(cap));
    let mut fh = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Ok(None),
    };
    // One byte early, so a cut that falls exactly on a line start keeps that line.
    let from = want.saturating_sub(1).max(attempt_from);
    let mut bytes = Vec::new();
    if fh.seek(SeekFrom::Start(from)).is_err() || fh.read_to_end(&mut bytes).is_err() {
        return Ok(None);
    }
    let skip = if from > attempt_from {
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    entries(&bytes[skip..], mark)
        .map(|e| Some((ran, e)))
        .map_err(|(o, why)| Refusal::at(path, from + skip as u64 + o, why))
}

/// Whether what a session's writer put out is a saga of this version, whole.
pub fn check_output(bytes: &[u8], mark: &str) -> Result<(), String> {
    let got = entries(bytes, mark).map_err(|(_, why)| why)?;
    if got.is_empty() {
        return Err("the session wrote no saga".to_string());
    }
    if !opens(&got) {
        return Err(HEADERLESS.to_string());
    }
    Ok(())
}

/// Cuts a line never ended off what `path` gained after `from`, so that the next attempt's
/// mark starts a line of its own.
pub fn drop_unterminated(path: &Path, from: u64) -> std::io::Result<()> {
    let bytes = std::fs::read(path)?;
    if bytes.len() as u64 <= from || bytes.ends_with(b"\n") {
        return Ok(());
    }
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_len(from.max(whole as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Declares, Told, VERSION};
    use spira_test_id::test_id;

    const MARK: &str = "=== spira attempt";

    fn opened() -> String {
        Entry::new(
            0,
            Body::SessionOpened {
                version: VERSION,
                tool: "t".into(),
                model: Told::Not,
                session: Told::Not,
                declares: Declares::default(),
            },
        )
        .line()
    }

    fn said(t: &str) -> String {
        Entry::new(
            0,
            Body::Message {
                speaker: crate::Speaker::Agent,
                sort: Default::default(),
                text: t.into(),
            },
        )
        .line()
    }

    fn texts(e: &[Entry]) -> Vec<String> {
        e.iter()
            .filter_map(|e| match &e.body {
                Body::Message { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test_id(ty5wdec)]
    #[test]
    fn a_saga_cut_mid_line_is_judged_by_its_whole_lines() {
        let cut = opened() + "{\"at\":1,\"ent";
        assert_eq!(check_output(cut.as_bytes(), MARK), Ok(()));
    }

    #[test_id(t3ga6se)]
    #[test]
    fn the_current_attempt_is_the_one_after_the_last_mark() {
        let t = testkit::TempDir::new("saga-attempt");
        let p = t.join("a.saga");
        std::fs::write(
            &p,
            format!(
                "{MARK} 1\n{}{}{MARK} 2\n{}{}",
                opened(),
                said("old"),
                opened(),
                said("new")
            ),
        )
        .unwrap();
        let got = read_attempt(&p, MARK).unwrap().unwrap();
        assert_eq!(texts(&got), ["new"]);
    }

    #[test_id(tibfg28)]
    #[test]
    fn a_bad_line_is_refused_naming_the_file_and_line_and_a_half_written_one_waits() {
        let t = testkit::TempDir::new("saga-refusal");
        let p = t.join("a.saga");
        std::fs::write(&p, format!("{MARK} 1\n{}not an entry\n", opened())).unwrap();
        let r = read_attempt(&p, MARK).unwrap_err();
        assert_eq!(r.line, 3);
        assert!(r.to_string().contains("a.saga:3"), "{r}");
        std::fs::write(&p, format!("{MARK} 1\n{}{{\"at\":1,", opened())).unwrap();
        assert_eq!(read_attempt(&p, MARK).unwrap().unwrap().len(), 1);
    }

    #[test_id(tz3t0uq)]
    #[test]
    fn a_tail_read_keeps_whole_lines_and_still_refuses_a_headerless_attempt() {
        let t = testkit::TempDir::new("saga-tail");
        let p = t.join("a.saga");
        let body = format!("{}{}{}", opened(), said("first"), said("second"));
        std::fs::write(&p, &body).unwrap();
        let cap = said("second").len() as u64 + 3;
        let got = read_tail(&p, MARK, cap).unwrap().unwrap();
        assert_eq!(texts(&got), ["second"]);
        std::fs::write(&p, said("orphan")).unwrap();
        assert!(read_tail(&p, MARK, cap).is_err());
    }
}
