//! The test code reviewer's pack, built from the repository at the reviewed commit.

use super::git::{Changed, Git};
use super::knob::{self, Use};
use super::rust_src::{self, Item, Kind};
use super::{marker, silent};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const HELPER_DEPTH: usize = 3;
const HELPER_CAP: usize = 40;
const KNOB_FILE_CAP: usize = 200;

pub struct Input<'a> {
    pub git: &'a Git,
    pub item: &'a str,
    pub acceptance: &'a str,
    pub rev: &'a str,
    pub base: &'a str,
    pub landed: bool,
    pub landing: &'a Result<BTreeMap<String, u64>, String>,
}

struct Parsed {
    src: String,
    items: Vec<Item>,
}

struct Crate {
    dir: String,
    name: String,
    path_deps: Vec<String>,
}

struct Test {
    id: String,
    file: String,
    krate: String,
    new: bool,
    item: Item,
}

struct Helper {
    path: String,
    item: Item,
}

struct Tree<'a> {
    git: &'a Git,
    rev: &'a str,
    parsed: BTreeMap<String, Option<Parsed>>,
    crates: BTreeMap<String, Option<Crate>>,
}

impl<'a> Tree<'a> {
    fn parsed(&mut self, path: &str) -> Option<&Parsed> {
        if !self.parsed.contains_key(path) {
            let p = self.git.show(self.rev, path).map(|src| {
                let items = rust_src::items(&src, &rust_src::mask(&src));
                Parsed { src, items }
            });
            self.parsed.insert(path.to_string(), p);
        }
        self.parsed.get(path).and_then(Option::as_ref)
    }

    fn crate_of(&mut self, file: &str) -> Option<Crate> {
        let mut dir = file.rsplit_once('/').map(|(d, _)| d.to_string());
        loop {
            let d = dir.clone().unwrap_or_default();
            if !self.crates.contains_key(&d) {
                let manifest = if d.is_empty() {
                    "Cargo.toml".to_string()
                } else {
                    format!("{d}/Cargo.toml")
                };
                let found = self
                    .git
                    .show(self.rev, &manifest)
                    .map(|t| crate_info(&d, &t));
                self.crates.insert(d.clone(), found);
            }
            if let Some(Some(c)) = self.crates.get(&d) {
                return Some(Crate {
                    dir: c.dir.clone(),
                    name: c.name.clone(),
                    path_deps: c.path_deps.clone(),
                });
            }
            dir = Some(d.rsplit_once('/').map(|(p, _)| p.to_string())?);
        }
    }

    fn rs_with(&self, dir: &str, pattern: &str) -> Vec<String> {
        self.git
            .grep_files(self.rev, pattern, dir)
            .into_iter()
            .filter(|f| f.ends_with(".rs"))
            .collect()
    }
}

fn crate_info(dir: &str, manifest: &str) -> Crate {
    let doc: toml::Value = manifest
        .parse()
        .unwrap_or(toml::Value::Table(Default::default()));
    let name = doc
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or(dir)
        .to_string();
    let mut path_deps = Vec::new();
    for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = doc.get(table).and_then(toml::Value::as_table) {
            for v in deps.values() {
                if let Some(p) = v.get("path").and_then(toml::Value::as_str) {
                    path_deps.push(join_norm(dir, p));
                }
            }
        }
    }
    Crate {
        dir: dir.to_string(),
        name,
        path_deps,
    }
}

fn join_norm(dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// The new-side line numbers each file's zero-context diff adds.
fn added_lines(diff: &str) -> BTreeMap<String, BTreeSet<usize>> {
    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut file = None;
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ b/") {
            file = Some(p.to_string());
        } else if let (Some(f), Some(h)) = (&file, l.strip_prefix("@@ ")) {
            if let Some((start, count)) = new_range(h) {
                out.entry(f.clone())
                    .or_default()
                    .extend(start..start + count);
            }
        }
    }
    out
}

