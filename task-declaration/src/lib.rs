//! A task declares itself in a `task.toml` beside its code. Everything that needs the set of tasks
//! (the scheduler's generated table, start-up, `check-config`, release activation) reads it by
//! scanning a directory for those files, so none of them lists a task or a crate.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const FILE: &str = "task.toml";

/// What a decider declares beyond `task.toml`, beside it. A release's reader scans `task.toml`
/// files and refuses a field it does not know, so the declarations a release in force cannot read
/// are in this file, which it never opens.
pub const ROW_FILE: &str = "row.toml";

/// The directory whose subdirectories each hold one decider: its declaration, code, tests and
/// description. A task is a decider, and a declaration lives only there.
pub const DECIDERS_DIR: &str = "deciders";

mod compose;
mod ident;

pub use compose::{modules_source, rows_source};
pub use ident::{module_ident, module_line};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Observe,
    Act,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "observe" => Some(Mode::Observe),
            "act" => Some(Mode::Act),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Observe => "observe",
            Mode::Act => "act",
        }
    }
}

/// Why a task has a period (`law-a-task-runs-on-a-cause-never-an-interval`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Duty {
    Heartbeat,
    Sampler,
    Probe,
    Poll,
    Backstop,
}

impl Duty {
    pub const ALL: [Duty; 5] = [
        Duty::Heartbeat,
        Duty::Sampler,
        Duty::Probe,
        Duty::Poll,
        Duty::Backstop,
    ];

    /// The variant's name in `task_kernel::Duty`.
    pub fn variant(self) -> &'static str {
        match self {
            Duty::Heartbeat => "Heartbeat",
            Duty::Sampler => "Sampler",
            Duty::Probe => "Probe",
            Duty::Poll => "Poll",
            Duty::Backstop => "Backstop",
        }
    }
}

/// The period of a task whose duty is one: its duty and the reason that duty has no cause to wake
/// on. How long it is comes from the decider.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Period {
    pub duty: Duty,
    pub why: String,
}

/// The pool a request runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pool {
    Store,
    Unit,
    Git,
    Forge,
    Host,
    Container,
    Broker,
}

impl Pool {
    pub const ALL: [Pool; 7] = [
        Pool::Store,
        Pool::Unit,
        Pool::Git,
        Pool::Forge,
        Pool::Host,
        Pool::Container,
        Pool::Broker,
    ];

    /// The variant's name in `runtime::pools::EffectClass`.
    pub fn variant(self) -> &'static str {
        match self {
            Pool::Store => "Store",
            Pool::Unit => "Unit",
            Pool::Git => "Git",
            Pool::Forge => "Forge",
            Pool::Host => "Host",
            Pool::Container => "Container",
            Pool::Broker => "Broker",
        }
    }
}

/// What `row.toml` declares: where the decider journals, how it is woken and in which pool each of
/// its own requests runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowDeclaration {
    stream: Option<String>,
    tick: Option<String>,
    period: Option<Period>,
    #[serde(default)]
    pools: BTreeMap<String, Pool>,
}

/// One decider's declaration: its name and default mode, what wakes it, what it reads, the effects
/// it may request and the config keys it reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub mode: Mode,
    #[serde(default)]
    pub wakes: Vec<String>,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub effects: Vec<String>,
    /// The effects among `effects` that run through a halt: those whose only act is to page, send
    /// mail or publish a signal.
    #[serde(default)]
    pub signal: Vec<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    /// Where the declaration was read, relative to the scanned root; empty for a parsed string.
    #[serde(skip)]
    pub path: PathBuf,
    /// The stream the decider journals on and is sent events on; `watch.<name>` when none.
    #[serde(skip)]
    pub stream: Option<String>,
    /// The tag of the tick that wakes it; `<name>.tick` when none.
    #[serde(skip)]
    pub tick: Option<String>,
    #[serde(skip)]
    pub period: Option<Period>,
    /// The pool of each of the decider's own requests that does not run in `Host`.
    #[serde(skip)]
    pub pools: BTreeMap<String, Pool>,
}

