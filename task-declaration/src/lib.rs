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

/// One task's declaration. A task not yet on the decider contract declares its name and default
/// mode and the group that holds its row; a decider also declares what wakes it, what it reads,
/// the effects it may request and the config keys it reads.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub mode: Mode,
    /// What holds the task's row: a group type, as `crate_name::Type`, or the task's own module,
    /// as `crate_name::module`, which also holds its effect classes and is declared from this file;
    /// none for a decider.
    #[serde(default)]
    pub group: Option<String>,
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
    if let Some(g) = &d.group {
        if g.split("::").count() != 2 || g.split("::").any(str::is_empty) {
            return Err(format!("group {g:?} is not crate_name::Type"));
        }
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
    if !d.is_decider() {
        return Err(format!(
            "{} names a group, and only a decider declares a row",
            d.name
        ));
    }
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

    /// The crate and module of a task whose `group` is its own module, named in lower case
    /// where a group type is capitalised.
    pub fn row_parts(&self) -> Option<(&str, &str)> {
        self.group
            .as_deref()
            .and_then(|g| g.split_once("::"))
            .filter(|(_, m)| m.starts_with(|c: char| c.is_ascii_lowercase()))
    }

    /// The group type that holds this task's row with others, as `crate_name::Type`.
    pub fn group_type(&self) -> Option<&str> {
        self.group.as_deref().filter(|_| self.row_parts().is_none())
    }

    /// Whether it declares a decider, whose row the build composes from this declaration.
    pub fn is_decider(&self) -> bool {
        self.group.is_none()
    }

    /// The directory of the decider this declares, named for the module its code is.
    pub fn directory(&self) -> Option<&str> {
        self.path.parent()?.file_name()?.to_str()
    }
}

/// Writes `$OUT_DIR/task_modules.rs` for the crate a build script runs in: a `pub mod` line for each task
/// under the crate whose `group` is a module of the crate, so no source file lists a task's module. A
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

/// The `pub mod` lines for the tasks under `dir` whose `group` is a module of `krate`.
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
    let found: Vec<Declaration> = found.into_values().collect();
    let mut requests = BTreeMap::<&str, &Declaration>::new();
    let mut streams = BTreeMap::<String, &Declaration>::new();
    for d in found.iter().filter(|d| d.is_decider()) {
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
    fn a_group_in_lower_case_is_the_tasks_own_module_and_a_capitalised_one_a_group_type() {
        let own = parse("name = \"t\"\nmode = \"act\"\ngroup = \"c::m\"\n").unwrap();
        assert_eq!(own.row_parts(), Some(("c", "m")));
        assert_eq!(own.group_type(), None);
        assert!(!own.is_decider());
        let held = parse("name = \"t\"\nmode = \"act\"\ngroup = \"c::G\"\n").unwrap();
        assert_eq!(held.row_parts(), None);
        assert_eq!(held.group_type(), Some("c::G"));
    }

    #[test_id(tktwjgk)]
    #[test]
    fn the_module_list_has_a_line_for_each_task_of_the_crate_and_follows_a_module_directory() {
        let dir = TempDir::new("task-declaration-modules");
        let root = dir.path().to_path_buf();
        write(
            &root,
            "tasks/a/task.toml",
            "name = \"a\"\nmode = \"act\"\ngroup = \"mine::one\"\n",
        );
        write(
            &root,
            "tasks/b/task.toml",
            "name = \"b\"\nmode = \"act\"\ngroup = \"mine::two\"\n",
        );
        write(
            &root,
            "tasks/c/task.toml",
            "name = \"c\"\nmode = \"act\"\ngroup = \"other::three\"\n",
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
            "name = \"d\"\nmode = \"act\"\ngroup = \"mine::gone\"\n",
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
        write(
            &root,
            "deciders/held/task.toml",
            "name = \"held\"\nmode = \"act\"\ngroup = \"c::G\"\n",
        );
        write(&root, "deciders/held/row.toml", "stream = \"x\"\n");
        fs::remove_dir_all(root.join("deciders/one")).unwrap();
        assert!(scan(&root)
            .unwrap_err()
            .starts_with("deciders/held/row.toml:"));
        fs::remove_dir_all(root.join("deciders/held")).unwrap();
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
