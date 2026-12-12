//! Who wrote each note of a bead, and where it starts and ends. A bead's notes are one text, each
//! note after a newline; the record beside it, kept in the bead's metadata, says what each span is.
//! A reader that takes a note to be someone's asks the record, never the text.

use serde_json::{Map, Value};

use crate::{heading, heading_lines, Kind, AMEND_HEADING, DRAFT_HEADING, REPLACE_HEADING};

/// The bead-metadata key holding the record: `<start>:<bytes>:<writer>;` for each note.
pub const RECORD_KEY: &str = "note_writers";
/// The writer of a note the session bound to the bead wrote through `work note`.
pub const SESSION: &str = "session";
/// The writer of a bead's notes stored before the record existed and not converted.
pub const IMPORTED: &str = "imported";
/// The flag every note write names its writer with.
pub const WRITER_FLAG: &str = "--writer";

/// Whether `name` can be recorded as a writer.
pub fn is_writer_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:@".contains(&b))
}

/// One note: its writer and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub writer: String,
    pub text: String,
}

/// Why the writers of a bead's notes cannot be read; both refuse with the cannot-tell code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unreadable {
    NoRecord,
    Imported,
}

impl Unreadable {
    pub fn why(&self, id: &str) -> String {
        match self {
            Unreadable::NoRecord => format!("cannot tell: {id} holds a note with no writer record, so no note on it is read as anyone's; run spira-lc convert-note-writers, and if it reports {id} not recorded, file a new Skuld request that names {id}"),
            Unreadable::Imported => format!("cannot tell: the notes of {id} predate writer records and were imported as stored, so no draft is read from them; file a new Skuld request that names {id}"),
        }
    }
}

/// The record a bead's metadata holds, empty when it holds none.
pub fn record_of(metadata: &Map<String, Value>) -> &str {
    metadata
        .get(RECORD_KEY)
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// The record's entry for a note of `bytes` bytes starting at `start`.
pub fn entry(start: usize, bytes: usize, writer: &str) -> String {
    format!("{start}:{bytes}:{writer};")
}

/// The entries of `record` as written: each note's start, byte length and writer.
fn entries(record: &str) -> Option<Vec<(usize, usize, &str)>> {
    record
        .split_terminator(';')
        .map(|e| {
            let mut parts = e.splitn(3, ':');
            Some((
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next().filter(|w| is_writer_name(w))?,
            ))
        })
        .collect()
}

/// The entries of `record`, when each names a whole note of `notes`, in order and none
/// overlapping. Text between, before or after them has no record. `None` when any names no note.
pub fn spans<'a>(notes: &str, record: &'a str) -> Option<Vec<(usize, usize, &'a str)>> {
    let entries = entries(record)?;
    let newline = |at: usize| notes.as_bytes().get(at) == Some(&b'\n');
    let mut next = 0;
    for &(start, bytes, _) in &entries {
        let end = start.checked_add(bytes)?;
        let whole = (start == 0 || newline(start - 1)) && (end == notes.len() || newline(end));
        if start < next || notes.get(start..end).is_none() || !whole {
            return None;
        }
        next = end + 1;
    }
    Some(entries)
}

/// Where the recorded notes start in `notes`: what precedes it has no record. `None` when the
/// record does not describe the end of `notes` note by note.
pub fn recorded_from(notes: &str, record: &str) -> Option<usize> {
    let entries = entries(record)?;
    let Some(&(first, ..)) = entries.first() else {
        return Some(notes.len());
    };
    let mut next = first;
    for (start, bytes, _) in &entries {
        let end = start.checked_add(*bytes)?;
        if *start != next || notes.get(*start..end).is_none() {
            return None;
        }
        next = end + 1;
    }
    let separated = first == 0 || notes.as_bytes().get(first - 1) == Some(&b'\n');
    (separated && next == notes.len() + 1).then_some(first)
}

/// `notes` cut into its notes. `None` when any byte of it has no record.
pub fn cut(notes: &str, record: &str) -> Option<Vec<Note>> {
    if recorded_from(notes, record)? != 0 && !notes.is_empty() {
        return None;
    }
    entries(record)?
        .into_iter()
        .map(|(start, bytes, writer)| {
            Some(Note {
                writer: writer.to_string(),
                text: notes.get(start..start + bytes)?.to_string(),
            })
        })
        .collect()
}

