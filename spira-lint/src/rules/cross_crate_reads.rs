//! `cross-crate-reads` — a crate whose sources read a file of another crate, or a path
//! `spira_config::readers` already names, is selected by a change to that file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use crate::lex::rust::{classify, Class};
use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "cross-crate-reads";
const ROOT: &str = "Cargo.toml";
const MAP_FILE: &str = "spira-config/src/readers.rs";
const MANIFEST_DIR: &str = concat!("CARGO_MANIFEST", "_DIR");
const HINT: &str = "a change to a file selects the crates that depend on its owner and the ones \
spira_config::readers names; a test that reads it from anywhere else is not run for that change \
until the path has a row there.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Str(String),
    Punct(u8),
}

/// The length of the run from `from` whose bytes `keep` accepts.
fn run_len(from: usize, end: usize, keep: impl Fn(usize) -> bool) -> usize {
    (from..end).take_while(|&i| keep(i)).count()
}

fn quoted(run: &[u8]) -> Option<Tok> {
    let run = String::from_utf8_lossy(run);
    let (a, z) = (run.find('"')?, run.rfind('"')?);
    (z > a).then(|| Tok::Str(run[a + 1..z].to_string()))
}

fn tokens(src: &[u8]) -> Vec<(Tok, usize)> {
    let cl = classify(src);
    let word =
        |i: usize| cl.class[i] == Class::Code && (src[i].is_ascii_alphanumeric() || src[i] == b'_');
    let mut out = Vec::new();
    let mut line = 1;
    let mut i = 0;
    while i < src.len() {
        let (len, tok) = match cl.class[i] {
            Class::Literal => {
                let n = run_len(i, src.len(), |j| cl.class[j] == Class::Literal);
                (n, quoted(&src[i..i + n]))
            }
            Class::Code if word(i) => {
                let n = run_len(i, src.len(), word);
                let w = String::from_utf8_lossy(&src[i..i + n]).into_owned();
                (n, Some(Tok::Word(w)))
            }
            Class::Code if !src[i].is_ascii_whitespace() => (1, Some(Tok::Punct(src[i]))),
            _ => (1, None),
        };
        out.extend(tok.map(|t| (t, line)));
        line += src[i..i + len].iter().filter(|&&c| c == b'\n').count();
        i += len;
    }
    out
}

/// `base`/`rel` with `.` and `..` applied; `None` above the tree.
fn resolve(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

struct Scan<'a> {
    toks: &'a [(Tok, usize)],
    crate_dir: &'a str,
    file_dir: &'a str,
    fns: HashMap<String, String>,
    /// Functions that join their argument to a door, by the door's path.
    helpers: HashMap<String, String>,
    consts: HashMap<String, String>,
    vars: HashMap<String, String>,
}

