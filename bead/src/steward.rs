//! The steward's verdict on a draft: what is recorded, what its citations must resolve to, and
//! what the filing path then admits. A verdict is request metadata keyed by the draft's title,
//! never a note, so no way of splitting the request's notes can move it.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::{draft_key, DraftMark};

pub const RUNE: &str = "steward";
/// The task that files the pass on a submitted tip.
pub const DISPATCHER: &str = "steward-change";
const FITS_HEADING: &str = "## Fits with";
/// The request-metadata key naming the pass dispatched for it ([`Called`]).
pub const PASS_KEY: &str = "steward_pass";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Fits,
    FitsWith,
    Return,
}

impl Call {
    pub fn as_str(self) -> &'static str {
        match self {
            Call::Fits => "fits",
            Call::FitsWith => "fits-with",
            Call::Return => "return",
        }
    }

    pub fn parse(s: &str) -> Option<Call> {
        [Call::Fits, Call::FitsWith, Call::Return]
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

/// The drafts of a request neither filed nor declined whose current text has no verdict.
pub fn unjudged(notes: &str, metadata: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    crate::draft_dispositions(notes, metadata)
        .into_iter()
        .filter(|(title, d)| {
            *d == crate::Disposition::Unfiled
                && recorded(metadata, title).map(|v| v.draft)
                    != crate::draft_body(notes, title).map(|d| digest(&d.body))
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
    pub fn drafts_of(notes: &str, titles: &[String]) -> String {
        let mut each: Vec<String> = titles
            .iter()
            .map(|t| {
                let text = crate::draft_body(notes, t)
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

pub fn with_section(body: &str, section: &str) -> String {
    format!(
        "{}\n\n{FITS_HEADING}\n\n{}\n",
        body.trim_end(),
        section.trim()
    )
}

/// `body` without the `## Fits with` section `verdict` records, when it carries it already.
pub fn without_section(body: &str, verdict: Option<&Verdict>) -> String {
    let body = body.replace("\r\n", "\n");
    let Some(v) = verdict.filter(|v| v.call == Call::FitsWith) else {
        return body;
    };
    let tail = format!("\n\n{FITS_HEADING}\n\n{}", v.text.trim());
    match body.trim_end().strip_suffix(&tail) {
        Some(head) => head.to_string(),
        None => body,
    }
}

/// What a filing of `body` (without its section) under `title` is admitted as: the section to
/// append, if any; else the refusal.
pub fn admit(
    title: &str,
    body: &str,
    request: &str,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<String>, String> {
    let exit = format!("it files once the steward gives it fits or fits-with (the pass dispatched for {request}), or on the operator's overrule");
    let Some(v) = recorded(metadata, title) else {
        return Err(format!(
            "\"{title}\" has no steward verdict, and its repository has a product brief; {exit}"
        ));
    };
    if v.draft != digest(body) {
        return Err(format!(
            "the steward's verdict on \"{title}\" judged other text than this; {exit}"
        ));
    }
    match v.call {
        Call::Fits => Ok(None),
        Call::FitsWith => Ok(Some(v.text)),
        Call::Return => Err(format!(
            "the steward returned \"{title}\" to Skuld; file the redraft; {exit}"
        )),
    }
}

/// The store request that files a pass, its body on stdin.
pub fn filing(title: &str, repo: &str, priority: u8) -> Vec<String> {
    let priority = priority.to_string();
    [
        "work",
        "-",
        "file",
        title,
        "--for",
        RUNE,
        "--repo",
        repo,
        "--priority",
        &priority,
        "--body-file",
        "-",
        "--actor",
        DISPATCHER,
    ]
    .map(String::from)
    .to_vec()
}

/// `<checkout>`'s brief at `land_ref`, `None` when that tree holds none.
pub fn brief_in(checkout: &Path, land_ref: &str) -> Result<Option<String>, String> {
    let git = |args: &[&str]| {
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(checkout)
            .args(args)
            .output()
            .map_err(|e| format!("git {args:?}: {e}"))
    };
    let listed = git(&[
        "ls-tree",
        "--name-only",
        land_ref,
        "--",
        spira_config::BRIEF_PATH,
    ])?;
    if !listed.status.success() {
        return Err(format!(
            "cannot read {land_ref} of {}: {}",
            checkout.display(),
            String::from_utf8_lossy(&listed.stderr).trim()
        ));
    }
    if listed.stdout.is_empty() {
        return Ok(None);
    }
    let shown = git(&["show", &format!("{land_ref}:{}", spira_config::BRIEF_PATH)])?; // BDQ_READ_CONSIDERED="git show of the brief, no bead store"
    if !shown.status.success() {
        return Err(format!(
            "cannot read the brief at {land_ref}: {}",
            String::from_utf8_lossy(&shown.stderr).trim()
        ));
    }
    Ok(Some(String::from_utf8_lossy(&shown.stdout).into_owned()))
}

/// A mapped repository's checkout and landing ref; `None` when it has no checkout, so no
/// landing ref that could hold anything.
pub fn checkout_of(repo: &str) -> Result<Option<(std::path::PathBuf, String)>, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let reg = spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), &home);
    let Some(root) = reg
        .root(repo)
        .map(std::path::PathBuf::from)
        .filter(|r| r.join(".git").exists())
    else {
        return Ok(None);
    };
    let land_ref = spira_config::repos::landref_explained(&reg, repo)
        .map_err(|e| format!("{repo}'s landing ref does not resolve: {e}"))?;
    Ok(Some((root, land_ref)))
}

pub fn brief_of(repo: &str) -> Result<Option<String>, String> {
    match checkout_of(repo)? {
        Some((root, land_ref)) => brief_in(&root, &land_ref),
        None => Ok(None),
    }
}

/// What one citation names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cite {
    Brief(String),
    Path(String),
    Mechanism(String),
}

/// `brief: "<line>"` (one to a line), ``path: `<path>` `` and ``mechanism: `<name>` ``.
pub fn citations(text: &str) -> Vec<Cite> {
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some((_, rest)) = line.split_once("brief: \"") {
            if let Some(end) = rest.rfind('"') {
                out.push(Cite::Brief(rest[..end].to_string()));
            }
        }
        for (marker, made) in [
            ("path: `", Cite::Path as fn(String) -> Cite),
            ("mechanism: `", Cite::Mechanism),
        ] {
            for after in line.split(marker).skip(1) {
                if let Some((name, _)) = after.split_once('`') {
                    out.push(made(name.to_string()));
                }
            }
        }
    }
    out
}

fn unbulleted(line: &str) -> &str {
    let line = line.trim();
    line.strip_prefix("- ").unwrap_or(line).trim()
}

/// The `- ` items of `text`, each with its continuation lines.
fn items(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        match out.last_mut() {
            _ if line.starts_with("- ") => out.push(line.to_string()),
            Some(item) if line.starts_with(' ') => {
                item.push('\n');
                item.push_str(line);
            }
            _ => {}
        }
    }
    out
}

/// What a citation is resolved against: the brief, the tree at the landing ref, and the names
/// `steward machinery` returns.
pub trait Sources {
    fn brief(&self) -> &str;
    fn path_exists(&self, path: &str) -> bool;
    fn mechanisms(&self) -> Result<Vec<String>, String>;
}

fn resolve(cite: &Cite, from: &dyn Sources) -> Result<(), String> {
    let found = match cite {
        Cite::Brief(line) => {
            let want = unbulleted(line);
            !want.is_empty() && from.brief().lines().any(|l| unbulleted(l) == want)
        }
        Cite::Path(path) => !path.is_empty() && from.path_exists(path),
        Cite::Mechanism(name) => from.mechanisms()?.iter().any(|m| m == name),
    };
    if found {
        return Ok(());
    }
    Err(match cite {
        Cite::Brief(line) => {
            format!("the brief holds no line \"{line}\"; quote one of its lines whole")
        }
        Cite::Path(path) => format!("the tree at the landing ref holds no path `{path}`"),
        Cite::Mechanism(name) => {
            format!("`steward machinery` returns no `{name}`; name one it prints")
        }
    })
}

/// What the steward says of one draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub call: String,
    pub text: String,
    /// A return's quote of the draft text it objects to.
    pub quote: Option<String>,
    /// Whether the draft adds a store of state, a channel, a periodic task or a rule that decides
    /// a cause: `yes` or `no`.
    pub adds_mechanism: Option<String>,
    /// What already does it: a name or path, or `nothing`.
    pub existing: Option<String>,
    pub unused_because: Option<String>,
}

/// What is judged: the draft, the request it came from, and whether the mechanism question applies.
pub struct Judged<'a> {
    pub draft: &'a str,
    pub request_body: &'a str,
    pub asks_mechanism: bool,
}

