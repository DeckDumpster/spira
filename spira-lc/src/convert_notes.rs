//! `convert-note-writers`: gives every note stored before writer records one, once. A living Skuld
//! request's notes are cut as they were read until then; every other bead's notes are one note
//! recorded as imported. It touches no note's text, and a bead whose notes are all recorded is
//! left alone, so a second run converts nothing.

use std::collections::BTreeMap;

use drafts::notes::{cut, join, record_of, recorded_from, Note, IMPORTED, RECORD_KEY, SESSION};
use drafts::{Disposition, Session};
use lifecycle::bead::BeadState;
use serde_json::{Map, Value};

use crate::callers::{s, usage, Answer, Machine, APPLIED, CANNOT_TELL, REFUSED};

const USE: &str = "convert-note-writers";

/// The notes that other components wrote before writers were recorded, by the words each led
/// with. Only this conversion reads a writer from a note's text.
const LED_BY: &[(&str, &str)] = &[
    (drafts::HARNESS_SUBMIT_NOTE, "dwarf"),
    (drafts::HARNESS_NO_PROGRESS_NOTE, "dwarf"),
    ("Returned unchanged by dwarf:", "dwarf"),
    ("Released by dwarf:", "dwarf"),
    ("Reclaimed by CHECK 2:", "dead-holder-reclaim"),
    ("Takeover ended by CHECK 2:", "takeover-end"),
    (drafts::HARNESS_OVERRULE_NOTE, "steward-overrule"),
    ("Draft declined:", "bead.sh"),
];

/// A bead with notes, as the store holds it.
#[derive(Clone, Debug)]
pub struct Bead {
    pub id: String,
    pub closed: bool,
    pub skuld: bool,
    pub notes: String,
    pub metadata: Map<String, Value>,
}

/// The record to write on one bead, over the notes and record it was read with.
#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub id: String,
    pub notes: String,
    pub read: String,
    pub record: String,
}

pub trait NoteStore {
    /// Every bead that holds notes.
    fn beads(&mut self, skuld_label: &str) -> Result<Vec<Bead>, String>;
    fn record(&mut self, writes: &[Write]) -> Result<(), String>;
}

