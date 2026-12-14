//! A Skuld request's drafts as its notes and metadata record them: the headings that open a draft
//! or an amendment, what became of each draft, and which still await the steward's verdict.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use sha2::{Digest, Sha256};

pub mod issue;
pub mod notes;
pub mod review;
pub mod source_check;

pub use notes::{Flaw, Session, Unreadable};

pub fn is_bead_token(t: &str) -> bool {
    t.strip_prefix("sp-")
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
}

pub const DRAFT_HEADING: &str = "### Draft:";
pub const AMEND_HEADING: &str = "### Amend ";
pub const REPLACE_HEADING: &str = "### Replace ";

/// What a heading opens: a new item's draft, evidence for a waiting item, or a whole new body
/// for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Draft,
    Amend(String),
    Replace(String),
}

impl Kind {
    /// Whether the text is a body somebody files or applies, and so ends at its `Open:` line.
    pub fn proposes_body(&self) -> bool {
        !matches!(self, Kind::Amend(_))
    }
}

/// A `### Draft: <title>`, `### Amend <survivor-id>: <title>` or `### Replace <id>: <title>` line.
pub struct Heading {
    pub kind: Kind,
    pub title: String,
}

/// The line that opens a replacement of `id`, whose title is `title`.
pub fn replace_heading(id: &str, title: &str) -> String {
    format!("{REPLACE_HEADING}{id}: {title}")
}

pub fn heading(line: &str) -> Option<Heading> {
    if let Some(title) = line.strip_prefix(DRAFT_HEADING) {
        return Some(Heading {
            kind: Kind::Draft,
            title: title.trim().to_string(),
        });
    }
    let (rest, kind): (&str, fn(String) -> Kind) = match line.strip_prefix(AMEND_HEADING) {
        Some(rest) => (rest, Kind::Amend),
        None => (line.strip_prefix(REPLACE_HEADING)?, Kind::Replace),
    };
    let (id, title) = rest.split_once(':')?;
    // A draft may carry its own `### Amend …:` subsection, so only an id makes a heading.
    is_bead_token(id).then(|| Heading {
        kind: kind(id.to_string()),
        title: title.trim().to_string(),
    })
}

/// `text` line by line: where each line ends, the line as written, and its heading when it is
/// one. The one heading search, so the readers of a request's notes cannot disagree about it.
pub fn heading_lines(text: &str) -> impl Iterator<Item = (usize, &str, Option<Heading>)> {
    let mut end = 0;
    text.split_inclusive('\n').map(move |line| {
        end += line.len();
        (end, line, heading(line.trim_end()))
    })
}

