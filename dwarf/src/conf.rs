//! Typed views of the snapshot: the persona (`Rune`) and conf.sh's resolution (`Conf`),
//! with dwarf.sh's defaults for every key it defaulted inline.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::seam::Snapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPrompt {
    Append,
    Replace,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rune {
    pub name: String,
    pub labels: String,
    pub exclude_labels: String,
    pub single_flight: bool,
    pub elastic: bool,
    pub lease_minutes: Option<u32>,
    pub heartbeat_seconds: u64,
    pub timeout_seconds: Option<u64>,
    pub memory_prefixes: String,
    pub statute_core: String,
    pub tools: String,
    /// RUNE_PERMISSIONS=enforced: the agent refuses a tool call RUNE_TOOLS does not name.
    pub enforced: bool,
    /// RUNE_DENIED_TOOLS: refused whatever allows it, when enforced.
    pub denied_tools: String,
    pub project_instructions: String,
    pub system_prompt: SystemPrompt,
    pub groom_escalation_check: bool,
    pub graph_only: bool,
    /// RUNE_BUILDS=1: the persona compiles, so each session leases an owned build directory
    /// (sp-ke0uk8). Every other rune leases none.
    pub builds: bool,
    /// RUNE_REACTIVE=1: called by an event and over the party's limits.
    pub reactive: bool,
    /// RUNE_ENV: the extra variables this rune's model environment carries.
    pub env: Vec<String>,
    /// RUNE_BINS: release binaries this rune's model has on PATH beside `model-bin/`.
    pub bins: Vec<String>,
    pub requires_build_spec: bool,
    pub habits: bool,
    pub static_prompt: bool,
    /// The session is not shown its item's notes.
    pub notes_withheld: bool,
}

fn get<'a>(m: &'a BTreeMap<String, String>, k: &str) -> Option<&'a str> {
    m.get(k).map(|s| s.as_str()).filter(|s| !s.is_empty())
}

fn num<T: std::str::FromStr>(m: &BTreeMap<String, String>, k: &str) -> Option<T> {
    get(m, k).and_then(|s| s.trim().parse().ok())
}

