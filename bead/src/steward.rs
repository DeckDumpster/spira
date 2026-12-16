//! The steward's verdict on a change: what is recorded and what its citations must resolve to.
//! A steward verdict holds no filing.

use std::path::Path;

pub use drafts::{digest, recorded, Call, Verdict};

pub const RUNE: &str = "steward";
/// The task that files the pass on a submitted tip.
pub const DISPATCHER: &str = "steward-change";
/// Who `steward rule` files its item as.
pub const RULER: &str = "steward-rule";
/// The actor `steward depart` files and records as, and the writer of `steward overrule`'s note.
pub const OVERRULER: &str = "steward-overrule";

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
    /// A departure's quote of the diff's words.
    pub quote: Option<String>,
    /// Whether the draft adds a store of state, a channel, a periodic task or a rule that decides
    /// a cause: `yes` or `no`.
    pub adds_mechanism: Option<String>,
    /// What already does it: a name or path, or `nothing`.
    pub existing: Option<String>,
    pub unused_because: Option<String>,
}

/// What is judged: the diff, and whether the mechanism question applies.
pub struct Judged<'a> {
    pub draft: &'a str,
    pub asks_mechanism: bool,
}

/// The diff's own words a departure is about.
fn quoted<'a>(said: &'a Said, draft: &str) -> Result<&'a str, String> {
    let Some(quote) = said
        .quote
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    else {
        return Err(format!(
            "a {} quotes the diff text it objects to: --quote \"<the diff's words>\"",
            said.call
        ));
    };
    if !draft.contains(quote) {
        return Err(format!(
            "the diff does not say \"{quote}\"; quote it as written"
        ));
    }
    Ok(quote)
}

/// The verdict `said` records, or why it is refused.
pub fn judge(said: &Said, judged: &Judged, from: &dyn Sources) -> Result<Verdict, String> {
    let Some(call) = Call::parse(&said.call) else {
        return Err(format!("{:?} is not a verdict: fits or departs", said.call));
    };
    let text = said.text.trim();
    let cites = citations(text);
    for cite in &cites {
        resolve(cite, from)?;
    }
    match call {
        Call::Fits if !text.is_empty() => return Err("fits takes no text".into()),
        Call::Fits => {}
        Call::Departs => {
            if !cites.iter().any(|c| matches!(c, Cite::Brief(_))) {
                return Err(
                    "departs cites the brief line the change departs from: brief: \"<line>\""
                        .into(),
                );
            }
            quoted(said, judged.draft)?;
        }
        Call::Return => return Err("a built change takes no return: fits or departs".into()),
    }
    if judged.asks_mechanism {
        match said.adds_mechanism.as_deref() {
            Some("no") => {}
            Some("yes") => {
                let Some(existing) = said.existing.as_deref().map(str::trim).filter(|e| !e.is_empty()) else {
                    return Err("a change that adds a mechanism needs --existing <what already does this, or nothing>".into());
                };
                if existing != "nothing" {
                    if !from.mechanisms()?.iter().any(|m| m == existing) && !from.path_exists(existing) {
                        return Err(format!("--existing {existing:?} is neither a name `steward machinery` returns nor a path in the tree"));
                    }
                    if said.unused_because.as_deref().is_none_or(|w| w.trim().is_empty()) {
                        return Err(format!("say why {existing} is not used: --unused-because \"<why>\""));
                    }
                }
            }
            _ => return Err("say whether the change adds a store of state, a channel between components, a periodic task or a rule that decides a cause: --adds-mechanism yes|no".into()),
        }
    }
    Ok(Verdict {
        call,
        draft: digest(judged.draft),
        text: text.to_string(),
    })
}

pub use drafts::source_check::{
    by_line, drafts_named, drafts_section, from_line, redraft_line, redraft_of, redrafted_by,
    redrafted_from, without_drafts_section, Filer,
};

/// `body` without any `Redraft of:`, `Redrafted from:` or `Redrafted by:` line, and the blank lines that followed it at the head.
pub fn without_redraft_line(body: &str) -> String {
    let prefixes = [
        redraft_line(""),
        from_line(""),
        drafts::source_check::REDRAFTED_BY.to_string(),
    ];
    body.split_inclusive('\n')
        .filter(|l| !prefixes.iter().any(|p| l.starts_with(p.as_str())))
        .collect::<String>()
        .trim_start_matches(['\r', '\n'])
        .to_string()
}

