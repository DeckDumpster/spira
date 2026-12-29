//! spira-config — the typed schema behind `spira.toml`.
//!
//! One document, three kinds of table: `[spira]` (host-wide keys), `[repo.<name>]` (a
//! checkout the harness may work in) and `[persona.<name>]` (a dwarf's rune, cut down to
//! the fields the harness itself reads rather than a persona's prose). Every struct here
//! carries `deny_unknown_fields`, so a typo is a hard error instead of a setting nobody is
//! reading — the same failure mode `spira.conf`'s own allowlist exists to catch, now
//! enforced by the type system instead of a hand-maintained string.
//!
//! `[spira]` covers the keys a real install actually sets, not every key `conf.sh` allows —
//! conf.sh's own allowlist runs past 200, most of them derived defaults nothing overrides.
//! Widening this table is scoped to the cutover bead, where each consumer's own reads say
//! which of the rest still need a home.

/// The directory under a worktree that holds harness-owned runtime state.
#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub const RUNTIME_DIR: &str = ".runtime";
/// The name prefix of a session's scratch directory under [`RUNTIME_DIR`]; the pid follows.
pub const SESSION_TMP_PREFIX: &str = "session-tmp-";

/// A product's brief, read at its repository's landing ref.
pub const BRIEF_PATH: &str = ".spira/product.md";

/// Where the scheduler writes the one document the cockpit ops panel and Loom render, under the
/// user runtime directory (memory-backed).
pub fn cockpit_view_dir(runtime_dir: &std::path::Path) -> std::path::PathBuf {
    runtime_dir.join("spira-cockpit")
}

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod amendment;
pub mod batcher_condition;
mod retired_keys;
pub use retired_keys::RETIRED_SPIRA_KEYS;
pub mod admission;
pub mod bounded;
pub mod branch_key;
pub mod broker;
pub mod build;
pub mod build_dir;
pub mod cargo_layout;
pub mod carried_stops;
pub mod check_policy;
pub mod cite;
pub mod claude_channel;
pub mod claude_signin;
pub mod claude_usage;
pub mod cockpit_hooks;
pub mod compile_clock;
pub mod concierge_record;
pub mod config_delta;
pub mod container_backend;
pub mod containment;
pub mod convert;
pub mod cut_hold;
pub mod dangling_links;
pub mod delta;
pub mod deps;
pub mod dirty_checkout;
pub mod edges;
pub mod ejection;
pub mod env_bootstrap;
pub mod escalation;
pub mod eval;
pub mod fact_kind;
mod file_access;
pub mod foreign_cache;
pub mod funnel;
pub mod gate_death;
pub mod gate_owned;
pub mod gate_source;
pub mod git_lock;
pub mod git_refs;
pub mod history;
pub mod hold_diagnosis;
pub mod holds;
pub mod host_disk;
pub mod host_slot;
pub mod hostaddr;
pub mod init;
pub mod input_hash;
pub mod legacy_map;
pub mod local_pass;
pub mod locate;
pub mod mark;
pub mod outside;
mod test_daemon;
pub mod tool_usage;
pub mod toolbox;
pub use nonwork_pure as nonwork;
pub mod kept_suspects;
pub mod launch;
pub mod overrides;
pub mod pass_fixtures;
pub mod pin;
pub mod process;
pub mod proof;
pub mod reach;
pub mod rebase_check;
pub mod recipe;
pub mod red_at;
pub mod red_pass;
pub mod red_set_record;
pub mod red_tip_record;
pub mod redact;
pub mod registry;
pub mod release_env;
pub mod release_skew;
pub mod rename;
pub mod repo_admin;
pub mod repo_own;
pub mod repo_policy;
pub mod repos;
pub mod resolve;
pub mod resolve_alarm;
pub mod restart_bound;
pub mod results_retention;
pub mod retire;
pub mod room;
pub mod round_ended;
pub mod round_executor;
pub mod round_reads;
pub mod round_step;
pub mod rune_file;
pub mod runes;
pub mod sandbox_probe;
pub mod scheduler_link;
pub mod scoped_stop;
pub mod scratch;
pub mod scratch_tree;
pub mod seed_landing;
pub mod send_back;
pub mod sendback;
pub mod session;
pub mod session_containers;
pub mod shares;
pub mod stack_conflict;
pub mod start_refusal;
pub mod sub;
pub mod suite_header;
pub mod target;
pub mod test_review_ledger;
pub mod testenv_network;
pub mod testenv_security;
pub mod ticked;
pub mod unit;
pub mod unit_tier;
pub mod verbs;
pub mod vtime;
pub mod writers;

pub use locate::LocateOutcome;

/// The one filename this schema's document is ever named on disk — every path-resolution
/// function below builds on this instead of a caller spelling `"spira.toml"` itself.
pub const FILE_NAME: &str = "spira.toml";

/// `dir/spira.toml`, if it is a file — the check a per-checkout caller (`spira-lc`'s
/// migration detector) uses instead of naming the file itself.
pub fn find_under(dir: &Path) -> Option<PathBuf> {
    let p = dir.join(FILE_NAME);
    p.is_file().then_some(p)
}

/// `dir/spira.toml`, named but not necessarily present — for a writer at a root other than
/// this process's own (`install`'s cross-checkout instance seed, sp-31dm0), which must
/// resolve the path without naming it itself (config-fence: only spira-config names
/// `spira.toml` or `repo-map`).
pub fn toml_path_at(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// The search a host-wide reader with no explicit path resolves one from: `explicit` if
/// given (a caller's own `--config`/`$SPIRA_TOML` precedence), else `$SPIRA_TOML` (exclusive —
/// a pinned path that is not a file means "no config", not "keep looking"), else
/// `$XDG_CONFIG_HOME/spira/spira.toml` (`$HOME/.config` when `XDG_CONFIG_HOME` is unset), else
/// `/etc/spira/spira.toml` — first of these that exists. The one search order every host-wide
/// reader shares, so two daemons can never disagree about which file is in
/// force on the same host, and the same search `conf.sh`'s `spira_toml_file` runs (sp-hconl;
/// **no `$SPIRA_REPO` tier** — removed from bash by sp-9hwim, "the running system must not
/// read [from beside the checkout] at all"; this function still offered one until this bead).
///
/// `None` collapses every reason nothing resolved (truly absent, or only a legacy
/// `spira.conf`) into the one answer every existing caller already treats as "use derived
/// defaults" — see [`locate::locate`] for the richer [`LocateOutcome`] a diagnostic needs.
pub fn discover(explicit: Option<PathBuf>) -> Option<PathBuf> {
    locate::locate(explicit).found()
}

/// Reads and [`validate`]s the document at `path` — the one place a caller turns a resolved
/// path into a [`SpiraToml`], instead of pairing its own `fs::read_to_string` with `validate`.
/// Parse a TOML document that is not spira.toml (a repository's own declaration).
pub fn parse_foreign<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|e| e.to_string())
}

pub fn load(path: &Path) -> Result<SpiraToml, String> {
    load_layered(&path.to_string_lossy()).map(|(doc, _)| doc)
}

/// Refuses an added value that names a host path through a `placeholder` segment: a delta is
/// written without knowing the host, so such a path is right on none.
pub fn placeholder_paths<'a>(
    added: impl Iterator<Item = (&'a str, &'a toml::Value)>,
) -> Result<(), String> {
    for (k, v) in added {
        if let Some(s) = v.as_str().filter(|s| {
            s.starts_with('/')
                && s.split('/')
                    .any(|seg| seg.eq_ignore_ascii_case("placeholder"))
        }) {
            return Err(format!("{k} = {s:?} is a placeholder path; omit the key so its registry default derives from the install's own roots"));
        }
    }
    Ok(())
}

/// The part of a `config-delta.toml` written in `spira.toml`'s own shape: every top-level table
/// but `renamed`. `removed` and `renamed` are the two things a merge cannot say.
pub fn delta_added(text: &str) -> Result<toml::map::Map<String, toml::Value>, String> {
    let toml::Value::Table(top) = text.parse::<toml::Value>().map_err(|e| e.to_string())? else {
        return Err("not a TOML table".into());
    };
    let mut added = toml::map::Map::new();
    for (k, v) in top {
        match (k.as_str(), v) {
            ("removed", _) | ("renamed", _) | ("removed_tasks", _) => {}
            ("added", _) => return Err("[added] is gone: write the keys under their spira.toml tables, e.g. [spira] new_key = 300".into()),
            (_, toml::Value::Table(t)) => {
                added.insert(k, toml::Value::Table(t));
            }
            (other, _) => return Err(format!("unknown or mistyped entry {other:?}: only `removed`, `renamed` and spira.toml tables are allowed")),
        }
    }
    Ok(added)
}

/// The dotted path and value of every leaf under `t`.
pub fn leaf_paths(t: &toml::map::Map<String, toml::Value>) -> Vec<(String, toml::Value)> {
    fn walk(
        prefix: &str,
        t: &toml::map::Map<String, toml::Value>,
        out: &mut Vec<(String, toml::Value)>,
    ) {
        for (k, v) in t {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            match v {
                toml::Value::Table(inner) => walk(&path, inner, out),
                v => out.push((path, v.clone())),
            }
        }
    }
    let mut out = Vec::new();
    walk("", t, &mut out);
    out
}

/// Loads `added` merged over `<home>/testlib/complete.toml` with the typed loader and the
/// registry of `<home>`: a value the key's type refuses is an error naming the key.
pub fn check_delta(home: &Path, added: &toml::map::Map<String, toml::Value>) -> Result<(), String> {
    let fixture = home.join("testlib/complete.toml");
    let text =
        std::fs::read_to_string(&fixture).map_err(|e| format!("{}: {e}", fixture.display()))?;
    let toml::Value::Table(mut merged) = text
        .parse::<toml::Value>()
        .map_err(|e| format!("{}: {e}", fixture.display()))?
    else {
        return Err(format!("{}: not a TOML table", fixture.display()));
    };
    union_into(&mut merged, added.clone());
    validate_value(toml::Value::Table(merged), &registry::Registry::load(home)?).map(|_| ())
}

/// `(added, removed)` key paths a `config-delta.toml` declares: the leaves of its
/// `spira.toml`-shaped tables and the `removed` array.
pub fn parse_config_delta(text: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let v: toml::Value = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let leaves = leaf_paths(&delta_added(text)?);
    placeholder_paths(leaves.iter().map(|(k, v)| (k.as_str(), v)))?;
    let added = leaves.into_iter().map(|(k, _)| k).collect();
    let removed = v
        .get("removed")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok((added, removed))
}

/// [`load`] plus its warnings.
pub fn load_with_warnings(path: &Path) -> Result<(SpiraToml, Vec<String>), String> {
    load_layered(&path.to_string_lossy())
}

/// [`load_with_warnings`] plus [`file_strict_refusals`], over the config in force, layers and all.
pub fn load_strict(path: &Path) -> Result<(SpiraToml, Vec<String>), String> {
    let (doc, warnings) = load_with_warnings(path)?;
    let refusals = file_strict_refusals(path, &doc);
    if !refusals.is_empty() {
        return Err(refusals.join("; "));
    }
    Ok((doc, warnings))
}

/// Every strict refusal of a loaded config, one per rule: [`require_id_prefix`] and the persona
/// roster rules, the latter judged on the layers merged, so a model in one layer satisfies a
/// roster in another.
pub fn file_strict_refusals(path: &Path, doc: &SpiraToml) -> Vec<String> {
    let mut refusals: Vec<String> = require_id_prefix(doc).err().into_iter().collect();
    match merge_layers(&path.to_string_lossy()) {
        Ok(root) => {
            let root = toml::Value::Table(root);
            refusals.extend(require_roster_covers_partitions(&root).err());
            refusals.extend(require_roster_declares_models(&root).err());
            refusals.extend(require_listed_tools_read_usage(&root).err());
        }
        Err(e) => refusals.push(e),
    }
    refusals
}

static DOCUMENTS_VALIDATED: AtomicUsize = AtomicUsize::new(0);