/// The verdict `said` records, or why it is refused.
pub fn judge(said: &Said, judged: &Judged, from: &dyn Sources) -> Result<Verdict, String> {
    let Some(call) = Call::parse(&said.call) else {
        return Err(format!(
            "{:?} is not a verdict: fits, fits-with or return",
            said.call
        ));
    };
    let text = said.text.trim();
    let cites = citations(text);
    for cite in &cites {
        resolve(cite, from)?;
    }
    match call {
        Call::Fits if !text.is_empty() => {
            return Err("fits takes no text; a section to add is fits-with".into())
        }
        Call::Fits => {}
        Call::FitsWith => {
            let items = items(text);
            if items.is_empty() {
                return Err("fits-with needs its section on stdin, one `- ` item for each convention or shared path".into());
            }
            if let Some(bare) = items
                .iter()
                .find(|i| !citations(i).iter().any(|c| matches!(c, Cite::Brief(_))))
            {
                return Err(format!(
                    "each item cites a brief line, as brief: \"<line>\"; this one does not: {bare}"
                ));
            }
        }
        Call::Return => {
            if cites.is_empty() {
                return Err("a return cites a brief line (brief: \"<line>\"), an existing path (path: `<path>`) or an existing mechanism (mechanism: `<name>`), and this one cites none".into());
            }
            let Some(quote) = said
                .quote
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty())
            else {
                return Err(
                    "a return quotes the draft text it objects to: --quote \"<the draft's words>\""
                        .into(),
                );
            };
            if !judged.draft.contains(quote) {
                return Err(format!(
                    "the draft does not say \"{quote}\"; quote it as written"
                ));
            }
            if judged.request_body.contains(quote) {
                return Err("the quoted words are the request's own, and a draft is not returned for following its request; answer fits-with and raise a brief amendment ask".into());
            }
        }
    }
    if judged.asks_mechanism {
        match said.adds_mechanism.as_deref() {
            Some("no") => {}
            Some("yes") => {
                let Some(existing) = said.existing.as_deref().map(str::trim).filter(|e| !e.is_empty()) else {
                    return Err("a draft that adds a mechanism needs --existing <what already does this, or nothing>".into());
                };
                if existing != "nothing" {
                    if !from.mechanisms()?.iter().any(|m| m == existing) && !from.path_exists(existing) {
                        return Err(format!("--existing {existing:?} is neither a name `steward machinery` returns nor a path in the tree"));
                    }
                    if call != Call::Return && said.unused_because.as_deref().is_none_or(|w| w.trim().is_empty()) {
                        return Err(format!("say why {existing} is not used: --unused-because \"<why>\", or return the draft"));
                    }
                }
            }
            _ => return Err("say whether the draft adds a store of state, a channel between components, a periodic task or a rule that decides a cause: --adds-mechanism yes|no".into()),
        }
    }
    Ok(Verdict {
        call,
        draft: digest(judged.draft),
        text: text.to_string(),
    })
}

