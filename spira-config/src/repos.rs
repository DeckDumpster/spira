//! The repo registry — `spira/lib.sh`'s `repo_field`/`repo_root`/`repo_land`/`spira_repos`/
//! `spira_home_repo` family, ported (wave4-decomposition.md row U, bead sp-37rmg, "wave
//! 4.11"). The most-called family in the whole decomposition (16 Rust seams, 20 bash
//! scripts) — moving it in-process is the biggest single wall-clock win the plan names.
//!
//! WHAT THIS READS: the pipe-delimited `SPIRA_REPO_MAP` file. It is generated from
//! `spira.toml`'s `[repo.*]` tables ([`render_map`]) every time spira-config writes them, so
//! the tables are the one definition and the file is their mirror.
//!
//! UNKNOWN NAMES FAIL CLOSED, exactly as lib.sh's own comment insists: every lookup here
//! returns `None`/empty for a name the map does not carry, and a caller that defaults a
//! repository to the home checkout is precisely how another repository's bead gets "fixed"
//! in the home repo while reporting success.
//!
//! COLUMNS ARE NAMED, NEVER NUMBERED, for the same reason lib.sh's own `repo_field` insists
//! on it: the row shape decides where the optional columns live (four fields predates both
//! `format` and `base`; five predates `base`; six is the current shape; a seventh is an
//! explicit lanes column), and reading a fixed position is how a format change fails
//! silently in both directions at once — see [`parse_row`].

use crate::bounded::Counted as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One `repo-map` column `repo_field` can be asked for. `Lanes` is still read HERE — lane
/// *expansion* is family V (`spira_repo_lanes`/`_spira_expand_lanes`), owned by
/// `mimir-trigger`, not this registry — but `spira_repo_lanes` itself still calls
/// `repo_field "$name" lanes` to get the raw column, and that call is now a shim onto this
/// enum: dropping the variant would refuse every repo-map row that declares lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Path,
    Land,
    Base,
    Format,
    Gate,
    Lanes,
}

/// One valid row of the map — a comment or a row naming no repository (`NF < 2` in lib.sh's
/// own awk) never becomes one. Every field is the empty string when the row's shape does not
/// carry that column, matching `repo_field`'s own return convention: "absent" and "present
/// but blank" are the same answer to every caller of this map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub path: String,
    pub land: String,
    pub base: String,
    pub format: String,
    pub gate: String,
    /// The lanes column, raw and unexpanded (family V's business).
    pub lanes: String,
}

impl Row {
    pub fn field(&self, col: Column) -> &str {
        match col {
            Column::Path => &self.path,
            Column::Land => &self.land,
            Column::Base => &self.base,
            Column::Format => &self.format,
            Column::Gate => &self.gate,
            Column::Lanes => &self.lanes,
        }
    }
}

/// A lanes-column value looks like a bare identifier list (letters, digits, commas,
/// underscores, hyphens) — a gate fragment always contains spaces, slashes, dollars or other
/// shell characters, so this is how `repo_field`'s awk tells a trailing lanes column from the
/// tail of a gate command apart, in practice. An empty trailing field also counts: it is an
/// explicit (if blank) lanes column, not a shorter gate.
fn looks_like_lanes(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '_' | '-'))
}

/// `repo_field`'s own awk program, one row at a time. `line` is one line of the map file,
/// NOT yet filtered for comments/blanks — this returns `None` for both, exactly as the awk
/// skips them (`/^[ \t]*#/ { next }`, then `if (n == "" || NF < 2) next`).
fn parse_row(line: &str) -> Option<Row> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let fields: Vec<&str> = line.split('|').collect();
    let nf = fields.len();
    let name = fields[0].trim();
    if name.is_empty() || nf < 2 {
        return None;
    }
    let path = fields[1].trim().to_string();
    let land = if nf >= 3 {
        fields[2].trim().to_string()
    } else {
        String::new()
    };

    // `_lanes_col_idx`: only a row with a genuine 7th column can carry lanes at all.
    let last = fields[nf - 1].trim();
    let has_lanes = nf >= 7 && looks_like_lanes(last);
    let lanes = if has_lanes {
        last.to_string()
    } else {
        String::new()
    };

    let base = if nf >= 6 {
        fields[3].trim().to_string()
    } else {
        String::new()
    };
    let format = if nf >= 6 {
        fields[4].trim().to_string()
    } else if nf == 5 {
        fields[3].trim().to_string()
    } else {
        String::new()
    };

    // The gate is every fixed column from `s` to `e` (1-based, inclusive), rejoined with
    // "|" — it is the one column that may itself contain pipes. `s` depends on how many
    // fixed columns precede it; `e` stops one short of the lanes column when one is present.
    let s1 = if nf >= 6 {
        6
    } else if nf == 5 {
        5
    } else {
        4
    };
    let e1 = if has_lanes { nf - 1 } else { nf };
    let gate = if s1 >= 1 && s1 <= e1 && e1 <= nf {
        fields[(s1 - 1)..e1].join("|").trim().to_string()
    } else {
        String::new()
    };

    Some(Row {
        name: name.to_string(),
        path,
        land,
        base,
        format,
        gate,
        lanes,
    })
}

/// `repo_field`/`repo_names`' shared row filter, over a whole map file. Order is preserved
/// (first-match-wins lookups, like awk's own `print; exit`, read the first element whose
/// name matches).
pub fn parse(text: &str) -> Vec<Row> {
    text.lines().filter_map(parse_row).collect()
}

/// The `[repo.<name>]` tables as map rows. [`Registry::from_env`] serves these only when no map
/// file exists. `gate` is retired from the schema, so that column is empty.
pub fn rows_from_toml(doc: &crate::SpiraToml) -> Vec<Row> {
    use crate::{LandMode, Lane};
    doc.repo
        .iter()
        .map(|(name, r)| Row {
            name: name.clone(),
            path: r.path.clone(),
            land: match r.mode {
                LandMode::Push => "push",
                LandMode::Pr => "pr",
                LandMode::Hold => "hold",
                LandMode::QueueForge => "queue.forge",
                LandMode::QueueLocal => "queue.local",
            }
            .to_string(),
            base: r.base.clone().unwrap_or_default(),
            format: r.format.clone().unwrap_or_default(),
            gate: String::new(),
            lanes: r
                .lanes
                .iter()
                .map(|l| match l {
                    Lane::Plan => "plan",
                    Lane::Incident => "incident",
                    Lane::Groom => "groom",
                    // literal-ok: the repo-map lane token, emitted verbatim
                    Lane::MimirSweep => "mimir-sweep",
                    Lane::Spike => "spike",
                    Lane::CzarTrigger => "czar-trigger",
                })
                .collect::<Vec<_>>()
                .join(","),
        })
        .collect()
}

