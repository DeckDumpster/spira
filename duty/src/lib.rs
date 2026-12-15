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
           [--owed-to operator] [--done-on-grant]
      Records a WAITING duty and prints the id the store assigned. --by is required: an RFC 3339
      instant with a zone (2026-12-05T09:00:00-08:00). --owner is a role name, default concierge.
      --when is one of item-state=<STATE> and item-live (both need --item), round-finished=<repo>,
      fleet-idle, release-active=<release>, items-landed=<id,id,...> (DUE once every one is LANDED)
      and ask-answered=<ask-id> (DUE once that ask is closed ANSWERED); the last two take no --item.
      item-live is DUE once the active release's history names the item; where spira.home_repo_ships_release
      is false, once the item is LANDED.
  duty list [--owner <role>] [--item <id>] [--state <STATE>] [--overdue] [--limit N] [--after <cursor>] [--json]
  duty list --owed [--owner <role>] [--item <id>] [--json]
      Every open duty owed to the operator, oldest first: id, owner, deadline, age, overdue, the
      pending request (or none), text. --json gives the same rows with the age in seconds.
      One line per duty: id, owner, state, overdue, condition, deadline, item, text. With no
      --state, the open duties (WAITING and DUE). A line `more: --after <id>` follows a full page.
  duty show --id <id>
  duty change --id <id> [--by <instant>] [--when <condition>[=<arg>]] [--text \"<...>\"] [--why \"<reason>\"]
      A new --when returns the duty to WAITING; a new --by clears its overdue mark.
  duty change --id <id> --owed-to operator
      Marks the duty owed to the operator. Nothing clears the mark. --done-on-grant implies it.
  duty done --id <id> --did \"<what was done>\" [--why \"<reason>\"]
  duty withdraw --id <id> --reason \"<why it is no longer owed>\" [--why \"<reason>\"]

On a duty owed to the operator, a later --by, a new --when or --text, and withdraw (and done, on a
--done-on-grant duty) need --why and are not applied: the request is put to him in Margin, and his
reply there, whose first word is yes or ok, applies it. Done and an earlier --by apply as ever.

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
            valued: &["--text", "--by", "--when", "--item", "--owner", "--owed-to"],
            bare: &["--done-on-grant"],
            word: "--text",
        }),
    ),
    (
        "list",
        Some(Spec {
            valued: &["--owner", "--item", "--state", "--limit", "--after"],
            bare: &["--overdue", "--owed", "--json"],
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
            valued: &["--id", "--by", "--when", "--text", "--why", "--owed-to"],
            bare: &[],
            word: "--id",
        }),
    ),
    (
        "done",
        Some(Spec {
            valued: &["--id", "--did", "--why"],
            bare: &[],
            word: "--id",
        }),
    ),
    (
        "withdraw",
        Some(Spec {
            valued: &["--id", "--reason", "--why"],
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
    /// A page of `list --owed` is read as raw JSON.
    fn owed_page() -> Args {
        Args {
            values: Vec::new(),
            bare: vec!["--json".into()],
        }
    }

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
        Ok(call) if verb == "list" && args.has("--owed") => owed(&args, call, lc),
        Ok(call) => answer(verb, &args, lc(&call)),
        Err(d) => d,
    }
}

const OWED_PAGE: &str = "500";

/// `list --owed`: every page of the store's owed duties, read to the end.
fn owed(a: &Args, call: Vec<String>, lc: &mut dyn FnMut(&[String]) -> LcAnswer) -> Done {
    let mut rows: Vec<Value> = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut page = call.clone();
        page.extend(["--limit", OWED_PAGE].map(String::from));
        if let Some(a) = &after {
            page.extend(["--after".to_string(), a.clone()]);
        }
        let done = answer("list", &Args::owed_page(), lc(&page));
        if done.code != OK {
            return done;
        }
        let v: Value = serde_json::from_str(&done.out).unwrap_or_default();
        rows.extend(v["duties"].as_array().cloned().unwrap_or_default());
        after = v["next"].as_str().map(String::from);
        if after.is_none() {
            break;
        }
    }
    let out = if a.has("--json") {
        serde_json::json!({ "duties": rows }).to_string()
    } else {
        rows.iter().map(owed_line).collect::<Vec<_>>().join("\n")
    };
    Done {
        code: OK,
        out,
        err: String::new(),
    }
}

/// `2d3h`, `5h12m`, `4m` or `9s`: the two largest units of an age.
fn age(secs: i64) -> String {
    let s = secs.max(0);
    let (d, h, m) = (s / 86_400, s / 3_600 % 24, s / 60 % 60);
    match () {
        _ if d > 0 => format!("{d}d{h}h"),
        _ if h > 0 => format!("{h}h{m}m"),
        _ if m > 0 => format!("{m}m"),
        _ => format!("{s}s"),
    }
}

fn pending_of(d: &Value) -> Option<String> {
    let p = &d["pending"];
    Some(format!("{}: {}", p["id"].as_str()?, p["change"].as_str()?))
}

