//! `dwarf ship-files`: a session's saga and raw log, scrubbed and trimmed, as the two files that
//! are uploaded. Reads the run folder and writes only under `--out`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
use spira_config::redact::redact_line;

const USAGE: &str = "usage: dwarf ship-files --bead <id> --out <dir>";

const HELP: &str = "\
Write the upload files of every session of an item: for each attempt <bead>.attempt-N, and for each
reviewer <bead>.review-N, <session>.saga.zst (the saga, whole) and <session>.raw.zst (the raw log
without tool results, streaming fragments, progress ticks and lines that are not JSON), both with credentials masked as
`dwarf transcript` masks them. An attempt with a log and no saga yields the raw file only. A file
that cannot be scrubbed yields no output file. Inputs are never changed.

  --bead <id>  the item whose files in the run folder are read (required)
  --out <dir>  where the .zst files go, made if absent (required)
  -h, --help   this text

Exit 0 every file written; 1 some file could not be scrubbed or written, each named; 2 usage.";

const LEVEL: i32 = 19;

pub struct Host {
    pub run: PathBuf,
    pub mark: String,
    pub prefix: String,
}

fn mask_value(v: &mut Value) -> bool {
    match v {
        Value::String(s) => {
            let m = redact_line(s);
            let changed = m != *s;
            *s = m;
            changed
        }
        Value::Array(a) => a.iter_mut().fold(false, |c, x| mask_value(x) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| mask_value(x) | c),
        _ => false,
    }
}

/// The line parsed, and the line with every string value masked; a line nothing was masked in
/// comes back as it was.
fn scrub_json(line: &str) -> Result<(Value, String), String> {
    let mut v: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    if mask_value(&mut v) {
        let s = serde_json::to_string(&v).map_err(|e| e.to_string())?;
        Ok((v, s))
    } else {
        Ok((v, line.to_string()))
    }
}

fn kept_in_raw(v: &Value) -> bool {
    match v["type"].as_str() {
        Some("result") => true,
        Some("system") => v["subtype"]
            .as_str()
            .is_some_and(|s| s == "init" || s.starts_with("hook_")),
        Some("assistant") => v["message"]["content"]
            .as_array()
            .is_some_and(|b| b.iter().any(|b| b["type"] == "thinking")),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Saga,
    Raw,
}

/// `text` with every line masked, and for `Raw` only the lines worth keeping. A mark line is
/// masked as text. A line that is not JSON is dropped from `Raw`, and counted; in `Saga` it is `Err`.
fn scrub(
    text: &str,
    part: Part,
    mark: &str,
    first_line: usize,
) -> Result<(String, usize), (usize, String)> {
    let mut dropped = 0;
    let mut out = String::with_capacity(text.len() / 2);
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let nl = &line[body.len()..];
        if body.starts_with(mark) {
            out.push_str(&redact_line(body));
            out.push_str(nl);
            continue;
        }
        let (v, masked) = match scrub_json(body) {
            Ok(p) => p,
            Err(_) if part == Part::Raw => {
                dropped += 1;
                continue;
            }
            Err(e) => return Err((first_line + i, e)),
        };
        if part == Part::Saga || kept_in_raw(&v) {
            out.push_str(&masked);
            out.push_str(nl);
        }
    }
    Ok((out, dropped))
}

/// The attempts of a file as (number, first line, text). A file with no mark is one session,
/// numbered 0.
pub(crate) type Section<'a> = (u32, usize, &'a str);

pub(crate) fn sections<'a>(text: &'a str, mark: &str) -> Result<Vec<Section<'a>>, (usize, String)> {
    let mut starts = vec![];
    let mut off = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if let Some(rest) = line.strip_prefix(mark) {
            let n = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .ok_or((i + 1, "mark line without an attempt number".to_string()))?;
            starts.push((n, i + 1, off));
        }
        off += line.len();
    }
    match starts.first() {
        None => return Ok(vec![(0, 1, text)]),
        Some(s) if s.2 > 0 => return Err((1, "lines before the first attempt mark".into())),
        _ => {}
    }
    let mut ends: Vec<usize> = starts.iter().skip(1).map(|s| s.2).collect();
    ends.push(text.len());
    Ok(starts
        .iter()
        .zip(ends)
        .map(|(&(n, l, a), b)| (n, l, &text[a..b]))
        .collect())
}

