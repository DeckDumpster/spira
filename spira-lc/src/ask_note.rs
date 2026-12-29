//! `note-ask-answer <ask-id>`: an answered ask's words on the item it names. The close leaves the
//! ask owed its note; this writes it to the content plane and then settles the owed row, so a
//! failure at any point leaves it to be tried again.

use serde_json::Value;

use crate::callers::{s, Answer, Machine, APPLIED, CANNOT_TELL};
use crate::composed::Content;

pub const VERB: &str = "note-ask-answer";

const WRITER: &str = "ask-answer";

/// Holds the read of the notes and the write together: the close and the reconciler both call.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn run(args: &[String], m: &mut dyn Machine, content: &dyn Content) -> Answer {
    let [id] = args else {
        return Answer {
            code: CANNOT_TELL,
            stderr: format!("usage: spira-lc {VERB} <ask-id>\n"),
            ..Default::default()
        };
    };
    match note(id, m, content) {
        Ok(()) => Answer::out(APPLIED, String::new()),
        Err(e) => Answer {
            code: CANNOT_TELL,
            stderr: format!("spira-lc {VERB}: {id} is still owed its note: {e}\n"),
            ..Default::default()
        },
    }
}

/// Writes ask `id`'s note where it is owed one; an ask owed none is left alone.
pub fn note(id: &str, m: &mut dyn Machine, content: &dyn Content) -> Result<(), String> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let owed: Vec<String> = answered(m, &["list-ask-notes-owed"])?;
    if !owed.iter().any(|o| o == id) {
        return Ok(());
    }
    let ask: Value = answered(m, &["show-ask", id])?;
    let work = s(&ask, "work_bead");
    let header = format!("Answer to ask {id} from ");
    if !noted(content, &work, &header)? {
        let text = format!(
            "{header}{} by {}, {}:\n{}",
            s(&ask, "closed_by"),
            s(&ask, "channel"),
            ::bead::claimdesc::iso_of(::bead::now_epoch()),
            s(&ask, "quote")
        );
        content.write(&["note", &work, &text, drafts::notes::WRITER_FLAG, WRITER])?;
    }
    let (rc, out) = m.call(&["settle-ask-note".into(), id.into()]);
    if rc != 0 {
        return Err(out.trim().to_string());
    }
    Ok(())
}

fn answered<T: serde::de::DeserializeOwned>(
    m: &mut dyn Machine,
    argv: &[&str],
) -> Result<T, String> {
    let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
    let (rc, out) = m.call(&argv);
    if rc != 0 {
        return Err(format!("{} failed: {}", argv[0], out.trim()));
    }
    serde_json::from_str(out.trim()).map_err(|e| format!("{}: not JSON: {e}", argv[0]))
}

/// Whether `item`'s notes already hold this answer, by the writer record and not the text alone: a
/// session may quote the line. A record that cannot be cut falls back to the text, so a note is
/// never written twice. An answer from `notes` that is not that item refuses.
fn noted(content: &dyn Content, item: &str, header: &str) -> Result<bool, String> {
    let args = ["notes", item].map(String::from);
    let shown = content.read(&args).map_err(|e| e.text)?;
    let shown: Value = serde_json::from_str(shown.trim()).map_err(|e| format!("notes: {e}"))?;
    let row = shown.get(0).unwrap_or(&shown);
    if s(row, "id") != item {
        return Err(format!("notes did not answer {item}"));
    }
    let notes = s(row, "notes");
    let record = row["metadata"]
        .as_object()
        .map_or("", drafts::notes::record_of);
    Ok(match drafts::notes::cut(&notes, record) {
        Ok(cut) => cut
            .iter()
            .any(|n| n.writer == WRITER && n.text.starts_with(header)),
        Err(_) => notes.lines().any(|l| l.starts_with(header)),
    })
}