pub fn parse(text: &str) -> Result<Declaration, String> {
    let d: Declaration = text
        .parse::<toml::Table>()
        .and_then(toml::Table::try_into)
        .map_err(|e| e.to_string())?;
    if d.name.trim().is_empty() || d.name.contains(|c: char| c.is_whitespace() || c == '=') {
        return Err(format!("task name {:?} is not a name", d.name));
    }
    if let Some(stray) = d.signal.iter().find(|s| !d.effects.contains(s)) {
        return Err(format!(
            "{}: signal effect {stray:?} is not among its effects",
            d.name
        ));
    }
    Ok(d)
}

/// `text`, the `row.toml` beside a decider's `task.toml`, read into `d`.
pub fn parse_row(d: &mut Declaration, text: &str) -> Result<(), String> {
    let row: RowDeclaration = text
        .parse::<toml::Table>()
        .and_then(toml::Table::try_into)
        .map_err(|e| e.to_string())?;
    for (what, value) in [("stream", &row.stream), ("tick", &row.tick)] {
        if let Some(v) = value {
            if v.trim().is_empty() || v.contains(char::is_whitespace) {
                return Err(format!("{what} {v:?} is not a name"));
            }
        }
    }
    if let Some(p) = &row.period {
        if p.why.trim().is_empty() {
            return Err(format!(
                "{}: a period needs the reason its duty has no cause to wake on",
                d.name
            ));
        }
    }
    if let Some(stray) = row.pools.keys().find(|e| !d.effects.contains(e)) {
        return Err(format!(
            "{}: pool declared for {stray:?}, which is not among its effects",
            d.name
        ));
    }
    d.stream = row.stream;
    d.tick = row.tick;
    d.period = row.period;
    d.pools = row.pools;
    Ok(())
}

impl Declaration {
    /// The stream the task journals on.
    pub fn stream_name(&self) -> String {
        self.stream
            .clone()
            .unwrap_or_else(|| format!("watch.{}", self.name))
    }

    /// The directory of the decider this declares, named for the module its code is.
    pub fn directory(&self) -> Option<&str> {
        self.path.parent()?.file_name()?.to_str()
    }
}

/// Whether a directory called `name` can hold declarations: not `target`, and not a hidden one.
pub fn is_scanned(name: &str) -> bool {
    name != "target" && !name.starts_with('.')
}

/// What a build watches under the workspace `root` for `scan_workspace`: the one place a
/// declaration may live, as cargo dates a watched directory by everything under it.
pub fn watched_paths(root: &Path) -> Vec<PathBuf> {
    vec![root.join(DECIDERS_DIR)]
}

/// Every declaration under the workspace `root`. One in any place but a directory directly under
/// `deciders/` is refused naming the file.
pub fn scan_workspace(root: &Path) -> Result<Vec<Declaration>, String> {
    let found = scan(root)?;
    let decider_dir = Path::new(DECIDERS_DIR);
    if let Some(d) = found
        .iter()
        .find(|d| d.path.parent().and_then(Path::parent) != Some(decider_dir))
    {
        return Err(format!(
            "{}: a task is a decider and its declaration lives in a directory under {DECIDERS_DIR}/",
            d.path.display()
        ));
    }
    Ok(found)
}

/// The name each `task.toml` under `root` declares, whatever else it says: a release reads the
/// tasks of a tree it did not build, which may declare more than this reader knows.
pub fn declared_names(root: &Path) -> Result<Vec<String>, String> {
    fn walk(dir: &Path, names: &mut Vec<String>) -> Result<(), String> {
        let entries =
            fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            let kind = e
                .file_type()
                .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
            if kind.is_dir() && is_scanned(&name) {
                walk(&path, names)?;
            } else if kind.is_file() && name == FILE {
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                let table = text
                    .parse::<toml::Table>()
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let named = table.get("name").and_then(toml::Value::as_str);
                names.push(
                    named
                        .ok_or_else(|| format!("{}: declares no name", path.display()))?
                        .to_string(),
                );
            }
        }
        Ok(())
    }
    let mut names = Vec::new();
    walk(root, &mut names)?;
    names.sort();
    Ok(names)
}