fn owed_line(d: &Value) -> String {
    let text = |k: &str| d[k].as_str().unwrap_or("-").to_string();
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        text("duty_id"),
        text("owner"),
        d["deadline"]
            .as_i64()
            .map_or_else(|| "-".into(), instant::utc),
        age(d["age"].as_i64().unwrap_or_default()),
        if d["overdue"].as_bool() == Some(true) {
            "overdue"
        } else {
            "-"
        },
        pending_of(d).unwrap_or_else(|| "none".into()),
        text("text")
    )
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
            if let Some(o) = owed_to(verb, a)? {
                call.extend([s("--owed-to"), o]);
            }
            if a.has("--done-on-grant") {
                call.push(s("--done-on-grant"));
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
            if a.has("--owed") {
                if let Some(f) = ["--state", "--limit", "--after"]
                    .into_iter()
                    .find(|f| a.get(f).is_some())
                {
                    return Err(bad(format!(
                        "list: --owed lists every open owed duty; drop {f}"
                    )));
                }
                call.push(s("--owed"));
            }
            call
        }
        "show" => vec![s("show-duty"), s(need(verb, a, "--id", "<id>")?)],
        "change" => {
            let id = need(verb, a, "--id", "<id>")?;
            let deadline = by(verb, a)?;
            let changes =
                deadline.is_some() || a.get("--when").is_some() || a.get("--text").is_some();
            let mark = owed_to(verb, a)?;
            if !changes && mark.is_none() {
                return Err(bad("change: name what changes: --by <instant>, --when <condition>, --text \"<...>\" or --owed-to operator".into()));
            }
            if changes && mark.is_some() {
                return Err(bad("change: give --owed-to on its own".into()));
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
            if let Some(o) = mark {
                call.extend([s("--owed-to"), o]);
            }
            if let Some(w) = a.get("--why") {
                call.extend([s("--why"), s(w)]);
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
    let mut call = ["close-duty", id, "--exit", exit, "--text", words]
        .map(String::from)
        .to_vec();
    if let Some(w) = a.get("--why") {
        call.extend(["--why", w].map(String::from));
    }
    Ok(call)
}

fn owed_to(verb: &str, a: &Args) -> Result<Option<String>, Done> {
    match a.get("--owed-to") {
        None => Ok(None),
        Some("operator") => Ok(Some("operator".into())),
        Some(o) => Err(bad(format!(
            "{verb}: --owed-to {o:?} is not known: --owed-to operator"
        ))),
    }
}

fn line(d: &Value) -> String {
    let text = |k: &str| d[k].as_str().unwrap_or("-").to_string();
    let deadline = d["deadline"]
        .as_i64()
        .map_or_else(|| "-".into(), instant::utc);
    let mut line = format!(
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
    );
    if d["owed_to_operator"].as_bool() == Some(true) {
        line.push_str("\towed");
        if d["done_on_grant"].as_bool() == Some(true) {
            line.push_str(",done-on-grant");
        }
        line.push('\t');
        line.push_str(&pending_of(d).unwrap_or_else(|| "none".into()));
    }
    line
}

fn detail(d: &Value) -> String {
    let text = |k: &str| d[k].as_str().unwrap_or("-").to_string();
    let when = |k: &str| d[k].as_i64().map_or_else(|| "-".into(), instant::utc);
    let mut lines = vec![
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
        format!(
            "owed to operator: {}",
            d["owed_to_operator"].as_bool() == Some(true)
        ),
        format!(
            "done on grant: {}",
            d["done_on_grant"].as_bool() == Some(true)
        ),
    ];
    lines.push(format!(
        "pending request: {}",
        pending_of(d).unwrap_or_else(|| "none".into())
    ));
    for r in d["requests"].as_array().into_iter().flatten() {
        let field = |k: &str| r[k].as_str().unwrap_or("-").to_string();
        lines.push(format!(
            "request {}: {} | {} | why: {} | asked by {} at {} | {}",
            field("id"),
            field("answer"),
            field("change"),
            field("why"),
            field("by"),
            r["at"].as_i64().map_or_else(|| "-".into(), instant::utc),
            field("url"),
        ));
        if r["comment"].is_string() {
            lines.push(format!(
                "  his reply {}: {:?}",
                field("comment"),
                field("words")
            ));
        }
    }
    lines.join("\n")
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
        "show" | "change" if asked_him(&v) => format!(
            "not applied: asked the operator. He will find it at {}\n{}",
            v["pending"]["url"].as_str().unwrap_or("-"),
            detail(&v)
        ),
        "show" | "change" => detail(&v),
        _ if asked_him(&v) => format!(
            "{} {} not applied: asked the operator. He will find it at {}",
            v["duty_id"].as_str().unwrap_or_default(),
            v["state"].as_str().unwrap_or_default(),
            v["pending"]["url"].as_str().unwrap_or("-")
        ),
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

/// Whether this call left a request waiting for him instead of changing the duty.
fn asked_him(v: &Value) -> bool {
    v["asked"].as_bool() == Some(true)
}

fn store_verb(verb: &str) -> &'static str {
    match verb {
        "change" => "change-duty",
        _ => "close-duty",
    }
}
