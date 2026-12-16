//! A rotation followed to its end from outside it: its own log and record are read as they are
//! written, and the cockpit is attached when the record says the new session confirmed.

use std::cell::{Cell, RefCell};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use super::ports::Ctx;
use super::record::{Event, Outcome, Record};
use super::rotate::{rotate, RotateArgs};
use super::status::outcome_word;
use super::up::{self, rotation_unit, UpArgs};

pub const WAIT_KEY: &str = "COCKPIT_ROTATE_WAIT_SECS";

fn length(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// The complete lines written past `at`, which moves past them.
fn lines_since(path: &Path, at: &Cell<u64>) -> Vec<String> {
    let mut read = Vec::new();
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if f.seek(SeekFrom::Start(at.get())).is_err() || f.read_to_end(&mut read).is_err() {
        return Vec::new();
    }
    let whole = read.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    at.set(at.get() + whole as u64);
    String::from_utf8_lossy(&read[..whole])
        .lines()
        .map(str::to_string)
        .collect()
}

/// The end of the first rotation that started among `rows`.
fn end_of(rows: &[Record]) -> Option<(&str, Outcome, &str)> {
    let id = &rows.iter().find(|r| r.event == Event::Start)?.id;
    rows.iter()
        .filter(|r| r.event == Event::End && &r.id == id)
        .find_map(|r| Some((r.id.as_str(), r.outcome?, r.detail.as_str())))
}

pub fn rotate_and_follow(x: &mut Ctx, a: &RotateArgs, caller_tmux: Option<&str>) -> i32 {
    let wait = match x.conf.rotate_wait.parse::<u64>() {
        Ok(s) if s > 0 => Duration::from_secs(s),
        _ => {
            x.term.err(&format!(
                "cockpit-remote rotate: REFUSED: {WAIT_KEY} is {:?}, not a positive number of seconds; set it in {}",
                x.conf.rotate_wait, x.conf.toml
            ));
            return 1;
        }
    };
    let (log, records) = (x.conf.rotation_log(), x.conf.rotation_records());
    let (log_at, records_at) = (Cell::new(length(&log)), Cell::new(length(&records)));
    let code = rotate(x, a);
    if code != 0 || a.dry_run {
        return code;
    }

    let dirs: Vec<_> = [&log, &records]
        .iter()
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    let rows = RefCell::new(Vec::<Record>::new());
    let ended = {
        let term = RefCell::new(&mut *x.term);
        // The record is read before the log: every line written ahead of the end is then shown.
        x.host.events.wait_until(&dirs, wait, &|| {
            rows.borrow_mut().extend(
                lines_since(&records, &records_at)
                    .iter()
                    .filter_map(|l| serde_json::from_str(l).ok()),
            );
            let done = end_of(&rows.borrow()).is_some();
            for line in lines_since(&log, &log_at) {
                term.borrow_mut().out(&line);
            }
            done
        })
    };
    let rows = rows.into_inner();
    let Some((id, outcome, detail)) = end_of(&rows).filter(|_| ended) else {
        x.term.err(&format!(
            "cockpit-remote rotate: waited {} s for the rotation in {} to write its end to {}, and it has not; its progress is in {}. `cockpit-remote status` says where it stands, and `cockpit-remote` attaches once it has ended",
            wait.as_secs(),
            rotation_unit(),
            records.display(),
            log.display()
        ));
        return 1;
    };
    let said = format!("rotation {id} ended: {}", outcome_word(outcome));
    if outcome != Outcome::Confirmed {
        x.term.err(&format!(
            "cockpit-remote rotate: {said}: {detail}; `cockpit-remote` attaches to what is there"
        ));
        return 1;
    }
    x.term.out(&format!("{said} ({detail})"));
    up::attach(x, &UpArgs::default(), caller_tmux)
}
