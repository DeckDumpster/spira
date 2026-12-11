//! Composition by touched set (DESIGN.md "Composition", sp-2ghui): what a branch touches
//! decides what the gate runs. Pure: the engine hands in the changed files, the workspace
//! graph and the mode, and gets back the phases to run.

use spira_config::unit_tier as tier;
use spira_config::GateMode;
use std::collections::{BTreeSet, HashMap};

/// One changed path between the landing ref and the tree under test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: String,
    /// The file is executable on either side (a script with no extension is still a script).
    pub exec: bool,
}

/// The kinds of test target a crate, or a selection of crates, has: cargo refuses
/// `--lib` where no selected crate has a library, and `--test '*'` where none has a `tests/` target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Targets {
    pub lib: bool,
    pub bin: bool,
    pub test: bool,
}

impl Targets {
    fn union(self, o: Targets) -> Targets {
        Targets {
            lib: self.lib || o.lib,
            bin: self.bin || o.bin,
            test: self.test || o.test,
        }
    }
}

/// A workspace member, from `cargo metadata --no-deps`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub targets: Targets,
    /// The member's directory relative to the workspace root, `/`-separated, no trailing `/`.
    pub dir: String,
    /// Names of the workspace members it depends on (normal, dev or build).
    pub deps: Vec<String>,
    /// The subset of `deps` that goes into its binaries (normal or build, not dev): the
    /// source closure of a gate tool (toolkey.rs).
    pub build_deps: Vec<String>,
    /// Workspace crates whose binaries its tests launch (`[package.metadata.spira] test-bins`).
    pub test_bins: Vec<String>,
    /// Names of its `bin` targets.
    pub bins: Vec<String>,
    /// It builds the wrapper nextest runs around every test (`[package.metadata.spira] test-wrapper`).
    pub test_wrapper: bool,
    /// Tree paths its sources read outside its own directory ([`with_reads`]).
    pub reads: Vec<String>,
    /// The subset of `deps` whose library its integration tests call ([`with_drives`]).
    pub drives: Vec<String>,
}

impl From<&Member> for spira_config::input_hash::Member {
    fn from(m: &Member) -> Self {
        spira_config::input_hash::Member {
            name: m.name.clone(),
            dir: m.dir.clone(),
            deps: m.deps.clone(),
            build_deps: m.build_deps.clone(),
            test_bins: m.test_bins.clone(),
        }
    }
}

/// What one changed path is, for composition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    /// A file inside a workspace member's directory.
    Crate(String),
    /// A workspace-wide build input (root `Cargo.toml`, `Cargo.lock`, the toolchain pin,
    /// `Makefile`, `clippy.toml`, `.cargo/`): every member is touched.
    Workspace,
    /// `docs/`, `wiki/`, any `*.md` or `*.txt` outside a crate.
    Doc,
    /// A suite or its library (`spira/test-*`, `spira/testlib/`): the round runs these.
    Suite,
    /// A bash (or other script) component: `*.sh`, `*.bash`, `*.py`, or any executable file
    /// outside a crate. Touching one keeps today's full sequence.
    Script,
    /// `systemd/` outside a crate: unit templates that crate tests read from `../systemd`.
    Units,
    /// The config registry and delta: files crate tests read from `CARGO_MANIFEST_DIR/..`.
    Registry,
    /// Anything else (data files, examples): nothing to build.
    Config,
}

/// What the gate runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composition {
    /// The repository's gate string, whole — today's sequence. `why` names the reason.
    Suites { why: String },
    /// The gate string with suites off and without the build fence ([`gate_string`]), then
    /// `cargo build` and `cargo test` of `crates` on the host. `touched` are the members whose files changed (or `*` for a workspace
    /// input); `crates` adds their dependents, direct and transitive, sorted.
    Unit {
        touched: Vec<String>,
        crates: Vec<String>,
        targets: Targets,
        /// Dependents the selection computed and the cap dropped; sorted. The round tests them.
        dropped: Vec<String>,
        /// The workspace crates `crates` declare in `test-bins`, sorted: built before the tests run.
        test_bins: Vec<String>,
        /// The store-read check runs although the cap dropped its crate ([`READ_CHECK_ID`]).
        read_check: bool,
    },
    /// The gate string with suites off: nothing buildable changed. Under `gate_mode = fences`
    /// every unforced trial composes this, and the string has lost its suites step
    /// ([`without_suites`]).
    Fences,
}

impl Composition {
    /// The one-word label the meter and the verdict record carry.
    pub fn label(&self) -> String {
        match self {
            Composition::Suites { why } => format!("suites({why})"),
            Composition::Unit { .. } => "unit".into(),
            Composition::Fences => "fences".into(),
        }
    }
    /// Suites off in the gate string's own run.
    pub fn suites_off(&self) -> bool {
        !matches!(self, Composition::Suites { .. })
    }
}

fn under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The member whose directory holds `path` (the deepest, so a nested member wins).
pub(crate) fn owner<'m>(path: &str, members: &'m [Member]) -> Option<&'m Member> {
    members
        .iter()
        .filter(|m| !m.dir.is_empty() && under(path, &m.dir))
        .max_by_key(|m| m.dir.len())
}

pub fn classify(c: &Changed, members: &[Member]) -> Class {
    let p = c.path.as_str();
    if let Some(m) = owner(p, members) {
        return Class::Crate(m.name.clone());
    }
    if matches!(
        p,
        "Cargo.toml"
            | "Cargo.lock"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "Makefile"
            | "clippy.toml"
    ) || p.starts_with(".cargo/")
    {
        return Class::Workspace;
    }
    if p.starts_with("docs/") || p.starts_with("wiki/") || p.ends_with(".md") || p.ends_with(".txt")
    {
        return Class::Doc;
    }
    if p.starts_with("spira/test-") || p.starts_with("spira/testlib/") {
        return Class::Suite;
    }
    if under(p, "spira/conf.d")
        || under(p, "spira/conf.toml.d")
        || under(p, "spira/config-delta.d")
        || p == "spira/config-delta.toml"
    {
        return Class::Registry;
    }
    if p.ends_with(".sh") || p.ends_with(".bash") || p.ends_with(".py") || c.exec {
        return Class::Script;
    }
    if under(p, "systemd") {
        return Class::Units;
    }
    Class::Config
}

/// The members whose sources read `path` ([`with_reads`]), added after the dependents expansion:
/// a reader is selected for what it reads, and its own dependents read nothing of it.
fn add_readers(path: &str, members: &[Member], readers: &mut BTreeSet<String>) {
    readers.extend(
        members
            .iter()
            .filter(|m| m.reads.iter().any(|r| source_reads::reads_path(r, path)))
            .map(|m| m.name.clone()),
    );
}

/// `members` with the paths each one's sources read, found from the sources in `tree`.
pub fn with_reads(mut members: Vec<Member>, tree: &std::path::Path) -> Vec<Member> {
    let crates: Vec<source_reads::Crate> = members
        .iter()
        .map(|m| source_reads::Crate {
            name: m.name.clone(),
            dir: m.dir.clone(),
        })
        .collect();
    let found = source_reads::Reads::scan(tree, &crates);
    for m in &mut members {
        m.reads = found
            .by_crate()
            .get(m.name.as_str())
            .map(|p| p.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default();
    }
    members
}

/// For each member with integration tests, the dependencies whose library those tests call: a
/// `<lib>::` path in a source under the member's `tests/`.
pub fn scan_drives(members: &[Member], tree: &std::path::Path) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    for m in members
        .iter()
        .filter(|m| m.targets.test && !m.dir.is_empty())
    {
        let mut texts = Vec::new();
        rs_texts(&tree.join(&m.dir).join("tests"), &mut texts);
        let driven: Vec<String> = m
            .deps
            .iter()
            .filter(|d| {
                let path = format!("{}::", d.replace('-', "_"));
                texts.iter().any(|t| calls_path(t, &path))
            })
            .cloned()
            .collect();
        if !driven.is_empty() {
            out.insert(m.name.clone(), driven);
        }
    }
    out
}

fn rs_texts(dir: &std::path::Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => rs_texts(&p, out),
            Ok(t) if t.is_file() && p.extension().is_some_and(|x| x == "rs") => {
                out.extend(std::fs::read_to_string(&p))
            }
            _ => {}
        }
    }
}

