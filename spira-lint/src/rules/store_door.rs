//! `store-door` — only the store's own door invokes dolt, and nothing in production invokes bd.
//! Everything else reads and writes the store through spira-lc, so one program owns its
//! credentials, deadlines and lifecycle rules. A box needs no bd, so the doors that operate
//! dolt are not doors for bd. Three forms are refused: a Rust `Command::new`/`bounded`/`bounded_for` of
//! `dolt`, `bd`, `bd-embedded` or `bdq` — by literal, or by a name its crate binds from a program key (`SPIRA_BD`,
//! `SPIRA_DOLT_BIN`) — a shell command word that names either (`bd`, `$SPIRA_BD`, …), and a
//! MySQL connection to the dolt server.
//!
//! `STORE_DOOR_CONSIDERED="<why>"` on the offending line passes it and logs the reason.
//! Executors that predate the rule are counted per file in `spira-lint/store-door-allow`, which
//! only shrinks: a file over its count, or unlisted, is refused; one under it passes, so
//! migrations that lower the same file do not collide.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;

use crate::lex::cover::Covered;
use crate::lex::{rust, shell};
use crate::rules::call_deadline::parse_count_allow;
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct StoreDoor;

const NAME: &str = "store-door";
const OVERRIDE: &str = "STORE_DOOR_CONSIDERED=";
const ALLOW_FILE: &str = "spira-lint/store-door-allow";

/// What a door admits: everything (test fixtures and the detectors' own text), or the dolt
/// server and its SQL but never bd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Door {
    Everything,
    Dolt,
}

/// Path prefixes (or exact files) allowed to invoke the store, each with why.
const DOORS: &[(&str, Door, &str)] = &[
    (
        "spira-lc/",
        Door::Dolt,
        "the door: the one program that talks to the stores",
    ),
    (
        "spira-lint/",
        Door::Everything,
        "the rule's own fixtures and detectors name the programs it refuses",
    ),
    (
        "lifecycle-guard/",
        Door::Everything,
        "detectors for direct bd calls carry them as fixtures",
    ),
    (
        "testenv/",
        Door::Everything,
        "builds and tears down the throwaway fixture databases tests run on",
    ),
    (
        "install/",
        Door::Dolt,
        "starts the dolt server and asks it a first query before the store exists",
    ),
    (
        "spira/testdb",
        Door::Everything,
        "throwaway fixture database on an embedded dolt",
    ),
    (
        "spira/dolt-",
        Door::Dolt,
        "operates the dolt server process",
    ),
    (
        "spira/test-",
        Door::Everything,
        "legacy: suite fixtures drive the throwaway store they created; shrink-only",
    ),
    (
        "store-persist/",
        Door::Dolt,
        "legacy: the persistence probe operates dolt itself; shrink-only",
    ),
    (
        "spira/lc-backup.sh",
        Door::Dolt,
        "legacy: dolt backup and restore of the stores; shrink-only",
    ),
];

fn door(path: &str) -> Option<Door> {
    DOORS
        .iter()
        .find(|(p, _, _)| path.starts_with(p))
        .map(|(_, d, _)| *d)
}

/// The programs a scan refuses: every store program, or bd alone behind a dolt door.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    Store,
    BdOnly,
}

struct Matchers {
    read: Regex,
    literal: Regex,
    shell_var: Regex,
    bases: &'static [&'static str],
}

