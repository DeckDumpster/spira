//! The shape of a product brief, judged from its text and a tree to resolve its pointers in.

use std::fmt;
use std::path::Path;

pub const SECTIONS: [&str; 6] = [
    "Purpose",
    "Surfaces",
    "Conventions",
    "How to run it",
    "Rulings",
    "Known departures",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub section: String,
    pub entry: Option<String>,
    pub what: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.entry {
            Some(e) => write!(f, "{}: {e}: {}", self.section, self.what),
            None => write!(f, "{}: {}", self.section, self.what),
        }
    }
}

struct Entry {
    text: String,
}

struct Section {
    title: &'static str,
    prose: String,
    entries: Vec<Entry>,
}

fn parse(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            let known = SECTIONS
                .iter()
                .find(|s| s.eq_ignore_ascii_case(title.trim()));
            open = known.is_some();
            if let Some(&title) = known {
                out.push(Section {
                    title,
                    prose: String::new(),
                    entries: Vec::new(),
                });
            }
            continue;
        }
        let Some(section) = out.last_mut().filter(|_| open) else {
            continue;
        };
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            section.entries.push(Entry {
                text: item.trim().to_string(),
            });
        } else if !line.trim().is_empty() {
            match section.entries.last_mut() {
                Some(e) if line.starts_with(' ') || line.starts_with('\t') => {
                    e.text.push(' ');
                    e.text.push_str(line.trim());
                }
                _ => {
                    section.prose.push_str(line.trim());
                    section.prose.push('\n');
                }
            }
        }
    }
    out
}

fn backticked(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

fn is_path(span: &str) -> bool {
    if span.is_empty()
        || span.contains(char::is_whitespace)
        || span.contains('*')
        || span.contains("://")
        || span.starts_with('-')
        || span.starts_with('/')
    {
        return false;
    }
    if span.contains('/') {
        return true;
    }
    match span.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && ext.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && ext.len() <= 5
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

fn paths(text: &str) -> Vec<&str> {
    backticked(text)
        .into_iter()
        .filter(|s| is_path(s))
        .collect()
}

fn pages(text: &str) -> Vec<&str> {
    backticked(text)
        .into_iter()
        .filter(|s| s.starts_with('/') && !s.contains(char::is_whitespace))
        .collect()
}

/// A screen the Surfaces section names: the entry's label (its text before the first `:`) and
/// the URL paths, backticked spans starting with `/`, the product serves it at, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub pages: Vec<String>,
}

/// An entry split before its `siblings:`.
fn own_and_siblings(entry: &str) -> (&str, &str) {
    let at = entry.to_ascii_lowercase().find("siblings:");
    entry.split_at(at.unwrap_or(entry.len()))
}

/// A route named under `siblings:` is another screen's, unless the entry has no other.
fn own_pages(entry: &str) -> Vec<&str> {
    let own = pages(own_and_siblings(entry).0);
    if own.is_empty() {
        pages(entry)
    } else {
        own
    }
}

pub fn screens(text: &str) -> Vec<Screen> {
    parse(text)
        .iter()
        .filter(|s| s.title == "Surfaces")
        .flat_map(|s| &s.entries)
        .map(|e| Screen {
            name: e.text.split(':').next().unwrap_or("").trim().to_string(),
            pages: own_pages(&e.text).into_iter().map(str::to_string).collect(),
        })
        .collect()
}

/// One Surfaces entry: what serves it (the paths before its `siblings:`), the page it is seen
/// at, and the text naming its siblings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Surface {
    pub name: String,
    pub paths: Vec<String>,
    pub page: Option<String>,
    pub siblings: String,
}

pub fn surfaces(text: &str) -> Vec<Surface> {
    parse(text)
        .iter()
        .filter(|s| s.title == "Surfaces")
        .flat_map(|s| &s.entries)
        .map(|e| {
            let (own, siblings) = own_and_siblings(&e.text);
            Surface {
                name: e.text.split(':').next().unwrap_or("").trim().to_string(),
                paths: paths(own).into_iter().map(str::to_string).collect(),
                page: pages(&e.text).first().map(|p| p.to_string()),
                siblings: siblings.to_string(),
            }
        })
        .collect()
}