/// A document's layers as `(path, text)`.
type Layers = Vec<(String, String)>;
/// A document that passed validation, with its warnings.
type Valid = (SpiraToml, Vec<String>);

/// The last valid document, beside the layers it came from.
static LAST_VALIDATED: Mutex<Option<(Layers, Valid)>> = Mutex::new(None);

/// Config documents this process has run through the schema.
pub fn documents_validated() -> usize {
    DOCUMENTS_VALIDATED.load(Ordering::Relaxed)
}

/// THE ONE SOURCE, LAYERED (per Ryan 2026-10-05): `spec` is one file, or a `:`-separated list.
/// The first is the complete base; each later file overrides only the keys it declares. Each
/// layer is parsed once; the layers' tables are unioned key by key (a later layer's leaf
/// replaces the earlier one, nested tables merge); the result is validated once. Every listed
/// file must exist. Callers never see layers — they get one [`SpiraToml`].
fn load_layered(spec: &str) -> Result<(SpiraToml, Vec<String>), String> {
    let layers = read_layers(spec)?;
    // Before LAST_VALIDATED: a test's first load waits on the environment lock, and a test
    // holding that lock may be waiting on this one.
    let registry = registry::for_process();
    // Keyed on the bytes, so a rewrite is always seen; a refusal is never kept. The other input,
    // the registry, is pinned for the life of the process.
    let mut last = LAST_VALIDATED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, kept)) = last.as_ref().filter(|(of, _)| *of == layers) {
        return Ok(kept.clone());
    }
    let merged = merge_texts(&layers)?;
    DOCUMENTS_VALIDATED.fetch_add(1, Ordering::Relaxed);
    let valid = validate_value(toml::Value::Table(merged), registry?)
        .map_err(|e| format!("{spec}: {e}"))?;
    *last = Some((layers, valid.clone()));
    Ok(valid)
}

/// [`load_with_warnings`] checked against `registry`, never the process's own.
pub fn load_against(path: &Path, registry: &registry::Registry) -> Result<SpiraToml, String> {
    let spec = path.to_string_lossy();
    let merged = merge_layers(&spec)?;
    DOCUMENTS_VALIDATED.fetch_add(1, Ordering::Relaxed);
    validate_value(toml::Value::Table(merged), registry)
        .map(|(doc, _)| doc)
        .map_err(|e| format!("{spec}: {e}"))
}

/// The layers `spec` names, read and merged, and nothing else: no schema, no registry.
pub fn merge_layers(spec: &str) -> Result<toml::map::Map<String, toml::Value>, String> {
    merge_texts(&read_layers(spec)?)
}

/// Each layer `spec` names, as `(path, text)`.
fn read_layers(spec: &str) -> Result<Vec<(String, String)>, String> {
    let layers = spec
        .split(':')
        .filter(|p| !p.is_empty())
        .map(|p| {
            registry::read_counted(Path::new(p))
                .map(|text| (p.to_string(), text))
                .map_err(|e| format!("{p}: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if layers.is_empty() {
        return Err("no config file named".to_string());
    }
    Ok(layers)
}

fn merge_texts(layers: &[(String, String)]) -> Result<toml::map::Map<String, toml::Value>, String> {
    let mut merged = toml::map::Map::new();
    for (p, text) in layers {
        let toml::Value::Table(layer) = text
            .parse::<toml::Value>()
            .map_err(|e| format!("{p}: {e}"))?
        else {
            return Err(format!("{p}: not a TOML table"));
        };
        union_into(&mut merged, layer);
    }
    Ok(merged)
}

/// `over`'s keys into `base`: a nested table merges, anything else replaces.
fn union_into(
    base: &mut toml::map::Map<String, toml::Value>,
    over: toml::map::Map<String, toml::Value>,
) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => union_into(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

/// The one variable a launcher builds PATH from (brain `runtime-is-a-release-2026-09-29`):
/// the root of the release the running system executes — `spira-releases/<sha>`, and until
/// the release deploy lands (sp-gkfg1) the harness checkout's root, which has `bin/` and
/// `spira/` in the same places.
pub const RELEASE_ENV: &str = spira_provider_sdk::env_names::RELEASE;
/// The checkout a program works from: an identity fact of the caller's, never a config key.
pub const REPO_ENV: &str = "SPIRA_REPO";
/// `1` in the Concierge's session, and set nowhere else.
pub const CONCIERGE_ENV: &str = "SPIRA_CONCIERGE";

/// The system directories every launcher's PATH ends with (the release's name-clash rule
/// checks these, `release::SYSTEM_DIRS`).
pub const SYSTEM_PATH: &str = system_paths::SYSTEM_PATH;

/// The launcher's PATH, set outright — never appended to an inherited one (sp-31gtu):
/// `<release>/bin:<release>/spira:/usr/local/bin:/usr/bin:/bin`.
pub fn release_path(release: &str) -> String {
    format!("{release}/bin:{release}/spira:{SYSTEM_PATH}")
}

/// [`release_path`] of `$SPIRA_RELEASE`, or the refusal naming it: unset (or empty) is a hard
/// failure, never a fallback to an inherited PATH.
pub fn release_path_from_env(value: Option<&str>) -> Result<String, String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(r) => Ok(release_path(r.trim_end_matches('/'))),
        None => Err(format!(
            "{RELEASE_ENV} is not set — the launcher sets it to the release the running system executes, and PATH is built from it; there is no fallback"
        )),
    }
}

/// A single colon-separated segment of `tail` (sp-c7b85's fix to sp-31gtu's launcher PATH,
/// which carried the release and the system directories but never the box's own —
/// `spira.path` — so a Rust binary launched directly by a unit, rather than through
/// `conf.sh`, resolved `bd`/`claude`/`dolt`/`gh`/`cargo` by bare name against nothing) that
/// resolves inside a release (any path with a `spira-releases` component) or inside a
/// checkout (a directory that is, or is enclosed by, one tracking `.git`) — the two shapes
/// "ABSOLUTELY ZERO ambiguity about which binaries to use" (runtime-is-a-release) exists to
/// rule out. `None` when the segment is neither.
fn tail_segment_refusal(seg: &str) -> Option<String> {
    let p = Path::new(seg);
    if p.components().any(|c| c.as_os_str() == "spira-releases") {
        return Some(format!(
            "spira.path entry {seg:?} is inside spira-releases — a launcher's PATH tail may name only the box's own tool directories, never a release"
        ));
    }
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c.join(".git").exists() {
            return Some(format!(
                "spira.path entry {seg:?} is inside a checkout ({} tracks .git) — a launcher's PATH tail may name only the box's own tool directories, never a checkout",
                c.display()
            ));
        }
        cur = c.parent();
    }
    None
}

/// Where install builds the pinned tool environment (`nix build .#spira-env`), under `$HOME`.
pub const SPIRA_ENV_REL: &str = ".local/lib/spira-env";
/// The spira-env the last rebuild replaced, rooted so the garbage collection install starts keeps it for rollback.
pub const SPIRA_ENV_PREV_REL: &str = ".local/lib/spira-env.prev";

/// The stamp beside the env, under `$HOME`: the [`flake_digest`] of the release it was built from.
pub const SPIRA_ENV_SOURCE_REL: &str = ".local/lib/spira-env.source";

/// Hex sha256 of the release's `flake.nix` followed by its `flake.lock`: what the env builder
/// stamps and `doctor` compares, so it lives where both can reach it.
pub fn flake_digest(release_root: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for name in ["flake.nix", "flake.lock"] {
        let path = release_root.join(name);
        h.update(std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// The `bin/` of the pinned tool environment for `home` — what unit PATHs put ahead of the
/// hand-installed directories.
pub fn spira_env_bin(home: &str) -> String {
    format!("{}/{SPIRA_ENV_REL}/bin", home.trim_end_matches('/'))
}

/// Every colon-separated entry of `tail` that [`tail_segment_refusal`] flags, in order — the
/// pure check [`release_path_with_tail`] applies before it will append anything.
pub fn tail_refusals(tail: &str) -> Vec<String> {
    tail.split(':')
        .filter(|s| !s.is_empty())
        .filter_map(tail_segment_refusal)
        .collect()
}

/// [`release_path`] plus the box's own tool-directory tail (`spira.path`: `~/.local/bin` for
/// `bd`, `dolt`, `gh`, `claude` and `duckdb`, `~/.cargo/bin` for a dwarf's `cargo test`),
/// appended after the system directories — never before them, so a bare Spira tool name still
/// means only the release's own copy (sp-c7b85, amending sp-31gtu's rendering, which omitted
/// this tail for every launcher that invokes a Rust binary directly instead of sourcing
/// `conf.sh`, whose own PATH-append already carried it). An empty tail changes nothing.
/// Refuses, naming the offending entry, when [`tail_refusals`] finds one.
pub fn release_path_with_tail(release: &str, tail: &str) -> Result<String, String> {
    append_tail(release_path(release), tail)
}

/// The PATH every unit template renders:
/// `<release>/bin:<release>/spira:<env_bin>:<system dirs>[:<tail>]`. An empty `env_bin` has no
/// entry. Refuses a tail as [`release_path_with_tail`] does.
pub fn release_path_with_env_and_tail(
    release: &str,
    env_bin: &str,
    tail: &str,
) -> Result<String, String> {
    let env = if env_bin.is_empty() {
        String::new()
    } else {
        format!("{env_bin}:")
    };
    append_tail(
        format!("{release}/bin:{release}/spira:{env}{SYSTEM_PATH}"),
        tail,
    )
}

fn append_tail(base: String, tail: &str) -> Result<String, String> {
    let tail = tail.trim();
    if tail.is_empty() {
        return Ok(base);
    }
    let refusals = tail_refusals(tail);
    if !refusals.is_empty() {
        return Err(refusals.join("; "));
    }
    Ok(format!("{base}:{tail}"))
}

/// The retired lifecycle switch (sp-v62vn): the lifecycle machine is the only mode, so
/// neither this environment variable nor `spira.lifecycle_enforce` selects anything. Both are
/// still READ, for one purpose — a value saying off is refused by name rather than silently
/// ignored ([`lifecycle_switch_refusal`]), since a box that believes it runs off would be
/// wrong about every decision it makes.
pub const LIFECYCLE_ENFORCE_ENV: &str = "SPIRA_LIFECYCLE_ENFORCE";

/// Whether a value of the retired switch says on (`1`/`true`, the only spellings the old
/// resolution rule accepted as on).
fn lifecycle_switch_says_on(v: &str) -> bool {
    matches!(v.trim(), "1" | "true")
}

/// The refusal for a retired lifecycle switch that says off — `who` names where the value was
/// read (`$SPIRA_LIFECYCLE_ENFORCE`, `spira.lifecycle_enforce`, `spira.conf`) — naming the
/// exit (law-a-refusal-names-its-exit).
pub fn lifecycle_switch_refusal(who: &str, value: &str) -> String {
    format!(
        "{who} = {value:?} is refused: lifecycle_enforce is retired (sp-v62vn) and the lifecycle \
         machine is the only mode, so there is no off. Exit: remove it (unset the variable, or \
         delete the key from the config document); a fixture that needs bead state seeds \
         lifecycle rows instead (spira/testlib/lc-fixture.sh)"
    )
}

/// `$SPIRA_LIFECYCLE_ENFORCE` as `env_value` holds it: `Ok(None)` when absent or empty,
/// `Ok(Some(warning))` when it says on (deprecated: remove it), `Err(refusal)` when it says
/// anything else.
pub fn check_lifecycle_switch_env(env_value: Option<&str>) -> Result<Option<String>, String> {
    match env_value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(v) if lifecycle_switch_says_on(v) => Ok(Some(format!(
            "{LIFECYCLE_ENFORCE_ENV} is retired (sp-v62vn): the lifecycle machine is always on — remove it"
        ))),
        Some(v) => Err(lifecycle_switch_refusal(&format!("${LIFECYCLE_ENFORCE_ENV}"), v)),
    }
}

/// The root of `spira.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpiraToml {
    pub spira: Option<SpiraSection>,
    #[serde(default)]
    pub repo: BTreeMap<String, RepoSection>,
    #[serde(default)]
    pub persona: BTreeMap<String, PersonaSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub executor: BTreeMap<String, ExecutorSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub concierge: BTreeMap<String, ConciergeSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool: BTreeMap<String, ToolSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub launch_profile: BTreeMap<String, LaunchProfileSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub publish: BTreeMap<String, PublishSection>,
    /// `[disk]`: root name to where it must land, a mount point or `memory`
    /// (comma-separated when a root has several directories). `doctor --needs` judges it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disk: BTreeMap<String, String>,
    /// Enum-valued keys whose value this release does not know (a newer release wrote it),
    /// dropped from the document and kept here by dotted path. A reader that needs the key
    /// refuses through [`repo_gate_mode`] and its like; every other reader never notices.
    #[serde(skip)]
    #[schemars(skip)]
    pub unknown_values: BTreeMap<String, String>,
}

/// The executor every persona runs on when it names none; built in, never registered.
pub const LOCAL_EXECUTOR: &str = "local";

/// `[executor.<name>]` — an adapter program the deployment supplies, which places a persona's
/// item sessions (see dwarf/README.md for the contract). `command` is its argv: a program and
/// the arguments it takes before the verb dwarf appends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecutorSection {
    #[serde(default)]
    pub command: Vec<String>,
}

/// The Concierge profile that is built in and runs on the Claude provider; never registered.
pub const BUILTIN_CONCIERGE: &str = "concierge";

/// `[concierge.<name>]` — a further Concierge session with its own pane in the cockpit. `provider`
/// is the argv of the program that runs it: a program and the arguments it takes before the typed
/// verb (`identity`, `status`, `inspect`, `resume`, `start-with-handoff`, `confirm`, `stop`) Spira
/// appends; it answers each verb with one JSON object on stdout.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConciergeSection {
    #[serde(default)]
    pub provider: Vec<String>,
}

