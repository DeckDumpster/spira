//! `design-review`: one brain design page as one document of one Margin collection, a new version per revision.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use margin_client::{Doc, Margin};
use runtime::ports::Clock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spira_config::fact_kind::REVIEW_SEEN;
use spira_pub::review::{self, Say};
use spira_store::lc_call::LcClient;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

pub struct Ports {
    pub run_dir: PathBuf,
    pub wiki: PathBuf,
    pub margin: Box<dyn Margin>,
    pub clock: Box<dyn Clock>,
    pub stdin: String,
    /// Where `review/<key>` is said.
    pub say: Say,
    /// The store holding the last comment seen on each review; a verb that needs none runs without.
    pub store: Result<LcClient, String>,
    /// The windows an approval's duties run from; read only when a verb opens them.
    pub windows: Result<Windows, String>,
}

/// Seconds after an approval that its file duty and its land duty fall due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Windows {
    pub file_secs: u64,
    pub land_secs: u64,
}

impl Windows {
    pub fn configured(cfg: impl Fn(&str) -> Result<String, String>) -> Result<Windows, String> {
        let secs = |key: &str| {
            cfg(key)?
                .trim()
                .parse::<u64>()
                .map_err(|e| format!("{key}: {e}"))
        };
        Ok(Windows {
            file_secs: secs("SPIRA_DESIGN_FILE_WITHIN_SECS")?,
            land_secs: secs("SPIRA_DESIGN_LAND_WITHIN_SECS")?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub page: String,
    /// `doc` or `margin`.
    #[serde(default = "margin_surface")]
    pub surface: String,
    #[serde(default)]
    pub ask: String,
    /// Empty for a doc review, as `document` is.
    pub collection: String,
    pub document: String,
    pub version: u64,
    pub url: String,
    pub sha256: String,
    /// `open` or `closed`.
    pub state: String,
    pub posted_at_ms: u64,
}

fn margin_surface() -> String {
    review::MARGIN.into()
}

const HELP: &str = "design-review — put a brain design page in front of the operator and say what became of it on review/<key>\n\n  post    --page <path under the wiki>   post the page to Margin (cover note on stdin the first time), or its new text as a new version\n  post    --page <path> --doc <link>     open it for review in a claude.ai doc (the ask on stdin the first time)\n  reply   --page <path> --thread <id>    answer a Margin thread with stdin\n  comment --page <path> --id <comment> --author <who> --anchor <text>   publish a comment read off the review (comment on stdin)\n  seen    --page <path>                  the last comment recorded for the review, or none\n  verdict --page <path> --approved|--closed [--last-comment <id>|--no-comments]   execute the verdict; a doc review needs the comment read\n  owe     --page <path>                  open the file and land duties for a page already approved\n  close   --page <path>                  close a Margin review\n  status                                 one line per posted page\n";

/// A page's review id: its topic `review/<key>` and its record's file name.
pub fn key(page: &str) -> String {
    page.replace('/', "__")
}

pub fn root(run_dir: &Path) -> PathBuf {
    run_dir.join("design-review")
}

fn record_path(run_dir: &Path, page: &str) -> PathBuf {
    root(run_dir).join(format!("{}.json", key(page)))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("record path has no parent")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("renaming {}: {e}", tmp.display()))
}

fn load(run_dir: &Path, page: &str) -> Result<Option<Record>, String> {
    let path = record_path(run_dir, page);
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn save(run_dir: &Path, r: &Record) -> Result<(), String> {
    let text = serde_json::to_string_pretty(r).map_err(|e| e.to_string())?;
    write_atomic(&record_path(run_dir, &r.page), text.as_bytes())
}

pub fn all(run_dir: &Path) -> Result<Vec<Record>, String> {
    let mut files: Vec<PathBuf> = match std::fs::read_dir(root(run_dir)) {
        Ok(e) => e
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("reading {}: {e}", root(run_dir).display())),
    };
    files.sort();
    files
        .iter()
        .map(|p| {
            serde_json::from_str(
                &std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?,
            )
            .map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect()
}

/// The design record whose collection is `id`, a closed one included.
pub fn by_collection(run_dir: &Path, id: &str) -> Option<Record> {
    all(run_dir).ok()?.into_iter().find(|r| r.collection == id)
}

fn sha_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn out(stdout: String) -> Outcome {
    Outcome {
        code: 0,
        stdout,
        stderr: String::new(),
    }
}

fn refuse(code: i32, msg: &str) -> Outcome {
    Outcome {
        code,
        stdout: String::new(),
        stderr: format!("design-review: {msg}\n"),
    }
}

type Flags = std::collections::BTreeMap<String, String>;

fn flags(verb: &str, argv: &[String], valued: &[&str], bare: &[&str]) -> Result<Flags, String> {
    let mut values = std::collections::BTreeMap::new();
    let mut it = argv.iter().skip(1);
    while let Some(a) = it.next() {
        if valued.contains(&a.as_str()) {
            values.insert(
                a.clone(),
                it.next().ok_or(format!("{a} needs a value"))?.clone(),
            );
        } else if bare.contains(&a.as_str()) {
            values.insert(a.clone(), String::new());
        } else if a.starts_with('-') {
            return Err(format!(
                "unknown flag `{a}` for `design-review {verb}` (see -h)"
            ));
        } else {
            return Err(format!(
                "positional argument `{a}` is not accepted; name it: `--page {a}`"
            ));
        }
    }
    Ok(values)
}

fn page_file(wiki: &Path, page: &str) -> Result<PathBuf, Outcome> {
    let p = Path::new(page);
    let clean = p.components().all(|c| matches!(c, Component::Normal(_)));
    if !clean || !p.starts_with("wiki") || p.components().count() < 2 {
        return Err(refuse(
            2,
            &format!("{page} is not a page under wiki/ of the wiki"),
        ));
    }
    let file = wiki.join(p);
    if !file.is_file() {
        return Err(refuse(
            2,
            &format!("{page}: no such file at {}", file.display()),
        ));
    }
    Ok(file)
}

fn title_of(page: &str, text: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            Path::new(page)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| page.to_string())
        })
}

type Verb = fn(&[String], &Ports) -> Result<Outcome, String>;

const VERBS: &[(&str, Verb)] = &[
    ("post", |argv, ports| {
        flags("post", argv, &["--page", "--doc"], &[])
            .map(|f| post(f.get("--page"), f.get("--doc"), ports))
    }),
    ("reply", |argv, ports| {
        flags("reply", argv, &["--page", "--thread"], &[])
            .map(|f| reply(f.get("--page"), f.get("--thread"), ports))
    }),
    ("comment", |argv, ports| {
        flags(
            "comment",
            argv,
            &["--page", "--id", "--author", "--anchor"],
            &[],
        )
        .map(|f| comment(&f, ports))
    }),
    ("seen", |argv, ports| {
        flags("seen", argv, &["--page"], &[]).map(|f| seen(f.get("--page"), ports))
    }),
    ("verdict", |argv, ports| {
        flags(
            "verdict",
            argv,
            &["--page", "--last-comment"],
            &["--approved", "--closed", "--no-comments"],
        )
        .map(|f| verdict(&f, ports))
    }),
    ("owe", |argv, ports| {
        flags("owe", argv, &["--page"], &[]).map(|f| owe(f.get("--page"), ports))
    }),
    ("close", |argv, ports| {
        flags("close", argv, &["--page"], &[]).map(|f| close(f.get("--page"), ports))
    }),
    ("status", |argv, ports| {
        flags("status", argv, &[], &[]).map(|_| status(ports))
    }),
];

/// Every top-level verb `design-review` dispatches.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    spira_config::verbs::names(VERBS)
}

