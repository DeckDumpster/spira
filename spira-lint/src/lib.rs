//! spira-lint — the harness's static fences as one program.
//!
//! One walk of the tree (`git ls-files`, tracked plus untracked-but-not-ignored, each entry
//! remembering which it was), then every [`Rule`] runs over that one walk. A rule is a
//! module: its name, which files it applies to, what it finds in one file, and a named,
//! shrink-only allow list read from the same allow file the bash fence it replaces used.
//!
//! Output is one line per finding, `<rule>: <path>[:line]: <message>`; any finding is a
//! non-zero exit. A rule that cannot find anything to check refuses to report clean
//! (law-absence-needs-a-positive-control) — that is an error, not a pass.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use spira_config::bounded::Counted as _;
use std::sync::OnceLock;

const GIT_HANG_GUARD_SECS: &str = "120";
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub mod allowance;
pub mod args;
mod deps_sources;
pub mod git;
pub mod lex;
pub mod published;
pub mod record;
pub mod rules;
pub mod rust_test;
#[cfg(test)]
mod rustfmt_tests;
pub mod shipped;
mod spans;
pub mod tool_refs;

/// One file in the walk.
pub struct Entry {
    /// Repo-relative path, `/`-separated, exactly as `git ls-files` printed it.
    pub path: String,
    /// Tracked (in the index) rather than untracked-but-not-ignored.
    pub tracked: bool,
    content: OnceLock<Option<Vec<u8>>>,
}

impl Entry {
    pub fn new(path: impl Into<String>, tracked: bool) -> Entry {
        Entry {
            path: path.into(),
            tracked,
            content: OnceLock::new(),
        }
    }
}

/// The walked tree: a root and the files git knows about under it.
pub struct Tree {
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    /// The revision a branch is judged against (`--base`, else `SPIRA_GATE_BASE`), for the
    /// rules that compare the tree with what it replaces (`plan-matrix`). `None`: not given,
    /// and such a rule refuses rather than compare against nothing.
    pub base: Option<String>,
    deny_list: Option<String>,
    registry_waived: bool,
    gate_bead: Vec<String>,
    upgrade_item: bool,
    upgrade_members: Vec<String>,
    reader: Option<GitReader>,
    run: Option<GitRun>,
    fault: std::sync::Mutex<Option<String>>,
}

/// A stand-in for spawning git, for unit tests.
pub type GitReader = Box<dyn Fn(&[&str]) -> Result<Vec<u8>, String> + Send + Sync>;

/// The git process itself, replaced: the seam for the ways it can fail.
pub type GitRun = Box<dyn Fn(&[&str]) -> std::io::Result<std::process::Output> + Send + Sync>;

impl Tree {
    /// Walk `root` with git: `ls-files` (tracked) and `ls-files --others --exclude-standard`
    /// (untracked, not ignored). Fails when `root` is not a git work tree — a bad root is
    /// indistinguishable from a clean tree, so it is never read as one.
    pub fn from_git(root: &Path) -> Result<Tree, LintError> {
        Tree::walk(root, |args| {
            // batch-job: lists the whole tree, which outlasts a 5s call deadline on a loaded box
            std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .env("LC_ALL", "C")
                .counted()
                .output()
        })
    }

    /// [`Tree::from_git`], with `run` as git in `root`.
    pub fn walk(
        root: &Path,
        run: impl Fn(&[&str]) -> std::io::Result<std::process::Output>,
    ) -> Result<Tree, LintError> {
        let list = |args: &[&str]| -> Result<Vec<String>, LintError> {
            let out = git::Failed::check(args, None, run(args)).map_err(|f| {
                if f.says_no_work_tree() {
                    LintError::NotARepo(format!(
                        "{} is not a git repository — nothing to scan\n{}",
                        root.display(),
                        f.report()
                    ))
                } else {
                    LintError::GitSilent(f.report())
                }
            })?;
            Ok(out
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect())
        };
        let tracked = list(&["ls-files", "-z"])?;
        let others = list(&["ls-files", "-z", "--others", "--exclude-standard"])?;
        Ok(Tree::from_paths(root, tracked, others))
    }

    /// A tree from explicit path lists — what `from_git` builds, and what a test builds
    /// without paying for a git repository.
    pub fn from_paths<I, J, S, T>(root: &Path, tracked: I, untracked: J) -> Tree
    where
        I: IntoIterator<Item = S>,
        J: IntoIterator<Item = T>,
        S: Into<String>,
        T: Into<String>,
    {
        let mut entries: Vec<Entry> = tracked.into_iter().map(|p| Entry::new(p, true)).collect();
        entries.extend(untracked.into_iter().map(|p| Entry::new(p, false)));
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries.dedup_by(|a, b| a.path == b.path);
        Tree {
            root: root.to_path_buf(),
            entries,
            base: None,
            deny_list: None,
            registry_waived: false,
            gate_bead: Vec::new(),
            upgrade_item: false,
            upgrade_members: Vec::new(),
            reader: None,
            run: None,
            fault: Default::default(),
        }
    }

    /// The same tree, judged against `base`.
    pub fn with_base(mut self, base: Option<String>) -> Tree {
        self.base = base.filter(|b| !b.trim().is_empty());
        self
    }

    /// The same tree, with the test deny-list file the caller handed (`--deny-list`).
    pub fn with_deny_list(mut self, path: Option<String>) -> Tree {
        self.deny_list = path;
        self
    }

    /// The same tree, whose caller is allowed to hand no deny list ([`args`]).
    pub fn with_registry_waived(mut self, waived: bool) -> Tree {
        self.registry_waived = waived;
        self
    }

    pub fn registry_waived(&self) -> bool {
        self.registry_waived
    }

    pub fn deny_list(&self) -> Option<&str> {
        self.deny_list.as_deref()
    }

    /// The same tree, with the items being judged (`--gate-bead`): the gate's one, or a round's members.
    pub fn with_gate_bead(mut self, ids: impl IntoIterator<Item = String>) -> Tree {
        self.gate_bead = ids.into_iter().collect();
        self
    }

    /// The same tree, judged for an upgrade item (`--upgrade-item`): its lock refresh is deliberate.
    pub fn with_upgrade_item(mut self, upgrade: bool) -> Tree {
        self.upgrade_item = upgrade;
        self
    }

    pub fn is_upgrade_item(&self) -> bool {
        self.upgrade_item
    }

    /// The same tree, a round's merge whose `ids` are upgrade items (`--upgrade-member`).
    pub fn with_upgrade_members(mut self, ids: impl IntoIterator<Item = String>) -> Tree {
        self.upgrade_members = ids.into_iter().collect();
        self
    }