const GENERATED_HEADER: &str =
    "# GENERATED from spira.toml [repo.*] by spira-config — do not edit; use spira-config repo set";
const IMPORT_VERB: &str = "spira-config repo import";

pub(crate) fn row_line(r: &Row) -> String {
    format!(
        "{} | {} | {} | {} | {} | | {}",
        r.name, r.path, r.land, r.base, r.format, r.lanes
    )
}

/// The repo-map that mirrors `doc`'s `[repo.*]` tables.
pub fn render_map(doc: &crate::SpiraToml) -> String {
    let rows = rows_from_toml(doc).iter().map(row_line).collect::<Vec<_>>();
    std::iter::once(GENERATED_HEADER.to_string())
        .chain(rows)
        .map(|l| l + "\n")
        .collect()
}

/// The repo-map path the registry reads for `env`, so a writer mirrors the file readers open.
pub fn map_path(env: BTreeMap<String, String>, home: &Path) -> Option<PathBuf> {
    registry_env(env, home)
        .get("SPIRA_REPO_MAP")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The repo registry file inside the config directory `dir`, for a caller that writes one without naming it.
pub fn map_path_at(dir: &Path) -> PathBuf {
    dir.join("repo-map")
}

/// [`map_path`] for this process.
pub fn process_map_path() -> Option<PathBuf> {
    map_path(
        std::env::vars().collect(),
        &crate::resolve::locate_home_for_process().unwrap_or_default(),
    )
}

/// A regenerated repo-map written beside its destination, not yet visible there.
pub struct Mirror {
    map: PathBuf,
    pending: crate::PendingWrite,
}

impl Mirror {
    pub fn commit(self) -> Result<(), String> {
        crate::atomic_write_commit(self.pending).map_err(|e| format!("{}: {e}", self.map.display()))
    }

    /// [`Mirror::commit`] after the config `file` was replaced: a map that cannot follow puts
    /// `old` back, so the two never disagree.
    pub fn commit_or_restore(self, file: &Path, old: &str) -> Result<(), String> {
        self.commit()
            .map_err(|e| match crate::write_atomic(file, old) {
                Ok(()) => format!("{e}; {} is restored, nothing changed", file.display()),
                Err(re) => format!(
                    "{e}; restoring {} failed ({re}), restore it from its backup",
                    file.display()
                ),
            })
    }
}

/// Everything that can refuse a mirror write, done before anything is replaced. `dropped` names
/// the tables this write removes, whose rows are meant to go. `None`: the file is current.
fn stage_map(
    doc: &crate::SpiraToml,
    map: &Path,
    dropped: &[String],
) -> Result<Option<Mirror>, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", map.display());
    let current = match std::fs::read_to_string(map) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(fail(e)),
    };
    let kept: Vec<Row> = parse(current.as_deref().unwrap_or_default())
        .into_iter()
        .filter(|r| !dropped.contains(&r.name))
        .collect();
    let unknown: Vec<&str> = kept
        .iter()
        .filter(|r| !doc.repo.contains_key(&r.name))
        .map(|r| r.name.as_str())
        .collect();
    let gated: Vec<&str> = kept
        .iter()
        .filter(|r| !r.gate.is_empty())
        .map(|r| r.name.as_str())
        .collect();
    let mut why = Vec::new();
    if !unknown.is_empty() {
        why.push(format!(
            "rows with no [repo.<name>] table: {}",
            unknown.join(", ")
        ));
    }
    if !gated.is_empty() {
        why.push(format!("rows with a gate column: {}", gated.join(", ")));
    }
    let text = render_map(doc);
    if parse(&text) != rows_from_toml(doc) {
        why.push("a [repo.*] value holds a pipe, a newline or surrounding space, which a row cannot carry".to_string());
    }
    if !why.is_empty() {
        return Err(format!(
            "refusing to write: the repo-map {} cannot be regenerated from [repo.*] ({}); move the rows into spira.toml with `{IMPORT_VERB}`",
            map.display(),
            why.join("; ")
        ));
    }
    if current.as_deref() == Some(text.as_str()) {
        return Ok(None);
    }
    crate::backup_existing(map).map_err(fail)?;
    let pending = crate::atomic_write_start(map, &text).map_err(fail)?;
    Ok(Some(Mirror {
        map: map.to_path_buf(),
        pending,
    }))
}

/// Regenerates `map` from `doc`'s `[repo.*]` tables, or refuses and writes nothing.
pub fn sync_map(doc: &crate::SpiraToml, map: &Path) -> Result<(), String> {
    stage_map(doc, map, &[])?.map_or(Ok(()), Mirror::commit)
}