pub fn run(argv: &[String], ports: &Ports) -> Outcome {
    let listed = || verbs().collect::<Vec<_>>().join(", ");
    let result = match argv.first().map(String::as_str) {
        Some("-h" | "--help") => return out(HELP.to_string()),
        Some(verb) => match spira_config::verbs::find(VERBS, verb) {
            Some(serve) => serve(argv, ports),
            None => Err(format!(
                "unknown command `{verb}`; the commands are {} (see -h)",
                listed()
            )),
        },
        None => Err(format!("no command; use one of {} (see -h)", listed())),
    };
    result.unwrap_or_else(|e| refuse(2, &e))
}

/// Saves a posted review and says it opened. The post stands when the broker does not take it,
/// and the same post says it again.
fn opened(r: &Record, said: String, ports: &Ports) -> Outcome {
    if let Err(e) = save(&ports.run_dir, r) {
        return refuse(1, &e);
    }
    let topic = review::topic(&key(&r.page));
    match (ports.say)(&topic, &review::opened(&r.surface, &r.url, &r.ask)) {
        Ok(()) => out(said),
        Err(e) => Outcome {
            stdout: said,
            ..refuse(
                1,
                &format!("posted, but {topic} was not published: {e}; run the same post again"),
            )
        },
    }
}

/// The ask given on stdin, else the one the open review already carries.
fn ask_of(ports: &Ports, held: &str) -> String {
    match ports.stdin.trim() {
        "" => held.to_string(),
        given => given.to_string(),
    }
}