    pub fn has_upgrade_members(&self) -> bool {
        !self.upgrade_members.is_empty()
    }

    pub fn is_upgrade_member(&self, id: &str) -> bool {
        self.upgrade_members.iter().any(|m| m == id)
    }

    pub fn is_gate_bead(&self, id: &str) -> bool {
        self.gate_bead.iter().any(|b| b == id)
    }

    /// The same tree, answering git reads from `reader` instead of spawning git.
    pub fn with_git(mut self, reader: GitReader) -> Tree {
        self.reader = Some(reader);
        self
    }

    /// The same tree, whose git process is `run`.
    pub fn with_git_run(mut self, run: GitRun) -> Tree {
        self.run = Some(run);
        self
    }

    /// `concluded`, unless a git read of this tree got no answer: then nothing concluded from it
    /// stands.
    pub fn answered<T>(&self, concluded: T) -> Result<T, LintError> {
        match self.git_fault() {
            Some(why) => Err(LintError::GitSilent(why)),
            None => Ok(concluded),
        }
    }

    /// `git -C <root> <args>`'s stdout, or its error. A git that could not answer is also kept
    /// in [`Tree::git_fault`], because a rule may read any error as "no such thing".
    pub fn git(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        self.git_fed(args, None)
    }

    /// [`Tree::git`], with `input` on git's stdin.
    pub fn git_fed(&self, args: &[&str], input: Option<String>) -> Result<Vec<u8>, String> {
        if let Some(r) = &self.reader {
            return r(args);
        }
        let ran = match &self.run {
            Some(run) => run(args),
            None => self.spawn_git(args, input),
        };
        git::Failed::check(args, Some(GIT_HANG_GUARD_SECS), ran).map_err(|f| {
            if !f.says_no() {
                self.keep_git_fault(&f);
            }
            f.brief()
        })
    }

    fn spawn_git(
        &self,
        args: &[&str],
        input: Option<String>,
    ) -> std::io::Result<std::process::Output> {
        use std::io::Write as _;
        use std::process::Stdio;
        // batch-job: a local repo read that stalls for tens of seconds on a loaded host; 120 s hang guard
        let mut child = std::process::Command::new("timeout")
            .arg(GIT_HANG_GUARD_SECS)
            .arg("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(input.as_ref().map_or_else(Stdio::null, |_| Stdio::piped()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .counted()
            .spawn()?;
        // A writer of its own: git fills its stdout before it has read all of its stdin.
        let writer = child.stdin.take().zip(input).map(|(mut stdin, input)| {
            std::thread::spawn(move || stdin.write_all(input.as_bytes()))
        });
        let out = child.wait_with_output();
        if let Some(w) = writer {
            let _ = w.join();
        }
        out
    }

    fn keep_git_fault(&self, f: &git::Failed) {
        let mut kept = self.fault.lock().unwrap_or_else(|e| e.into_inner());
        kept.get_or_insert_with(|| f.report());
    }

    /// The first git read of this tree that got no answer. Any verdict reached with one is void.
    pub fn git_fault(&self) -> Option<String> {
        self.fault.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The commit the branch forked from [`Tree::base`]: `git merge-base <base> HEAD`, not the
    /// base's tip, so what landed on the base after the fork is never the branch's own change.
    /// A rule that compares with the base refuses without one: comparing against nothing reads
    /// as clean.
    pub fn base_commit(&self) -> Result<String, LintError> {
        let Some(base) = self.base.as_deref() else {
            return Err(LintError::Refused(
                "no base to compare against — pass --base <rev> or set SPIRA_GATE_BASE".into(),
            ));
        };
        let tip = self
            .git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{base}^{{commit}}"),
            ])
            .map(|o| String::from_utf8_lossy(&o).trim().to_string())
            .map_err(|_| {
                LintError::Refused(format!(
                    "the base {base} does not resolve to a commit in {}",
                    self.root.display()
                ))
            })?;
        self.git(&["merge-base", &tip, "HEAD"])
            .map(|o| String::from_utf8_lossy(&o).trim().to_string())
            .ok()
            .filter(|f| !f.is_empty())
            .ok_or_else(|| LintError::Refused(format!("{base} shares no history with HEAD")))
    }

    /// `rel` as it stood at `rev`, or `None` when `rev` has no such file.
    pub fn show(&self, rev: &str, rel: &str) -> Option<String> {
        self.git(&["show", &format!("{rev}:{rel}")])
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// The file's bytes, read once and cached; `None` when it is not a regular file (a
    /// tracked path deleted from the work tree, a directory, a dangling link) — the bash
    /// fences' `[ -f "$f" ] || continue`.
    pub fn content<'a>(&self, e: &'a Entry) -> Option<&'a [u8]> {
        e.content
            .get_or_init(|| {
                let p = self.root.join(&e.path);
                match fs::metadata(&p) {
                    Ok(m) if m.is_file() => fs::read(&p).ok(),
                    _ => None,
                }
            })
            .as_deref()
    }

    /// The walk's entry for `rel`, if the walk has one.
    pub fn entry(&self, rel: &str) -> Option<&Entry> {
        self.entries
            .binary_search_by(|e| e.path.as_str().cmp(rel))
            .ok()
            .map(|i| &self.entries[i])
    }

    /// The text of a file in the walk (lossy UTF-8), or `None` when the walk has no such
    /// regular file.
    pub fn text_of(&self, rel: &str) -> Option<String> {
        let e = self.entry(rel)?;
        self.content(e)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    /// The member directories the root manifest's `[workspace]` names, patterns and `exclude`
    /// resolved against the walk as cargo resolves them against the disk; `None` when it has no
    /// `members` array.
    pub fn workspace_members(&self, root: &toml::Table) -> Option<Vec<String>> {
        let paths: Vec<&str> = self.entries.iter().map(|e| e.path.as_str()).collect();
        spira_config::reach::members_in_paths(root, &paths, &|f: &str| self.entry(f).is_some())
    }

    /// The tree's config delta: the base file and every fragment the tree lists, merged.
    pub fn delta_text(&self) -> Result<Option<String>, String> {
        let mut parts: Vec<(String, String)> = self
            .entries
            .iter()
            .filter(|e| {
                e.path == "spira/config-delta.toml"
                    || (e.path.starts_with("spira/config-delta.d/") && e.path.ends_with(".toml"))
            })
            .filter_map(|e| Some((e.path.clone(), self.text_of(&e.path)?)))
            .collect();
        parts.sort();
        spira_config::delta::merge_delta_texts(&parts)
    }

    /// A repo-relative file's text, for allow files. Missing reads as empty — the bash
    /// fences' `2>/dev/null`.
    pub fn read_text(&self, rel: &str) -> String {
        fs::read(self.root.join(rel))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }
}