/// The mirror a rewrite of config file `file` from `old` to `new` owes, staged. `None` when
/// `[repo.*]` is unchanged or no map is declared. A layer of `$SPIRA_TOML` is judged with its
/// sibling layers and mirrored to the map the registry reads; any other file is a config of its
/// own, mirrored to the map it declares unless that is the map in force.
pub fn stage_mirror(
    file: &Path,
    old: &str,
    new: &str,
    reg: Option<&crate::registry::Registry>,
) -> Result<Option<Mirror>, String> {
    let parse_doc = |text: &str| match reg {
        _ if text.trim().is_empty() => Ok(crate::SpiraToml::default()),
        Some(r) => crate::validate_with(text, r).map(|(d, _)| d),
        None => crate::validate(text),
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let spec = std::env::var(crate::process::TOML_ENV).unwrap_or_default();
    let layers: Vec<&str> = spec.split(':').filter(|p| !p.is_empty()).collect();
    let layer = layers
        .iter()
        .position(|p| canon(Path::new(p)) == canon(file));
    let effective = |text: &str| match layer {
        Some(at) if layers.len() > 1 => {
            let mut texts = crate::read_layers(&spec)?;
            texts[at].1 = text.to_string();
            let merged =
                toml::to_string(&crate::merge_texts(&texts)?).map_err(|e| e.to_string())?;
            parse_doc(&merged)
        }
        _ => parse_doc(text),
    };
    let new_doc = effective(new)?;
    // An old text that no longer validates declares nothing a write could drop.
    let old_doc = effective(old).unwrap_or_default();
    let tables = |d: &crate::SpiraToml| serde_json::to_value(&d.repo).map_err(|e| e.to_string());
    if tables(&old_doc)? == tables(&new_doc)? {
        return Ok(None);
    }
    let declared = || {
        let v = new_doc.spira.as_ref()?.0.get("repo_map")?.as_str()?;
        (!v.is_empty()).then(|| PathBuf::from(v))
    };
    let in_force = if layers.is_empty() {
        None
    } else {
        process_map_path()
    };
    let map = match layer {
        Some(_) => in_force.or_else(declared),
        None => declared().filter(|own| {
            let live = in_force.is_some_and(|m| canon(&m) == canon(own));
            if live {
                eprintln!("spira-config repos: {} is not the config in force; leaving the repo-map {} alone", file.display(), own.display());
            }
            !live
        }),
    };
    let Some(map) = map else {
        return Ok(None);
    };
    let dropped: Vec<String> = old_doc
        .repo
        .keys()
        .filter(|n| !new_doc.repo.contains_key(*n))
        .cloned()
        .collect();
    stage_map(&new_doc, &map, &dropped)
}

/// The one line a hand-edited map earns: which repositories it describes differently from
/// `[repo.*]`. Silent while some row has no table, which is a map not yet imported.
fn drift_line(map_rows: &[Row], doc: &crate::SpiraToml, map: &str, toml: &str) -> Option<String> {
    if !map_rows.iter().all(|r| doc.repo.contains_key(&r.name)) {
        return None;
    }
    let tables = rows_from_toml(doc);
    let differing: Vec<&str> = tables
        .iter()
        .filter(|t| {
            let rows: Vec<Row> = map_rows
                .iter()
                .filter(|r| r.name == t.name)
                .map(|r| Row {
                    gate: String::new(),
                    ..r.clone()
                })
                .collect();
            rows.as_slice() != std::slice::from_ref(*t)
        })
        .map(|t| t.name.as_str())
        .collect();
    (!differing.is_empty()).then(|| {
        format!(
            "spira-config repos: the repo-map {map} differs from [repo.*] in {toml} for {}; the map is generated, so move a hand edit into spira.toml with `{IMPORT_VERB}`",
            differing.join(", ")
        )
    })
}

/// `repo_field <name> <col>` — the first row named `name`'s column, or `""` when no row
/// matches (matching bash: not-found and found-but-blank are the same empty answer).
pub fn field(rows: &[Row], name: &str, col: Column) -> String {
    rows.iter()
        .find(|r| r.name == name)
        .map(|r| r.field(col).to_string())
        .unwrap_or_default()
}

/// `repo_names` — every valid row's name, in file order (duplicates included, exactly as
/// lib.sh's own `awk … print n` would emit one line per matching row).
pub fn names(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| r.name.clone()).collect()
}

/// `basename` of `p`, with any trailing slash stripped first — `${p%/}` then `basename`, the
/// same two-step lib.sh/conf.sh take rather than trusting a single call on a path that might
/// end in `/`.
fn basename(p: &str) -> String {
    Path::new(p.trim_end_matches('/'))
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `spira_home_repo` — the repo name a bead means when it names none. `env` is read
/// directly, matching the bash original's own direct reads of `$SPIRA_HOME_REPO`/
/// `$SPIRA_REPO`/`$SPIRA_HOME`: conf.sh (once cut over) exports `SPIRA_HOME_REPO` as its own
/// derived default, so the `basename` fallback below only fires for a process that never ran
/// conf.sh's resolution at all (a raw `lib.sh` source, or today's equivalent: this port asked
/// for neither of the per-copy facts and only reads them out of `env`, as
/// [`crate::resolve::resolve`] already does for `SPIRA_HOME`/`SPIRA_REPO`).
pub fn home_repo(env: &BTreeMap<String, String>, home: &Path) -> String {
    if let Some(v) = env.get("SPIRA_HOME_REPO") {
        if !v.is_empty() {
            return v.clone();
        }
    }
    let base = match env.get("SPIRA_REPO") {
        Some(r) if !r.is_empty() => r.as_str(),
        _ => home.to_str().unwrap_or(""),
    };
    basename(base)
}

/// Whether `$SPIRA_REPO` counts as a deliberate override of the home repo's path rather than
/// conf.sh's own derived value — `repo_root`/`repo_name_at`'s own test, lifted out so both
/// share it: `$SPIRA_REPO` is set AND it differs from `$SPIRA_REPO_DERIVED` (conf.sh's cached
/// `git rev-parse --show-toplevel` of `$SPIRA_HOME`, or its dirname fallback). An unset
/// `SPIRA_REPO_DERIVED` reads as `""`, same as bash's `${SPIRA_REPO_DERIVED:-}`.
fn repo_override(env: &BTreeMap<String, String>) -> Option<String> {
    let r = env.get("SPIRA_REPO").filter(|v| !v.is_empty())?;
    let derived = env
        .get("SPIRA_REPO_DERIVED")
        .map(String::as_str)
        .unwrap_or("");
    (r.as_str() != derived).then(|| r.clone())
}

/// The repo-map, resolved once per process — the in-process replacement for repeatedly
/// shelling to `repo_field`/`repo_root`/... (wave4-decomposition.md's own cost note: this
/// family is the single largest wall-clock win from moving in-process, since a pass can make
/// 20 or more seam calls into it). Built from the SAME inputs `resolve::resolve` takes
/// (`env`, `home`) plus the map file's own text, so a caller that already has a
/// `ResolveInput` in hand supplies the same `env`/`home` here.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    rows: Vec<Row>,
    home: String,
    root_override: Option<String>,
    map_present: bool,
    pub(crate) publish: BTreeMap<String, crate::PublishSection>,
    git: Option<PathBuf>,
}

impl Registry {
    /// TEST-ONLY. `env` here is read VERBATIM — no `registry_env` backfill, no resolve.
    /// Production code must never call this: conf.sh resolves `SPIRA_REPO_MAP`/
    /// `SPIRA_HOME_REPO`/`SPIRA_REPO`/`SPIRA_REPO_DERIVED` but exports NONE of them, so a
    /// process started by a unit (env = `SPIRA_RELEASE` + `PATH` only) or a bare shell
    /// sees none of them either, and a `Registry` built straight from that bare env has no
    /// map and no landref — every `land-local` refused in production (sp-z3eyk) before this
    /// was caught. [`Registry::from_env`] is the one production door onto a `Registry`; this
    /// stays `pub` only because tests across several crates build deterministic registries
    /// from explicit, already-complete env maps (no resolve wanted, no filesystem touched).
    /// `map_text` is `None` when `SPIRA_REPO_MAP` does not exist — "no map" is not a parse
    /// error (lib.sh: `[ -f "$SPIRA_REPO_MAP" ] || return 0/1`, depending on the caller; see
    /// [`Registry::map_present`]).
    #[doc(hidden)]
    pub fn new(map_text: Option<&str>, env: &BTreeMap<String, String>, home: &Path) -> Registry {
        Registry {
            rows: map_text.map(parse).unwrap_or_default(),
            home: home_repo(env, home),
            root_override: repo_override(env),
            map_present: map_text.is_some(),
            publish: BTreeMap::new(),
            git: None,
        }
    }