/// `[tool.<name>]` — a coding tool that speaks the Agent Client Protocol, and what it needs to
/// run in its box. A persona runs on it by listing `<name>:<sign-in>` in `persona.<rune>.sign_ins`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolSection {
    /// The program and its arguments, as the box sees them; a leading `~/` is the sign-in.
    pub command: Vec<String>,
    /// The id of the session mode in which the tool asks before it edits or runs a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_mode: Option<String>,
    /// The file under a sign-in that the tool's own login writes; unset, a sign-in that holds
    /// nothing at all is the missing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<String>,
    /// Repositories whose items never run on this tool: their text and code would reach its maker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out_repos: Option<StringList>,
    /// The dialect of the tool's own pre-tool hook, for a tool that does not ask before every
    /// call: `agy`. The box installs it and the fences judge each call it reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<String>,
    /// The only addresses the box opens, each `host:port`.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// The tool's own install directories, mounted read-only.
    #[serde(default)]
    pub dirs: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The program and arguments that print the account's remaining usage as JSON, run in the
    /// tool's box on its sign-in; a tool listed in `sign_ins` must set it. A leading `~/` is the
    /// sign-in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_command: Vec<String>,
    /// Seconds in which `usage_command` is run at most once, however many sessions are given out
    /// or end; unset, 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_window_secs: Option<u64>,
    /// Seconds a used-up quota lasts when the provider's message gives no reset time; unset,
    /// five hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_window_secs: Option<u64>,
}

/// `[launch_profile.<name>]` — one way to launch a persona's sessions: the executor they run on
/// (`local` or a registered one; unset is `local`), the agent program and the model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchProfileSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub model: String,
}

/// `[publish.<name>]` — where a `queue.local` repository's green work is published. `remote`
/// `"none"` declares the repository publishes nowhere. Keyed by repository name, and kept
/// apart from `[repo.<name>]` because that table is only present for a box without a repo-map.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishSection {
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// `pr` (the default) opens a forge PR; `push` fast-forward-pushes the green head and uses no forge API.
    pub mode: Option<PublishMode>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PublishMode {
    #[default]
    Pr,
    Push,
}

/// on/off, spelled as an enum rather than a bool so a TOML reader sees the word `spira.conf`
/// already used instead of learning a second spelling for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnOff {
    On,
    Off,
}

/// `[spira]` — host-wide keys, by their `spira.toml` spelling (`field`). Which keys exist, and
/// of what type, is the registry's to say ([`registry::Registry`]); [`validate`] checks the table
/// against it and drops what it does not know. Every key is optional but `id_prefix` (see
/// [`require_id_prefix`]); conf.sh derives each default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpiraSection(pub BTreeMap<String, toml::Value>);

impl JsonSchema for SpiraSection {
    fn schema_name() -> String {
        "SpiraSection".into()
    }
    fn json_schema(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::Object.into()),
            ..Default::default()
        }
        .into()
    }
}

impl SpiraSection {
    fn value(&self, key: &str, want: &[&str]) -> Result<Option<&toml::Value>, String> {
        let reg = registry::for_process()?;
        let rk = reg
            .get(key)
            .ok_or_else(|| format!("{key} is not a registered config key — refusing"))?;
        if !want.contains(&rk.ty.as_str()) {
            return Err(format!("{key} is TYPE={}, not {}", rk.ty, want.join("/")));
        }
        Ok(self.0.get(&rk.field))
    }

    pub fn get_str(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .value(key, &["string", "onoff", "czar_stage"])?
            .and_then(|v| v.as_str())
            .map(str::to_string))
    }

    pub fn get_u32(&self, key: &str) -> Result<Option<u32>, String> {
        Ok(self
            .value(key, &["u32"])?
            .and_then(|v| v.as_integer())
            .and_then(|n| u32::try_from(n).ok()))
    }

    pub fn get_u64(&self, key: &str) -> Result<Option<u64>, String> {
        Ok(self
            .value(key, &["u64", "u32"])?
            .and_then(|v| v.as_integer())
            .and_then(|n| u64::try_from(n).ok()))
    }

    pub fn get_bool(&self, key: &str) -> Result<Option<bool>, String> {
        Ok(self.value(key, &["bool"])?.and_then(|v| v.as_bool()))
    }

    pub fn get_list(&self, key: &str) -> Result<Option<Vec<String>>, String> {
        Ok(self
            .value(key, &["list"])? // not-a-lifecycle-list: the config value's type
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            }))
    }

    /// Whether any key is set at all, an empty list not counting.
    fn sets_anything(&self) -> bool {
        self.0
            .values()
            .any(|v| !matches!(v, toml::Value::Array(a) if a.is_empty()))
    }
}

/// A getter's answer for a reader that carries on without the key: a refusal is said on stderr,
/// never read as the key being unset.
pub fn said<T>(answer: Result<Option<T>, String>) -> Option<T> {
    answer.unwrap_or_else(|e| {
        eprintln!("spira-config: {e}");
        None
    })
}

/// Why `v` is not a `ty`, in serde's words; `None` when it is one.
fn type_error(ty: &str, v: &toml::Value) -> Option<String> {
    let got = match v {
        toml::Value::String(s) => format!("string {s:?}"),
        toml::Value::Integer(n) => format!("integer `{n}`"),
        toml::Value::Float(n) => format!("floating point `{n}`"),
        toml::Value::Boolean(b) => format!("boolean `{b}`"),
        toml::Value::Datetime(d) => format!("datetime `{d}`"),
        toml::Value::Array(_) => "sequence".into(),
        toml::Value::Table(_) => "map".into(),
    };
    let invalid_type = |expected: &str| Some(format!("invalid type: {got}, expected {expected}"));
    let one_of = |words: &[&str]| match v.as_str() {
        Some(s) if words.contains(&s) => None,
        Some(s) => Some(format!(
            "unknown variant `{s}`, expected {}",
            words
                .iter()
                .map(|w| format!("`{w}`"))
                .collect::<Vec<_>>()
                .join(" or ")
        )),
        None => invalid_type(&format!("one of {}", words.join(", "))),
    };
    match ty {
        "string" => v
            .as_str()
            .map_or_else(|| invalid_type("a string"), |_| None),
        "bool" => v
            .as_bool()
            .map_or_else(|| invalid_type("a boolean"), |_| None),
        "u32" | "u64" => match v.as_integer() {
            None => invalid_type(ty),
            Some(n) if (ty == "u32" && u32::try_from(n).is_err()) || n < 0 => {
                Some(format!("invalid value: integer `{n}`, expected {ty}"))
            }
            Some(_) => None,
        },
        "list" => match v.as_array() {
            Some(a) if a.iter().all(toml::Value::is_str) => None,
            Some(_) => invalid_type("a list of strings"),
            None => invalid_type("a sequence"),
        },
        "onoff" => one_of(&["on", "off"]),
        "czar_stage" => one_of(&["shadow", "act"]),
        _ => Some(format!("registry TYPE {ty:?} is not understood")),
    }
}

/// How a landed branch reaches its base — see `repo-map.example`'s own `land` column.
/// `QueueForge` lands through a batch pull request; `QueueLocal` lands on a local branch (`local/main`
/// in the `base` column) with no forge round trip on the critical path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LandMode {
    Push,
    Pr,
    Hold,
    #[serde(rename = "queue.forge")]
    QueueForge,
    #[serde(rename = "queue.local")]
    QueueLocal,
}

/// A persona lane a repository admits — the explicit form of `repo-map.example`'s `lanes`
/// column. A row's shorthand mode (`consume`/`develop`/`self`) is expanded to this array by
/// the converter; the schema itself only ever sees the expanded list.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Lane {
    Plan,
    Incident,
    Spike,
}

/// `[repo.<name>]` — a checkout the harness may work in. `path` and `mode` are the two
/// facts nothing can derive: where the checkout is, and what a green gate does with a
/// branch. Everything else has a sensible empty reading (no format, no explicit base to
/// resolve, no extra lanes).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoSection {
    pub path: String,
    pub mode: LandMode,
    pub base: Option<String>,
    pub format: Option<String>,
    // `gate` is retired (sp-quu2w, RETIRED_REPO_KEYS): the gate string lives in the tree
    // under test (`gate.steps`), which the gate reads; this key never had a reader.
    #[serde(default)]
    pub lanes: Vec<Lane>,
    /// Overrides the host's default forge script for this one repository. Absent means
    /// "use `[spira]`'s own", which is every repository today.
    pub forge: Option<String>,
    /// What the certification gate runs for this repository (design
    /// gate-unit-round-integration-2026-09-29, item 4, sp-2ghui). Absent means
    /// [`GateMode::Suites`], today's behaviour exactly. Read it with [`RepoSection::gate_mode`].
    pub gate_mode: Option<GateMode>,
    /// What intake does with the issues already open at its first read of this repository.
    /// Absent is no choice, and intake waits for one. Read it with [`repo_existing_issues`].
    pub existing_issues: Option<ExistingIssues>,
    /// The operator's check policy for this repository: what the gate runs, outside every
    /// checkout. Read it with [`check_policy::read`]; absent, the tree owns its gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_policy: Option<check_policy::CheckPolicy>,
    /// The paths this repository's gate owns, beside the `own` lines of its `gate.steps`. Read it
    /// with [`gate_owned::read`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_owned: Option<Vec<String>>,
    /// The absolute path of the adapter program that runs this repository's rounds on another
    /// host. Absent: the built-in placement. Read it with [`round_executor`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_executor: Option<String>,
}

/// `[repo.<name>] existing_issues`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExistingIssues {
    /// They are triaged like any new issue.
    File,
    /// They are recorded as seen and never filed.
    FromNow,
}

impl ExistingIssues {
    /// The two words, as a usage line or a refusal names them.
    pub const WORDS: &'static str = "file|from-now";

    pub fn as_str(self) -> &'static str {
        match self {
            ExistingIssues::File => "file",
            ExistingIssues::FromNow => "from-now",
        }
    }

    pub fn parse(s: &str) -> Option<ExistingIssues> {
        [ExistingIssues::File, ExistingIssues::FromNow]
            .into_iter()
            .find(|e| e.as_str() == s)
    }
}