/// A comma-separated field, empty items dropped.
fn list(m: &BTreeMap<String, String>, k: &str) -> Vec<String> {
    get(m, k)
        .map(|v| {
            v.split(',')
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

impl Rune {
    /// The allowed and denied rules the tools fence judges; `None` for a rune that enforces none.
    pub fn fenced_rules(&self, scratch: &Path) -> Option<(String, String)> {
        let fill = |l: &str| l.replace("{{SCRATCH}}", &scratch.display().to_string());
        self.enforced
            .then(|| (fill(&self.tools), fill(&self.denied_tools)))
    }

    /// The built-in tools the session is offered: those `tools` names, and the skill tool where
    /// the repository's own skills load.
    fn offered_tools(&self) -> String {
        let mut names = std::collections::BTreeSet::new();
        for name in crate::tools_fence::tool_names(&self.tools) {
            // A rule on either writing tool covers both.
            if name == "Edit" || name == "Write" {
                names.extend(["Edit", "Write"]);
            } else {
                names.insert(name);
            }
        }
        if self.project_instructions != "none" {
            names.insert("Skill");
        }
        names.into_iter().collect::<Vec<_>>().join(",")
    }

    /// The agent's flags for what this rune's model is offered and may do. Unenforced, no call of
    /// an offered tool is refused.
    pub fn permission_args(&self, scratch: &Path) -> Vec<String> {
        let tools = self
            .tools
            .replace("{{SCRATCH}}", &scratch.display().to_string());
        let offered = self.offered_tools();
        let mut a = vec![
            "--tools",
            offered.as_str(),
            "--allowedTools",
            tools.as_str(),
        ];
        if self.enforced {
            // Reads anywhere: a session reads logs outside its worktree. Writes stay with `tools`.
            a.extend(["--permission-mode", "dontAsk", "--add-dir", "/"]);
            if !self.denied_tools.is_empty() {
                a.extend(["--disallowedTools", self.denied_tools.as_str()]);
            }
        } else {
            a.push("--dangerously-skip-permissions");
        }
        a.into_iter().map(str::to_string).collect()
    }

    pub fn from_vars(name: &str, v: &BTreeMap<String, String>) -> Rune {
        Rune {
            name: name.to_string(),
            labels: get(v, "RUNE_LABELS").unwrap_or("").to_string(),
            exclude_labels: get(v, "RUNE_EXCLUDE_LABELS").unwrap_or("").to_string(),
            single_flight: get(v, "RUNE_SINGLE_FLIGHT") == Some("1"),
            elastic: get(v, "RUNE_ELASTIC") == Some("1"),
            lease_minutes: num(v, "RUNE_LEASE_MINUTES"),
            heartbeat_seconds: num(v, "RUNE_HEARTBEAT_SECONDS").unwrap_or(30),
            timeout_seconds: num(v, "RUNE_TIMEOUT_SECONDS"),
            memory_prefixes: get(v, "RUNE_MEMORY_PREFIXES").unwrap_or("law-").to_string(),
            statute_core: get(v, "RUNE_STATUTE_CORE").unwrap_or("").to_string(),
            tools: get(v, "RUNE_TOOLS")
                .unwrap_or("Bash,Read,Edit,Write,Glob,Grep")
                .to_string(),
            enforced: get(v, "RUNE_PERMISSIONS") == Some("enforced"),
            denied_tools: get(v, "RUNE_DENIED_TOOLS").unwrap_or("").to_string(),
            project_instructions: get(v, "RUNE_PROJECT_INSTRUCTIONS")
                .unwrap_or("")
                .to_string(),
            system_prompt: if get(v, "RUNE_SYSTEM_PROMPT") == Some("replace") {
                SystemPrompt::Replace
            } else {
                SystemPrompt::Append
            },
            groom_escalation_check: get(v, "RUNE_GROOM_ESCALATION_CHECK") == Some("1"),
            graph_only: get(v, "RUNE_GRAPH_ONLY") == Some("1"),
            builds: get(v, "RUNE_BUILDS") == Some("1"),
            reactive: get(v, "RUNE_REACTIVE") == Some("1"),
            env: list(v, "RUNE_ENV"),
            bins: list(v, "RUNE_BINS"),
            requires_build_spec: get(v, "RUNE_REQUIRES_BUILD_SPEC") == Some("1"),
            habits: get(v, "RUNE_HABITS") == Some("1"),
            static_prompt: get(v, "RUNE_STATIC_PROMPT") == Some("1"),
            notes_withheld: get(v, "RUNE_NOTES_WITHHELD").is_some_and(|s| !s.is_empty()),
        }
    }

    /// `rune_lease_seconds`: minutes × 60, 10 minutes when undeclared.
    pub fn lease_seconds(&self) -> i64 {
        self.lease_minutes.unwrap_or(10) as i64 * 60
    }

    /// "Builder <builder@spira>" — `${RUNE^}`.
    pub fn mail_from(&self) -> String {
        let mut c = self.name.chars();
        let cap = match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => String::new(),
        };
        format!("{cap} <{}@spira>", self.name)
    }
}

/// `rune_fenced`: Ok, or the two log lines it prints before refusing.
pub fn fenced(name: &str, labels: &str, scope: &str) -> Result<(), Vec<String>> {
    if labels.is_empty() {
        return Err(vec![format!(
            "FENCE {name}: RUNE_LABELS is empty — that predicate selects the whole database."
        )]);
    }
    if scope.is_empty() || labels.split(',').any(|l| l == scope) {
        return Ok(());
    }
    Err(vec![
        format!("FENCE {name}: RUNE_LABELS='{labels}' does not require '{scope}' (SPIRA_SCOPE_LABEL)."),
        format!("FENCE {name}: Add '{scope}' to it, or set SPIRA_SCOPE_LABEL= to allow unrestricted scope."),
    ])
}

/// Converted old jobs one shipping pass uploads.
pub const LAKE_OLD_BATCH: usize = 100;
/// Most raw logs one ship-pass removes; a backlog drains over several passes.
pub const LAKE_REMOVE_BATCH: usize = 500;
pub const DEFAULT_TRACE_MARK: &str = "=== spira attempt";

/// conf.sh's resolution, with dwarf.sh's inline defaults.
#[derive(Debug, Clone, Default)]
pub struct Conf {
    pub v: BTreeMap<String, String>,
    pub home: PathBuf,
    pub run: PathBuf,
    /// The repo registry (`spira_config::repos`, sp-37rmg "wave 4.11"), built once from this
    /// same snapshot instead of shelling to `repo_root`/`repo_land`/`spira_home_repo` per
    /// call — the biggest wall-clock win the whole family offers, per wave4-decomposition.md's
    /// own cost note. Built by the door `spira-config repo` uses, so both name the same checkouts.
    pub repos: spira_config::repos::Registry,
}

pub const DEFAULT_CAPACITY_BACKOFF: i64 = 900;

impl Conf {
    pub fn new(snap: &Snapshot, home: &Path) -> Conf {
        let run = PathBuf::from(snap.vars.get("SPIRA_RUN").cloned().unwrap_or_default());
        let repos = spira_config::repos::Registry::from_env_checkout(snap.vars.clone(), home);
        Conf {
            v: snap.vars.clone(),
            home: home.to_path_buf(),
            run,
            repos,
        }
    }
    /// A REGISTERED key's declared value — never a default (per Ryan 2026-10-05, round 2:
    /// a missing key is an error, never a value — `Conf::i`'s old `unwrap_or(0)` silently
    /// turned a missing `SPIRA_CAPACITY_PROBE_WINDOW` into 0 and broke a `left >
    /// probe_window` check in production shape; that was a default in disguise). `Conf`
    /// may only ever be built from a COMPLETE resolved config — production's
    /// `merge_resolved_config` (every registered key, via `resolve_for_process`), tests'
    /// `complete_vars()` — so a key truly ABSENT here is an invariant violation in how
    /// this `Conf` was built, not a legitimate "unset", and panics naming it. A key
    /// PRESENT with a declared empty string (a real, resolved "" — several registered
    /// keys mean exactly that, e.g. SPIRA_SCOPE_LABEL's "no scope exclusion") is not
    /// missing and passes straight through. A NON-registered key (SPIRA_TOML_FILE,
    /// SPIRA_WORKFLOW_RUN_CONSIDERED, ...) must go through [`Conf::or`]/[`Conf::n`]
    /// instead — those are the ones that may legitimately be absent.
    pub fn s(&self, k: &str) -> String {
        match self.v.get(k) {
            Some(v) => v.clone(),
            None => panic!("Conf::s({k:?}): key is absent from a Conf that must be built from a complete config — this is an invariant violation, not a value"),
        }
    }
    /// A key that MAY legitimately be absent (never registered, or an ad hoc override) —
    /// `d` on absence or on a declared-but-empty value alike, matching conf.sh's own
    /// `${VAR:=d}` (unset or empty both take the default). Never use this for a
    /// registered key just to dodge [`Conf::s`]'s panic — register the gap in the test
    /// fixture instead.
    pub fn or(&self, k: &str, d: &str) -> String {
        get(&self.v, k).unwrap_or(d).to_string()
    }
    /// [`Conf::or`]'s numeric twin, for a key that may legitimately be absent.
    pub fn n(&self, k: &str, d: i64) -> i64 {
        num(&self.v, k).unwrap_or(d)
    }
    /// [`Conf::s`]'s numeric twin: a REGISTERED key's declared value, parsed — never a
    /// default. Absent is the same invariant violation `Conf::s` panics on; present but
    /// not a valid integer is a malformed config, also named and panicked on, never a
    /// silent 0.
    pub fn i(&self, k: &str) -> i64 {
        match self.v.get(k) {
            Some(v) => v.trim().parse().unwrap_or_else(|e| panic!("Conf::i({k:?}): {v:?} does not parse as an integer: {e}")),
            None => panic!("Conf::i({k:?}): key is absent from a Conf that must be built from a complete config — this is an invariant violation, not a value"),
        }
    }
    /// Whether a key that may legitimately be absent is explicitly set and non-empty —
    /// "false" for absence is this accessor's actual job (an ad hoc override's own
    /// presence check), not a disguised default.
    pub fn set_nonempty(&self, k: &str) -> bool {
        get(&self.v, k).is_some()
    }
    pub fn db(&self) -> String {
        self.s("SPIRA_DB")
    }
    pub fn ask_label(&self) -> String {
        self.s("SPIRA_ASK_LABEL")
    }
    /// No Rust-side default: `spira/conf.d/SPIRA_SUBMITTED_LABEL` already defaults this
    /// to "spira-submitted", supplied through `self.v` the same way every other
    /// registered key is (per Ryan 2026-10-05: one source of config).
    pub fn submitted_label(&self) -> String {
        self.s("SPIRA_SUBMITTED_LABEL")
    }
    pub fn overlay(&self) -> PathBuf {
        PathBuf::from(self.s("SPIRA_RUNES_OVERLAY"))
    }
    pub fn trace_mark(&self) -> String {
        self.or("SPIRA_TRACE_MARK", DEFAULT_TRACE_MARK)
    }
    /// No Rust-side default: SPIRA_AGENT is registered (its `spira/conf.d` entry is
    /// PROCEDURAL — conf-gen.sh could not auto-extract conf.sh's own inline default — but
    /// the resolved document still carries a real value, same as production's own
    /// spira.toml).
    pub fn agent(&self) -> String {
        self.s("SPIRA_AGENT")
    }
    pub fn ledger(&self) -> PathBuf {
        self.run.join("dwarf-ledger.log")
    }
    // ---- capacity pause (family K, wave 4.26) -----------------------------------------
    //
    // SPIRA_CAPACITY_PAUSE/_BACKOFF/_PROBE_LAST/_WITHDRAWN are lib.sh literals, not
    // spira-config registry keys (wave4-decomposition.md (b): "ad hoc overrides... never
    // conf.sh's"), same footing as SPIRA_TRACE_MARK above. An operator override reaches
    // `Conf` because `main.rs` merges these four names out of the process environment
    // explicitly (`merge_capacity_env`) — there is no bash seam round trip to ask for them
    // any more now that this crate owns the logic.

    pub fn capacity_pause(&self) -> PathBuf {
        get(&self.v, "SPIRA_CAPACITY_PAUSE")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.run.join("capacity-pause"))
    }
    pub fn capacity_backoff(&self) -> i64 {
        self.n("SPIRA_CAPACITY_BACKOFF", DEFAULT_CAPACITY_BACKOFF)
    }
    pub fn capacity_probe_last(&self) -> PathBuf {
        get(&self.v, "SPIRA_CAPACITY_PROBE_LAST")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.run.join("capacity-probe-last"))
    }
    pub fn capacity_withdrawn(&self) -> PathBuf {
        get(&self.v, "SPIRA_CAPACITY_WITHDRAWN")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.run.join("capacity-withdrawn"))
    }
    /// SPIRA_CAPACITY_PROBE_WINDOW/_INTERVAL/_TIMEOUT: registered spira-config keys
    /// (`spira/conf.d/SPIRA_CAPACITY_PROBE_*`), so these DO come through `resolve()`.
    pub fn capacity_probe_window(&self) -> i64 {
        self.i("SPIRA_CAPACITY_PROBE_WINDOW")
    }
    pub fn capacity_probe_interval(&self) -> i64 {
        self.i("SPIRA_CAPACITY_PROBE_INTERVAL")
    }
    pub fn capacity_probe_timeout(&self) -> u64 {
        self.i("SPIRA_CAPACITY_PROBE_TIMEOUT").max(1) as u64
    }
    /// `capacity_probe`'s own default: no literal fallback — the builder persona's
    /// resolved model, so a model change never needs a second edit here.
    pub fn capacity_probe_model(&self) -> String {
        // `.or(_, "")`, not the strict `Conf::s`: this accessor's own contract is "unset
        // (or empty) falls through to the persona's resolved model" — that fallthrough is
        // this function's explicit business logic, not `Conf` silently defaulting, so an
        // absent SPIRA_CAPACITY_PROBE_MODEL (a registered key, but one some test fixtures
        // narrower than `complete_vars()` still omit on purpose, to exercise exactly this
        // fallthrough) must not panic here. SPIRA_TOML_FILE is not registered at all.
        let m = self.or("SPIRA_CAPACITY_PROBE_MODEL", "");
        if !m.is_empty() {
            return m;
        }
        persona_model("builder", &self.s("SPIRA_TOML")).unwrap_or_else(|e| {
            eprintln!("dwarf: FATAL: {e}");
            std::process::exit(1)
        })
    }
}