/// Rules that already judge the branch against the base themselves; `--diff` leaves their
/// findings whole.
pub const BASE_RELATIVE: &[&str] = &[
    "plan-matrix",
    "lockfile-lint",
    "config-delta",
    "config-delta-folded",
    "workflow-config",
    "otel-binaries",
    "bin-tests-skipped",
    "journal-reads",
    "release-tool-exec",
    "bare-unit-name",
    "workspace-license",
    "persona-prompt-refs",
    "published-command-refs",
    "new-shell-suite",
    "test-bins",
];

/// What a branch changed relative to `git merge-base <base> HEAD`: per touched file, the
/// new-side line ranges it adds or changes (`None` for a whole file: untracked, or binary).
pub struct DiffScope {
    files: std::collections::BTreeMap<String, Option<Vec<(usize, usize)>>>,
}

impl DiffScope {
    pub fn from_tree(tree: &Tree) -> Result<DiffScope, LintError> {
        let read = DiffScope::read(tree);
        tree.answered(())?;
        read
    }

    fn read(tree: &Tree) -> Result<DiffScope, LintError> {
        let base = tree.base_commit()?;
        let out = tree
            .git(&[
                "diff",
                "-U0",
                "--no-color",
                "--no-ext-diff",
                "--no-renames",
                &base,
            ])
            .map_err(|e| LintError::Refused(format!("--diff: {e}")))?;
        let mut scope = DiffScope {
            files: Default::default(),
        };
        scope.parse(&String::from_utf8_lossy(&out));
        for e in tree.entries.iter().filter(|e| !e.tracked) {
            scope.files.insert(e.path.clone(), None);
        }
        Ok(scope)
    }

    fn parse(&mut self, diff: &str) {
        let mut cur: Option<String> = None;
        let mut old: Option<String> = None;
        for l in diff.lines() {
            if let Some(p) = l.strip_prefix("--- ") {
                old = p.strip_prefix("a/").map(str::to_string);
            } else if let Some(p) = l.strip_prefix("+++ ") {
                cur = p.strip_prefix("b/").map(str::to_string);
                if p == system_paths::DEV_NULL {
                    if let Some(o) = old.take() {
                        self.files.entry(o).or_insert_with(|| Some(Vec::new()));
                    }
                }
                if let Some(c) = &cur {
                    self.files
                        .entry(c.clone())
                        .or_insert_with(|| Some(Vec::new()));
                }
            } else if l.starts_with("Binary files ") {
                if let Some(p) = l
                    .strip_suffix(" differ")
                    .and_then(|l| l.rsplit(" and b/").next())
                {
                    self.files.insert(p.to_string(), None);
                }
            } else if let (Some(h), Some(c)) = (l.strip_prefix("@@ "), cur.as_ref()) {
                let plus = h.split(' ').find(|t| t.starts_with('+')).unwrap_or("+0");
                let mut it = plus[1..].split(',');
                let start: usize = it.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                let len: usize = it.next().and_then(|n| n.parse().ok()).unwrap_or(1);
                if len > 0 {
                    if let Some(Some(r)) = self.files.get_mut(c) {
                        r.push((start, start + len - 1));
                    }
                }
            }
        }
    }

    /// Whether a finding is on code this branch adds or changes. A finding with no line is
    /// whole-file: kept when the diff touches the file at all.
    pub fn keeps(&self, f: &Finding) -> bool {
        let at_location = match (self.files.get(&f.path), f.line) {
            (None, _) => false,
            (Some(None), _) | (Some(Some(_)), None) => true,
            (Some(Some(r)), Some(n)) => r.iter().any(|&(a, b)| a <= n && n <= b),
        };
        at_location || self.message_names_touched_file(&f.message)
    }

    fn message_names_touched_file(&self, message: &str) -> bool {
        message
            .split(|c: char| c.is_whitespace() || "\"'()[]<>,;=`{}|".contains(c))
            .map(|t| t.trim_end_matches(['.', ':']))
            .map(|t| match t.rsplit_once(':') {
                Some((head, tail))
                    if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    head
                }
                _ => t,
            })
            .any(|t| self.files.contains_key(t))
    }
}

/// One thing a rule found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub path: String,
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        render_finding(f, self.rule, &self.path, self.line, &self.message)
    }
}

/// The one text form of a finding, `<rule>: <path>[:line]: <message>`.
pub fn render_finding(
    f: &mut fmt::Formatter<'_>,
    rule: &str,
    path: &str,
    line: Option<usize>,
    message: &str,
) -> fmt::Result {
    match line {
        Some(n) => write!(f, "{rule}: {path}:{n}: {message}"),
        None => write!(f, "{rule}: {path}: {message}"),
    }
}

/// Why there is no verdict. Every variant is a refusal, never a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LintError {
    /// The walk could not run.
    NotARepo(String),
    /// git could not answer, so nothing is known about the tree.
    GitSilent(String),
    /// Nothing in scope: indistinguishable from a matcher that never fires.
    EmptyScope,
    /// An allow-file line that cannot mean anything.
    BadAllow {
        file: String,
        line: usize,
        reason: String,
    },
    /// The rule cannot check: what it needs is missing (a base, an input). Named, never a pass.
    Refused(String),
    /// The rule cannot run where it was asked to and is left to the gate. Neither a pass nor red.
    NotHere(String),
}

impl LintError {
    /// The exit for this refusal where an answered one exits `answered`.
    pub fn exit_code(&self, answered: u8) -> u8 {
        match self {
            LintError::GitSilent(_) => git::COULD_NOT_ANSWER,
            _ => answered,
        }
    }
}

impl fmt::Display for LintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LintError::NotARepo(m) | LintError::GitSilent(m) => write!(f, "{m}"),
            LintError::EmptyScope => write!(f, "no files in scope — refusing to report clean"),
            LintError::BadAllow { file, line, reason } => write!(f, "{file}:{line}: {reason}"),
            LintError::Refused(m) | LintError::NotHere(m) => write!(f, "{m}"),
        }
    }
}

/// A rule's positive-control slot: set during [`Rule::check`], read after. A `Cell` that is
/// `Sync`, so [`run`] can check rules on worker threads (each rule is checked by exactly one
/// thread; the lock is never contended).
#[derive(Debug, Default)]
pub struct SyncCell<T: Copy>(std::sync::Mutex<T>);

impl<T: Copy> SyncCell<T> {
    pub fn new(v: T) -> Self {
        SyncCell(std::sync::Mutex::new(v))
    }
    pub fn get(&self) -> T {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn set(&self, v: T) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }
}