impl Matchers {
    fn build(keys: &str, names: &str, vars: &str, bases: &'static [&'static str]) -> Matchers {
        let compile = |p: String| Regex::new(&p).expect("static regex");
        Matchers {
            read: compile(format!(r#"^[A-Za-z_][\w:.]*\s*\(\s*"(?:{keys})""#)),
            literal: compile(format!(
                r#"^\s*(?:"(?:[^"]*/)?(?:{names})"|[\w:]*\btool\s*\(\s*"(?:{names})"\s*\)\s*\??)\s*(?:(?:\.(?:to_string|to_owned|into)\(\)|\.\s*clone\(\))?\s*(?:$|[,;)}}])|\.\s*(?:unwrap|expect|unwrap_or\w*)\s*\()"#
            )),
            shell_var: compile(format!(
                r"^\$(?:\{{(?:{vars})(?::?[-=][^}}]*)?\}}|(?:{vars})$)"
            )),
            bases,
        }
    }
}

impl Refused {
    fn matchers(self) -> &'static Matchers {
        static STORE: OnceLock<Matchers> = OnceLock::new();
        static BD: OnceLock<Matchers> = OnceLock::new();
        match self {
            Refused::Store => STORE.get_or_init(|| {
                Matchers::build(
                    "SPIRA_BD|SPIRA_DOLT_BIN",
                    "dolt|bd-embedded|bdq|bd",
                    "SPIRA_BD|SPIRA_BDQ|SPIRA_DOLT_BIN|DOLT|BD|BDQ|BD_BIN",
                    &["dolt", "bd", "bd-embedded", "bdq", "bdjson"],
                )
            }),
            Refused::BdOnly => BD.get_or_init(|| {
                Matchers::build(
                    "SPIRA_BD|SPIRA_BDQ",
                    "bd-embedded|bdq|bd",
                    "SPIRA_BD|SPIRA_BDQ|BD|BDQ|BD_BIN",
                    &["bd", "bd-embedded", "bdq", "bdjson"],
                )
            }),
        }
    }
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

/// An expression that evaluates to a store program: a read of a program key
/// (`cfg("SPIRA_BD")?`, `self.env("SPIRA_DOLT_BIN").unwrap_or(…)`), or a path to a name already
/// bound to one (`&self.bd`, `cfg.bd_bin.clone()`).
fn is_program(expr: &str, tainted: &BTreeSet<String>, refused: Refused) -> bool {
    static PATH: OnceLock<Regex> = OnceLock::new();
    let e = expr.trim_start();
    let e = e
        .strip_prefix("match ")
        .unwrap_or(e)
        .trim_start_matches(['&', ' ']);
    let e = e.strip_prefix("mut ").unwrap_or(e);
    if refused.matchers().read.is_match(e) {
        return true;
    }
    let path = r"^(?:[A-Za-z_]\w*\s*\.\s*)*([A-Za-z_]\w*)\s*(?:\.(?:clone|to_string|to_owned|as_str|as_ref|into)\(\)|\?)*\s*(?:$|[,;)}{])";
    re(&PATH, path)
        .captures(e)
        .is_some_and(|c| tainted.contains(&c[1]))
}

/// Each name a line binds, with the text it is bound to: a `let`'s pattern, a `field:`
/// initialiser, or an assignment.
fn bindings(line: &str) -> Vec<(String, &str)> {
    static BIND: OnceLock<Regex> = OnceLock::new();
    let b = line.as_bytes();
    let mut out = Vec::new();
    let pat = r"\blet\s+(?:mut\s+)?([A-Za-z_]\w*)\s*(?::[^=;]*)?=|([A-Za-z_]\w*)\s*([:=])";
    for c in re(&BIND, pat).captures_iter(line) {
        let name = match (c.get(1), c.get(2), c.get(3)) {
            (Some(n), _, _) => n,
            (None, Some(n), Some(op)) => {
                let prev = n.start().checked_sub(1).map(|i| b[i]);
                let next = b.get(op.end()).copied();
                let ok = match op.as_str() {
                    ":" => next != Some(b':') && prev != Some(b':'),
                    _ => !matches!(next, Some(b'=' | b'>')),
                };
                if !ok {
                    continue;
                }
                n
            }
            _ => continue,
        };
        if !matches!(name.as_str(), "self" | "Self" | "mut") {
            out.push((name.as_str().to_string(), &line[c.get(0).unwrap().end()..]));
        }
    }
    out
}

/// Every name a crate binds to a store program, followed to a fixed point.
fn tainted_names(texts: &[String], refused: Refused) -> BTreeSet<String> {
    let mut tainted = BTreeSet::new();
    loop {
        let before = tainted.len();
        for line in texts.iter().flat_map(|t| t.lines()) {
            for (name, rhs) in bindings(line) {
                // A one-letter name is a closure's or a loop's, reused for anything in a crate.
                if name.len() > 1
                    && !tainted.contains(&name)
                    && (is_program(rhs, &tainted, refused) || names_store_literally(rhs, refused))
                {
                    tainted.insert(name);
                }
            }
        }
        if tainted.len() == before {
            return tainted;
        }
    }
}

/// The first argument of the call whose `(` is at `open`: up to the `,` or `)` that closes it.
fn first_arg(text: &str, open: usize) -> &str {
    let b = text.as_bytes();
    let mut depth = 0usize;
    for (i, &c) in b.iter().enumerate().skip(open + 1) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => return &text[open + 1..i],
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => return &text[open + 1..i],
            _ => {}
        }
    }
    &text[open + 1..]
}