/// Every file path the Surfaces and Conventions entries name.
pub fn listed(text: &str) -> Vec<String> {
    let mut out: Vec<String> = parse(text)
        .iter()
        .filter(|s| s.title == "Surfaces" || s.title == "Conventions")
        .flat_map(|s| &s.entries)
        .flat_map(|e| paths(&e.text))
        .map(|p| p.strip_prefix("./").unwrap_or(p).to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn is_item_id(token: &str) -> bool {
    let Some((prefix, rest)) = token.split_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.chars().all(|c| c.is_ascii_lowercase())
        && (4..=8).contains(&rest.len())
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && rest.chars().any(|c| c.is_ascii_digit())
}

fn has_item_id(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(is_item_id)
}

fn has_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.windows(10).any(|w| {
        w.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    })
}

fn has_quote(text: &str) -> bool {
    let straight = text
        .split('"')
        .skip(1)
        .step_by(2)
        .any(|q| !q.trim().is_empty());
    let curly = text
        .split_once('\u{201c}')
        .and_then(|(_, r)| r.split_once('\u{201d}'))
        .is_some_and(|(q, _)| !q.trim().is_empty());
    straight || curly
}

fn accepted_because(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower
        .split_once("accepted, because")
        .is_some_and(|(_, why)| !why.trim().is_empty())
}

fn label_of(text: &str) -> String {
    let head: String = text.chars().take(48).collect();
    if head.len() < text.len() {
        format!("{head}...")
    } else {
        head
    }
}

/// The text of `label:` up to the next of `labels`, or `None` when it is absent.
fn labelled<'a>(lower: &str, text: &'a str, label: &str, labels: &[&str]) -> Option<&'a str> {
    let start = lower.find(label)?;
    let end = labels
        .iter()
        .filter_map(|l| {
            lower[start + label.len()..]
                .find(l)
                .map(|i| i + start + label.len())
        })
        .min()
        .unwrap_or(text.len());
    Some(&text[start + label.len()..end])
}