/// A fence. See DESIGN.md for each rule's intent, contract and allow-list schema. `Send +
/// Sync`: [`run`] checks independent rules concurrently over the one shared walk.
pub trait Rule: Send + Sync {
    /// The rule's name: `--only <name>`, and the first field of every finding.
    fn name(&self) -> &'static str;

    /// Repo-relative path of this rule's shrink-only allow list.
    fn allow_file(&self) -> Option<&'static str> {
        None
    }

    /// Whether `e` is in this rule's scope.
    fn applies_to(&self, e: &Entry) -> bool;

    /// Whether the rule's findings are sites its allow file counts (see [`allowance`]); `run`
    /// then applies the count, so `check` reports every site.
    fn allows_sites(&self) -> bool {
        false
    }

    /// Whether the allow file counts each [`Rule::allowance_key`] separately.
    fn counts_by_key(&self) -> bool {
        false
    }

    /// Whether an allow-file key may be several words.
    fn keys_are_phrases(&self) -> bool {
        false
    }

    /// The class of a site the allow file counts separately; empty for a rule with one count.
    fn allowance_key(&self, _f: &Finding) -> String {
        String::new()
    }

    /// Whether a finding is a site at all, as against one no count excuses.
    fn counts_as_site(&self, _f: &Finding) -> bool {
        true
    }

    /// Run the rule over the walk.
    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError>;

    /// The craft to follow, in one to three sentences: printed with the rule's findings and shown
    /// to a builder before it writes code. Required, so no rule exists without one.
    fn hint(&self) -> &'static str;

    /// The rule's own positive control after a clean check — how much it checked, and of
    /// what — for a rule the gate expects to see by name (sp-ufbkh). `None` for the rest:
    /// spira-lint's own line covers them.
    fn checked(&self) -> Option<(usize, String)> {
        None
    }

    /// Text a report-mode rule prints to stdout after its check, in place of findings: a rule
    /// that measures a migration rather than fences it exits 0 and still has to be read.
    fn report(&self) -> Option<String> {
        None
    }
}

/// Where the registered config keys live: one file per key.
pub(crate) const CONF_D: &str = "spira/conf.d/";

/// The keys registered in `spira/conf.d/`, from the walk.
pub(crate) fn registered_keys(tree: &Tree) -> std::collections::BTreeSet<String> {
    tree.entries
        .iter()
        .filter_map(|e| e.path.strip_prefix(CONF_D))
        .filter(|k| !k.contains('/') && !k.is_empty())
        .map(str::to_string)
        .collect()
}

/// The files `rule` applies to, refusing an empty scope.
pub fn scope<'t>(tree: &'t Tree, rule: &dyn Rule) -> Result<Vec<&'t Entry>, LintError> {
    let s: Vec<&Entry> = tree.entries.iter().filter(|e| rule.applies_to(e)).collect();
    if s.is_empty() {
        Err(LintError::EmptyScope)
    } else {
        Ok(s)
    }
}

/// Non-blank, non-`#` lines, verbatim.
pub fn allow_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.is_empty() || t.starts_with('#'))
        })
        .map(str::to_string)
        .collect()
}

/// Git's default pathspec wildcard: `*` matches any run of characters, `/` included, and
/// `?` any one character (fnmatch without FNM_PATHNAME).
pub fn pathspec_match(pat: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
            Some((b'?', rest)) => !s.is_empty() && go(rest, &s[1..]),
            Some((c, rest)) => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(pat.as_bytes(), path.as_bytes())
}

/// The basename of `path` when it sits directly in `dir` (no deeper `/`) — a shell's
/// `"$dir"/*` glob.
pub fn direct_child<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    path.strip_prefix(dir)?
        .strip_prefix('/')
        .filter(|rest| !rest.is_empty() && !rest.contains('/'))
}

/// `spira/test-*.sh`, directly in spira/: what the suite runner would run as a suite.
pub(crate) fn is_suite(path: &str) -> bool {
    direct_child(path, "spira").is_some_and(|b| b.starts_with("test-") && b.ends_with(".sh"))
}

/// The suites directly in spira/ as `rev` holds them.
pub(crate) fn suite_paths_at(tree: &Tree, rev: &str) -> Result<Vec<String>, String> {
    let names = tree.git(&["ls-tree", "--name-only", rev, "--", "spira/"])?;
    Ok(String::from_utf8_lossy(&names)
        .lines()
        .filter(|p| is_suite(p))
        .map(str::to_string)
        .collect())
}

/// A line with its leading whitespace stripped (`sed 's/^[[:space:]]*//'`), for messages.
pub fn trim_lead(line: &[u8]) -> String {
    let start = line
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(line.len());
    String::from_utf8_lossy(&line[start..]).into_owned()
}

/// Split into awk's records: on `\n`, a trailing newline not starting an empty record.
pub fn lines(content: &[u8]) -> Vec<&[u8]> {
    let body = content.strip_suffix(b"\n").unwrap_or(content);
    if content.is_empty() {
        return Vec::new();
    }
    body.split(|b| *b == b'\n').collect()
}

/// Every rule, in rule-file name order: each `rules/*.rs` exports `rules()`, listed in `all_rules_with_source`.
pub fn all_rules() -> Vec<Box<dyn Rule>> {
    all_rules_with_source()
        .into_iter()
        .map(|(_, r)| r)
        .collect()
}