const REDRAFT_OF: &str = "Redraft of: ";

pub fn redraft_line(origin: &str) -> String {
    format!("{REDRAFT_OF}{origin}")
}

/// The request a redraft request descends from, as the operator filed it: its own body is the
/// steward's return, so everything that means "the request" reads the origin.
pub fn redraft_of(description: &str) -> Option<&str> {
    description
        .lines()
        .find_map(|l| l.strip_prefix(REDRAFT_OF))
        .map(str::trim)
}

/// What a steward pass reads: a Skuld request before its drafts are filed, or an express item
/// after it landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Request(String),
    Item(String),
}

/// The tip of a submitted item a pass reads, and the commit its diff is taken from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub tip: String,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub target: Target,
    pub repo: String,
    pub ready: i64,
    pub change: Option<Change>,
}

impl Pass {
    pub fn body(&self) -> String {
        let (field, id) = match &self.target {
            Target::Request(id) => ("Request", id),
            Target::Item(id) => ("Item", id),
        };
        let change = self.change.as_ref().map_or(String::new(), |c| {
            format!("Tip: {}\nBase: {}\n", c.tip, c.base)
        });
        format!("{field}: {id}\nRepo: {}\nReady: {}\n{change}\nRead it with `work verdict show`, record one verdict for each draft with `work verdict`, then `work done`.\n", self.repo, self.ready)
    }

