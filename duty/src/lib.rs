//! `duty`: a thin client of `spira-lc`. It parses the named arguments, refuses what the store
//! should never see, asks the store through `lc`, and prints what it answers.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod instant;
pub mod telemetry;
#[cfg(test)]
mod tests;

use lifecycle::duty::{Condition, CONDITIONS};
use serde_json::Value;

/// One `spira-lc` call: its exit code and text, or why nothing answered.
pub type LcAnswer = Result<(i32, String), String>;

/// What a run printed and the code it exits with.
#[derive(Debug, PartialEq)]
pub struct Done {
    pub code: i32,
    pub out: String,
    pub err: String,
}

pub const OK: i32 = 0;
pub const NO_DUTY: i32 = 1;
pub const BAD_ARGUMENTS: i32 = 2;
pub const REFUSED: i32 = 3;
pub const NO_ANSWER: i32 = 4;

pub const DEFAULT_OWNER: &str = "concierge";

pub const HELP: &str = "duty: what an agent owes, a row in the lifecycle store.

  duty add --text \"<what is owed>\" --by <instant> [--when <condition>[=<arg>]] [--item <id>] [--owner <role>]
      Records a WAITING duty and prints the id the store assigned. --by is required: an RFC 3339
      instant with a zone (2026-12-05T09:00:00-08:00). --owner is a role name, default concierge.
      --when is one of item-state=<STATE> and item-live (both need --item), round-finished=<repo>,
      fleet-idle, release-active=<release>, items-landed=<id,id,...> (DUE once every one is LANDED)
      and ask-answered=<ask-id> (DUE once that ask is closed ANSWERED); the last two take no --item.
  duty list [--owner <role>] [--item <id>] [--state <STATE>] [--overdue] [--limit N] [--after <cursor>] [--json]
      One line per duty: id, owner, state, overdue, condition, deadline, item, text. With no
      --state, the open duties (WAITING and DUE). A line `more: --after <id>` follows a full page.
  duty show --id <id>
  duty change --id <id> [--by <instant>] [--when <condition>[=<arg>]] [--text \"<...>\"]
      A new --when returns the duty to WAITING; a new --by clears its overdue mark.
  duty done --id <id> --did \"<what was done>\"
  duty withdraw --id <id> --reason \"<why it is no longer owed>\"

Exit codes: 0 done; 1 no duty has that id; 2 the arguments are refused; 3 the duty is DONE or
WITHDRAWN and cannot move; 4 the store did not answer.";

fn refuse(code: i32, line: String) -> Done {
    Done {
        code,
        out: String::new(),
        err: format!("duty: {line}"),
    }
}

fn bad(line: String) -> Done {
    refuse(BAD_ARGUMENTS, line)
}

/// Flags of one verb: those that take a value, and those that stand alone.
struct Spec {
    valued: &'static [&'static str],
    bare: &'static [&'static str],
    /// The flag a bare word was probably meant to be.
    word: &'static str,
}

/// The dispatch table: a verb's flags, or `None` for the one that only prints the manual.
const VERBS: &[(&str, Option<Spec>)] = &[
    (
        "add",
        Some(Spec {
            valued: &["--text", "--by", "--when", "--item", "--owner"],
            bare: &[],
            word: "--text",
        }),
    ),
    (
        "list",
        Some(Spec {
            valued: &["--owner", "--item", "--state", "--limit", "--after"],
            bare: &["--overdue", "--json"],
            word: "--owner",
        }),
    ),
    (
        "show",
        Some(Spec {
            valued: &["--id"],
            bare: &[],
            word: "--id",
        }),
    ),
    (
        "change",
        Some(Spec {
            valued: &["--id", "--by", "--when", "--text"],
            bare: &[],
            word: "--id",
        }),
    ),
    (
        "done",
        Some(Spec {
            valued: &["--id", "--did"],
            bare: &[],
            word: "--id",
        }),
    ),
    (
        "withdraw",
        Some(Spec {
            valued: &["--id", "--reason"],
            bare: &[],
            word: "--id",
        }),
    ),
    ("help", None),
];

/// Every top-level verb `duty` dispatches.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    spira_config::verbs::names(VERBS)
}

struct Args {
    values: Vec<(String, String)>,
    bare: Vec<String>,
}

impl Args {
    fn get(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(f, _)| f == flag)
            .map(|(_, v)| v.as_str())
    }
    fn has(&self, flag: &str) -> bool {
        self.bare.iter().any(|b| b == flag)
    }
}