/// What a steward pass reads: a submitted or landed item, or the brief's upkeep. A `Request`
/// is a pass filed before drafts stopped taking a verdict, which owes none.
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
        format!("{field}: {id}\nRepo: {}\nReady: {}\n{change}\nRead it with `work verdict show`, record its verdict with `work verdict`, then `work done`.\n", self.repo, self.ready)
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
    let judged = if judge.is_empty() {
        String::new()
    } else {
        format!("\n## To judge\n{listed}\nFor each, decide whether the brief needs amending and, if so, note the whole proposed brief text and a default on this pass (`work note`); then `work done`.\n")
    };
    format!(
        "{}{judged}",
        pass.body().lines().take(3).collect::<Vec<_>>().join("\n") + "\n"
    )
}

/// The part of an upkeep pass's body that names the Surfaces paths a landing made untrue, which
/// the steward corrects itself.
pub fn surfaces_section(base: &str, head: &str, landed: &[String], untrue: &[String]) -> String {
    let listed: String = untrue.iter().map(|u| format!("- {u}\n")).collect();
    format!(
        "\n## Surfaces to correct\nLanded: {}\n{listed}\nRead `git diff {base} {head}` and the tree at {head}. Rewrite each entry to the path or paths that now serve its surface, or strike it when the landing removed the surface. Write the whole brief, changing only those entries, to a new file and run `work verdict surfaces --body-file <file>`; it lands the brief and asks nobody. Then `work done`.\n",
        landed.join(" ")
    )
}

/// The `steward surfaces` command; the corrected brief goes on its stdin.
pub fn surfaces_argv(repo: &str, head: &str, landed: &[String]) -> Vec<String> {
    let landed = landed.join(",");
    [
        "surfaces",
        repo,
        "--head",
        head,
        "--items",
        &landed,
        "--brief-file",
        "-",
    ]
    .map(String::from)
    .to_vec()
}

#[derive(Debug, PartialEq, Eq)]
pub struct SurfacesArgs {
    pub repo: String,
    pub head: String,
    pub landed: Vec<String>,
    pub file: String,
}

/// What follows the verb of a [`surfaces_argv`].
pub fn surfaces_args(args: &[String]) -> Option<SurfacesArgs> {
    let (repo, rest) = args.split_first()?;
    let flag = |name: &str| {
        let at = rest.iter().position(|a| a == name)?;
        rest.get(at + 1).cloned()
    };
    Some(SurfacesArgs {
        repo: repo.clone(),
        head: flag("--head")?,
        landed: flag("--items")?
            .split(',')
            .filter(|i| !i.is_empty())
            .map(str::to_string)
            .collect(),
        file: flag("--brief-file")?,
    })
}

/// The landed items a [`surfaces_section`] names.
pub fn landed_of(description: &str) -> Vec<String> {
    description
        .lines()
        .find_map(|l| l.strip_prefix("Landed: "))
        .map_or_else(Vec::new, |l| {
            l.split_whitespace().map(str::to_string).collect()
        })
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
                asks_mechanism,
            },
            &Tree,
        )
    }

    #[test_id(thuzc2z)]
    #[test]
    fn a_departure_that_cites_no_brief_line_is_refused_and_a_return_is_no_verdict() {
        assert!(judged(&said("departs", "path: `src/table.rs`"), false)
            .unwrap_err()
            .contains("cites the brief line"));
        for cite in [
            "brief: \"tables use the shared helper\"",
            "brief: \"- ids are \"opaque\"\"",
        ] {
            assert_eq!(
                judged(&said("departs", cite), false).unwrap().call,
                Call::Departs,
                "{cite}"
            );
        }
        assert!(judged(&said("return", "path: `src/table.rs`"), false)
            .unwrap_err()
            .contains("fits or departs"));
    }

    #[test_id(thbgtfh)]
    #[test]
    fn a_citation_that_resolves_nowhere_is_refused_for_each_kind() {
        for (cite, why) in [
            ("brief: \"tables use another helper\"", "no line"),
            ("path: `src/none.rs`", "no path"),
            ("mechanism: `nothing_here`", "returns no"),
        ] {
            let refused = judged(&said("departs", cite), false).unwrap_err();
            assert!(refused.contains(why), "{cite}: {refused}");
        }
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