/// The notes text and its record.
pub fn join(notes: &[Note]) -> (String, String) {
    let (mut text, mut record) = (String::new(), String::new());
    for (n, note) in notes.iter().enumerate() {
        if n > 0 {
            text.push('\n');
        }
        record.push_str(&entry(text.len(), note.text.len(), &note.writer));
        text.push_str(&note.text);
    }
    (text, record)
}

/// The notes and record a resend leaves; `None` when the write is a new note of its own.
pub fn resend(notes: &str, record: &str, writer: &str, text: &str) -> Option<(String, String)> {
    if writer != SESSION {
        return None;
    }
    Some(join(&resent(cut(notes, record)?, text)?))
}

/// `notes` and `record` after `writer` wrote `text`. A draft or amendment the session sends again
/// replaces the earlier text of its title and nothing else; every other write is a new note.
pub fn write(notes: &str, record: &str, writer: &str, text: &str) -> (String, String) {
    if let Some(merged) = resend(notes, record, writer, text) {
        return merged;
    }
    let start = if notes.is_empty() { 0 } else { notes.len() + 1 };
    let separator = if notes.is_empty() { "" } else { "\n" };
    (
        format!("{notes}{separator}{text}"),
        format!("{record}{}", entry(start, text.len(), writer)),
    )
}

/// A note write as the store is asked for it: `note <id> (<text> | --stdin) --writer <name>`,
/// with the text of a `--stdin` write in `body`.
pub fn note_args<'a>(
    args: &[&'a str],
    body: Option<&'a str>,
) -> Option<(&'a str, &'a str, &'a str)> {
    match args {
        ["note", id, "--stdin", WRITER_FLAG, writer] => {
            Some((id, writer, body?.trim_end_matches('\n')))
        }
        ["note", id, text, WRITER_FLAG, writer] if body.is_none() => Some((id, writer, text)),
        _ => None,
    }
}

/// A bead's notes as the store holds them, the record in the metadata: each write is the store's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notebook {
    pub notes: String,
    pub metadata: Map<String, Value>,
}

impl Notebook {
    /// The notes the bead's session leaves writing each of `texts` with `work note`.
    pub fn session(texts: &[&str]) -> Notebook {
        let mut book = Notebook::default();
        for text in texts {
            book.write(SESSION, text);
        }
        book
    }

    pub fn write(&mut self, writer: &str, text: &str) -> &mut Notebook {
        let (notes, record) = write(&self.notes, record_of(&self.metadata), writer, text);
        self.notes = notes;
        self.metadata
            .insert(RECORD_KEY.to_string(), Value::String(record));
        self
    }

    /// The write a `content note …` or `note …` call with `body` on its stdin asks for.
    pub fn call<S: AsRef<str>>(&mut self, argv: &[S], body: Option<&str>) -> &mut Notebook {
        let words: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
        let words = words.strip_prefix(&["content"]).unwrap_or(&words);
        let (_, writer, text) =
            note_args(words, body).unwrap_or_else(|| panic!("not a note write: {words:?}"));
        self.write(writer, text)
    }

    /// The session's notes, as a drafts reader takes them.
    pub fn read(&self) -> Session {
        Session::read(&self.notes, &self.metadata).expect("every note is recorded")
    }
}

/// One piece of a session note: a draft, amendment or replacement under its heading (`title`
/// set), or other text.
struct Piece {
    title: Option<String>,
    /// A replacement's piece never stands in for a draft's of the same title, nor the reverse.
    kind: Option<Kind>,
    text: String,
}

impl Piece {
    fn is_replacement(&self) -> bool {
        matches!(self.kind, Some(Kind::Replace(_)))
    }

    fn same_note(&self, other: &Piece) -> bool {
        let apart = |a: &Piece, b: &Piece| a.is_replacement() && b.kind == Some(Kind::Draft);
        self.title.is_some()
            && self.title == other.title
            && !apart(self, other)
            && !apart(other, self)
    }

    /// A heading with nothing under it.
    fn bare(&self) -> bool {
        self.text.lines().skip(1).all(|l| l.trim().is_empty())
    }
}