/// `[repo.<name>] existing_issues` of `doc`; `None` when the repository or the key is absent.
pub fn repo_existing_issues(doc: &SpiraToml, repo: &str) -> Result<Option<ExistingIssues>, String> {
    let path = format!("repo.{repo}.existing_issues");
    if let Some(v) = doc.unknown_values.get(&path) {
        return Err(format!(
            "{path}: unknown value {v:?}; this release knows {}",
            ExistingIssues::WORDS
        ));
    }
    Ok(doc.repo.get(repo).and_then(|r| r.existing_issues))
}

impl RepoSection {
    /// The gate mode in force: the typed key, else [`GateMode::Suites`].
    pub fn gate_mode(&self) -> GateMode {
        self.gate_mode.unwrap_or_default()
    }
}

/// `[repo.<name>] gate_mode` — how the gate composes a trial (gate/DESIGN.md "Composition").
///
/// * `suites` (the default): the repository's gate string, whole — fences, build, and the
///   budgeted suite selection.
/// * `unit`: the composition follows what the branch touches. A branch that touches any
///   bash (or other script) component still runs the gate string whole; one that touches
///   only Rust crates (plus docs, config, suites) runs the fences with suites off, then
///   `cargo test -p` for each touched crate and its reverse dependents on the host; one
///   that touches nothing buildable runs the fences only.
/// * `fences`: the fences and the build fence (`cargo check` of the merged tree) only — the
///   gate string without its suites step, the `bin` tools those fences read and nothing else;
///   no unit test phase and no suites. The full-suite VM round is the test
///   gate (approved 2026-10-28, while the gate's 300 s cap starved the certified pool).
///   `SPIRA_GATE_ALL=1` still runs the gate string whole.
///
/// One command reverts it: `spira-config set repo.<name>.gate_mode suites <file>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GateMode {
    Unit,
    #[default]
    Suites,
    Fences,
}

impl GateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GateMode::Unit => "unit",
            GateMode::Suites => "suites",
            GateMode::Fences => "fences",
        }
    }
}

/// `[repo.<name>] gate_mode` of `doc`, the default when the repository or the key is absent.
pub fn repo_gate_mode(doc: &SpiraToml, repo: &str) -> Result<GateMode, String> {
    let path = format!("repo.{repo}.gate_mode");
    if let Some(v) = doc.unknown_values.get(&path) {
        return Err(format!(
            "{path}: unknown value {v:?}; this release knows unit, suites, fences"
        ));
    }
    Ok(doc
        .repo
        .get(repo)
        .map(RepoSection::gate_mode)
        .unwrap_or_default())
}

/// `append` keeps Claude Code's own coding guidance underneath the persona layer;
/// `replace` is for a persona narrow enough that the default guidance would mislead it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SystemPromptMode {
    Append,
    Replace,
}

/// The claim TTL and heartbeat cadence a persona's lease runs on.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub minutes: Option<u32>,
    pub heartbeat_seconds: Option<u32>,
}

/// `[persona.<name>]` — a rune, cut down to what the harness itself reads to call and
/// dispatch it. `model` has no sensible default: a dwarf called under no model is not a
/// cheaper dwarf, it is a dead one. A table that only names a sign-in (sentinel)
/// carries none, and a called rune with none is refused by its reader.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PersonaSection {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    /// `RUNE_REACTIVE=1`: starts over a class limit, ahead of the planned runes.
    #[serde(default)]
    pub reactive: bool,
    /// Bound resource classes this persona uses heavily (`RUNE_USES`).
    #[serde(default)]
    pub uses: Vec<String>,
    #[serde(default)]
    pub single_flight: bool,
    #[serde(default)]
    pub lease: Option<Lease>,
    pub system_prompt: Option<SystemPromptMode>,
    /// The model a bead's claim runs on once it has been rejected twice (`escalation`); unset, the
    /// persona has no stronger model and its claims keep `model`.
    #[serde(default)]
    pub escalation_model: Option<String>,
    /// The sign-ins this rune's dwarf sessions pick from, each `<tool>:<path>`. Absent means the
    /// default Claude sign-in, with no configuration.
    #[serde(default)]
    pub sign_ins: Option<StringList>,
    /// The registered executor this persona's item sessions run on; unset is `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// The agent program this persona's sessions run; unset, the installation's `SPIRA_AGENT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Profile name to weight: the share of this persona's new beads each `[launch_profile]` gets.
    /// Unset, every session runs on the persona's own `executor`, `agent` and `model`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub launch_policy: BTreeMap<String, u32>,
}

/// One string, or a list of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StringList {
    One(String),
    Many(Vec<String>),
}

impl StringList {
    pub fn items(&self) -> &[String] {
        match self {
            StringList::One(s) => std::slice::from_ref(s),
            StringList::Many(s) => s,
        }
    }
}

/// The tool a `claude:<dir>` sign-in names: built in, never declared as a `[tool.<name>]`.
pub const CLAUDE_TOOL: &str = "claude";

/// One entry of `persona.<rune>.sign_ins`: the tool, and the Claude config directory, host
/// directory or podman volume holding its sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInEntry {
    pub tool: String,
    pub path: std::path::PathBuf,
}

impl SignInEntry {
    pub fn parse(text: &str) -> Option<SignInEntry> {
        let (tool, path) = text.split_once(':')?;
        (!tool.is_empty() && !path.is_empty()).then(|| SignInEntry {
            tool: tool.to_string(),
            path: path.into(),
        })
    }

    pub fn is_claude(&self) -> bool {
        self.tool == CLAUDE_TOOL
    }

    /// The kind of account, as the operator is shown it; a tool given no word shows its name.
    pub fn kind_word(&self) -> &str {
        match self.tool.as_str() {
            CLAUDE_TOOL => "Claude",
            "agy" => "Gemini",
            other => other,
        }
    }
}

impl std::fmt::Display for SignInEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.tool, self.path.display())
    }
}

impl PersonaSection {
    /// The sign-ins this rune lists, in list order; empty means the default Claude sign-in.
    pub fn sign_in_entries(&self) -> Vec<SignInEntry> {
        self.sign_ins
            .iter()
            .flat_map(|l| l.items())
            .filter_map(|e| SignInEntry::parse(e))
            .collect()
    }

    /// The Claude config directories among [`Self::sign_in_entries`].
    pub fn claude_config_dirs(&self) -> Vec<std::path::PathBuf> {
        self.sign_in_entries()
            .into_iter()
            .filter(SignInEntry::is_claude)
            .map(|e| e.path)
            .collect()
    }

    /// What this rune's capacity pauses are kept per: its sign-ins, else its own agent program on
    /// the default sign-in; empty when it shares the installation's pause. Only a Claude sign-in
    /// is ever paused, so another tool's scope is always open.
    pub fn pause_scopes(&self) -> Vec<std::path::PathBuf> {
        let paths: Vec<_> = self.sign_in_entries().into_iter().map(|e| e.path).collect();
        match (&self.agent, paths.is_empty()) {
            (Some(a), true) => vec![claude_usage::agent_scope(a)],
            _ => paths,
        }
    }
}

/// `persona.<persona>.agent` from the document at `spec`: `None` when the persona sets none and
/// runs the installation's `SPIRA_AGENT`. A document that cannot be read is an `Err`, never `None`.
pub fn persona_agent(spec: &str, persona: &str) -> Result<Option<String>, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    let doc = load(std::path::Path::new(spec))?;
    Ok(doc.persona.get(persona).and_then(|p| p.agent.clone()))
}

/// The JSON Schema for [`SpiraToml`] against this process's registry ([`json_schema_with`]).
pub fn json_schema() -> Result<schemars::schema::RootSchema, String> {
    Ok(json_schema_with(registry::for_process()?))
}

/// The JSON Schema for [`SpiraToml`]. `SpiraSection` has one property per registry key: its TYPE,
/// its `SCHEMA=` as the description, its `MAX=` as `maximum`.
pub fn json_schema_with(reg: &registry::Registry) -> schemars::schema::RootSchema {
    use schemars::schema::{InstanceType, Metadata, Schema, SchemaObject, SingleOrVec};
    let mut root = schemars::schema_for!(SpiraToml);
    let Some(Schema::Object(section)) = root.definitions.get_mut("SpiraSection") else {
        return root;
    };
    let mut keys: Vec<&registry::RegistryKey> = reg.keys.values().collect();
    keys.sort_by(|a, b| a.field.cmp(&b.field));
    for k in keys {
        let strings = || SchemaObject {
            instance_type: Some(InstanceType::String.into()),
            ..Default::default()
        };
        let mut prop = match k.ty.as_str() {
            "u32" | "u64" => SchemaObject {
                instance_type: Some(InstanceType::Integer.into()),
                ..Default::default()
            },
            "bool" => SchemaObject {
                instance_type: Some(InstanceType::Boolean.into()),
                ..Default::default()
            },
            "list" => SchemaObject {
                instance_type: Some(InstanceType::Array.into()),
                array: Some(Box::new(schemars::schema::ArrayValidation {
                    items: Some(SingleOrVec::Single(Box::new(strings().into()))),
                    ..Default::default()
                })),
                ..Default::default()
            },
            "onoff" => SchemaObject {
                enum_values: Some(vec!["on".into(), "off".into()]),
                ..strings()
            },
            "czar_stage" => SchemaObject {
                enum_values: Some(vec!["shadow".into(), "act".into()]),
                ..strings()
            },
            _ => strings(),
        };
        if let Some(d) = &k.schema_doc {
            prop.metadata = Some(Box::new(Metadata {
                description: Some(d.clone()),
                ..Default::default()
            }));
        }
        if let Some(m) = k.max {
            prop.number().maximum = Some(m);
        }
        section
            .object()
            .properties
            .insert(k.field.clone(), prop.into());
    }
    root
}

/// A `[spira]` key dropped from the registry whose presence in a live config must not
/// break loading it. `validate` accepts these fields with a warning.
pub struct RetiredKey {
    pub key: &'static str,
    pub bead: &'static str,
}

/// A retired `batcher_bin` value that is not the batcher itself (e.g. "/bin/true", the old
/// way to switch automatic cuts off) — read as `batcher_enable = "0"`.
pub fn batcher_bin_means_off(val: &str) -> bool {
    let v = val.trim();
    !v.is_empty() && std::path::Path::new(v).file_name().and_then(|n| n.to_str()) != Some("batcher")
}

/// A `[repo.<name>]` key dropped from `RepoSection`, accepted from a live config with a
/// warning instead of the hard "unknown field" error, exactly as [`RETIRED_SPIRA_KEYS`] is.
pub const RETIRED_REPO_KEYS: &[RetiredKey] = &[
    // The gate string moved into the tree under test (`gate.steps`, gate/DESIGN.md "The tree
    // owns its gate"): a branch that ports a fence edits it in the same commit. The legacy
    // repo-map column still gates a repository whose landing ref has never carried one.
    RetiredKey {
        key: "gate",
        bead: "sp-quu2w",
    },
];

/// Every key in `history` that is neither an active `[spira]` field (`active`) nor listed in
/// [`RETIRED_SPIRA_KEYS`] — a key the schema dropped without retiring it.
pub fn missing_from_retirement(
    history: &std::collections::BTreeSet<String>,
    active: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    let retired: std::collections::BTreeSet<&str> =
        RETIRED_SPIRA_KEYS.iter().map(|k| k.key).collect();
    history
        .iter()
        .filter(|k| !active.contains(k.as_str()) && !retired.contains(k.as_str()))
        .cloned()
        .collect()
}

/// Parses `text` as `spira.toml` and reports the first error at the TOML path it occurred
/// on (`spira.max_dwarves`, `repo.service.mode`, ...) rather than a bare line/column, so a
/// hard error names the thing to fix instead of the place the parser gave up. A
/// [`RETIRED_SPIRA_KEYS`] member under `[spira]` is dropped before deserializing rather than
/// refused: see [`validate_with_warnings`] for the warning that names it.
pub fn validate(text: &str) -> Result<SpiraToml, String> {
    validate_with_warnings(text).map(|(doc, _)| doc)
}