/// Every rule with the repo-relative path of the module that defines it, listed in source and held to the directory by a test.
pub fn all_rules_with_source() -> Vec<(&'static str, Box<dyn Rule>)> {
    let mut all: Vec<(&'static str, Box<dyn Rule>)> = Vec::new();
    all.extend(
        rules::bare_unit_name::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bare_unit_name.rs", r)),
    );
    all.extend(
        rules::bd_stdin_lint::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bd_stdin_lint.rs", r)),
    );
    all.extend(
        rules::bdq_read::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bdq_read.rs", r)),
    );
    all.extend(
        rules::bdq_resolve::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bdq_resolve.rs", r)),
    );
    all.extend(
        rules::bin_tests_skipped::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bin_tests_skipped.rs", r)),
    );
    all.extend(
        rules::bin_without_tests::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/bin_without_tests.rs", r)),
    );
    all.extend(
        rules::chmod_exec_leak::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/chmod_exec_leak.rs", r)),
    );
    all.extend(
        rules::cockpit_no_bd::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/cockpit_no_bd.rs", r)),
    );
    all.extend(
        rules::cockpit_no_round_files::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/cockpit_no_round_files.rs", r)),
    );
    all.extend(
        rules::compile_time_path::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/compile_time_path.rs", r)),
    );
    all.extend(
        rules::concierge_send_keys_fence::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/concierge_send_keys_fence.rs", r)),
    );
    all.extend(
        rules::conf_key_registry::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/conf_key_registry.rs", r)),
    );
    all.extend(
        rules::config_delta::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_delta.rs", r)),
    );
    all.extend(
        rules::config_door::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_door.rs", r)),
    );
    all.extend(
        rules::config_env_read::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_env_read.rs", r)),
    );
    all.extend(
        rules::config_fence::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_fence.rs", r)),
    );
    all.extend(
        rules::config_fixture::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_fixture.rs", r)),
    );
    all.extend(
        rules::config_key_registered::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_key_registered.rs", r)),
    );
    all.extend(
        rules::config_literal_fallback::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_literal_fallback.rs", r)),
    );
    all.extend(
        rules::config_registry_runtime::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/config_registry_runtime.rs", r)),
    );
    all.extend(
        rules::core_full_list::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/core_full_list.rs", r)),
    );
    all.extend(
        rules::counter_label_ban::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/counter_label_ban.rs", r)),
    );
    all.extend(
        rules::dep_features_aligned::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/dep_features_aligned.rs", r)),
    );
    all.extend(
        rules::deps_lint::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/deps_lint.rs", r)),
    );
    all.extend(
        rules::dev_feature_split::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/dev_feature_split.rs", r)),
    );
    all.extend(
        rules::doors_coverage::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/doors_coverage.rs", r)),
    );
    all.extend(
        rules::dwarf_state_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/dwarf_state_readers.rs", r)),
    );
    all.extend(
        rules::decider_pure::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/decider_pure.rs", r)),
    );
    all.extend(
        rules::effect_default_answer::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/effect_default_answer.rs", r)),
    );
    all.extend(
        rules::env_edit_shared_binary::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/env_edit_shared_binary.rs", r)),
    );
    all.extend(
        rules::env_set_var_leak::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/env_set_var_leak.rs", r)),
    );
    all.extend(
        rules::event_taxonomy::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/event_taxonomy.rs", r)),
    );
    all.extend(
        rules::fence_scripts::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/fence_scripts.rs", r)),
    );
    all.extend(
        rules::ffx_vocabulary::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/ffx_vocabulary.rs", r)),
    );
    all.extend(
        rules::forge_batch_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/forge_batch_readers.rs", r)),
    );
    all.extend(
        rules::fresh_host_entry::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/fresh_host_entry.rs", r)),
    );
    all.extend(
        rules::gate_state_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/gate_state_readers.rs", r)),
    );
    all.extend(
        rules::gate_workflow::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/gate_workflow.rs", r)),
    );
    all.extend(
        rules::hash_iter_output::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/hash_iter_output.rs", r)),
    );
    all.extend(
        rules::incident_cause_lint::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/incident_cause_lint.rs", r)),
    );
    all.extend(
        rules::integration_opt_in::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/integration_opt_in.rs", r)),
    );
    all.extend(
        rules::inventory::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/inventory.rs", r)),
    );
    all.extend(
        rules::journal_reads::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/journal_reads.rs", r)),
    );
    all.extend(
        rules::lc_serve_no_spawn::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/lc_serve_no_spawn.rs", r)),
    );
    all.extend(
        rules::lib_sh_shims::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/lib_sh_shims.rs", r)),
    );
    all.extend(
        rules::literal_lint::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/literal_lint.rs", r)),
    );
    all.extend(
        rules::liveness_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/liveness_readers.rs", r)),
    );
    all.extend(
        rules::lockfile_lint::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/lockfile_lint.rs", r)),
    );
    all.extend(
        rules::loop_blocking::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/loop_blocking.rs", r)),
    );
    all.extend(
        rules::new_shell_suite::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/new_shell_suite.rs", r)),
    );
    all.extend(
        rules::no_download_install::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/no_download_install.rs", r)),
    );
    all.extend(
        rules::one_runtime::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/one_runtime.rs", r)),
    );
    all.extend(
        rules::outside_door::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/outside_door.rs", r)),
    );
    all.extend(
        rules::otel_binaries::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/otel_binaries.rs", r)),
    );
    all.extend(
        rules::payload_argv::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/payload_argv.rs", r)),
    );
    all.extend(
        rules::persona_prompt_refs::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/persona_prompt_refs.rs", r)),
    );
    all.extend(
        rules::plan_matrix::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/plan_matrix.rs", r)),
    );
    all.extend(
        rules::pool_state_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/pool_state_readers.rs", r)),
    );
    all.extend(
        rules::proc_walk::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/proc_walk.rs", r)),
    );
    all.extend(
        rules::published_command_refs::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/published_command_refs.rs", r)),
    );
    all.extend(
        rules::process_exit_in_library::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/process_exit_in_library.rs", r)),
    );
    all.extend(
        rules::release_spawn_env::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/release_spawn_env.rs", r)),
    );
    all.extend(
        rules::release_state_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/release_state_readers.rs", r)),
    );
    all.extend(
        rules::release_tool_exec::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/release_tool_exec.rs", r)),
    );
    all.extend(
        rules::round_record_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/round_record_readers.rs", r)),
    );
    all.extend(
        rules::scratch_fence::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/scratch_fence.rs", r)),
    );
    all.extend(
        rules::script_callers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/script_callers.rs", r)),
    );
    all.extend(
        rules::script_exec::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/script_exec.rs", r)),
    );
    all.extend(
        rules::sift_state_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/sift_state_readers.rs", r)),
    );
    all.extend(
        rules::state_from_text::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/state_from_text.rs", r)),
    );
    all.extend(
        rules::store_door::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/store_door.rs", r)),
    );
    all.extend(
        rules::test_bins::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/test_bins.rs", r)),
    );
    all.extend(
        rules::test_id_duplicate::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/test_id_duplicate.rs", r)),
    );
    all.extend(
        rules::test_id_row_orphan::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/test_id_row_orphan.rs", r)),
    );
    all.extend(
        rules::test_id_unstamped::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/test_id_unstamped.rs", r)),
    );
    all.extend(
        rules::testenv_result_readers::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/testenv_result_readers.rs", r)),
    );
    all.extend(
        rules::tmp_leak::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/tmp_leak.rs", r)),
    );
    all.extend(
        rules::two_plane::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/two_plane.rs", r)),
    );
    all.extend(
        rules::unit_test_binary::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/unit_test_binary.rs", r)),
    );
    all.extend(
        rules::wall_clock_budget::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/wall_clock_budget.rs", r)),
    );
    all.extend(
        rules::wiki_add_fence::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/wiki_add_fence.rs", r)),
    );
    all.extend(
        rules::workflow_config::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/workflow_config.rs", r)),
    );
    all.extend(
        rules::workspace_license::rules()
            .into_iter()
            .map(|r| ("spira-lint/src/rules/workspace_license.rs", r)),
    );
    all
}

/// The outcome of one rule over the walk.
pub struct RuleResult {
    pub rule: &'static str,
    pub hint: &'static str,
    pub outcome: Result<Vec<Finding>, LintError>,
    /// [`Rule::checked`], read after the check.
    pub checked: Option<(usize, String)>,
    /// [`Rule::report`], read after the check.
    pub report: Option<String>,
}

/// The line printed to stderr after a rule's findings: the rule's name and its text.
pub fn hint_line(r: &RuleResult) -> String {
    format!("{}: {}", r.rule, r.hint)
}

/// The names of the rules whose text is blank.
pub fn rules_without_text(rules: &[Box<dyn Rule>]) -> Vec<&'static str> {
    rules
        .iter()
        .filter(|r| r.hint().trim().is_empty())
        .map(|r| r.name())
        .collect()
}