/// Wave 4.26: an explicit env override for the four `SPIRA_CAPACITY_*` lib.sh literals
/// reaches `Conf` the same way `SPIRA_TRACE_MARK` always has, without asking the bash
/// seam for them (there is no bash implementation left to ask).
pub fn merge_capacity_env(snap: &mut crate::seam::Snapshot, env: &BTreeMap<String, String>) {
    for k in [
        "SPIRA_CAPACITY_PAUSE",
        "SPIRA_CAPACITY_BACKOFF",
        "SPIRA_CAPACITY_PROBE_LAST",
        "SPIRA_CAPACITY_WITHDRAWN",
    ] {
        if let Some(v) = env.get(k) {
            snap.vars.entry(k.to_string()).or_insert_with(|| v.clone());
        }
    }
}

/// `persona.<name>.model`, from the one source of config: the spec `$SPIRA_TOML` names, layers
/// and all (per Ryan 2026-10-05). Undeclared is a refusal naming the key — never a built-in
/// model, which once launched every persona on `claude-opus-5` whatever its config said.
pub fn persona_model(name: &str, spec: &str) -> Result<String, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    let doc = spira_config::load(Path::new(&spec))?;
    doc.persona
        .get(name)
        .map(|p| p.model.clone())
        .filter(|m| !m.is_empty())
        .ok_or_else(|| format!("persona.{name}.model is not declared in {spec}"))
}