    /// Runs the landing-ref probes through this git program instead of the one on `PATH`.
    #[doc(hidden)]
    pub fn with_git(mut self, git: PathBuf) -> Registry {
        self.git = Some(git);
        self
    }

    /// The `[publish.<name>]` declarations, for a registry built outside [`Registry::from_env`].
    #[doc(hidden)]
    pub fn with_publish(mut self, publish: BTreeMap<String, crate::PublishSection>) -> Registry {
        self.publish = publish;
        self
    }

    /// THE production constructor (sp-k6lku, following through on sp-z3eyk's
    /// `registry_env`): fills `SPIRA_REPO_MAP`/`SPIRA_HOME_REPO`/`SPIRA_REPO`/
    /// `SPIRA_REPO_DERIVED` in-process via [`registry_env`] (itself built on
    /// [`crate::resolve::resolve_for_process`]) when `env` lacks them — which it always
    /// does for a bare process env, since conf.sh exports none of the four — then reads
    /// the map file and builds the `Registry` exactly as [`Registry::new`] would. A caller
    /// holding a genuine conf.sh-resolved snapshot (a bash subprocess that sourced
    /// lib.sh/conf.sh and read its own variables back, or another `resolve_for_process`
    /// answer already merged in) can pass that snapshot here too: `registry_env` leaves
    /// every key already present untouched, so this never re-resolves work already done.
    /// ONE way to get a registry — nothing outside this module calls `new` in production.
    pub fn from_env(env: BTreeMap<String, String>, home: &Path) -> Registry {
        Registry::from_registry_env(registry_env(env, home), home).0
    }

    /// The half of [`Registry::from_env`] that reads the files, over an `env` that
    /// [`registry_env`] has already filled: for a holder that must name them before they are read.
    /// The flag is false when a file that is there could not be read, so the registry stands in
    /// for what it holds and must not be kept.
    pub fn from_registry_env(env: BTreeMap<String, String>, home: &Path) -> (Registry, bool) {
        let map_read = env
            .get("SPIRA_REPO_MAP")
            .filter(|p| !p.is_empty())
            .map(std::fs::read_to_string);
        let map_failed =
            matches!(&map_read, Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound);
        let map_text = map_read.and_then(Result::ok);
        let doc = handed_doc(&env);
        let complete = !map_failed && doc.is_some();
        let publish = doc.as_ref().map(|d| d.publish.clone()).unwrap_or_default();
        if map_text.is_none() {
            if let Some(rows) = doc.as_ref().map(rows_from_toml) {
                let registry = Registry {
                    rows,
                    home: home_repo(&env, home),
                    root_override: repo_override(&env),
                    map_present: true,
                    publish,
                    git: None,
                };
                return (registry, complete);
            }
        }
        if let (Some(text), Some(doc)) = (&map_text, &doc) {
            let at = |k: &str| env.get(k).map(String::as_str).unwrap_or_default();
            if let Some(line) = drift_line(
                &parse(text),
                doc,
                at("SPIRA_REPO_MAP"),
                at(crate::process::TOML_ENV),
            ) {
                eprintln!("{line}");
            }
        }
        let registry = Registry::new(map_text.as_deref(), &env, home).with_publish(publish);
        (registry, complete)
    }

    /// [`Registry::from_env`] for a caller that needs the home repo as a git checkout. A
    /// release directory is not one: when neither `home` nor `env`'s `SPIRA_REPO` has a
    /// `.git`, the `SPIRA_REPO` is dropped so the home repo resolves to the map's own row (the
    /// harness checkout) instead of being overridden by the release.
    pub fn from_env_checkout(mut env: BTreeMap<String, String>, home: &Path) -> Registry {
        let repo_is_checkout = env
            .get("SPIRA_REPO")
            .filter(|r| !r.is_empty())
            .is_some_and(|r| Path::new(r).join(".git").exists());
        if !home.join(".git").exists() && !repo_is_checkout {
            env.remove("SPIRA_REPO");
        }
        Registry::from_env(env, home)
    }

    /// Whether `SPIRA_REPO_MAP` existed — `repo_field`-based lookups ([`Registry::field`],
    /// [`Registry::root`], [`Registry::gate`], [`Registry::format`], [`Registry::base`])
    /// refuse (bash: `return 1`) when it did not, even though a missing map and an empty map
    /// parse identically into no [`Row`]s. [`Registry::names`]/[`Registry::all`] do not
    /// consult this — `repo_names`/`spira_repos` succeed either way.
    pub fn map_present(&self) -> bool {
        self.map_present
    }

    /// Whether a `[publish.<name>]` block exists for `name`.
    pub fn publish_declared(&self, name: &str) -> bool {
        self.publish.contains_key(name)
    }

    /// `spira_home_repo`.
    pub fn home_repo(&self) -> &str {
        &self.home
    }

    /// `repo_field <name> <col>`. `None` when the map file itself was absent — distinct from
    /// "present but the name/column is blank", which is `Some("")`.
    pub fn field(&self, name: &str, col: Column) -> Option<String> {
        self.map_present.then(|| field(&self.rows, name, col))
    }

    /// `repo_names`.
    pub fn names(&self) -> Vec<String> {
        names(&self.rows)
    }

    /// `spira_repos` — the home repo first, always, then every other mapped name
    /// (`repo_names | grep -vx -- "$home"`: an exact-line exclusion, so a mapped row that
    /// happens to share the home repo's name is dropped rather than duplicated).
    pub fn all(&self) -> Vec<String> {
        let mut out = vec![self.home.clone()];
        out.extend(self.names().into_iter().filter(|n| n != &self.home));
        out
    }

    /// `repo_root <name>` — `name` defaults to the home repo when empty. `$SPIRA_REPO`
    /// answers directly, without consulting the map at all (or caring whether it is even
    /// present), exactly when it is a deliberate override of the home repo's path AND the
    /// resolved name is the home repo; every other name is a plain map lookup, and an unmapped
    /// name (or a missing map) is `None` — never a guessed default (lib.sh's own comment:
    /// "a default of the home checkout is precisely how another repository's bead gets
    /// 'fixed' in the home repo").
    /// Whether `name` resolves to a root that is a git checkout.
    pub fn has_checkout(&self, name: &str) -> bool {
        self.root(name)
            .is_some_and(|root| Path::new(&root).join(".git").exists())
    }

    pub fn root(&self, name: &str) -> Option<String> {
        let name = if name.is_empty() {
            self.home.clone()
        } else {
            name.to_string()
        };
        if name == self.home {
            if let Some(ov) = &self.root_override {
                return Some(ov.clone());
            }
        }
        self.field(&name, Column::Path).filter(|p| !p.is_empty())
    }