/// [`validate_with_warnings`] against a registry the caller already holds.
pub fn validate_with(
    text: &str,
    reg: &registry::Registry,
) -> Result<(SpiraToml, Vec<String>), String> {
    let root: toml::Value = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    validate_value(root, reg)
}

/// [`validate_with_warnings`] plus [`require_id_prefix`] and the persona roster rules: the
/// document is well-formed AND names this installation's id prefix. It may still be partial.
pub fn validate_strict(text: &str) -> Result<(SpiraToml, Vec<String>), String> {
    let (doc, warnings) = validate_with_warnings(text)?;
    require_id_prefix(&doc)?;
    let root: toml::Value = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    require_roster_covers_partitions(&root)?;
    require_roster_declares_models(&root)?;
    require_listed_tools_read_usage(&root)?;
    Ok((doc, warnings))
}

/// A rostered persona with no `persona.<name>.model` is called and dies before its session
/// starts: refused here, naming the key, rather than at every call.
/// A tool on a persona's `sign_ins` with no `usage_command` gets no builder, since its usage is
/// never read: refused here, naming the tool and the command that sets it.
fn require_listed_tools_read_usage(root: &toml::Value) -> Result<(), String> {
    let Some(personas) = root.get("persona").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    for (name, persona) in personas {
        let listed: Vec<&str> = match persona.get("sign_ins") {
            Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
            Some(toml::Value::String(s)) => vec![s.as_str()],
            _ => continue,
        };
        for entry in listed.into_iter().filter_map(SignInEntry::parse) {
            let reads = root
                .get("tool")
                .and_then(|t| t.get(&entry.tool))
                .and_then(|t| t.get("usage_command"))
                .and_then(|u| u.as_array())
                .is_some_and(|u| !u.is_empty());
            if !entry.is_claude() && !reads {
                return Err(format!(
                    "persona.{name}.sign_ins lists tool {tool:?}, which declares no tool.{tool}.usage_command — its usage is never read, so no session starts on it; run `spira-config set tool.{tool}.usage_command '[\"<program>\", \"usage\", \"--json\"]' \"$SPIRA_TOML\"`",
                    tool = entry.tool
                ));
            }
        }
    }
    Ok(())
}

fn require_roster_declares_models(root: &toml::Value) -> Result<(), String> {
    let Some(spira) = root.get("spira").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    let roster: Vec<&str> = match spira.get("runes") {
        Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
        Some(toml::Value::String(s)) => s.split_whitespace().collect(),
        _ => return Ok(()),
    };
    for p in roster {
        let model = root
            .get("persona")
            .and_then(|v| v.get(p))
            .and_then(|v| v.get("model"))
            .and_then(|v| v.as_str());
        if model.is_none_or(str::is_empty) {
            return Err(format!(
                "spira.runes rosters {p:?} but persona.{p}.model is not declared — every call of it would die before its session starts; run `spira-config set persona.{p}.model <model>`"
            ));
        }
    }
    Ok(())
}

/// `[executor.<name>]` names an absolute adapter program and not `local`; a persona's
/// `executor` is `local` or registered, and nothing falls back to `local` for one that is not.
/// `[concierge.<name>]` names an absolute provider program and not the built-in profile.
fn require_concierge_providers(root: &toml::Value) -> Result<(), String> {
    let Some(table) = root.get("concierge").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    for (name, section) in table {
        if name == BUILTIN_CONCIERGE {
            return Err(format!(
                "concierge.{name} is refused: {name} is built in and cannot be registered"
            ));
        }
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "concierge.{name} is refused: a profile name is letters, digits, '-' and '_'"
            ));
        }
        let program = section
            .get("provider")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str());
        if !program.is_some_and(|p| p.starts_with('/')) {
            return Err(format!(
                "concierge.{name}.provider must start with the absolute path of the provider program"
            ));
        }
    }
    Ok(())
}

fn require_executors_resolve(root: &toml::Value) -> Result<(), String> {
    if let Some(execs) = root.get("executor").and_then(|v| v.as_table()) {
        for (name, e) in execs {
            if name == LOCAL_EXECUTOR {
                return Err(format!(
                    "executor.{name} is refused: {name} is built in and cannot be registered"
                ));
            }
            let argv: Vec<&str> = e
                .get("command")
                .and_then(|c| c.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            if argv
                .first()
                .is_none_or(|p| !std::path::Path::new(p).is_absolute())
            {
                return Err(format!(
                    "executor.{name}.command must start with the absolute path of the adapter program"
                ));
            }
        }
    }
    let Some(personas) = root.get("persona").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    for (name, p) in personas {
        let Some(want) = p.get("executor").and_then(|v| v.as_str()) else {
            continue;
        };
        let key = format!("persona.{name}.executor");
        if PERSONAS_NOT_STARTED_BY_DWARF.contains(&name.as_str()) {
            return Err(format!(
                "{key} is refused: {name} sessions are not started by dwarf and would ignore it"
            ));
        }
        let registered = root.get("executor").and_then(|v| v.get(want)).is_some();
        if want != LOCAL_EXECUTOR && !registered {
            return Err(format!(
                "{key} names executor {want:?}, which is not registered: add [executor.{want}] with its command, or use {LOCAL_EXECUTOR:?}"
            ));
        }
    }
    Ok(())
}

/// `[tool.<name>]` has a command, and each address is `host:port`.
fn require_tools_resolve(root: &toml::Value) -> Result<(), String> {
    let tools = root.get("tool").and_then(|v| v.as_table());
    for (name, t) in tools.into_iter().flatten() {
        if name == CLAUDE_TOOL || name.contains(':') {
            return Err(format!(
                "tool.{name} is refused: {CLAUDE_TOOL:?} is built in, and a tool's name holds no colon"
            ));
        }
        let first = t
            .get("command")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.as_str());
        if first.is_none_or(str::is_empty) {
            return Err(format!("tool.{name}.command must name the program"));
        }
        let hook = t.get("hook").and_then(|v| v.as_str());
        if hook.is_some_and(|h| h != "agy") {
            return Err(format!("tool.{name}.hook knows only \"agy\""));
        }
        // It does not ask before it reads, so without its hook no fence sees a read.
        let program = first.map(std::path::Path::new);
        if program.and_then(|p| p.file_name()) == Some("agy".as_ref()) && hook.is_none() {
            return Err(format!(
                "tool.{name}.hook must be \"agy\" for a tool that is agy"
            ));
        }
        let addresses = t.get("addresses").and_then(|v| v.as_array());
        for a in addresses.into_iter().flatten() {
            let ok = a
                .as_str()
                .and_then(|a| a.rsplit_once(':'))
                .is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok_and(|p| p != 0));
            if !ok {
                return Err(format!("tool.{name}.addresses holds {a}, not host:port"));
            }
        }
    }
    Ok(())
}

pub(crate) const PERSONAS_NOT_STARTED_BY_DWARF: &[&str] = &["concierge"];

/// `persona.<name>.agent` is a non-empty program name on a rune dwarf starts.
fn require_agents_usable(root: &toml::Value) -> Result<(), String> {
    let Some(personas) = root.get("persona").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    for (name, p) in personas {
        let Some(v) = p.get("agent") else {
            continue;
        };
        let key = format!("persona.{name}.agent");
        if PERSONAS_NOT_STARTED_BY_DWARF.contains(&name.as_str()) {
            return Err(format!(
                "{key} is refused: {name} sessions are not started by dwarf and would ignore it"
            ));
        }
        if v.as_str().is_some_and(|a| a.trim().is_empty()) {
            return Err(format!(
                "{key} is empty; name the agent program, or unset it to run the installation's SPIRA_AGENT"
            ));
        }
    }
    Ok(())
}

/// `persona.<name>.sign_ins` is one `<tool>:<path>` or a list of distinct ones, each tool built in
/// or declared, and names a rune that dwarf starts: nothing else would pick among a list.
fn require_sign_ins_usable(root: &toml::Value) -> Result<(), String> {
    let Some(personas) = root.get("persona").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    let tools = root.get("tool").and_then(|v| v.as_table());
    for (name, p) in personas {
        let Some(v) = p.get("sign_ins") else {
            continue;
        };
        let key = format!("persona.{name}.sign_ins");
        if PERSONAS_NOT_STARTED_BY_DWARF.contains(&name.as_str()) {
            return Err(format!(
                "{key} is refused: {name} sessions are not started by dwarf and would ignore it"
            ));
        }
        let entries: Vec<&str> = match v {
            toml::Value::String(d) => vec![d.as_str()],
            toml::Value::Array(a) => {
                if a.is_empty() {
                    return Err(format!(
                        "{key} is an empty list; unset it for the default sign-in"
                    ));
                }
                a.iter().filter_map(|e| e.as_str()).collect()
            }
            _ => continue,
        };
        for (i, text) in entries.iter().enumerate() {
            let entry = SignInEntry::parse(text).ok_or_else(|| {
                format!("{key} holds {text:?}, which is not <tool>:<sign-in>, such as {CLAUDE_TOOL}:/path/to/config-dir")
            })?;
            let path = entry.path.display().to_string();
            if entry.is_claude() {
                if !entry.path.is_absolute() {
                    return Err(format!("{key} is {text:?}, which is not an absolute path"));
                }
            } else {
                if !tools.is_some_and(|t| t.contains_key(&entry.tool)) {
                    return Err(format!(
                        "{key} names tool {:?}, which is not declared: add [tool.{}]",
                        entry.tool, entry.tool
                    ));
                }
                // A podman volume's name, or a directory the box can mount.
                if path.contains(':') || (path.contains('/') && !entry.path.is_absolute()) {
                    return Err(format!(
                        "{key} holds {text:?}: its sign-in is a podman volume or an absolute directory"
                    ));
                }
            }
            if entries[..i].contains(text) {
                return Err(format!("{key} lists {text:?} more than once"));
            }
        }
    }
    Ok(())
}

const TIMER_PARTITION_PERSONAS: &[&str] = &["mender", "pilgrim", "skuld"];

/// A timer-filed partition label whose persona is not in an explicit `spira.runes` roster is
/// work nothing can claim: refused, naming both keys.
fn require_roster_covers_partitions(root: &toml::Value) -> Result<(), String> {
    let Some(spira) = root.get("spira").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    let roster: Vec<&str> = match spira.get("runes") {
        Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
        Some(toml::Value::String(s)) => s.split_whitespace().collect(),
        _ => return Ok(()),
    };
    if roster.is_empty() {
        return Ok(());
    }
    for p in TIMER_PARTITION_PERSONAS {
        let key = format!("{p}_label");
        if spira.contains_key(&key) && !roster.contains(p) {
            return Err(format!(
                "spira.{key} is set but spira.runes does not roster {p:?} — beads filed under that label can never be claimed; add {p:?} to spira.runes"
            ));
        }
    }
    Ok(())
}

pub use spira_provider_sdk::ids::valid_id_prefix;
pub use spira_provider_sdk::{host, process as proc_table};

/// THE ID PREFIX FAILS CLOSED (sp-k6m1m). A `[spira]` table that sets anything must name
/// `id_prefix`, and it must be a usable prefix. It used to be derived in conf.sh from the
/// goal epic's id (`${SPIRA_GOAL%%-*}`); with the goal retired nothing derives it. A
/// document with no `[spira]` table, or an empty one, passes: it configures no installation.
///
/// WHERE IT REFUSES: [`validate_strict`], [`load_strict`] and the `spira-config validate` verb,
/// which is what `doctor` and the release's `pre-activate` run against the config in force, so
/// a release cannot be activated over a config without one. The typed READERS ([`validate`], [`load`]) do not
/// refuse a whole document for it: a daemon that cannot parse its config falls back to
/// defaults for every key, which is a far wider failure than the one key being absent.
pub fn require_id_prefix(doc: &SpiraToml) -> Result<(), String> {
    let Some(s) = doc.spira.as_ref() else {
        return Ok(());
    };
    match s.get_str("SPIRA_ID_PREFIX")?.as_deref() {
        Some(p) if valid_id_prefix(p) => Ok(()),
        Some(p) => Err(format!(
            "spira.id_prefix: {p:?} is not a bead id prefix (letters, digits and _ only, no hyphen)"
        )),
        None if !s.sets_anything() => Ok(()),
        None => Err(
            "spira.id_prefix: required — the prefix of this installation's own bead ids, without \
             the hyphen (e.g. \"sp\"); it is no longer derived from the retired goal key (sp-k6m1m)"
                .into(),
        ),
    }
}