impl Scan<'_> {
    fn word(&self, i: usize) -> Option<&str> {
        match self.toks.get(i) {
            Some((Tok::Word(w), _)) => Some(w),
            _ => None,
        }
    }

    fn is(&self, i: usize, p: u8) -> bool {
        matches!(self.toks.get(i), Some((Tok::Punct(c), _)) if *c == p)
    }

    fn string(&self, i: usize) -> Option<&str> {
        match self.toks.get(i) {
            Some((Tok::Str(s), _)) => Some(s),
            _ => None,
        }
    }

    /// The index past the `)` that closes the `(` at `open`.
    fn closing(&self, open: usize) -> usize {
        let mut depth = 0;
        let mut i = open;
        while i < self.toks.len() {
            if self.is(i, b'(') {
                depth += 1;
            } else if self.is(i, b')') {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            i += 1;
        }
        i
    }

    /// An expression naming a place in the tree starting at `i`: its path and the next index.
    fn door(&self, i: usize) -> Option<(String, usize)> {
        let w = self.word(i)?;
        if self.is(i + 1, b'!') {
            return self.macro_door(w, i);
        }
        let call = self.is(i + 1, b'(');
        if matches!(w, "var" | "var_os") && call && self.string(i + 2) == Some(MANIFEST_DIR) {
            return Some((self.crate_dir.to_string(), i + 4));
        }
        if call && self.is(i + 2, b')') {
            return self.call_door(w).map(|b| (b, i + 3));
        }
        let field_or_path = i > 0 && (self.is(i - 1, b'.') || self.is(i - 1, b':'));
        if call || field_or_path {
            return None;
        }
        let bound = self.vars.get(w).or_else(|| self.consts.get(w));
        bound.map(|b| (b.clone(), i + 1))
    }

    fn call_door(&self, name: &str) -> Option<String> {
        match name {
            "manifest_dir" => Some(self.crate_dir.to_string()),
            "checkout_root_for_process" => Some(String::new()),
            "locate_home_for_process" => Some("spira".to_string()),
            _ => self.fns.get(name).cloned(),
        }
    }

    fn macro_door(&self, name: &str, i: usize) -> Option<(String, usize)> {
        match name {
            "include_str" | "include_bytes" | "include" => {
                let rel = self.string(i + 3)?;
                Some((resolve(self.file_dir, rel)?, i + 5))
            }
            "env" if self.string(i + 3) == Some(MANIFEST_DIR) => {
                Some((self.crate_dir.to_string(), i + 5))
            }
            "concat" if self.word(i + 3) == Some("env") => {
                let end = self.closing(i + 2);
                let (dir, next) = self.door(i + 3)?;
                let rel: String = (next..end).filter_map(|at| self.string(at)).collect();
                Some((resolve(&dir, &rel)?, end))
            }
            _ => None,
        }
    }

    /// Follows the `.join("…")` chain after a door: the final path and the next index.
    fn chain(&self, mut path: String, mut i: usize) -> (String, usize) {
        loop {
            if self.is(i, b'?') || self.is(i, b')') {
                i += 1;
                continue;
            }
            if !(self.is(i, b'.') && self.is(i + 2, b'(')) {
                return (path, i);
            }
            match self.word(i + 1) {
                Some("join") => {
                    let at = i + 3 + usize::from(self.is(i + 3, b'&'));
                    let Some(next) = self.string(at).and_then(|s| resolve(&path, s)) else {
                        return (path, i);
                    };
                    path = next;
                }
                Some("parent") => path = resolve(&path, "..").unwrap_or_default(),
                Some(
                    "unwrap" | "expect" | "unwrap_or_else" | "to_path_buf" | "to_owned" | "clone"
                    | "into" | "as_path" | "canonicalize",
                ) => {}
                _ => return (path, i),
            }
            i = self.closing(i + 2);
        }
    }

    /// The first door at or after `i` that is the whole value of a binding, past any
    /// `Path::new(` or `PathBuf::from(` wrapper.
    fn value(&self, mut i: usize) -> Option<(String, usize)> {
        while let Some(w) = self.word(i) {
            if self.is(i + 1, b':') && self.is(i + 2, b':') {
                i += 3;
            } else if matches!(w, "new" | "from") && self.is(i + 1, b'(') {
                i += 2;
            } else {
                break;
            }
        }
        let (base, next) = self.door(i)?;
        Some(self.chain(base, next))
    }

    /// `fn name(..) -> .. { <door chain> }` makes `name()` a door; a function that joins its
    /// own parameter to a door makes `name("…")` a read.
    fn collect_fns(&mut self) {
        for i in 0..self.toks.len() {
            if self.word(i) != Some("fn") || !self.is(i + 2, b'(') {
                continue;
            }
            let Some(name) = self.word(i + 1).map(str::to_string) else {
                continue;
            };
            let after = self.closing(i + 2);
            let Some(open) = (after..self.toks.len().min(after + 24)).find(|&j| self.is(j, b'{'))
            else {
                continue;
            };
            if after == i + 4 {
                match self.value(open + 1) {
                    Some((path, next)) if self.is(next, b'}') => {
                        self.fns.insert(name, path);
                    }
                    _ => {}
                }
            } else if let Some(base) = self.joined_param(i + 3, after, open) {
                self.helpers.insert(name, base);
            }
        }
    }

    /// The door the body at `open` joins one of the parameters in `from..to` to.
    fn joined_param(&self, from: usize, to: usize, open: usize) -> Option<String> {
        let params: Vec<&str> = (from..to)
            .filter(|&j| self.is(j + 1, b':') && !self.is(j + 2, b':'))
            .filter_map(|j| self.word(j))
            .collect();
        let body_end = (open..self.toks.len())
            .find(|&j| self.word(j) == Some("fn"))
            .unwrap_or(self.toks.len());
        (open..body_end).find_map(|j| {
            let (base, next) = self.door(j)?;
            let (path, end) = self.chain(base, next);
            let at = end + 3 + usize::from(self.is(end + 3, b'&'));
            let joins = self.is(end, b'.') && self.word(end + 1) == Some("join");
            let param = self.word(at).is_some_and(|w| params.contains(&w));
            (joins && param).then_some(path)
        })
    }

    /// `const NAME: T = <door chain>;` makes `NAME` a door throughout the file.
    fn collect_consts(&mut self) {
        for i in 0..self.toks.len() {
            if !matches!(self.word(i), Some("const" | "static")) || !self.is(i + 2, b':') {
                continue;
            }
            let Some(name) = self.word(i + 1).map(str::to_string) else {
                continue;
            };
            let Some(eq) = (i + 3..self.toks.len().min(i + 16)).find(|&j| self.is(j, b'=')) else {
                continue;
            };
            match self.value(eq + 1) {
                Some((path, next)) if self.is(next, b';') => {
                    self.consts.insert(name, path);
                }
                _ => {}
            }
        }
    }

    /// A path a call at `i` names by itself: a helper's argument, or a `../` literal handed to
    /// the filesystem, which a test resolves from its crate's directory.
    fn call_read(&self, i: usize) -> Option<String> {
        let w = self.word(i)?;
        if !self.is(i + 1, b'(') {
            return None;
        }
        let arg = self.string(i + 2 + usize::from(self.is(i + 2, b'&')))?;
        let qualified_by = |q: &str| i >= 3 && self.is(i - 1, b':') && self.word(i - 3) == Some(q);
        let opens = matches!(w, "read_to_string" | "read_dir" | "read")
            || (w == "open" && qualified_by("File"))
            || (w == "new" && qualified_by("Path"))
            || (w == "from" && qualified_by("PathBuf"));
        if opens && arg.starts_with("../") {
            return resolve(self.crate_dir, arg);
        }
        let method = i > 0 && (self.is(i - 1, b'.') || self.is(i - 1, b':'));
        let base = self.helpers.get(w).filter(|_| !method)?;
        resolve(base, arg)
    }

    /// `let name = <door chain>;` makes `name` a door; any other binding of it ends that.
    fn bind(&mut self, i: usize) -> Option<usize> {
        let at = i + 1 + usize::from(self.word(i + 1) == Some("mut"));
        let name = self.word(at)?.to_string();
        if !self.is(at + 1, b'=') {
            return None;
        }
        match self.value(at + 2) {
            Some((path, next)) if self.is(next, b';') => self.vars.insert(name, path),
            _ => self.vars.remove(&name),
        };
        Some(at + 2)
    }

    /// The registry a `Registry::from_dirs(<door chain>)` at `i` loads.
    fn registry_of(&self, i: usize) -> Option<String> {
        if self.word(i) != Some("from_dirs") || !self.is(i + 1, b'(') {
            return None;
        }
        let at = i + 2 + usize::from(self.is(i + 2, b'&'));
        resolve(&self.value(at)?.0, "conf.d")
    }

    /// Every `(line, path)` the file names through a door.
    fn run(&mut self) -> Vec<(usize, String)> {
        self.collect_consts();
        self.collect_fns();
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.toks.len() {
            let line = self.toks[i].1;
            match self.word(i) {
                Some("fn") => self.vars.clear(),
                Some("let") => {
                    if let Some(next) = self.bind(i) {
                        i = next;
                        continue;
                    }
                }
                _ => {}
            }
            out.extend(self.registry_of(i).map(|p| (line, p)));
            out.extend(self.call_read(i).map(|p| (line, p)));
            if let Some((base, next)) = self.door(i) {
                let (path, end) = self.chain(base, next);
                out.push((line, path));
                i = end.max(i + 1);
                continue;
            }
            i += 1;
        }
        out
    }
}

