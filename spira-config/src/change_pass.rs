//! Which submitted tips owe the steward a verdict, and the facts that record it. Every landing
//! path asks [`admit`]; the facts are the item's, each cause opening with the tip it binds.

use std::path::{Path, PathBuf};

use crate::brief;
use crate::fact_kind::{self, FactKind};

pub const FITS: &str = "fits";
pub const RETURN: &str = "return";
/// The file `steward look` leaves beside a capture: one captured screen name to a line.
pub const LOOK_FILE: &str = "look";
/// The `steward-pass` cause of a pass filed with an express item, before it has a tip.
pub const FILED_WITH_ITEM: &str = "express";

/// One fact of an item, as `(kind, cause)`, oldest first.
pub type Facts = Vec<(String, String)>;

pub const KINDS: [FactKind; 6] = [
    fact_kind::STEWARD_VERDICT,
    fact_kind::STEWARD_PASS,
    fact_kind::STEWARD_WANTED,
    fact_kind::STEWARD_SKIPPED,
    fact_kind::STEWARD_LANDED,
    fact_kind::STEWARD_OVERRULE,
];

/// A screen the diff touched, and the screens the brief names as its siblings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedScreen {
    pub name: String,
    pub siblings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The first changed path the brief lists.
    pub path: String,
    pub screens: Vec<ChangedScreen>,
}

pub(crate) fn under(listed: &str, changed: &str) -> bool {
    let dir = listed.trim_end_matches('/');
    changed == dir
        || changed
            .strip_prefix(dir)
            .is_some_and(|r| r.starts_with('/'))
}

fn names(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let (text, name) = (text.to_lowercase(), name.to_lowercase());
    !name.is_empty()
        && text.match_indices(&name).any(|(at, m)| {
            !text[..at].chars().next_back().is_some_and(word)
                && !text[at + m.len()..].chars().next().is_some_and(word)
        })
}

/// The brief in `rev`'s own tree, read through `git`, which answers a command's stdout.
pub fn read_brief(
    rev: &str,
    git: impl Fn(&[&str]) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let listed = git(&["ls-tree", "--name-only", rev, "--", crate::BRIEF_PATH])?;
    if listed.trim().is_empty() {
        return Ok(None);
    }
    git(&["show", &format!("{rev}:{}", crate::BRIEF_PATH)]).map(Some) // BDQ_READ_CONSIDERED="git show of the brief, no bead store"
}

/// Whether the brief selects a tip, judged or not. A read that fails counts as selected.
pub fn selects(
    brief_at_tip: Result<Option<String>, String>,
    changed: impl FnOnce() -> Option<Vec<String>>,
    covered: &[String],
) -> bool {
    match brief_at_tip {
        Ok(None) => false,
        Ok(Some(text)) => changed().is_none_or(|c| select(&text, &c, covered).is_some()),
        Err(_) => true,
    }
}

/// The file in a checkout's git directory that holds the surfaces open amendments name.
pub const COVER_FILE: &str = "spira-amendment-cover";

/// The git directory shared by `checkout` and its linked worktrees.
fn common_git_dir(checkout: &Path) -> PathBuf {
    let dot = checkout.join(".git");
    let Ok(pointer) = std::fs::read_to_string(&dot) else {
        return dot;
    };
    let linked = pointer.trim().strip_prefix("gitdir:").map(str::trim);
    match linked.map(Path::new) {
        Some(dir)
            if dir
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == "worktrees") =>
        {
            dir.ancestors().nth(2).map_or(dot, Path::to_path_buf)
        }
        Some(dir) => dir.to_path_buf(),
        None => dot,
    }
}

