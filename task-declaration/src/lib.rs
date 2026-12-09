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
    /// The module that holds the task's own row and effect classes, as `crate_name::module`: the
    /// crate declares the module from this file, and the scheduler's table takes the row from it.
    #[serde(default)]
    pub row: Option<String>,
    #[serde(default)]
    pub wakes: Vec<String>,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub keys: Vec<String>,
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
    if let Some(r) = &d.row {
        if d.group.is_some() {
            return Err(format!("task {} declares both a group and a row", d.name));
        }
        if r.split("::").count() != 2 || r.split("::").any(str::is_empty) {
            return Err(format!("row {r:?} is not crate_name::module"));
        }
    }
    Ok(d)
}

impl Declaration {
    /// The crate and module a `row` names.
    pub fn row_parts(&self) -> Option<(&str, &str)> {
        self.row.as_deref().and_then(|r| r.split_once("::"))
    }

    /// Whether it declares a decider, whose row the build composes from this declaration: it
    /// names neither a group nor a row module.
    pub fn is_decider(&self) -> bool {
        self.group.is_none() && self.row.is_none()
    }

    /// The directory of the decider this declares, named for the module its code is.
    pub fn directory(&self) -> Option<&str> {
        self.path.parent()?.file_name()?.to_str()
    }
}

/// Writes `$OUT_DIR/task_modules.rs` for the crate a build script runs in: a `pub mod` line for each task
/// under the crate that names the crate in its `row`, so no source file lists a task's module. A
/// module with a directory is read from `<module>/mod.rs`, because the file is included from
/// the output directory and a child module is found beside it.
pub fn write_modules() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let krate = std::env::var("CARGO_PKG_NAME")
        .expect("CARGO_PKG_NAME")
        .replace('-', "_");
    for entry in fs::read_dir(&dir).expect("the crate directory").flatten() {
        println!("cargo:rerun-if-changed={}", entry.path().display());
    }
    let text =
        group_modules_source(&dir, &krate).unwrap_or_else(|e| panic!("task declarations: {e}"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("task_modules.rs");
    fs::write(out, text).expect("the module list");
    let rows = group_rows_source(&dir, &krate).unwrap_or_else(|e| panic!("task declarations: {e}"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("task_rows.rs");
    fs::write(out, rows).expect("the row list");
}

/// A constant listing the row of every task of `krate`, for a test of the crate that drives
/// all its rows: the rows are those of the types `Pins` and `Nowhere` in scope where the file is
/// included, so no test names a task.
pub fn group_rows_source(dir: &Path, krate: &str) -> Result<String, String> {
    let mut out = String::from("pub(crate) const ALL: &[task_kernel::Task<Pins, Nowhere>] = &[\n");
    for d in scan(dir)? {
        if let Some((c, module)) = d.row_parts() {
            if c == krate {
                out.push_str(&format!(
                    "    crate::{module}::Row::<Pins, Nowhere>::TASK,\n"
                ));
            }
        }
    }
    out.push_str("];\n");
    Ok(out)
}

/// The `pub mod` lines for the tasks under `dir` whose row names `krate`.
pub fn group_modules_source(dir: &Path, krate: &str) -> Result<String, String> {
    let mut out = String::new();
    for d in scan(dir)? {
        let Some((c, module)) = d.row_parts() else {
            continue;
        };
        if c != krate {
            continue;
        }
        let src = dir.join("src");
        let nested = src.join(module).join("mod.rs");
        let file = if nested.is_file() {
            nested
        } else {
            src.join(format!("{module}.rs"))
        };
        if !file.is_file() {
            return Err(format!(
                "task {} names module {module}, and {} is not a file",
                d.name,
                file.display()
            ));
        }
        out.push_str(&format!("#[path = {:?}]\npub mod {module};\n", file));
    }
    Ok(out)
}

/// Whether a directory called `name` can hold declarations: not `target`, and not a hidden one.
pub fn is_scanned(name: &str) -> bool {
    name != "target" && !name.starts_with('.')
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

    #[test_id(t0d80sb)]
    #[test]
    fn a_row_is_a_crate_and_a_module_and_excludes_a_group() {
        let d = parse("name = \"t\"\nmode = \"act\"\nrow = \"c::m\"\n").unwrap();
        assert_eq!(d.row_parts(), Some(("c", "m")));
        assert!(!d.is_decider());
        assert!(parse("name = \"t\"\nmode = \"act\"\nrow = \"m\"\n").is_err());
        assert!(parse("name = \"t\"\nmode = \"act\"\nrow = \"c::m\"\ngroup = \"c::G\"\n").is_err());
    }

    #[test_id(tktwjgk)]
    #[test]
    fn the_module_list_has_a_line_for_each_task_of_the_crate_and_follows_a_module_directory() {
        let dir = TempDir::new("task-declaration-modules");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "tasks/a/task.toml",
            "name = \"a\"\nmode = \"act\"\nrow = \"mine::one\"\n",
        );
        write(
            &root,
            "tasks/b/task.toml",
            "name = \"b\"\nmode = \"act\"\nrow = \"mine::two\"\n",
        );
        write(
            &root,
            "tasks/c/task.toml",
            "name = \"c\"\nmode = \"act\"\nrow = \"other::three\"\n",
        );
        write(&root, "src/one.rs", "");
        write(&root, "src/two/mod.rs", "");
        let text = group_modules_source(&root, "mine").unwrap();
        assert!(
            text.contains("pub mod one;") && text.contains("pub mod two;"),
            "{text}"
        );
        assert!(
            text.contains("two/mod.rs") && !text.contains("three"),
            "{text}"
        );
        let rows = group_rows_source(&root, "mine").unwrap();
        assert!(
            rows.contains("crate::one::Row::<Pins, Nowhere>::TASK")
                && rows.contains("crate::two::Row::<Pins, Nowhere>::TASK")
                && !rows.contains("three"),
            "{rows}"
        );
        write(
            &root,
            "tasks/d/task.toml",
            "name = \"d\"\nmode = \"act\"\nrow = \"mine::gone\"\n",
        );
        assert!(group_modules_source(&root, "mine")
            .unwrap_err()
            .contains("gone"));
    }

    #[test_id(t0ob78t)]
    #[test]
    fn a_declaration_with_no_group_is_a_decider_and_is_named_for_its_directory() {
        let dir = TempDir::new("task-declaration-decider");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "idle/task.toml",
            "name = \"idle.one\"\nmode = \"act\"\n",
        );
        write(
            &root,
            "held/task.toml",
            "name = \"held\"\nmode = \"act\"\ngroup = \"c::G\"\n",
        );
        let found = scan(&root).unwrap();
        let deciders: Vec<_> = found
            .iter()
            .filter(|d| d.is_decider())
            .map(|d| (d.name.as_str(), d.directory().unwrap()))
            .collect();
        assert_eq!(deciders, [("idle.one", "idle")]);
    }
}