/// Each heading of `title`, in order: what it opens, the note that holds it, and where its text
/// starts there, `None` without the blank line after the heading.
pub fn headed<'a>(
    session: &'a Session,
    title: &'a str,
) -> impl Iterator<Item = (Kind, &'a str, Option<usize>)> + 'a {
    session.notes().flat_map(move |note| {
        heading_lines(note).filter_map(move |(end, _, h)| {
            let h = h.filter(|h| h.title == title.trim())?;
            Some((
                h.kind,
                note,
                note[end..].starts_with('\n').then_some(end + 1),
            ))
        })
    })
}

/// Where a note of its own starts in a draft's `text`: the first line beginning `### ` after the
/// draft's `Open:` line. `None` at a draft or amendment heading, or when there is none.
pub fn information_note_start(text: &str) -> Option<usize> {
    let mut opened = false;
    for (end, line, found) in heading_lines(text) {
        if found.is_some() {
            return None;
        }
        if opened && line.starts_with("### ") {
            return Some(end - line.len());
        }
        opened |= line.starts_with("Open:");
    }
    None
}

/// Each heading of `text` with what follows it up to the next heading.
fn bodies(text: &str) -> Vec<(Heading, String)> {
    let mut headed: Vec<(Heading, String)> = Vec::new();
    for (_, line, found) in heading_lines(text) {
        if let Some(h) = found {
            headed.push((h, String::new()));
        } else if let Some((_, body)) = headed.last_mut() {
            body.push_str(line);
        }
    }
    headed
}

/// The last of each trimmed title, every kind together, in order of those last occurrences; a
/// later replacement of an item also supersedes an earlier one of it under another title.
fn last_of_each(mut headed: Vec<(Heading, String)>) -> Vec<(Heading, String)> {
    for (_, body) in headed.iter_mut().filter(|(h, _)| h.kind.proposes_body()) {
        if let Some(at) = information_note_start(body) {
            body.truncate(at);
        }
    }
    let mut last: Vec<(Heading, String)> = Vec::new();
    for (h, body) in headed.into_iter().rev() {
        let superseded = last.iter().any(|(l, _)| {
            l.title == h.title || matches!(h.kind, Kind::Replace(_)) && l.kind == h.kind
        });
        if !superseded {
            last.push((h, body));
        }
    }
    last.reverse();
    last
}

/// The last (heading, body) of each trimmed title, every kind together. A heading counts only at
/// the start of a line, and a body ends with the note that holds it.
pub fn last_headed(session: &Session) -> Vec<(Heading, String)> {
    last_of_each(session.notes().flat_map(bodies).collect())
}

/// The (title, body) of each title whose last heading is a draft's or a replacement's.
pub fn last_drafts(session: &Session) -> Vec<(String, String)> {
    drafts_only(last_headed(session))
}

/// [`last_drafts`], each body running on into the session's later notes up to the next heading:
/// what the session wrote after a draft.
pub fn drafts_run_on(session: &Session) -> Vec<(String, String)> {
    drafts_only(last_of_each(bodies(&session.run_on())))
}

fn drafts_only(headed: Vec<(Heading, String)>) -> Vec<(String, String)> {
    headed
        .into_iter()
        .filter(|(h, _)| h.kind.proposes_body())
        .map(|(h, body)| (h.title, body))
        .collect()
}

/// The start of the note dwarf/src/teardown.rs writes on a submit; bead cannot depend on dwarf.
pub const HARNESS_SUBMIT_NOTE: &str = "Submitted: work committed on branch";
/// The start of the two-paragraph note teardown writes on a no-progress exit.
pub const HARNESS_NO_PROGRESS_NOTE: &str = "No progress (";
/// The start of the note an overrule writes.
pub const HARNESS_OVERRULE_NOTE: &str = "Steward return overruled by ";
/// The start of the note `bead.sh decline-draft` writes.
pub const DECLINE_NOTE_PREFIX: &str = "Draft declined: ";
/// The start of the note `bead.sh withdraw-decline` writes.
pub const DECLINE_WITHDRAWN_NOTE_PREFIX: &str = "Draft decline withdrawn: ";

/// A Skuld draft read from request notes: the text under its heading, and the `Open:` line that ended it.
#[derive(Debug, PartialEq)]
pub struct Draft {
    pub body: String,
    pub open: Option<String>,
}

/// The last note headed `title` (a correction is the whole note resent): the text after the
/// heading and a blank line, up to another heading or the end of its note; a draft's or
/// replacement's also ends at an `Open:` line. What it opens and the note that holds it ride beside
/// it. `None` when that last heading has no blank line or no text: an earlier one never stands in
/// for it.
pub fn last_note<'a>(session: &'a Session, title: &str) -> Option<(Kind, &'a str, Draft)> {
    let (kind, note, start) = session.notes().rev().find_map(|note| {
        heading_lines(note)
            .filter_map(|(end, _, h)| {
                let h = h.filter(|h| h.title == title.trim())?;
                let start = note[end..].starts_with('\n').then_some(end + 1);
                Some((h.kind, note, start))
            })
            .last()
    })?;
    let rest = &note[start?..];
    let (end, open) = note_end(rest, kind.proposes_body(), 0);
    let body = rest[..end].trim().to_string();
    (!body.is_empty()).then_some((kind, note, Draft { body, open }))
}