/// The surfaces named in `checkout`'s open amendments, one path to a line. A file that cannot be
/// read names none: the cover only adds passes, so a lost one costs the interim cover, not a landing.
pub fn covered(checkout: &Path) -> Vec<String> {
    std::fs::read_to_string(common_git_dir(checkout).join(COVER_FILE))
        .map(|t| {
            t.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Keeps `paths` as the surfaces `checkout`'s open amendments name.
pub fn keep_covered(checkout: &Path, paths: &[String]) -> Result<(), String> {
    let file = common_git_dir(checkout).join(COVER_FILE);
    let tmp = file.with_extension("tmp");
    let text: String = paths.iter().map(|p| format!("{p}\n")).collect();
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &file))
        .map_err(|e| format!("{}: {e}", file.display()))
}

/// `None` when `changed` touches nothing the brief lists, or `covered`, the surfaces an open
/// amendment names, which stand as listed until the brief says them.
pub fn select(brief_text: &str, changed: &[String], covered: &[String]) -> Option<Selection> {
    let mut listed = brief::listed(brief_text);
    listed.extend(covered.iter().cloned());
    let path = changed
        .iter()
        .find(|c| listed.iter().any(|l| under(l, c)))?
        .clone();
    let surfaces = brief::surfaces(brief_text);
    let screens = surfaces
        .iter()
        .filter(|s| !s.pages.is_empty())
        .filter(|s| s.paths.iter().any(|p| changed.iter().any(|c| under(p, c))))
        .map(|s| ChangedScreen {
            name: s.name.clone(),
            siblings: surfaces
                .iter()
                .filter(|o| o.name != s.name && !o.pages.is_empty())
                .filter(|o| {
                    names(&s.siblings, &o.name)
                        || o.paths
                            .iter()
                            .chain(&o.pages)
                            .any(|p| s.siblings.contains(&format!("`{p}`")))
                })
                .map(|o| o.name.clone())
                .collect(),
        })
        .collect();
    Some(Selection { path, screens })
}

/// Why the captured screens do not carry a verdict on `selection`, if they do not: each changed
/// screen needs itself and, where the brief names any, one of its siblings.
pub fn uncaptured(selection: &Selection, captured: &[String]) -> Option<String> {
    let has = |n: &String| captured.iter().any(|c| c.eq_ignore_ascii_case(n));
    selection.screens.iter().find_map(|s| {
        let missing = if !has(&s.name) {
            format!("\"{}\"", s.name)
        } else if !s.siblings.is_empty() && !s.siblings.iter().any(has) {
            let quoted: Vec<String> = s.siblings.iter().map(|n| format!("\"{n}\"")).collect();
            quoted.join(" or ")
        } else {
            return None;
        };
        Some(format!(
            "\"{}\" changed and no capture of {missing} is recorded at this tip",
            s.name
        ))
    })
}

pub fn shot_dir(run: &Path, item: &str, tip: &str) -> PathBuf {
    run.join("shots").join(item).join(tip)
}

/// The screens `steward look` recorded at `tip`.
pub fn captured(run: &Path, item: &str, tip: &str) -> Vec<String> {
    std::fs::read_to_string(shot_dir(run, item, tip).join(LOOK_FILE))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The newest landing that skipped the pass: its tip, and the commit its diff is taken from.
pub fn skipped(facts: &Facts) -> Option<(&str, &str)> {
    facts.iter().rev().find_map(|(kind, cause)| {
        let mut words = cause.split_whitespace();
        (kind == fact_kind::STEWARD_SKIPPED.as_str()).then(|| words.next().zip(words.next()))?
    })
}

/// `spira-lc fact list`'s answer as [`Facts`].
pub fn facts_from_list(text: &str) -> Result<Facts, String> {
    let text = &text[text.find('[').ok_or("fact list: no JSON array")?..];
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(text).map_err(|e| format!("fact list: {e}"))?;
    let field = |r: &serde_json::Value, k: &str| r[k].as_str().unwrap_or_default().to_string();
    Ok(rows
        .iter()
        .map(|r| (field(r, "event_type"), field(r, "new_value")))
        .collect())
}

/// The rest of the newest fact of `kind` whose cause names `tip`.
pub fn at<'a>(facts: &'a Facts, kind: FactKind, tip: &str) -> Option<&'a str> {
    facts.iter().rev().find_map(|(k, cause)| {
        let rest = cause.strip_prefix(tip)?;
        (k == kind.as_str() && (rest.is_empty() || rest.starts_with([' ', '\n'])))
            .then(|| rest.trim_start())
    })
}

/// The steward's call on `tip`: [`FITS`] or [`RETURN`].
pub fn verdict_at<'a>(facts: &'a Facts, tip: &str) -> Option<&'a str> {
    at(facts, fact_kind::STEWARD_VERDICT, tip).and_then(|r| r.split_whitespace().next())
}

