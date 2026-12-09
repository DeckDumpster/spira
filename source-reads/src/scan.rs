//! The tree paths a Rust source reads: `include_str!`, `CARGO_MANIFEST_DIR` joins, the checkout
//! root, the registry loader, and `../` paths handed to the filesystem.

use std::collections::HashMap;

use crate::registry::MANIFEST_DIR;
use crate::rust::{classify, Class};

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
pub fn reads(path: &str, crate_dir: &str, src: &[u8]) -> Vec<(usize, String)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(src: &str) -> Vec<String> {
        reads("a/tests/t.rs", "a", src.as_bytes())
            .into_iter()
            .map(|(_, p)| p)
            .collect()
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
}