fn parse_flags(verb: &str, spec: &Spec, rest: &[String]) -> Result<Args, Done> {
    let mut args = Args {
        values: Vec::new(),
        bare: Vec::new(),
    };
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if spec.bare.contains(&a.as_str()) {
            args.bare.push(a.clone());
        } else if spec.valued.contains(&a.as_str()) {
            let Some(v) = it
                .next()
                .filter(|v| !spec.valued.contains(&v.as_str()) && !spec.bare.contains(&v.as_str()))
            else {
                return Err(bad(format!("{verb}: {a} needs a value: {a} <value>")));
            };
            if args.get(a).is_some() {
                return Err(bad(format!("{verb}: {a} is given twice; give it once")));
            }
            args.values.push((a.clone(), v.clone()));
        } else if a.starts_with("--") {
            return Err(bad(format!(
                "{verb}: {a} is not a flag of duty {verb}; `duty -h` lists them"
            )));
        } else {
            return Err(bad(format!(
                "{verb}: bare word {a:?}; every argument is named, e.g. {} {a:?}",
                spec.word
            )));
        }
    }
    Ok(args)
}

fn need<'a>(verb: &str, a: &'a Args, flag: &str, shape: &str) -> Result<&'a str, Done> {
    a.get(flag)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| bad(format!("{verb}: {flag} is required: {flag} {shape}")))
}

const BY: &str = "<RFC 3339 instant with a zone>";

fn by(verb: &str, a: &Args) -> Result<Option<i64>, Done> {
    a.get("--by")
        .map(|v| instant::parse(v).ok_or_else(|| bad(format!("{verb}: --by {v:?} is not an instant: --by {BY}, e.g. 2026-12-05T09:00:00-08:00"))))
        .transpose()
}

fn when(verb: &str, a: &Args, item: Option<&str>) -> Result<Option<String>, Done> {
    a.get("--when")
        .map(|w| {
            Condition::parse(w, item)
                .map(|c| c.spec())
                .map_err(|e| bad(format!("{verb}: {e} ({})", CONDITIONS.join(", "))))
        })
        .transpose()
}

/// Runs `argv` (without the program name). `lc` sends one `spira-lc` call and answers its exit
/// code and text, or says why nothing answered.
pub fn run(argv: &[String], lc: &mut dyn FnMut(&[String]) -> LcAnswer) -> Done {
    let Some(verb) = argv.first().map(String::as_str) else {
        return bad("a verb is required: add, list, show, change, done or withdraw; `duty -h` documents them".into());
    };
    let manual = || Done {
        code: OK,
        out: HELP.into(),
        err: String::new(),
    };
    if matches!(verb, "-h" | "--help") {
        return manual();
    }
    let spec = match spira_config::verbs::find(VERBS, verb) {
        Some(Some(spec)) => spec,
        Some(None) => return manual(),
        None => {
            return bad(format!(
                "{verb:?} is not a verb: add, list, show, change, done or withdraw"
            ))
        }
    };
    if argv[1..].iter().any(|a| a == "-h" || a == "--help") {
        return manual();
    }
    let args = match parse_flags(verb, spec, &argv[1..]) {
        Ok(a) => a,
        Err(d) => return d,
    };
    match build(verb, &args) {
        Ok(call) => answer(verb, &args, lc(&call)),
        Err(d) => d,
    }
}

fn build(verb: &str, a: &Args) -> Result<Vec<String>, Done> {
    let s = |v: &str| v.to_string();
    Ok(match verb {
        "add" => {
            let text = need(verb, a, "--text", "\"<what is owed>\"")?;
            if a.get("--by").is_none() {
                return Err(bad("add: --by is required: --by <RFC 3339 instant with a zone>, e.g. 2026-12-05T09:00:00-08:00".into()));
            }
            let deadline = by(verb, a)?.unwrap_or_default();
            let item = a.get("--item");
            let mut call = vec![
                s("create-duty"),
                s("--owner"),
                s(a.get("--owner")
                    .filter(|o| !o.trim().is_empty())
                    .unwrap_or(DEFAULT_OWNER)),
                s("--deadline"),
                deadline.to_string(),
                s("--text"),
                s(text),
            ];
            if let Some(i) = item {
                call.extend([s("--item"), s(i)]);
            }
            if let Some(c) = when(verb, a, item)? {
                call.extend([s("--when"), c]);
            }
            call
        }
        "list" => {
            let mut call = vec![s("list-duties")];
            if let Some(state) = a.get("--state") {
                if !matches!(state, "WAITING" | "DUE" | "DONE" | "WITHDRAWN") {
                    return Err(bad(format!("list: --state {state:?} is not a state: --state WAITING, DUE, DONE or WITHDRAWN")));
                }
            }
            if let Some(n) = a.get("--limit") {
                if n.parse::<usize>().is_err() {
                    return Err(bad(format!(
                        "list: --limit {n:?} is not a number: --limit N"
                    )));
                }
            }
            for flag in ["--owner", "--item", "--state", "--limit", "--after"] {
                if let Some(v) = a.get(flag) {
                    call.extend([s(flag), s(v)]);
                }
            }
            if a.has("--overdue") {
                call.push(s("--overdue"));
            }
            call
        }
        "show" => vec![s("show-duty"), s(need(verb, a, "--id", "<id>")?)],
        "change" => {
            let id = need(verb, a, "--id", "<id>")?;
            let deadline = by(verb, a)?;
            if deadline.is_none() && a.get("--when").is_none() && a.get("--text").is_none() {
                return Err(bad("change: name what changes: --by <instant>, --when <condition> or --text \"<...>\"".into()));
            }
            let mut call = vec![s("change-duty"), s(id)];
            if let Some(d) = deadline {
                call.extend([s("--deadline"), d.to_string()]);
            }
            if let Some(t) = a.get("--text") {
                call.extend([s("--text"), s(t)]);
            }
            if a.get("--when").is_some() {
                // The condition may name the duty's item, which only the store knows.
                call.extend([s("--when"), s(a.get("--when").unwrap_or_default())]);
            }
            call
        }
        "done" => close(verb, a, "done", "--did", "\"<what was done>\"")?,
        _ => close(
            verb,
            a,
            "withdrawn",
            "--reason",
            "\"<why it is no longer owed>\"",
        )?,
    })
}

