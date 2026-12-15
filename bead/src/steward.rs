//! The steward's verdict on a draft: what is recorded, what its citations must resolve to, and
//! what the filing path then admits. A verdict is request metadata keyed by the draft's title,
//! never a note, so no way of splitting the request's notes can move it.

use std::path::Path;

pub use drafts::{digest, recorded, unjudged, Call, Called, Overrule, Verdict, PASS_KEY};

pub const RUNE: &str = "steward";
/// The task that files the pass on a submitted tip.
pub const DISPATCHER: &str = "steward-change";
/// `steward overrule`, which files the item its brief ruling lands on.
pub const OVERRULER: &str = "steward-overrule";
/// Who `steward rule` files its item as.
pub const RULER: &str = "steward-rule";
const FITS_HEADING: &str = "## Fits with";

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
    if Overrule::recorded(metadata, title).is_some_and(|o| o.draft == digest(body)) {
        return Ok(None);
    }
    let exit = format!("it files once the steward gives it fits or fits-with (the pass dispatched for {request}), or, for a return, on the operator's overrule (`steward overrule {request} \"<why>\"`)");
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
        Call::Fits | Call::Departs => Ok(None),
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
    spira_config::change_pass::read_brief(land_ref, |args| {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(checkout)
            .args(args)
            .output()
            .map_err(|e| format!("git {args:?}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cannot read the brief at {land_ref} of {}: {}",
                checkout.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    })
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

/// The draft's own words a return or a departure is about.
fn quoted<'a>(said: &'a Said, draft: &str) -> Result<&'a str, String> {
    let Some(quote) = said
        .quote
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    else {
        return Err(format!(
            "a {} quotes the draft text it objects to: --quote \"<the draft's words>\"",
            said.call
        ));
    };
    if !draft.contains(quote) {
        return Err(format!(
            "the draft does not say \"{quote}\"; quote it as written"
        ));
    }
    Ok(quote)
}

/// The verdict `said` records, or why it is refused.
pub fn judge(said: &Said, judged: &Judged, from: &dyn Sources) -> Result<Verdict, String> {
    let Some(call) = Call::parse(&said.call) else {
        return Err(format!(
            "{:?} is not a verdict: fits, fits-with, return or departs",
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
        Call::Departs => {
            if !cites.iter().any(|c| matches!(c, Cite::Brief(_))) {
                return Err(
                    "departs cites the brief line the draft departs from: brief: \"<line>\"".into(),
                );
            }
            quoted(said, judged.draft)?;
        }
        Call::Return => {
            if cites.is_empty() {
                return Err("a return cites a brief line (brief: \"<line>\"), an existing path (path: `<path>`) or an existing mechanism (mechanism: `<name>`), and this one cites none".into());
            }
            let quote = quoted(said, judged.draft)?;
            if judged.request_body.contains(quote) {
                return Err("the quoted words are the request's own, and a draft is not returned for following its request; answer fits-with and note the brief amendment you propose with `work note`".into());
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

pub use drafts::source_check::{
    drafts_named, drafts_section, from_line, redraft_line, redraft_of, redrafted_from,
    without_drafts_section,
};

/// `body` without any `Redraft of:` or `Redrafted from:` line, and the blank lines that followed it at the head.
pub fn without_redraft_line(body: &str) -> String {
    let prefixes = [redraft_line(""), from_line("")];
    body.split_inclusive('\n')
        .filter(|l| !prefixes.iter().any(|p| l.starts_with(p.as_str())))
        .collect::<String>()
        .trim_start_matches(['\r', '\n'])
        .to_string()
}

/// What a steward pass reads: a Skuld request before its drafts are filed, or an express item
/// after it landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Request(String),
    Item(String),
    /// A landing's upkeep of the brief, read at this head of the landing ref.
    Upkeep(String),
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
            Target::Upkeep(head) => ("Upkeep", head),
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
        let target = match (field("Request"), field("Upkeep")) {
            (Some(id), _) => Target::Request(id),
            (None, Some(head)) => Target::Upkeep(head),
            (None, None) => Target::Item(field("Item")?),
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

/// The body of an upkeep pass: the landing ref's head it reads, and what the landing left for the
/// steward to judge, one line each.
pub fn upkeep_body(repo: &str, head: &str, ready: i64, judge: &[String]) -> String {
    let pass = Pass {
        target: Target::Upkeep(head.to_string()),
        repo: repo.to_string(),
        ready,
        change: None,
    };
    let listed: String = judge.iter().map(|j| format!("- {j}\n")).collect();
    format!(
        "{}\n## To judge\n{listed}\nFor each, decide whether the brief needs amending and, if so, note the whole proposed brief text and a default on this pass (`work note`); then `work done`.\n",
        pass.body().lines().take(3).collect::<Vec<_>>().join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{draft_key, DraftMark};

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
            refused.contains("answer fits-with and note the brief amendment"),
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

    #[test_id(tz0y4ae)]
    #[test]
    fn an_upkeep_pass_body_parses_back_to_its_head_and_lists_what_to_judge() {
        let body = upkeep_body("app", "abc123", 40, &["a ruling".into()]);
        let pass = Pass::parse(&body).expect("an upkeep body is a pass");
        assert_eq!(pass.target, Target::Upkeep("abc123".into()));
        assert_eq!((pass.repo.as_str(), pass.ready), ("app", 40));
        assert!(body.contains("## To judge\n- a ruling\n"));
    }

    #[test_id(tw3861c)]
    #[test]
    fn an_upkeep_pass_body_asks_for_a_note_and_no_operator_ask() {
        let body = upkeep_body("app", "abc123", 40, &["a ruling".into()]);
        assert!(body.contains("`work note`"), "{body}");
        assert!(!body.contains("work ask"), "{body}");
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