/// `persona.<name>.escalation_model`: the model a twice-rejected bead's claim runs on; `None`
/// when the persona declares none (its claims then keep the persona's own model).
pub fn persona_escalation_model(name: &str, spec: &str) -> Option<String> {
    let doc = spira_config::load(Path::new(&spec)).ok()?;
    doc.persona
        .get(name)?
        .escalation_model
        .clone()
        .filter(|m| !m.is_empty())
}

/// `persona.<name>.launch_policy` resolved against the document at `spec`: `None` when the persona
/// sets none. A policy that cannot be honoured is an `Err` naming the key, never the persona's
/// own launch.
pub fn persona_launch_policy(
    name: &str,
    spec: &str,
) -> Result<Option<spira_config::launch::Policy>, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    spira_config::launch::policy_of(&spira_config::load(Path::new(spec))?, name)
}

/// `persona.<name>.sign_ins`: the sign-ins the rune's sessions pick from, in list order; empty when
/// unset (the default Claude sign-in). A config that cannot be read is an `Err`, never empty: a
/// rune put on its own account must not fall back to the default one.
pub fn persona_sign_ins(name: &str, spec: &str) -> Result<Vec<spira_config::SignInEntry>, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    let doc = spira_config::load(Path::new(&spec))?;
    Ok(doc
        .persona
        .get(name)
        .map(|p| p.sign_in_entries())
        .unwrap_or_default())
}