    /// `repo_land <name>` — `queue.forge` normalizes to `queue`; an unmapped name, a blank
    /// column, or an absent map all read as the same default, `push`. Unlike [`Registry::root`]
    /// this never refuses: lib.sh's own `repo_land` ignores `repo_field`'s exit status outright
    /// (the `$(...)` capture is unchecked), so a missing map behaves exactly like an unmapped
    /// name rather than an error.
    pub fn land(&self, name: &str) -> String {
        let m = if self.map_present {
            field(&self.rows, name, Column::Land)
        } else {
            Default::default()
        };
        match m.as_str() {
            "" => "push".to_string(),
            "queue.forge" => "queue".to_string(),
            other => other.to_string(),
        }
    }

    /// `repo_land_queued <name>` — a boolean reading of [`Registry::land`], not a refusal:
    /// `queue` and `queue.local` are both "yes", everything else (including unmapped) is "no".
    pub fn land_queued(&self, name: &str) -> bool {
        matches!(self.land(name).as_str(), "queue" | "queue.local")
    }

    /// True only for `queue.forge`: the forge's merge queue retires those branches itself,
    /// which `queue.local` does not.
    pub fn land_forge_queued(&self, name: &str) -> bool {
        self.land(name) == "queue"
    }

    /// `repo_gate <name>`.
    pub fn gate(&self, name: &str) -> Option<String> {
        self.field(name, Column::Gate)
    }

    /// `repo_format <name>`. Absence means do nothing — lib.sh's own comment: running a
    /// formatter a repository never asked for turns one bead's rebase into a diff nobody
    /// requested.
    pub fn format(&self, name: &str) -> Option<String> {
        self.field(name, Column::Format)
    }

    /// `repo_base <name>` — the raw declared base column. A caller wanting the ref to
    /// actually land on wants `spira_landref` (family W, a later bead), not this.
    pub fn base(&self, name: &str) -> Option<String> {
        self.field(name, Column::Base)
    }

    /// `repo_name_at <path>` — the reverse of [`Registry::root`]: the map name for a checkout
    /// path, or `None`. `path` is compared literally against the override and against each
    /// row's own `path` column — never canonicalized — matching lib.sh exactly: callers that
    /// need canonical identity want [`same_repo`] instead.
    pub fn name_at(&self, path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        if let Some(ov) = &self.root_override {
            if path == ov {
                return Some(self.home.clone());
            }
        }
        self.names()
            .into_iter()
            .find(|n| field(&self.rows, n, Column::Path) == path)
    }

    /// The name of the repository `path` is a checkout of, by [`same_repo`] identity.
    pub fn name_of_checkout(&self, path: &str) -> Option<String> {
        self.all()
            .into_iter()
            .find(|n| self.root(n).is_some_and(|r| same_repo(&r, path)))
    }
}

// ========================================================================================
// BASE REFS (wave4-decomposition.md row W, sp-o88bx "wave 4.12"): `spira_landref`,
// `ref_remote`, `ref_branch`, `qualify_base_ref`, `spira_landrefs`, `spira_publish_forge`.
// Ported from lib.sh's own essay (see its "THE BASE" comment, preserved there) — the
// rationale is reproduced only in brief here:
//
// Every branch this harness creates or lands is measured against the REMOTE-TRACKING ref of
// its repository's default branch, resolved per repository in this order, refusing rather
// than guessing when none of them answers: (1) the repo-map's declared `base` column —
// verified to exist, since shipping an unverified guess only moves the guess into the map;
// (2) `refs/remotes/origin/HEAD`, the remote's own default as already cached locally; (3)
// asking the remote once (`git remote set-head --auto`, which also WRITES the ref rung 2
// reads, so this is paid at most once per repository, not once per call) — reached only when
// there is exactly one remote, or a remote literally named `origin` among several, and
// refused outright when there is some other number of candidates; (4) a repository with NO
// remote at all falls back to its own current branch, since nothing can be stale against a
// remote that does not exist — this is the ONLY rung that ever reads a checkout's HEAD, and
// it is unreached whenever any remote exists at all, however rung 3 turns out.
//
// `main` is never assumed: three of a real seven-row repo-map had no `main` at all (their
// default was `master`), so guessing breaks worktree creation, CHECK 6's rebase and
// `gh pr create --base` all at once.
// ========================================================================================

/// `git -C <repo> remote` — every configured remote, one per line. A command git itself failed
/// reads as "no remotes"; one that was killed or did not run is an `Err` saying how.
pub(crate) fn git_remotes_told(repo: &str) -> Result<Vec<String>, String> {
    if let Some(names) = crate::git_refs::remotes(Path::new(repo)) {
        return Ok(names);
    }
    // batch-job: git history or network operation, as long as the repository is large
    remotes_answer(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .arg("remote")
            .counted()
            .output(),
    )
}

fn remotes_answer(out: std::io::Result<std::process::Output>) -> Result<Vec<String>, String> {
    use std::os::unix::process::ExitStatusExt;
    let out = out.map_err(|e| format!("git remote: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect());
    }
    let code = out.status.code().or(out.status.signal().map(|n| 128 + n));
    if crate::bounded::answered(code) {
        return Ok(Vec::new());
    }
    Err(format!(
        "git remote: {}",
        exit_words(code, &String::from_utf8_lossy(&out.stderr))
    ))
}

pub(crate) fn git_remotes(repo: &str) -> Vec<String> {
    git_remotes_told(repo).unwrap_or_default()
}

/// Runs `<program> -C <repo> <args>` under the call deadline.
pub(crate) type GitRun<'a> =
    dyn Fn(&Path, &str, &[&str]) -> std::io::Result<std::process::Output> + 'a;

pub(crate) fn run_git(
    program: &Path,
    repo: &str,
    args: &[&str],
) -> std::io::Result<std::process::Output> {
    crate::bounded::bounded(program)
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
}

/// Why a landing ref did not resolve; `unanswered` when it rests on a git call that was killed
/// or did not run, so the ref may well exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LandrefError {
    pub why: String,
    pub unanswered: bool,
}

impl LandrefError {
    fn answered(why: String) -> Self {
        LandrefError {
            why,
            unanswered: false,
        }
    }
}

/// `git rev-parse --verify -q <r>` — whether `r` resolves to an object in `repo`; the `Err` is
/// git's own words: its stderr, or how the call ended.
fn verify_ref_explained(run: &GitRun, git: &Path, repo: &str, r: &str) -> Result<(), LandrefError> {
    if matches!(
        crate::git_refs::read_ref_in(Path::new(repo), r),
        crate::git_refs::Ref::Sha(_)
    ) {
        return Ok(());
    }
    let out = run(git, repo, &["rev-parse", "--verify", "-q", r]).map_err(|e| LandrefError {
        why: format!("git did not run: {e}"),
        unanswered: true,
    })?;
    if out.status.success() {
        return Ok(());
    }
    Err(LandrefError {
        why: exit_words(out.status.code(), &String::from_utf8_lossy(&out.stderr)),
        unanswered: !crate::bounded::answered(out.status.code()),
    })
}