/// The tree paths the `.rs` file at `path`, in the crate at `crate_dir`, reads.
pub(crate) fn reads(path: &str, crate_dir: &str, src: &[u8]) -> Vec<(usize, String)> {
    let toks = tokens(src);
    let file_dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    Scan {
        toks: &toks,
        crate_dir,
        file_dir,
        fns: HashMap::new(),
        helpers: HashMap::new(),
        consts: HashMap::new(),
        vars: HashMap::new(),
    }
    .run()
}

/// The map's two answers for a path; a directory is asked with its trailing `/`.
pub struct Map {
    /// Rows whose crates' dependents follow.
    pub expanding: fn(&str) -> Vec<&'static str>,
    /// Rows whose crates alone follow.
    pub alone: fn(&str) -> Vec<&'static str>,
}

struct Package {
    name: String,
    deps: Vec<String>,
}

fn package(tree: &Tree, dir: &str) -> Result<Package, LintError> {
    let path = format!("{dir}/Cargo.toml");
    let manifest: toml::Table = tree
        .read_text(&path)
        .parse()
        .map_err(|e| LintError::Refused(format!("{path}: {e}")))?;
    let name = manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .ok_or_else(|| LintError::Refused(format!("{path} has no [package] name")))?
        .to_string();
    let deps = ["dependencies", "dev-dependencies", "build-dependencies"]
        .iter()
        .filter_map(|k| manifest.get(*k).and_then(|d| d.as_table()))
        .flatten()
        .filter_map(|(_, d)| d.get("path").and_then(|p| p.as_str()))
        .filter_map(|p| resolve(dir, p))
        .collect();
    Ok(Package { name, deps })
}