/// `notes` cut at each draft, amendment or replacement heading, after a draft's `Open:` line and at each line
/// another component's note led with: the notes tile the text, a newline between each.
fn pieces(notes: &str) -> Vec<Note> {
    let led = |line: &str| {
        LED_BY
            .iter()
            .find(|(mark, _)| line.starts_with(mark))
            .map(|(_, writer)| *writer)
    };
    let mut starts: Vec<(usize, &str)> = vec![(0, SESSION)];
    let (mut at, mut drafting, mut ended) = (0, false, false);
    for (n, line) in notes.split_inclusive('\n').enumerate() {
        let bare = line.trim_end();
        let heading = drafts::heading(bare);
        let writer = led(bare);
        if n > 0 && (heading.is_some() || writer.is_some() || ended) {
            starts.push((at, writer.unwrap_or(SESSION)));
        } else if let Some(writer) = writer {
            starts[0].1 = writer;
        }
        ended = false;
        if let Some(h) = heading {
            drafting = h.kind.proposes_body();
        } else if writer.is_some() {
            drafting = false;
        } else if drafting && bare.starts_with("Open:") {
            (drafting, ended) = (false, true);
        }
        at += line.len();
    }
    let ends = starts
        .iter()
        .skip(1)
        .map(|(next, _)| next - 1)
        .chain([notes.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|((start, writer), end)| Note {
            writer: writer.to_string(),
            text: notes[*start..end].to_string(),
        })
        .collect()
}

/// The notes and record of `bead` with its unrecorded notes recorded as `writers` cuts them.
/// `None` when every note is recorded already; `Err` when the record describes something else.
fn recorded(
    bead: &Bead,
    writers: impl Fn(&str) -> Vec<Note>,
) -> Result<Option<(String, usize)>, String> {
    let read = record_of(&bead.metadata);
    let from = recorded_from(&bead.notes, read)
        .ok_or_else(|| format!("{}: its writer record does not describe its notes", bead.id))?;
    if from == 0 {
        return Ok(None);
    }
    // Notes written since the record began sit after a newline; what precedes it is converted.
    let unrecorded = if read.is_empty() {
        &bead.notes[..]
    } else {
        &bead.notes[..from - 1]
    };
    let notes = writers(unrecorded);
    let (text, mut record) = join(&notes);
    debug_assert_eq!(text, unrecorded);
    record.push_str(read);
    Ok(Some((record, notes.len())))
}

fn imported(text: &str) -> Vec<Note> {
    vec![Note {
        writer: IMPORTED.to_string(),
        text: text.to_string(),
    }]
}

/// Whether a Skuld request still has a use for its drafts: not DONE nor terminal, or DONE with a
/// draft or replacement neither filed nor declined, or a review or amendment held. A request with no row is
/// living until the store closes it.
fn living(bead: &Bead, state: Option<BeadState>, session: &Session) -> bool {
    match state {
        Some(BeadState::Done) => {
            drafts::draft_dispositions(session, &bead.metadata)
                .iter()
                .any(|(_, d)| *d == Disposition::Unfiled)
                || !drafts::held(session, &bead.metadata).is_empty()
        }
        Some(s) => !s.is_terminal(),
        None => !bead.closed,
    }
}

#[derive(Default)]
struct Plan {
    writes: Vec<Write>,
    requests: usize,
    notes: usize,
    imported: usize,
    imported_requests: Vec<String>,
    unreadable: Vec<String>,
}

fn plan(beads: &[Bead], states: &BTreeMap<String, BeadState>) -> Plan {
    let mut plan = Plan::default();
    for bead in beads {
        let converted = match recorded(bead, pieces) {
            Ok(Some(c)) => c,
            Ok(None) => continue,
            Err(why) => {
                plan.unreadable.push(why);
                continue;
            }
        };
        let session = cut(&bead.notes, &converted.0).map(|_| {
            let mut metadata = bead.metadata.clone();
            metadata.insert(RECORD_KEY.into(), converted.0.clone().into());
            Session::read(&bead.notes, &metadata).unwrap_or_default()
        });
        let keep =
            bead.skuld && session.is_some_and(|s| living(bead, states.get(&bead.id).copied(), &s));
        let record = if keep {
            plan.requests += 1;
            plan.notes += converted.1;
            converted.0
        } else {
            if bead.skuld {
                plan.imported_requests.push(bead.id.clone());
            } else {
                plan.imported += 1;
            }
            match recorded(bead, imported) {
                Ok(Some((record, _))) => record,
                Ok(None) | Err(_) => continue,
            }
        };
        plan.writes.push(Write {
            id: bead.id.clone(),
            notes: bead.notes.clone(),
            read: record_of(&bead.metadata).to_string(),
            record,
        });
    }
    plan.imported_requests.sort();
    plan
}

fn cannot(why: String) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stderr: format!("spira-lc {USE}: cannot tell: {why}\n"),
        ..Default::default()
    }
}

/// The lifecycle state of each of `ids` that has a row.
fn states(m: &mut dyn Machine, ids: &[String]) -> Result<BTreeMap<String, BeadState>, String> {
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(100) {
        let rows = spira_lc::list_pages(&["--ids", &chunk.join(",")], |a| m.call(a))?;
        for row in rows {
            let state = s(&row, "state");
            let state = BeadState::from_str(&state).ok_or_else(|| {
                format!(
                    "{} is in no state known here: {state:?}",
                    s(&row, "bead_id")
                )
            })?;
            out.insert(s(&row, "bead_id"), state);
        }
    }
    Ok(out)
}