/// The newest steward verdict on any tip, as `(tip, call)`.
pub fn last_verdict(facts: &Facts) -> Option<(&str, &str)> {
    facts.iter().rev().find_map(|(kind, cause)| {
        let mut words = cause.split_whitespace();
        (kind == fact_kind::STEWARD_VERDICT.as_str()).then(|| words.next().zip(words.next()))?
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// No brief, or nothing it lists was touched.
    Unselected,
    /// A fits at this tip, or the operator's overrule of the return at it.
    Fits,
    /// Selected with no fits at this tip: it does not land on this rule.
    Held { selection: Selection, facts: Facts },
}

/// The admission of `tip`. `brief` is the brief in the tip's own tree. A read that fails is an
/// error, never an admission.
pub fn admit(
    tip: &str,
    brief_at_tip: Result<Option<String>, String>,
    changed: impl FnOnce() -> Result<Vec<String>, String>,
    facts: impl FnOnce() -> Result<Facts, String>,
    covered: &[String],
) -> Result<Admission, String> {
    let Some(text) = brief_at_tip? else {
        return Ok(Admission::Unselected);
    };
    let Some(selection) = select(&text, &changed()?, covered) else {
        return Ok(Admission::Unselected);
    };
    let facts = facts()?;
    let overruled = at(&facts, fact_kind::STEWARD_OVERRULE, tip).is_some();
    Ok(if overruled || verdict_at(&facts, tip) == Some(FITS) {
        Admission::Fits
    } else {
        Admission::Held { selection, facts }
    })
}

/// How a tip passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passed {
    Unselected,
    /// The steward read this tip: land it as it is, since any new tip is unread.
    Fits,
    /// Express, break-glass or an operator-filed issue's: never held, read after it lands.
    Skipped,
}

/// What a landing path does about `admission`: whether the item passes, and the fact it records,
/// once a tip, for the scheduler's steward-change task. `bypass` and `external_ref` are asked only
/// of a held tip. An operator's issue admits a tip with no verdict, never one the steward returned.
pub fn settle<'a>(
    id: &str,
    tip: &str,
    from: &str,
    admission: Admission,
    bypass: impl FnOnce() -> Option<&'a str>,
    external_ref: impl FnOnce() -> Result<Option<String>, String>,
) -> (Result<Passed, String>, Option<(FactKind, String)>) {
    let (selection, facts) = match admission {
        Admission::Unselected => return (Ok(Passed::Unselected), None),
        Admission::Fits => return (Ok(Passed::Fits), None),
        Admission::Held { selection, facts } => (selection, facts),
    };
    let why = match bypass() {
        Some(why) => Ok(Some(why.to_string())),
        None if verdict_at(&facts, tip) == Some(RETURN) => Ok(None),
        None => external_ref()
            .map(|r| r.filter(|r| drafts::issue::trusted_ref(r)))
            .map_err(|e| {
                format!("{id}: cannot tell whether an operator's issue filed it: {e} — not landed")
            }),
    };
    let (passed, kind, why) = match why {
        Ok(Some(why)) => (Ok(Passed::Skipped), fact_kind::STEWARD_SKIPPED, why),
        other => (
            Err(other
                .err()
                .unwrap_or_else(|| held_line(id, tip, &selection))),
            fact_kind::STEWARD_WANTED,
            String::new(),
        ),
    };
    let record = at(&facts, kind, tip)
        .is_none()
        .then(|| (kind, format!("{tip} {from} {why}").trim_end().to_string()));
    (passed, record)
}