/// Every declaration under `root`, by name. A directory `is_scanned` refuses holds none. A name declared twice, or a file that does not parse, is refused naming
/// the file.
pub fn scan(root: &Path) -> Result<Vec<Declaration>, String> {
    let mut found = BTreeMap::<String, Declaration>::new();
    walk(root, root, &mut found)?;
    let found: Vec<Declaration> = found.into_values().collect();
    let mut requests = BTreeMap::<&str, &Declaration>::new();
    let mut streams = BTreeMap::<String, &Declaration>::new();
    for d in &found {
        for request in d.pools.keys() {
            if let Some(first) = requests.insert(request, d) {
                return Err(format!(
                    "request {request} has its pool declared by both {} and {}",
                    first.path.display(),
                    d.path.display()
                ));
            }
        }
        if let Some(first) = streams.insert(d.stream_name(), d) {
            return Err(format!(
                "stream {} is the stream of both {} and {}",
                d.stream_name(),
                first.path.display(),
                d.path.display()
            ));
        }
    }
    Ok(found)
}

fn walk(root: &Path, dir: &Path, found: &mut BTreeMap<String, Declaration>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let kind = e
            .file_type()
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if kind.is_dir() {
            if is_scanned(&name) {
                walk(root, &path, found)?;
            }
        } else if kind.is_file() && name == ROW_FILE && !dir.join(FILE).is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            return Err(format!("{}: there is no {FILE} beside it", rel.display()));
        } else if kind.is_file() && name == FILE {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut d = parse(&text).map_err(|e| format!("{}: {e}", rel.display()))?;
            d.path = rel;
            let row = path.with_file_name(ROW_FILE);
            if row.is_file() {
                let text = fs::read_to_string(&row)
                    .map_err(|e| format!("cannot read {}: {e}", row.display()))?;
                parse_row(&mut d, &text)
                    .map_err(|e| format!("{}: {e}", d.path.with_file_name(ROW_FILE).display()))?;
            }
            if let Some(first) = found.get(&d.name) {
                return Err(format!(
                    "task {} is declared by both {} and {}",
                    d.name,
                    first.path.display(),
                    d.path.display()
                ));
            }
            found.insert(d.name.clone(), d);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use testkit::TempDir;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test_id(tghhmlu)]
    #[test]
    fn a_signal_effect_is_read_from_the_declaration_and_one_it_does_not_request_is_refused() {
        let ok = parse(
            "name = \"d\"\nmode = \"act\"\neffects = [\"p.ask\", \"p.read\"]\nsignal = [\"p.ask\"]\n",
        )
        .unwrap();
        assert_eq!(ok.signal, ["p.ask"]);
        let bare = parse("name = \"d\"\nmode = \"act\"\n").unwrap();
        assert!(bare.signal.is_empty());
        let why =
            parse("name = \"d\"\nmode = \"act\"\neffects = [\"p.read\"]\nsignal = [\"p.ask\"]\n")
                .unwrap_err();
        assert!(why.contains("p.ask") && why.starts_with("d:"), "{why}");
    }

    #[test_id(t965uyl)]
    #[test]
    fn a_scan_finds_declarations_in_any_directory_and_skips_target_and_hidden_ones() {
        let dir = TempDir::new("task-declaration-scan");
        let root = dir.path().to_path_buf();
        write(&root, "a/one/task.toml", "name = \"one\"\nmode = \"act\"\n");
        write(
            &root,
            "b/deep/two/task.toml",
            "name = \"two\"\nmode = \"observe\"\n",
        );
        write(
            &root,
            "target/x/task.toml",
            "name = \"built\"\nmode = \"act\"\n",
        );
        write(
            &root,
            ".git/task.toml",
            "name = \"hidden\"\nmode = \"act\"\n",
        );
        let names: Vec<_> = scan(&root)
            .unwrap()
            .into_iter()
            .map(|d| (d.name, d.mode))
            .collect();
        assert_eq!(
            names,
            [
                ("one".to_string(), Mode::Act),
                ("two".to_string(), Mode::Observe)
            ]
        );
    }

    #[test_id(tvwfcre)]
    #[test]
    fn a_task_declared_twice_is_refused_naming_both_files() {
        let dir = TempDir::new("task-declaration-dup");
        let root = dir.path().to_path_buf();
        write(&root, "a/task.toml", "name = \"t\"\nmode = \"act\"\n");
        write(&root, "b/task.toml", "name = \"t\"\nmode = \"act\"\n");
        let err = scan(&root).unwrap_err();
        assert!(
            err.contains("a/task.toml") && err.contains("b/task.toml"),
            "{err}"
        );
    }

    #[test_id(trk909t)]
    #[test]
    fn a_declaration_without_a_mode_or_with_an_unknown_key_is_refused() {
        assert!(parse("name = \"t\"\n").is_err());
        assert!(parse("name = \"t\"\nmode = \"act\"\nmodde = 1\n").is_err());
        assert!(parse("name = \"t\"\nmode = \"loud\"\n").is_err());
    }

    #[test_id(tg6mezo)]
    #[test]
    fn a_declaration_naming_a_group_is_refused_naming_the_file() {
        let dir = TempDir::new("task-declaration-group");
        let root = dir.path().to_path_buf();
        for group in ["c::G", "c::m", "nocrate"] {
            write(
                &root,
                "deciders/held/task.toml",
                &format!("name = \"held\"\nmode = \"act\"\ngroup = \"{group}\"\n"),
            );
            let err = scan_workspace(&root).unwrap_err();
            assert!(
                err.starts_with("deciders/held/task.toml:") && err.contains("group"),
                "{err}"
            );
        }
    }

    #[test_id(tx4c569)]
    #[test]
    fn a_declaration_outside_a_directory_under_deciders_is_refused_naming_the_file() {
        let dir = TempDir::new("task-declaration-placed");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "deciders/idle/task.toml",
            "name = \"idle.one\"\nmode = \"act\"\n",
        );
        let found = scan_workspace(&root).unwrap();
        let named: Vec<_> = found
            .iter()
            .map(|d| (d.name.as_str(), d.directory().unwrap()))
            .collect();
        assert_eq!(named, [("idle.one", "idle")]);
        for rel in [
            "tasks/other/task.toml",
            "deciders/task.toml",
            "deciders/a/b/task.toml",
        ] {
            write(&root, rel, "name = \"other\"\nmode = \"act\"\n");
            let err = scan_workspace(&root).unwrap_err();
            assert!(err.starts_with(&format!("{rel}:")), "{rel}: {err}");
            fs::remove_file(root.join(rel)).unwrap();
        }
    }

    #[test_id(tt94c8t)]
    #[test]
    fn the_names_a_tree_declares_are_read_whatever_else_its_declarations_say() {
        let dir = TempDir::new("task-declaration-names");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "tasks/a/task.toml",
            "name = \"a\"\nmode = \"act\"\ngroup = \"c::G\"\n",
        );
        write(
            &root,
            "deciders/b/task.toml",
            "name = \"b\"\nmode = \"act\"\n",
        );
        write(&root, "target/c/task.toml", "name = \"c\"\n");
        assert_eq!(declared_names(&root).unwrap(), ["a", "b"]);
    }

    #[test_id(tnazi9g)]
    #[test]
    fn a_declaration_under_a_hidden_or_target_directory_is_no_declaration_to_place() {
        let dir = TempDir::new("task-declaration-hidden");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "deciders/idle/task.toml",
            "name = \"idle\"\nmode = \"act\"\n",
        );
        write(
            &root,
            "tests/.fixtures/x/task.toml",
            "name = \"fixed\"\nmode = \"act\"\n",
        );
        write(
            &root,
            "target/x/task.toml",
            "name = \"built\"\nmode = \"act\"\n",
        );
        let names: Vec<_> = scan_workspace(&root)
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["idle"]);
    }

    fn covered(watched: &[PathBuf], path: &Path) -> bool {
        watched.iter().any(|w| path.starts_with(w))
    }

    #[test_id(t6uj2g9)]
    #[test]
    fn a_build_watches_the_declaration_files_and_no_directory_that_holds_none() {
        let dir = TempDir::new("task-declaration-watched");
        let root = dir.path().to_path_buf();
        decider_dir(&root, "one", "stream = \"task.one\"\n");
        write(&root, "sibling/src/lib.rs", "");
        let watched = watched_paths(&root);
        let sibling = root.join("sibling");
        assert!(
            watched
                .iter()
                .all(|w| !w.starts_with(&sibling) && !sibling.starts_with(w)),
            "{watched:?}"
        );
        for file in [FILE, ROW_FILE] {
            let path = root.join("deciders/one").join(file);
            assert!(covered(&watched, &path), "{path:?}: {watched:?}");
        }
    }

    // Cargo dates a watched directory by everything under it, and re-runs every time for a
    // watched path that is missing.
    #[test_id(takekft)]
    #[test]
    fn a_build_watches_a_directory_that_outlives_a_declaration_being_added_or_removed() {
        let dir = TempDir::new("task-declaration-watched-change");
        let root = dir.path().to_path_buf();
        decider_dir(&root, "one", "");
        write(&root, "deciders/held/src/lib.rs", "");
        let watched = watched_paths(&root);
        for rel in ["deciders/held/task.toml", "deciders/new/task.toml"] {
            write(&root, rel, "name = \"added\"\nmode = \"act\"\n");
            assert!(covered(&watched, &root.join(rel)), "{rel}: {watched:?}");
            fs::remove_file(root.join(rel)).unwrap();
        }
        fs::remove_dir_all(root.join("deciders/one")).unwrap();
        assert!(covered(&watched, &root.join("deciders/one/task.toml")));
        assert!(watched.iter().all(|w| w.is_dir()), "{watched:?}");
    }

    fn decider_dir(root: &Path, name: &str, row: &str) {
        write(
            root,
            &format!("deciders/{name}/task.toml"),
            &format!("name = \"{name}\"\nmode = \"act\"\neffects = [\"a.read\", \"b.read\"]\n"),
        );
        write(root, &format!("deciders/{name}/row.toml"), row);
    }

    #[test_id(tdikljy)]
    #[test]
    fn a_row_file_beside_a_declaration_gives_its_stream_tick_period_and_pools() {
        let dir = TempDir::new("task-declaration-row");
        let root = dir.path().to_path_buf();
        decider_dir(
            &root,
            "one",
            "stream = \"task.one\"\ntick = \"one.boot\"\n[period]\nduty = \"sampler\"\nwhy = \"nothing to wake on\"\n[pools]\n\"a.read\" = \"git\"\n",
        );
        write(
            &root,
            "deciders/two/task.toml",
            "name = \"two\"\nmode = \"act\"\n",
        );
        let found = scan(&root).unwrap();
        let (one, two) = (&found[0], &found[1]);
        assert_eq!(one.stream_name(), "task.one");
        assert_eq!(one.tick.as_deref(), Some("one.boot"));
        assert_eq!(
            one.period,
            Some(Period {
                duty: Duty::Sampler,
                why: "nothing to wake on".into()
            })
        );
        assert_eq!(one.pools.get("a.read"), Some(&Pool::Git));
        assert_eq!(
            (
                two.stream_name(),
                two.period.is_none(),
                two.pools.is_empty()
            ),
            ("watch.two".to_string(), true, true)
        );
    }

    #[test_id(t0jlxhj)]
    #[test]
    fn a_period_with_no_reason_is_refused_naming_the_row_file() {
        let dir = TempDir::new("task-declaration-period");
        let root = dir.path().to_path_buf();
        for period in [
            "[period]\nduty = \"probe\"\n",
            "[period]\nduty = \"probe\"\nwhy = \"  \"\n",
        ] {
            decider_dir(&root, "one", period);
            let err = scan(&root).unwrap_err();
            assert!(err.starts_with("deciders/one/row.toml:"), "{err}");
        }
    }

    #[test_id(tn490sn)]
    #[test]
    fn a_row_file_that_says_more_than_it_may_is_refused_naming_the_row_file() {
        let dir = TempDir::new("task-declaration-row-refused");
        let root = dir.path().to_path_buf();
        for row in [
            "strem = \"x\"\n",
            "stream = \"two words\"\n",
            "[pools]\n\"c.read\" = \"git\"\n",
            "[pools]\n\"a.read\" = \"moat\"\n",
            "[period]\nduty = \"whenever\"\nwhy = \"x\"\n",
        ] {
            decider_dir(&root, "one", row);
            let err = scan(&root).unwrap_err();
            assert!(err.starts_with("deciders/one/row.toml:"), "{row}: {err}");
        }
        fs::remove_dir_all(root.join("deciders/one")).unwrap();
        write(&root, "deciders/orphan/row.toml", "stream = \"x\"\n");
        assert!(scan(&root)
            .unwrap_err()
            .contains("deciders/orphan/row.toml"));
    }

    #[test_id(tnfk2p3)]
    #[test]
    fn a_request_pooled_by_two_declarations_or_a_stream_taken_by_two_is_refused_naming_both_files()
    {
        let dir = TempDir::new("task-declaration-twice");
        let root = dir.path().to_path_buf();
        decider_dir(&root, "one", "[pools]\n\"a.read\" = \"git\"\n");
        decider_dir(&root, "two", "[pools]\n\"a.read\" = \"git\"\n");
        let err = scan(&root).unwrap_err();
        assert!(
            err.contains("deciders/one/")
                && err.contains("deciders/two/")
                && err.contains("a.read"),
            "{err}"
        );
        decider_dir(&root, "two", "stream = \"watch.one\"\n");
        let err = scan(&root).unwrap_err();
        assert!(
            err.contains("deciders/one/")
                && err.contains("deciders/two/")
                && err.contains("watch.one"),
            "{err}"
        );
    }

    /// The reader a release in force reads a new release's declarations with: it knows these fields and refuses any other.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct ReaderInForce {
        name: String,
        mode: Mode,
        group: Option<String>,
        #[serde(default)]
        wakes: Vec<String>,
        #[serde(default)]
        reads: Vec<String>,
        #[serde(default)]
        effects: Vec<String>,
        #[serde(default)]
        signal: Vec<String>,
        #[serde(default)]
        keys: Vec<String>,
    }

    #[test_id(tmbwp1o)]
    #[test]
    fn what_a_decider_declares_beyond_a_task_file_is_in_a_file_the_reader_in_force_never_opens() {
        let dir = TempDir::new("task-declaration-reader");
        let root = dir.path().to_path_buf();
        decider_dir(
            &root,
            "one",
            "stream = \"task.one\"\n[period]\nduty = \"probe\"\nwhy = \"w\"\n[pools]\n\"a.read\" = \"git\"\n",
        );
        let task = fs::read_to_string(root.join("deciders/one/task.toml")).unwrap();
        toml::from_str::<ReaderInForce>(&task).expect("the reader in force reads the task file");
        assert!(
            toml::from_str::<ReaderInForce>("name = \"x\"\nmode = \"act\"\nperiod = 1\n").is_err()
        );
        assert_eq!(scan(&root).unwrap()[0].stream_name(), "task.one");
    }
}