/// [`run`], refused when any of those results was read from a git that did not answer.
pub fn judge(tree: &Tree, rules: &[Box<dyn Rule>]) -> Result<Vec<RuleResult>, LintError> {
    let results = run(tree, rules);
    tree.answered(results)
}

/// [`Rule::check`] with the rule's allowance applied, as a run applies it.
pub fn check_allowed(tree: &Tree, r: &dyn Rule) -> Result<Vec<Finding>, LintError> {
    let found = r.check(tree)?;
    match r.allow_file() {
        Some(file) if r.allows_sites() => allowance::apply(tree, r, file, found),
        _ => Ok(found),
    }
}

/// Run `rules` over `tree`, results in `rules`' order. The rules are independent reads of
/// one walk, and each is a CPU-bound scan of the tree, so they are checked on up to
/// [`MAX_WORKERS`] threads: run serially, the gate's spira-lint step was the bulk of every
/// gate's fences phase. Output order (and so every finding and positive-control line) is
/// unchanged: it is decided here, by index, never by which thread finished first.
pub fn run(tree: &Tree, rules: &[Box<dyn Rule>]) -> Vec<RuleResult> {
    let one = |r: &dyn Rule| {
        let outcome = check_allowed(tree, r).map(|mut v| {
            v.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
            v
        });
        RuleResult {
            rule: r.name(),
            hint: r.hint(),
            outcome,
            checked: r.checked(),
            report: r.report(),
        }
    };
    let workers = MAX_WORKERS.min(rules.len());
    if workers <= 1 {
        return rules.iter().map(|r| one(r.as_ref())).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut slots: Vec<Option<RuleResult>> = (0..rules.len()).map(|_| None).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(r) = rules.get(i) else { break };
                        done.push((i, one(r.as_ref())));
                    }
                    done
                })
            })
            .collect();
        for h in handles {
            for (i, r) in h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)) {
                slots[i] = Some(r);
            }
        }
    });
    slots
        .into_iter()
        .map(|r| r.expect("every rule index is claimed by exactly one worker"))
        .collect()
}