pub(crate) fn line_at(text: &str, at: usize) -> usize {
    1 + text.as_bytes()[..at]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

pub(crate) fn rust_text(src: &[u8]) -> String {
    String::from_utf8_lossy(&rust::classify(src).without_comments()).into_owned()
}

/// `"bd"`, `"/opt/x/bdq"`, or `tool("bdq")?`: a refused program named outright.
fn names_store_literally(expr: &str, refused: Refused) -> bool {
    refused
        .matchers()
        .literal
        .is_match(expr.trim_start().trim_start_matches('&'))
}

/// The top-level elements of an array literal whose `[` has been consumed.
fn elements(rest: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in rest.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ']' | ')' | '}' if depth == 0 => {
                out.push(&rest[start..i]);
                return out;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&rest[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&rest[start..]);
    out
}

/// Hits as byte offsets.
fn rust_hits(
    text: &str,
    tainted: &BTreeSet<String>,
    refused: Refused,
) -> Vec<(usize, &'static str)> {
    static CMD: OnceLock<Regex> = OnceLock::new();
    static SQL: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for m in re(
        &CMD,
        r"\b(?:Command::new|bounded|bounded_for)\s*\(|\.(arg|args)\s*\(|\bprog\s*:",
    )
    .find_iter(text)
    {
        let arg = first_arg(text, m.end() - 1);
        let hit = if m.as_str().starts_with(".args") {
            // A wrapper's argv: `.args([secs, &bd, "-C", db])`.
            let inner = arg
                .trim()
                .trim_start_matches('&')
                .trim_start_matches("vec!")
                .trim();
            inner.strip_prefix('[').is_some_and(|rest| {
                elements(rest)
                    .iter()
                    .any(|e| is_program(e, tainted, refused))
            })
        } else if m.as_str().starts_with("prog") {
            // A spawn spec's program field: `Spec { prog: &self.bdq, … }`.
            names_store_literally(arg, refused) || is_program(arg, tainted, refused)
        } else if m.as_str().starts_with(".arg") {
            is_program(arg, tainted, refused)
        } else {
            names_store_literally(arg, refused) || is_program(arg, tainted, refused)
        };
        if hit {
            out.push((m.start(), "invokes dolt or bd directly"));
        }
    }
    let sql = re(
        &SQL,
        r#"mysql://|\bmysql_async\b|\bsqlx::mysql\b|\buse\s+mysql\b|\bmysql::"#,
    );
    if refused == Refused::Store {
        out.extend(
            sql.find_iter(text)
                .map(|m| (m.start(), "connects to the dolt server over MySQL")),
        );
    }
    out
}

/// A command word that names a refused program: `bd`/`dolt` by path, or a parameter the
/// config fills with one (`$SPIRA_BD`, `${SPIRA_DOLT_BIN:-dolt}`, …).
fn store_program(word: &str, refused: Refused) -> bool {
    let m = refused.matchers();
    let base = word.rsplit('/').next().unwrap_or("");
    m.bases.contains(&base) || m.shell_var.is_match(word)
}

/// The argv a wrapper (`exec`, `command`, `timeout DUR`) runs.
pub(crate) fn unwrapped(argv: &[shell::Word]) -> &[shell::Word] {
    let mut a = argv;
    loop {
        match a.first().map(|w| w.unquoted()).as_deref() {
            Some("exec" | "command") => a = &a[1..],
            Some("timeout") => {
                let opts = a[1..].iter().take_while(|w| w.raw.starts_with('-')).count();
                a = a.get(2 + opts..).unwrap_or(&[]);
            }
            _ => return a,
        }
    }
}

fn shell_hits(src: &[u8], refused: Refused) -> Vec<(usize, &'static str)> {
    static SQL: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for cmd in shell::parse(src) {
        let (_, argv) = cmd.split_env();
        let Some(head) = unwrapped(argv).first() else {
            continue;
        };
        let name = head.unquoted();
        if store_program(&name, refused) {
            out.push((head.line, "invokes dolt or bd directly"));
        } else if refused == Refused::Store && name.rsplit('/').next() == Some("mysql") {
            out.push((head.line, "connects to the dolt server over MySQL"));
        }
    }
    let sql = re(&SQL, r"mysql://");
    for (i, l) in String::from_utf8_lossy(src).lines().enumerate() {
        if refused == Refused::Store && !l.trim_start().starts_with('#') && sql.is_match(l) {
            out.push((i + 1, "connects to the dolt server over MySQL"));
        }
    }
    out
}

/// Rust hits (byte offsets into `text`) as line numbers, dropping and logging each one whose
/// statement a `<key><why>` comment covers.
pub(crate) fn uncovered<T>(
    rule: &str,
    key: &str,
    path: &str,
    src: &[u8],
    text: &str,
    hits: Vec<(usize, T)>,
) -> Vec<(usize, T)> {
    let cl = rust::classify(src);
    let covered = Covered::new(&cl, |c| String::from_utf8_lossy(c).contains(key));
    let lines: Vec<&[u8]> = src.split(|b| *b == b'\n').collect();
    let mut out = Vec::new();
    for (at, hit) in hits {
        let n = line_at(text, at);
        let on_line = lines
            .get(n - 1)
            .is_some_and(|l| String::from_utf8_lossy(l).contains(key));
        match covered.by(at).filter(|_| !on_line) {
            Some(c) => {
                let c = String::from_utf8_lossy(c);
                let reason = c
                    .split_once(key)
                    .map_or("", |(_, r)| r)
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'');
                eprintln!("{rule}: considered {path}:{n}: {reason}");
            }
            None => out.push((n, hit)),
        }
    }
    out
}

/// The hits of one file as findings; overridden lines are logged and dropped.
fn scan(path: &str, src: &[u8], hits: Vec<(usize, &'static str)>) -> Vec<Finding> {
    let text = String::from_utf8_lossy(src);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (n, why) in hits {
        let line = lines.get(n - 1).copied().unwrap_or("");
        if let Some(i) = line.find(OVERRIDE) {
            let reason = line[i + OVERRIDE.len()..]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            eprintln!("{NAME}: considered {path}:{n}: {reason}");
            continue;
        }
        out.push(Finding {
            rule: NAME,
            path: path.to_string(),
            line: Some(n),
            message: format!("{why}: {}", line.trim()),
        });
    }
    out
}

/// The crate a Rust file belongs to: the path before its `src/`, `tests/`, `benches/` or
/// `examples/`; names flow between a crate's files, so taint is collected per crate.
pub(crate) fn crate_of(path: &str) -> &str {
    ["src/", "tests/", "benches/", "examples/"]
        .iter()
        .filter_map(|d| path.find(&format!("/{d}")))
        .min()
        .map_or_else(
            || path.rsplit_once('/').map_or("", |(d, _)| d),
            |i| &path[..i],
        )
}

/// A Rust file's path, source, and source with comments blanked.
type RustFile<'t> = (&'t str, &'t [u8], String);

fn is_script(e: &Entry) -> bool {
    e.path.ends_with(".sh") || e.path.ends_with(".bash")
}

/// Every unexcused executor in the walk, before the allow list.
fn violations(tree: &Tree) -> Result<Vec<Finding>, LintError> {
    let files = crate::scope(tree, &StoreDoor)?;
    let mut crates: BTreeMap<&str, (Refused, Vec<RustFile>)> = BTreeMap::new();
    let mut out = Vec::new();
    for e in &files {
        let refused = match door(&e.path) {
            Some(Door::Everything) => continue,
            Some(Door::Dolt) => Refused::BdOnly,
            None => Refused::Store,
        };
        let Some(c) = tree.content(e) else { continue };
        if e.path.ends_with(".rs") {
            crates
                .entry(crate_of(&e.path))
                .or_insert_with(|| (refused, Vec::new()))
                .1
                .push((&e.path, c, rust_text(c)));
        } else {
            out.extend(scan(&e.path, c, shell_hits(c, refused)));
        }
    }
    for (refused, files) in crates.values() {
        let texts: Vec<String> = files.iter().map(|(_, _, t)| t.clone()).collect();
        let tainted = tainted_names(&texts, *refused);
        for (path, src, text) in files {
            let hits = uncovered(
                NAME,
                OVERRIDE,
                path,
                src,
                text,
                rust_hits(text, &tainted, *refused),
            );
            out.extend(scan(path, src, hits));
        }
    }
    Ok(out)
}

/// The allow file's text for the tree as it stands: what `--emit-allow` prints.
pub fn render_allow(tree: &Tree) -> Result<String, LintError> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in violations(tree)? {
        *counts.entry(f.path).or_default() += 1;
    }
    let mut s = String::from(
        "# store-door: files that execute bd, bd-embedded, bdq or dolt, as `<count> <path>`. Generated:\n\
# spira-lint --only store-door --emit-allow.\n\
#\n\
# SHRINK-ONLY. A count goes down as callers move to spira-lc; nothing is raised for a NEW\n\
# executor. A count above the file's is refused; a count below it passes.\n",
    );
    for (p, n) in counts {
        s.push_str(&format!("{n} {p}\n"));
    }
    Ok(s)
}

impl Rule for StoreDoor {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        (e.path.ends_with(".rs") || is_script(e)) && !e.path.starts_with("target/")
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let allow = parse_count_allow(ALLOW_FILE, &tree.read_text(ALLOW_FILE))?;
        let mut by_path: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
        for f in violations(tree)? {
            by_path.entry(f.path.clone()).or_default().push(f);
        }
        let mut out = Vec::new();
        for (path, fs) in by_path {
            let allowed = allow.get(&path).map_or(0, |a| a.0);
            if fs.len() <= allowed {
                continue;
            }
            let note = if allowed == 0 {
                String::new()
            } else {
                format!(" ({} allowed, {} found)", allowed, fs.len())
            };
            out.extend(fs.into_iter().map(|mut f| {
                f.message.push_str(&note);
                f
            }));
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "Only spira-lc talks to the store. Read state with spira-lc and write content through \
`spira-lc content <verb>`; add the verb to spira-lc/src/content.rs `check()` if it is missing. \
Existing executors are counted in spira-lint/store-door-allow, which only shrinks; regenerate \
with `spira-lint --only store-door --emit-allow`. A reasoned exception carries \
STORE_DOOR_CONSIDERED=\"<why>\" on the line."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(StoreDoor)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        StoreDoor
            .check(&tree)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tbaukhw)]
    #[test]
    fn rust_form_is_caught() {
        let t = TempDir::new("sd-rs");
        t.write("foo/src/a.rs", "fn f() { Command::new(\"dolt\").arg(\"sql\"); }\nfn g() { Command::new(\"/opt/x/bd\"); }\n");
        assert_eq!(run(&t, &["foo/src/a.rs"]).unwrap().len(), 2);
    }

    #[test_id(tidenb3)]
    #[test]
    fn shell_form_is_caught() {
        let t = TempDir::new("sd-sh");
        t.write(
            "foo/x.sh",
            "out=$(bd -C \"$db\" list)\nDOLT_X=1 dolt sql -q 'select 1'\n\"$BD\" close x\n",
        );
        assert_eq!(run(&t, &["foo/x.sh"]).unwrap().len(), 3);
    }

    #[test_id(t8b92wt)]
    #[test]
    fn sql_connection_form_is_caught() {
        let t = TempDir::new("sd-sql");
        t.write(
            "foo/src/a.rs",
            "let u = \"mysql://root@127.0.0.1:3306/db\";\n",
        );
        t.write("foo/y.sh", "mysql -h 127.0.0.1 -P 3306 -e 'select 1'\n");
        assert_eq!(run(&t, &["foo/src/a.rs", "foo/y.sh"]).unwrap().len(), 2);
    }

    #[test_id(tettgn3)]
    #[test]
    fn an_allow_listed_door_passes() {
        let t = TempDir::new("sd-door");
        t.write("spira-lc/src/a.rs", "fn f() { Command::new(\"dolt\"); }\n");
        t.write("foo/src/b.rs", "fn f() {}\n");
        assert_eq!(
            run(&t, &["spira-lc/src/a.rs", "foo/src/b.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tv236zk)]
    #[test]
    fn a_planted_bd_spawn_is_refused_in_the_door_installer_and_release() {
        let t = TempDir::new("sd-bd-doors");
        let files = ["spira-lc/src/a.rs", "install/src/a.rs", "release/src/a.rs"];
        for f in files {
            t.write(f, "fn f() { Command::new(\"bd\"); }\n");
        }
        let got = run(&t, &files).unwrap();
        assert_eq!(got.len(), 3, "{got:?}");
        for f in files {
            assert!(got.iter().any(|g| g.contains(f)), "{f}: {got:?}");
        }
    }

    #[test_id(tlcak64)]
    #[test]
    fn a_dolt_door_still_invokes_dolt_but_not_bd_by_name_or_config() {
        let t = TempDir::new("sd-dolt-doors");
        t.write("spira-lc/src/a.rs", "fn f() { let dolt = cfg(\"SPIRA_DOLT_BIN\")?; Command::new(&dolt); let u = \"mysql://h/db\"; }\n");
        t.write("install/src/a.rs", "fn f() { Command::new(\"dolt\"); }\n");
        let clean = ["spira-lc/src/a.rs", "install/src/a.rs"];
        assert_eq!(run(&t, &clean).unwrap(), Vec::<String>::new());
        t.write(
            "spira-lc/src/b.rs",
            "fn g() { let prog = cfg(\"SPIRA_BD\")?; Command::new(&prog); }\n",
        );
        t.write("spira/dolt-x.sh", "dolt sql -q 'select 1'\nbd list\n");
        let got = run(
            &t,
            &["spira-lc/src/a.rs", "spira-lc/src/b.rs", "spira/dolt-x.sh"],
        )
        .unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
    }

    #[test_id(trw9pom)]
    #[test]
    fn override_and_comments_pass() {
        let t = TempDir::new("sd-ok");
        t.write("foo/a.rs", "// Command::new(\"bd\")\nfn f() { Command::new(\"bd\"); } // STORE_DOOR_CONSIDERED=\"probe\"\nlet s = \"bd: refused\";\n");
        t.write("foo/x.sh", "# bd list\necho bd\nspira-lc state x\n");
        assert_eq!(
            run(&t, &["foo/a.rs", "foo/x.sh"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tnq3bpl)]
    #[test]
    fn a_program_read_from_config_is_caught() {
        let t = TempDir::new("sd-cfg");
        t.write(
            "foo/src/a.rs",
            "fn f() { let bd = cfg(\"SPIRA_BD\")?; Command::new(&bd); }\n",
        );
        t.write("foo/src/b.rs", "fn g(&self) { bounded(self.env(\"SPIRA_DOLT_BIN\").unwrap_or_else(|| \"x\".into())).arg(\"sql\"); }\n");
        t.write(
            "foo/x.sh",
            "\"$SPIRA_BD\" list\n${SPIRA_DOLT_BIN:-dolt} sql\ntimeout 5 \"${SPIRA_BD}\" show x\n",
        );
        let got = run(&t, &["foo/src/a.rs", "foo/src/b.rs", "foo/x.sh"]).unwrap();
        assert_eq!(got.len(), 5, "{got:?}");
    }

    #[test_id(tqz2e7e)]
    #[test]
    fn a_field_bound_from_config_in_another_file_of_the_crate_is_caught() {
        let t = TempDir::new("sd-field");
        t.write("foo/src/cfg.rs", "fn load() -> Config { Config {\n    db: cfg(\"SPIRA_DB\")?,\n    bd: cfg(\"SPIRA_BD\")?,\n} }\n");
        t.write("foo/src/store.rs", "fn new(c: &Config) -> Store { Store { bin: c.bd.clone() } }\nfn cmd(&self) -> Command {\n    let mut c = Command::new(\n        &self.bin,\n    );\n    c\n}\n");
        t.write("bar/src/main.rs", "fn f(s: &S) { Command::new(&s.bin); }\n");
        let got = run(
            &t,
            &["foo/src/cfg.rs", "foo/src/store.rs", "bar/src/main.rs"],
        )
        .unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("foo/src/store.rs:3"), "{got:?}");
    }

    #[test_id(t8anexj)]
    #[test]
    fn a_store_program_handed_to_a_wrapper_is_caught() {
        let t = TempDir::new("sd-wrap");
        t.write("foo/src/a.rs", "struct R { bd_bin: String }\nfn new() -> R { R { bd_bin: cfg(\"SPIRA_BD\")? } }\nfn f(r: &R) { Command::new(\"timeout\").arg(\"5\").arg(&r.bd_bin).arg(\"list\"); }\n");
        let got = run(&t, &["foo/src/a.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("foo/src/a.rs:3"), "{got:?}");
    }

    #[test_id(t567i7k)]
    #[test]
    fn other_programs_and_wrapper_methods_pass() {
        let t = TempDir::new("sd-neg");
        t.write("foo/src/a.rs", "fn f(&self) { let git = cfg(\"SPIRA_GIT\")?; Command::new(&git); let bd = cfg(\"SPIRA_BD\")?; self.bd(&[\"x\"]); Command::new(\"spira-lc\").env(\"X\", &bd); }\n");
        t.write("foo/x.sh", "\"$SPIRA_LC\" list\necho \"$SPIRA_BD\"\n");
        assert_eq!(
            run(&t, &["foo/src/a.rs", "foo/x.sh"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tazviuq)]
    #[test]
    fn a_bdq_bound_from_the_release_is_caught() {
        let t = TempDir::new("sd-bdq");
        t.write(
            "foo/src/main.rs",
            "fn main() { let bdq = spira_config::release_env::tool(\"bdq\")?; }\n",
        );
        t.write(
            "foo/src/real.rs",
            "fn f(&self) { Command::new(&self.bdq); }\n",
        );
        let got = run(&t, &["foo/src/main.rs", "foo/src/real.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("foo/src/real.rs:1"), "{got:?}");
        t.write("foo/src/main.rs", "fn main() { let bdq = release_env::tool(\"bdq\").unwrap_or_else(|_| \"bdq\".into()); }\n");
        assert_eq!(
            run(&t, &["foo/src/main.rs", "foo/src/real.rs"])
                .unwrap()
                .len(),
            1
        );
    }

    #[test_id(tykj3ll)]
    #[test]
    fn a_spawn_spec_program_field_is_caught() {
        let t = TempDir::new("sd-spec");
        t.write(
            "foo/src/main.rs",
            "fn main() { let c = C { bdq: tool(\"bdq\").unwrap_or_else(|e| fatal(e)) }; }\n",
        );
        t.write(
            "foo/src/bd.rs",
            "fn f(&self) { util::run(Spec {\n    prog: &self.bdq,\n    args: a,\n}); }\n",
        );
        let got = run(&t, &["foo/src/main.rs", "foo/src/bd.rs"]).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("foo/src/bd.rs:2"), "{got:?}");
    }

    #[test_id(t03r4el)]
    #[test]
    fn shell_bdq_bdjson_and_bd_embedded_are_caught() {
        let t = TempDir::new("sd-shbdq");
        t.write(
            "foo/x.sh",
            "bdq note sp-a x\nbdjson show sp-a\ntimeout 5 bd-embedded init\ncommand bdq list\n",
        );
        assert_eq!(run(&t, &["foo/x.sh"]).unwrap().len(), 4);
    }

    #[test_id(tlpvhr8)]
    #[test]
    fn bead_sh_and_spira_lc_pass() {
        let t = TempDir::new("sd-door-cmds");
        t.write(
            "foo/x.sh",
            "bead.sh file T --for builder --repo spira\nspira-lc content note sp-a x\n",
        );
        assert_eq!(run(&t, &["foo/x.sh"]).unwrap(), Vec::<String>::new());
    }

    #[test_id(tjg0zfh)]
    #[test]
    fn a_planted_bdq_spawn_is_refused_wherever_the_bead_crate_puts_it() {
        let t = TempDir::new("sd-bead");
        t.write(
            "bead/src/main.rs",
            "fn f() { Command::new(tool(\"bdq\")?); }\n",
        );
        t.write("bead/src/bin/bdq.rs", "fn f() { Command::new(\"bdq\"); }\n");
        assert_eq!(
            run(&t, &["bead/src/main.rs", "bead/src/bin/bdq.rs"])
                .unwrap()
                .len(),
            2
        );
    }

    #[test_id(tmc7z0z)]
    #[test]
    fn the_allow_list_counts_and_never_adds() {
        let t = TempDir::new("sd-allow");
        t.write("spira/x.sh", "bdq note a x\nbdq note b y\n");
        t.write(ALLOW_FILE, "2 spira/x.sh\n");
        assert_eq!(run(&t, &["spira/x.sh"]).unwrap(), Vec::<String>::new());
        t.write("spira/x.sh", "bdq note a x\nbdq note b y\nbdq note c z\n");
        let got = run(&t, &["spira/x.sh"]).unwrap();
        assert_eq!(got.len(), 3);
        assert!(got[0].ends_with("(2 allowed, 3 found)"), "{got:?}");
        t.write("spira/y.sh", "bdq note a x\n");
        t.write("spira/x.sh", "bdq note a x\n");
        assert_eq!(
            run(&t, &["spira/x.sh", "spira/y.sh"]).unwrap().len(),
            1,
            "an unlisted file is refused; a file under its count passes"
        );
    }

    #[test_id(tqwl4jj)]
    #[test]
    fn render_allow_round_trips() {
        let t = TempDir::new("sd-render");
        t.write("spira/x.sh", "bdq note a x\nbdq note b y\n");
        let tree = Tree::from_paths(t.path(), ["spira/x.sh"], std::iter::empty::<&str>());
        let text = render_allow(&tree).unwrap();
        assert!(text.contains("\n2 spira/x.sh\n"), "{text}");
        t.write(ALLOW_FILE, &text);
        assert_eq!(run(&t, &["spira/x.sh"]).unwrap(), Vec::<String>::new());
    }

    #[test_id(twqxlh9)]
    #[test]
    fn the_shipped_list_names_no_production_executor() {
        let list = parse_count_allow(ALLOW_FILE, include_str!("../../store-door-allow")).unwrap();
        assert!(!list.is_empty(), "positive control: the list parsed");
        let production: Vec<&String> = list
            .keys()
            .filter(|p| !p.starts_with("docs/spikes/"))
            .collect();
        assert!(production.is_empty(), "{production:?}");
    }

    #[test_id(tn3z0dc)]
    #[test]
    fn a_shell_function_named_bdq_and_the_calls_in_its_body_are_both_counted() {
        let t = TempDir::new("sd-fn");
        t.write(
            "spira/lib.sh",
            "bdq() {\n  bd \"$@\"\n}\nbdjson() { bdq \"$@\" --json; }\n",
        );
        let got = run(&t, &["spira/lib.sh"]).unwrap();
        assert_eq!(got.len(), 4, "{got:?}");
    }

    #[test_id(ts9pr8h)]
    #[test]
    fn nothing_in_scope_refuses() {
        let t = TempDir::new("sd-none");
        t.write("README.md", "bd\n");
        assert!(run(&t, &["README.md"]).is_err());
    }
}