/// A failed git call in its own words, or how it ended when it had none.
fn exit_words(code: Option<i32>, stderr: &str) -> String {
    let err = stderr.trim();
    if err.is_empty() {
        return crate::bounded::how_it_ended(code, crate::bounded::CALL_TIMEOUT_SECS);
    }
    match code {
        Some(124) => format!("exit 124 (deadline): {err}"),
        Some(c) => format!("exit {c}: {err}"),
        None => format!("killed by a signal: {err}"),
    }
}

/// What [`landref_explained`] says when git answered that the declared ref `r` is not there.
pub fn missing_ref_reason(r: &str) -> String {
    format!("tried {r}: {}", exit_words(Some(1), ""))
}

fn verify_ref(repo: &str, r: &str) -> bool {
    verify_ref_explained(&run_git, Path::new("git"), repo, r).is_ok()
}

/// `spira_landref [repo-path-or-name]` -> the base ref, or `None` if unresolvable.
pub fn landref(reg: &Registry, arg: &str) -> Option<String> {
    landref_explained(reg, arg).ok()
}

/// [`landref`] with the reason: an `Err` names each ref tried and git's own exit status or
/// stderr, so a lock, a missing ref and a deadline read differently. `arg` containing a `/` is a
/// repository PATH; otherwise it is a NAME (empty meaning the home repo), resolved through `reg.root`.
pub fn landref_explained(reg: &Registry, arg: &str) -> Result<String, String> {
    landref_lookup(reg, arg, &run_git).map_err(|e| e.why)
}

pub(crate) fn landref_lookup(
    reg: &Registry,
    arg: &str,
    run: &GitRun,
) -> Result<String, LandrefError> {
    let mut name = String::new();
    let repo = if arg.contains('/') {
        arg.to_string()
    } else {
        name = if arg.is_empty() {
            reg.home_repo().to_string()
        } else {
            arg.to_string()
        };
        reg.root(&name)
            .ok_or_else(|| LandrefError::answered(format!("no repository named {name:?}")))?
    };
    if name.is_empty() {
        name = reg.name_at(&repo).unwrap_or_default();
    }
    // `[ -e "$repo/.git" ]` — exists, not is-dir: a worktree's `.git` is a file.
    if !Path::new(&repo).join(".git").exists() {
        return Err(LandrefError::answered(format!(
            "{repo} is not a git checkout"
        )));
    }
    let mut tried: Vec<String> = Vec::new();
    let unanswered = std::cell::Cell::new(false);
    // A read that was killed is named among what was tried: it may have held the answer.
    let lost: std::cell::RefCell<Vec<String>> = Default::default();
    let ask = |args: &[&str]| -> Option<std::process::Output> {
        let why = match run(Path::new("git"), &repo, args) {
            Ok(out) if crate::bounded::answered(out.status.code()) => {
                return out.status.success().then_some(out)
            }
            Ok(out) => exit_words(out.status.code(), &String::from_utf8_lossy(&out.stderr)),
            Err(e) => format!("git did not run: {e}"),
        };
        unanswered.set(true);
        lost.borrow_mut()
            .push(format!("git {}: {why}", args.join(" ")));
        None
    };
    let symbolic_ref = |r: &str| {
        let out = ask(&["symbolic-ref", "-q", "--short", r])?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let mut try_ref = |r: &str| match verify_ref_explained(
        run,
        reg.git.as_deref().unwrap_or(Path::new("git")),
        &repo,
        r,
    ) {
        Ok(()) => true,
        Err(e) => {
            unanswered.set(unanswered.get() || e.unanswered);
            tried.push(format!("{r}: {}", e.why));
            false
        }
    };
    let none = |mut tried: Vec<String>| {
        tried.extend(lost.borrow().iter().cloned());
        Err(LandrefError {
            why: if tried.is_empty() {
                "no ref to try".to_string()
            } else {
                format!("tried {}", tried.join("; "))
            },
            unanswered: unanswered.get(),
        })
    };

    // 1 — declared. A row with no `base` column, an unmapped name, or an absent map all read
    // as "" here, same as repo_field's own return convention.
    if !name.is_empty() {
        let r = reg.base(&name).unwrap_or_default();
        if !r.is_empty() {
            if try_ref(&r) {
                return Ok(r);
            }
            return none(tried);
        }
    }

    // 2 — the remote's own declared default, as cached locally.
    if let Some(r) = symbolic_ref("refs/remotes/origin/HEAD") {
        if try_ref(&r) {
            return Ok(r);
        }
    }

    // 3 — ask the remote once: `origin` if present, the lone remote if there is only one,
    // refused on any other count. Reaching this rung with any remote at all means rung 4 is
    // never consulted, win or lose — a checkout's HEAD is never trusted while a remote
    // exists.
    let remotes = git_remotes_told(&repo).map_err(|why| LandrefError {
        why,
        unanswered: true,
    })?;
    if !remotes.is_empty() {
        let remote = if remotes.iter().any(|r| r == "origin") {
            Some("origin".to_string())
        } else if remotes.len() == 1 {
            Some(remotes[0].clone())
        } else {
            None
        };
        if let Some(remote) = remote {
            if ask(&["remote", "set-head", &remote, "--auto"]).is_some() {
                if let Some(r) = symbolic_ref(&format!("refs/remotes/{remote}/HEAD")) {
                    if try_ref(&r) {
                        return Ok(r);
                    }
                }
            }
        }
        return none(tried);
    }

    // 4 — no remote at all: the repository's own current branch, the only rung that reads
    // a checkout's HEAD at all.
    if let Some(r) = symbolic_ref("HEAD") {
        if try_ref(&r) {
            return Ok(r);
        }
    }
    none(tried)
}

/// `ref_remote <ref> [repo]` -> the remote name before the first `/`, or `None` when `ref`
/// has no `/` at all, or (when `repo` is given) that prefix does not actually name one of
/// `repo`'s remotes — a `queue.local` row's ref like `local/main` is a local branch that
/// happens to contain a slash, not a remote-tracking one, and `repo` is what tells the two
/// apart. Without a repo (a caller that predates that distinction), the split is unconditional.
pub fn ref_remote(ref_: &str, repo: Option<&str>) -> Option<String> {
    let prefix = ref_.split_once('/')?.0.to_string();
    if let Some(repo) = repo {
        if !git_remotes(repo).iter().any(|r| r == &prefix) {
            return None;
        }
    }
    Some(prefix)
}

/// [`ref_remote`] against `repo`'s remotes, an `Err` when git could not be asked for them.
pub(crate) fn ref_remote_told(ref_: &str, repo: &str) -> Result<Option<String>, String> {
    let Some((prefix, _)) = ref_.split_once('/') else {
        return Ok(None);
    };
    Ok(git_remotes_told(repo)?
        .iter()
        .any(|r| r == prefix)
        .then(|| prefix.to_string()))
}

/// `ref_branch <ref>` -> everything after the first `/`, or `ref` unchanged when it has none.
pub fn ref_branch(ref_: &str) -> String {
    match ref_.split_once('/') {
        Some((_, rest)) => rest.to_string(),
        None => ref_.to_string(),
    }
}

/// `qualify_base_ref <ref> <repo>` -> the fully-qualified `refs/remotes/<remote>/<branch>`
/// when `ref` names one of `repo`'s remotes and that ref actually exists there, else `ref`
/// unchanged — a bare `origin/main` is ambiguous when `refs/heads/origin/main` also exists,
/// so a caller that has resolved a remote wants the qualified form to be unambiguous.
pub fn qualify_base_ref(ref_: &str, repo: &str) -> String {
    let Some(remote) = ref_remote(ref_, Some(repo)) else {
        return ref_.to_string();
    };
    let branch = ref_branch(ref_);
    let fq = format!("refs/remotes/{remote}/{branch}");
    if verify_ref(repo, &fq) {
        fq
    } else {
        ref_.to_string()
    }
}

/// `spira_landrefs <repo>` -> the land ref, plus its local counterpart when one exists. The
/// commit graph is read across BOTH because a commit can be on the local branch and not yet
/// pushed, or pushed and never pulled into this checkout.
pub fn landrefs(reg: &Registry, repo: &str) -> Option<(String, Option<String>)> {
    let base = landref(reg, repo)?;
    let lo = ref_branch(&base);
    let local = if lo != base && verify_ref(repo, &lo) {
        Some(lo)
    } else {
        None
    };
    Some((base, local))
}

/// `spira_publish_forge <name>` -> `(remote, branch)`, the forge target a `queue.local`
/// repository's publish queue fast-forwards on a green publish PR. Never `ref_remote` of the
/// land ref — under `queue.local` that ref is a bare local branch by design, so the forge
/// target must be named instead: the remote defaults to `origin`
/// (`SPIRA_PUBLISH_REMOTE`/per-repo `SPIRA_PUBLISH_REMOTE_<NAME>` override it); the branch
/// defaults to the land ref's own name with a leading `local/` stripped
/// (`SPIRA_PUBLISH_BRANCH_<NAME>` overrides that). `<NAME>` is `name` uppercased with `-`
/// mapped to `_` (bash: `tr 'a-z-' 'A-Z_'` — only lowercase letters and `-` are touched).
pub fn publish_forge(
    reg: &Registry,
    name: &str,
    env: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    let base = landref(reg, name)?;
    let key = publish_key(name);
    let remote = publish_remote(reg, name, env);
    if remote == NO_PUBLISH {
        return None;
    }
    let branch = env
        .get(&format!("SPIRA_PUBLISH_BRANCH_{key}"))
        .filter(|v| !v.is_empty())
        .cloned()
        .or_else(|| {
            reg.publish
                .get(name)
                .and_then(|p| p.branch.clone())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| base.strip_prefix("local/").unwrap_or(&base).to_string());
    if branch.is_empty() {
        return None;
    }
    Some((remote, branch))
}

/// How `name`'s green head reaches its publish remote: a forge PR unless `[publish.<name>] mode = "push"`.
pub fn publish_mode(reg: &Registry, name: &str) -> crate::PublishMode {
    reg.publish
        .get(name)
        .and_then(|p| p.mode)
        .unwrap_or_default()
}

/// The publish remote value that declares a repository publishes nowhere.
pub const NO_PUBLISH: &str = "none";

fn publish_key(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            'a'..='z' => c.to_ascii_uppercase(),
            '-' => '_',
            other => other,
        })
        .collect()
}