fn read_text(path: &Path) -> Result<Option<String>, String> {
    match crate::ship_pass::read(path) {
        Ok(b) => String::from_utf8(b)
            .map(Some)
            .map_err(|e| format!("not UTF-8: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write_part(dir: &Path, name: &str, text: &str) -> Result<(PathBuf, String), String> {
    let bytes = zstd::encode_all(text.as_bytes(), LEVEL).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{name}.part"));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{name}: {e}"))?;
    Ok((tmp, name.to_string()))
}

/// One input file turned into one output per attempt, named by `name(attempt)`. Everything is
/// scrubbed before anything is written, so a file that fails leaves no output.
fn ship(
    input: &Path,
    part: Part,
    mark: &str,
    out: &Path,
    name: impl Fn(u32) -> String,
) -> Result<(usize, usize), (bool, String)> {
    let Some(text) = read_text(input).map_err(|e| (false, format!("{}: {e}", input.display())))?
    else {
        return Ok((0, 0));
    };
    let at = |l: usize, why: String| (true, format!("{}:{l}: {why}", input.display()));
    let (mut done, mut dropped) = (vec![], 0);
    for (n, line, body) in sections(&text, mark).map_err(|(l, w)| at(l, w))? {
        let (scrubbed, d) = scrub(body, part, mark, line).map_err(|(l, w)| at(l, w))?;
        dropped += d;
        done.push((name(n), scrubbed));
    }
    let parts = done
        .iter()
        .map(|(file, text)| write_part(out, file, text))
        .collect::<Result<Vec<_>, _>>();
    let parts = parts.map_err(|e| (false, format!("{}: {e}", input.display())))?;
    for (tmp, file) in &parts {
        std::fs::rename(tmp, out.join(file))
            .map_err(|e| (false, format!("{}: {file}: {e}", input.display())))?;
    }
    Ok((done.len(), dropped))
}

fn parse(args: &[String]) -> Result<(&str, &str), String> {
    let (mut bead, mut out) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bead" => bead = Some(it.next().ok_or("--bead needs an id")?.as_str()),
            "--out" => out = Some(it.next().ok_or("--out needs a directory")?.as_str()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok((
        bead.ok_or("--bead <id> is required")?,
        out.ok_or("--out <dir> is required")?,
    ))
}

/// The numbers N of the reviewer sessions `<bead>.review-N.saga` and `.jsonl`.
fn reviews(run: &Path, bead: &str) -> Vec<u32> {
    let head = format!("{bead}.review-");
    let mut n: Vec<u32> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let (num, ext) = f.strip_prefix(&head)?.split_once('.')?;
            matches!(ext, "saga" | "jsonl").then(|| num.parse().ok())?
        })
        .collect();
    n.sort_unstable();
    n.dedup();
    n
}

/// An input that yielded no output: the scrubber refused its content, or could not read or write.
pub(crate) struct Fault {
    /// The input's name in the run folder; empty when the output directory itself failed.
    pub file: String,
    pub refused: bool,
    pub why: String,
}

/// What `produce` did: files written, non-JSON raw-log lines dropped, and each fault.
pub(crate) struct Produced {
    pub written: usize,
    pub dropped: usize,
    pub faults: Vec<Fault>,
}