fn post(page: Option<&String>, doc: Option<&String>, ports: &Ports) -> Outcome {
    let Some(page) = page else {
        return refuse(2, "--page <path under the wiki> is required");
    };
    let file = match page_file(&ports.wiki, page) {
        Ok(f) => f,
        Err(o) => return o,
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) => return refuse(2, &format!("{}: {e}", file.display())),
    };
    let record = match load(&ports.run_dir, page) {
        Ok(r) => r,
        Err(e) => return refuse(1, &e),
    };
    let surface = if doc.is_some() {
        review::DOC
    } else {
        review::MARGIN
    };
    let open = record.filter(|r| r.state == "open");
    if let Some(r) = open.as_ref().filter(|r| r.surface != surface) {
        return refuse(
            2,
            &format!(
                "{page} is open as a {} review; give it its verdict before posting it as a {surface} one",
                r.surface
            ),
        );
    }
    let sha = sha_hex(&text);
    if let Some(link) = doc {
        let ask = ask_of(ports, open.as_ref().map_or("", |r| r.ask.as_str()));
        if link.trim().is_empty() {
            return refuse(2, "--doc needs the doc's link");
        }
        if ask.is_empty() {
            return refuse(2, "the ask is empty; give it on stdin");
        }
        let r = Record {
            page: page.clone(),
            surface: surface.into(),
            ask,
            collection: String::new(),
            document: String::new(),
            version: open.map_or(1, |r| r.version),
            url: link.trim().to_string(),
            sha256: sha,
            state: "open".into(),
            posted_at_ms: ports.clock.now_ms(),
        };
        return opened(&r, format!("{}\n", r.url), ports);
    }
    match open {
        Some(r) if r.sha256 == sha => {
            let said = format!("{}\n", r.url);
            opened(&r, said, ports)
        }
        Some(r) => {
            let version = match ports.margin.post_version(&r.document, &text) {
                Ok(v) => v,
                Err(e) => return refuse(1, &e),
            };
            let next = Record {
                version,
                sha256: sha,
                ask: ask_of(ports, &r.ask),
                posted_at_ms: ports.clock.now_ms(),
                ..r
            };
            let said = format!("{} version {version}\n", next.url);
            opened(&next, said, ports)
        }
        None => {
            if ports.stdin.trim().is_empty() {
                return refuse(2, "the cover note is empty; give it on stdin");
            }
            let doc = Doc {
                path: page.clone(),
                kind: "prose".into(),
                text,
            };
            let c = match ports.margin.post_collection(
                &title_of(page, &doc.text),
                &ports.stdin,
                &[doc],
                None,
            ) {
                Ok(c) => c,
                Err(e) => return refuse(1, &e),
            };
            let info = match ports.margin.collection(&c.id) {
                Ok(i) => i,
                Err(e) => return refuse(1, &e),
            };
            let Some(d) = info.documents.first() else {
                return refuse(1, "the reader returned a collection with no document");
            };
            let r = Record {
                page: page.clone(),
                surface: surface.into(),
                ask: ports.stdin.trim().to_string(),
                collection: c.id,
                document: d.id.clone(),
                version: d.version,
                url: c.url,
                sha256: sha,
                state: "open".into(),
                posted_at_ms: ports.clock.now_ms(),
            };
            let said = format!("{}\n", r.url);
            opened(&r, said, ports)
        }
    }
}