fn markers_section(git: &Git, base: &str, rev: &str) -> Result<String, String> {
    let mut out = String::new();
    for (path, added) in added_lines(&git.diff(base, rev, 0)?) {
        let Some(src) = git.show(rev, &path) else {
            continue;
        };
        let lines: Vec<&str> = src.lines().collect();
        for m in marker::added_in(&path, &src, &added) {
            let (from, to) = m.code;
            let _ = writeln!(
                out,
                "### {path}:{} — `{}` — spira-lint rule: {}\nmarker: {}\ncode ({path}:{from}-{to}):\n```\n{}\n```\n",
                m.line,
                m.name,
                m.rules,
                m.text,
                lines.get(from - 1..to).unwrap_or_default().join("\n")
            );
        }
    }
    if out.is_empty() {
        out.push_str("none: the reviewed diff adds no exemption marker.\n\n");
    }
    Ok(out)
}

fn silent_section(tests: &[Test], helpers: &[Helper]) -> String {
    let asserting: BTreeSet<String> = helpers
        .iter()
        .filter(|h| silent::checks(&h.item))
        .map(|h| h.item.name.clone())
        .collect();
    let mut out = String::new();
    let mut list = |file: &str, who: String, item: &Item, is_test: bool| {
        for m in silent::marks(item, is_test, &asserting) {
            let _ = writeln!(
                out,
                "- {file}:{} — {who} — {} — `{}`",
                m.line,
                m.way.says(),
                m.text
            );
        }
    };
    for t in tests {
        list(&t.file, format!("test {}", t.id), &t.item, true);
    }
    for h in helpers {
        list(&h.path, format!("helper {}", h.item.name), &h.item, false);
    }
    if out.is_empty() {
        out.push_str("none: no changed test or shown helper returns before its assertions or asserts only on an error path.\n");
    }
    out
}

/// New-side line ranges of each file's changes in a zero-context diff.
fn changed_lines(diff: &str) -> BTreeMap<String, Vec<(usize, usize)>> {
    let mut out: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    let mut file = None;
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ b/") {
            file = Some(p.to_string());
        } else if let (Some(f), Some(h)) = (&file, l.strip_prefix("@@ ")) {
            if let Some((start, count)) = new_range(h) {
                out.entry(f.clone())
                    .or_default()
                    .push((start, start + count.max(1) - 1 + usize::from(count == 0)));
            }
        }
    }
    out
}

fn new_range(hunk_header: &str) -> Option<(usize, usize)> {
    let plus = hunk_header
        .split_whitespace()
        .find(|w| w.starts_with('+'))?;
    let (s, c) = plus[1..].split_once(',').unwrap_or((&plus[1..], "1"));
    Some((s.parse().ok()?, c.parse().ok()?))
}

fn overlaps(ranges: &[(usize, usize)], a: usize, b: usize) -> bool {
    ranges.iter().any(|(s, e)| *s <= b && a <= *e)
}

/// The sections of a diff, with the hunks kept that `keep` accepts for the file.
fn test_diff(diff: &str, keep: &mut dyn FnMut(&str, (usize, usize)) -> bool) -> String {
    let mut out = String::new();
    for section in diff.split("\ndiff --git ").enumerate().map(|(i, s)| {
        if i == 0 {
            s.to_string()
        } else {
            format!("diff --git {s}")
        }
    }) {
        let Some(path) = section
            .lines()
            .find_map(|l| l.strip_prefix("+++ b/"))
            .map(str::to_string)
        else {
            continue;
        };
        let (header, hunks) = match section.find("\n@@ ") {
            Some(p) => (&section[..p], &section[p + 1..]),
            None => continue,
        };
        let mut kept = String::new();
        for h in hunks.split("\n@@ ").enumerate().map(|(i, s)| {
            if i == 0 {
                s.to_string()
            } else {
                format!("@@ {s}")
            }
        }) {
            let range = h
                .strip_prefix("@@ ")
                .and_then(new_range)
                .map_or((0, 0), |(s, c)| (s, s + c));
            if keep(&path, range) {
                kept.push_str(h.trim_end_matches('\n'));
                kept.push('\n');
            }
        }
        if !kept.is_empty() {
            let _ = writeln!(out, "{header}\n{kept}");
        }
    }
    out
}