/// The program a persona's own `agent` names, found as `SPIRA_AGENT` is: a path as given, a bare
/// name on `path`. One that is not there is refused by name; the caller never runs another.
pub fn resolve_own_agent(persona: &str, agent: &str, path: &str) -> Result<String, String> {
    let found = if agent.contains('/') {
        crate::escape::is_executable(Path::new(agent)).then(|| agent.to_string())
    } else {
        crate::escape::find_on_path(path, agent, crate::escape::is_executable)
    };
    found.ok_or_else(|| {
        format!("persona.{persona}.agent {agent:?} is not an executable program — not starting a session")
    })
}

/// What `persona.<name>` keeps its capacity pauses per: the sign-ins its sessions use and the agent program it names, when it does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonaAccounts {
    pub dirs: Vec<PathBuf>,
    pub agent: Option<String>,
}

impl PersonaAccounts {
    /// The pause scopes, as `PersonaSection::pause_scopes` names them.
    pub fn scopes(&self) -> Vec<PathBuf> {
        match (&self.agent, self.dirs.is_empty()) {
            (Some(a), true) => vec![spira_config::claude_usage::agent_scope(a)],
            _ => self.dirs.clone(),
        }
    }
}

/// [`PersonaAccounts`] of `name` from `spec`; a config that cannot be read is an `Err`.
pub fn persona_accounts(name: &str, spec: &str) -> Result<PersonaAccounts, String> {
    Ok(PersonaAccounts {
        dirs: persona_sign_ins(name, spec)?
            .into_iter()
            .map(|e| e.path)
            .collect(),
        agent: spira_config::persona_agent(spec, name)?,
    })
}