/// The store key of a review's comments: another doc of the same page starts its own.
fn seen_key(r: &Record) -> String {
    let doc: String = sha_hex(&r.url).chars().take(8).collect();
    format!("review:{}:{doc}", key(&r.page).replace(',', "-"))
}

/// The longest comment id a store read gives back whole.
const ID_MAX: usize = 120;

fn store_call(ports: &Ports, argv: &[&str]) -> Result<String, String> {
    let store = ports.store.as_ref().map_err(Clone::clone)?;
    let reply = store.call(argv).map_err(String::from)?;
    if reply.code != 0 {
        return Err(format!(
            "the store refused (exit {}): {}{}",
            reply.code, reply.out, reply.err
        ));
    }
    Ok(reply.out)
}

/// The last comment recorded as read off this review.
fn last_seen(r: &Record, ports: &Ports) -> Result<Option<String>, String> {
    let argv = [
        "fact",
        "list",
        "--ids",
        &seen_key(r),
        "--kinds",
        REVIEW_SEEN.as_str(),
    ];
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&store_call(ports, &argv)?).map_err(|e| format!("fact list: {e}"))?;
    Ok(rows
        .last()
        .and_then(|f| f["new_value"].as_str())
        .map(str::to_string))
}

fn open_review(page: Option<&String>, ports: &Ports) -> Result<Record, Outcome> {
    let r = recorded(page, ports)?;
    if r.state != "open" {
        return Err(refuse(
            2,
            &format!("{} has no open review; its last one is {}", r.page, r.state),
        ));
    }
    Ok(r)
}

