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

/// The directory whose subdirectories each hold one decider: its declaration, code, tests and
/// description. A declaration that names no group is a decider and lives there.
pub const DECIDERS_DIR: &str = "deciders";

/// The directories under a scanned root that hold fixtures for tests, not tasks.
const FIXTURES_DIR: &str = "fixtures";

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

/// One task's declaration. A task not yet on the decider contract declares its name and default
/// mode and the group that holds its row; a decider also declares what wakes it, what it reads,
/// the effects it may request and the config keys it reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub mode: Mode,
    /// The group type that holds the task's row, as `crate_name::Type`; none for a decider whose
    /// row is not yet wired.
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub wakes: Vec<String>,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    /// A decider's config key whose value, in seconds, is the shortest time between two of its turns.
    #[serde(default)]
    pub cadence: Option<String>,
    /// The files a decider reads, each `<root>:<path under it>`; a change to one wakes it. The
    /// roots are `wiki`, `run` and `queue`.
    #[serde(default)]
    pub files: Vec<String>,
    /// The roots whose directories (outside `.git`) a decider reads: a change to one wakes it.
    #[serde(default)]
    pub dirs: Vec<String>,
    /// The source program a decider's reads of the outside are sent to.
    #[serde(default)]
    pub source: Option<String>,
    /// Where the declaration was read, relative to the scanned root; empty for a parsed string.
    #[serde(skip)]
    pub path: PathBuf,
}

pub fn parse(text: &str) -> Result<Declaration, String> {
    let d: Declaration = text
        .parse::<toml::Table>()
        .and_then(toml::Table::try_into)
        .map_err(|e| e.to_string())?;
    if d.name.trim().is_empty() || d.name.contains(|c: char| c.is_whitespace() || c == '=') {
        return Err(format!("task name {:?} is not a name", d.name));
    }
    if let Some(g) = &d.group {
        if g.split("::").count() != 2 || g.split("::").any(str::is_empty) {
            return Err(format!("group {g:?} is not crate_name::Type"));
        }
    }
    if d.group.is_some() && (d.cadence.is_some() || !d.files.is_empty() || !d.dirs.is_empty() || d.source.is_some()) {
        return Err(format!(
            "{}: cadence, files, dirs and source are a decider's; a task with a group declares them on its row",
            d.name
        ));
    }
    let wakes_on_its_own = !d.wakes.is_empty() || !d.reads.is_empty() || !d.files.is_empty() || !d.dirs.is_empty();
    if d.group.is_none() && wakes_on_its_own && d.cadence.is_none() {
        return Err(format!(
            "{}: a decider that is woken by what it reads declares a cadence, the key giving the least seconds between its turns",
            d.name
        ));
    }
    if let Some(c) = &d.cadence {
        if !d.keys.contains(c) {
            return Err(format!("{}: cadence {c:?} is not one of its keys", d.name));
        }
    }
    let root = |r: &str| matches!(r, "wiki" | "run" | "queue");
    for f in &d.files {
        match f.split_once(':') {
            Some((r, rest)) if root(r) && !rest.is_empty() => {}
            _ => return Err(format!("{}: file {f:?} is not <wiki|run|queue>:<path>", d.name)),
        }
    }
    if let Some(r) = d.dirs.iter().find(|r| !root(r)) {
        return Err(format!("{}: dirs {r:?} is not one of wiki, run, queue", d.name));
    }
    Ok(d)
}

impl Declaration {
    /// Whether it declares a decider, whose row the build composes from this declaration.
    pub fn is_decider(&self) -> bool {
        self.group.is_none()
    }

    /// The directory of the decider this declares, named for the module its code is.
    pub fn directory(&self) -> Option<&str> {
        self.path.parent()?.file_name()?.to_str()
    }
}

/// Whether a directory called `name` can hold declarations: not `target`, not a hidden one and
/// not one of fixtures for tests.
pub fn is_scanned(name: &str) -> bool {
    name != "target" && name != FIXTURES_DIR && !name.starts_with('.')
}

/// Every declaration under `root`, by name. A directory `is_scanned` refuses holds none. A name declared twice, or a file that does not parse, is refused naming
/// the file.
pub fn scan(root: &Path) -> Result<Vec<Declaration>, String> {
    let mut found = BTreeMap::<String, Declaration>::new();
    walk(root, root, &mut found)?;
    Ok(found.into_values().collect())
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
        } else if kind.is_file() && name == FILE {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut d = parse(&text).map_err(|e| format!("{}: {e}", rel.display()))?;
            d.path = rel;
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

    #[test_id(t965uyl)]
    #[test]
    fn a_scan_finds_declarations_in_any_directory_and_skips_target_and_hidden_ones() {
        let dir = TempDir::new("task-declaration-scan");
        let root = dir.path().to_path_buf();
        write(&root, "a/one/task.toml", "name = \"one\"\nmode = \"act\"\n");
        write(
            &root,
            "b/deep/two/task.toml",
            "name = \"two\"\nmode = \"observe\"\ngroup = \"c::G\"\n",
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
        assert!(parse("name = \"t\"\nmode = \"act\"\ngroup = \"nocrate\"\n").is_err());
    }

    #[test_id(t4xd8jt)]
    #[test]
    fn a_decider_declares_a_cadence_among_its_keys_and_files_under_a_known_root() {
        let ok = parse(
            "name = \"d\"\nmode = \"act\"\nkeys = [\"K\"]\ncadence = \"K\"\nfiles = [\"wiki:.git/HEAD\"]\ndirs = [\"wiki\"]\nsource = \"p\"\n",
        )
        .unwrap();
        assert!(ok.is_decider());
        for bad in [
            "keys = [\"K\"]\ncadence = \"J\"\n",
            "files = [\"home:x\"]\n",
            "files = [\"wiki:\"]\n",
            "dirs = [\"elsewhere\"]\n",
            "group = \"c::G\"\nsource = \"p\"\n",
            "wakes = [\"a/\"]\n",
            "dirs = [\"wiki\"]\n",
        ] {
            assert!(
                parse(&format!("name = \"d\"\nmode = \"act\"\n{bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test_id(thshyin)]
    #[test]
    fn a_scan_skips_a_directory_of_fixtures() {
        let dir = TempDir::new("task-declaration-fixtures");
        let root = dir.path().to_path_buf();
        write(&root, "a/task.toml", "name = \"real\"\nmode = \"act\"\n");
        write(&root, "a/tests/fixtures/x/task.toml", "name = \"fixture\"\nmode = \"act\"\n");
        let names: Vec<_> = scan(&root).unwrap().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["real"]);
        let inside: Vec<_> = scan(&root.join("a/tests/fixtures"))
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(inside, ["fixture"]);
    }
}