fn is_test_fn(i: &Item) -> bool {
    i.test_id().is_some()
        || i.attrs
            .iter()
            .any(|a| a.starts_with("#[test") || a.contains("::test]"))
}

fn tests_of(tree: &mut Tree, git: &Git, base: &str, rev: &str) -> Result<Vec<Test>, String> {
    let changed: Vec<Changed> = git.changed(base, rev)?;
    let ranges = changed_lines(&git.diff(base, rev, 0)?);
    let mut old_ids = BTreeSet::new();
    for c in changed
        .iter()
        .filter(|c| c.status != 'A' && c.old.ends_with(".rs"))
    {
        if let Some(src) = git.show(base, &c.old) {
            let items = rust_src::items(&src, &rust_src::mask(&src));
            old_ids.extend(items.iter().filter_map(Item::test_id));
        }
    }
    let mut tests = Vec::new();
    for c in changed
        .iter()
        .filter(|c| c.status != 'D' && c.new.ends_with(".rs"))
    {
        let Some(file_ranges) = ranges.get(&c.new) else {
            continue;
        };
        let krate = tree.crate_of(&c.new).map(|k| k.name).unwrap_or_default();
        let Some(p) = tree.parsed(&c.new) else {
            continue;
        };
        for it in p.items.iter().filter(|i| i.kind == Kind::Fn) {
            if let Some(id) = it.test_id() {
                if overlaps(file_ranges, it.start, it.end) {
                    tests.push(Test {
                        new: !old_ids.contains(&id),
                        id,
                        file: c.new.clone(),
                        krate: krate.clone(),
                        item: it.clone(),
                    });
                }
            }
        }
    }
    Ok(tests)
}

fn find_fns(tree: &mut Tree, files: &[String], name: &str) -> Vec<Helper> {
    let mut out = Vec::new();
    for f in files {
        if let Some(p) = tree.parsed(f) {
            out.extend(
                p.items
                    .iter()
                    .filter(|i| i.kind == Kind::Fn && i.name == name && !is_test_fn(i))
                    .map(|i| Helper {
                        path: f.clone(),
                        item: i.clone(),
                    }),
            );
        }
    }
    out
}

fn resolve(
    tree: &mut Tree,
    from: &str,
    krate: &Crate,
    prefix: Option<&str>,
    name: &str,
) -> Vec<Helper> {
    let pattern = format!("fn {name}\\b");
    let local = matches!(prefix, None | Some("crate" | "self" | "super"));
    if local {
        let same = find_fns(tree, &[from.to_string()], name);
        if !same.is_empty() {
            return same;
        }
        let own = tree.rs_with(&krate.dir, &pattern);
        let in_crate = find_fns(tree, &own, name);
        if !in_crate.is_empty() {
            return in_crate;
        }
    }
    let prefix = prefix.filter(|_| !local);
    let mut out = Vec::new();
    for d in &krate.path_deps {
        let named = tree
            .crate_of(&format!("{d}/src/lib.rs"))
            .is_some_and(|c| prefix.is_none_or(|p| c.name.replace('-', "_") == p));
        if named {
            let files = tree.rs_with(d, &pattern);
            out.extend(find_fns(tree, &files, name));
        }
    }
    if out.is_empty() {
        if let Some(p) = prefix {
            let own = tree.rs_with(&krate.dir, &pattern);
            out = find_fns(tree, &own, name)
                .into_iter()
                .filter(|h| {
                    h.path == from || h.path.split('/').any(|c| c == p || c == format!("{p}.rs"))
                })
                .collect();
        }
    }
    out
}

