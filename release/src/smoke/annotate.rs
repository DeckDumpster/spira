//! The GitHub `::error::` annotations for a failed smoke log: one per FAIL record.

fn starts_record(l: &str) -> bool {
    l.starts_with("  FAIL  ")
}

fn ends_record(l: &str) -> bool {
    starts_record(l)
        || l.starts_with("  ok    ")
        || l.split_once(" passed, ").is_some_and(|(p, f)| {
            p.parse::<u32>().is_ok()
                && f.strip_suffix(" failed")
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        })
}

/// Each FAIL line with the output lines printed under it, up to the next record or the count.
pub fn fail_records(log: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut open = false;
    for l in log.lines() {
        if starts_record(l) {
            out.push(l.to_string());
            open = true;
        } else if ends_record(l) {
            open = false;
        } else if open {
            if let Some(r) = out.last_mut() {
                r.push('\n');
                r.push_str(l);
            }
        }
    }
    for r in &mut out {
        r.truncate(r.trim_end().len());
    }
    out
}

fn escape(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub fn annotations(log: &str) -> Vec<String> {
    fail_records(log)
        .iter()
        .map(|r| format!("::error::{}", escape(r)))
        .collect()
}

pub fn main(argv: &[String]) -> u8 {
    let [path] = argv else {
        eprintln!("usage: release smoke-annotate <log>");
        return 2;
    };
    match std::fs::read_to_string(path) {
        Ok(log) => {
            for a in annotations(&log) {
                println!("{a}");
            }
            0
        }
        Err(e) => {
            eprintln!("release smoke-annotate: cannot read {path}: {e}");
            2
        }
    }
}