fn publish_remote(reg: &Registry, name: &str, env: &BTreeMap<String, String>) -> String {
    env.get(&format!("SPIRA_PUBLISH_REMOTE_{}", publish_key(name)))
        .filter(|v| !v.is_empty())
        .cloned()
        .or_else(|| {
            reg.publish
                .get(name)
                .and_then(|p| p.remote.clone())
                .filter(|v| !v.is_empty())
        })
        .or_else(|| {
            env.get("SPIRA_PUBLISH_REMOTE")
                .filter(|v| !v.is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "origin".to_string())
}

/// True when the repository is explicitly declared unpublished
/// (`[publish.<name>] remote = "none"`, or `SPIRA_PUBLISH_REMOTE_<NAME>=none`), as opposed to a
/// target that merely fails to resolve.
pub fn publishes_nowhere(reg: &Registry, name: &str, env: &BTreeMap<String, String>) -> bool {
    publish_remote(reg, name, env) == NO_PUBLISH
}

/// `_spira_gitstore <path>` — its shared git directory, canonicalized, or `None` when `path`
/// is not inside a git checkout at all. A checkout's root is read in-process; git is asked only
/// about a path with no `.git` of its own (below a root, or a bare store). `--git-common-dir` and not `--git-dir`: a worktree has
/// a private git dir and a shared common one, and only the shared one identifies the
/// repository (see [`same_repo`]'s own doc).
pub fn gitstore(path: &str) -> Option<PathBuf> {
    if Path::new(path).join(".git").exists() {
        let (_, common) = crate::git_refs::git_dirs(Path::new(path))?;
        return std::fs::canonicalize(common).ok();
    }
    let out = crate::bounded::bounded("git")
        .args(["-C", path, "rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let d = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if d.is_empty() {
        return None;
    }
    // bash: `cd "$path" && … && cd "$d" && pwd -P` — a relative git-common-dir resolves
    // against `path` (the directory bash was already in when it asked), never against the
    // process's own cwd.
    let full = if Path::new(&d).is_absolute() {
        PathBuf::from(&d)
    } else {
        Path::new(path).join(&d)
    };
    std::fs::canonicalize(&full).ok()
}

/// `spira_same_repo <a> <b>` — by object store, never by path string: a worktree and the
/// checkout it was cut from are one repository under two paths, and every dwarf works in a
/// worktree while the landing gate extracts one, so a string comparison calls the copy in
/// force "some other repository" and a fence keyed on it fires on every branch.
pub fn same_repo(a: &str, b: &str) -> bool {
    match (gitstore(a), gitstore(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// The document `env`'s `SPIRA_TOML` names, never the process's. It is judged by the release's
/// key registry whatever home the caller hands: that home may be any repository's checkout.
fn handed_doc(env: &BTreeMap<String, String>) -> Option<crate::SpiraToml> {
    named_doc(env)?
        .map_err(|e| eprintln!("spira-config repos: {e}"))
        .ok()
}

/// The document `env` names; `None` when it names none.
fn named_doc(env: &BTreeMap<String, String>) -> Option<Result<crate::SpiraToml, String>> {
    let spec = env
        .get(crate::process::TOML_ENV)
        .filter(|s| !s.is_empty())?;
    let loaded = match crate::locate::locate_spec(Some(spec)) {
        crate::locate::LocateOutcome::Found(p) => crate::load(&p),
        crate::locate::LocateOutcome::NotFound { tried } => Err(format!("not a file: {tried:?}")),
    };
    Some(loaded.map_err(|e| format!("cannot read the repo registry's config {spec}: {e}")))
}

/// `[repo.<name>] existing_issues` in the document the registry built from `env` reads.
pub fn existing_issues_of(
    env: BTreeMap<String, String>,
    home: &Path,
    name: &str,
) -> Result<Option<crate::ExistingIssues>, String> {
    let env = registry_env(env, home);
    let doc = named_doc(&env).ok_or("cannot read the repo registry: no config is named")??;
    crate::repo_existing_issues(&doc, name)
}

/// The registry's inputs — `SPIRA_REPO_MAP`, `SPIRA_HOME_REPO`, `SPIRA_REPO`,
/// `SPIRA_REPO_DERIVED` — filled in when this process's environment lacks them. conf.sh
/// resolves all four but exports none, and a binary run from a unit or a shell that never
/// sourced it (queue, first), so reading the bare environment found no map, no `spira` row, and no landing
/// ref: every land-local refused (sp-z3eyk). Resolve them in-process exactly as conf.sh
/// would; a key the environment already sets wins, and a failed resolve leaves the
/// environment as it was, so the lookup still refuses rather than guessing.
///
/// `SPIRA_REPO_DERIVED` is the one exception to "the environment already sets wins"
/// (sp-8bhnr, LOOP-STOPPING): it is a pure filesystem fact about THIS process's own
/// `home` (`derive_repo_filesystem`'s `git rev-parse --show-toplevel` of `home`, or its
/// parent) — never a caller's to set, and never safe to inherit across a process
/// boundary. CHECK6's own dispatch (`sentinel/src/dispatch.rs`) forwards ITS OWN resolved
/// `SPIRA_REPO`/`SPIRA_REPO_MAP`/`SPIRA_HOME_REPO` into the landing-pass worker it starts,
/// correct for SENTINEL's own `home` (a release's bundled, non-checkout `spira/`, so
/// `SPIRA_REPO` derives to the release ROOT) — but it does not also forward
/// `SPIRA_REPO_DERIVED`. Before this fix, [`repo_override`] read that asymmetry (a
/// forwarded `SPIRA_REPO` with no `SPIRA_REPO_DERIVED` alongside it) as THIS process's own
/// deliberate override and returned the release root for the home repo outright,
/// bypassing the repo-map's real row entirely — the home repo 'spira' resolved to the
/// release directory instead of its configured checkout, and every closed bead's
/// landing record pruned next, reading "no branch" from a registry that could not look.
/// Recomputing it fresh, always, from THIS process's own `home` is the same
/// law-a-binary-resolves-the-config-it-reads fix sp-hh599 made for spira-claim's own
/// `rune_home`: a derived fact is resolved in-process, never trusted from the
/// environment. When `home` genuinely matches what forwarded it (the ordinary case: a
/// unit's own worker, not a dispatcher's borrowed context), the freshly-derived value
/// equals the forwarded one and nothing changes.
pub fn registry_env(
    mut env: std::collections::BTreeMap<String, String>,
    home: &std::path::Path,
) -> std::collections::BTreeMap<String, String> {
    // The registered keys come from the one source of config, never the environment: drop
    // any inherited copy so the resolve below is what answers (per Ryan 2026-10-05).
    for k in ["SPIRA_REPO_MAP", "SPIRA_HOME_REPO"] {
        env.remove(k);
    }
    // The config is the one $SPIRA_TOML names. A caller that hands over a map of its own
    // resolved values (gate's) rather than its environment does not carry it; it is this
    // same process's SPIRA_TOML either way — one file, not a second source.
    if env.get("SPIRA_TOML").is_none_or(|v| v.is_empty()) {
        if let Ok(t) = std::env::var("SPIRA_TOML") {
            env.insert("SPIRA_TOML".to_string(), t);
        }
    }
    env.insert(
        "SPIRA_REPO_DERIVED".to_string(),
        crate::resolve::derive_repo_filesystem(home)
            .to_string_lossy()
            .into_owned(),
    );
    const KEYS: [&str; 4] = [
        "SPIRA_REPO_MAP",
        "SPIRA_HOME_REPO",
        "SPIRA_REPO",
        "SPIRA_REPO_DERIVED",
    ];
    if KEYS
        .iter()
        .all(|k| env.get(*k).is_some_and(|v| !v.is_empty()))
    {
        return env;
    }
    // sp-mz7dn ("wave 4.8") gave every crate a proper, one-call way to do this —
    // `resolve_for_process`, with `derive_home_repo` for the `repo` it needs — so this no
    // longer hand-rolls its own locate/load/resolve (and no longer falls back to
    // `home.parent()` for `repo`, which guessed wrong wherever `home` was not a direct
    // child of the checkout root; `derive_repo_filesystem`'s `git rev-parse
    // --show-toplevel` is the correct derivation conf.sh itself uses).
    let repo = env
        .get("SPIRA_REPO")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::resolve::derive_home_repo(home, &env));
    let resolved = crate::resolve::resolve_for_process(home, &repo, &env);
    if let Err(e) = &resolved {
        // Never silent: a registry that cannot resolve its declared keys says why, and every
        // lookup below then refuses for want of a map.
        eprintln!("spira-config repos: cannot resolve the repo registry's config: {e}");
    }
    if let Ok(r) = resolved {
        for k in KEYS {
            if env.get(k).is_none_or(|v| v.is_empty()) && !r.get(k).is_empty() {
                env.insert(k.to_string(), r.get(k).to_string());
            }
        }
    }
    env
}

/// The checkout `repo` has in the repo map file `repo_map`.
pub fn root_in_map(repo_map: &Path, repo: &str) -> Result<String, String> {
    let text =
        std::fs::read_to_string(repo_map).map_err(|e| format!("{}: {e}", repo_map.display()))?;
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), repo.to_string())]);
    Registry::new(Some(&text), &env, Path::new("/"))
        .root(repo)
        .ok_or_else(|| format!("repo map has no checkout for {repo}"))
}

#[cfg(test)]
mod tests;