/// The line a landing path says of a held item, with its exit.
pub fn held_line(id: &str, tip: &str, selection: &Selection) -> String {
    format!(
        "{id}: {tip} touches {}, which the product brief lists, and has no steward fits at this tip — not landed until the steward pass records one (`work verdict`)",
        selection.path
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BRIEF: &str = "## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`; siblings: Decks\n- Decks: at `/decks`, served by `web/decks.rs`\n- Cli: served by `cli/`\n\n## Conventions\n- ids are opaque - example: `web/cards.rs`; code: `lib/id.rs`\n";

    fn changed(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test_id(tromzrx)]
    #[test]
    fn a_diff_is_selected_by_a_listed_file_or_a_path_under_a_listed_directory() {
        for p in ["web/cards.rs", "lib/id.rs", "cli/main.rs"] {
            assert_eq!(select(BRIEF, &changed(&["x", p]), &[]).unwrap().path, p);
        }
        assert_eq!(
            select(BRIEF, &changed(&["clip/main.rs", "README.md"]), &[]),
            None
        );
    }

    #[test_id(tlqsu0m)]
    #[test]
    fn a_screen_change_needs_captures_of_itself_and_of_a_sibling_the_brief_names() {
        let s = select(BRIEF, &changed(&["web/cards.rs"]), &[]).unwrap();
        assert_eq!(s.screens.len(), 1);
        assert_eq!(s.screens[0].siblings, ["Decks"]);
        let own = changed(&["Cards"]);
        assert!(uncaptured(&s, &own).unwrap().contains("\"Decks\""));
        let sibling = changed(&["decks"]);
        assert!(uncaptured(&s, &sibling).unwrap().contains("\"Cards\""));
        assert_eq!(uncaptured(&s, &changed(&["cards", "decks"])), None);
        let lone = select(BRIEF, &changed(&["web/decks.rs"]), &[]).unwrap();
        assert!(uncaptured(&lone, &[]).is_some());
        assert_eq!(uncaptured(&lone, &changed(&["Decks"])), None);
        let code = select(BRIEF, &changed(&["lib/id.rs"]), &[]).unwrap();
        assert_eq!(uncaptured(&code, &[]), None, "no screen changed");
    }

    #[test_id(tkh7hn4)]
    #[test]
    fn a_sibling_named_by_any_of_its_routes_is_a_sibling() {
        let brief = "## Surfaces\n- Cards: served by `web/cards.rs`, at `/cards`; siblings: `/shelf/1`\n- Decks: at `/shelf` and `/shelf/1`, served by `web/decks.rs`\n";
        let s = select(brief, &changed(&["web/cards.rs"]), &[]).unwrap();
        assert_eq!(s.screens[0].siblings, ["Decks"]);
    }

    fn verdict(cause: &str) -> (String, String) {
        ("steward-verdict".into(), cause.into())
    }

    #[test_id(t7ip9q4)]
    #[test]
    fn a_verdict_binds_its_tip_and_the_newest_one_wins() {
        let facts = vec![verdict("aaa return\nwhy"), verdict("aaa fits")];
        assert_eq!(verdict_at(&facts, "aaa"), Some(FITS));
        assert_eq!(verdict_at(&facts, "aab"), None);
        assert_eq!(verdict_at(&facts, "aa"), None);
    }

    #[test_id(twen070)]
    #[test]
    fn a_read_that_fails_admits_nothing() {
        let all = || Ok(changed(&["web/cards.rs"]));
        assert!(admit("t", Err("git".into()), all, || Ok(vec![]), &[]).is_err());
        assert!(admit(
            "t",
            Ok(Some(BRIEF.into())),
            || Err("git".into()),
            || Ok(vec![]),
            &[]
        )
        .is_err());
        assert!(admit("t", Ok(Some(BRIEF.into())), all, || Err("lc".into()), &[]).is_err());
        assert_eq!(
            admit("t", Ok(None), all, || Err("unread".into()), &[]),
            Ok(Admission::Unselected)
        );
    }

    #[test_id(tw3zvy8)]
    #[test]
    fn an_external_reference_that_cannot_be_read_admits_nothing() {
        let held = admit(
            "t",
            Ok(Some(BRIEF.into())),
            || Ok(changed(&["web/cards.rs"])),
            || Ok(vec![]),
            &[],
        )
        .unwrap();
        let (passed, _) = settle("sp-a", "t", "b", held, || None, || Err("store".into()));
        assert!(passed.unwrap_err().contains("store"));
    }

    #[test_id(tc0v3r8)]
    #[test]
    fn a_surface_an_open_amendment_names_selects_a_diff_as_if_the_brief_listed_it() {
        let diff = changed(&["web/newpage.rs"]);
        assert_eq!(select(BRIEF, &diff, &[]), None);
        let cover = changed(&["web/newpage.rs"]);
        assert_eq!(select(BRIEF, &diff, &cover).unwrap().path, "web/newpage.rs");
        assert!(selects(
            Ok(Some(BRIEF.into())),
            || Some(diff.clone()),
            &cover
        ));
        assert!(!selects(Ok(Some(BRIEF.into())), || Some(diff.clone()), &[]));
    }

    #[test_id(t7m2k5d)]
    #[test]
    fn the_cover_kept_for_a_checkout_is_the_cover_read_and_none_kept_is_no_cover() {
        let dir = testkit::TempDir::new("cover");
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(covered(dir.path()).is_empty());
        keep_covered(dir.path(), &changed(&["web/a.rs", "web/b/"])).unwrap();
        assert_eq!(covered(dir.path()), ["web/a.rs", "web/b/"]);
        keep_covered(dir.path(), &[]).unwrap();
        assert!(covered(dir.path()).is_empty());
    }

    #[test_id(tl8w2xf)]
    #[test]
    fn a_linked_worktree_keeps_and_reads_the_cover_in_the_shared_git_directory() {
        let main = testkit::TempDir::new("cover-main");
        std::fs::create_dir_all(main.path().join(".git/worktrees/w")).unwrap();
        let linked = testkit::TempDir::new("cover-linked");
        std::fs::write(
            linked.path().join(".git"),
            format!(
                "gitdir: {}\n",
                main.path().join(".git/worktrees/w").display()
            ),
        )
        .unwrap();
        keep_covered(linked.path(), &changed(&["web/a.rs"])).unwrap();
        assert_eq!(covered(main.path()), ["web/a.rs"]);
        assert_eq!(covered(linked.path()), ["web/a.rs"]);
    }
}