/// [`PersonaAccounts::scopes`] of `name` from `spec`.
pub fn persona_pause_scopes(name: &str, spec: &str) -> Result<Vec<PathBuf>, String> {
    Ok(persona_accounts(name, spec)?.scopes())
}

/// Where the harness's `spira/` directory is: `--home`, else `SPIRA_HOME`, else
/// `$SPIRA_RELEASE/spira` — declared, never searched for. A refusal names what is missing.
pub fn resolve_home(flag: Option<&str>, env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    let p = match flag {
        Some(f) => PathBuf::from(f),
        None => spira_config::resolve::locate_home(env)?,
    };
    if p.join("lib.sh").is_file() && p.join("runes").is_dir() {
        Ok(p)
    } else {
        Err(format!(
            "{} is not the harness's spira/ directory (no lib.sh and runes/)",
            p.display()
        ))
    }
}

/// Wave 4.8 ("retire conf re-import seams in Rust"): `_dwarf_snapshot`'s bash seam used to
/// read every registered key back out of the subprocess that had just sourced
/// `lib.sh`/`conf.sh` — a second, bash-shaped derivation of values
/// `spira_config::resolve()` already computes in-process. This merges that in-process
/// answer into `snap.vars` instead, via `entry().or_insert()` so nothing the seam itself
/// still supplies (`seam::SNAPSHOT_VARS` — every `RUNE_*`, ...) is ever
/// overridden, matching conf.sh's own `${VAR:=default}` rule.
///
/// `SPIRA_HOME`/`SPIRA_REPO`/`SPIRA_REPO_DERIVED` are inserted explicitly: `resolve()`
/// deliberately never produces them (per-copy facts — see `spira_config::resolve::
/// ResolveInput`'s own doc), but [`Conf::new`] builds this process's `spira_config::repos::
/// Registry` straight out of `snap.vars`, and that registry's own `repo_root`/
/// `spira_home_repo` logic needs all three to tell an explicit `SPIRA_REPO` override apart
/// from one that merely fell out of where this copy of the harness sits.
///
/// NOT BEST-EFFORT ANY MORE (sp-1cdgq round 3): a containment refusal or an unreadable
/// registry used to leave `snap.vars` exactly as the seam call alone produced it — silently,
/// with no error anywhere. That "best-effort" was what let a missing `conf.d` (production
/// never has one; only a test fixture's `--home` ever does) resolve every registered
/// key to nothing while looking like a clean run (sp-8qm8g, then sp-1cdgq itself, same
/// defect twice). `resolve_for_process`'s `Err` is now the caller's problem: surfaced here,
/// not swallowed, so `main.rs` can refuse to start rather than run a dwarf short the config
/// it believes it has.
pub fn merge_resolved_config(
    snap: &mut crate::seam::Snapshot,
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let repo_derived = spira_config::resolve::derive_repo_filesystem(home);
    let repo = env
        .get("SPIRA_REPO")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_derived.clone());
    snap.vars
        .entry("SPIRA_HOME".into())
        .or_insert_with(|| home.to_string_lossy().into_owned());
    snap.vars
        .entry("SPIRA_REPO".into())
        .or_insert_with(|| repo.to_string_lossy().into_owned());
    snap.vars
        .entry("SPIRA_REPO_DERIVED".into())
        .or_insert_with(|| repo_derived.to_string_lossy().into_owned());
    // Unconditional insert, not `.entry().or_insert()` (per Ryan 2026-10-05: one source of
    // config). `resolved.values` is spira-config's own resolution of $SPIRA_TOML for every
    // key spira/conf.d registers — today this never collides with anything the bash seam
    // call above actually supplies (`seam::SNAPSHOT_VARS`, the live allow-list, carries no
    // registered key since wave 4.8; every registered name is resolved only here), but an `or_insert` left a stale or
    // accidentally-reintroduced seam value free to outrank the resolved one if that ever
    // changed. The registered keys this resolves are the ONE source; they win outright.
    let resolved = spira_config::resolve::resolve_for_process(home, &repo, env)?;
    // The spec itself travels with the config it resolved (persona tables are read from it).
    if let Some(t) = env.get("SPIRA_TOML") {
        snap.vars.insert("SPIRA_TOML".into(), t.clone());
    }
    for (k, v) in resolved.values {
        snap.vars.insert(k, v);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(tdva0eu)]
    #[test]
    fn rune_defaults_match_dwarf_sh() {
        let f = Rune::from_vars("builder", &vars(&[("RUNE_LABELS", "spira,plan")]));
        assert!(!f.single_flight);
        assert_eq!(f.heartbeat_seconds, 30);
        assert_eq!(f.lease_seconds(), 600);
        assert_eq!(f.memory_prefixes, "law-");
        assert_eq!(f.tools, "Bash,Read,Edit,Write,Glob,Grep");
        assert_eq!(f.system_prompt, SystemPrompt::Append);
        assert_eq!(f.mail_from(), "Builder <builder@spira>");
        let g = Rune::from_vars(
            "x",
            &vars(&[
                ("RUNE_LEASE_MINUTES", "90"),
                ("RUNE_SYSTEM_PROMPT", "replace"),
            ]),
        );
        assert_eq!(g.lease_seconds(), 5400);
        assert_eq!(g.system_prompt, SystemPrompt::Replace);
    }

    #[test_id(tws9y49)]
    #[test]
    fn fence_rules() {
        assert!(fenced("b", "", "").is_err());
        assert!(fenced("b", "plan", "").is_ok());
        assert!(fenced("b", "spira,plan", "spira").is_ok());
        let e = fenced("b", "plan,spirax", "spira").unwrap_err();
        assert_eq!(e.len(), 2);
        assert!(e[0].contains("does not require 'spira'"));
    }

    fn reads_rune_model(src: &str) -> bool {
        src.contains("${RUNE_MODEL") || src.contains("$RUNE_MODEL")
    }

    #[test_id(tqnigev)]
    #[test]
    fn no_launcher_scrapes_a_model_out_of_the_rune_or_hardcodes_one() {
        assert!(
            reads_rune_model("--model \"${RUNE_MODEL:-x}\""),
            "the matcher can see its offender"
        );
        assert!(!reads_rune_model(include_str!("../../spira/lib.sh")));
        let concierge = include_str!("../../concierge.sh");
        assert!(!reads_rune_model(concierge));
        assert!(concierge.contains("MODEL=\"$(persona_model \"$RUNE\")\""));
    }

    #[test_id(t95r3w0)]
    #[test]
    fn persona_model_reads_the_declared_model_and_refuses_an_undeclared_one() {
        let dir = testkit::TempDir::new("dwarf-conf");
        let base = dir.join("base.toml");
        let over = dir.join("over.toml");
        std::fs::write(&base, "[persona.builder]\nmodel = \"claude-x\"\n").unwrap();
        std::fs::write(&over, "[persona.builder]\nmodel = \"claude-y\"\n").unwrap();
        let spec = format!("{}:{}", base.display(), over.display());
        assert_eq!(
            persona_model("builder", &spec),
            Ok("claude-y".to_string()),
            "the layered spec, later layer wins"
        );
        let e = persona_model("czar", &spec).unwrap_err();
        assert!(e.contains("persona.czar.model is not declared"), "{e}");
    }
}