fn comment(f: &Flags, ports: &Ports) -> Outcome {
    let need = |name: &str| f.get(name).map(|v| v.trim()).filter(|v| !v.is_empty());
    let (Some(id), Some(author), Some(anchor)) = (need("--id"), need("--author"), need("--anchor"))
    else {
        return refuse(
            2,
            "--id, --author and --anchor (the text commented on) are required",
        );
    };
    if id.chars().count() > ID_MAX || id.chars().any(char::is_control) {
        return refuse(
            2,
            &format!("--id is one line of at most {ID_MAX} characters"),
        );
    }
    if ports.stdin.trim().is_empty() {
        return refuse(2, "the comment is empty; give its text on stdin");
    }
    let r = match open_review(f.get("--page"), ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    let c = review::Comment {
        id,
        author,
        anchor,
        comment: &ports.stdin,
    };
    let topic = review::topic(&key(&r.page));
    // Said before it is recorded: a comment on record is one that was published.
    if let Err(e) = (ports.say)(&topic, &review::comment(&r.surface, &r.url, &c, &[])) {
        return refuse(1, &format!("{topic} was not published: {e}"));
    }
    let record = [
        "fact",
        "add",
        &seen_key(&r),
        "--kind",
        REVIEW_SEEN.as_str(),
        "--actor",
        "concierge",
        "--cause",
        id,
    ];
    match store_call(ports, &record) {
        Ok(_) => out(String::new()),
        Err(e) => refuse(1, &format!("published, but not recorded as seen: {e}")),
    }
}

fn seen(page: Option<&String>, ports: &Ports) -> Outcome {
    let r = match recorded(page, ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    match last_seen(&r, ports) {
        Ok(last) => out(format!("{}\n", last.as_deref().unwrap_or("none"))),
        Err(e) => refuse(1, &e),
    }
}

/// The comment read a verdict on a doc review states, held against the store's record of it.
/// Answers the last comment read, or `none`.
fn comment_read(r: &Record, f: &Flags, ports: &Ports) -> Result<String, Outcome> {
    let claimed = match (f.get("--last-comment"), f.contains_key("--no-comments")) {
        (Some(id), false) => Some(id.trim().to_string()),
        (None, true) => None,
        _ => {
            return Err(refuse(
                2,
                &format!(
                    "a verdict on a doc review needs the read of its comments: read the doc and every comment on it, publish each new one (design-review comment --page {} --id <id> --author <who> --anchor <text>), then pass --last-comment <id>, or --no-comments when the doc has none",
                    r.page
                ),
            ))
        }
    };
    let held = last_seen(r, ports).map_err(|e| refuse(1, &e))?;
    if claimed != held {
        let held = held.map_or("no comment".to_string(), |h| format!("comment {h}"));
        let claimed = claimed.map_or("no comment".to_string(), |c| format!("comment {c}"));
        return Err(refuse(
            2,
            &format!(
                "the read is not recorded: this verdict read through {claimed}, the store records {held} on {}; publish each comment read with design-review comment, the last one last",
                r.page
            ),
        ));
    }
    Ok(claimed.unwrap_or_else(|| "none".into()))
}

fn verdict(f: &Flags, ports: &Ports) -> Outcome {
    let kind = match (f.contains_key("--approved"), f.contains_key("--closed")) {
        (true, false) => review::APPROVED,
        (false, true) => review::CLOSED,
        _ => return refuse(2, "give exactly one of --approved and --closed"),
    };
    let r = match open_review(f.get("--page"), ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    let read = if r.surface == review::DOC {
        match comment_read(&r, f, ports) {
            Ok(read) => Some(read),
            Err(o) => return o,
        }
    } else {
        None
    };
    if kind == review::APPROVED {
        if let Err(e) = owe_pair(&r, ports) {
            return refuse(
                1,
                &format!(
                    "{}: the approval's duties were not opened: {e}; run it again",
                    r.page
                ),
            );
        }
    }
    end(r, kind, read.as_deref(), ports)
}

const STATES: [&str; 4] = ["WAITING", "DUE", "DONE", "WITHDRAWN"];

fn civil_date(epoch_secs: u64) -> String {
    let z = (epoch_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Whether a duty opened at or after `since` already starts `lead`, in any state.
fn already_owed(lead: &str, since: u64, ports: &Ports) -> Result<bool, String> {
    for state in STATES {
        let mut after: Option<String> = None;
        loop {
            let mut argv = vec!["list-duties", "--owner", OWNER, "--state", state];
            if let Some(a) = after.as_deref() {
                argv.extend(["--after", a]);
            }
            let page: serde_json::Value = serde_json::from_str(&store_call(ports, &argv)?)
                .map_err(|e| format!("list-duties: {e}"))?;
            let rows = page["duties"].as_array().map_or(&[][..], Vec::as_slice);
            if rows.iter().any(|d| {
                d["text"].as_str().is_some_and(|t| t.starts_with(lead))
                    && d["opened_at"].as_u64().is_some_and(|at| at >= since)
            }) {
                return Ok(true);
            }
            match page["next"].as_str() {
                Some(next) => after = Some(next.to_string()),
                None => break,
            }
        }
    }
    Ok(false)
}

const OWNER: &str = "concierge";

/// Opens the file duty and the land duty of an approval, each owed to the operator and closed
/// only on his grant, skipping one this approval already opened. Answers the ids it opened.
fn owe_pair(r: &Record, ports: &Ports) -> Result<Vec<String>, String> {
    let windows = ports.windows.as_ref().map_err(Clone::clone)?;
    let now = ports.clock.now_ms() / 1000;
    let since = r.posted_at_ms / 1000;
    let date = civil_date(now);
    let mut opened = vec![];
    for (verb, within) in [("File", windows.file_secs), ("Land", windows.land_secs)] {
        let lead = format!("{verb} every item of {} (approved ", r.page);
        if already_owed(&lead, since, ports)? {
            continue;
        }
        let text = format!("{lead}{date})");
        let deadline = (now + within).to_string();
        let made = store_call(
            ports,
            &[
                "create-duty",
                "--owner",
                OWNER,
                "--deadline",
                &deadline,
                "--text",
                &text,
                "--owed-to",
                "operator",
                "--done-on-grant",
            ],
        )?;
        let id = serde_json::from_str::<serde_json::Value>(&made)
            .ok()
            .and_then(|d| d["duty_id"].as_str().map(str::to_string))
            .ok_or_else(|| format!("create-duty answered no duty: {made}"))?;
        opened.push(id);
    }
    Ok(opened)
}

/// Opens the pair for a page whose record is already approved, due from now.
fn owe(page: Option<&String>, ports: &Ports) -> Outcome {
    let r = match recorded(page, ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    if r.state != review::APPROVED {
        return refuse(
            2,
            &format!(
                "{} is {}, not approved; only an approval is owed",
                r.page, r.state
            ),
        );
    }
    match owe_pair(&r, ports) {
        Ok(ids) if ids.is_empty() => out(format!("{} already has its duties\n", r.page)),
        Ok(ids) => out(ids.iter().map(|i| format!("{i}\n")).collect()),
        Err(e) => refuse(1, &format!("{}: the duties were not opened: {e}", r.page)),
    }
}

/// Ends a review: its Margin collection closed, the verdict said, the record kept.
fn end(r: Record, kind: &str, read: Option<&str>, ports: &Ports) -> Outcome {
    if r.surface == review::MARGIN {
        if let Err(e) = ports.margin.close(&r.collection) {
            return refuse(1, &e);
        }
    }
    let topic = review::topic(&key(&r.page));
    let more: Vec<(&str, &str)> = read.map(|c| ("read_through", c)).into_iter().collect();
    if let Err(e) = (ports.say)(&topic, &review::verdict(kind, &r.surface, &r.url, &more)) {
        return refuse(1, &format!("{topic} was not published: {e}; run it again"));
    }
    match save(
        &ports.run_dir,
        &Record {
            state: kind.into(),
            ..r
        },
    ) {
        Ok(()) => out(String::new()),
        Err(e) => refuse(1, &e),
    }
}

fn recorded(page: Option<&String>, ports: &Ports) -> Result<Record, Outcome> {
    let page = page.ok_or_else(|| refuse(2, "--page <path under the wiki> is required"))?;
    match load(&ports.run_dir, page) {
        Ok(Some(r)) => Ok(r),
        Ok(None) => Err(refuse(2, &format!("{page} has not been posted"))),
        Err(e) => Err(refuse(1, &e)),
    }
}

fn reply(page: Option<&String>, thread: Option<&String>, ports: &Ports) -> Outcome {
    let Some(thread) = thread.filter(|t| !t.trim().is_empty()) else {
        return refuse(2, "--thread <id> is required");
    };
    if ports.stdin.trim().is_empty() {
        return refuse(2, "the reply is empty; give its text on stdin");
    }
    let r = match recorded(page, ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    let t = match ports.margin.thread(&r.collection, thread) {
        Ok(t) => t,
        Err(e) => return refuse(1, &e),
    };
    if t.document.id != r.document {
        return refuse(2, &format!("thread {thread} is not on {}", r.page));
    }
    match ports
        .margin
        .post_comment(&r.collection, &t.anchor, &ports.stdin, false, Some(thread))
    {
        Ok(c) => out(format!("{}\n", c.url)),
        Err(e) => refuse(1, &e),
    }
}

fn close(page: Option<&String>, ports: &Ports) -> Outcome {
    let r = match recorded(page, ports) {
        Ok(r) => r,
        Err(o) => return o,
    };
    if r.state != "open" {
        return out(String::new());
    }
    if r.surface == review::DOC {
        return refuse(
            2,
            "a doc review is closed by `verdict --closed` with the read of its comments",
        );
    }
    end(r, review::CLOSED, None, ports)
}

fn status(ports: &Ports) -> Outcome {
    match all(&ports.run_dir) {
        Ok(rs) => out(rs
            .iter()
            .map(|r| {
                format!(
                    "{} {} version {} {} at {}\n",
                    r.page, r.state, r.version, r.url, r.posted_at_ms
                )
            })
            .collect()),
        Err(e) => refuse(1, &e),
    }
}