/// Like [`validate`], but returns one warning per [`RETIRED_SPIRA_KEYS`] member found under
/// `[spira]` — naming the key and the bead that retired it — instead of silently dropping
/// them. A key this release does not know at all (a newer release wrote it) is warned and
/// ignored, so a predecessor can read its successor's config; a malformed value of a known key
/// still errors.
///
/// A `[spira]` key's registry `MAX=` is enforced here too: the shipped schema is never run
/// against the document.
pub fn validate_with_warnings(text: &str) -> Result<(SpiraToml, Vec<String>), String> {
    validate_with(text, registry::for_process()?)
}

/// The checks and the typed deserialize, on an already-parsed document — one parse per layer,
/// never a text round trip after a merge.
/// The registry types the key as a string, so its two words are checked here, at `set`.
fn require_known_network_profile(root: &toml::Value) -> Result<(), String> {
    let declared = root
        .get("spira")
        .and_then(|s| s.get(registry::field_of(testenv_network::NETWORK_KEY)))
        .and_then(|v| v.as_str());
    declared.map_or(Ok(()), |v| testenv_network::Network::parse(v).map(drop))
}

/// The registry types the key as a list, so what its elements may name is checked here, at `set`.
fn require_usable_fixture_security(root: &toml::Value) -> Result<(), String> {
    let declared = root
        .get("spira")
        .and_then(|s| s.get(registry::field_of(testenv_security::SECURITY_KEY)))
        .and_then(|v| v.as_array());
    let Some(declared) = declared else {
        return Ok(());
    };
    let words: Vec<String> = declared
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    testenv_security::FixtureSecurity::parse(&words).map(drop)
}

fn validate_value(
    mut root: toml::Value,
    reg: &registry::Registry,
) -> Result<(SpiraToml, Vec<String>), String> {
    let mut warnings = Vec::new();
    require_sign_ins_usable(&root)?;
    require_agents_usable(&root)?;
    require_executors_resolve(&root)?;
    require_concierge_providers(&root)?;
    require_tools_resolve(&root)?;
    launch::require_policies_resolve(&root)?;
    require_known_network_profile(&root)?;
    require_usable_fixture_security(&root)?;
    if let Some(spira) = root.get_mut("spira").and_then(|v| v.as_table_mut()) {
        // BEFORE the generic strip: a batcher_bin that is not the batcher switched the cuts
        // off, and dropping it silently would switch them back on (sp-gypjk).
        let off = spira
            .get("batcher_bin")
            .and_then(|v| v.as_str())
            .map(batcher_bin_means_off)
            .unwrap_or(false);
        if off && !spira.contains_key("batcher_enable") {
            spira.insert("batcher_enable".into(), toml::Value::String("0".into()));
            warnings.push(
                "batcher_bin is retired (sp-gypjk); its non-batcher value is read as batcher_enable = \"0\" — replace it with that".into(),
            );
        }
        // BEFORE the generic strip: the retired lifecycle switch saying off is refused, not
        // dropped — a document that believes the box runs off is wrong (sp-v62vn).
        if let Some(v) = spira.get("lifecycle_enforce") {
            if v.as_bool() != Some(true) {
                return Err(lifecycle_switch_refusal(
                    "spira.lifecycle_enforce",
                    &v.to_string(),
                ));
            }
        }
        for retired in RETIRED_SPIRA_KEYS
            .iter()
            .filter(|r| reg.by_field(r.key).is_none())
        {
            if spira.remove(retired.key).is_some() {
                warnings.push(format!(
                    "{} is retired ({}) and ignored — remove it",
                    retired.key, retired.bead
                ));
            }
        }
    }
    if let Some(repos) = root.get_mut("repo").and_then(|v| v.as_table_mut()) {
        for (name, table) in repos.iter_mut() {
            let Some(table) = table.as_table_mut() else {
                continue;
            };
            if let Some(policy) = table.get(check_policy::FIELD) {
                let policy = check_policy::CheckPolicy::from_value(name, policy.clone())?;
                if let Some(refusal) = table
                    .get("mode")
                    .and_then(|m| m.as_str())
                    .and_then(|m| check_policy::refusal(name, m, &policy))
                {
                    return Err(refusal);
                }
            }
            if let Some(owned) = table.get(gate_owned::FIELD) {
                let paths: Vec<String> =
                    owned.clone().try_into().map_err(|e: toml::de::Error| {
                        format!(
                            "repo.{name}.{}: not a list of paths: {e}",
                            gate_owned::FIELD
                        )
                    })?;
                gate_owned::validate(name, &paths)?;
                if let Some(refusal) = table
                    .get("mode")
                    .and_then(|m| m.as_str())
                    .and_then(|m| gate_owned::refusal_for_mode(name, m))
                {
                    return Err(refusal);
                }
            }
            for retired in RETIRED_REPO_KEYS {
                if table.remove(retired.key).is_some() {
                    warnings.push(format!(
                        "repo.{name}.{} is retired ({}) and ignored — remove it",
                        retired.key, retired.bead
                    ));
                }
            }
        }
    }
    let mut unknown_values = BTreeMap::new();
    if let Some(spira) = root.get_mut("spira").and_then(|v| v.as_table_mut()) {
        let fields: Vec<String> = spira.keys().cloned().collect();
        for field in fields {
            let Some(rk) = reg.by_field(&field) else {
                spira.remove(&field);
                warnings.push(format!("spira.{field} is not known to this release (written by a newer release?) and ignored"));
                continue;
            };
            let v = &spira[&field];
            if let Some(e) = type_error(&rk.ty, v) {
                let Some(value) = unknown_variant(&e) else {
                    return Err(format!("spira.{field}: {e}"));
                };
                spira.remove(&field);
                warnings.push(format!(
                    "spira.{field}: unknown value {value:?} (written by a newer release?); ignored until a reader needs it"
                ));
                unknown_values.insert(format!("spira.{field}"), value);
                continue;
            }
            if let (Some(n), Some(max)) = (v.as_integer(), rk.max) {
                if n as f64 > max {
                    return Err(format!("spira.{field}: {n} exceeds hard ceiling {max}"));
                }
            }
        }
    }
    let mut doc = loop {
        let attempt: Result<SpiraToml, _> = serde_path_to_error::deserialize(root.clone());
        let e = match attempt {
            Ok(doc) => break doc,
            Err(e) => e,
        };
        let path = e.path().to_string();
        let msg = e.inner().to_string();
        if let Some(value) = unknown_variant(&msg) {
            let required = path.starts_with("repo.") && path.ends_with(".mode");
            if !required && remove_at(&mut root, &path) {
                warnings.push(format!(
                    "{path}: unknown value {value:?} (written by a newer release?); ignored until a reader needs it"
                ));
                unknown_values.insert(path, value);
                continue;
            }
        }
        match unknown_key_path(&path, &msg).and_then(|p| remove_key(&mut root, &p).then_some(p)) {
            Some(p) => warnings.push(format!(
                "{p} is not known to this release (written by a newer release?) and ignored"
            )),
            None if path.is_empty() => return Err(msg),
            None => return Err(format!("{path}: {msg}")),
        }
    };
    doc.unknown_values = unknown_values;
    Ok((doc, warnings))
}

/// The value serde refused, from `unknown variant \`v\`, expected ...`.
fn unknown_variant(msg: &str) -> Option<String> {
    Some(
        msg.strip_prefix("unknown variant `")?
            .split("`, expected")
            .next()?
            .to_string(),
    )
}

/// Removes the table key or array element at a serde path (`repo.r.gate_mode`, `repo.r.lanes[2]`).
fn remove_at(root: &mut toml::Value, path: &str) -> bool {
    let mut cur = root;
    let mut segs = path.split('.').peekable();
    while let Some(seg) = segs.next() {
        let (name, idx) = match seg.split_once('[') {
            Some((n, rest)) => (n, rest.trim_end_matches(']').parse::<usize>().ok()),
            None => (seg, None),
        };
        let last = segs.peek().is_none();
        if last && idx.is_none() {
            return cur.as_table_mut().is_some_and(|t| t.remove(name).is_some());
        }
        let Some(next) = cur.get_mut(name) else {
            return false;
        };
        match idx {
            Some(i) if last => {
                return next.as_array_mut().is_some_and(|a| {
                    i < a.len() && {
                        a.remove(i);
                        true
                    }
                });
            }
            Some(i) => match next.get_mut(i) {
                Some(v) => cur = v,
                None => return false,
            },
            None => cur = next,
        }
    }
    false
}

/// The dotted path of the key serde refused as an unknown field, from the error's path and
/// message (`unknown field \`k\`, expected ...`). The path may or may not already end in the key.
fn unknown_key_path(path: &str, msg: &str) -> Option<String> {
    let key = msg.strip_prefix("unknown field `")?.split('`').next()?;
    if path.is_empty() {
        Some(key.to_string())
    } else if path == key || path.ends_with(&format!(".{key}")) {
        Some(path.to_string())
    } else {
        Some(format!("{path}.{key}"))
    }
}

fn remove_key(root: &mut toml::Value, path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('.').collect();
    let Some(last) = parts.pop() else {
        return false;
    };
    let mut cur = root;
    for p in parts {
        match cur.get_mut(p) {
            Some(v) => cur = v,
            None => return false,
        }
    }
    cur.as_table_mut().is_some_and(|t| t.remove(last).is_some())
}

/// A temp file already written beside its destination, waiting on [`atomic_write_commit`].
/// Splitting the write from the rename is what lets a caller validate the temp file's
/// contents — or back up the destination — before the one step that actually replaces it.
pub struct PendingWrite {
    tmp: std::path::PathBuf,
    dest: std::path::PathBuf,
}

/// Cleans up the temp file when a `PendingWrite` is dropped without being committed — a
/// validation failure between `atomic_write_start` and `atomic_write_commit` should not
/// leave a stray `.tmp.` file beside the destination. A no-op once committed: the
/// rename has already moved the temp file away, so removing its old path finds nothing.
impl Drop for PendingWrite {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

/// Writes `contents` to a temp file beside `path`, touching nothing at `path` itself. A
/// process killed before [`atomic_write_commit`] runs leaves `path` exactly as it was — the
/// crash window this two-phase split exists to prove closed. The temp file takes the
/// permission bits and access ACL of an existing `path`, or the write is refused.
pub fn atomic_write_start(path: &std::path::Path, contents: &str) -> std::io::Result<PendingWrite> {
    pending_write(path, contents.as_bytes(), path)
}

/// [`atomic_write_start`] with the access metadata taken from `like`.
fn pending_write(
    path: &std::path::Path,
    contents: &[u8],
    like: &std::path::Path,
) -> std::io::Result<PendingWrite> {
    let like_meta = match std::fs::metadata(like) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            let what = format!("cannot read the permission bits of {}: {e}", like.display());
            return Err(std::io::Error::new(e.kind(), what));
        }
    };
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("spira-config-out");
    // Two pending writes sharing a temp file publish one's text with the other's tail.
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    loop {
        let tmp = dir.join(format!(
            ".{name}.tmp.{}.{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        if like_meta.is_some() {
            // Nobody else may read it before it has `like`'s own access.
            options.mode(0o600);
        }
        match options.open(&tmp) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
            Ok(mut file) => {
                let pending = PendingWrite {
                    tmp,
                    dest: path.to_path_buf(),
                };
                file.write_all(contents)?;
                if let Some(meta) = &like_meta {
                    file_access::copy(like, meta, &file)?;
                }
                return Ok(pending);
            }
        }
    }
}

/// The one step that makes a [`PendingWrite`] visible at its destination.
pub fn atomic_write_commit(pending: PendingWrite) -> std::io::Result<()> {
    std::fs::rename(&pending.tmp, &pending.dest)
}