/// `path` (`name::`) appears in `text` as the start of a path, not the tail of a longer name.
fn calls_path(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(i, _)| {
        !text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// `members` with what each one's integration tests call, as [`scan_drives`] found it.
pub fn with_drives(mut members: Vec<Member>, found: &HashMap<String, Vec<String>>) -> Vec<Member> {
    for m in &mut members {
        m.drives = found.get(&m.name).cloned().unwrap_or_default();
    }
    members
}

/// `seed` plus every member that depends directly on one of them; sorted.
pub fn with_dependents(seed: &BTreeSet<String>, members: &[Member]) -> Vec<String> {
    let mut rdeps: HashMap<&str, Vec<&str>> = HashMap::new();
    for m in members {
        for d in &m.deps {
            rdeps.entry(d.as_str()).or_default().push(m.name.as_str());
        }
    }
    let mut out: BTreeSet<String> = seed.clone();
    for n in seed {
        for r in rdeps.get(n.as_str()).into_iter().flatten() {
            out.insert(r.to_string());
        }
    }
    out.into_iter().collect()
}

/// `seed` plus every member that depends on one of them, directly or through others; sorted.
pub fn with_transitive_dependents(seed: &BTreeSet<String>, members: &[Member]) -> Vec<String> {
    let mut out: BTreeSet<String> = seed.clone();
    loop {
        let next: BTreeSet<String> = members
            .iter()
            .filter(|m| m.deps.iter().any(|d| out.contains(d)))
            .map(|m| m.name.clone())
            .collect();
        let before = out.len();
        out.extend(next);
        if out.len() == before {
            return out.into_iter().collect();
        }
    }
}

/// The `-p` selection for a diff: every workspace member it touches plus its dependents
/// (`transitive` or direct only) — never `--workspace`. A workspace-wide input (root manifest,
/// lockfile, toolchain pin) names every member.
pub fn select_crates(
    diff_raw: &[u8],
    metadata_json: &str,
    tree: &std::path::Path,
    transitive: bool,
) -> Result<Vec<String>, String> {
    let members = with_reads(parse_metadata(metadata_json)?, tree);
    let mut touched = BTreeSet::new();
    let mut workspace = false;
    let mut readers = BTreeSet::new();
    for c in parse_diff_raw(diff_raw) {
        let class = classify(&c, &members);
        add_readers(&c.path, &members, &mut readers);
        match class {
            Class::Crate(n) => {
                touched.insert(n);
            }
            Class::Workspace => workspace = true,
            Class::Doc
            | Class::Suite
            | Class::Script
            | Class::Config
            | Class::Units
            | Class::Registry => {}
        }
    }
    if workspace {
        return Ok(members.iter().map(|m| m.name.clone()).collect());
    }
    let mut out = if transitive {
        with_transitive_dependents(&touched, &members)
    } else {
        with_dependents(&touched, &members)
    };
    out.extend(readers);
    out.sort();
    out.dedup();
    Ok(out)
}

/// The inputs that force today's sequence whatever the mode says.
#[derive(Clone, Debug, Default)]
pub struct Forces {
    /// `SPIRA_GATE_ALL=1`: the caller asked for the full corpus.
    pub gate_all: bool,
    /// `SPIRA_GATE_UNIT_MAX_CRATES`: the most crates the unit tier may select before it narrows.
    pub unit_cap: Option<usize>,
}

/// `gate_mode = fences` in force and nothing forcing the whole sequence: the trial runs the
/// fences, the build fence and the unit tests of the crates a branch touches — the gate string
/// without its suites step. The engine reads this before the verdict key, since the
/// string it hashes is the one that runs.
pub fn fences_only(mode: GateMode, forces: &Forces) -> bool {
    mode == GateMode::Fences && !forces.gate_all
}

/// THE DECISION (DESIGN.md "Composition").
pub fn compose(
    mode: GateMode,
    forces: &Forces,
    changed: &[Changed],
    members: Result<&[Member], &str>,
) -> Composition {
    let suites = |why: &str| Composition::Suites { why: why.into() };
    if mode == GateMode::Suites {
        return suites("mode");
    }
    if forces.gate_all {
        return suites("gate-all");
    }
    // Fences mode: the fences and the build fence always run; a branch that touches crates also
    // runs those crates' unit tests (and their dependents'), so a broken unit test is red at the
    // gate rather than in a round. Scripts and workspace inputs add nothing here: the round still
    // tests them.
    if fences_only(mode, forces) {
        let Ok(members) = members else {
            return Composition::Fences;
        };
        let mut touched = BTreeSet::new();
        let mut readers = BTreeSet::new();
        for c in changed {
            let class = classify(c, members);
            add_readers(&c.path, members, &mut readers);
            if let Class::Crate(n) = class {
                touched.insert(n);
            }
        }
        return unit_of(touched, readers, members, forces.unit_cap);
    }
    let members = match members {
        Ok(m) => m,
        Err(_) => return suites("no-metadata"),
    };
    let mut touched = BTreeSet::new();
    let mut workspace = false;
    let mut readers = BTreeSet::new();
    for c in changed {
        let class = classify(c, members);
        add_readers(&c.path, members, &mut readers);
        match class {
            Class::Script => return suites("script"),
            Class::Crate(n) => {
                touched.insert(n);
            }
            Class::Workspace => workspace = true,
            Class::Doc | Class::Suite | Class::Config | Class::Units | Class::Registry => {}
        }
    }
    if workspace {
        let all: Vec<String> = {
            let mut v: Vec<String> = members.iter().map(|m| m.name.clone()).collect();
            v.sort();
            v.dedup();
            v
        };
        if all.is_empty() {
            return suites("no-metadata");
        }
        return Composition::Unit {
            touched: vec!["*".into()],
            targets: targets_of(&all, members),
            test_bins: test_bins_of(&all, members),
            crates: all,
            dropped: Vec::new(),
            read_check: false,
        };
    }
    unit_of(touched, readers, members, forces.unit_cap)
}

const SIM: &str = "spira-sim";
const RUNTIME: &str = "spira-runtime";
const DECLARATION: &str = "task-declaration";

/// The `#[test_id]` of the check that every store read a task declares falls under a prefix its
/// row declares; nextest names a test by its id, so the filter holds wherever the test lives.
pub const READ_CHECK_ID: &str = "tm688r1";

/// `crates` and, when the read check runs, the crate it lives in: what the build compiles.
pub fn built_crates(crates: &[String], read_check: bool) -> Vec<String> {
    let mut all = crates.to_vec();
    if read_check {
        all.push(RUNTIME.into());
        all.sort();
        all.dedup();
    }
    all
}

/// A touched crate declares a decider or task (it depends on the declaration crate) and `reached`
/// depends on it: the cap never drops `reached`'s tests for it.
fn declares_reaching(touched: &BTreeSet<String>, members: &[Member], reached: &str) -> bool {
    touched.iter().any(|t| {
        members
            .iter()
            .any(|m| &m.name == t && m.deps.iter().any(|d| d == DECLARATION))
            && with_transitive_dependents(&BTreeSet::from([t.clone()]), members)
                .iter()
                .any(|c| c == reached)
    })
}

/// The members that depend directly on a touched crate that declares a task or decider and whose
/// integration tests call it: the cap never drops them.
fn drivers_of_declaring(touched: &BTreeSet<String>, members: &[Member]) -> Vec<String> {
    let declaring = |t: &&String| {
        members
            .iter()
            .any(|m| &m.name == *t && m.deps.iter().any(|d| d == DECLARATION))
    };
    let touched_declaring: Vec<&String> = touched.iter().filter(declaring).collect();
    members
        .iter()
        .filter(|m| {
            m.deps.iter().any(|d| touched_declaring.contains(&d))
                && m.drives.iter().any(|d| touched_declaring.contains(&d))
        })
        .map(|m| m.name.clone())
        .collect()
}

fn unit_of(
    mut touched: BTreeSet<String>,
    readers: BTreeSet<String>,
    members: &[Member],
    cap: Option<usize>,
) -> Composition {
    if touched.is_empty() && readers.is_empty() {
        return Composition::Fences;
    }
    let within = |mut crates: Vec<String>| {
        crates.extend(readers.iter().cloned());
        crates.sort();
        crates.dedup();
        crates
    };
    let full = within(with_transitive_dependents(&touched, members));
    let mut crates = full.clone();
    if cap.is_some_and(|c| crates.len() > c) {
        crates = within(with_dependents(&touched, members));
        if cap.is_some_and(|c| crates.len() > c) {
            crates = within(touched.iter().cloned().collect());
        }
    }
    if declares_reaching(&touched, members, SIM) && !crates.iter().any(|c| c == SIM) {
        crates.push(SIM.into());
        crates.sort();
    }
    for d in drivers_of_declaring(&touched, members) {
        if !crates.contains(&d) {
            crates.push(d);
            crates.sort();
        }
    }
    let read_check =
        declares_reaching(&touched, members, RUNTIME) && !crates.iter().any(|c| c == RUNTIME);
    touched.extend(readers.iter().cloned());
    let dropped = full.into_iter().filter(|c| !crates.contains(c)).collect();
    // After the cap: the unifier is no part of what is tested.
    with_unifier(&mut crates, members);
    Composition::Unit {
        touched: touched.into_iter().collect(),
        targets: targets_of(&crates, members),
        test_bins: test_bins_of(&built_crates(&crates, read_check), members),
        crates,
        dropped,
        read_check,
    }
}

/// The packages whose binaries the tests of `crates` launch: what the crates declare, and the
/// package that builds the wrapper nextest runs around every test.
pub fn test_bins_of(crates: &[String], members: &[Member]) -> Vec<String> {
    let mut all: BTreeSet<&String> = members
        .iter()
        .filter(|m| crates.contains(&m.name))
        .flat_map(|m| &m.test_bins)
        .collect();
    if let (Some(w), false) = (members.iter().find(|m| m.test_wrapper), crates.is_empty()) {
        all.insert(&w.name);
    }
    all.into_iter().cloned().collect()
}

/// The `bin` target names of the workspace crates `test_bins`, sorted: the files the gate
/// expects in the trial's `debug` directory.
pub fn bin_files(test_bins: &[String], members: &[Member]) -> Vec<String> {
    let all: BTreeSet<&String> = members
        .iter()
        .filter(|m| test_bins.contains(&m.name))
        .flat_map(|m| &m.bins)
        .collect();
    all.into_iter().cloned().collect()
}

/// Adds the workspace's feature unifier to a selection that has something in it.
pub fn with_unifier(crates: &mut Vec<String>, members: &[Member]) {
    let u = tier::UNIFIER_PACKAGE;
    if !crates.is_empty() && !crates.iter().any(|c| c == u) && members.iter().any(|m| m.name == u) {
        crates.push(u.to_string());
        crates.sort();
    }
}

/// The unifier has no tests, so it names no kind of target to run.
pub fn targets_of(crates: &[String], members: &[Member]) -> Targets {
    members
        .iter()
        .filter(|m| crates.contains(&m.name) && m.name != tier::UNIFIER_PACKAGE)
        .fold(Targets::default(), |acc, m| acc.union(m.targets))
}

/// A `cargo metadata` package's `[package.metadata.spira] test-bins`: the one reader of the key.
pub fn package_test_bins(package: &serde_json::Value) -> Result<Vec<String>, String> {
    let name = package
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or_default();
    match package.pointer("/metadata/spira/test-bins") {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .map(|b| {
                b.as_str()
                    .map(String::from)
                    .ok_or_else(|| format!("{name}: test-bins must be strings"))
            })
            .collect(),
        Some(_) => Err(format!("{name}: test-bins must be an array")),
    }
}

/// `cargo metadata --format-version 1 --no-deps` → the workspace members.
pub fn parse_metadata(json: &str) -> Result<Vec<Member>, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("cargo metadata: {e}"))?;
    let root = v
        .get("workspace_root")
        .and_then(|r| r.as_str())
        .ok_or("cargo metadata: no workspace_root")?
        .trim_end_matches('/')
        .to_string();
    let members: BTreeSet<&str> = v
        .get("workspace_members")
        .and_then(|m| m.as_array())
        .ok_or("cargo metadata: no workspace_members")?
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    let pkgs = v
        .get("packages")
        .and_then(|p| p.as_array())
        .ok_or("cargo metadata: no packages")?;
    // (name, absolute dir)
    #[allow(clippy::type_complexity)]
    let mut raw: Vec<(
        String,
        String,
        Vec<(String, bool)>,
        Targets,
        Vec<String>,
        Vec<String>,
        bool,
    )> = Vec::new();
    for p in pkgs {
        let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("");
        if !members.contains(id) {
            continue;
        }
        let name = p
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let manifest = p
            .get("manifest_path")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let dir = manifest
            .strip_suffix("/Cargo.toml")
            .unwrap_or(manifest)
            .to_string();
        let dep_dirs = p
            .get("dependencies")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let path = d.get("path").and_then(|x| x.as_str())?;
                let dev = d.get("kind").and_then(|k| k.as_str()) == Some("dev");
                Some((path.trim_end_matches('/').to_string(), dev))
            })
            .collect();
        if name.is_empty() {
            return Err("cargo metadata: a member with no name".into());
        }
        let mut targets = Targets::default();
        for kind in p
            .get("targets")
            .and_then(|t| t.as_array())
            .into_iter()
            .flatten()
            .flat_map(|t| {
                t.get("kind")
                    .and_then(|k| k.as_array())
                    .into_iter()
                    .flatten()
            })
            .filter_map(|k| k.as_str())
        {
            match kind {
                "lib" | "rlib" | "dylib" | "proc-macro" => targets.lib = true,
                "bin" => targets.bin = true,
                "test" => targets.test = true,
                _ => {}
            }
        }
        let bins: Vec<String> = p
            .get("targets")
            .and_then(|t| t.as_array())
            .into_iter()
            .flatten()
            .filter(|t| {
                t.get("kind")
                    .and_then(|k| k.as_array())
                    .is_some_and(|k| k.iter().any(|k| k.as_str() == Some("bin")))
            })
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        let test_bins = package_test_bins(p)?;
        let test_wrapper = p
            .pointer("/metadata/spira/test-wrapper")
            .and_then(|w| w.as_bool())
            .unwrap_or(false);
        raw.push((name, dir, dep_dirs, targets, bins, test_bins, test_wrapper));
    }
    let by_dir: HashMap<String, String> = raw
        .iter()
        .map(|(n, d, ..)| (d.clone(), n.clone()))
        .collect();
    let rel = |d: &str| -> String {
        d.strip_prefix(&root)
            .map(|r| r.trim_start_matches('/').to_string())
            .unwrap_or_else(|| d.to_string())
    };
    let mut out: Vec<Member> = raw
        .iter()
        .map(|(n, d, deps, targets, bins, test_bins, test_wrapper)| {
            let names = |all: bool| -> Vec<String> {
                let mut v: Vec<String> = deps
                    .iter()
                    .filter(|(_, dev)| all || !dev)
                    .filter_map(|(dd, _)| by_dir.get(dd).cloned())
                    .collect();
                v.sort();
                v.dedup();
                v
            };
            Member {
                name: n.clone(),
                dir: rel(d),
                deps: names(true),
                build_deps: names(false),
                targets: *targets,
                test_bins: test_bins.clone(),
                bins: bins.clone(),
                test_wrapper: *test_wrapper,
                reads: Vec::new(),
                drives: Vec::new(),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// `git diff --raw -z --no-renames` → the changed paths and whether either side is
/// executable (`100755`).
pub fn parse_diff_raw(z: &[u8]) -> Vec<Changed> {
    let s = String::from_utf8_lossy(z);
    let mut it = s.split('\0');
    let mut out = Vec::new();
    while let Some(head) = it.next() {
        let head = head.trim_start_matches('\n');
        if !head.starts_with(':') {
            continue;
        }
        let Some(path) = it.next() else { break };
        let f: Vec<&str> = head[1..].split(' ').collect();
        let exec = f.iter().take(2).any(|m| *m == "100755");
        out.push(Changed {
            path: path.to_string(),
            exec,
        });
    }
    out
}

/// The width of the host phases: `CARGO_BUILD_JOBS` — the host's cores, whatever
/// the pool's size. How many gates run together is `certify_par`'s job, never a narrower
/// gate (law-reduce-the-count-never-throttle-the-job; gate/DESIGN-admission.md D3). It was
/// `cores ÷ certify_par`, which slowed a lone gate for gates that did not exist.
pub fn jobs(host_cores: u64) -> u64 {
    host_cores.max(1)
}

fn pkgs(crates: &[String]) -> String {
    crates.iter().fold(String::new(), |acc, c| acc + " -p " + c)
}

/// The build fence's step in a repository gate string (`spira/build-fence.sh`, sp-9uro3): a
/// `make build` — the release profile, the whole workspace, cold in a fresh gate tree.
pub const BUILD_FENCE_STEP: &str = "bash spira/build-fence.sh";

/// THE GATE STRING A COMPOSITION RUNS (sp-aprxm). A unit composition has its own build
/// phase, which compiles every touched crate and its dependents, every target, in the
/// `dev` profile; the build fence's cold release `make build` of the whole workspace in
/// front of it only proved the same thing again, at 85% of a Rust-only gate's wall. So a unit
/// composition runs the gate string with the build fence's step removed, and every other
/// composition (suites, fences) runs it whole.
///
/// The step is removed only where it is a whole element of the `&&` chain: at the start or
/// after `&& `, and followed by ` &&` or the end. The second value says whether it was.
pub fn gate_string(comp: &Composition, gate: &str) -> (String, bool) {
    if !matches!(comp, Composition::Unit { .. }) {
        return (gate.to_string(), false);
    }
    let step = BUILD_FENCE_STEP;
    let mut out = String::with_capacity(gate.len());
    let mut rest = gate;
    let mut dropped = false;
    while let Some(i) = rest.find(step) {
        let before = &rest[..i];
        let after = &rest[i + step.len()..];
        let head_ok =
            (out.is_empty() && before.trim().is_empty()) || before.trim_end().ends_with("&&");
        let tail_ok = after.trim_start().starts_with("&&") || after.trim().is_empty();
        if !(head_ok && tail_ok) {
            out.push_str(&rest[..i + step.len()]);
            rest = after;
            continue;
        }
        dropped = true;
        if let Some(t) = after.trim_start().strip_prefix("&&") {
            // `… && STEP && rest` or `STEP && rest`: keep what came before, drop `STEP && `.
            out.push_str(before);
            rest = t.trim_start();
        } else {
            // `… && STEP` at the end: drop the ` && STEP`.
            let b = before.trim_end();
            out.push_str(b.strip_suffix("&&").unwrap_or(b).trim_end());
            rest = "";
        }
    }
    out.push_str(rest);
    if dropped && out.trim().is_empty() {
        out = "true".into();
    }
    (out, dropped)
}

/// Top-level `&&` elements of a gate string, or `None` when any element is not a `gate.steps`
/// step (a `bash` script, a quoted tool variable, a `{ }` group) or the string chains with
/// anything but `&&`: such a string keeps its own short-circuit semantics.
pub(crate) fn chain_steps(cmd: &str) -> Option<Vec<String>> {
    let (mut steps, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    let c: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '{' => depth += 1,
            '}' => depth -= 1,
            '&' if depth == 0 && c.get(i + 1) == Some(&'&') => {
                steps.push(std::mem::take(&mut cur));
                i += 2;
                continue;
            }
            '|' | ';' | '\n' if depth == 0 => return None,
            _ => {}
        }
        cur.push(c[i]);
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    steps.push(cur);
    let steps: Vec<String> = steps.into_iter().map(|s| s.trim().to_string()).collect();
    let ok = |s: &String| s.starts_with("bash ") || s.starts_with("\"$") || s.starts_with("{ ");
    (steps.len() > 1 && steps.iter().all(ok)).then_some(steps)
}

/// Whether a gate-string element is the suites step (the selector and the suite runner), not
/// a fence.
pub fn is_suites_step(step: &str) -> bool {
    step_label(step) == "suites"
}

/// THE GATE STRING UNDER `gate_mode = fences`: the string with every suites step removed.
/// A string that is not a plain `&&` chain of steps ([`chain_steps`]) is returned whole, with
/// its suites off by the environment as before; one whose every element is a suites step
/// becomes `true`.
pub fn without_suites(cmd: &str) -> String {
    let Some(steps) = chain_steps(cmd) else {
        return cmd.to_string();
    };
    let kept: Vec<String> = steps.into_iter().filter(|s| !is_suites_step(s)).collect();
    if kept.is_empty() {
        return "true".into();
    }
    kept.join(" && ")
}

/// The unit a step reports under: the fence it runs, or `suites` for the selector's group.
fn step_label(step: &str) -> String {
    if step.contains("SPIRA_TESTENV_BIN") || step.contains("SPIRA_SELECT_BIN") {
        return "suites".into();
    }
    if step.contains("SPIRA_LINT_BIN") {
        return crate::fence::LINT.into();
    }
    if step.contains("SPIRA_GUARD_BIN") {
        return crate::fence::GUARD.into();
    }
    if let Some(own) = crate::fence::OWN_FENCES
        .iter()
        .find(|f| step.contains(&format!(" {f} ")))
    {
        return (*own).into();
    }
    let stem = |w: &str| {
        w.rsplit('/')
            .next()
            .unwrap_or(w)
            .trim_end_matches(".sh")
            .to_string()
    };
    match crate::parse::bash_paths(step).first() {
        Some(p) => stem(p),
        None => step
            .split_whitespace()
            .next()
            .map(|w| {
                w.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect()
            })
            .filter(|s: &String| !s.is_empty())
            .unwrap_or_else(|| "step".into()),
    }
}

/// THE VERDICT IS THE SET OF RESULTS, NOT THE FIRST FAILURE. A gate string that is a plain
/// `&&` chain of steps runs every step and prints one `gate-step <ok|RED> rc=<n> :: <unit>`
/// line for each; the exit is the first non-zero status, except that a step's 75 (it could
/// not judge) wins, because a red elsewhere must never let an unjudged step read as passed.
/// Any other string is returned unchanged. Each step's start, and the chain's end, go to
/// `SPIRA_GATE_STEPS` ([`step_secs`](crate::parse::step_secs)); without the end line the last
/// step would absorb the phases that follow the chain.
pub fn run_all(cmd: &str) -> String {
    let Some(steps) = chain_steps(cmd) else {
        return cmd.to_string();
    };
    let mark = |name: &str| {
        format!("[ -z \"${{SPIRA_GATE_STEPS:-}}\" ] || printf '%s\\t%(%s)T\\n' '{name}' -1 >>\"$SPIRA_GATE_STEPS\"\n")
    };
    let mut s = String::from("_g_rc=0; _g_hard=0\n");
    for st in &steps {
        let l = step_label(st);
        s.push_str(&mark(&l));
        s.push_str(&format!(
            "( {st}\n); _g_r=$?; if [ \"$_g_r\" -eq 0 ]; then echo \"gate-step ok rc=0 :: {l}\"; else echo \"gate-step RED rc=$_g_r :: {l}\"; [ \"$_g_rc\" -eq 0 ] && _g_rc=$_g_r; [ \"$_g_r\" -eq 75 ] && _g_hard=75; fi\n"
        ));
    }
    s.push_str(&mark(crate::parse::STEPS_END));
    s.push_str("[ \"$_g_hard\" -ne 0 ] && exit \"$_g_hard\"; exit \"$_g_rc\"");
    s
}

/// The words of the unit build line, shared by the gate's build phase and testenv's unit tier so
/// both produce the same artefacts for the same crates: the default profile, no config override, no `-j`.
///
/// The build is [`spira_config::unit_tier::build_words`] with `--timings`: it compiles the test
/// harnesses only, with the flags the test phase uses, so the test phase recompiles nothing. The
/// non-test build of each lib and bin (code behind `cfg(not(test))`) is the round's job, which
/// builds the whole workspace in release before anything lands (operator ruling 2026-11-10:
/// build targets once).
///
/// Only the named crates build; the binaries of other crates their tests launch are built ahead
/// of it ([`unit_commands_with`]).
pub fn unit_build_words(crates: &[String]) -> Vec<String> {
    let sel = pkgs(crates);
    let mut words = vec!["cargo".to_string()];
    words.extend(
        spira_config::unit_tier::build_words(None, sel.trim())
            .split_whitespace()
            .map(String::from),
    );
    words.insert(3, "--timings".into());
    words
}

/// Where the unit phase's nextest config lives, relative to the trial tree.
pub const NEXTEST_CONFIG: &str = "target/gate-unit-nextest.toml";

/// Where the trial's deny list is written, relative to the trial tree.
pub const DENY_LIST: &str = "target/gate-deny-list";

/// Prefixes every test command: one sandbox for the whole run, so each test's own runner finds
/// itself held instead of building a bubblewrap of its own.
const AROUND: &str = "tools/test-sandbox/runner --around";

/// The test phase's commands in the order they run, each over `crates`: the unit tier, the
/// integration targets ([`spira_config::unit_tier`]). A tier none of the selected
/// crates has a target for is absent, since cargo refuses a flag no selected crate satisfies.
pub fn unit_test_commands(
    crates: &[String],
    targets: Targets,
    deny: &tier::DenyList,
) -> Vec<String> {
    labelled_test_commands(crates, targets, deny)
        .into_iter()
        .map(|(_, c)| c)
        .collect()
}

/// [`unit_test_commands`], each with the `gate-substep` name its seconds are reported under.
fn labelled_test_commands(
    crates: &[String],
    targets: Targets,
    _deny: &tier::DenyList,
) -> Vec<(&'static str, String)> {
    let sel = pkgs(crates);
    let sel = sel.trim();
    let mut cmds = Vec::new();
    if targets.lib || targets.bin {
        let filter = if targets.lib {
            tier::LIB_BINS
        } else {
            "--bins"
        };
        cmds.push((
            "unit",
            format!(
                "{AROUND} cargo {}",
                tier::unit_words(NEXTEST_CONFIG, None, sel, filter)
            ),
        ));
    }
    if targets.test {
        cmds.push((
            "integration",
            format!(
                "{AROUND} cargo {}",
                tier::integration_words(NEXTEST_CONFIG, None, sel)
            ),
        ));
    }
    cmds
}

/// The one test [`READ_CHECK_ID`] names, over the build phase's own selection so it resolves the
/// features that build did and compiles nothing.
fn read_check_command(crates: &[String]) -> String {
    format!(
        "{AROUND} cargo {} -E 'test({READ_CHECK_ID})'",
        tier::integration_words(
            NEXTEST_CONFIG,
            None,
            pkgs(&built_crates(crates, true)).trim()
        )
    )
}

/// The line a bracketed test command prints with its own wall seconds ([`crate::parse::test_split`]).
pub const SUBSTEP_MARK: &str = "gate-substep";

/// The test phase's one shell line over [`unit_test_commands`], `tail` appended to each tier.
pub fn unit_test_phase(
    crates: &[String],
    targets: Targets,
    deny: &tier::DenyList,
    tail: &str,
) -> String {
    unit_test_phase_with(crates, targets, false, deny, tail)
}

/// [`unit_test_phase`], with the store-read check run after the tiers when `read_check`.
pub fn unit_test_phase_with(
    crates: &[String],
    targets: Targets,
    read_check: bool,
    deny: &tier::DenyList,
    tail: &str,
) -> String {
    let mut test = format!(
        "{AROUND} cargo nextest --version >/dev/null 2>&1 || {{ echo 'gate: the test sandbox could not start cargo nextest — refusing to judge unit tests without it'; exit {NO_NEXTEST_RC}; }}; _g_rc=0",
    );
    let mut commands = labelled_test_commands(crates, targets, deny);
    if read_check {
        commands.push(("read-check", read_check_command(crates)));
    }
    for (label, c) in commands {
        test.push_str(&format!(
            "; _g_t=$SECONDS; {c}{tail}; _g_r=$?; echo \"{SUBSTEP_MARK} {label} secs=$((SECONDS-_g_t))\"; [ \"$_g_rc\" -ne 0 ] || _g_rc=$_g_r"
        ));
    }
    test.push_str("; exit $_g_rc");
    test
}

/// The test phase's exit when it could not start nextest: no verdict on any test.
pub const NO_NEXTEST_RC: i32 = 75;

/// The unit phases' commands, in order: build ([`unit_build_words`]), then the tests
/// ([`unit_test_commands`]): each runs whatever the one before it did, the exit is the first
/// non-zero status, and a sandbox that cannot start `cargo nextest` is 75, could not judge, never a red branch.
pub fn unit_commands(
    crates: &[String],
    targets: Targets,
    jobs: u64,
    deny: &tier::DenyList,
) -> [(&'static str, String); 2] {
    unit_commands_with(crates, &[], targets, false, jobs, deny)
}

/// [`unit_commands`], its build phase first building every `--bins` of `test_bins` ([`unit_build_argvs`]), with no tools of the tree's.
pub fn unit_commands_with(
    crates: &[String],
    test_bins: &[String],
    targets: Targets,
    read_check: bool,
    jobs: u64,
    deny: &tier::DenyList,
) -> [(&'static str, String); 2] {
    let test = unit_test_phase_with(crates, targets, read_check, deny, "");
    let build =
        unit_build_commands(&built_crates(crates, read_check), test_bins, &[], jobs).join(" && ");
    [("build", build), ("test", test)]
}

/// The build phase's commands, each a shell line, in the order they run: the `--bins` build
/// ([`unit_build_argvs`]), then the test harnesses.
pub fn unit_build_commands(
    crates: &[String],
    test_bins: &[String],
    tools: &[String],
    jobs: u64,
) -> Vec<String> {
    unit_build_argvs(crates, test_bins, tools)
        .iter()
        .map(|a| format!("CARGO_BUILD_JOBS={jobs} {}", a.join(" ")))
        .collect()
}

/// The build phase's argv lists: with `test_bins` or `tools` (the gate's tools, when the tree
/// builds them), the `--bins` build over `crates` plus those packages, so one feature
/// unification covers them all, then [`unit_build_words`]. The tools phase runs that first
/// command too ([`crate::engine::tools_for`]), so it is already fresh here.
pub fn unit_build_argvs(
    crates: &[String],
    test_bins: &[String],
    tools: &[String],
) -> Vec<Vec<String>> {
    let mut argvs = Vec::new();
    if !test_bins.is_empty() || !tools.is_empty() {
        let mut sel = crates.to_vec();
        for p in test_bins.iter().chain(tools) {
            if !sel.contains(p) {
                sel.push(p.clone());
            }
        }
        let mut words: Vec<String> = ["cargo"].into_iter().map(String::from).collect();
        words.extend(
            spira_config::unit_tier::bin_build_words(pkgs(&sel).trim())
                .split_whitespace()
                .map(String::from),
        );
        words.insert(2, "--timings".into());
        argvs.push(words);
    }
    argvs.push(unit_build_words(crates));
    argvs
}

fn rerun_command(rerun: &str) -> String {
    format!(
        "{AROUND} cargo {}",
        spira_config::unit_tier::rerun_words(None, rerun)
    )
}

fn sh_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

/// The unit test phase's command as one line a person can paste at a workspace root: the
/// phase's cleared environment, then the test command narrowed to `rerun` (cargo's own
/// `-p <package> <target>` words).
pub fn reproduce_line(env: &[(String, String)], rerun: &str) -> String {
    let vars: String = env
        .iter()
        .map(|(k, v)| format!("{k}={} ", sh_quote(v)))
        .collect();
    format!("env -i {vars}{}", rerun_command(rerun))
}

/// The rerun of a red unit test phase: the nextest reds again, over every target kind the phase
/// ran, under the phase's own config file (so its per-test limit), and each libtest red's
/// cargo-named target again, `--exact`.
pub fn unit_rerun_command(
    crates: &[String],
    targets: Targets,
    failed_nextest: &[String],
    cargo_reruns: &[String],
    failed_libtest: &[String],
) -> String {
    let sel = pkgs(crates);
    let sel = sel.trim();
    let mut parts = Vec::new();
    if !failed_nextest.is_empty() {
        let mut kinds = Vec::new();
        if targets.lib {
            kinds.push(tier::LIB_BINS);
        } else if targets.bin {
            kinds.push("--bins");
        }
        if targets.test {
            kinds.push("--test '*'");
        }
        let filter = kinds.join(" ");
        let any = failed_nextest
            .iter()
            .map(|t| format!("test(={t})"))
            .collect::<Vec<_>>()
            .join(" | ");
        parts.push(format!(
            "{AROUND} cargo {} -E '{any}'",
            tier::unit_words(NEXTEST_CONFIG, None, sel, &filter)
        ));
    }
    if !failed_libtest.is_empty() {
        let names = failed_libtest
            .iter()
            .map(|t| sh_quote(t))
            .collect::<Vec<_>>()
            .join(" ");
        let fallback = [unit_packages(crates)];
        let targets = if cargo_reruns.is_empty() {
            &fallback[..]
        } else {
            cargo_reruns
        };
        for rerun in targets {
            let rerun = match cargo_reruns.is_empty() {
                true => rerun.clone(),
                false => unified(rerun, crates),
            };
            parts.push(format!("{} -- --exact {names}", rerun_command(&rerun)));
        }
    }
    parts.join("; ")
}

/// A judge's rerun: for each nextest binary id, only that target and the tests red in it
/// (`<crate>` is the library, `<crate>::<name>` a `tests/` target, `<crate>::bin/<name>` a binary).
/// The exit is non-zero when any of them was.
pub fn judge_rerun_command(binaries: &[(&str, Vec<&str>)], crates: &[String]) -> String {
    let commands = binaries.iter().map(|(id, tests)| {
        let selection = match id.split_once("::") {
            None => format!("-p {id} --lib"),
            Some((package, target)) => match target.split_once('/') {
                Some((kind, name)) => format!("-p {package} --{kind} {name}"),
                None => format!("-p {package} --test {target}"),
            },
        };
        let any = tests
            .iter()
            .map(|t| format!("test(={t})"))
            .collect::<Vec<_>>()
            .join(" | ");
        let selection = unified(&selection, crates);
        let words = spira_config::unit_tier::unit_words(NEXTEST_CONFIG, None, &selection, "");
        format!("{AROUND} cargo {} -E '{any}'", words.trim_end())
    });
    let mut line = commands.collect::<Vec<_>>();
    if line.len() > 1 {
        let rest = line.split_off(1);
        line.push("_g_rc=$?".into());
        line.extend(rest.into_iter().map(|c| format!("{c} || _g_rc=$?")));
        line.push("exit $_g_rc".into());
    }
    line.join("; ")
}

/// What a judge's rerun on the base tree runs around its tests, so they launch the base's
/// programs and not the ones the gate built from the branch into the same `debug` directory.
pub struct BaseRerun {
    /// Copies the branch's programs aside.
    pub keep: String,
    /// The base's build of those programs, then the rerun.
    pub run: String,
    /// Puts the branch's programs back, so a branch rerun need not build them again, and drops
    /// any only the base built.
    pub restore: String,
}

/// Where the branch's programs wait out a base rerun.
const KEPT: &str = "target/debug/.judge-keep";

/// `rerun` on the base, whose workspace is `members`; None when the crates it selects launch no
/// program there ([`test_bins_of`]).
pub fn base_rerun(rerun: &str, members: &[Member]) -> Option<BaseRerun> {
    let mut words = rerun.split_whitespace();
    let mut selected = Vec::new();
    while words.any(|w| w == "-p") {
        selected.extend(words.next().map(str::to_string));
    }
    let mut packages = test_bins_of(&selected, members);
    if packages.is_empty() {
        return None;
    }
    let bins = bin_files(&packages, members).join(" ");
    with_unifier(&mut packages, members);
    let build = spira_config::unit_tier::bin_build_words(pkgs(&packages).trim());
    Some(BaseRerun {
        keep: format!(
            "rm -rf {KEPT} && mkdir -p {KEPT} && for b in {bins}; do if [ -e target/debug/$b ]; then cp -p target/debug/$b {KEPT}/ || exit 1; fi; done"
        ),
        run: format!(
            "cargo {build} || {{ _g_rc=$?; echo 'gate: the helper programs of the base tree did not build; no test ran'; exit $_g_rc; }}; {rerun}"
        ),
        restore: format!(
            "for b in {bins}; do if [ -e {KEPT}/$b ]; then mv -f {KEPT}/$b target/debug/$b || exit 1; else rm -f target/debug/$b; fi; done"
        ),
    })
}

/// `rerun` with the unifier the phase selected, so the rerun reuses what the phase built.
fn unified(rerun: &str, crates: &[String]) -> String {
    let u = tier::UNIFIER_PACKAGE;
    match crates.iter().any(|c| c == u) {
        true => format!("-p {u} {rerun}"),
        false => rerun.to_string(),
    }
}

/// The `-p` words of a unit composition's crates.
pub fn unit_packages(crates: &[String]) -> String {
    pkgs(crates).trim_start().to_string()
}

/// The environment of the unit test phase: the gate's own, minus the release's directories on
/// PATH and the release locator. A test that shells out to a bare tool name must not find the
/// running release's binary and, through it, the live stores. `SPIRA_RUN` stays: the build
/// wrapper's admission lease needs it. Jobs and test threads are stated, so a host cargo
/// config's cannot decide them.
pub fn test_phase_env(env: &[(String, String)], jobs: u64) -> Vec<(String, String)> {
    let release = env
        .iter()
        .find(|(k, _)| k == spira_config::RELEASE_ENV)
        .map(|(_, v)| v.trim_end_matches('/').to_string())
        .filter(|r| !r.is_empty());
    env.iter()
        .filter(|(k, _)| k != spira_config::RELEASE_ENV && k != TEST_THREADS_ENV && k != JOBS_ENV)
        .map(|(k, v)| {
            let v = match (&release, k.as_str()) {
                (Some(r), "PATH") => v
                    .split(':')
                    .filter(|seg| *seg != r && !seg.starts_with(&format!("{r}/")))
                    .collect::<Vec<_>>()
                    .join(":"),
                _ => v.clone(),
            };
            (k.clone(), v)
        })
        .chain([
            (
                TEST_THREADS_ENV.to_string(),
                spira_config::admission::RUN_TEST_THREADS.to_string(),
            ),
            (JOBS_ENV.to_string(), jobs.to_string()),
        ])
        .collect()
}

const TEST_THREADS_ENV: &str = "RUST_TEST_THREADS";
const JOBS_ENV: &str = "CARGO_BUILD_JOBS";

#[cfg(test)]
mod tests {
    #[test_id(tn3jr0d)]
    #[test]
    fn run_all_leaves_a_string_it_cannot_split_alone() {
        for c in [
            "true",
            "bash a/b.sh || bash a/c.sh",
            "bash a/b.sh; bash a/c.sh",
            "echo x && echo y",
        ] {
            assert_eq!(run_all(c), c);
        }
    }

    #[test_id(tg1dwy9)]
    #[test]
    fn run_all_writes_each_steps_start_and_the_chains_end_to_the_steps_file() {
        // Spawns real bash: only running the script shows what it writes.
        let tmp = testkit::TempDir::new("gate-run-all-steps");
        std::fs::create_dir_all(tmp.path().join("spira")).unwrap();
        for (n, rc) in [("alpha", 0), ("beta", 3), ("gamma", 0)] {
            std::fs::write(
                tmp.path().join(format!("spira/{n}.sh")),
                format!("exit {rc}\n"),
            )
            .unwrap();
        }
        let steps = tmp.path().join("steps");
        std::fs::write(&steps, "").unwrap();
        let script = run_all("bash spira/alpha.sh && bash spira/beta.sh && bash spira/gamma.sh");
        let run = |file: Option<&str>| {
            let mut c = std::process::Command::new(system_paths::BIN_BASH);
            c.args(["-c", &script])
                .current_dir(tmp.path())
                .env_clear()
                .env("PATH", system_paths::SYSTEM_PATH_MIN);
            if let Some(f) = file {
                c.env("SPIRA_GATE_STEPS", f);
            }
            c.output().unwrap()
        };
        assert_eq!(run_all("echo x && echo y"), "echo x && echo y");
        let out = run(steps.to_str());
        assert_eq!(out.status.code(), Some(3));
        let text = std::fs::read_to_string(&steps).unwrap();
        let rows: Vec<(&str, u64)> = text
            .lines()
            .map(|l| l.split_once('\t').unwrap())
            .map(|(n, e)| (n, e.parse().unwrap()))
            .collect();
        let names: Vec<&str> = rows.iter().map(|r| r.0).collect();
        assert_eq!(names, ["alpha", "beta", "gamma", crate::parse::STEPS_END]);
        assert!(rows.windows(2).all(|w| w[0].1 <= w[1].1), "{text}");
        for unset in [None, Some("")] {
            let out = run(unset);
            assert_eq!(out.status.code(), Some(3));
            assert!(
                out.stderr.is_empty(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    use super::*;

    fn m(name: &str, dir: &str, deps: &[&str]) -> Member {
        Member {
            name: name.into(),
            dir: dir.into(),
            deps: deps.iter().map(|s| s.to_string()).collect(),
            build_deps: deps.iter().map(|s| s.to_string()).collect(),
            targets: Targets::default(),
            test_bins: vec![],
            bins: vec![],
            test_wrapper: false,
            reads: vec![],
            drives: vec![],
        }
    }

    /// spira-config ← queue ← landing-pass; spira-config ← dwarf; gate alone; a nested
    /// member (cockpit/ops) under a directory that also holds bash.
    #[test_id(tdq9jqd)]
    #[test]
    fn the_input_hash_view_of_a_member_keeps_every_edge() {
        let v = |s: &str| vec![s.to_string()];
        let from = Member {
            name: "n".into(),
            dir: "d".into(),
            deps: v("dep"),
            build_deps: v("build"),
            test_bins: v("bin"),
            ..Default::default()
        };
        let got = spira_config::input_hash::Member::from(&from);
        assert_eq!((got.name, got.dir), ("n".to_string(), "d".to_string()));
        assert_eq!(
            (got.deps, got.build_deps, got.test_bins),
            (v("dep"), v("build"), v("bin"))
        );
    }

    fn reading(mut m: Member, reads: &[&str]) -> Member {
        m.reads = reads.iter().map(|s| s.to_string()).collect();
        m
    }

    fn ws() -> Vec<Member> {
        let registry = [
            "spira/conf.d",
            "spira/conf.toml.d",
            "spira/config-delta.toml",
            "spira/config-delta.d",
        ];
        vec![
            reading(m("spira-config", "spira-config", &[]), &registry),
            reading(m("queue", "queue", &["spira-config"]), &registry),
            reading(m("landing-pass", "landing-pass", &["queue"]), &registry),
            reading(m("dwarf", "dwarf", &["spira-config"]), &registry),
            reading(m("gate", "gate", &[]), &registry),
            m("ops", "cockpit/ops", &[]),
            reading(
                m("release", "release", &[]),
                &[registry.as_slice(), &["systemd"]].concat(),
            ),
        ]
    }

    fn ch(paths: &[&str]) -> Vec<Changed> {
        paths
            .iter()
            .map(|p| Changed {
                path: p.to_string(),
                exec: false,
            })
            .collect()
    }

    fn unit(mode: GateMode, paths: &[&str]) -> Composition {
        let w = ws();
        compose(mode, &Forces::default(), &ch(paths), Ok(&w))
    }

    fn crates(c: &Composition) -> Vec<String> {
        match c {
            Composition::Unit { crates, .. } => crates.clone(),
            other => panic!("not unit: {other:?}"),
        }
    }

    #[test_id(t6dr4e9)]
    #[test]
    fn a_dependent_of_a_dependent_is_in_the_test_selection() {
        assert_eq!(
            crates(&unit(GateMode::Unit, &["spira-config/src/lib.rs"])),
            v(&["dwarf", "landing-pass", "queue", "spira-config"])
        );
        assert_eq!(
            crates(&unit(GateMode::Fences, &["queue/src/lib.rs"])),
            v(&["landing-pass", "queue"])
        );
    }

    #[test_id(tfo5rl3)]
    #[test]
    fn a_selection_over_the_cap_narrows_to_direct_dependents_then_to_the_touched_crates() {
        let w = ws();
        let at = |cap: Option<usize>, mode| {
            crates(&compose(
                mode,
                &Forces {
                    unit_cap: cap,
                    ..Forces::default()
                },
                &ch(&["spira-config/src/lib.rs"]),
                Ok(&w),
            ))
        };
        for mode in [GateMode::Unit, GateMode::Fences] {
            assert_eq!(
                at(None, mode),
                v(&["dwarf", "landing-pass", "queue", "spira-config"])
            );
            assert_eq!(
                at(Some(4), mode),
                v(&["dwarf", "landing-pass", "queue", "spira-config"]),
                "at the cap is within it"
            );
            assert_eq!(at(Some(3), mode), v(&["dwarf", "queue", "spira-config"]));
            assert_eq!(
                at(Some(1), mode),
                v(&["spira-config"]),
                "the touched crate is always tested"
            );
        }
    }

    #[test_id(t252a29)]
    #[test]
    fn a_selection_the_cap_narrows_names_the_dependents_it_dropped() {
        let w = ws();
        let at = |cap| {
            compose(
                GateMode::Fences,
                &Forces {
                    unit_cap: cap,
                    ..Forces::default()
                },
                &ch(&["spira-config/src/lib.rs"]),
                Ok(&w),
            )
        };
        let Composition::Unit {
            crates, dropped, ..
        } = at(Some(1))
        else {
            panic!("not unit")
        };
        assert_eq!(crates, v(&["spira-config"]));
        assert_eq!(dropped, v(&["dwarf", "landing-pass", "queue"]));
        let Composition::Unit { dropped, .. } = at(None) else {
            panic!("not unit")
        };
        assert!(dropped.is_empty());
    }

    #[test_id(td2t29g)]
    #[test]
    fn a_reader_of_a_touched_file_survives_the_cap() {
        let w = ws();
        let f = Forces {
            unit_cap: Some(1),
            ..Forces::default()
        };
        let got = compose(
            GateMode::Unit,
            &f,
            &ch(&["spira-config/src/lib.rs", "systemd/a.service"]),
            Ok(&w),
        );
        assert_eq!(crates(&got), v(&["release", "spira-config"]));
    }

    fn sim_ws() -> Vec<Member> {
        let mut w = vec![
            m("task-declaration", "task-declaration", &[]),
            m("deciders", "deciders", &["task-declaration"]),
            m("tasks-watch", "tasks-watch", &["task-declaration"]),
            m(
                "spira-runtime",
                "spira-runtime",
                &["deciders", "tasks-watch", "task-declaration"],
            ),
            m("spira-sim", "spira/sim", &["spira-runtime"]),
            m("spira-config", "spira-config", &[]),
            m("queue", "queue", &["spira-config"]),
            m("plain", "plain", &[]),
        ];
        w[3].deps.push("plain".into());
        for i in 0..22 {
            w.push(m(&format!("d{i:02}"), &format!("d{i:02}"), &["deciders"]));
        }
        w
    }

    #[test_id(t3b8m1q)]
    #[test]
    fn a_change_to_a_declaring_crate_selects_the_simulation_whatever_the_cap() {
        let w = sim_ws();
        let at = |mode, path: &str, cap| {
            let c = compose(
                mode,
                &Forces {
                    unit_cap: Some(cap),
                    ..Forces::default()
                },
                &ch(&[path]),
                Ok(&w),
            );
            let Composition::Unit {
                crates, dropped, ..
            } = c
            else {
                panic!("not unit")
            };
            (crates, dropped)
        };
        for mode in [GateMode::Unit, GateMode::Fences] {
            for path in ["deciders/hold/src/lib.rs", "tasks-watch/src/lib.rs"] {
                let (crates, dropped) = at(mode, path, 20);
                assert!(
                    crates.contains(&"spira-sim".to_string()),
                    "{path}: {crates:?}"
                );
                assert!(
                    !dropped.contains(&"spira-sim".to_string()),
                    "{path}: {dropped:?}"
                );
                assert_eq!(
                    dropped.is_empty(),
                    path.starts_with("tasks-"),
                    "the cap still drops the rest: {dropped:?}"
                );
            }
            let (crates, dropped) = at(mode, "plain/src/lib.rs", 1);
            assert_eq!(
                crates,
                v(&["plain"]),
                "reaches the simulation, declares nothing"
            );
            assert!(dropped.contains(&"spira-sim".to_string()), "{dropped:?}");
            let (crates, dropped) = at(mode, "spira-config/src/lib.rs", 1);
            assert_eq!(crates, v(&["spira-config"]));
            assert_eq!(dropped, v(&["queue"]));
        }
    }

    #[test_id(tt26gpp)]
    #[test]
    fn a_change_to_a_declaring_crate_keeps_the_members_that_drive_it_whatever_the_cap() {
        let mut w = sim_ws();
        for (name, driven) in [
            ("d00", "deciders"),
            ("d01", "spira-config"),
            ("queue", "spira-config"),
        ] {
            w.iter_mut().find(|m| m.name == name).unwrap().drives = vec![driven.into()];
        }
        let at = |mode, path: &str, cap| {
            let c = compose(
                mode,
                &Forces {
                    unit_cap: Some(cap),
                    ..Forces::default()
                },
                &ch(&[path]),
                Ok(&w),
            );
            let Composition::Unit {
                crates, dropped, ..
            } = c
            else {
                panic!("not unit")
            };
            (crates, dropped)
        };
        for mode in [GateMode::Unit, GateMode::Fences] {
            let (crates, dropped) = at(mode, "deciders/hold/src/lib.rs", 1);
            assert!(crates.contains(&"d00".to_string()), "{crates:?}");
            assert!(!dropped.contains(&"d00".to_string()), "{dropped:?}");
            assert!(
                !crates.contains(&"d01".to_string()) && dropped.contains(&"d01".to_string()),
                "a dependent whose tests call another crate is dropped: {crates:?}"
            );
            let (crates, dropped) = at(mode, "spira-config/src/lib.rs", 1);
            assert_eq!(crates, v(&["spira-config"]), "declares no task");
            assert_eq!(dropped, v(&["queue"]));
            let (crates, dropped) = at(mode, "deciders/hold/src/lib.rs", 100);
            assert!(crates.contains(&"d01".to_string()) && dropped.is_empty());
        }
    }

    #[test_id(tojgied)]
    #[test]
    fn the_integration_sources_that_call_a_dependency_are_found_in_the_tree() {
        let t = testkit::TempDir::new("gate-drives");
        let write = |p: &str, c: &str| {
            let f = t.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        };
        write("a/tests/it/main.rs", "fn t() { tasks_batcher::run(); }\n");
        write("b/tests/t.rs", "fn t() { my_tasks_batcher::run(); }\n");
        write("c/src/lib.rs", "fn t() { tasks_batcher::run(); }\n");
        let mut ms: Vec<Member> = ["a", "b", "c"]
            .iter()
            .map(|n| m(n, n, &["tasks-batcher"]))
            .collect();
        for x in &mut ms {
            x.targets.test = true;
        }
        let got = scan_drives(&ms, t.path());
        assert_eq!(got.get("a"), Some(&v(&["tasks-batcher"])));
        assert_eq!(got.len(), 1, "{got:?}");
    }

    #[test_id(tgvvf0h)]
    #[test]
    fn a_change_to_a_declaring_crate_runs_the_read_check_whatever_the_cap() {
        let w = sim_ws();
        let phase = |mode, path: &str, cap| {
            let c = compose(
                mode,
                &Forces {
                    unit_cap: Some(cap),
                    ..Forces::default()
                },
                &ch(&[path]),
                Ok(&w),
            );
            let Composition::Unit {
                crates,
                targets,
                test_bins,
                read_check,
                ..
            } = c
            else {
                panic!("not unit")
            };
            let [build, test] = unit_commands_with(
                &crates,
                &test_bins,
                targets,
                read_check,
                4,
                &Default::default(),
            );
            (crates, build, test)
        };
        for mode in [GateMode::Unit, GateMode::Fences] {
            for path in ["deciders/hold/src/lib.rs", "tasks-watch/src/lib.rs"] {
                let (crates, build, test) = phase(mode, path, 1);
                assert!(!crates.contains(&"spira-runtime".to_string()), "{crates:?}");
                assert!(build.1.contains("-p spira-runtime"), "{path}: {}", build.1);
                let read = test
                    .1
                    .split("; ")
                    .find(|c| c.contains(READ_CHECK_ID))
                    .unwrap_or_else(|| panic!("{path}: {}", test.1));
                assert!(
                    read.contains(&format!("--test '*' -E 'test({READ_CHECK_ID})'")),
                    "{path}: {read}"
                );
                for p in build_selection(&build.1) {
                    assert!(read.contains(&format!("-p {p} ")), "{path}: {p}: {read}");
                }
            }
            let (_, build, test) = phase(mode, "plain/src/lib.rs", 1);
            assert!(!test.1.contains(READ_CHECK_ID), "{}", test.1);
            assert!(!build.1.contains("spira-runtime"), "{}", build.1);
            let (crates, _, test) = phase(mode, "deciders/hold/src/lib.rs", 200);
            assert!(crates.contains(&"spira-runtime".to_string()));
            assert!(!test.1.contains(READ_CHECK_ID), "{}", test.1);
        }
    }

    #[test_id(tejzggo)]
    #[test]
    fn the_read_check_compiles_nothing_for_it_selects_what_the_build_phase_built() {
        let crates: Vec<String> = ["deciders", tier::UNIFIER_PACKAGE]
            .into_iter()
            .map(String::from)
            .collect();
        let [build, test] = unit_commands_with(
            &crates,
            &[],
            Targets {
                lib: true,
                bin: false,
                test: true,
            },
            true,
            4,
            &Default::default(),
        );
        let read = test
            .1
            .split("; ")
            .find(|c| c.contains(READ_CHECK_ID))
            .unwrap();
        let built = build_selection(&build.1);
        for words in ["--features integration", "profile.dev.incremental=false"] {
            assert!(build.1.contains(words) && read.contains(words), "{words}");
        }
        assert!(built.contains(&"spira-runtime".to_string()), "{built:?}");
        for p in &built {
            assert!(read.contains(&format!("-p {p} ")), "{p}: {read}");
        }
        assert!(
            read.contains(&format!("-p {} ", tier::UNIFIER_PACKAGE)),
            "{read}"
        );
    }

    fn build_selection(build: &str) -> Vec<String> {
        let line = build.split(" && ").last().unwrap();
        line.split(" -p ")
            .skip(1)
            .map(|p| p.split_whitespace().next().unwrap().to_string())
            .collect()
    }

    #[test_id(tp2d7ss)]
    #[test]
    fn the_composition_table() {
        use Composition::*;
        let s = |w: &str| Suites { why: w.into() };
        let rows: &[(&[&str], Composition)] = &[
            (
                &["gate/src/engine.rs"],
                Unit {
                    read_check: false,
                    touched: vec!["gate".into()],
                    crates: vec!["gate".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["gate/src/engine.rs", "docs/x.md", "spira/test-gate.sh"],
                Unit {
                    read_check: false,
                    touched: vec!["gate".into()],
                    crates: vec!["gate".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["gate/DESIGN.md"],
                Unit {
                    read_check: false,
                    touched: vec!["gate".into()],
                    crates: vec!["gate".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["cockpit/ops/src/main.rs"],
                Unit {
                    read_check: false,
                    touched: vec!["ops".into()],
                    crates: vec!["ops".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["cockpit/ops/capture.sh"],
                Unit {
                    read_check: false,
                    touched: vec!["ops".into()],
                    crates: vec!["ops".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (&["gate/src/engine.rs", "spira/lib.sh"], s("script")),
            (&["cockpit/tmux-env.sh"], s("script")),
            (&["systemd/units.sh"], s("script")),
            (&["rule.sh"], s("script")),
            (&["tools/helper.py"], s("script")),
            (
                &["docs/a.md", "README.md", "INCIDENT-x.md", "notes.txt"],
                Fences,
            ),
            (
                &["spira/test-foo.sh", "spira/testlib/gate-fixture.sh"],
                Fences,
            ),
            (
                &["systemd/spira-gate.service", "spira/deps.toml"],
                Unit {
                    read_check: false,
                    touched: vec!["release".into()],
                    crates: vec!["release".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["systemd/dolt-tmp-prune.service"],
                Unit {
                    read_check: false,
                    touched: vec!["release".into()],
                    crates: vec!["release".into()],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["spira/conf.d/SPIRA_BATCH_MAXPAR"],
                Unit {
                    read_check: false,
                    touched: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    crates: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["spira/config-delta.d/sp-x.toml", "spira/config-delta.toml"],
                Unit {
                    read_check: false,
                    touched: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    crates: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (
                &["spira/conf.d/X", "gate/src/x.rs"],
                Unit {
                    read_check: false,
                    touched: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    crates: vec![
                        "dwarf".into(),
                        "gate".into(),
                        "landing-pass".into(),
                        "queue".into(),
                        "release".into(),
                        "spira-config".into(),
                    ],
                    targets: Targets::default(),
                    dropped: vec![],
                    test_bins: vec![],
                },
            ),
            (&[], Fences),
        ];
        for (paths, want) in rows {
            assert_eq!(&unit(GateMode::Unit, paths), want, "{paths:?}");
        }
    }

    #[test_id(tyridk6)]
    #[test]
    fn a_registry_edit_adds_the_readers_after_the_dependents_expansion_in_both_modes() {
        for mode in [GateMode::Unit, GateMode::Fences] {
            assert_eq!(
                crates(&unit(mode, &["spira/conf.d/X"])),
                v(&[
                    "dwarf",
                    "gate",
                    "landing-pass",
                    "queue",
                    "release",
                    "spira-config"
                ]),
                "{mode:?}"
            );
            assert_eq!(
                crates(&unit(mode, &["spira/conf.d/X", "cockpit/ops/src/x.rs"])),
                v(&[
                    "dwarf",
                    "gate",
                    "landing-pass",
                    "ops",
                    "queue",
                    "release",
                    "spira-config"
                ]),
                "{mode:?}"
            );
        }
        assert_eq!(
            crates(&unit(GateMode::Unit, &["spira/conf.d/X", "queue/src/x.rs"])),
            v(&[
                "dwarf",
                "gate",
                "landing-pass",
                "queue",
                "release",
                "spira-config"
            ])
        );
    }

    #[test_id(tps94xp)]
    #[test]
    fn a_registry_file_with_an_exec_bit_is_still_registry() {
        let w = ws();
        let c = Changed {
            path: "spira/conf.d/X".into(),
            exec: true,
        };
        assert_eq!(classify(&c, &w), Class::Registry);
        assert_eq!(
            classify(
                &Changed {
                    path: "spira/deps.toml".into(),
                    exec: false
                },
                &w
            ),
            Class::Config
        );
    }

    /// Crates `a` and `b` on disk: `b`'s test source reads `a/src/x.rs`; no crate names a table.
    fn fixture_tree() -> (testkit::TempDir, &'static str) {
        let t = testkit::TempDir::new("gate-readers");
        for (rel, text) in [
            ("a/src/x.rs", ""),
            ("a/src/lib.rs", ""),
            ("b/src/lib.rs", ""),
            (
                "b/tests/t.rs",
                "fn f() { let _ = include_str!(\"../../a/src/x.rs\"); }\n",
            ),
        ] {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let json = r#"{"workspace_root":"/t","workspace_members":["a","b"],"packages":[
            {"id":"a","name":"a","manifest_path":"/t/a/Cargo.toml","dependencies":[]},
            {"id":"b","name":"b","manifest_path":"/t/b/Cargo.toml","dependencies":[]}]}"#;
        (t, json)
    }

    #[test_id(t4dk699)]
    #[test]
    fn a_change_to_a_file_another_crates_test_reads_selects_that_crate() {
        let (t, json) = fixture_tree();
        let raw = b":100644 100644 aaa bbb M\0a/src/x.rs\0";
        for transitive in [false, true] {
            assert_eq!(
                select_crates(raw, json, t.path(), transitive).unwrap(),
                v(&["a", "b"])
            );
        }
        let other = b":100644 100644 aaa bbb M\0a/src/lib.rs\0";
        assert_eq!(
            select_crates(other, json, t.path(), false).unwrap(),
            v(&["a"])
        );
    }

    #[test_id(tzesud9)]
    #[test]
    fn the_composition_selects_the_crate_whose_sources_read_a_path_outside_every_crate() {
        let (t, json) = fixture_tree();
        std::fs::write(
            t.path().join("b/tests/t.rs"),
            "fn f() { let _ = include_str!(\"../../data/y.toml\"); }\n",
        )
        .unwrap();
        let members = with_reads(parse_metadata(json).unwrap(), t.path());
        let got = compose(
            GateMode::Unit,
            &Forces::default(),
            &ch(&["data/y.toml"]),
            Ok(&members),
        );
        assert_eq!(crates(&got), v(&["b"]));
    }

    #[test_id(tebepqt)]
    #[test]
    fn a_scenario_file_of_the_simulation_selects_the_crate_that_holds_it() {
        let json = r#"{"workspace_root":"/t","workspace_members":["a","b","c"],"packages":[
            {"id":"a","name":"sim","manifest_path":"/t/sim/Cargo.toml","dependencies":[]},
            {"id":"b","name":"spira-sim","manifest_path":"/t/spira/sim/Cargo.toml","dependencies":[{"name":"sim","path":"/t/sim"}]},
            {"id":"c","name":"spira","manifest_path":"/t/spira/Cargo.toml","dependencies":[]}]}"#;
        for path in [
            "spira/sim/scenarios/happy-path.toml",
            "spira/sim/scenarios/checks/x.toml",
        ] {
            let raw = format!(":100644 100644 aaa bbb M\0{path}\0");
            for transitive in [false, true] {
                assert_eq!(
                    select_crates(
                        raw.as_bytes(),
                        json,
                        std::path::Path::new("no-such-tree"),
                        transitive
                    )
                    .unwrap(),
                    v(&["spira-sim"]),
                    "{path}"
                );
            }
        }
    }

    #[test_id(t87z1ns)]
    #[test]
    fn a_workspace_input_touches_every_member() {
        for p in [
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain.toml",
            "Makefile",
            ".cargo/config.toml",
        ] {
            let c = unit(GateMode::Unit, &[p]);
            assert_eq!(
                crates(&c),
                [
                    "dwarf",
                    "gate",
                    "landing-pass",
                    "ops",
                    "queue",
                    "release",
                    "spira-config"
                ],
                "{p}"
            );
        }
    }

    #[test_id(t915bw1)]
    #[test]
    fn an_executable_without_an_extension_is_a_script() {
        let w = ws();
        let c = compose(
            GateMode::Unit,
            &Forces::default(),
            &[Changed {
                path: "spira/hooks/pre-commit".into(),
                exec: true,
            }],
            Ok(&w),
        );
        assert_eq!(
            c,
            Composition::Suites {
                why: "script".into()
            }
        );
        let c = compose(
            GateMode::Unit,
            &Forces::default(),
            &[Changed {
                path: "spira/hooks/pre-commit".into(),
                exec: false,
            }],
            Ok(&w),
        );
        assert_eq!(c, Composition::Fences);
    }

    #[test_id(tc6sgyw)]
    #[test]
    fn suites_mode_is_todays_gate_whatever_is_touched() {
        for paths in [
            &["gate/src/x.rs"][..],
            &["docs/a.md"],
            &["spira/lib.sh"],
            &[],
        ] {
            assert_eq!(
                unit(GateMode::Suites, paths),
                Composition::Suites { why: "mode".into() }
            );
        }
        let w = ws();
        assert_eq!(
            compose(
                GateMode::Suites,
                &Forces::default(),
                &ch(&["x"]),
                Err("boom")
            ),
            Composition::Suites { why: "mode".into() },
            "suites mode never needs the graph"
        );
        let _ = w;
    }

    #[test_id(t75jlpy)]
    #[test]
    fn fences_mode_composes_unit_tests_for_touched_crates_and_fences_for_the_rest() {
        let w = ws();
        // A touched crate runs its (and its dependents') unit tests; a script or workspace input
        // adds no crate of its own, so alone it stays fences-only (the round tests it).
        assert!(matches!(
            compose(
                GateMode::Fences,
                &Forces::default(),
                &ch(&["gate/src/x.rs"]),
                Ok(&w)
            ),
            Composition::Unit { .. }
        ));
        // A unit file is read by its reader crates: their tests run, as in unit mode.
        assert!(matches!(
            compose(
                GateMode::Fences,
                &Forces::default(),
                &ch(&["systemd/a.service"]),
                Ok(&w)
            ),
            Composition::Unit { .. }
        ));
        for paths in [
            &["Cargo.lock"][..],
            &["spira/lib.sh"],
            &["Cargo.lock", "spira/lib.sh"],
            &["docs/a.md"],
            &[],
        ] {
            assert_eq!(
                compose(GateMode::Fences, &Forces::default(), &ch(paths), Ok(&w)),
                Composition::Fences,
                "{paths:?}"
            );
        }
        let alone = compose(
            GateMode::Fences,
            &Forces::default(),
            &ch(&["gate/src/x.rs"]),
            Ok(&w),
        );
        for paths in [
            &["spira/lib.sh", "gate/src/x.rs"][..],
            &["Cargo.lock", "gate/src/x.rs"],
        ] {
            let got = compose(GateMode::Fences, &Forces::default(), &ch(paths), Ok(&w));
            assert!(matches!(got, Composition::Unit { .. }), "{paths:?}");
            assert_eq!(crates(&got), crates(&alone), "{paths:?}");
        }
        assert_eq!(
            compose(
                GateMode::Fences,
                &Forces::default(),
                &ch(&["gate/src/x.rs"]),
                Err("no cargo")
            ),
            Composition::Fences
        );
        assert!(fences_only(GateMode::Fences, &Forces::default()));
        let all = Forces {
            gate_all: true,
            ..Forces::default()
        };
        assert!(!fences_only(GateMode::Fences, &all));
        assert_eq!(
            compose(GateMode::Fences, &all, &ch(&["gate/src/x.rs"]), Ok(&w)).label(),
            "suites(gate-all)"
        );
        assert!(
            !fences_only(GateMode::Unit, &Forces::default())
                && !fences_only(GateMode::Suites, &Forces::default())
        );
    }

    #[test_id(t66955k)]
    #[test]
    fn fences_mode_diff_with_lockfile_script_and_crate_files_runs_the_crate_and_its_dependents() {
        let w = ws();
        let got = compose(
            GateMode::Fences,
            &Forces::default(),
            &ch(&[
                "Cargo.lock",
                "spira/testlib.sh",
                "queue/Cargo.toml",
                "queue/src/x.rs",
                "queue/tests/y.rs",
            ]),
            Ok(&w),
        );
        let Composition::Unit { touched, .. } = &got else {
            panic!("not unit: {got:?}")
        };
        assert_eq!(touched, &vec!["queue".to_string()]);
        assert_eq!(
            crates(&got),
            vec!["landing-pass".to_string(), "queue".to_string()]
        );
    }

    #[test_id(tnrvxm3)]
    #[test]
    fn without_suites_drops_the_suites_step_and_keeps_every_fence() {
        let mut steps =
            std::fs::read_to_string(testkit::manifest_dir().join("../gate.steps")).unwrap();
        steps.push_str("\nstep { \"$SPIRA_TESTENV_BIN\" --suites x; }\n");
        let d = crate::def::parse(&steps).unwrap();
        let got = without_suites(&d.command());
        assert_eq!(got, d.fences_only().command());
        assert!(got.contains(BUILD_FENCE_STEP), "{got}");
        assert!(
            !got.contains("SPIRA_SELECT_BIN") && !got.contains("SPIRA_TESTENV_BIN"),
            "{got}"
        );
        assert_eq!(
            chain_steps(&got).unwrap().len(),
            chain_steps(&d.command()).unwrap().len() - 1,
            "exactly one step dropped"
        );
        // A string it cannot split is left alone; one that is only suites runs `true`.
        assert_eq!(
            without_suites("bash spira/fence.sh && run-suites"),
            "bash spira/fence.sh && run-suites"
        );
        assert_eq!(
            without_suites("{ \"$SPIRA_SELECT_BIN\" gate; } && { \"$SPIRA_TESTENV_BIN\" x; }"),
            "true"
        );
    }

    #[test_id(tmmvuo2)]
    #[test]
    fn each_of_the_gates_own_subcommands_reports_under_its_own_name() {
        let d = crate::def::parse(
            &std::fs::read_to_string(testkit::manifest_dir().join("../gate.steps")).unwrap(),
        )
        .unwrap();
        let ran = run_all(&without_suites(&d.command()));
        for own in crate::fence::OWN_FENCES {
            assert!(
                ran.contains(&format!("echo \"gate-step ok rc=0 :: {own}\"")),
                "{own}: {ran}"
            );
        }
    }

    #[test_id(ti6n86k)]
    #[test]
    fn gate_all_and_a_missing_graph_fall_back_to_suites() {
        let w = ws();
        let rs = ch(&["gate/src/x.rs"]);
        let f = Forces {
            gate_all: true,
            ..Forces::default()
        };
        assert_eq!(
            compose(GateMode::Unit, &f, &rs, Ok(&w)).label(),
            "suites(gate-all)"
        );
        assert_eq!(
            compose(GateMode::Unit, &Forces::default(), &rs, Err("no cargo")).label(),
            "suites(no-metadata)"
        );
    }

    #[test_id(tr2ljau)]
    #[test]
    fn labels_and_suites_off() {
        assert_eq!(Composition::Fences.label(), "fences");
        assert!(Composition::Fences.suites_off());
        let u = Composition::Unit {
            read_check: false,
            touched: vec![],
            crates: vec![],
            targets: Targets::default(),
            dropped: vec![],
            test_bins: vec![],
        };
        assert_eq!(u.label(), "unit");
        assert!(u.suites_off());
        assert!(!Composition::Suites { why: "mode".into() }.suites_off());
    }

    #[test_id(t6utd3p)]
    #[test]
    fn test_phase_env_drops_the_release_from_path_and_the_locator() {
        let e = |k: &str, v: &str| (k.to_string(), v.to_string());
        let env = vec![
            e(
                "PATH",
                "r/rel/bin:r/rel/spira:usr/bin:bin:h/.cargo/bin:r/release-x/bin",
            ),
            e(spira_config::RELEASE_ENV, "r/rel/"),
            e("SPIRA_RUN", "run"),
            e("HOME", "h"),
        ];
        let (threads, jobs) = (e("RUST_TEST_THREADS", "4"), e("CARGO_BUILD_JOBS", "12"));
        let got = test_phase_env(&env, 12);
        assert_eq!(
            got,
            vec![
                e("PATH", "usr/bin:bin:h/.cargo/bin:r/release-x/bin"),
                e("SPIRA_RUN", "run"),
                e("HOME", "h"),
                threads.clone(),
                jobs.clone(),
            ]
        );
        assert_eq!(
            test_phase_env(&[e("PATH", "a:b")], 12),
            vec![e("PATH", "a:b"), threads, jobs]
        );
    }

    #[test_id(tsg0yc1)]
    #[test]
    fn test_phase_env_states_jobs_and_threads_over_whatever_the_environment_carried() {
        let e = |k: &str, v: &str| (k.to_string(), v.to_string());
        let got = test_phase_env(
            &[
                e("RUST_TEST_THREADS", "99"),
                e("CARGO_BUILD_JOBS", "99"),
                e("HOME", "h"),
            ],
            7,
        );
        assert_eq!(
            got.iter()
                .filter(|(k, _)| k == "RUST_TEST_THREADS")
                .collect::<Vec<_>>(),
            [&e("RUST_TEST_THREADS", "4")]
        );
        assert_eq!(
            got.iter()
                .filter(|(k, _)| k == "CARGO_BUILD_JOBS")
                .collect::<Vec<_>>(),
            [&e("CARGO_BUILD_JOBS", "7")]
        );
    }

    #[test_id(tqqjtxd)]
    #[test]
    fn gate_test_run_sees_no_lifecycle_locators() {
        // Canary: only meaningful inside a gate trial (it sets SPIRA_GATE_BRANCH).
        if std::env::var_os("SPIRA_GATE_BRANCH").is_none() {
            return;
        }
        for k in ["SPIRA_LC_PASSWORD_FILE", "SPIRA_LC_SOCKET"] {
            assert!(
                std::env::var_os(k).is_none(),
                "{k} is visible inside a gate test run"
            );
        }
    }

    #[test_id(t4k31pg)]
    #[test]
    fn diff_raw_is_parsed_with_the_exec_bit_from_either_side() {
        let z = b":100644 100644 aaa bbb M\0gate/src/x.rs\0:000000 100755 000 ccc A\0spira/hooks/new\0:100755 000000 ddd 000 D\0old.sh\0";
        assert_eq!(
            parse_diff_raw(z),
            vec![
                Changed {
                    path: "gate/src/x.rs".into(),
                    exec: false
                },
                Changed {
                    path: "spira/hooks/new".into(),
                    exec: true
                },
                Changed {
                    path: "old.sh".into(),
                    exec: true
                },
            ]
        );
        assert!(parse_diff_raw(b"").is_empty());
    }

    #[test_id(t2kkaye)]
    #[test]
    fn a_gate_runs_at_the_hosts_full_width_whatever_the_pool() {
        assert_eq!(jobs(32), 32);
        assert_eq!(jobs(3), 3);
        assert_eq!(jobs(0), 1);
    }

    const ALL: Targets = Targets {
        lib: true,
        bin: true,
        test: true,
    };

    #[test_id(tb8oi83)]
    #[test]
    fn the_unit_build_and_test_name_only_the_changed_crates() {
        let [b, t] = unit_commands(&["spira-runtime".into()], ALL, 4, &Default::default());
        assert!(
            !b.1.contains("--workspace") && !b.1.contains("&&"),
            "{}",
            b.1
        );
        assert!(
            b.1.ends_with(
                " --features integration --config profile.dev.incremental=false -p spira-runtime"
            ),
            "{}",
            b.1
        );
        assert!(
            !t.1.contains("--workspace") && !t.1.contains("spira-config"),
            "{}",
            t.1
        );
        let [b, _] = unit_commands(&["spira-sim".into()], ALL, 4, &Default::default());
        assert!(
            b.1.ends_with(
                " --features integration --config profile.dev.incremental=false -p spira-sim"
            ),
            "{}",
            b.1
        );
    }

    #[test_id(tr9tlh8)]
    #[test]
    fn the_build_compiles_the_test_harnesses_once_and_the_test_phase_reuses_them() {
        let [b, _] = unit_commands(
            &["gate".into(), "queue".into()],
            ALL,
            4,
            &Default::default(),
        );
        assert!(!b.1.contains("--all-targets"), "{}", b.1);
        let build = b.1.strip_prefix("CARGO_BUILD_JOBS=4 ").unwrap();
        let sel = ["gate".to_string(), "queue".to_string()];
        let [unit, integ] = two(&unit_test_commands(&sel, ALL, &Default::default()));
        for tests in [&unit, &integ] {
            assert!(tests.contains(" --features integration --config profile.dev.incremental=false -p gate -p queue"), "{tests}");
        }
        assert_eq!(
            build,
            format!(
                "cargo {}",
                spira_config::unit_tier::build_words(None, "-p gate -p queue").replacen(
                    "--no-run",
                    "--no-run --timings",
                    1
                )
            )
        );
        let sel = ["batcher-cut".to_string()];
        let [b, _] = unit_commands_with(
            &sel,
            &["gate".to_string()],
            ALL,
            false,
            4,
            &Default::default(),
        );
        let (bins, tests) = b.1.split_once(" && ").unwrap();
        assert_eq!(
            bins,
            format!(
                "CARGO_BUILD_JOBS=4 cargo {}",
                spira_config::unit_tier::bin_build_words("-p batcher-cut -p gate").replacen(
                    "build",
                    "build --timings",
                    1
                )
            )
        );
        assert_eq!(
            tests,
            format!(
                "CARGO_BUILD_JOBS=4 cargo {}",
                spira_config::unit_tier::build_words(None, "-p batcher-cut").replacen(
                    "--no-run",
                    "--no-run --timings",
                    1
                )
            )
        );
    }

    #[test_id(t3q0two)]
    #[test]
    fn a_unit_selection_takes_the_unifier_after_the_cap_and_names_no_test_kind_for_it() {
        let u = tier::UNIFIER_PACKAGE;
        let mut members = vec![m("a", "a", &[]), m("b", "b", &["a"]), m(u, "unify", &[])];
        members[2].targets = ALL;
        let touched = BTreeSet::from(["a".to_string()]);
        let comp = unit_of(touched, BTreeSet::new(), &members, Some(1));
        let Composition::Unit {
            crates,
            targets,
            dropped,
            ..
        } = comp
        else {
            panic!("{comp:?}");
        };
        assert_eq!(crates, ["a", u]);
        assert_eq!(dropped, ["b"]);
        assert_eq!(targets, Targets::default());
        assert_eq!(
            unit_of(BTreeSet::new(), BTreeSet::new(), &members, None),
            Composition::Fences
        );
    }

    #[test_id(tzmx937)]
    #[test]
    fn a_rerun_selects_the_unifier_its_phase_selected() {
        let u = tier::UNIFIER_PACKAGE;
        let crates = ["gate".to_string(), u.to_string()];
        let judge = judge_rerun_command(&[("gate", vec!["t::x"])], &crates);
        assert!(judge.contains(&format!("-p {u} -p gate --lib")), "{judge}");
        let again = unit_rerun_command(
            &crates,
            ALL,
            &[],
            &["-p gate --lib".into()],
            &["t::x".into()],
        );
        assert!(again.contains(&format!("-p {u} -p gate --lib")), "{again}");
        let plain = judge_rerun_command(&[("gate", vec!["t::x"])], &crates[..1]);
        assert!(!plain.contains(u), "{plain}");
    }

    #[test_id(tppu5kh)]
    #[test]
    fn the_bins_command_names_the_crates_and_the_test_bins_and_no_test_bins_is_one_build() {
        let crates = ["a".to_string(), "b".to_string()];
        let argvs = unit_build_argvs(&crates, &["b".to_string(), "c".to_string()], &[]);
        assert_eq!(argvs.len(), 2);
        let bins = argvs[0].join(" ");
        assert!(bins.starts_with("cargo build --timings "), "{bins}");
        assert!(bins.ends_with("-p a -p b -p c --bins"), "{bins}");
        assert_eq!(argvs[1], unit_build_words(&crates));
        assert_eq!(
            unit_build_argvs(&crates, &[], &[]),
            vec![unit_build_words(&crates)]
        );
    }

    #[test_id(temqucl)]
    #[test]
    fn the_tool_packages_join_the_bins_selection_and_leave_the_test_build_alone() {
        let crates = ["a".to_string(), "b".to_string()];
        let tools = ["b".to_string(), "t".to_string()];
        let argvs = unit_build_argvs(&crates, &[], &tools);
        assert_eq!(argvs.len(), 2, "{argvs:?}");
        let bins = argvs[0].join(" ");
        assert!(bins.ends_with("-p a -p b -p t --bins"), "{bins}");
        assert_eq!(argvs[1], unit_build_words(&crates));
        let both =
            unit_build_argvs(&crates, &["c".to_string(), "t".to_string()], &tools)[0].join(" ");
        assert!(both.ends_with("-p a -p b -p c -p t --bins"), "{both}");
    }

    fn two(v: &[String]) -> [String; 2] {
        v.to_vec()
            .try_into()
            .unwrap_or_else(|v: Vec<String>| panic!("{v:?}"))
    }

    #[test_id(tfospwf)]
    #[test]
    fn the_gate_runs_the_rounds_tier_commands_differing_only_in_the_package_selection() {
        use spira_config::unit_tier as t;
        let sel = ["gate".to_string(), "queue".to_string()];
        let [unit, integ] = two(&unit_test_commands(&sel, ALL, &Default::default()));
        let w = |c: &str| c.replace("-p gate -p queue", "--workspace");
        assert_eq!(
            w(&unit),
            format!(
                "{AROUND} cargo {}",
                t::unit_words(NEXTEST_CONFIG, None, "--workspace", t::LIB_BINS)
            )
        );
        assert_eq!(
            w(&integ),
            format!(
                "{AROUND} cargo {}",
                t::integration_words(NEXTEST_CONFIG, None, "--workspace")
            )
        );
    }

    #[test_id(tdtqizl)]
    #[test]
    fn the_integration_command_runs_under_nextest_and_a_denied_test_is_no_skip() {
        let deny = tier::DenyList::parse("disabled\ttest:t0aaaaa\tsp-x\t-\n").unwrap();
        let cmds = unit_test_commands(&["gate".to_string()], ALL, &deny);
        let integ = cmds.iter().find(|c| c.contains("--test '*'")).unwrap();
        assert!(
            integ.contains("nextest run --config-file target/gate-unit-nextest.toml"),
            "{integ}"
        );
        assert!(!integ.contains("--skip"), "{integ}");
    }

    #[test_id(ttxugzt)]
    #[test]
    fn no_unit_command_names_a_thread_count_or_a_job_width_on_the_tests() {
        for (_, c) in unit_commands(
            &["gate".into(), "queue".into()],
            ALL,
            4,
            &Default::default(),
        ) {
            assert!(!c.contains("--test-threads"), "{c}");
        }
        let [_, t] = unit_commands(&["gate".into()], ALL, 4, &Default::default());
        assert!(!t.1.contains(" -j ") && !t.1.contains("-j4"), "{}", t.1);
    }

    #[test_id(tiy42j5)]
    #[test]
    fn every_nextest_run_goes_through_one_sandbox_each() {
        let [_, t] = unit_commands(&["gate".into()], ALL, 4, &Default::default());
        let cmds: Vec<&str> = t.1.split("; ").collect();
        let run = |needle: &str| {
            *cmds
                .iter()
                .find(|c| c.contains(needle) && !c.contains(SUBSTEP_MARK))
                .unwrap()
        };
        assert!(
            run("nextest run").contains("tools/test-sandbox/runner --around cargo nextest run"),
            "{}",
            t.1
        );
        assert!(
            run("--test '*'").contains("tools/test-sandbox/runner --around cargo nextest run"),
            "{}",
            t.1
        );
    }

    #[test_id(tq1fjip)]
    #[test]
    fn the_integration_command_and_every_rerun_enter_the_test_sandbox_once() {
        let cmds = unit_test_commands(&["gate".into()], ALL, &Default::default());
        let integ = cmds.iter().find(|c| c.contains("--test '*'")).unwrap();
        assert!(
            integ.starts_with("tools/test-sandbox/runner --around cargo"),
            "{integ}"
        );
        let sel = ["gate".to_string()];
        let rerun = unit_rerun_command(&sel, ALL, &[], &["-p gate --lib".into()], &["t::x".into()]);
        assert!(
            rerun.starts_with("tools/test-sandbox/runner --around cargo"),
            "{rerun}"
        );
    }

    #[test_id(t9yar3b)]
    #[test]
    fn a_tier_no_selected_crate_has_a_target_for_is_not_run() {
        let sel = ["spira-claim".to_string()];
        let bins = Targets {
            lib: false,
            bin: true,
            test: false,
        };
        let cmds = unit_test_commands(&sel, bins, &Default::default());
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert!(
            cmds[0].ends_with(" -p spira-claim --bins") && !cmds[0].contains("--lib"),
            "{cmds:?}"
        );
        assert!(unit_test_commands(&sel, Targets::default(), &Default::default()).is_empty());
        let lib = Targets {
            lib: true,
            bin: false,
            test: false,
        };
        let cmds = unit_test_commands(&sel, lib, &Default::default());
        assert!(
            cmds.len() == 1 && cmds[0].ends_with(" --lib --bins"),
            "{cmds:?}"
        );
        let both = Targets { test: true, ..lib };
        let cmds = unit_test_commands(&sel, both, &Default::default());
        assert!(
            cmds[0].ends_with(" --lib --bins")
                && cmds[1].ends_with(" --test '*'")
                && cmds.len() == 2,
            "{cmds:?}"
        );
    }

    #[test_id(tljh2z4)]
    #[test]
    fn the_target_kinds_of_a_selection_come_from_cargo_metadata() {
        let meta = |name: &str, kinds: &[&str]| {
            let targets: Vec<String> = kinds
                .iter()
                .map(|k| format!(r#"{{"kind":["{k}"]}}"#))
                .collect();
            format!(
                r#"{{"id":"{name} 0.1.0 (path+file:///w/{name})","name":"{name}","manifest_path":"/w/{name}/Cargo.toml","dependencies":[],"targets":[{}]}}"#,
                targets.join(",")
            )
        };
        let json = format!(
            r#"{{"workspace_root":"/w","workspace_members":["a 0.1.0 (path+file:///w/a)","b 0.1.0 (path+file:///w/b)"],"packages":[{},{}]}}"#,
            meta("a", &["bin"]),
            meta("b", &["lib", "test"])
        );
        let members = parse_metadata(&json).unwrap();
        let a = Targets {
            lib: false,
            bin: true,
            test: false,
        };
        assert_eq!(members[0].targets, a);
        assert_eq!(
            targets_of(&["a".into(), "b".into()], &members),
            Targets {
                lib: true,
                bin: true,
                test: true
            }
        );
        assert_eq!(targets_of(&["a".into()], &members), a);
    }

    #[test_id(tri8yj3)]
    #[test]
    fn the_test_phase_exits_with_the_first_red_whichever_tier_it_is() {
        let tmp = testkit::TempDir::new("gate-test-phase");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(bin.join("cargo"), "#!/bin/bash\n[ \"$1\" = nextest ] && [ \"$2\" = --version ] && exit 0\ncase \"$*\" in *\"$RED\"*) exit \"$CODE\";; esac\nexit 0\n");
        let [_, t] = unit_commands(&["gate".into()], ALL, 4, &Default::default());
        let script = t.1.replace(&format!("{AROUND} "), "");
        let run = |red: &str, code: &str| {
            let out = std::process::Command::new(system_paths::BIN_BASH)
                .args(["-c", &script])
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("RED", red)
                .env("CODE", code)
                .output()
                .unwrap();
            out.status.code()
        };
        assert_eq!(run("no-such-word", "9"), Some(0), "all green");
        assert_eq!(run("--lib", "100"), Some(100), "a red unit tier");
        assert_eq!(run("--test", "101"), Some(101), "a red integration tier");
    }

    #[test_id(t0sawtx)]
    #[test]
    fn a_missing_nextest_is_could_not_judge_not_a_red_branch() {
        let [_, t] = unit_commands(&["gate".into()], ALL, 4, &Default::default());
        assert!(
            t.1.starts_with(&format!(
                "{AROUND} cargo nextest --version >/dev/null 2>&1 || {{"
            )),
            "{}",
            t.1
        );
        let ws = testkit::manifest_dir().parent().unwrap().to_path_buf();
        let out = std::process::Command::new(system_paths::BIN_BASH)
            .args(["-c", &t.1])
            .current_dir(&ws)
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .env("HOME", &ws)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(75),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout)
            .contains("the test sandbox could not start cargo nextest"));
    }

    #[test_id(t302cuj)]
    #[test]
    fn a_step_that_exits_75_after_a_red_step_makes_the_chain_exit_75() {
        let tmp = testkit::TempDir::new("gate-run-all-75");
        std::fs::create_dir_all(tmp.path().join("spira")).unwrap();
        for (n, rc) in [("red", 1), ("fault", 75), ("green", 0)] {
            std::fs::write(
                tmp.path().join(format!("spira/{n}.sh")),
                format!("exit {rc}\n"),
            )
            .unwrap();
        }
        let script = run_all("bash spira/red.sh && bash spira/fault.sh && bash spira/green.sh");
        let out = std::process::Command::new(system_paths::BIN_BASH)
            .args(["-c", &script])
            .current_dir(tmp.path())
            .env_clear()
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(75),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// Workspace metadata for `(name, [bin targets], [test-bins], [path deps])`.
    #[allow(clippy::type_complexity)]
    fn meta_with_test_bins(members: &[(&str, &[&str], &[&str], &[&str])]) -> String {
        let pkgs: Vec<String> = members
            .iter()
            .map(|(n, bins, tb, deps)| {
                let t: Vec<String> = std::iter::once(r#"{"kind":["lib"],"name":"x"}"#.to_string())
                    .chain(bins.iter().map(|b| format!(r#"{{"kind":["bin"],"name":"{b}"}}"#)))
                    .collect();
                let d: Vec<String> = deps.iter().map(|x| format!(r#"{{"name":"{x}","path":"/w/{x}"}}"#)).collect();
                let tb: Vec<String> = tb.iter().map(|x| format!("\"{x}\"")).collect();
                let md = if tb.is_empty() { "null".to_string() } else { format!(r#"{{"spira":{{"test-bins":[{}]}}}}"#, tb.join(",")) };
                format!(r#"{{"id":"{n} (path+file:///w/{n})","name":"{n}","manifest_path":"/w/{n}/Cargo.toml","dependencies":[{}],"targets":[{}],"metadata":{md}}}"#, d.join(","), t.join(","))
            })
            .collect();
        let ids: Vec<String> = members
            .iter()
            .map(|(n, ..)| format!(r#""{n} (path+file:///w/{n})""#))
            .collect();
        format!(
            r#"{{"workspace_root":"/w","workspace_members":[{}],"packages":[{}]}}"#,
            ids.join(","),
            pkgs.join(",")
        )
    }

    fn declared_ws() -> Vec<Member> {
        parse_metadata(&meta_with_test_bins(&[
            ("spira-config", &[], &[], &[]),
            ("testenv", &["testenv"], &[], &["spira-config"]),
            ("spira-lc", &["spira-lc"], &[], &[]),
            (
                "watchtower",
                &["watchtower"],
                &["spira-lc", "spira-config", "testenv"],
                &["spira-config"],
            ),
            ("other", &[], &[], &["spira-config"]),
            ("other2", &[], &[], &["spira-config"]),
        ]))
        .unwrap()
    }

    fn touched(paths: &[&str]) -> Vec<Changed> {
        paths
            .iter()
            .map(|p| Changed {
                path: p.to_string(),
                exec: false,
            })
            .collect()
    }

    #[test_id(t7xl0o4)]
    #[test]
    fn a_touched_only_selection_builds_the_binaries_its_crates_declare_and_tests_only_the_selection(
    ) {
        let ws = declared_ws();
        let forces = Forces {
            gate_all: false,
            unit_cap: Some(2),
        };
        let got = compose(
            GateMode::Unit,
            &forces,
            &touched(&["watchtower/src/lib.rs", "spira-config/src/lib.rs"]),
            Ok(&ws),
        );
        let Composition::Unit {
            crates,
            test_bins,
            targets,
            ..
        } = &got
        else {
            panic!("not unit: {got:?}")
        };
        assert_eq!(crates, &["spira-config", "watchtower"]);
        assert_eq!(test_bins, &["spira-config", "spira-lc", "testenv"]);
        let [b, t] = unit_commands_with(crates, test_bins, *targets, false, 4, &Default::default());
        let (bins, tests) = b.1.split_once(" && ").unwrap();
        assert!(bins.starts_with("CARGO_BUILD_JOBS=4 cargo build --timings --features integration --config profile.dev.incremental=false "), "{}", b.1);
        for p in [
            "-p testenv",
            "-p spira-lc",
            "-p spira-config",
            "-p watchtower",
        ] {
            assert_eq!(bins.matches(p).count(), 1, "{}", b.1);
        }
        assert!(bins.ends_with(" --bins"), "{}", b.1);
        assert!(
            tests.starts_with("CARGO_BUILD_JOBS=4 cargo test --no-run"),
            "{}",
            b.1
        );
        assert!(
            !t.1.contains("testenv") && !tests.contains("testenv"),
            "{}",
            b.1
        );
    }

    #[test_id(tfpdc4e)]
    #[test]
    fn the_binary_files_of_a_declared_crate_are_its_bin_targets() {
        let ws = declared_ws();
        assert_eq!(
            bin_files(&["testenv".into(), "spira-config".into()], &ws),
            ["testenv"]
        );
        assert!(bin_files(&[], &ws).is_empty());
    }

    #[test_id(ty62qd9)]
    #[test]
    fn a_workspace_wide_input_unions_every_crates_declarations() {
        let ws = declared_ws();
        let got = compose(
            GateMode::Unit,
            &Forces::default(),
            &touched(&["Cargo.lock"]),
            Ok(&ws),
        );
        let Composition::Unit { test_bins, .. } = &got else {
            panic!("not unit: {got:?}")
        };
        assert_eq!(test_bins, &["spira-config", "spira-lc", "testenv"]);
    }

    #[test_id(t45569r)]
    #[test]
    fn the_package_that_builds_the_test_wrapper_joins_every_selected_crates_test_bins() {
        let json = meta_with_test_bins(&[("a", &[], &[], &[]), ("w", &[], &[], &[])]).replace(
            r#""metadata":null}]}"#,
            r#""metadata":{"spira":{"test-wrapper":true}}}]}"#,
        );
        let members = parse_metadata(&json).unwrap();
        assert!(
            members.iter().find(|m| m.name == "w").unwrap().test_wrapper
                && !members.iter().find(|m| m.name == "a").unwrap().test_wrapper
        );
        assert_eq!(test_bins_of(&["a".into()], &members), ["w"]);
        assert!(
            test_bins_of(&[], &members).is_empty(),
            "nothing selected, nothing built"
        );
        let none = parse_metadata(&meta_with_test_bins(&[("a", &[], &[], &[])])).unwrap();
        assert!(
            test_bins_of(&["a".into()], &none).is_empty(),
            "a tree with no wrapper package builds none"
        );
    }

    #[test_id(trxb2r8)]
    #[test]
    fn a_test_bins_that_is_not_an_array_of_strings_is_a_metadata_error() {
        let ok = meta_with_test_bins(&[("a", &[], &[], &[])]);
        let bad = |v: &str| {
            ok.replace(
                r#""metadata":null"#,
                &format!(r#""metadata":{{"spira":{{"test-bins":{v}}}}}"#),
            )
        };
        assert!(parse_metadata(&bad("\"a\"")).unwrap_err().contains("array"));
        assert!(parse_metadata(&bad("[1]")).unwrap_err().contains("strings"));
        assert!(parse_metadata(&bad("[\"a\"]")).is_ok());
    }

    #[test_id(t6c2b5e)]
    #[test]
    fn unit_commands_build_then_test_each_crate() {
        let [b, t] = unit_commands(
            &["gate".into(), "queue".into()],
            ALL,
            4,
            &Default::default(),
        );
        assert_eq!(b.0, "build");
        assert_eq!(b.1, "CARGO_BUILD_JOBS=4 cargo test --no-run --timings --features integration --config profile.dev.incremental=false -p gate -p queue");
        assert_eq!(t.0, "test");
        assert!(t.1.contains("; _g_t=$SECONDS; tools/test-sandbox/runner --around cargo nextest run --config-file target/gate-unit-nextest.toml --no-fail-fast --features integration --config profile.dev.incremental=false -p gate -p queue --lib --bins; _g_r=$?; echo \"gate-substep unit secs=$((SECONDS-_g_t))\"; "), "{}", t.1);
        assert!(t.1.contains("; _g_t=$SECONDS; tools/test-sandbox/runner --around cargo nextest run --config-file target/gate-unit-nextest.toml --no-fail-fast --features integration --config profile.dev.incremental=false -p gate -p queue --test '*'; _g_r=$?; echo \"gate-substep integration secs=$((SECONDS-_g_t))\"; [ \"$_g_rc\" -ne 0 ] || _g_rc=$_g_r; exit $_g_rc"), "{}", t.1);
    }

    #[test_id(t88i6vn)]
    #[test]
    fn no_unit_command_sets_rustflags_so_both_phases_read_the_trees_own_cargo_config() {
        let [b, t] = unit_commands_with(
            &["gate".into()],
            &["queue".into()],
            ALL,
            false,
            4,
            &Default::default(),
        );
        for cmd in [&b.1, &t.1] {
            assert!(
                !cmd.contains("RUSTFLAGS") && !cmd.contains("--config build.rustflags"),
                "{cmd}"
            );
        }
    }

    #[test_id(tsffy7m)]
    #[test]
    fn reproduce_line_quotes_values_and_shares_the_test_commands_flags() {
        let env = vec![
            ("A".to_string(), "x y'z".to_string()),
            ("PATH".to_string(), "bin".to_string()),
        ];
        let line = reproduce_line(&env, "-p gate --lib");
        assert_eq!(
            line,
            "env -i A='x y'\\''z' PATH='bin' tools/test-sandbox/runner --around cargo test --no-fail-fast --features integration --config profile.dev.incremental=false -p gate --lib"
        );
    }

    #[test_id(tjrgu7h)]
    #[test]
    fn the_dev_profile_writes_no_debuginfo_and_keeps_its_symbols() {
        let dev = include_str!("../../Cargo.toml")
            .split("[profile.dev]")
            .nth(1)
            .unwrap()
            .split("\n[")
            .next()
            .unwrap();
        assert!(dev.contains("\ndebug = false"), "{dev}");
        assert!(!dev.contains("split-debuginfo"), "{dev}");
        assert!(!dev.contains("strip"), "{dev}");
    }

    #[test_id(tr8mnh9)]
    #[test]
    fn unit_commands_name_no_profile_and_every_cargo_call_is_one_shot() {
        for (_, c) in unit_commands(&["gate".into()], ALL, 4, &Default::default()) {
            assert!(!c.contains("--profile"), "{c}");
            assert!(c.contains("--config profile.dev.incremental=false"), "{c}");
        }
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    // ------------------------------------------------------- the build fence (sp-aprxm)

    /// The production gate string's shape (the spira repository's configured gate, abridged).
    const PROD: &str = r#"bash spira/inventory.sh && "$SPIRA_LINT_BIN" && bash spira/wiki-add-fence.sh && bash spira/build-fence.sh && { _s="$("$SPIRA_TESTENV_BIN" --suites x)" || exit 75; [ -n "$_s" ] || exit 0; }"#;

    fn unit_c() -> Composition {
        Composition::Unit {
            read_check: false,
            touched: vec!["tsd".into()],
            crates: vec!["tsd".into()],
            targets: Targets::default(),
            dropped: vec![],
            test_bins: vec![],
        }
    }

    #[test_id(t0d1c8l)]
    #[test]
    fn a_unit_composition_builds_once_the_build_fence_is_dropped() {
        let (g, dropped) = gate_string(&unit_c(), PROD);
        assert!(dropped);
        assert_eq!(
            g,
            r#"bash spira/inventory.sh && "$SPIRA_LINT_BIN" && bash spira/wiki-add-fence.sh && { _s="$("$SPIRA_TESTENV_BIN" --suites x)" || exit 75; [ -n "$_s" ] || exit 0; }"#
        );
        assert!(!g.contains("build-fence"));
        // …and its build phase compiles the test harnesses the test phase then reuses.
        let [b, _] = unit_commands(&["tsd".into()], ALL, 4, &Default::default());
        assert!(b.1.contains(" cargo test --no-run --timings "), "{}", b.1);
    }

    #[test_id(tx4m85l)]
    #[test]
    fn suites_and_fences_compositions_keep_the_build_fence() {
        for c in [
            Composition::Suites { why: "mode".into() },
            Composition::Fences,
        ] {
            assert_eq!(gate_string(&c, PROD), (PROD.to_string(), false), "{c:?}");
        }
    }

    #[test_id(thun5qm)]
    #[test]
    fn the_build_fence_is_dropped_only_as_a_whole_chain_element() {
        let u = unit_c();
        let s = BUILD_FENCE_STEP;
        let rows: &[(String, &str, bool)] = &[
            (format!("{s} && b"), "b", true),
            (format!("a && {s}"), "a", true),
            (format!("a && {s} && b && {s}"), "a && b", true),
            (s.to_string(), "true", true),
            (format!("a &&   {s}   && b"), "a &&   b", true),
            // Not a chain element: kept as written.
            (format!("a; {s} && b"), "", false),
            (format!("a && {s} || x"), "", false),
            (format!("a && {s}2 && b"), "", false),
            (format!("a && x{s} && b"), "", false),
            ("a && b".to_string(), "", false),
            (String::new(), "", false),
        ];
        for (input, want, dropped) in rows {
            let (g, d) = gate_string(&u, input);
            assert_eq!(d, *dropped, "{input:?} -> {g:?}");
            let want = if *dropped {
                want.to_string()
            } else {
                input.clone()
            };
            assert_eq!(g, want, "{input:?}");
        }
    }
}