fn helpers_of(tree: &mut Tree, tests: &[Test]) -> Vec<Helper> {
    let mut found: Vec<Helper> = Vec::new();
    let mut seen: BTreeSet<(String, usize)> = BTreeSet::new();
    let mut queue: Vec<(String, rust_src::Call, usize)> = Vec::new();
    for t in tests {
        for c in rust_src::called(&rust_src::mask(&t.item.text)) {
            queue.push((t.file.clone(), c, 0));
        }
    }
    let test_names: BTreeSet<&str> = tests.iter().map(|t| t.item.name.as_str()).collect();
    while let Some((from, (prefix, name), depth)) = queue.pop() {
        if found.len() >= HELPER_CAP || test_names.contains(name.as_str()) {
            continue;
        }
        let Some(krate) = tree.crate_of(&from) else {
            continue;
        };
        for h in resolve(tree, &from, &krate, prefix.as_deref(), &name) {
            if !seen.insert((h.path.clone(), h.item.start)) {
                continue;
            }
            if depth + 1 < HELPER_DEPTH {
                for c in rust_src::called(&rust_src::mask(&h.item.text)) {
                    queue.push((h.path.clone(), c, depth + 1));
                }
            }
            found.push(h);
        }
    }
    found.sort_by(|a, b| (&a.path, a.item.start).cmp(&(&b.path, b.item.start)));
    found
}

fn is_ports_file(path: &str) -> bool {
    path.split('/').any(|c| c == "ports" || c == "ports.rs")
}

fn is_fake_file(path: &str) -> bool {
    path.split('/')
        .any(|c| matches!(c, "fake" | "fakes" | "fake.rs" | "fakes.rs"))
}

/// The port traits and fakes of one crate: `(path:line, text)`.
fn ports_and_fakes(tree: &mut Tree, krate: &Crate) -> Vec<(String, String)> {
    let mut dirs = vec![krate.dir.clone()];
    dirs.extend(
        krate
            .path_deps
            .iter()
            .filter(|d| d.rsplit('/').next() == Some("ports"))
            .cloned(),
    );
    let mut out: Vec<(String, String)> = Vec::new();
    for dir in dirs {
        let mut files: BTreeSet<String> = tree
            .git
            .files(tree.rev, &dir)
            .into_iter()
            .filter(|f| f.ends_with(".rs") && (is_ports_file(f) || is_fake_file(f)))
            .collect();
        files.extend(tree.rs_with(&dir, "(struct|enum) Fake|mod (fakes?|ports)\\b"));
        for f in files {
            let Some(p) = tree.parsed(&f) else { continue };
            if is_fake_file(&f) {
                out.push((format!("{f}:1"), p.src.clone()));
                continue;
            }
            let ports_mod: Vec<(usize, usize)> = p
                .items
                .iter()
                .filter(|i| i.kind == Kind::Mod && i.name == "ports")
                .map(|i| (i.start, i.end))
                .collect();
            let fake_mod: Vec<(usize, usize)> = p
                .items
                .iter()
                .filter(|i| i.kind == Kind::Mod && matches!(i.name.as_str(), "fake" | "fakes"))
                .map(|i| (i.start, i.end))
                .collect();
            let inside = |spans: &[(usize, usize)], i: &Item| {
                spans.iter().any(|(a, b)| *a <= i.start && i.end <= *b)
            };
            for i in &p.items {
                let whole_mod = i.kind == Kind::Mod && fake_mod.contains(&(i.start, i.end));
                let port = i.kind == Kind::Trait && (is_ports_file(&f) || inside(&ports_mod, i));
                let fake = matches!(i.kind, Kind::Struct | Kind::Enum)
                    && i.name.starts_with("Fake")
                    && !inside(&fake_mod, i);
                if whole_mod || port || fake {
                    out.push((format!("{f}:{}", i.start), i.text.clone()));
                }
            }
        }
    }
    out.dedup();
    out
}

fn knob_uses(tree: &mut Tree, names: &BTreeSet<String>) -> Vec<Use> {
    let mut out = Vec::new();
    for name in names {
        let paths = tree.git.grep_files(tree.rev, &format!("\\b{name}\\b"), "");
        for path in paths.into_iter().take(KNOB_FILE_CAP) {
            if knob::is_test_path(&path) {
                continue;
            }
            let Some(src) = tree.git.show(tree.rev, &path) else {
                continue;
            };
            if knob::is_shell(&path, &src) {
                out.extend(knob::analyse_shell(name, &path, &src));
            } else if path.ends_with(".rs") {
                out.extend(knob::analyse_rust(name, &path, &src));
            }
        }
    }
    out
}