/// Where the note starting at `rest` ends, and the `Open:` line that ended it when it is a draft.
/// A line wholly inside the first `shared` bytes, those a body compared with it also has, is text.
pub fn note_end(rest: &str, draft: bool, shared: usize) -> (usize, Option<String>) {
    for (after, line, found) in heading_lines(rest) {
        let bare = line.trim_end();
        let at = after - line.len();
        if at + bare.len() <= shared {
            continue;
        }
        if bare.starts_with(DRAFT_HEADING) || found.is_some() {
            return (at, None);
        }
        if draft && bare.starts_with("Open:") {
            return (at, Some(bare.to_string()));
        }
    }
    (rest.len(), None)
}

/// The draft headed `title`, unless a note of another kind of that title was written after it.
pub fn draft_body(session: &Session, title: &str) -> Option<Draft> {
    match last_note(session, title)? {
        (Kind::Draft, _, draft) => Some(draft),
        (Kind::Amend(_) | Kind::Replace(_), ..) => None,
    }
}

/// The body proposed under `title`, by a draft or by a replacement: what the steward judges and
/// what can be declined.
pub fn proposed_body(session: &Session, title: &str) -> Option<Draft> {
    last_note(session, title)
        .filter(|(kind, ..)| kind.proposes_body())
        .map(|(.., draft)| draft)
}

/// A request's last `### Replace <id>:` note of one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub id: String,
    pub title: String,
}

/// The replacements of a request: the last of each item, in order of those last occurrences.
pub fn replacements(session: &Session) -> Vec<Replacement> {
    let mut found: Vec<Replacement> = Vec::new();
    for (_, _, h) in session.notes().flat_map(heading_lines) {
        let Some(Heading {
            kind: Kind::Replace(id),
            title,
        }) = h
        else {
            continue;
        };
        found.retain(|r| r.id != id);
        found.push(Replacement { id, title });
    }
    found
}

/// The item the request's replacement titled `title` replaces.
pub fn replaced_by(session: &Session, title: &str) -> Option<String> {
    replacements(session)
        .into_iter()
        .find(|r| r.title == title.trim())
        .map(|r| r.id)
}

/// A request's draft, amendment or replacement as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub kind: Kind,
    pub title: String,
    pub digest: String,
}

/// Every draft, amendment and replacement of a request that holds text: what a source-check
/// verdict is recorded over.
pub fn listing(session: &Session) -> Vec<Listed> {
    last_headed(session)
        .into_iter()
        .filter_map(|(h, _)| {
            let (.., note) = last_note(session, &h.title)?;
            Some(Listed {
                digest: digest(&note.body),
                kind: h.kind,
                title: h.title,
            })
        })
        .collect()
}

/// The text after `Depends:` on a body's first such line.
pub fn depends_raw(body: &str) -> Option<&str> {
    body.lines().find_map(|l| l.strip_prefix("Depends:"))
}

/// The tokens of a body's `Depends:` line, `none` naming no one; `None` without a line.
pub fn depends_line(body: &str) -> Option<Vec<String>> {
    let line = depends_raw(body)?;
    Some(
        line.split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("none"))
            .collect(),
    )
}

/// `body` with its `Depends:` line naming `id` too; unchanged when it already does.
pub fn with_depends(body: &str, id: &str) -> String {
    let Some(mut named) = depends_line(body) else {
        return format!("{}\n\nDepends: {id}", body.trim_end());
    };
    if named.iter().any(|n| n == id) {
        return body.to_string();
    }
    named.push(id.to_string());
    let mut lines: Vec<String> = body.split('\n').map(str::to_string).collect();
    if let Some(line) = lines.iter_mut().find(|l| l.starts_with("Depends:")) {
        *line = format!("Depends: {}", named.join(", "));
    }
    lines.join("\n")
}