fn judge(section: &Section, faults: &mut Vec<Fault>) {
    let fault = |entry: Option<&Entry>, what: String| Fault {
        section: section.title.into(),
        entry: entry.map(|e| label_of(&e.text)),
        what,
    };
    match section.title {
        "Purpose" | "How to run it" => {
            if section.prose.trim().is_empty() && section.entries.is_empty() {
                faults.push(fault(None, "the section is empty".into()));
            }
        }
        title => {
            let none = section.prose.trim().eq_ignore_ascii_case("none");
            if !section.prose.trim().is_empty() && !none {
                faults.push(fault(
                    None,
                    "text outside an entry; each entry is a `- ` item".into(),
                ));
            }
            for e in &section.entries {
                let lower = e.text.to_lowercase();
                match title {
                    "Surfaces" if paths(&e.text).is_empty() => faults.push(fault(
                        Some(e),
                        "names no path that serves the surface".into(),
                    )),
                    "Conventions" => {
                        let labels = ["example:", "code:"];
                        let rule = lower
                            .find("example:")
                            .into_iter()
                            .chain(lower.find("code:"))
                            .min()
                            .map_or(e.text.as_str(), |i| &e.text[..i]);
                        if rule
                            .trim_matches(|c: char| {
                                c.is_whitespace() || "-:;,.\u{2014}".contains(c)
                            })
                            .is_empty()
                        {
                            faults.push(fault(Some(e), "names no rule".into()));
                        }
                        for (label, what) in [
                            ("example:", "canonical example path"),
                            ("code:", "shared code path"),
                        ] {
                            if !labelled(&lower, &e.text, label, &labels)
                                .is_some_and(|s| !paths(s).is_empty())
                            {
                                faults.push(fault(
                                    Some(e),
                                    format!("names no {what} (write `{label} `path``)"),
                                ));
                            }
                        }
                    }
                    "Rulings" => {
                        if !has_date(&e.text) {
                            faults.push(fault(Some(e), "carries no date (YYYY-MM-DD)".into()));
                        }
                        if !has_quote(&e.text) {
                            faults.push(fault(
                                Some(e),
                                "carries no quoted words of the operator".into(),
                            ));
                        }
                    }
                    "Known departures" if !has_item_id(&e.text) && !accepted_because(&e.text) => {
                        faults.push(fault(
                            Some(e),
                            "names neither an item id nor \"accepted, because ...\"".into(),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The half-open range of `section`'s lines, its heading excluded.
fn body_of(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let head = lines.iter().position(|l| {
        l.strip_prefix("## ")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case(section))
    })?;
    let end = lines[head + 1..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map_or(lines.len(), |i| head + 1 + i);
    Some((head + 1, end))
}

/// An entry as written: its number, its text and the indented lines that continue it.
struct Written<'a> {
    number: Option<u64>,
    lines: Vec<&'a str>,
}

impl Written<'_> {
    /// What tells one entry from another: its words, whatever its number and wrapping.
    fn words(&self) -> String {
        self.lines
            .iter()
            .flat_map(|l| l.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn written<'a>(section: &[&'a str]) -> Vec<Written<'a>> {
    let mut out: Vec<Written> = Vec::new();
    for &line in section {
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            let numbered = item
                .split_once(". ")
                .and_then(|(n, rest)| Some((n.parse().ok()?, rest)));
            let (number, text) = numbered.map_or((None, item), |(n, rest)| (Some(n), rest));
            out.push(Written {
                number,
                lines: vec![text],
            });
        } else if line.starts_with([' ', '\t']) && !line.trim().is_empty() {
            if let Some(e) = out.last_mut() {
                e.lines.push(line);
            }
        }
    }
    out
}

/// A new brief under the landing ref's Known departures.
#[derive(Debug, PartialEq, Eq)]
pub struct Merged {
    pub text: String,
    /// The entries of the landing ref that the new brief did not list.
    pub kept: Vec<String>,
}

/// `file` with the landing brief's Known departures kept, and each entry of the file that they
/// lack appended in file order, numbered from one past the highest number there.
pub fn keeping_departures(file: &str, landing: Option<&str>) -> Merged {
    let section = "Known departures";
    let lines: Vec<&str> = file.lines().collect();
    let landed: Vec<&str> = landing.map(|l| l.lines().collect()).unwrap_or_default();
    let (Some((from, to)), Some((kept_from, kept_to))) =
        (body_of(&lines, section), body_of(&landed, section))
    else {
        return Merged {
            text: file.to_string(),
            kept: Vec::new(),
        };
    };
    let held = written(&landed[kept_from..kept_to]);
    let offered = written(&lines[from..to]);
    let known: Vec<String> = held.iter().map(Written::words).collect();
    let listed: Vec<String> = offered.iter().map(Written::words).collect();
    let numbered = held.iter().any(|e| e.number.is_some());
    let mut next = held.iter().filter_map(|e| e.number).max().unwrap_or(0);

    let mut body: Vec<&str> = landed[kept_from..kept_to].to_vec();
    while body.last().is_some_and(|l| l.trim().is_empty()) {
        body.pop();
    }
    if to < lines.len() {
        body.push("");
    }
    let mut out = lines.clone();
    out.splice(from..to, body);
    let mut text = format!("{}\n", out.join("\n"));
    for entry in offered.iter().filter(|e| !known.contains(&e.words())) {
        let mut item = entry.lines.join("\n");
        if numbered || entry.number.is_some() {
            next += 1;
            item = format!("{next}. {item}");
        }
        text = with_entry(&text, section, &item).unwrap_or(text);
    }
    Merged {
        text,
        kept: known.into_iter().filter(|k| !listed.contains(k)).collect(),
    }
}

/// `text` with `entry` as the last item under Rulings; `None` with no such section.
pub fn with_ruling(text: &str, entry: &str) -> Option<String> {
    with_entry(text, "Rulings", entry)
}

/// `text` with `entry` as the last item under `section`, a lone `none` there struck; `None` with
/// no such section.
pub fn with_entry(text: &str, section: &str, entry: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    let (start, end) = body_of(&lines, section)?;
    let mut body: Vec<&str> = lines[start..end]
        .iter()
        .copied()
        .filter(|l| !l.trim().eq_ignore_ascii_case("none"))
        .collect();
    while body.last().is_some_and(|l| l.trim().is_empty()) {
        body.pop();
    }
    let item = format!("- {entry}");
    body.push(&item);
    if end < lines.len() {
        body.push("");
    }
    lines.splice(start..end, body);
    Some(format!("{}\n", lines.join("\n")))
}

/// Every path the brief points at, once for each section naming it, as `(section, path)`.
pub fn pointers(text: &str) -> Vec<(String, String)> {
    let mut seen: Vec<(String, String)> = Vec::new();
    for s in &parse(text) {
        for p in paths(&s.prose)
            .into_iter()
            .chain(s.entries.iter().flat_map(|e| paths(&e.text)))
        {
            let rel = p.strip_prefix("./").unwrap_or(p).to_string();
            if !seen.iter().any(|(t, r)| t == s.title && *r == rel) {
                seen.push((s.title.to_string(), rel));
            }
        }
    }
    seen
}

/// One entry of Known departures: its text, the item ids it names and the paths it points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Departure {
    pub entry: String,
    pub items: Vec<String>,
    pub paths: Vec<String>,
}

pub fn departures(text: &str) -> Vec<Departure> {
    parse(text)
        .iter()
        .filter(|s| s.title == "Known departures")
        .flat_map(|s| &s.entries)
        .map(|e| Departure {
            entry: e.text.clone(),
            items: e
                .text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .filter(|t| is_item_id(t))
                .map(str::to_string)
                .collect(),
            paths: paths(&e.text)
                .into_iter()
                .map(|p| p.strip_prefix("./").unwrap_or(p).to_string())
                .collect(),
        })
        .collect()
}

/// The entries of Rulings.
pub fn rulings(text: &str) -> Vec<String> {
    parse(text)
        .iter()
        .filter(|s| s.title == "Rulings")
        .flat_map(|s| s.entries.iter().map(|e| e.text.clone()))
        .collect()
}

/// The fault of a pointer at `path` that does not resolve.
pub fn not_in_tree(path: &str) -> String {
    format!("points at {path}, which is not in the tree")
}

/// The item ids `text` names.
pub fn item_ids(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|t| is_item_id(t))
        .map(str::to_string)
        .collect()
}

/// The Surfaces pointers of `text` that do not resolve.
pub fn untrue_surfaces(text: &str, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    pointers(text)
        .into_iter()
        .filter(|(section, path)| section == "Surfaces" && !exists(path))
        .map(|(_, path)| path)
        .collect()
}

/// `text` without the body of its Surfaces section.
fn outside_surfaces(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.lines().collect();
    if let Some((start, end)) = body_of(&lines, "Surfaces") {
        lines.drain(start..end);
    }
    lines
}

fn surface_entries(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    body_of(&lines, "Surfaces").map_or_else(Vec::new, |(start, end)| {
        written(&lines[start..end])
            .iter()
            .map(Written::words)
            .collect()
    })
}

/// The Surfaces entries of `old` that `new` rewrites or strikes, and what stands in their place.
pub fn surfaces_changed(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let (before, after) = (surface_entries(old), surface_entries(new));
    let gone = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter().filter(|e| !b.contains(e)).cloned().collect()
    };
    (gone(&before, &after), gone(&after, &before))
}

/// Why `new` is more than a correction of the `untrue` Surfaces pointers of `old`.
pub fn beyond_correction(old: &str, new: &str, untrue: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if outside_surfaces(old) != outside_surfaces(new) {
        out.push("it changes the brief outside Surfaces".to_string());
    }
    let (removed, added) = surfaces_changed(old, new);
    for entry in &removed {
        if !untrue
            .iter()
            .any(|p| paths(entry).iter().any(|q| q.trim_start_matches("./") == p))
        {
            out.push(format!(
                "it changes an entry that names no untrue path: {entry}"
            ));
        }
    }
    if added.len() > removed.len() {
        out.push("it adds a Surfaces entry".to_string());
    }
    out
}

/// Every fault of `text`, in section order; `exists` says whether a pointed-at path is in the tree.
pub fn check(text: &str, exists: &dyn Fn(&str) -> bool) -> Vec<Fault> {
    let sections = parse(text);
    let mut faults = Vec::new();
    for title in SECTIONS {
        match sections.iter().find(|s| s.title == title) {
            None => faults.push(Fault {
                section: title.into(),
                entry: None,
                what: "the section is missing".into(),
            }),
            Some(s) => judge(s, &mut faults),
        }
    }
    for (section, rel) in pointers(text) {
        if !exists(&rel) {
            faults.push(Fault {
                section,
                entry: None,
                what: not_in_tree(&rel),
            });
        }
    }
    faults
}

/// [`check`] on the brief in the checkout at `root`, pointers resolved in that tree.
pub fn check_tree(root: &Path) -> Vec<Fault> {
    let file = root.join(crate::BRIEF_PATH);
    match std::fs::read_to_string(&file) {
        Ok(text) => check(&text, &|p| root.join(p).exists()),
        Err(e) => vec![Fault {
            section: "brief".into(),
            entry: None,
            what: format!("cannot read {}: {e}", crate::BRIEF_PATH),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# Product\n\n## Purpose\nA deck tool.\n\n## Surfaces\n- cards: served by `web/cards.rs`; siblings: `web/decks.rs`\n\n## Conventions\n- ids are opaque - example: `web/cards.rs`; code: `lib/id.rs`\n\n## How to run it\n`make run`\n\n## Rulings\n- 2026-12-05: \"take your defaults. approved.\"\n\n## Known departures\n- the old page, sp-abc123\n- the export: accepted, because nobody uses it\n";

    fn present(p: &str) -> bool {
        ["web/cards.rs", "web/decks.rs", "lib/id.rs"].contains(&p)
    }

    fn faults(text: &str) -> Vec<String> {
        check(text, &present)
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(tyw0he8)]
    #[test]
    fn a_ruling_is_appended_under_rulings_whether_the_section_has_entries_or_none() {
        let entry = "2026-12-08: \"yes\"";
        for text in [
            GOOD.to_string(),
            GOOD.replace("- 2026-12-05: \"take your defaults. approved.\"", "none"),
        ] {
            let ruled = with_ruling(&text, entry).unwrap();
            assert_eq!(faults(&ruled), Vec::<String>::new(), "{ruled}");
            assert!(
                ruled.contains("- 2026-12-08: \"yes\"\n\n## Known departures"),
                "{ruled}"
            );
        }
        let last = "## Rulings\n- 2026-12-05: \"a\"\n";
        assert_eq!(
            with_ruling(last, entry).unwrap(),
            format!("{last}- {entry}\n")
        );
        assert_eq!(with_ruling("## Purpose\nx\n", entry), None);
    }

    #[test_id(t7ne2bj)]
    #[test]
    fn a_correction_touches_only_the_surfaces_entries_that_name_an_untrue_path() {
        let untrue = ["web/cards.rs".to_string()];
        let fine = GOOD.replace("served by `web/cards.rs`", "served by `web/new.rs`");
        assert_eq!(
            beyond_correction(GOOD, &fine, &untrue),
            Vec::<String>::new()
        );
        for (more, why) in [
            (fine.replace("A deck tool.", "Another."), "outside Surfaces"),
            (
                fine.replace("## Conventions", "- more: `lib/id.rs`\n\n## Conventions"),
                "adds a Surfaces entry",
            ),
        ] {
            let got = beyond_correction(GOOD, &more, &untrue);
            assert!(got.len() == 1 && got[0].contains(why), "{got:?}");
        }
        let got = beyond_correction(GOOD, &fine, &[]);
        assert!(got[0].contains("names no untrue path"), "{got:?}");
    }

    #[test_id(t1tks14)]
    #[test]
    fn a_departure_the_file_adds_takes_the_next_number_on_the_landing_ref() {
        let brief =
            |departures: &str| format!("## Rulings\nnone\n\n## Known departures\n{departures}");
        let landing = brief("- 1. one, sp-abc12\n- 2. two, sp-abc13\n");
        let file = brief(
            "- 1. one, sp-abc12\n- 2. mine,\n  wrapped, sp-abc14\n- 3. also mine, sp-abc15\n",
        );
        let merged = keeping_departures(&file, Some(&landing));
        assert_eq!(
            merged.text,
            brief("- 1. one, sp-abc12\n- 2. two, sp-abc13\n- 3. mine,\n  wrapped, sp-abc14\n- 4. also mine, sp-abc15\n")
        );
        assert_eq!(merged.kept, ["two, sp-abc13"]);
        let struck = keeping_departures(&brief("- 7. two, sp-abc13\n"), Some(&landing));
        assert_eq!(
            (struck.text, struck.kept),
            (landing.clone(), vec!["one, sp-abc12".to_string()])
        );
        let none = brief("none\n");
        assert_eq!(
            keeping_departures(&brief("- 9. first, sp-abc12\n"), Some(&none)).text,
            brief("- 1. first, sp-abc12\n")
        );
        assert_eq!(
            keeping_departures(&brief("- plain, sp-abc12\n"), Some(&none)).text,
            brief("- plain, sp-abc12\n")
        );
        assert_eq!(keeping_departures(&file, None).text, file);
    }

    #[test_id(tb39qta)]
    #[test]
    fn a_complete_brief_passes() {
        assert_eq!(faults(GOOD), Vec::<String>::new());
    }

    #[test_id(t9pjlyi)]
    #[test]
    fn a_brief_missing_a_section_fails_naming_that_section() {
        for s in SECTIONS {
            let cut: String = GOOD
                .split("\n## ")
                .enumerate()
                .filter(|(i, part)| *i == 0 || !part.starts_with(s))
                .map(|(_, p)| p)
                .collect::<Vec<_>>()
                .join("\n## ");
            let got = faults(&cut);
            assert_eq!(got, vec![format!("{s}: the section is missing")], "{s}");
        }
    }

    #[test_id(tertuul)]
    #[test]
    fn a_convention_without_a_canonical_example_fails() {
        let bad = GOOD.replace("example: `web/cards.rs`; ", "");
        let got = faults(&bad);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("Conventions: ids are opaque")
                && got[0].contains("canonical example"),
            "{got:?}"
        );
    }

    #[test_id(temywjr)]
    #[test]
    fn a_pointer_to_a_path_absent_from_the_tree_fails_naming_the_path() {
        let got = faults(&GOOD.replace("web/decks.rs", "web/gone.rs"));
        assert_eq!(
            got,
            vec!["Surfaces: points at web/gone.rs, which is not in the tree"]
        );
    }

    #[test_id(tslembz)]
    #[test]
    fn a_departure_with_neither_an_item_id_nor_an_acceptance_fails() {
        let got = faults(&GOOD.replace("accepted, because nobody uses it", "we live with it"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("Known departures: the export")
                && got[0].contains("neither an item id"),
            "{got:?}"
        );
        assert!(
            faults(&GOOD.replace("accepted, because nobody uses it", "accepted, because")).len()
                == 1,
            "a bare acceptance gives no reason"
        );
    }

    #[test_id(t863673)]
    #[test]
    fn a_ruling_without_a_date_or_the_operators_words_fails_each() {
        let got =
            faults(&GOOD.replace("2026-12-05: \"take your defaults. approved.\"", "he agreed"));
        assert_eq!(got.len(), 2, "{got:?}");
    }

    #[test_id(tbrfsu1)]
    #[test]
    fn a_url_path_in_a_surface_is_a_page_and_no_file_pointer() {
        let text = GOOD.replace(
            "served by `web/cards.rs`; siblings: `web/decks.rs`",
            "at `/cards/1`, served by `web/cards.rs`",
        );
        assert_eq!(faults(&text), Vec::<String>::new());
        assert_eq!(
            screens(&text),
            vec![Screen {
                name: "cards".into(),
                pages: vec!["/cards/1".into()]
            }]
        ); // not a path: a page URL
    }

    #[test_id(t8ycq3c)]
    #[test]
    fn a_surface_naming_several_url_paths_yields_each_in_order() {
        let text = GOOD.replace(
            "served by `web/cards.rs`; siblings: `web/decks.rs`",
            "at `/cubes` and `/cubes/1`, served by `web/cards.rs`; siblings: `/decks`",
        );
        assert_eq!(screens(&text)[0].pages, ["/cubes", "/cubes/1"]); // not a path: page URLs
    }

    #[test_id(tprcjwd)]
    #[test]
    fn a_surface_naming_no_path_fails() {
        let got = faults(&GOOD.replace(
            "served by `web/cards.rs`; siblings: `web/decks.rs`",
            "served somewhere",
        ));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("no path that serves"), "{got:?}");
    }

    #[test_id(t7xw450)]
    #[test]
    fn the_tree_check_resolves_pointers_in_the_given_checkout_and_reports_a_missing_brief() {
        let d = testkit::TempDir::new("brief");
        assert_eq!(check_tree(d.path()).len(), 1);
        std::fs::create_dir_all(d.path().join(".spira")).unwrap();
        std::fs::write(d.path().join(crate::BRIEF_PATH), GOOD).unwrap();
        assert_eq!(
            check_tree(d.path()).len(),
            4,
            "none of the pointed-at files exists here"
        );
        for p in ["web/cards.rs", "web/decks.rs", "lib/id.rs"] {
            std::fs::create_dir_all(d.path().join(p).parent().unwrap()).unwrap();
            std::fs::write(d.path().join(p), "").unwrap();
        }
        assert_eq!(check_tree(d.path()), vec![]);
    }
}