    pub fn parse(description: &str) -> Option<Pass> {
        let field = |name: &str| {
            description
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
                .map(str::trim)
                .map(str::to_string)
        };
        let target = match field("Request") {
            Some(id) => Target::Request(id),
            None => Target::Item(field("Item")?),
        };
        Some(Pass {
            target,
            repo: field("Repo")?,
            ready: field("Ready")?.parse().ok()?,
            change: field("Tip")
                .zip(field("Base"))
                .map(|(tip, base)| Change { tip, base }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BRIEF: &str = "## Conventions\n- tables use the shared helper\n- ids are \"opaque\"\n";

    struct Tree;

    impl Sources for Tree {
        fn brief(&self) -> &str {
            BRIEF
        }
        fn path_exists(&self, path: &str) -> bool {
            path == "src/table.rs"
        }
        fn mechanisms(&self) -> Result<Vec<String>, String> {
            Ok(vec!["bead_state".into()])
        }
    }

    const DRAFT: &str = "## Build\nA new table of states.";

    fn said(call: &str, text: &str) -> Said {
        Said {
            call: call.into(),
            text: text.into(),
            quote: Some("A new table".into()),
            ..Said::default()
        }
    }

    fn judged(said: &Said, asks_mechanism: bool) -> Result<Verdict, String> {
        judge(
            said,
            &Judged {
                draft: DRAFT,
                request_body: "keep the states",
                asks_mechanism,
            },
            &Tree,
        )
    }

    #[test_id(t457joy)]
    #[test]
    fn a_return_with_no_citation_is_refused_and_one_that_cites_each_kind_is_kept() {
        assert!(judged(&said("return", "it misses the helper"), false)
            .unwrap_err()
            .contains("cites none"));
        for cite in [
            "brief: \"tables use the shared helper\"",
            "brief: \"- ids are \"opaque\"\"",
            "path: `src/table.rs`",
            "mechanism: `bead_state`",
        ] {
            assert_eq!(
                judged(&said("return", cite), false).unwrap().call,
                Call::Return,
                "{cite}"
            );
        }
    }

    #[test_id(thbgtfh)]
    #[test]
    fn a_citation_that_resolves_nowhere_is_refused_for_each_kind() {
        for (cite, why) in [
            ("brief: \"tables use another helper\"", "no line"),
            ("path: `src/none.rs`", "no path"),
            ("mechanism: `nothing_here`", "returns no"),
        ] {
            let refused = judged(&said("return", cite), false).unwrap_err();
            assert!(refused.contains(why), "{cite}: {refused}");
        }
    }

    #[test_id(t8e8q8h)]
    #[test]
    fn a_return_quoting_the_requests_own_words_is_refused_with_the_amendment_exit() {
        let s = Said {
            quote: Some("keep the states".into()),
            ..said("return", "path: `src/table.rs`")
        };
        let refused = judge(
            &s,
            &Judged {
                draft: "keep the states",
                request_body: "keep the states",
                asks_mechanism: false,
            },
            &Tree,
        )
        .unwrap_err();
        assert!(
            refused.contains("answer fits-with and raise a brief amendment ask"),
            "{refused}"
        );
    }

    #[test_id(t7l7exc)]
    #[test]
    fn each_item_of_a_fits_with_section_cites_a_brief_line() {
        let cited = "- use the helper. brief: \"tables use the shared helper\"";
        assert_eq!(
            judged(&said("fits-with", cited), false).unwrap().text,
            cited
        );
        assert!(judged(
            &said("fits-with", &format!("{cited}\n- and path: `src/table.rs`")),
            false
        )
        .unwrap_err()
        .contains("each item cites a brief line"));
        assert!(judged(&said("fits-with", "prose"), false).is_err());
    }

    #[test_id(te0skzz)]
    #[test]
    fn spiras_drafts_are_asked_what_already_does_a_mechanism_they_add() {
        assert!(judged(&said("fits", ""), true)
            .unwrap_err()
            .contains("--adds-mechanism"));
        let adds = |existing: &str, why: Option<&str>| Said {
            adds_mechanism: Some("yes".into()),
            existing: Some(existing.into()),
            unused_because: why.map(str::to_string),
            ..said("fits", "")
        };
        assert!(judged(&adds("made_up", Some("x")), true).is_err());
        assert!(judged(&adds("bead_state", None), true)
            .unwrap_err()
            .contains("--unused-because"));
        assert!(judged(&adds("bead_state", Some("it holds no history")), true).is_ok());
        assert!(judged(&adds("nothing", None), true).is_ok());
    }

    #[test_id(tylc7vu)]
    #[test]
    fn a_verdict_admits_only_the_text_it_judged() {
        let title = "T";
        let mut metadata = serde_json::Map::new();
        assert!(admit(title, DRAFT, "sp-req", &metadata)
            .unwrap_err()
            .contains("no steward verdict"));
        let v = Verdict {
            call: Call::FitsWith,
            draft: digest(DRAFT),
            text: "- x".into(),
        };
        metadata.insert(draft_key(DraftMark::Verdict, title), v.encode().into());
        let open = format!("{DRAFT}\n\nOpen: q; default: d");
        assert_eq!(
            admit(title, &open, "sp-req", &metadata),
            Ok(Some("- x".into()))
        );
        assert!(admit(title, "## Build\nother", "sp-req", &metadata)
            .unwrap_err()
            .contains("other text"));
        assert_eq!(
            without_section(&with_section(DRAFT, "- x"), Some(&v)),
            DRAFT
        );
    }

    #[test_id(tv07t9f)]
    #[test]
    fn a_pass_body_reads_back() {
        let p = Pass {
            target: Target::Item("sp-x".into()),
            repo: "deck".into(),
            ready: 7,
            change: Some(Change {
                tip: "t".into(),
                base: "b".into(),
            }),
        };
        assert_eq!(Pass::parse(&p.body()), Some(p));
    }
}