/// The title of each `### Draft:` block of the notes, in order: `draft K` is the K-th, from 1.
pub fn draft_blocks(session: &Session) -> Vec<String> {
    session
        .notes()
        .flat_map(heading_lines)
        .filter_map(|(_, _, h)| h.filter(|h| h.kind == Kind::Draft))
        .map(|h| h.title)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DraftMark {
    Filed,
    Declined,
    /// The steward's verdict on the draft.
    Verdict,
    /// The operator's overrule of the steward's return of it.
    Overrule,
    /// The item a review or an amendment waits to be applied to, until the source check allows it.
    Held,
}

/// The request-metadata key that records `mark` for the draft titled `title`.
pub fn draft_key(kind: DraftMark, title: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(title.trim().as_bytes());
    let h: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let prefix = match kind {
        DraftMark::Filed => "skuld_filed",
        DraftMark::Declined => "skuld_declined",
        DraftMark::Verdict => "steward_verdict",
        DraftMark::Overrule => "steward_overrule",
        DraftMark::Held => "skuld_held",
    };
    format!("{prefix}.{h}")
}

#[derive(Clone, Debug, PartialEq)]
pub enum Disposition {
    Unfiled,
    Filed(String),
    Declined(String),
}

/// Why the draft titled `title` is declined. A withdrawal empties the record.
pub fn declined_reason(
    metadata: &serde_json::Map<String, serde_json::Value>,
    title: &str,
) -> Option<String> {
    metadata
        .get(&draft_key(DraftMark::Declined, title))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// Each draft of a request, in note order, with what became of it: filed wins over declined.
pub fn draft_dispositions(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(String, Disposition)> {
    let read = |kind, title: &str| {
        metadata
            .get(&draft_key(kind, title))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    last_drafts(session)
        .into_iter()
        .map(|(title, _)| {
            let d = match (
                read(DraftMark::Filed, &title),
                declined_reason(metadata, &title),
            ) {
                (Some(id), _) => Disposition::Filed(id),
                (None, Some(why)) => Disposition::Declined(why),
                (None, None) => Disposition::Unfiled,
            };
            (title, d)
        })
        .collect()
}

/// Whether the metadata marks any review or amendment as held: only then do the notes say what.
pub fn holds_any(metadata: &serde_json::Map<String, serde_json::Value>) -> bool {
    metadata
        .iter()
        .any(|(k, v)| k.starts_with("skuld_held.") && v.as_str().is_some_and(|v| !v.is_empty()))
}

/// The held marks not declined, as (mark key, id waited on), read without the notes that title
/// them.
pub fn held_marks(metadata: &serde_json::Map<String, serde_json::Value>) -> Vec<(String, String)> {
    let set = |key: &str| {
        metadata
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
    };
    metadata
        .keys()
        .filter_map(|key| {
            let hash = key.strip_prefix("skuld_held.")?;
            let id = set(key)?;
            set(&format!("skuld_declined.{hash}"))
                .is_none()
                .then(|| (key.clone(), id.to_string()))
        })
        .collect()
}

/// The reviews and amendments of a request not yet applied, by title: the id each waits on.
pub fn held(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(String, String)> {
    let read = |kind, title: &str| {
        metadata
            .get(&draft_key(kind, title))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    last_headed(session)
        .into_iter()
        .filter_map(|(h, _)| {
            let id = read(DraftMark::Held, &h.title)?;
            read(DraftMark::Declined, &h.title)
                .is_none()
                .then_some((h.title, id))
        })
        .collect()
}

/// The item-metadata key naming the Skuld request an item was drafted from.
pub const DRAFTED_BY_KEY: &str = "drafted_by";

/// The item-metadata key naming the item a fix, remainder or mender item was filed from.
pub const CAME_FROM_KEY: &str = "came_from";

/// The persona the `skuld-drafts` decider runs `work skuld-file` and `work skuld-amend` as.
pub const FILER: &str = "skuld-drafts";

/// What `work skuld-file` and `work skuld-amend` answer on exit 0. Any other exit is a failure to
/// ask, which a later look retries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filing {
    /// The draft stands filed, or the replacement applied, as this item.
    Done(String),
    /// What the filing guards said; it holds until the request's text or records change.
    Refused(String),
    /// The item to be replaced is held by a builder.
    Waiting,
}

impl Filing {
    pub fn encode(&self) -> String {
        match self {
            Filing::Done(id) => serde_json::json!({ "done": id }),
            Filing::Refused(why) => serde_json::json!({ "refused": why }),
            Filing::Waiting => serde_json::json!({ "waiting": true }),
        }
        .to_string()
    }

    pub fn decode(printed: &str) -> Option<Filing> {
        let v: serde_json::Value = serde_json::from_str(printed.trim()).ok()?;
        if let Some(id) = v["done"].as_str() {
            return Some(Filing::Done(id.to_string()));
        }
        if let Some(why) = v["refused"].as_str() {
            return Some(Filing::Refused(why.to_string()));
        }
        v["waiting"]
            .as_bool()
            .filter(|w| *w)
            .map(|_| Filing::Waiting)
    }
}

/// The request-metadata key naming the pass dispatched for it ([`Called`]).
pub const PASS_KEY: &str = "steward_pass";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Fits,
    FitsWith,
    Return,
    /// An issue-sourced item departs from the brief: recorded and noted, nothing held.
    Departs,
}

impl Call {
    pub fn as_str(self) -> &'static str {
        match self {
            Call::Fits => "fits",
            Call::FitsWith => "fits-with",
            Call::Return => "return",
            Call::Departs => "departs",
        }
    }

    pub fn parse(s: &str) -> Option<Call> {
        [Call::Fits, Call::FitsWith, Call::Return, Call::Departs]
            .into_iter()
            .find(|c| c.as_str() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub call: Call,
    /// The digest of the draft text it judged: a redraft needs a fresh verdict.
    pub draft: String,
    /// The `## Fits with` text of a fits-with, or what a return says the draft missed.
    pub text: String,
}

impl Verdict {
    pub fn encode(&self) -> String {
        serde_json::json!({ "call": self.call.as_str(), "draft": self.draft, "text": self.text })
            .to_string()
    }

    pub fn decode(s: &str) -> Option<Verdict> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let field = |k: &str| v[k].as_str().map(str::to_string);
        Some(Verdict {
            call: Call::parse(&field("call")?)?,
            draft: field("draft")?,
            text: field("text")?,
        })
    }
}

pub fn recorded(
    metadata: &serde_json::Map<String, serde_json::Value>,
    title: &str,
) -> Option<Verdict> {
    metadata
        .get(&draft_key(DraftMark::Verdict, title))
        .and_then(|v| v.as_str())
        .and_then(Verdict::decode)
}

/// The operator's overrule of a return, kept on the request beside the verdict it overrules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overrule {
    /// The digest of the returned text: a redraft is not overruled.
    pub draft: String,
    pub why: String,
    pub by: String,
    pub authority: String,
    /// The item whose branch carries the brief ruling.
    pub ruling: String,
}

impl Overrule {
    pub fn encode(&self) -> String {
        serde_json::json!({ "draft": self.draft, "verdict": Call::Return.as_str(), "why": self.why, "by": self.by, "authority": self.authority, "ruling": self.ruling })
            .to_string()
    }

    pub fn recorded(
        metadata: &serde_json::Map<String, serde_json::Value>,
        title: &str,
    ) -> Option<Overrule> {
        let text = metadata.get(&draft_key(DraftMark::Overrule, title))?;
        let v: serde_json::Value = serde_json::from_str(text.as_str()?).ok()?;
        let field = |k: &str| v[k].as_str().map(str::to_string);
        Some(Overrule {
            draft: field("draft")?,
            why: field("why")?,
            by: field("by")?,
            authority: field("authority")?,
            ruling: field("ruling")?,
        })
    }
}

/// The drafts of a request neither filed nor declined whose current text has no verdict. A review
/// held for the source check is not the steward's to judge.
pub fn unjudged(
    session: &Session,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    let held = held(session, metadata);
    draft_dispositions(session, metadata)
        .into_iter()
        .filter(|(title, d)| {
            *d == Disposition::Unfiled
                && !held.iter().any(|(t, _)| t == title)
                && recorded(metadata, title).map(|v| v.draft)
                    != proposed_body(session, title).map(|d| digest(&d.body))
        })
        .map(|(title, _)| title)
        .collect()
}

/// What [`PASS_KEY`] records: the pass, when its drafts were ready, and which drafts it was
/// called for, so a redraft calls a new one and a repeated `work done` does not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    pub pass: String,
    pub ready: i64,
    pub drafts: String,
}

impl Called {
    pub fn encode(&self) -> String {
        format!("{}@{}@{}", self.pass, self.ready, self.drafts)
    }

    pub fn recorded(metadata: &serde_json::Map<String, serde_json::Value>) -> Option<Called> {
        let mut parts = metadata.get(PASS_KEY)?.as_str()?.splitn(3, '@');
        Some(Called {
            pass: parts.next()?.to_string(),
            ready: parts.next()?.parse().ok()?,
            drafts: parts.next()?.to_string(),
        })
    }

    /// The identity of the drafts a pass is called for.
    pub fn drafts_of(session: &Session, titles: &[String]) -> String {
        let mut each: Vec<String> = titles
            .iter()
            .map(|t| {
                let text = proposed_body(session, t)
                    .map(|d| d.body)
                    .unwrap_or_default();
                format!("{t}\n{}", digest(&text))
            })
            .collect();
        each.sort();
        digest(&each.join("\n"))
    }
}

/// A draft's own text: what comes before its `Open:` line.
fn own_text(body: &str) -> String {
    body.replace("\r\n", "\n")
        .lines()
        .take_while(|l| !l.starts_with("Open:"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

pub fn digest(body: &str) -> String {
    Sha256::digest(own_text(body).as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test_id(tqr66kv)]
    #[test]
    fn a_replacement_is_listed_once_with_its_item_title_and_digest_and_a_resend_replaces_it() {
        let notes = "### Replace sp-x: T\n\n## Outcome\nold\n\n### Replace sp-x: T\n\n## Outcome\nnew\nOpen: q\n";
        let session = notes::Notebook::session(&[notes]).read();
        assert_eq!(
            listing(&session),
            vec![Listed {
                kind: Kind::Replace("sp-x".into()),
                title: "T".into(),
                digest: digest("## Outcome\nnew"),
            }]
        );
        let empty = serde_json::Map::new();
        assert_eq!(
            source_check::judgeable(&session, &empty),
            vec![source_check::Judged {
                title: "T".into(),
                digest: digest("## Outcome\nnew"),
            }]
        );
        assert_eq!(
            draft_dispositions(&session, &empty),
            vec![("T".to_string(), Disposition::Unfiled)]
        );
        assert_eq!(unjudged(&session, &empty), vec!["T".to_string()]);
        let retitled = notes::Notebook::session(&[&format!(
            "{notes}{}\n\nlater\n",
            replace_heading("sp-x", "T2")
        )])
        .read();
        assert_eq!(
            replacements(&retitled),
            vec![Replacement {
                id: "sp-x".into(),
                title: "T2".into()
            }]
        );
        assert_eq!(
            listing(&retitled)
                .iter()
                .map(|l| l.title.as_str())
                .collect::<Vec<_>>(),
            ["T2"]
        );
    }

    #[test_id(thvvrq6)]
    #[test]
    fn draft_dispositions_reads_each_draft_once_from_notes_and_metadata() {
        let notebook = notes::Notebook::session(&[
            "### Draft: A\n\nfirst\n",
            "### Draft: B = \"x\"\n\nsecond\n",
            "### Draft: C\n\nthird\n",
            "### Amend sp-q: D\n\nevidence\n",
            "### Draft: A\n\nresent\n",
        ]);
        let mut md = notebook.metadata.clone();
        md.insert(draft_key(DraftMark::Filed, " A "), "sp-a1".into());
        md.insert(draft_key(DraftMark::Declined, "A"), "ignored".into());
        md.insert(draft_key(DraftMark::Declined, "B = \"x\""), "dup".into());
        assert_ne!(
            draft_key(DraftMark::Filed, "A"),
            draft_key(DraftMark::Declined, "A")
        );
        assert!(
            draft_key(DraftMark::Filed, "A").starts_with("skuld_filed.")
                && draft_key(DraftMark::Filed, "A").len() == "skuld_filed.".len() + 16
        );
        let got = draft_dispositions(&notebook.read(), &md);
        assert_eq!(
            got,
            vec![
                ("A".to_string(), Disposition::Filed("sp-a1".into())),
                ("B = \"x\"".to_string(), Disposition::Declined("dup".into())),
                ("C".to_string(), Disposition::Unfiled),
            ]
        );
    }
}