/// Writes every session file of `bead` under `dest`.
pub(crate) fn produce(host: &Host, bead: &str, dest: &Path) -> Produced {
    if let Err(e) = std::fs::create_dir_all(dest) {
        let why = format!("{}: {e}", dest.display());
        return Produced {
            written: 0,
            dropped: 0,
            faults: vec![Fault {
                file: String::new(),
                refused: false,
                why,
            }],
        };
    }
    let run = &spira_config::history::home(&host.run, bead);
    // An `@` in an output name stands for the attempt number.
    let mut sessions = vec![(bead.to_string(), format!("{bead}.attempt-@"), "log")];
    for r in reviews(run, bead) {
        let stem = format!("{bead}.review-{r}");
        sessions.push((stem.clone(), stem, "jsonl"));
    }
    let mut jobs = vec![];
    for (file, stem, raw) in &sessions {
        jobs.push((
            format!("{file}.saga"),
            Part::Saga,
            format!("{stem}.saga.zst"),
        ));
        jobs.push((
            format!("{file}.{raw}"),
            Part::Raw,
            format!("{stem}.raw.zst"),
        ));
    }
    let (mut faults, mut written, mut dropped) = (vec![], 0, 0);
    for (file, part, name) in &jobs {
        let input = run.join(file);
        match ship(&input, *part, &host.mark, dest, |n| {
            name.replace('@', &n.to_string())
        }) {
            Ok((k, d)) => {
                written += k;
                dropped += d;
            }
            Err((refused, why)) => faults.push(Fault {
                file: file.clone(),
                refused,
                why,
            }),
        }
    }
    Produced {
        written,
        dropped,
        faults,
    }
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
    let (bead, dest) = match parse(args) {
        Ok(p) => p,
        Err(why) => {
            let _ = writeln!(err, "dwarf ship-files: {why}\n{USAGE}");
            return 2;
        }
    };
    let host = match host() {
        Ok(h) => h,
        Err(why) => {
            let _ = writeln!(err, "dwarf ship-files: {why}");
            return 1;
        }
    };
    if !bead::looks_like_bead_id(&host.prefix, bead) {
        let _ = writeln!(
            err,
            "dwarf ship-files: --bead {bead:?} is not a bead id\n{USAGE}"
        );
        return 2;
    }
    let dest = Path::new(dest);
    let Produced {
        written,
        dropped,
        faults,
    } = produce(&host, bead, dest);
    for f in &faults {
        let _ = writeln!(err, "dwarf ship-files: not scrubbed, no output: {}", f.why);
    }
    let _ = writeln!(out, "{written} files written to {}", dest.display());
    if dropped > 0 {
        let _ = writeln!(
            out,
            "{dropped} lines that are not JSON dropped from raw logs"
        );
    }
    i32::from(!faults.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "=== spira attempt";

    #[test_id(thks1i6)]
    #[test]
    fn a_planted_credential_is_masked_the_way_transcript_masks_it_and_the_line_stays_json() {
        let planted = "ghp_0123456789abcdefghij";
        let line = format!(r#"{{"a":"{planted}","t":"run {planted} now"}}"#);
        let (v, s) = scrub_json(&line).unwrap();
        assert!(!s.contains(planted), "{s}");
        assert_eq!(v["a"], "***");
        assert_eq!(v["t"], "run *** now");
        assert!(serde_json::from_str::<Value>(&s).is_ok());
    }

    #[test_id(t25cgzh)]
    #[test]
    fn a_line_with_no_credential_keeps_its_bytes() {
        let line = r#"{"a":  "xé",  "b":1}"#;
        assert_eq!(scrub_json(line).unwrap().1, line);
    }

    #[test_id(tbryuip)]
    #[test]
    fn the_raw_log_keeps_thinking_fences_and_the_ends_and_nothing_else() {
        let kept = [
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"system","subtype":"hook_started"}"#,
            r#"{"type":"system","subtype":"hook_response"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"}]}}"#,
            r#"{"type":"result","subtype":"success"}"#,
        ];
        let dropped = [
            r#"{"type":"stream_event","event":{}}"#,
            r#"{"type":"tool_progress"}"#,
            r#"{"type":"system","subtype":"status"}"#,
            r#"{"type":"system","subtype":"thinking_tokens"}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#,
        ];
        let text: String = kept
            .iter()
            .chain(&dropped)
            .map(|l| format!("{l}\n"))
            .collect();
        let got = scrub(&format!("{MARK} 1 x\n{text}"), Part::Raw, MARK, 1)
            .unwrap()
            .0;
        let want: String = std::iter::once(format!("{MARK} 1 x\n"))
            .chain(kept.iter().map(|l| format!("{l}\n")))
            .collect();
        assert_eq!(got, want);
    }

    #[test_id(t8n4k0n)]
    #[test]
    fn a_line_that_is_not_json_refuses_a_saga_and_is_dropped_and_counted_from_a_raw_log() {
        let text = format!("{MARK} 1\n{{}}\nnope ghp_0123456789abcdefghij\n");
        assert_eq!(scrub(&text, Part::Saga, MARK, 1).unwrap_err().0, 3);
        let (got, dropped) = scrub(&text, Part::Raw, MARK, 1).unwrap();
        assert_eq!((got.as_str(), dropped), ("=== spira attempt 1\n", 1));
    }

    #[test_id(tynaapd)]
    #[test]
    fn attempts_are_split_at_their_marks() {
        let t = format!("{MARK} 1 a\nx\n{MARK} 2 b\ny\n");
        assert_eq!(
            sections(&t, MARK).unwrap(),
            vec![
                (1, 1, "=== spira attempt 1 a\nx\n"),
                (2, 3, "=== spira attempt 2 b\ny\n")
            ]
        );
        assert_eq!(
            sections("x\n=== spira attempt 1\n", MARK),
            Err((1, "lines before the first attempt mark".to_string()))
        );
    }
}