/// Writes `contents` to `path` atomically: a temp file beside it, then a rename. Without
/// this a reader racing the writer (`spira_toml_read`, another `validate`) can observe a
/// half-written document — truncated by a writer killed mid-write — as a parse error on a
/// file that was never actually invalid.
pub fn write_atomic(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    atomic_write_commit(atomic_write_start(path, contents)?)
}

/// An exclusive claim on rewriting one config file, held from reading the old text through
/// the last rename. Not re-entrant: a second claim in the same thread waits forever.
pub struct ConfigLock(#[allow(dead_code)] admission::Mutex);

/// Waits for the [`ConfigLock`] on `path`. The lock is a sibling file because every write
/// replaces `path` itself.
pub fn lock_config(path: &std::path::Path) -> std::io::Result<ConfigLock> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    // `Mutex` creates a missing directory; a config write into one is refused.
    std::fs::metadata(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("spira-config-out");
    admission::Mutex::lock(dir, &format!(".{name}.lock")).map(ConfigLock)
}

/// [`write_atomic`] for a read-modify-write: it takes the claim, so the claim cannot have
/// been dropped before the write.
fn write_locked(_held: &ConfigLock, file: &std::path::Path, text: &str) -> Result<(), String> {
    write_atomic(file, text).map_err(|e| format!("{}: {e}", file.display()))
}

/// Copies `path` to a sibling `.bak.<unix-seconds>.<pid>` file before a writer replaces it —
/// so a bad write has an undo even after `atomic_write_commit` has already run. A no-op,
/// not an error, when `path` does not exist yet (the first write to a fresh file has nothing
/// to preserve). The copy is readable by whoever could read `path`, and no one else.
pub fn backup_existing(path: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("spira-config-out");
    let backup = path.with_file_name(format!("{name}.bak.{now}.{}", std::process::id()));
    atomic_write_commit(pending_write(&backup, &std::fs::read(path)?, path)?)?;
    prune_backups(path, &backup);
    Ok(Some(backup))
}

pub const BACKUPS_KEPT: usize = 20;

/// Removes this writer's older `<name>.bak.<secs>.<pid>` copies beyond `BACKUPS_KEPT`; `newest`,
/// the undo for the write in progress, is never removed.
fn prune_backups(path: &std::path::Path, newest: &std::path::Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let prefix = format!("{name}.bak.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut copies: Vec<_> = entries
        .flatten()
        .filter(|e| {
            let f = e.file_name();
            let rest = f.to_str().and_then(|f| f.strip_prefix(&prefix));
            rest.and_then(|r| r.split_once('.'))
                .is_some_and(|(a, b)| a.parse::<u64>().is_ok() && b.parse::<u32>().is_ok())
        })
        .filter(|e| e.path() != newest)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    copies.sort();
    let excess = copies.len().saturating_sub(BACKUPS_KEPT - 1);
    for (_, p) in copies.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/// Names this crate treats as secret-shaped and therefore never lets `export --sh` put into
/// a shell's environment — a schema field named like a credential is validated and typed
/// like everything else, but its VALUE is exactly the thing the credential-storage design
/// keeps out of `spira.toml` in the first place.
///
/// Matched case-insensitively, as the WHOLE name or its trailing `_`-separated component
/// (`broker_gh_token` matches on `token`), never a bare substring — `token_window_h` and
/// `token_projects` (a context-budget window and a project list, not a secret) both lead
/// with `token_` rather than end with it, and a substring rule would wrongly catch them too.
pub fn is_secret_shaped(field_name: &str) -> bool {
    let lower = field_name.to_ascii_lowercase();
    ["credential", "token", "password", "dsn"]
        .iter()
        .any(|pat| lower == *pat || lower.ends_with(&format!("_{pat}")))
}

/// `repo.<name>.land` is the name `spira-config set`'s callers reach for — the config's own
/// [`LandMode`] type already carries that meaning — but the field this schema types is
/// `mode`; this is the one alias between them, applied before path resolution ever sees the
/// path. Keeping the on-disk field `mode` (rather than renaming it) means an existing
/// `spira.toml` with `mode = "..."` keeps validating unchanged.
fn alias_repo_land(path: &str) -> String {
    let segs: Vec<&str> = path.split('.').collect();
    if let [rest @ .., last] = segs.as_slice() {
        if rest.first() == Some(&"repo") && rest.len() == 2 && *last == "land" {
            let mut segs = rest.to_vec();
            segs.push("mode");
            return segs.join(".");
        }
    }
    path.to_string()
}

/// Serializes `doc` and writes it to `path` atomically — [`write_atomic`] plus the one
/// `toml::to_string_pretty` call every writer outside this crate would otherwise need its
/// own copy of (sp-6onps: `dwarves.sh`, now the `dwarves` binary in `spira-world`, is exactly
/// that caller). Kept here, not duplicated at the call site, so `config-fence`'s "only
/// spira-config names or parses the config" contract holds without a new allow-list entry.
pub fn serialize_and_write(path: &std::path::Path, doc: &SpiraToml) -> Result<(), String> {
    if let Some((k, v)) = doc.unknown_values.iter().next() {
        return Err(format!("{}: refusing to rewrite a file holding {k} = {v:?}, a value this release does not know; edit it with set_paths_in_file", path.display()));
    }
    let text = toml::to_string_pretty(doc).map_err(|e| format!("{}: {e}", path.display()))?;
    write_atomic(path, &text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Reads one dotted path out of an already-validated document — `spira.max_dwarves`,
/// `repo.service.mode`, `persona.builder.lease.minutes` — for `spira-config get`.
pub fn get_path(doc: &SpiraToml, path: &str) -> Option<String> {
    let path = alias_repo_land(path);
    let value = serde_json::to_value(doc).ok()?;
    let mut cur = &value;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    match cur {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// `[spira]`'s scalar/list fields as `UPPER_KEY -> value` — the one place a toml field name
/// becomes the `SPIRA_*`/`COCKPIT_*` key spelling, shared by [`export_sh`] (bash-facing) and
/// [`resolve::resolve`] (in-process: this IS the "config file" tier of its env > toml >
/// derived precedence). A `None` field serialises to JSON `null` and is skipped — so a key
/// present here means the toml document set it, even to an explicit empty string, which is
/// exactly the "is this key spoken for" test `resolve` needs to tell apart from "unset,
/// consult the derived default".
pub fn spira_string_map(doc: &SpiraToml) -> BTreeMap<String, String> {
    spira_value_map(doc, false)
}

/// Every DECLARED `[spira]` value as a string — an explicitly empty string or list is
/// declared (""), only an absent field is not. `include_secrets`: `resolve` reads the whole
/// document (a value it cannot see is a value it would refuse as undeclared); the shell
/// export ([`spira_string_map`]) still leaves secret-shaped keys out.
pub fn spira_value_map(doc: &SpiraToml, include_secrets: bool) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(spira) = &doc.spira else {
        return out;
    };
    for (key, val) in &spira.0 {
        if !include_secrets && is_secret_shaped(key) {
            continue;
        }
        if matches!(val, toml::Value::Array(items) if items.is_empty() && !include_secrets) {
            continue;
        }
        if let Some(shell_val) = shell_value(val) {
            out.insert(key.to_uppercase(), shell_val);
        }
    }
    out
}

/// A `[spira]` value as the string every reader sees; `None` for a value with no scalar or list shape.
pub(crate) fn shell_value(val: &toml::Value) -> Option<String> {
    Some(match val {
        toml::Value::String(s) => s.clone(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Array(items) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| v.to_string())
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    })
}

/// Renders `[spira]` as quoted `KEY=value` lines — `spira-config export --sh` — for the
/// bash callers this schema has not replaced yet. Only scalar and list fields have a bash
/// shape; tables (`repo`, `persona`) are not exported.
pub fn export_sh(doc: &SpiraToml) -> String {
    let mut out = String::new();
    for (key, val) in spira_string_map(doc) {
        out.push_str(&key);
        out.push('=');
        out.push_str(&shell_quote(&val));
        out.push('\n');
    }
    out
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Sets one dotted path (`spira.prod`, `spira.max_live_dwarves`) to a leaf JSON value on `doc`.
/// Shared by `set_path`'s two attempts, below.
fn set_path_leaf(
    reg: &registry::Registry,
    doc: &SpiraToml,
    path: &str,
    leaf_value: serde_json::Value,
) -> Result<SpiraToml, String> {
    let path = alias_repo_land(path);
    let segs: Vec<&str> = path.split('.').collect();
    let Some((leaf, parents)) = segs.split_last() else {
        return Err("set: empty path".to_string());
    };
    let mut json = serde_json::to_value(doc).map_err(|e| e.to_string())?;
    if let ["spira", field] = segs.as_slice() {
        let rk = reg
            .by_field(field)
            .ok_or_else(|| format!("spira.{field}: unknown field `{field}`"))?;
        let table = json
            .as_object_mut()
            .expect("a document is an object")
            .entry("spira")
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        if table.is_null() {
            *table = serde_json::Value::Object(Default::default());
        }
        let table = table
            .as_object_mut()
            .ok_or_else(|| "spira: not a table".to_string())?;
        if leaf_value.is_null() {
            table.remove(*field);
        } else {
            let v: toml::Value = serde_json::from_value(leaf_value.clone())
                .map_err(|e| format!("spira.{field}: {e}"))?;
            if let Some(e) = type_error(&rk.ty, &v) {
                return Err(format!("spira.{field}: {e}"));
            }
            table.insert(field.to_string(), leaf_value);
        }
        return serde_json::from_value(json).map_err(|e| e.to_string());
    }
    let mut cur = &mut json;
    for seg in parents {
        if !cur.is_object() {
            *cur = serde_json::Value::Object(Default::default());
        }
        cur = cur
            .as_object_mut()
            .expect("just made an object")
            .entry(seg.to_string())
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
    }
    if !cur.is_object() {
        *cur = serde_json::Value::Object(Default::default());
    }
    cur.as_object_mut()
        .expect("just made an object")
        .insert(leaf.to_string(), leaf_value);
    serde_path_to_error::deserialize(json).map_err(|e| {
        let p = e.path().to_string();
        if p.is_empty() {
            e.inner().to_string()
        } else {
            format!("{p}: {}", e.inner())
        }
    })
}

/// `text` with only the keys that differ between `old` and `new` changed: every other line —
/// comments, order, quoting, empty strings — stays byte-identical. A whole-file re-serialise
/// rewrites keys the caller never named.
pub fn edit_text(text: &str, old: &SpiraToml, new: &SpiraToml) -> Result<String, String> {
    edit_text_forcing(text, old, new, &[])
}

/// [`edit_text`] where each of `forced` is written even when `old` already reads as `new`: a
/// value the reader dropped as unknown is still in the file.
fn edit_text_forcing(
    text: &str,
    old: &SpiraToml,
    new: &SpiraToml,
    forced: &[&str],
) -> Result<String, String> {
    let mut edited: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut old_v = toml::Value::try_from(old).map_err(|e| e.to_string())?;
    for path in forced {
        remove_at(&mut old_v, path);
    }
    let new_v = toml::Value::try_from(new).map_err(|e| e.to_string())?;
    let mut path = Vec::new();
    diff_apply(edited.as_table_mut(), &mut path, Some(&old_v), Some(&new_v))?;
    Ok(edited.to_string())
}

fn diff_apply(
    root: &mut toml_edit::Table,
    path: &mut Vec<String>,
    old: Option<&toml::Value>,
    new: Option<&toml::Value>,
) -> Result<(), String> {
    if old == new {
        return Ok(());
    }
    if let (Some(toml::Value::Table(o)), Some(toml::Value::Table(n))) = (old, new) {
        let keys: std::collections::BTreeSet<&String> = o.keys().chain(n.keys()).collect();
        for k in keys {
            path.push(k.clone());
            diff_apply(root, path, o.get(k), n.get(k))?;
            path.pop();
        }
        return Ok(());
    }
    let Some((leaf, parents)) = path.split_last() else {
        return Ok(());
    };
    let mut cur: &mut dyn toml_edit::TableLike = root;
    for seg in parents {
        if new.is_none() && cur.get(seg).is_none() {
            return Ok(());
        }
        let entry = cur.entry(seg).or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        cur = entry
            .as_table_like_mut()
            .ok_or_else(|| format!("{}: not a table", parents.join(".")))?;
    }
    let Some(new) = new else {
        cur.remove(leaf);
        return Ok(());
    };
    let mut wrap = toml::map::Map::new();
    wrap.insert(leaf.clone(), new.clone());
    let doc: toml_edit::DocumentMut = toml::to_string(&wrap)
        .map_err(|e| e.to_string())?
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut item = doc.as_table().get(leaf).cloned().ok_or("lost the value")?;
    if let (Some(prev), toml_edit::Item::Value(v)) =
        (cur.get(leaf).and_then(|i| i.as_value()), &mut item)
    {
        *v.decor_mut() = prev.decor().clone();
    }
    cur.insert(leaf, item);
    Ok(())
}

/// Sets one dotted path (`spira.prod`, `spira.instance`, `spira.max_live_dwarves`) to a value
/// given as a plain command-line string, for `spira-config set` — the writer `deploy.sh`,
/// `install.sh` and `conf.sh`'s own `spira_config_set` shell helper use once nothing writes
/// `spira.conf`'s `KEY=value` lines anymore. Goes through a JSON round-trip rather than a
/// hand-written per-field match arm, so a field this schema already knows needs no writer of
/// its own; `deny_unknown_fields` still refuses a path this schema does not carry, via the
/// same `serde` deserialize the rest of this crate validates through.
///
/// TRIES THE VALUE AS A STRING FIRST, because most fields here are paths and names, and a
/// literal like `"3"` must stay the string `"3"` when the field is one of those — only a
/// field the schema itself types as a number or bool (`max_live_dwarves`, `queue_batch_max`, ...)
/// ever takes the second attempt, which parses the same text as JSON and retries. Reports the
/// first (string) attempt's error when both fail, since "expected u32" names the fix; the
/// generic JSON-parse failure on a bare word does not.
pub fn set_path(doc: &SpiraToml, path: &str, value: &str) -> Result<SpiraToml, String> {
    set_path_with(registry::for_process()?, doc, path, value)
}

/// [`set_path`] typed against `reg` rather than this process's release: a staged release's
/// registry declares keys the installed one does not yet.
pub fn set_path_with(
    reg: &registry::Registry,
    doc: &SpiraToml,
    path: &str,
    value: &str,
) -> Result<SpiraToml, String> {
    if let Ok(list @ serde_json::Value::Array(_)) = serde_json::from_str::<serde_json::Value>(value)
    {
        if let Ok(d) = set_path_leaf(reg, doc, path, list) {
            return Ok(d);
        }
    }
    let as_string_err =
        match set_path_leaf(reg, doc, path, serde_json::Value::String(value.to_string())) {
            Ok(d) => return Ok(d),
            Err(e) => e,
        };
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(value) {
        if !parsed.is_string() {
            if let Ok(d) = set_path_leaf(reg, doc, path, parsed) {
                return Ok(d);
            }
        }
    }
    Err(as_string_err)
}

/// Removes one dotted path's value from `doc`, for `spira-config unset` — the writer side of
/// retiring a key (`dwarves.sh unset`'s fleet ceiling) without leaving an empty string behind.
/// A JSON null deserializes to `None` for every `Option<T>` field this schema has, and `toml`
/// omits a `None` field entirely on serialization, so the key simply stops appearing in the
/// document — never a leftover `key = ""` a reader would have to know means "unset".
///
/// A RETIRED key (`spira.<key>` in [`RETIRED_SPIRA_KEYS`], `repo.<name>.<key>` in
/// [`RETIRED_REPO_KEYS`]) is not a field any more, so it cannot be nulled; `validate` already
/// dropped it from `doc`, and writing `doc` back is what removes it from the file. Unsetting
/// one is therefore the document unchanged, never an "unknown field" refusal — that refusal
/// would leave the retired line in the live file with no CLI way to take it out.
pub fn unset_path(doc: &SpiraToml, path: &str) -> Result<SpiraToml, String> {
    unset_path_with(registry::for_process()?, doc, path)
}

/// [`unset_path`] typed against `reg`; see [`set_path_with`].
pub fn unset_path_with(
    reg: &registry::Registry,
    doc: &SpiraToml,
    path: &str,
) -> Result<SpiraToml, String> {
    if is_retired_path(path) {
        return Ok(doc.clone());
    }
    set_path_leaf(reg, doc, path, serde_json::Value::Null)
}

/// `text` without the retired key at `path`, every other line untouched.
pub fn remove_retired_text(text: &str, path: &str) -> Result<String, String> {
    let mut edited: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut cur: &mut dyn toml_edit::TableLike = edited.as_table_mut();
    let segs: Vec<&str> = path.split('.').collect();
    let Some((leaf, parents)) = segs.split_last() else {
        return Ok(text.to_string());
    };
    for seg in parents {
        match cur.get_mut(seg).and_then(|i| i.as_table_like_mut()) {
            Some(t) => cur = t,
            None => return Ok(text.to_string()),
        }
    }
    cur.remove(leaf);
    Ok(edited.to_string())
}

/// Whether `text` holds any item, known to the release or not, at `path`.
pub fn text_has_key(text: &str, path: &str) -> bool {
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    let mut cur: &dyn toml_edit::TableLike = doc.as_table();
    let mut segs = path.split('.').peekable();
    while let Some(seg) = segs.next() {
        if segs.peek().is_none() {
            return cur.contains_key(seg);
        }
        match cur.get(seg).and_then(|i| i.as_table_like()) {
            Some(t) => cur = t,
            None => return false,
        }
    }
    false
}

/// Whether `text` holds a table (a whole section, such as `persona.batcher`) at `path`.
pub fn text_has_table(text: &str, path: &str) -> bool {
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    let mut cur: &dyn toml_edit::TableLike = doc.as_table();
    for seg in path.split('.') {
        match cur.get(seg).and_then(|i| i.as_table_like()) {
            Some(t) => cur = t,
            None => return false,
        }
    }
    true
}

/// Whether `err` is `unset` of a section the file lacks: nulling a table is not a type error
/// for an absent table, it is nothing to do.
pub fn is_null_section_refusal(err: &str) -> bool {
    err.contains("invalid type: null")
}

/// Whether `path` names a retired key (see [`unset_path`]).
pub fn is_retired_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('.').collect();
    match parts.as_slice() {
        ["spira", key] => RETIRED_SPIRA_KEYS.iter().any(|r| r.key == *key),
        ["repo", _, key] => RETIRED_REPO_KEYS.iter().any(|r| r.key == *key),
        _ => false,
    }
}

/// `spira-config set` for several paths at once, as a library call: read and validate
/// `file`, apply every `(path, value)` with [`set_path`], re-validate the result, and write
/// it with [`write_atomic`] — all or nothing. For a Rust caller that must change two keys
/// together (queue's land-mode transition writes `mode` and `base` as one fact), so the
/// document is never observed with one written and not the other.
pub fn set_paths_in_file(
    file: &std::path::Path,
    pairs: &[(&str, &str)],
    by: writers::Writer,
) -> Result<(), String> {
    edit_paths_in_file(file, pairs, &[], by)
}

/// [`set_paths_in_file`]'s sibling for clearing: each dotted path's value is removed, siblings kept.
pub fn unset_paths_in_file(file: &std::path::Path, paths: &[&str]) -> Result<(), String> {
    // Nothing is set, so no record takes this class.
    edit_paths_in_file(file, &[], paths, writers::Writer::Program)
}

/// Sets and clears in one write.
pub(crate) fn edit_paths_in_file(
    file: &std::path::Path,
    sets: &[(&str, &str)],
    unsets: &[&str],
    by: writers::Writer,
) -> Result<(), String> {
    let lock = lock_config(file).map_err(|e| format!("{}: {e}", file.display()))?;
    edit_locked(&lock, file, sets, unsets, by)
}

/// [`edit_paths_in_file`] for a caller that already holds `file`'s lock.
pub(crate) fn edit_locked(
    lock: &ConfigLock,
    file: &std::path::Path,
    sets: &[(&str, &str)],
    unsets: &[&str],
    by: writers::Writer,
) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let before = if text.trim().is_empty() {
        SpiraToml::default()
    } else {
        validate(&text)?
    };
    let mut doc = before.clone();
    for (path, value) in sets {
        doc = set_path(&doc, path, value)?;
    }
    for path in unsets {
        doc = unset_path(&doc, path)?;
    }
    let forced: Vec<&str> = sets
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| {
            before.unknown_values.keys().any(|k| {
                k.strip_prefix(path)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['[', '.']))
            })
        })
        .collect();
    let out = edit_text_forcing(&text, &before, &doc, &forced)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    // An unreadable record refuses before the layer changes.
    writers::read(file)?;
    commit_edit(lock, file, &text, &out)?;
    let wrote: Vec<_> = sets.iter().map(|(path, _)| (*path, by)).collect();
    writers::record(file, &out, &wrote)
}

/// The last step of every library write: validate, stage the repo-map mirror (whose refusal
/// refuses the whole write), then replace the config and the map.
fn commit_edit(
    lock: &ConfigLock,
    file: &std::path::Path,
    old: &str,
    new: &str,
) -> Result<(), String> {
    validate(new)?;
    let mirror = repos::stage_mirror(file, old, new, None)?;
    write_locked(lock, file, new)?;
    mirror.map_or(Ok(()), |m| m.commit_or_restore(file, old))
}

/// Removes each `[<table>.<name>]` table (`publish.<name>`) from `file` in one write; other
/// tables stay as written. Returns whether any was there.
pub fn remove_named_tables_in_file(
    file: &std::path::Path,
    tables: &[&str],
    name: &str,
) -> Result<bool, String> {
    let lock = lock_config(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let before = validate(&text)?;
    let mut json = serde_json::to_value(&before).map_err(|e| e.to_string())?;
    let mut removed = false;
    for table in tables {
        removed |= json
            .get_mut(table)
            .and_then(|t| t.as_object_mut())
            .is_some_and(|t| t.remove(name).is_some());
    }
    if !removed {
        return Ok(false);
    }
    let doc: SpiraToml = serde_json::from_value(json).map_err(|e| e.to_string())?;
    let out = edit_text(&text, &before, &doc).map_err(|e| format!("{}: {e}", file.display()))?;
    writers::read(file)?;
    commit_edit(&lock, file, &text, &out)?;
    writers::record(file, &out, &[])?;
    Ok(true)
}

/// The complete fixture `spira.toml` (`spira/testlib/complete.toml`: every key declared, with
/// fixture paths) — what a test resolves against now that nothing is defaulted. `SPIRA_<KEY>`
/// pairs in `declare` are written as `spira.<key>`, the only place a value can come from.
#[cfg(test)]
pub(crate) fn fixture_doc(declare: &std::collections::BTreeMap<String, String>) -> SpiraToml {
    process::load_fixture_registry();
    let mut d =
        validate(&process::complete_fixture_text()).expect("the complete fixture validates");
    for (k, v) in declare {
        if let Some(rest) = k.strip_prefix("SPIRA_") {
            if let Ok(n) = set_path(&d, &format!("spira.{}", rest.to_ascii_lowercase()), v) {
                d = n;
            }
        }
    }
    d
}

/// [`fixture_doc`] written to `<dir>/spira.toml`, its path returned: for a test that resolves
/// through a process-level entry point, which reads only the file `SPIRA_TOML` names.
#[cfg(test)]
pub(crate) fn fixture_toml_file(
    dir: &std::path::Path,
    declare: &std::collections::BTreeMap<String, String>,
) -> PathBuf {
    let p = dir.join(FILE_NAME);
    serialize_and_write(&p, &fixture_doc(declare)).expect("the fixture writes");
    p
}

#[cfg(test)]
mod tests;