fn close(verb: &str, a: &Args, exit: &str, flag: &str, shape: &str) -> Result<Vec<String>, Done> {
    let id = need(verb, a, "--id", "<id>")?;
    let words = need(verb, a, flag, shape)?;
    Ok(["close-duty", id, "--exit", exit, "--text", words]
        .map(String::from)
        .to_vec())
}

fn line(d: &Value) -> String {
    let text = |k: &str| d[k].as_str().unwrap_or("-").to_string();
    let deadline = d["deadline"]
        .as_i64()
        .map_or_else(|| "-".into(), instant::utc);
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        text("duty_id"),
        text("owner"),
        text("state"),
        if d["overdue"].as_bool() == Some(true) {
            "overdue"
        } else {
            "-"
        },
        text("condition"),
        deadline,
        text("item"),
        text("text")
    )
}

fn detail(d: &Value) -> String {
    let text = |k: &str| d[k].as_str().unwrap_or("-").to_string();
    let when = |k: &str| d[k].as_i64().map_or_else(|| "-".into(), instant::utc);
    [
        format!("id: {}", text("duty_id")),
        format!("owner: {}", text("owner")),
        format!("state: {}", text("state")),
        format!("overdue: {}", d["overdue"].as_bool() == Some(true)),
        format!("condition: {}", text("condition")),
        format!("deadline: {}", when("deadline")),
        format!("item: {}", text("item")),
        format!("text: {}", text("text")),
        format!("closed_with: {}", text("closed_with")),
        format!("opened: {}", when("opened_at")),
        format!("closed: {}", when("closed_at")),
    ]
    .join("\n")
}

fn answer(verb: &str, a: &Args, reply: LcAnswer) -> Done {
    let (code, text) = match reply {
        Ok(r) => r,
        Err(e) => {
            return refuse(
                NO_ANSWER,
                format!("{verb}: the store did not answer ({e}); try again when `spira-lc` is up"),
            )
        }
    };
    let text = text.trim().to_string();
    let id = a.get("--id").unwrap_or_default();
    match code {
        0 => {}
        1 => {
            return refuse(
                NO_DUTY,
                format!("{verb}: no duty {id:?}; `duty list` shows the ids"),
            )
        }
        3 => {
            return refuse(
                REFUSED,
                format!(
                    "{verb}: {}",
                    text.trim_start_matches("refused: ")
                        .trim_start_matches(&format!("{}: ", store_verb(verb)))
                ),
            )
        }
        2 => return refuse(BAD_ARGUMENTS, format!("{verb}: {text}")),
        n => {
            return refuse(
                NO_ANSWER,
                format!("{verb}: the store answered exit {n}: {text}"),
            )
        }
    }
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return refuse(
            NO_ANSWER,
            format!("{verb}: the store's answer is not JSON: {text}"),
        );
    };
    let out = match verb {
        "add" => v["duty_id"].as_str().unwrap_or_default().to_string(),
        "list" if a.has("--json") => text,
        "list" => {
            let mut lines: Vec<String> = v["duties"]
                .as_array()
                .map(|r| r.iter().map(line).collect())
                .unwrap_or_default();
            if let Some(next) = v["next"].as_str() {
                lines.push(format!("more: --after {next}"));
            }
            lines.join("\n")
        }
        "show" | "change" => detail(&v),
        _ => format!(
            "{} {}",
            v["duty_id"].as_str().unwrap_or_default(),
            v["state"].as_str().unwrap_or_default()
        ),
    };
    Done {
        code: OK,
        out,
        err: String::new(),
    }
}

fn store_verb(verb: &str) -> &'static str {
    match verb {
        "change" => "change-duty",
        _ => "close-duty",
    }
}