/// `seed` crate dirs plus every crate that depends on one of them, through any number of others.
fn with_dependents(
    mut seed: BTreeSet<String>,
    crates: &BTreeMap<String, Package>,
) -> BTreeSet<String> {
    loop {
        let before = seed.len();
        let more: Vec<String> = crates
            .iter()
            .filter(|(_, p)| p.deps.iter().any(|d| seed.contains(d)))
            .map(|(dir, _)| dir.clone())
            .collect();
        seed.extend(more);
        if seed.len() == before {
            return seed;
        }
    }
}

fn owner<'a>(path: &str, crates: &'a BTreeMap<String, Package>) -> Option<&'a str> {
    crates
        .keys()
        .filter(|d| {
            path.strip_prefix(d.as_str())
                .is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
        .max_by_key(|d| d.len())
        .map(String::as_str)
}

fn workspace(tree: &Tree) -> Result<BTreeMap<String, Package>, LintError> {
    let root: toml::Table = tree
        .read_text(ROOT)
        .parse()
        .map_err(|e| LintError::Refused(format!("{ROOT}: {e}")))?;
    let members = tree
        .workspace_members(&root)
        .ok_or_else(|| LintError::Refused(format!("{ROOT} has no [workspace] members")))?;
    let mut crates = BTreeMap::new();
    for dir in members {
        let package = package(tree, &dir)?;
        crates.insert(dir, package);
    }
    Ok(crates)
}

impl Map {
    /// Whether a change to `path` leaves the crate at `dir`, which reads it, unselected.
    fn misses(&self, path: &str, dir: &str, crates: &BTreeMap<String, Package>) -> bool {
        let owned_by = owner(path, crates);
        if owned_by == Some(dir) {
            return false;
        }
        let expanding = (self.expanding)(path);
        let alone = (self.alone)(path);
        if owned_by.is_none() && expanding.is_empty() && alone.is_empty() {
            return false;
        }
        if alone.contains(&crates[dir].name.as_str()) {
            return false;
        }
        let seed = crates
            .iter()
            .filter(|(_, p)| expanding.contains(&p.name.as_str()))
            .map(|(d, _)| d.clone())
            .chain(owned_by.map(str::to_string))
            .collect();
        !with_dependents(seed, crates).contains(dir)
    }
}

pub struct CrossCrateReads {
    map: Map,
    checked: Mutex<Option<usize>>,
}

impl CrossCrateReads {
    pub fn new(map: Map) -> CrossCrateReads {
        CrossCrateReads {
            map,
            checked: Mutex::new(None),
        }
    }
}

impl Default for CrossCrateReads {
    fn default() -> Self {
        CrossCrateReads::new(Map {
            expanding: spira_config::readers::expanding_readers_of,
            alone: spira_config::readers::test_readers_of,
        })
    }
}

impl Rule for CrossCrateReads {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == ROOT || e.path.ends_with(".rs")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        *self.checked.lock().unwrap() = None;
        let scope = crate::scope(tree, self)?;
        let crates = workspace(tree)?;
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let mut scanned = 0;
        for e in scope.into_iter().filter(|e| e.path.ends_with(".rs")) {
            let (Some(dir), Some(src)) = (owner(&e.path, &crates), tree.content(e)) else {
                continue;
            };
            scanned += 1;
            let reader = crates[dir].name.as_str();
            // A row without the `/` names one file, so it would not select for a file under it.
            let missed = reads(&e.path, dir, src)
                .into_iter()
                .map(|(line, path)| match tree.root.join(&path).is_dir() {
                    true => (line, format!("{path}/")),
                    false => (line, path),
                })
                .filter(|(_, path)| self.map.misses(path, dir, &crates));
            for (line, path) in missed {
                if !seen.insert((reader.to_string(), path.clone())) {
                    continue;
                }
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(line),
                    message: format!(
                        "{reader} reads {path}, and a change to it does not select {reader}: add \
                         (\"{path}\", &[\"{reader}\"]) to TEST_READERS in {MAP_FILE}"
                    ),
                });
            }
        }
        if scanned == 0 {
            return Err(LintError::Refused(
                "no .rs file of a workspace member in scope — nothing to judge".into(),
            ));
        }
        *self.checked.lock().unwrap() = Some(scanned);
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked
            .lock()
            .unwrap()
            .map(|n| (n, "files".to_string()))
    }

    fn hint(&self) -> &'static str {
        HINT
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(CrossCrateReads::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn none(_: &str) -> Vec<&'static str> {
        Vec::new()
    }

    fn lists_a(path: &str) -> Vec<&'static str> {
        match path {
            "b/Cargo.toml" => vec!["a"],
            _ => Vec::new(),
        }
    }

    /// Crates `a` and `b`, `a/tests/t.rs` holding `src`; `a_manifest` is appended to `a`'s.
    fn tree(t: &TempDir, src: &str, a_manifest: &str) -> Tree {
        t.write(ROOT, "[workspace]\nmembers = [\"a\", \"b\"]\n");
        t.write(
            "a/Cargo.toml",
            &format!("[package]\nname = \"a\"\n{a_manifest}"),
        );
        t.write("b/Cargo.toml", "[package]\nname = \"b\"\n");
        t.write("a/tests/t.rs", src);
        Tree::from_paths(t.path(), [ROOT, "a/tests/t.rs"], std::iter::empty::<&str>())
    }

    fn found(tree: &Tree, alone: fn(&str) -> Vec<&'static str>) -> Vec<Finding> {
        CrossCrateReads::new(Map {
            expanding: none,
            alone,
        })
        .check(tree)
        .unwrap()
    }

    fn paths(src: &str) -> Vec<String> {
        reads("a/tests/t.rs", "a", src.as_bytes())
            .into_iter()
            .map(|(_, p)| p)
            .collect()
    }

    const READS_B: &str =
        "fn f() { let _ = std::fs::read(testkit::manifest_dir().join(\"../b/Cargo.toml\")); }\n";

    #[test_id(t64r1yh)]
    #[test]
    fn a_read_of_another_crates_file_with_no_row_names_the_file_the_path_and_the_map() {
        let t = TempDir::new("ccr-plant");
        let got = found(&tree(&t, READS_B, ""), none);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].path.as_str(), got[0].line),
            ("a/tests/t.rs", Some(1))
        );
        for want in ["a reads b/Cargo.toml", MAP_FILE, "TEST_READERS"] {
            assert!(got[0].message.contains(want), "{want}: {}", got[0].message);
        }
    }

    #[test_id(tkd9b7h)]
    #[test]
    fn a_row_for_the_reader_or_a_dependency_on_the_owner_selects_it_already() {
        let t = TempDir::new("ccr-covered");
        assert_eq!(found(&tree(&t, READS_B, ""), lists_a), []);
        let dep = "[dev-dependencies]\nb = { path = \"../b\" }\n";
        assert_eq!(found(&tree(&t, READS_B, dep), none), []);
    }

    #[test_id(t207tnx)]
    #[test]
    fn a_path_outside_every_crate_is_judged_once_the_map_names_it() {
        fn names_c(path: &str) -> Vec<&'static str> {
            match path {
                "x/y.toml" => vec!["c"],
                _ => Vec::new(),
            }
        }
        let src = "fn f() { let _ = include_str!(\"../../x/y.toml\"); }\n";
        let t = TempDir::new("ccr-outside");
        assert_eq!(found(&tree(&t, src, ""), none), []);
        assert_eq!(found(&tree(&t, src, ""), names_c).len(), 1);
    }

    #[test_id(t4a6aoo)]
    #[test]
    fn each_way_of_naming_the_tree_resolves_to_a_repo_path() {
        for src in [
            "fn f() { include_str!(\"../../b/x\"); }",
            "fn f() { Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../b/x\"); }",
            "const X: &str = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../b/x\");",
            "fn f() { checkout_root_for_process().unwrap().join(\"b\").join(\"x\"); }",
            "fn f() { testkit::manifest_dir().parent().unwrap().join(\"b/x\"); }",
            "fn root() -> PathBuf { checkout_root_for_process().unwrap() }\n\
             fn f() { let ws = root(); ws.join(\"b/x\"); }",
            "fn root() -> PathBuf { manifest_dir().join(\"..\").canonicalize().unwrap() }\n\
             fn f() { root().join(\"b/x\"); }",
            "fn f() { std::fs::read_to_string(\"../b/x\"); }",
            "fn f() { File::open(Path::new(\"../b/x\")); }",
            "const ROOT: &str = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/..\");\n\
             fn f() { Path::new(ROOT).join(\"b/x\"); }",
            "fn read(rel: &str) -> String { fs::read_to_string(manifest_dir().join(\"..\").join(rel)) }\n\
             fn f() { read(\"b/x\"); }",
        ] {
            assert!(paths(src).contains(&"b/x".to_string()), "{src}");
        }
    }

    #[test_id(tv29s0l)]
    #[test]
    fn a_comment_a_literal_a_scratch_directory_and_a_rebound_name_are_not_reads() {
        for src in [
            "// include_str!(\"../../b/x\")\nfn f() {}",
            "fn f() { let s = \"include_str!(\\\"../../b/x\\\")\"; }",
            "fn f() { let ws = TempDir::new(\"t\"); ws.join(\"b/x\"); }",
            "fn f() { let ws = manifest_dir(); let ws = scratch(); ws.join(\"../b/x\"); }",
            "fn f() { let ws = manifest_dir(); }\nfn g(ws: &Path) { ws.join(\"../b/x\"); }",
        ] {
            assert!(!paths(src).iter().any(|p| p == "b/x"), "{src}");
        }
    }

    #[test_id(tuk94un)]
    #[test]
    fn following_the_advice_for_a_directory_read_selects_for_a_file_under_it() {
        fn advised(path: &str) -> Vec<&'static str> {
            match path.starts_with("b/tests/") {
                true => vec!["a"],
                false => Vec::new(),
            }
        }
        fn file_row(path: &str) -> Vec<&'static str> {
            match path {
                "b/tests" => vec!["a"],
                _ => Vec::new(),
            }
        }
        let src = "fn f() { std::fs::read_dir(manifest_dir().join(\"../b/tests\")); }\n";
        let t = TempDir::new("ccr-dir");
        t.write("b/tests/x.rs", "");
        let got = found(&tree(&t, src, ""), file_row);
        assert!(
            got.len() == 1 && got[0].message.contains("(\"b/tests/\", &[\"a\"])"),
            "{got:?}"
        );
        assert_eq!(found(&tree(&t, src, ""), advised), []);
        assert_eq!(advised("b/tests/x.rs"), ["a"]);
    }

    #[test_id(tcv15kl)]
    #[test]
    fn a_workspace_with_no_member_source_is_refused() {
        let t = TempDir::new("ccr-empty");
        t.write(ROOT, "[workspace]\nmembers = []\n");
        let tree = Tree::from_paths(t.path(), [ROOT], std::iter::empty::<&str>());
        assert!(matches!(
            CrossCrateReads::default().check(&tree),
            Err(LintError::Refused(m)) if m.contains("no .rs file")
        ));
    }

    #[test_id(t9ynexf)]
    #[test]
    fn glob_members_with_an_exclude_judge_exactly_the_crate_directories() {
        let t = TempDir::new("ccr-glob");
        let reads_b = |from: &str| {
            format!("fn f() {{ let _ = std::fs::read(testkit::manifest_dir().join(\"{from}/b/Cargo.toml\")); }}\n")
        };
        let files = [
            (
                ROOT,
                "[workspace]\nmembers = [\"*\", \"cockpit/*\"]\nexclude = [\"skip\"]\n".to_string(),
            ),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n".to_string()),
            ("a/tests/t.rs", reads_b("..")),
            ("b/Cargo.toml", "[package]\nname = \"b\"\n".to_string()),
            (
                "cockpit/ops/Cargo.toml",
                "[package]\nname = \"ops\"\n".to_string(),
            ),
            ("cockpit/ops/tests/t.rs", reads_b("../..")),
            (
                "skip/Cargo.toml",
                "[package]\nname = \"skip\"\n".to_string(),
            ),
            ("skip/tests/t.rs", reads_b("..")),
            ("nodir/tests/t.rs", reads_b("..")),
        ];
        for (path, text) in &files {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            files.iter().map(|(p, _)| p.to_string()),
            std::iter::empty::<&str>(),
        );
        let got: Vec<String> = found(&tree, none).iter().map(|f| f.path.clone()).collect();
        assert_eq!(got, ["a/tests/t.rs", "cockpit/ops/tests/t.rs"], "{got:?}");
    }
}