fn time_line(t: &Test, landing: &Result<BTreeMap<String, u64>, String>) -> String {
    if t.new {
        return "new".to_string();
    }
    match landing {
        Ok(times) => match times.get(&t.id) {
            Some(ms) => format!("{:.3}s on the landing ref", *ms as f64 / 1000.0),
            None => "no time recorded on the landing ref".to_string(),
        },
        Err(_) => "unreadable (see Landing-ref times)".to_string(),
    }
}

/// The text of the item's `## Acceptance` section.
pub fn acceptance_of(description: &str) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    for l in description.lines() {
        let t = l.trim_start();
        if t.starts_with('#') {
            inside = t
                .trim_start_matches('#')
                .trim()
                .to_ascii_lowercase()
                .starts_with("acceptance");
            continue;
        }
        if inside {
            out.push(l);
        }
    }
    let text = out.join("\n").trim().to_string();
    if text.is_empty() {
        "(the item has no Acceptance section)".to_string()
    } else {
        text
    }
}

pub fn build(input: &Input) -> Result<String, String> {
    let mut tree = Tree {
        git: input.git,
        rev: input.rev,
        parsed: BTreeMap::new(),
        crates: BTreeMap::new(),
    };
    let tests = tests_of(&mut tree, input.git, input.base, input.rev)?;
    let helpers = helpers_of(&mut tree, &tests);
    let mut out = String::new();
    let kind = if input.landed {
        "landed commit against its first parent"
    } else {
        "tip against its merge base with the landing ref"
    };
    let _ = writeln!(
        out,
        "# Test review pack: {}\n\nReviewed diff: {} against {} ({kind}).\n\n## Acceptance\n\n{}\n",
        input.item, input.rev, input.base, input.acceptance
    );
    let diff = input.git.diff(input.base, input.rev, 3)?;
    let mut cfg_cache: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    let test_text = test_diff(&diff, &mut |path, (s, e)| {
        if knob::is_test_path(path) {
            return true;
        }
        let spans = cfg_cache.entry(path.to_string()).or_insert_with(|| {
            tree.parsed(path)
                .map(|p| rust_src::cfg_test_spans(&p.items))
                .unwrap_or_default()
        });
        overlaps(spans, s, e)
    });
    let _ = writeln!(out, "## Test diff\n\n```diff\n{}```\n", test_text);
    let markers = markers_section(input.git, input.base, input.rev)?;
    let _ = write!(out, "## Escape markers\n\n{markers}");
    let _ = writeln!(
        out,
        "## Passing without asserting\n\n{}",
        silent_section(&tests, &helpers)
    );
    let _ = writeln!(out, "## Landing-ref times\n");
    match input.landing {
        Ok(t) => {
            let _ = writeln!(
                out,
                "read: {} test(s) have a time on the landing ref.\n",
                t.len()
            );
        }
        Err(e) => {
            let _ = writeln!(out, "UNREADABLE: {e}\n");
        }
    }
    let _ = writeln!(out, "## Tests\n");
    if tests.is_empty() {
        let _ = writeln!(
            out,
            "none: the reviewed diff adds or changes no test with a test id.\n"
        );
    }
    for t in &tests {
        let _ = writeln!(
            out,
            "### {} — {} — {}:{} ({})\nlanding-ref time: {}\n\n```rust\n{}\n```\n",
            t.id,
            if t.new { "new" } else { "changed" },
            t.file,
            t.item.start,
            t.krate,
            time_line(t, input.landing),
            t.item.text
        );
    }
    let _ = writeln!(out, "## Fixtures and helpers\n");
    if helpers.is_empty() {
        let _ = writeln!(out, "none called.\n");
    }
    for h in &helpers {
        let _ = writeln!(
            out,
            "### {} — {}:{}\n\n```rust\n{}\n```\n",
            h.item.name, h.path, h.item.start, h.item.text
        );
    }
    let mut seen = BTreeSet::new();
    let _ = writeln!(out, "## Ports and fakes\n");
    for t in &tests {
        if !seen.insert(t.krate.clone()) {
            continue;
        }
        let Some(krate) = tree.crate_of(&t.file) else {
            continue;
        };
        let _ = writeln!(out, "### {}\n", krate.name);
        let items = ports_and_fakes(&mut tree, &krate);
        if items.is_empty() {
            let _ = writeln!(out, "none offered.\n");
        }
        for (at, text) in items {
            let _ = writeln!(out, "{at}\n```rust\n{text}\n```\n");
        }
    }
    let mut names = BTreeSet::new();
    for t in &tests {
        names.extend(knob::env_names_set(&t.item.text));
    }
    for h in &helpers {
        names.extend(knob::env_names_set(&h.item.text));
    }
    let _ = writeln!(out, "## Duration knobs\n");
    let uses = knob_uses(&mut tree, &names);
    if uses.is_empty() {
        let _ = writeln!(out, "none: no environment variable a changed test sets reaches a sleep, a timeout or a deadline.");
    }
    let mut shown: BTreeSet<String> = BTreeSet::new();
    for u in &uses {
        let mut lines = vec![format!(
            "{}:{}: {}{}",
            u.path,
            u.reads.no,
            u.reads.text,
            if u.followed {
                ""
            } else {
                "   [use not followed]"
            }
        )];
        lines.extend(
            u.sinks
                .iter()
                .filter(|s| s.no != u.reads.no)
                .map(|s| format!("{}:{}: {}", u.path, s.no, s.text)),
        );
        for l in lines {
            if shown.insert(l.clone()) {
                let _ = writeln!(out, "- {l}  (knob {})", u.knob);
            }
        }
    }
    Ok(out)
}