/// Exit: 0 every note is recorded · 2 cannot tell · 3 some bead's notes are still unrecorded.
pub fn run(
    args: &[String],
    skuld_label: &str,
    m: &mut dyn Machine,
    store: &mut dyn NoteStore,
) -> Answer {
    if !args.is_empty() {
        return usage(USE);
    }
    let beads = match store.beads(skuld_label) {
        Ok(b) => b,
        Err(e) => return cannot(e),
    };
    let skuld: Vec<String> = beads
        .iter()
        .filter(|b| b.skuld)
        .map(|b| b.id.clone())
        .collect();
    let states = match states(m, &skuld) {
        Ok(s) => s,
        Err(e) => return cannot(e),
    };
    let plan = plan(&beads, &states);
    if let Err(e) = store.record(&plan.writes) {
        return cannot(e);
    }
    let mut unrecorded = plan.unreadable;
    match store.beads(skuld_label) {
        Ok(after) => unrecorded.extend(
            after
                .iter()
                .filter(|b| recorded_from(&b.notes, record_of(&b.metadata)) != Some(0))
                .filter(|b| {
                    !unrecorded
                        .iter()
                        .any(|u| u.starts_with(&format!("{}:", b.id)))
                })
                .map(|b| {
                    format!(
                        "{}: its notes moved while it was converted; run again",
                        b.id
                    )
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => return cannot(e),
    }
    let listed = match plan.imported_requests.is_empty() {
        true => "none".to_string(),
        false => plan.imported_requests.join(" "),
    };
    let mut stdout = format!(
        "{USE}: converted {} Skuld request(s), {} note(s); imported {} other bead(s) as stored; Skuld requests imported as stored: {listed}\n",
        plan.requests, plan.notes, plan.imported
    );
    for why in &unrecorded {
        stdout.push_str(&format!("{USE}: not recorded: {why}\n"));
    }
    Answer::out(
        if unrecorded.is_empty() {
            APPLIED
        } else {
            REFUSED
        },
        stdout,
    )
}

/// The beads database, through the content writer.
pub struct Live;

impl NoteStore for Live {
    fn beads(&mut self, skuld_label: &str) -> Result<Vec<Bead>, String> {
        crate::content_write::noted_beads(skuld_label)
    }

    fn record(&mut self, writes: &[Write]) -> Result<(), String> {
        crate::content_write::record_writers(writes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drafts::notes::{entry, SESSION};
    use drafts::{draft_key, DraftMark};
    use spira_test_id::test_id;

    fn bead(id: &str, notes: &str, marks: &[(String, &str)]) -> Bead {
        Bead {
            id: id.into(),
            closed: false,
            skuld: true,
            notes: notes.into(),
            metadata: marks
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(*v)))
                .collect(),
        }
    }

    fn done(ids: &[&str]) -> BTreeMap<String, BeadState> {
        ids.iter()
            .map(|id| (id.to_string(), BeadState::Done))
            .collect()
    }

    fn writers(record: &str) -> Vec<&str> {
        record
            .split_terminator(';')
            .filter_map(|e| e.splitn(3, ':').nth(2))
            .collect()
    }

    #[test_id(tbu3hkf)]
    #[test]
    fn a_done_request_holding_an_amendment_is_converted_and_one_holding_nothing_imported() {
        let notes = "### Amend sp-a: T\n\nevidence\nReleased by dwarf: asked";
        let held = [(draft_key(DraftMark::Held, "T"), "sp-a")];
        let plan = plan(
            &[bead("sp-held", notes, &held), bead("sp-spent", notes, &[])],
            &done(&["sp-held", "sp-spent"]),
        );
        assert_eq!((plan.requests, plan.notes), (1, 2));
        assert_eq!(writers(&plan.writes[0].record), [SESSION, "dwarf"]);
        assert_eq!(writers(&plan.writes[1].record), [IMPORTED]);
        assert_eq!(plan.imported_requests, ["sp-spent"]);
    }

    #[test_id(t17yr77)]
    #[test]
    fn a_done_request_is_converted_while_its_replacement_is_neither_applied_nor_declined() {
        let notes = "### Replace sp-a: T\n\nwhole body\nOpen: q\nReleased by dwarf: asked";
        let applied = [(draft_key(DraftMark::Filed, "T"), "sp-a")];
        let declined = [(draft_key(DraftMark::Declined, "T"), "no")];
        let plan = plan(
            &[
                bead("sp-open", notes, &[]),
                bead("sp-applied", notes, &applied),
                bead("sp-declined", notes, &declined),
            ],
            &done(&["sp-open", "sp-applied", "sp-declined"]),
        );
        assert_eq!(plan.requests, 1);
        assert_eq!(writers(&plan.writes[0].record), [SESSION, "dwarf"]);
        assert_eq!(plan.imported_requests, ["sp-applied", "sp-declined"]);
    }

    #[test_id(tju4258)]
    #[test]
    fn only_the_notes_older_than_the_record_are_converted() {
        let old = "### Draft: A\n\nbody\nOpen: q\nchatter";
        let notes = format!("{old}\nReleased by dwarf: a new note");
        let mut half = bead("sp-half", &notes, &[]);
        let recorded = entry(old.len() + 1, notes.len() - old.len() - 1, "concierge");
        half.metadata
            .insert(RECORD_KEY.into(), recorded.clone().into());
        let plan = plan(&[half], &BTreeMap::new());
        let write = &plan.writes[0];
        assert!(write.record.ends_with(&recorded), "{}", write.record);
        assert_eq!(writers(&write.record), [SESSION, SESSION, "concierge"]);
        assert_eq!(write.read, recorded);
    }
}
