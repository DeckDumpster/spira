//! `dwarf convert-logs`: writes a saga beside every session's raw log that has none, so the
//! shipping pass picks the old session up. Reads logs, writes only new `.saga` files and the
//! shipping pass's `old` list.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::ship_files::sections;
use crate::ship_pass::{DIR, OLD};

const USAGE: &str = "usage: dwarf convert-logs";

const HELP: &str = "\
Write <job>.saga for every <job>.log, and <job>.review-N.saga for every <job>.review-N.jsonl,
that has no saga, from the log by the adapter. Each attempt keeps its mark line, so ship-files
splits the saga as it splits the log. Every such session is added to the shipping pass's `old`
list, converted or not; one that will not convert gets no saga and is shipped as a trimmed log
only. A session with a saga is not touched, so a second run writes nothing. Logs are never
changed or removed.

Prints each log that did not convert with its reason, then the converted and not-converted totals.
Exit 0.";

pub struct Host {
    pub run: PathBuf,
    pub mark: String,
    pub prefix: String,
}

fn is_event(line: &str) -> bool {
    line.starts_with('{')
        && serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["type"].is_string())
}

/// The saga text of a log: each attempt's mark line, then its translated entries.
fn convert(text: &str, mark: &str, marked: bool) -> Result<String, String> {
    let parts = sections(text, mark).map_err(|(l, w)| format!("line {l}: {w}"))?;
    if marked && parts.iter().any(|p| p.0 == 0) {
        return Err("no attempt mark".into());
    }
    let mut out = String::new();
    for (n, _, body) in parts {
        let (head, rest) = if marked {
            body.split_once('\n').unwrap_or((body, ""))
        } else {
            ("", body)
        };
        if !rest.lines().any(is_event) {
            return Err(format!("attempt {n}: no tool event in it"));
        }
        let entries = saga_claude::translate(rest);
        if marked {
            out += head;
            out += "\n";
        }
        out.extend(entries.iter().map(saga::Entry::line));
    }
    Ok(out)
}

/// The sessions whose raw log has no saga: (stem, log file name, has marks).
fn candidates(host: &Host) -> Vec<(String, String, bool)> {
    let mut v: Vec<_> = std::fs::read_dir(&host.run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let (stem, marked) = match f.strip_suffix(".log") {
                Some(s) => (s, true),
                None => (f.strip_suffix(".jsonl")?, false),
            };
            let (id, review) = match stem.split_once(".review-") {
                Some((id, n)) => (id, n.parse::<u32>().is_ok()),
                None => (stem, false),
            };
            let shaped = marked != review && bead::looks_like_bead_id(&host.prefix, id);
            let has_saga = host.run.join(format!("{stem}.saga")).exists();
            (shaped && !has_saga).then(|| (stem.to_string(), f.clone(), marked))
        })
        .collect();
    v.sort();
    v
}

fn write_saga(run: &Path, stem: &str, text: &str) -> Result<(), String> {
    let tmp = run.join(format!(".{stem}.saga.part"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, run.join(format!("{stem}.saga"))).map_err(|e| e.to_string())
}

pub fn run(
    args: &[String],
    host: impl FnOnce() -> Result<Host, String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        let _ = writeln!(out, "{USAGE}\n\n{HELP}");
        return 0;
    }
    if !args.is_empty() {
        let _ = writeln!(err, "dwarf convert-logs: no arguments\n{USAGE}");
        return 2;
    }
    let host = match host() {
        Ok(h) => h,
        Err(why) => {
            let _ = writeln!(err, "dwarf convert-logs: {why}");
            return 1;
        }
    };
    let dir = host.run.join(DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        let _ = writeln!(err, "dwarf convert-logs: {}: {e}", dir.display());
        return 1;
    }
    let listed = crate::ship_pass::load(&dir.join(OLD));
    let (mut converted, mut failed) = (0, 0);
    for (stem, file, marked) in candidates(&host) {
        let result = std::fs::read(host.run.join(&file))
            .map_err(|e| e.to_string())
            .and_then(|b| String::from_utf8(b).map_err(|e| format!("not UTF-8: {e}")))
            .and_then(|t| convert(&t, &host.mark, marked))
            .and_then(|saga| write_saga(&host.run, &stem, &saga));
        match result {
            Ok(()) => converted += 1,
            Err(why) => {
                failed += 1;
                let _ = writeln!(out, "not converted: {file}: {why}");
            }
        }
        if !listed.contains(&stem) && crate::ship_pass::record(&dir.join(OLD), &stem).is_err() {
            let _ = writeln!(
                err,
                "dwarf convert-logs: {file}: cannot list it for shipping"
            );
            return 1;
        }
    }
    let _ = writeln!(out, "converted {converted}, not converted {failed}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "### try";

    #[test_id(tcvl001)]
    #[test]
    fn each_attempt_keeps_its_mark_and_a_log_the_adapter_finds_nothing_in_is_refused() {
        let line = r#"{"type":"system","subtype":"init","session_id":"s","model":"m"}"#;
        let log = format!(
            "{MARK} 1 at=2026-09-15T05:36:08Z\n{line}\n{MARK} 2 at=2026-09-16T00:00:00Z\n{line}\n"
        );
        let saga = convert(&log, MARK, true).unwrap();
        let marks: Vec<_> = saga.lines().filter(|l| l.starts_with(MARK)).collect();
        assert_eq!(
            marks,
            [
                "### try 1 at=2026-09-15T05:36:08Z",
                "### try 2 at=2026-09-16T00:00:00Z"
            ]
        );
        assert!(convert(&format!("{MARK} 1 x\nnot json\n"), MARK, true).is_err());
        assert!(convert(&format!("{MARK} 1 x\n{{\"foo\":1}}\n"), MARK, true).is_err());
        assert!(convert(&format!("{line}\n"), MARK, true).is_err());
    }
}