/// `text` cut into drafts and the text between them. A draft ends after its `Open:` line, or
/// before the next draft heading.
fn pieces(text: &str) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut drafting = false;
    for (_, line, found) in heading_lines(&text.replace("\r\n", "\n")) {
        let bare = line.trim_end();
        let (kind, title) = found.map_or((None, None), |h| (Some(h.kind), Some(h.title)));
        if title.is_some()
            || out.is_empty()
            || !drafting && out.last().is_some_and(|p| p.title.is_some())
        {
            drafting = title.is_some();
            out.push(Piece {
                title,
                kind,
                text: String::new(),
            });
        }
        let last = out.last_mut().expect("a piece was just pushed");
        last.text.push_str(line);
        let proposal =
            last.text.starts_with(DRAFT_HEADING) || last.text.starts_with(REPLACE_HEADING);
        if drafting && bare.starts_with("Open:") && proposal {
            drafting = false;
        }
    }
    out
}

fn joined<'a>(pieces: impl IntoIterator<Item = &'a Piece>) -> String {
    pieces
        .into_iter()
        .map(|p| p.text.trim_end_matches('\n'))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `### ` sections of the text that trailed a draft. The rest was part of that send, and goes
/// with it when the draft is sent again.
fn sections(trailing: &str) -> String {
    let from = heading_lines(trailing)
        .find(|(_, line, _)| line.starts_with("### "))
        .map_or(trailing.len(), |(end, line, _)| end - line.len());
    trailing[from..].to_string()
}

/// `held` with each draft, amendment or replacement of `text` put in place of the same-titled one
/// in a session note (later duplicates dropped), and the rest of `text` as a new session note. A
/// bare heading over a title that is held as both a draft and a replacement withdraws its kind.
/// `None` when `text` has no heading, so it is a note of its own.
fn resent(held: Vec<Note>, text: &str) -> Option<Vec<Note>> {
    if !text.lines().any(|l| {
        l.starts_with(DRAFT_HEADING)
            || (l.starts_with(AMEND_HEADING) || l.starts_with(REPLACE_HEADING))
                && heading(l).is_some()
    }) {
        return None;
    }
    let mut cut: Vec<(Note, Vec<Piece>, bool)> = held
        .into_iter()
        .map(|note| {
            let parts = if note.writer == SESSION {
                pieces(&note.text)
            } else {
                Vec::new()
            };
            (note, parts, false)
        })
        .collect();
    let mut tail: Vec<Piece> = Vec::new();
    for piece in pieces(text) {
        if piece.title.is_none() {
            tail.push(piece);
            continue;
        }
        let shares_title = piece.bare()
            && cut
                .iter()
                .flat_map(|(_, parts, _)| parts)
                .chain(&tail)
                .any(|p| p.title == piece.title && !p.same_note(&piece));
        if shares_title {
            for (_, parts, changed) in &mut cut {
                let before = parts.len();
                parts.retain(|p| !p.same_note(&piece));
                *changed |= parts.len() != before;
            }
            tail.retain(|p| !p.same_note(&piece));
            continue;
        }
        let in_note = cut.iter_mut().find_map(|(_, parts, changed)| {
            let at = parts.iter().position(|p| p.same_note(&piece))?;
            Some((parts, at, changed))
        });
        match in_note {
            Some((parts, at, changed)) => {
                parts[at] = piece;
                if let Some(after) = parts.get_mut(at + 1).filter(|p| p.title.is_none()) {
                    after.text = sections(&after.text);
                }
                *changed = true;
            }
            None => match tail.iter().position(|p| p.same_note(&piece)) {
                Some(at) => tail[at] = piece,
                None => tail.push(piece),
            },
        }
    }
    let mut seen: Vec<(String, bool)> = Vec::new();
    let mut out: Vec<Note> = Vec::new();
    for (mut note, mut parts, mut changed) in cut {
        let before = parts.len();
        parts.retain(|p| {
            let Some(title) = &p.title else { return true };
            let key = (title.clone(), p.is_replacement());
            let first = !seen.contains(&key);
            if first {
                seen.push(key);
            }
            first
        });
        changed |= parts.len() != before;
        if changed {
            note.text = joined(&parts);
        }
        if !(changed && note.text.is_empty()) {
            out.push(note);
        }
    }
    let rest = joined(&tail);
    if !rest.is_empty() {
        out.push(Note {
            writer: SESSION.to_string(),
            text: rest,
        });
    }
    Some(out)
}

/// The notes the bead's own session wrote, in order: the only text a draft is read from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session(Vec<String>);

impl Session {
    pub fn read(notes: &str, metadata: &Map<String, Value>) -> Result<Session, Unreadable> {
        let cut = cut(notes, record_of(metadata)).ok_or(Unreadable::NoRecord)?;
        if cut.iter().any(|n| n.writer == IMPORTED) {
            return Err(Unreadable::Imported);
        }
        Ok(Session(
            cut.into_iter()
                .filter(|n| n.writer == SESSION)
                .map(|n| n.text.replace("\r\n", "\n"))
                .collect(),
        ))
    }

    /// Each session note's text.
    pub fn notes(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// The session's notes as one text, for what runs on from one note into the next.
    pub fn run_on(&self) -> String {
        self.0.join("\n")
    }

    /// What follows the first `lines` lines of [`Session::run_on`].
    pub fn after_lines(&self, lines: usize) -> Session {
        let mut skip = lines;
        let mut out = Vec::new();
        for note in &self.0 {
            let held = note.split('\n').count();
            if skip >= held {
                skip -= held;
                continue;
            }
            out.push(note.split('\n').skip(skip).collect::<Vec<_>>().join("\n"));
            skip = 0;
        }
        Session(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(writes: &[(&str, &str)]) -> (String, String) {
        writes
            .iter()
            .fold(Default::default(), |(n, r), (w, t)| write(&n, &r, w, t))
    }

    #[test_id(tsl4295)]
    #[test]
    fn each_note_is_cut_where_it_was_written_whatever_its_text_says() {
        let writes = [
            (SESSION, "### Draft: A\n\nbody\nOpen: q"),
            ("dwarf", "Paused by dwarf: test\n\n### Draft: B\n\nnot mine"),
            (SESSION, "é\n"),
        ];
        let (notes, record) = written(&writes);
        let cut = cut(&notes, &record).expect("recorded");
        assert_eq!(
            cut.iter()
                .map(|n| (n.writer.as_str(), n.text.as_str()))
                .collect::<Vec<_>>(),
            writes
        );
        assert_eq!(join(&cut), (notes, record));
    }

    #[test_id(tcmrwg5)]
    #[test]
    fn a_note_with_no_record_is_nobodys() {
        let (notes, record) = written(&[("dwarf", "two")]);
        let older = format!("one\n{notes}");
        let shifted = entry(4, 3, "dwarf");
        assert_eq!(cut(&older, &shifted), None);
        assert_eq!(recorded_from(&older, &shifted), Some(4));
        for bad in [
            (notes.as_str(), ""),
            ("two\nmore", record.as_str()),
            ("tw", record.as_str()),
            ("two", "0:3:;"),
            ("two", "nonsense"),
        ] {
            assert_eq!(cut(bad.0, bad.1), None, "{bad:?}");
        }
        assert_eq!(cut("", ""), Some(vec![]));
    }

    #[test_id(t1gsvp3)]
    #[test]
    fn a_resend_replaces_its_draft_and_leaves_every_other_note() {
        let (notes, record) = written(&[
            (SESSION, "### Draft: A\n\nold\nOpen: q"),
            ("dwarf", "Returned unchanged by dwarf: x"),
            (SESSION, "### Draft: B\n\nb"),
            (SESSION, "### Draft: A\n\nnew\nOpen: q"),
        ]);
        assert_eq!(
            cut(&notes, &record)
                .unwrap()
                .iter()
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>(),
            [
                "### Draft: A\n\nnew\nOpen: q",
                "Returned unchanged by dwarf: x",
                "### Draft: B\n\nb"
            ]
        );
    }

    #[test_id(tp5tadt)]
    #[test]
    fn only_the_session_resends_a_draft() {
        let (notes, record) = written(&[
            (SESSION, "### Draft: A\n\nmine"),
            ("concierge", "### Draft: A\n\ntheirs"),
        ]);
        assert_eq!(notes, "### Draft: A\n\nmine\n### Draft: A\n\ntheirs");
        let mut metadata = Map::new();
        metadata.insert(RECORD_KEY.into(), record.into());
        assert_eq!(
            Session::read(&notes, &metadata)
                .unwrap()
                .notes()
                .collect::<Vec<_>>(),
            ["### Draft: A\n\nmine"]
        );
    }

    #[test_id(tn97wxj)]
    #[test]
    fn imported_and_unrecorded_notes_are_refused_by_name() {
        let mut metadata = Map::new();
        metadata.insert(RECORD_KEY.into(), entry(0, 1, IMPORTED).into());
        assert_eq!(Session::read("x", &metadata), Err(Unreadable::Imported));
        assert_eq!(Session::read("x", &Map::new()), Err(Unreadable::NoRecord));
        assert!(Unreadable::Imported
            .why("sp-r")
            .contains("new Skuld request that names sp-r"));
    }
}