/// A test the reviewed diff adds or changes.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reviewed {
    pub id: String,
    pub file: String,
    pub new: bool,
}

fn tree_at<'a>(git: &'a Git, rev: &'a str) -> Tree<'a> {
    Tree {
        git,
        rev,
        parsed: BTreeMap::new(),
        crates: BTreeMap::new(),
    }
}

/// The tests `rev` adds or changes against `base`, each marked new or changed.
pub fn changed_tests(git: &Git, base: &str, rev: &str) -> Result<Vec<Reviewed>, String> {
    let mut tree = tree_at(git, rev);
    Ok(tests_of(&mut tree, git, base, rev)?
        .into_iter()
        .map(|t| Reviewed {
            id: t.id,
            file: t.file,
            new: t.new,
        })
        .collect())
}

/// The test id of the test function holding `line` of `file` at `rev`.
pub fn test_id_at(git: &Git, rev: &str, file: &str, line: usize) -> Option<String> {
    let mut tree = tree_at(git, rev);
    let p = tree.parsed(file)?;
    rust_src::enclosing_fn(&p.items, line).and_then(Item::test_id)
}

/// The ports and fakes of the crate in `dir` at `rev`, as `(path:line, text)`.
pub fn ports_and_fakes_in(git: &Git, rev: &str, dir: &str) -> Option<Vec<(String, String)>> {
    let dir = dir.trim_matches('/');
    let manifest = if dir.is_empty() {
        "Cargo.toml".to_string()
    } else {
        format!("{dir}/Cargo.toml")
    };
    let info = crate_info(dir, &git.show(rev, &manifest)?);
    Some(ports_and_fakes(&mut tree_at(git, rev), &info))
}

/// The definitions named `name` at `rev`: `(path:line, text)`.
pub fn definitions_of(git: &Git, rev: &str, name: &str) -> Vec<(String, String)> {
    let mut tree = tree_at(git, rev);
    let pattern = format!(
        "(fn|struct|enum|trait|type|const) +{}\\b",
        regex_escape(name)
    );
    let files = tree.rs_with("", &pattern);
    let mut out = Vec::new();
    for f in files {
        if let Some(p) = tree.parsed(&f) {
            out.extend(
                p.items
                    .iter()
                    .filter(|i| i.name == name && i.kind != Kind::Mod)
                    .map(|i| (format!("{f}:{}", i.start), i.text.clone())),
            );
        }
    }
    out
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                vec![c]
            } else {
                vec!['\\', c]
            }
        })
        .collect()
}