fn counted(list: &[(&str, usize)]) -> String {
    list.iter()
        .map(|(n, c)| format!("{n} ({c})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The one stderr line that ends a red run: which rules refused, which errored, and which
/// only printed report-mode lines, so a report's hits are never read as the cause.
pub fn red_summary(
    refused: &[(&str, usize)],
    errored: &[&str],
    reported: &[(&str, usize)],
) -> String {
    let mut s = String::from("spira-lint: RED —");
    let mut clauses = Vec::new();
    if !refused.is_empty() {
        clauses.push(format!("refused by {}", counted(refused)));
    }
    clauses.push(format!(
        "errored: {}",
        if errored.is_empty() {
            "none".into()
        } else {
            errored.join(", ")
        }
    ));
    if !reported.is_empty() {
        clauses.push(format!(
            "reported only, not refusing: {}",
            counted(reported)
        ));
    }
    s.push(' ');
    s.push_str(&clauses.join("; "));
    s
}

/// Whether `--diff` scope `scope` keeps `f` of `rule`; no scope keeps all.
pub fn kept_by(scope: Option<&DiffScope>, rule: &str, f: &Finding) -> bool {
    scope.is_none_or(|s| BASE_RELATIVE.contains(&rule) || is_count_list(&f.path) || s.keeps(f))
}

/// A count list is judged whole: a count the sites no longer fill sits at the list, which the
/// branch that removed the sites need not have touched.
fn is_count_list(path: &str) -> bool {
    static LISTS: OnceLock<std::collections::BTreeSet<&'static str>> = OnceLock::new();
    LISTS
        .get_or_init(|| {
            all_rules()
                .iter()
                .filter(|r| r.allows_sites())
                .filter_map(|r| r.allow_file())
                .collect()
        })
        .contains(path)
}

/// [`red_summary`] over `results`, counting findings kept by `scope` (as the printed ones are).
/// `None` when no rule refused or errored.
pub fn red_summary_of(results: &[RuleResult], scope: Option<&DiffScope>) -> Option<String> {
    let (mut refused, mut errored, mut reported) = (Vec::new(), Vec::new(), Vec::new());
    for r in results {
        if let Some(text) = &r.report {
            let n = text.lines().filter(|l| !l.trim().is_empty()).count();
            if n > 0 {
                reported.push((r.rule, n));
            }
        }
        match &r.outcome {
            Ok(v) => {
                let n = v.iter().filter(|f| kept_by(scope, r.rule, f)).count();
                if n > 0 {
                    refused.push((r.rule, n));
                }
            }
            Err(LintError::NotHere(_)) => {}
            Err(_) => errored.push(r.rule),
        }
    }
    (!refused.is_empty() || !errored.is_empty()).then(|| red_summary(&refused, &errored, &reported))
}

/// What a run ends with: each rule that did not judge and why, on one line, so that a reader of
/// the output's last line alone still has them.
pub fn closing_line(results: &[RuleResult]) -> Option<String> {
    let said = |r: &RuleResult| {
        let e = r.outcome.as_ref().err()?;
        let why = e.to_string().lines().collect::<Vec<_>>().join(" / ");
        let what = match e {
            LintError::NotHere(_) => "not run here, left to the gate",
            _ => "error",
        };
        Some(format!("{}: {what}: {why}", r.rule))
    };
    let lines: Vec<String> = results.iter().filter_map(said).collect();
    (!lines.is_empty()).then(|| lines.join("; "))
}

/// The most threads [`run`] checks rules on.
pub const MAX_WORKERS: usize = 8;

#[cfg(test)]
pub(crate) mod testutil {
    use std::fs;
    use std::path::Path;

    /// Every file under `root/rel` that `keep` accepts, as `root`-relative paths: a real tree
    /// listed without git. `target` and dot directories are not entered.
    pub fn files_under(root: &Path, rel: &str, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        let mut dirs = vec![rel.to_string()];
        while let Some(d) = dirs.pop() {
            for e in fs::read_dir(root.join(&d)).unwrap() {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                let p = if d.is_empty() {
                    name.clone()
                } else {
                    format!("{d}/{name}")
                };
                if e.file_type().unwrap().is_dir() {
                    if name != "target" && !name.starts_with('.') {
                        dirs.push(p);
                    }
                } else if keep(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// A scratch directory removed on drop (testkit's, with this crate's fixture helpers).
    pub struct TempDir(pub testkit::TempDir);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            TempDir(testkit::TempDir::new(&format!("spira-lint-{tag}")))
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
        pub fn write(&self, rel: &str, content: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
        pub fn remove(&self, rel: &str) {
            fs::remove_file(self.0.join(rel)).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn rule_list_gaps(files: &[String]) -> Vec<String> {
        let mut listed: Vec<&str> = all_rules_with_source().iter().map(|(p, _)| *p).collect();
        listed.dedup();
        let mut gaps: Vec<String> = files
            .iter()
            .map(|f| format!("spira-lint/src/rules/{f}"))
            .filter(|p| !listed.contains(&p.as_str()))
            .collect();
        if listed.len() != files.len() {
            gaps.push(format!("{} listed, {} files", listed.len(), files.len()));
        }
        gaps
    }

    fn rule_files() -> Vec<String> {
        let dir = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("src/rules");
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".rs") && n != "mod.rs")
            .collect()
    }

    #[test_id(t8bko4c)]
    #[test]
    fn every_rule_file_is_listed_in_all_rules_with_source() {
        assert_eq!(rule_list_gaps(&rule_files()), Vec::<String>::new());
    }

    #[test_id(tz4aoje)]
    #[test]
    fn a_rule_file_missing_from_the_list_is_named() {
        let mut files = rule_files();
        files.push("planted_rule.rs".into());
        let gaps = rule_list_gaps(&files);
        assert!(
            gaps.iter().any(|g| g.contains("planted_rule.rs")),
            "{gaps:?}"
        );
    }

    #[test_id(tb07su8)]
    #[test]
    fn diff_scope_diffs_against_the_fork_not_the_base_tip() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let t = Tree::from_paths(
            Path::new("nowhere"),
            Vec::<String>::new(),
            Vec::<String>::new(),
        )
        .with_base(Some("main".into()))
        .with_git(Box::new(move |a| {
            log.lock().unwrap().push(a.join(" "));
            match a[0] {
                "rev-parse" => Ok(b"B\n".to_vec()),
                "merge-base" => Ok(b"F\n".to_vec()),
                _ => Ok(Vec::new()),
            }
        }));
        DiffScope::from_tree(&t).unwrap();
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|c| c.starts_with("diff") && c.ends_with(" F")),
            "{seen:?}"
        );
    }

    #[test_id(tzydbae)]
    #[test]
    fn base_commit_with_no_merge_base_is_refused() {
        let t = Tree::from_paths(
            Path::new("nowhere"),
            Vec::<String>::new(),
            Vec::<String>::new(),
        )
        .with_base(Some("main".into()))
        .with_git(Box::new(|a| match a[0] {
            "rev-parse" => Ok(b"B\n".to_vec()),
            _ => Err("no merge base".into()),
        }));
        match t.base_commit() {
            Err(LintError::Refused(m)) => {
                assert!(m.contains("main shares no history with HEAD"), "{m}")
            }
            other => panic!("{other:?}"),
        }
    }
    #[test_id(tcrhqf9)]
    #[test]
    fn diff_scope_keeps_only_changed_lines_and_touched_files() {
        let mut d = DiffScope {
            files: Default::default(),
        };
        d.parse("diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -3,0 +4,2 @@\n+a\n+b\n@@ -9 +11 @@\n-c\n+d\n@@ -20,2 +21,0 @@\n-e\n-f\ndiff --git a/y.rs b/y.rs\n--- a/y.rs\n+++ b/y.rs\n@@ -1 +1 @@\n-1\n+2\n");
        let f = |path: &str, line| Finding {
            rule: "r",
            path: path.into(),
            line,
            message: String::new(),
        };
        assert!(
            d.keeps(&f("x.rs", Some(4)))
                && d.keeps(&f("x.rs", Some(5)))
                && d.keeps(&f("x.rs", Some(11)))
        );
        assert!(
            !d.keeps(&f("x.rs", Some(3)))
                && !d.keeps(&f("x.rs", Some(6)))
                && !d.keeps(&f("x.rs", Some(21)))
        );
        assert!(d.keeps(&f("x.rs", None)) && d.keeps(&f("y.rs", Some(1))));
        assert!(!d.keeps(&f("z.rs", None)) && !d.keeps(&f("z.rs", Some(1))));
    }

    #[test_id(tmkyy4x)]
    #[test]
    fn diff_scope_keeps_a_finding_whose_message_names_a_touched_path() {
        let mut d = DiffScope {
            files: Default::default(),
        };
        d.parse("diff --git a/spira/lib-test-install.sh b/spira/lib-test-install.sh\n--- a/spira/lib-test-install.sh\n+++ b/spira/lib-test-install.sh\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/spira/gone.sh b/spira/gone.sh\n--- a/spira/gone.sh\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n");
        let allow = "spira-lint/config-key-registered-allow";
        let f = |msg: &str| Finding {
            rule: "config-key-registered",
            path: allow.into(),
            line: Some(892),
            message: msg.into(),
        };
        assert!(d.keeps(&f("lists SPIRA_TOML for spira/lib-test-install.sh, which no longer names it unregistered — remove the line (the list only shrinks)")));
        assert!(d.keeps(&f("stale: (spira/lib-test-install.sh:12).")));
        assert!(!d.keeps(&f(
            "lists SPIRA_TOML for spira/other.sh, which no longer names it"
        )));
        assert!(!d.keeps(&f(
            "lists SPIRA_TOML for lib-test-install.sh, which no longer names it"
        )));
        assert!(d.keeps(&f(
            "lists SPIRA_TOML for spira/gone.sh, which no longer names it"
        )));
    }

    #[test_id(tyau2sh)]
    #[test]
    fn a_skipped_bin_finding_survives_diff_scoping_when_the_branch_left_the_manifest_alone() {
        let mut d = DiffScope {
            files: Default::default(),
        };
        d.parse("--- a/demo/src/cli.rs\n+++ b/demo/src/cli.rs\n@@ -1 +1 @@\n-a\n+b\n");
        let f = Finding {
            rule: "bin-tests-skipped",
            path: "demo/Cargo.toml".into(),
            line: Some(4),
            message: "bin demo holds tests, first t in demo/src/main.rs".into(),
        };
        assert!(!d.keeps(&f));
        assert!(kept_by(Some(&d), f.rule, &f));
    }

    #[test_id(tfdpzbv)]
    #[test]
    fn pathspec_star_crosses_slashes() {
        assert!(pathspec_match("spira/*.sh", "spira/a.sh"));
        assert!(pathspec_match("spira/*.sh", "spira/hooks/a.sh"));
        assert!(pathspec_match("*.rs", "broker/src/main.rs"));
        assert!(!pathspec_match("spira/*.sh", "spiral/a.sh"));
        assert!(!pathspec_match("spira/lib.sh", "spira/lib.sh2"));
    }

    #[test_id(tl32hs3)]
    #[test]
    fn every_base_relative_name_is_a_rule() {
        let names: Vec<&str> = all_rules().iter().map(|r| r.name()).collect();
        for n in BASE_RELATIVE {
            assert!(names.contains(n), "{n} is not a rule");
        }
    }

    #[test_id(tqtqaiw)]
    #[test]
    fn red_summary_names_refused_and_reported_separately() {
        let l = red_summary(
            &[("inventory", 53), ("literal-lint", 8)],
            &[],
            &[("ffx-vocabulary", 479)],
        );
        assert_eq!(
            l,
            "spira-lint: RED — refused by inventory (53), literal-lint (8); errored: none; reported only, not refusing: ffx-vocabulary (479)"
        );
    }

    #[test_id(tisedfx)]
    #[test]
    fn red_summary_refused_only_has_no_reported_clause() {
        let l = red_summary(&[("inventory", 1)], &[], &[]);
        assert_eq!(
            l,
            "spira-lint: RED — refused by inventory (1); errored: none"
        );
    }

    #[test_id(t8xahvt)]
    #[test]
    fn red_summary_errored_only_names_the_rule() {
        let l = red_summary(&[], &["deps-lint"], &[]);
        assert_eq!(l, "spira-lint: RED — errored: deps-lint");
    }

    struct Stub(&'static str, bool, Option<&'static str>);
    impl Rule for Stub {
        fn name(&self) -> &'static str {
            self.0
        }
        fn hint(&self) -> &'static str {
            "stub text"
        }
        fn applies_to(&self, _: &Entry) -> bool {
            true
        }
        fn check(&self, _: &Tree) -> Result<Vec<Finding>, LintError> {
            Ok(if self.1 {
                vec![Finding {
                    rule: self.0,
                    path: "a".into(),
                    line: Some(1),
                    message: "m".into(),
                }]
            } else {
                Vec::new()
            })
        }
        fn report(&self) -> Option<String> {
            self.2.map(str::to_string)
        }
    }

    #[test_id(tjs8x4c)]
    #[test]
    fn a_run_over_an_enforcing_and_a_report_rule_names_each_in_its_own_clause() {
        let t = Tree::from_paths(Path::new("nowhere"), ["a"], Vec::<String>::new());
        let rules: Vec<Box<dyn Rule>> = vec![
            Box::new(Stub("enforcer", true, None)),
            Box::new(Stub(
                "reporter",
                false,
                Some("reporter: a:1\nreporter: a:2\n"),
            )),
        ];
        let l = red_summary_of(&run(&t, &rules), None).unwrap();
        assert_eq!(l, "spira-lint: RED — refused by enforcer (1); errored: none; reported only, not refusing: reporter (2)");
        let rules: Vec<Box<dyn Rule>> =
            vec![Box::new(Stub("reporter", false, Some("reporter: a:1\n")))];
        assert_eq!(red_summary_of(&run(&t, &rules), None), None);
    }

    #[test_id(tt92mm5)]
    #[test]
    fn a_count_the_sites_no_longer_fill_survives_diff_scoping_though_the_branch_left_the_list_alone(
    ) {
        let mut d = DiffScope {
            files: Default::default(),
        };
        d.parse("--- a/demo/src/cli.rs\n+++ b/demo/src/cli.rs\n@@ -1 +1 @@\n-a\n+b\n");
        let f = Finding {
            rule: "bdq-read",
            path: "spira-lint/bdq-read-allow".into(),
            line: Some(5),
            message: "allows 2 sites, which now has 1 — lower it to 1 (the list only shrinks)"
                .into(),
        };
        assert!(!d.keeps(&f));
        assert!(kept_by(Some(&d), f.rule, &f));
    }

    #[test_id(t4nfu2r)]
    #[test]
    fn every_rule_has_a_non_empty_text() {
        let empty = rules_without_text(&all_rules());
        assert!(empty.is_empty(), "rules with no text: {empty:?}");
    }

    #[test_id(tsc61jl)]
    #[test]
    fn a_blank_text_is_found_and_named() {
        let rules: Vec<Box<dyn Rule>> = vec![Box::new(NoText), Box::new(Stub("s", false, None))];
        assert_eq!(rules_without_text(&rules), vec!["no-text"]);
    }

    struct NoText;
    impl Rule for NoText {
        fn name(&self) -> &'static str {
            "no-text"
        }
        fn hint(&self) -> &'static str {
            ""
        }
        fn applies_to(&self, _: &Entry) -> bool {
            true
        }
        fn check(&self, _: &Tree) -> Result<Vec<Finding>, LintError> {
            Ok(Vec::new())
        }
    }

    #[test_id(tmoj5vn)]
    #[test]
    fn a_planted_finding_is_followed_by_its_rules_own_text() {
        let t = testutil::TempDir::new("hint-after-finding");
        t.write(
            "a/src/lib.rs",
            "fn f() {\n    let _ = env!(\"CARGO_BIN_EXE_x\");\n}\n",
        );
        t.write(
            "a/Cargo.toml",
            "[package]\nname = \"a\"\n\n[features]\nintegration = []\n\n[dependencies]\nd = { path = \"../d\" }\n",
        );
        let tree = Tree::from_paths(
            t.path(),
            ["a/src/lib.rs", "a/Cargo.toml"],
            std::iter::empty::<&str>(),
        );
        for name in ["compile-time-path", "integration-closed"] {
            let rule: Vec<Box<dyn Rule>> = all_rules()
                .into_iter()
                .filter(|r| r.name() == name)
                .collect();
            let text = rule[0].hint();
            assert!(!text.is_empty());
            let r = &run(&tree, &rule)[0];
            assert!(
                r.outcome.as_ref().is_ok_and(|v| !v.is_empty()),
                "positive control: {name} found the planted offender"
            );
            assert_eq!(hint_line(r), format!("{name}: {text}"));
        }
    }
}
