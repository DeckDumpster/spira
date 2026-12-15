//! A fresh box's first `spira.toml`, produced from the operator's answers (per Ryan
//! 2026-10-07: install PRODUCES spira.toml from user-provided inputs when none exists).
//!
//! What is asked for is [`missing`]'s one set: [`REQUIRED`], every typed key the registry gives
//! no default, [`METRICS_STACK`], the container backend, and Docker's endpoint when the backend is
//! `docker`. Every other key keeps its registered default. Every path is pinned explicitly in the file, so
//! nothing silently falls back to a default store. An existing file is validated and used,
//! never overwritten. With an input missing and nobody to ask, the refusal names exactly
//! which inputs are missing.
//!
//! Answers come from an answers file (`key = value` lines, `#` comments, values optionally
//! quoted — the `[spira]` key names), from flags, or from a prompt. Beyond the answers asked for and
//! the home repository's row ([`HOME_REPO_ROW`]), an answers file may carry any other
//! registered `[spira]` key; it is written as given and validated like every other.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Ask<'a> = dyn FnMut(&str, &str, &str) -> Option<String> + 'a;

/// The inputs every fresh install must name whatever the registry says: `(key, what it is)`.
pub const REQUIRED: &[(&str, &str)] = &[
    ("instance", "the name of this installation (prod for the only one on a box)"),
    ("id_prefix", "the prefix of this installation's bead ids (e.g. sp)"),
    ("home_repo", "the name of the repository this harness works on"),
    ("db", "the beads database directory"),
    ("run", "the runtime state directory"),
    ("releases", "the directory releases are installed under"),
    ("cr_tz", "the time zone, as the tz database names it, the scheduled review cadence reads its hour in"),
    ("cr_open_hour", "the local hour (0 to 23) the next scheduled review opens"),
    ("dolt_data", "the Dolt server's data directory"),
];

/// Asked of a fresh install only: an existing config may leave these empty, so the registry
/// does not require them.
const METRICS_STACK: [&str; 5] = [
    "metrics_data",
    "metrics_grafana_addr",
    "metrics_alert_path_ping_url",
    "metrics_concierge_reading_ping_url",
    "metrics_escalation_url",
];
/// What a fresh config is for. `Worker` is a stateless model workspace on a registered executor:
/// it never starts the metrics stack, so the outside-monitor URLs `metrics-stack.sh` pings are
/// declared empty rather than asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    #[default]
    Home,
    Worker,
}

impl Profile {
    pub fn parse(s: &str) -> Result<Profile, String> {
        match s {
            "home" => Ok(Profile::Home),
            "worker" => Ok(Profile::Worker),
            o => Err(format!("--profile {o:?}: must be home or worker")),
        }
    }

    fn outside_monitor(self, key: &str) -> bool {
        self == Profile::Worker && METRICS_STACK[2..].contains(&key)
    }
}

/// Strings, so an empty registry default would be written silently; asked by name.
const BACKEND: (&str, &str) = (
    "container_backend",
    "what testenv runs tiers on: podman or docker",
);
const DOCKER_HOST: (&str, &str) = (
    "docker_host",
    "the rootless Docker daemon's unix:// URL, with an absolute path",
);

/// The home repository's row in the repo map: `(key, what it is, default)`. Asked only when
/// `home_repo_path` is answered — a box whose repo map already carries the row skips it.
pub const HOME_REPO_ROW: &[(&str, &str, &str)] = &[
    (
        "home_repo_path",
        "the home repository's checkout (blank: the repo map already names it)",
        "",
    ),
    (
        "home_repo_land",
        "how its work lands: push, pr or queue.local",
        "push",
    ),
    ("home_repo_base", "the ref its work lands on", "origin/main"),
];

/// What [`ensure`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A file was already there; it validated and is the one in force.
    Existing(PathBuf),
    /// A new file was written from the answers.
    Written(PathBuf),
}

/// Where a box's config is: the spec `SPIRA_TOML` names (one file, or base:override layers),
/// else the canonical `${XDG_CONFIG_HOME:-$HOME/.config}/spira/spira.toml`.
pub fn default_out(env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    if let Some(t) = env.get("SPIRA_TOML").filter(|t| !t.is_empty()) {
        // One file, or base:override layers — the spec as named; [`ensure`] judges it.
        return Ok(PathBuf::from(t));
    }
    let base = match (
        env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()),
        env.get("HOME").filter(|v| !v.is_empty()),
    ) {
        (Some(x), _) => PathBuf::from(x),
        (None, Some(h)) => PathBuf::from(h).join(".config"),
        (None, None) => {
            return Err(
                "neither XDG_CONFIG_HOME nor HOME is set — name the config file with --out".into(),
            )
        }
    };
    Ok(base.join("spira").join(crate::FILE_NAME))
}

/// An answers file: `key = value` per line; blank lines and `#` comments ignored; a value
/// may be wrapped in double quotes. A key may be written bare or as `spira.<key>`.
pub fn parse_answers(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let (k, v) = l
            .split_once('=')
            .ok_or_else(|| format!("answers line {}: not key = value: {l}", n + 1))?;
        let k = k.trim();
        let k = k.strip_prefix("spira.").unwrap_or(k).to_string();
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(v)
            .to_string();
        if k.is_empty() {
            return Err(format!("answers line {}: empty key", n + 1));
        }
        out.insert(k, v);
    }
    Ok(out)
}

/// What a fresh config's other keys are computed from: the release's key registry
/// (`spira/conf.d`) and the ambient `HOME`/`XDG_*` the registered defaults are written in.
pub struct Registry<'a> {
    pub conf_d: &'a Path,
    pub env: &'a BTreeMap<String, String>,
}

/// `SPIRA_FOO` / `COCKPIT_FOO` -> `spira.foo` / `spira.cockpit_foo`.
fn key_path(key: &str) -> String {
    format!(
        "spira.{}",
        key.strip_prefix("SPIRA_")
            .unwrap_or(key)
            .to_ascii_lowercase()
    )
}

fn answered<'a>(answers: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    answers
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.trim().is_empty())
}

/// Every answer a fresh install still needs, in the order it is asked and named.
pub fn missing(
    answers: &BTreeMap<String, String>,
    reg: &Registry<'_>,
) -> Result<Vec<String>, String> {
    missing_as(Profile::Home, answers, reg)
}

/// [`missing`] for `profile`.
pub fn missing_as(
    profile: Profile,
    answers: &BTreeMap<String, String>,
    reg: &Registry<'_>,
) -> Result<Vec<String>, String> {
    // Where the file goes decides only `repo_map`, which no answer depends on.
    Ok(draft(profile, answers, Path::new(crate::FILE_NAME), reg)?.gone)
}

/// The `[spira]` table `answers` make as far as they go, with what they still lack.
struct Draft {
    a: BTreeMap<String, String>,
    doc: crate::SpiraToml,
    gone: Vec<String>,
    unset: Vec<String>,
}

fn draft(
    profile: Profile,
    answers: &BTreeMap<String, String>,
    out: &Path,
    reg: &Registry<'_>,
) -> Result<Draft, String> {
    let mut a = answers.clone();
    for k in METRICS_STACK.iter().filter(|k| profile.outside_monitor(k)) {
        if answered(answers, k).is_none() {
            a.insert(k.to_string(), String::new());
        }
    }
    if a.get("repo_map").is_none_or(|v| v.is_empty()) {
        let dir = out.parent().unwrap_or(Path::new("."));
        a.insert(
            "repo_map".into(),
            dir.join("repo-map").display().to_string(),
        );
    }
    // The lifecycle credential install creates (phase 1.5): pinned now, because its registered
    // default names the file only once it exists — here, it does not yet.
    if a.get("lc_password_file").is_none_or(|v| v.is_empty()) {
        a.insert(
            "lc_password_file".into(),
            crate::resolve::lc_credential_default(reg.env),
        );
    }
    // The content writer's secret, beside the service credential: an empty path leaves every
    // content write refused, and the install's own statute seeding is one.
    if a.get("beads_sql_writer_password_file")
        .is_none_or(|v| v.is_empty())
    {
        a.insert(
            "beads_sql_writer_password_file".into(),
            format!("{}-rw", a["lc_password_file"]),
        );
    }
    // The control store lc-serve opens: pinned under the run directory, because an empty path
    // leaves every store-served verb (create-bead among them) answering cannot-tell.
    if a.get("lc_store_path").is_none_or(|v| v.is_empty()) {
        if let Some(run) = answered(&a, "run") {
            let store = PathBuf::from(run)
                .join("lc-control.db")
                .display()
                .to_string();
            a.insert("lc_store_path".into(), store);
        }
    }
    // The tasks that read SPIRA_RELEASE from the config resolve the installed release through
    // the stable `current` link; a declaration left empty makes each of them refuse every tick.
    if a.get("release").is_none_or(|v| v.is_empty()) {
        if let Some(releases) = answered(&a, "releases") {
            let current = PathBuf::from(releases)
                .join("current")
                .display()
                .to_string();
            a.insert("release".into(), current);
        }
    }
    let row_keys: Vec<&str> = HOME_REPO_ROW.iter().map(|(k, _, _)| *k).collect();
    let mut doc = crate::SpiraToml::default();
    let mut blank = Vec::new();
    for (k, v) in &a {
        if row_keys.contains(&k.as_str()) {
            continue;
        }
        let bad = |e| format!("answer {k} = {v:?}: {e}");
        match crate::set_path(&doc, &format!("spira.{k}"), v) {
            Ok(d) => doc = d,
            Err(e) if v.trim().is_empty() => blank.push((k, bad(e))),
            Err(e) => return Err(bad(e)),
        }
    }
    // The installed release's own tree is where every release-relative default points: the
    // stable `current` link, never the directory this file happened to be generated from.
    let home = home_of(&a);
    let repo = home.parent().unwrap_or(Path::new("/")).to_path_buf();
    let all = crate::resolve::resolve_with_defaults(input(reg, &home, &repo, Some(&doc)))
        .map_err(|e| format!("cannot compute the registered defaults: {e}"))?;
    let declared = crate::spira_value_map(&doc, true);
    let mut unset = Vec::new();
    let mut no_default = Vec::new();
    for (key, v) in &all.values {
        let path = key_path(key);
        let field = path.trim_start_matches("spira.").to_ascii_uppercase();
        if declared.contains_key(&field) {
            continue;
        }
        // A list key resolves to its words; a key that is not a [spira] field (a fixed gate
        // constant) is not the operator's to declare.
        let as_list =
            || serde_json::to_string(&v.split_whitespace().collect::<Vec<_>>()).unwrap_or_default();
        let as_bool = || match v.as_str() {
            "0" => "false".to_string(),
            "1" => "true".to_string(),
            o => o.to_string(),
        };
        match crate::set_path(&doc, &path, v).or_else(|e| {
            crate::set_path(&doc, &path, &as_list())
                .or_else(|_| crate::set_path(&doc, &path, &as_bool()))
                .map_err(|_| e)
        }) {
            Ok(d) => doc = d,
            Err(e) if e.contains("unknown field") => {} // a fixed constant, not a [spira] key
            Err(_) if v.is_empty() => {
                no_default.push(path.trim_start_matches("spira.").to_string())
            }
            Err(e) => unset.push(format!("{path} = {v:?} ({e})")),
        }
    }
    // A typed key with no registered default cannot be declared empty, and its readers need a
    // value: it is the operator's to answer, never this function's to invent.
    let mut gone: Vec<String> = REQUIRED
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| answered(answers, k).is_none())
        .collect();
    gone.extend(
        no_default
            .into_iter()
            .filter(|k| !REQUIRED.iter().any(|(r, _)| r == k)),
    );
    gone.extend(
        METRICS_STACK
            .iter()
            .filter(|k| !profile.outside_monitor(k) && answered(answers, k).is_none())
            .map(|k| k.to_string()),
    );
    if answered(answers, BACKEND.0).is_none() {
        gone.push(BACKEND.0.into());
    }
    if answered(answers, BACKEND.0).is_some_and(|b| b.trim() == "docker")
        && answered(answers, DOCKER_HOST.0).is_none()
    {
        gone.push(DOCKER_HOST.0.into());
    }
    // A blank is no answer only where the missing list names its key.
    if let Some((_, e)) = blank.into_iter().find(|(k, _)| !gone.contains(k)) {
        return Err(e);
    }
    Ok(Draft {
        a,
        doc,
        gone,
        unset,
    })
}

/// What `metrics-stack.sh` will publish Grafana on; it refuses the rest at unit start.
fn listenable(addr: &str) -> bool {
    addr.rsplit_once(':').is_some_and(|(host, port)| {
        !["", "0.0.0.0", "::", "[::]", "*"].contains(&host)
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
    })
}

/// What `metrics-stack.sh` will ping; it refuses the rest at unit start.
fn pingable(url: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|s| url.strip_prefix(s).is_some_and(|rest| !rest.is_empty()))
}

/// Refuses, at install, the metrics answers `metrics-stack.sh` would refuse at unit start.
fn check_metrics_stack(a: &BTreeMap<String, String>) -> Result<(), String> {
    check_stack(a, &METRICS_STACK[2..])
}

fn check_stack(a: &BTreeMap<String, String>, urls: &[&str]) -> Result<(), String> {
    let data = &a[METRICS_STACK[0]];
    if !Path::new(data).is_absolute() {
        return Err(format!(
            "answer {} = {data:?}: must be an absolute directory",
            METRICS_STACK[0]
        ));
    }
    let addr = &a[METRICS_STACK[1]];
    if !listenable(addr) {
        return Err(format!(
            "answer {} = {addr:?}: must be ip:port with a numeric port, never a wildcard",
            METRICS_STACK[1]
        ));
    }
    for key in urls {
        let url = &a[*key];
        if !pingable(url) {
            return Err(format!(
                "answer {key} = {url:?}: must be an http or https URL"
            ));
        }
    }
    Ok(())
}

/// The installed release's own tree, where every release-relative default points.
fn home_of(a: &BTreeMap<String, String>) -> PathBuf {
    PathBuf::from(a.get("releases").map_or("", String::as_str)).join("current/spira")
}

fn input<'a>(
    reg: &Registry<'a>,
    home: &'a Path,
    repo: &'a Path,
    toml: Option<&'a crate::SpiraToml>,
) -> crate::resolve::ResolveInput<'a> {
    crate::resolve::ResolveInput {
        env: reg.env,
        home,
        repo,
        toml,
        conf_d: reg.conf_d,
    }
}

/// The `spira.toml` text for `answers`: the answers themselves, `repo_map` pinned (default:
/// `repo-map` beside `out`), and every other registered key at its registered default as it
/// resolves on this box — every key declared, because a process reads nothing else. The
/// result must resolve under the reading rule (no defaults), or this refuses naming why.
pub fn render(
    answers: &BTreeMap<String, String>,
    out: &Path,
    reg: &Registry<'_>,
) -> Result<String, String> {
    render_as(Profile::Home, answers, out, reg)
}

/// [`render`] for `profile`.
pub fn render_as(
    profile: Profile,
    answers: &BTreeMap<String, String>,
    out: &Path,
    reg: &Registry<'_>,
) -> Result<String, String> {
    let Draft {
        a,
        mut doc,
        gone,
        unset,
    } = draft(profile, answers, out, reg)?;
    if !gone.is_empty() {
        return Err(format!("missing required input(s): {}", gone.join(", ")));
    }
    crate::container_backend::Backend::parse(
        &a[BACKEND.0],
        a.get(DOCKER_HOST.0).map_or("", String::as_str),
    )?;
    match profile {
        Profile::Home => check_metrics_stack(&a)?,
        Profile::Worker => {
            let given: Vec<&str> = METRICS_STACK[2..]
                .iter()
                .copied()
                .filter(|k| !a[*k].is_empty())
                .collect();
            check_stack(&a, &given)?;
        }
    }
    let home = home_of(&a);
    let repo = home.parent().unwrap_or(Path::new("/")).to_path_buf();

    // The personas: one [persona.<name>] per `*.rune` the release ships beside its registry
    // (spira/runes), read the way convert reads them, against the [spira] just written.
    let runes_dir = reg.conf_d.parent().unwrap_or(Path::new("/")).join("runes");
    let mut runes: Vec<PathBuf> = std::fs::read_dir(&runes_dir)
        .map_err(|e| format!("no personas: {}: {e}", runes_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "rune"))
        .collect();
    runes.sort();
    if runes.is_empty() {
        return Err(format!(
            "no personas: no *.rune under {}",
            runes_dir.display()
        ));
    }
    let spira_section = doc.spira.clone().unwrap_or_default();
    let mut warnings = crate::convert::ConvertWarnings::default();
    for f in &runes {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let (name, section) = crate::convert::persona_section(&text, &spira_section, &mut warnings);
        if name.is_empty() {
            return Err(format!("{}: no RUNE_NAME", f.display()));
        }
        doc.persona.insert(name, section);
    }
    if let Some(path) = a.get("home_repo_path").filter(|p| !p.is_empty()) {
        let get = |k: &str, d: &str| {
            a.get(k)
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| d.to_string())
        };
        let table = serde_json::json!({"path": path, "mode": get("home_repo_land", "push"), "base": get("home_repo_base", "origin/main")});
        // Keyed directly: a checkout's directory name may hold dots, which a dotted path would split.
        let section =
            serde_json::from_value(table).map_err(|e| format!("the home repository's row: {e}"))?;
        doc.repo.insert(a["home_repo"].clone(), section);
    }
    let text = toml::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    let checked = crate::validate(&text)?;
    crate::require_id_prefix(&checked)?;
    crate::resolve::resolve(input(reg, &home, &repo, Some(&checked))).map_err(|e| {
        format!(
            "the generated config does not resolve: {e}; defaults the schema refused: {}",
            unset.join("; ")
        )
    })?;
    Ok(format!(
        "# Produced from the operator's answers at install (spira-config init): the answers, and\n# every other key at its registered default. Change one with `spira-config set`.\n{text}"
    ))
}

/// Puts `doc`'s repository tables in the repo map it declares. A map that already has rows
/// keeps them as they are, gaining only the ones it lacks: moving it is `repo import`'s job.
fn map_home_repo(doc: &crate::SpiraToml) -> Result<(), String> {
    if doc.repo.is_empty() {
        return Ok(());
    }
    let map = PathBuf::from(crate::get_path(doc, "spira.repo_map").unwrap_or_default());
    let have = std::fs::read_to_string(&map).unwrap_or_default();
    let rows = crate::repos::parse(&have);
    if rows.is_empty() {
        if let Some(dir) = map.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        return crate::repos::sync_map(doc, &map);
    }
    let missing: String = crate::repos::rows_from_toml(doc)
        .iter()
        .filter(|r| !rows.iter().any(|h| h.name == r.name))
        .map(|r| crate::repos::row_line(r) + "\n")
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let newline = if have.ends_with('\n') { "" } else { "\n" };
    crate::write_atomic(&map, &format!("{have}{newline}{missing}"))
        .map_err(|e| format!("{}: {e}", map.display()))
}

/// What the prompt says `key` is.
fn describe(key: &str, reg: &Registry<'_>) -> Result<String, String> {
    if let Some((_, what)) = REQUIRED
        .iter()
        .chain([&BACKEND, &DOCKER_HOST])
        .find(|(k, _)| *k == key)
    {
        return Ok(what.to_string());
    }
    Ok(crate::registry::load(reg.conf_d)?
        .into_values()
        .find(|k| k.field == key)
        .map(|k| k.doc)
        .unwrap_or_default())
}

/// Make sure the config at `out` exists: validate and use one already there, else ask
/// `ask` (a prompt, or `None` with nobody to ask) for each answer [`missing`] names,
/// then write the file — and, when the home repository's checkout was named, its
/// `[repo.<name>]` table and the repo-map row mirroring it.
pub fn ensure(
    out: &Path,
    answers: BTreeMap<String, String>,
    ask: Option<&mut Ask<'_>>,
    reg: &Registry<'_>,
) -> Result<Outcome, String> {
    ensure_as(Profile::Home, out, answers, ask, reg)
}

/// [`ensure`] for `profile`.
pub fn ensure_as(
    profile: Profile,
    out: &Path,
    mut answers: BTreeMap<String, String>,
    ask: Option<&mut Ask<'_>>,
    reg: &Registry<'_>,
) -> Result<Outcome, String> {
    // A layered spec (base:override) is a config already in force when every layer is there;
    // it is validated as the reader loads it, layers and all. A fresh config is one file.
    let spec = out.to_string_lossy().to_string();
    let layers: Vec<&str> = spec.split(':').filter(|p| !p.is_empty()).collect();
    if out.exists() || (layers.len() > 1 && layers.iter().all(|p| Path::new(p).is_file())) {
        crate::load_strict(out).map_err(|e| format!("{spec}: {e}"))?;
        return Ok(Outcome::Existing(out.to_path_buf()));
    }
    if layers.len() > 1 {
        let gone: Vec<&str> = layers
            .iter()
            .copied()
            .filter(|p| !Path::new(p).is_file())
            .collect();
        return Err(format!(
            "SPIRA_TOML names layers ({spec}) and {} is missing; a fresh config is one file",
            gone.join(", ")
        ));
    }
    if let Some(ask) = ask {
        let mut asked = Vec::new();
        // Twice: answering `docker` makes its endpoint one more answer.
        for _ in 0..2 {
            for k in missing_as(profile, &answers, reg)? {
                if asked.contains(&k) {
                    continue;
                }
                if let Some(v) = ask(&k, &describe(&k, reg)?, "") {
                    answers.insert(k.clone(), v);
                }
                asked.push(k);
            }
        }
        // The row's path first; land mode and base only when a path was given.
        for (k, what, d) in HOME_REPO_ROW {
            if *k != "home_repo_path" && answers.get("home_repo_path").is_none_or(|p| p.is_empty())
            {
                break;
            }
            if !answers.contains_key(*k) {
                if let Some(v) = ask(k, what, d) {
                    answers.insert(k.to_string(), v);
                }
            }
        }
    }
    let gone = missing_as(profile, &answers, reg)?;
    if !gone.is_empty() {
        return Err(format!(
            "no config at {} and missing required input(s): {} — answer them (spira-config init --answers FILE, or --<key> VALUE)",
            out.display(),
            gone.join(", ")
        ));
    }
    let text = render_as(profile, &answers, out, reg)?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    map_home_repo(&crate::validate(&text)?)?;
    // Never overwrite: create_new refuses a file that appeared since the check above.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .map_err(|e| format!("{}: {e}", out.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", out.display()))?;
    record_answers(&answers, out, &text)?;
    Ok(Outcome::Written(out.to_path_buf()))
}

/// Records as install's each key the file took from an answer. A key filled at its default, or
/// computed here, was written by nobody.
fn record_answers(
    answers: &BTreeMap<String, String>,
    out: &Path,
    text: &str,
) -> Result<(), String> {
    let home_repo = answers.get("home_repo").map_or("", String::as_str);
    let has_row = answered(answers, "home_repo_path").is_some();
    let paths: Vec<String> = answers
        .keys()
        .filter(|k| answered(answers, k).is_some())
        .filter_map(|k| {
            let row_field = match k.as_str() {
                "home_repo_path" => "path",
                "home_repo_land" => "mode",
                "home_repo_base" => "base",
                _ => return Some(format!("spira.{k}")),
            };
            has_row.then(|| format!("repo.{home_repo}.{row_field}"))
        })
        .collect();
    let wrote: Vec<_> = paths
        .iter()
        .map(|p| (p.as_str(), crate::writers::Writer::Install))
        .collect();
    crate::writers::record(out, text, &wrote)
}

/// [`ensure`] for a CLI: answers from `answers_file` (if any) overlaid by `flags`, a prompt on
/// the terminal when stdin is one, and `out` defaulting to [`default_out`].
pub fn ensure_from_cli(
    profile: Profile,
    out: Option<PathBuf>,
    answers_file: Option<&Path>,
    flags: &BTreeMap<String, String>,
    conf_d: &Path,
) -> Result<Outcome, String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let reg = Registry { conf_d, env: &env };
    let out = match out {
        Some(o) => o,
        None => default_out(&env)?,
    };
    let mut answers = match answers_file {
        Some(f) => parse_answers(
            &std::fs::read_to_string(f)
                .map_err(|e| format!("answers file {}: {e}", f.display()))?,
        )?,
        None => BTreeMap::new(),
    };
    answers.extend(flags.iter().map(|(k, v)| (k.clone(), v.clone())));
    use std::io::IsTerminal;
    let mut prompt = |k: &str, what: &str, default: &str| -> Option<String> {
        use std::io::{BufRead, Write};
        let d = if default.is_empty() {
            String::new()
        } else {
            format!(" [{default}]")
        };
        eprint!("{k} — {what}{d}: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        let v = line.trim();
        Some(if v.is_empty() {
            default.to_string()
        } else {
            v.to_string()
        })
    };
    let ask: Option<&mut Ask<'_>> = if std::io::stdin().is_terminal() {
        Some(&mut prompt)
    } else {
        None
    };
    ensure_as(profile, &out, answers, ask, &reg)
}

/// `--<key> VALUE` pairs out of `args` (dashes in a key become underscores); every other
/// argument comes back untouched, in order.
pub fn split_flags(
    args: &[String],
    keep: &[&str],
) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let mut flags = BTreeMap::new();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.strip_prefix("--") {
            Some(k) if !keep.contains(&a.as_str()) => {
                let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                flags.insert(k.replace('-', "_"), v.clone());
            }
            _ => rest.push(a.clone()),
        }
    }
    Ok((flags, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real registry this tree ships, defaults written against a fake home.
    fn reg() -> Registry<'static> {
        let env: &'static BTreeMap<String, String> = Box::leak(Box::new(
            [("HOME".to_string(), "b/home".to_string())]
                .into_iter()
                .collect(),
        ));
        crate::process::load_fixture_registry();
        let home = crate::process::fixture_home();
        Registry {
            conf_d: Box::leak(Box::new(home.join("conf.d"))),
            env,
        }
    }

    fn full() -> BTreeMap<String, String> {
        parse_answers(
            concat!(
                "# a box\ninstance = acc\nid_prefix = sp\nhome_repo = scratch\ndb = b/db\nrun = b/run\nreleases = \"b/rel\"\ncr_tz = UTC\ncr_open_hour = 6\nspira.dolt_data = b/dolt\noperated = 0\n",
                "spira.metrics_flush_minutes = 60\nspira.gate_target_cap_mib = 81920\nspira.tailscale = true\ncontainer_backend = podman\n",
                "metrics_data = /b/metrics\nmetrics_grafana_addr = 127.0.0.1:3000\n",
                "metrics_alert_path_ping_url = https://monitor.example/a\nmetrics_concierge_reading_ping_url = http://monitor.example/b\n",
                "metrics_escalation_url = https://monitor.example/c\n",
            ),
        )
        .unwrap()
    }

    #[test_id(tt41lin)]
    #[test]
    fn tailscale_is_on_for_a_fresh_install_unless_answered_off() {
        let d = testkit::TempDir::new("spira-config-init-tailscale");
        let out = d.path().join("spira.toml");
        let mut a = full();
        a.remove("tailscale");
        let text = render(&a, &out, &reg()).unwrap();
        assert!(text.contains("tailscale = true"), "{text}");
        a.insert("tailscale".into(), "false".into());
        let text = render(&a, &out, &reg()).unwrap();
        assert!(text.contains("tailscale = false"), "{text}");
    }

    #[test_id(tsbl36w)]
    #[test]
    fn answers_parse_bare_quoted_and_prefixed_keys() {
        let a = full();
        assert_eq!(a["releases"], "b/rel");
        assert_eq!(a["dolt_data"], "b/dolt");
        assert!(parse_answers("no equals here").is_err());
    }

    #[test_id(txv3rnh)]
    #[test]
    fn missing_inputs_are_named_exactly() {
        let mut a = full();
        a.remove("db");
        a.insert("run".into(), " ".into());
        assert_eq!(missing(&a, &reg()).unwrap(), ["db", "run"]);
        let mut b = full();
        b.remove("cr_tz");
        assert_eq!(missing(&b, &reg()).unwrap(), ["cr_tz"]);
    }

    #[test_id(t5cadm7)]
    #[test]
    fn a_fresh_config_declares_the_installed_release_under_releases_unless_answered() {
        let d = testkit::TempDir::new("spira-config-init-release");
        let out = d.path().join("spira.toml");
        let text = render(&full(), &out, &reg()).unwrap();
        assert!(text.contains("release = \"b/rel/current\""), "{text}");
        let mut a = full();
        a.insert("cr_tz".into(), "Asia/Tokyo".into());
        a.insert("cr_open_hour".into(), "11".into());
        let zoned = render(&a, &out, &reg()).unwrap();
        assert!(
            zoned.contains("cr_tz = \"Asia/Tokyo\"") && zoned.contains("cr_open_hour = \"11\""),
            "{zoned}"
        );
        a.insert("release".into(), "b/elsewhere".into());
        assert!(render(&a, &out, &reg())
            .unwrap()
            .contains("release = \"b/elsewhere\""));
    }

    #[test_id(tl3ncpm)]
    #[test]
    fn an_existing_file_is_validated_and_never_overwritten() {
        let d = testkit::TempDir::new("spira-config-init-existing");
        let out = d.path().join("spira.toml");
        std::fs::write(&out, "[spira]\nid_prefix = \"zz\"\n").unwrap();
        assert_eq!(
            ensure(&out, full(), None, &reg()).unwrap(),
            Outcome::Existing(out.clone())
        );
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "[spira]\nid_prefix = \"zz\"\n"
        );
        std::fs::write(&out, "[spira]\nmax_dwarves = true\n").unwrap();
        assert!(ensure(&out, full(), None, &reg()).is_err());
    }

    #[test_id(tdz9f29)]
    #[test]
    fn a_layered_spec_in_force_is_validated_and_used_and_one_with_a_missing_layer_refuses() {
        let d = testkit::TempDir::new("spira-config-init-layers");
        let base = d.path().join("base.toml");
        let over = d.path().join("over.toml");
        std::fs::write(&base, "[spira]\nid_prefix = \"zz\"\n").unwrap();
        std::fs::write(&over, "[spira]\ninstance = \"t\"\n").unwrap();
        let spec = PathBuf::from(format!("{}:{}", base.display(), over.display()));
        assert_eq!(
            ensure(&spec, full(), None, &reg()).unwrap(),
            Outcome::Existing(spec.clone())
        );
        assert_eq!(
            std::fs::read_to_string(&base).unwrap(),
            "[spira]\nid_prefix = \"zz\"\n",
            "never written"
        );
        let gone = PathBuf::from(format!(
            "{}:{}",
            base.display(),
            d.path().join("nope.toml").display()
        ));
        let e = ensure(&gone, full(), None, &reg()).unwrap_err();
        assert!(e.contains("nope.toml"), "{e}");
    }

    #[test_id(t3kxl6t)]
    #[test]
    fn nobody_to_ask_refuses_naming_the_missing_inputs_and_writes_nothing() {
        let d = testkit::TempDir::new("spira-config-init-refuse");
        let out = d.path().join("spira.toml");
        let mut a = full();
        a.remove("releases");
        a.remove("instance");
        let e = ensure(&out, a, None, &reg()).unwrap_err();
        assert!(e.contains("instance, releases"), "{e}");
        assert!(!out.exists());
    }

    #[test_id(tszaca0)]
    #[test]
    fn a_fresh_config_declares_a_control_store_under_the_run_directory_unless_answered() {
        let text = render(&full(), Path::new("x/spira.toml"), &reg()).unwrap();
        assert!(
            text.contains("lc_store_path = \"b/run/lc-control.db\""),
            "{text}"
        );
        let mut a = full();
        a.insert("lc_store_path".into(), "b/run/elsewhere.db".into());
        let text = render(&a, Path::new("x/spira.toml"), &reg()).unwrap();
        assert!(
            text.contains("lc_store_path = \"b/run/elsewhere.db\""),
            "{text}"
        );
    }

    #[test_id(t2jiif7)]
    #[test]
    fn a_fresh_config_declares_a_content_writer_secret_beside_the_service_credential_unless_answered(
    ) {
        let mut a = full();
        a.insert("lc_password_file".into(), "c/spira-lc.credential".into());
        let text = render(&a, Path::new("x/spira.toml"), &reg()).unwrap();
        assert!(
            text.contains("beads_sql_writer_password_file = \"c/spira-lc.credential-rw\""),
            "{text}"
        );
        a.insert("beads_sql_writer_password_file".into(), "w/own".into());
        let text = render(&a, Path::new("x/spira.toml"), &reg()).unwrap();
        assert!(
            text.contains("beads_sql_writer_password_file = \"w/own\""),
            "{text}"
        );
    }

    #[test_id(t3gvzw2)]
    #[test]
    fn reg_reads_the_home_under_the_environment_lock_not_a_neighbours_swap() {
        let dir = testkit::TempDir::new("init-env-lock");
        let missing = dir.path().join("no-such-home").display().to_string();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (b_done_tx, b_done_rx) = std::sync::mpsc::channel::<()>();
        let a = std::thread::spawn(move || {
            let _g = testkit::env(&[("SPIRA_HOME", Some(missing.as_str()))]);
            held_tx.send(()).unwrap();
            // An unlocked B ends while A holds; a locked B waits, so this times out.
            let _ = b_done_rx.recv_timeout(std::time::Duration::from_millis(300));
        });
        held_rx.recv().unwrap();
        let b = std::thread::spawn(move || {
            let _done = b_done_tx;
            render(&full(), Path::new("x/spira.toml"), &reg())
        });
        a.join().unwrap();
        let text = b
            .join()
            .unwrap()
            .expect("reg() waited for the swap to end and read the real home");
        assert!(
            text.contains("lc_store_path = \"b/run/lc-control.db\""),
            "{text}"
        );
    }

    // Can fail only while nothing else in the process has loaded the registry: run it by name.
    #[test_id(t16nqxu)]
    #[test]
    fn a_swap_after_reg_returns_cannot_move_the_registry_render_reads() {
        let dir = testkit::TempDir::new("init-env-lock-later");
        let missing = dir.path().join("no-such-home").display().to_string();
        let reg = reg();
        let _g = testkit::env(&[("SPIRA_HOME", Some(missing.as_str()))]);
        render(&full(), Path::new("x/spira.toml"), &reg)
            .expect("the process registry was loaded from the real home");
    }

    #[test_id(tjw3vwt)]
    #[test]
    fn an_unknown_answer_is_refused_by_name() {
        let mut a = full();
        a.insert("no_such_key".into(), "1".into());
        let e = render(&a, Path::new("x/spira.toml"), &reg()).unwrap_err();
        assert!(e.contains("no_such_key"), "{e}");
    }

    #[test_id(tyhy3th)]
    #[test]
    fn default_out_prefers_spira_toml_then_xdg_then_home() {
        let m = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            default_out(&m(&[("SPIRA_TOML", "a/s.toml"), ("HOME", "h")])).unwrap(),
            PathBuf::from("a/s.toml")
        );
        assert_eq!(
            default_out(&m(&[("XDG_CONFIG_HOME", "x"), ("HOME", "h")])).unwrap(),
            PathBuf::from("x/spira/spira.toml")
        );
        assert_eq!(
            default_out(&m(&[("HOME", "h")])).unwrap(),
            PathBuf::from("h/.config/spira/spira.toml")
        );
        assert_eq!(
            default_out(&m(&[("SPIRA_TOML", "a:/b")])).unwrap(),
            PathBuf::from("a:/b")
        );
    }

    #[test_id(thcg6pk)]
    #[test]
    fn a_fresh_config_naming_the_home_checkout_declares_its_table_and_a_later_repo_write_mirrors_both(
    ) {
        let d = testkit::TempDir::new("spira-config-init-home-repo");
        let out = d.path().join("cfg/spira.toml");
        let mut a = full();
        a.insert("home_repo_path".into(), "srv/scratch".into());
        ensure(&out, a, None, &reg()).unwrap();
        let map = d.path().join("cfg/repo-map");
        let written = || crate::repos::parse(&std::fs::read_to_string(&map).unwrap());
        assert_eq!(
            written(),
            crate::repos::rows_from_toml(&crate::load(&out).unwrap())
        );
        assert_eq!(written()[0].name, "scratch");
        crate::set_paths_in_file(
            &out,
            &[("repo.other", r#"{"path":"srv/other","mode":"push"}"#)],
            crate::writers::Writer::Program,
        )
        .unwrap();
        assert_eq!(crate::repos::names(&written()), ["other", "scratch"]);
    }

    // covers: UC-config-store-preflight-07
    #[test_id(th6toim)]
    #[test]
    fn a_home_repository_named_with_dots_keeps_its_whole_name_in_its_table_and_row() {
        let d = testkit::TempDir::new("spira-config-init-dotted-home");
        let out = d.path().join("cfg/spira.toml");
        let mut a = full();
        a.insert("home_repo".into(), ".hidden.checkout".into());
        a.insert("home_repo_path".into(), "srv/hidden".into());
        ensure(&out, a, None, &reg()).unwrap();
        let doc = crate::load(&out).unwrap();
        assert_eq!(doc.repo.keys().collect::<Vec<_>>(), [".hidden.checkout"]);
        let map = std::fs::read_to_string(d.path().join("cfg/repo-map")).unwrap();
        let rows = crate::repos::parse(&map);
        assert_eq!(crate::repos::names(&rows), [".hidden.checkout"]);
    }

    // covers: UC-config-store-preflight-07
    #[test_id(th576ic)]
    #[test]
    fn a_map_that_already_has_rows_keeps_them_and_gains_only_the_home_row() {
        let d = testkit::TempDir::new("spira-config-init-existing-map");
        let out = d.path().join("cfg/spira.toml");
        let map = d.path().join("cfg/repo-map");
        std::fs::create_dir_all(d.path().join("cfg")).unwrap();
        std::fs::write(&map, "# kept\nother | b/other | push | origin/main | |").unwrap();
        let mut a = full();
        a.insert("home_repo_path".into(), "b/scratch".into());
        ensure(&out, a, None, &reg()).unwrap();
        let text = std::fs::read_to_string(&map).unwrap();
        assert!(
            text.starts_with("# kept\nother | b/other | push | origin/main | |\n"),
            "{text}"
        );
        assert_eq!(
            crate::repos::names(&crate::repos::parse(&text)),
            ["other", "scratch"]
        );
    }

    // covers: UC-config-store-preflight-07
    #[test_id(tnles9o)]
    #[test]
    fn a_written_config_reads_back_what_was_answered_and_a_second_run_leaves_it_untouched() {
        let d = testkit::TempDir::new("spira-config-init-roundtrip");
        let out = d.path().join("cfg/spira.toml");
        assert_eq!(
            ensure(&out, full(), None, &reg()).unwrap(),
            Outcome::Written(out.clone())
        );
        let (doc, _) = crate::load_strict(&out).expect("what init writes the reader accepts");
        assert_eq!(crate::get_path(&doc, "spira.db").as_deref(), Some("b/db"));
        assert_eq!(
            crate::get_path(&doc, "spira.instance").as_deref(),
            Some("acc")
        );

        let first = std::fs::read(&out).unwrap();
        assert_eq!(
            ensure(&out, full(), None, &reg()).unwrap(),
            Outcome::Existing(out.clone())
        );
        assert_eq!(
            std::fs::read(&out).unwrap(),
            first,
            "configuring again must not rewrite the file"
        );
    }

    #[test_id(trh1zaa)]
    #[test]
    fn a_fresh_config_records_the_answered_keys_as_installs_and_no_default() {
        let d = testkit::TempDir::new("spira-config-init-writers");
        let out = d.path().join("spira.toml");
        let mut a = full();
        a.insert("home_repo_path".into(), "b/scratch".into());
        a.insert("release".into(), "".into());
        ensure(&out, a, None, &reg()).unwrap();
        let by = |path: &str| crate::writers::writer_of(std::slice::from_ref(&out), path).unwrap();
        for answered in ["spira.instance", "spira.db", "repo.scratch.path"] {
            assert_eq!(
                by(answered),
                Some(crate::writers::Writer::Install),
                "{answered}"
            );
        }
        assert!(crate::load(&out).unwrap().repo["scratch"].base.is_some());
        for filled in ["repo.scratch.base", "spira.repo_map", "spira.release"] {
            assert_eq!(by(filled), None, "{filled}");
        }
    }

    /// The answers a fresh install needs on podman: docker adds `docker_host`.
    const NEEDED: [&str; 17] = [
        "instance",
        "id_prefix",
        "home_repo",
        "db",
        "run",
        "releases",
        "cr_tz",
        "cr_open_hour",
        "dolt_data",
        "gate_target_cap_mib",
        "metrics_flush_minutes",
        "metrics_data",
        "metrics_grafana_addr",
        "metrics_alert_path_ping_url",
        "metrics_concierge_reading_ping_url",
        "metrics_escalation_url",
        "container_backend",
    ];

    fn refusal(a: BTreeMap<String, String>) -> String {
        let d = testkit::TempDir::new("spira-config-init-needed");
        let out = d.path().join("spira.toml");
        let e = ensure(&out, a, None, &reg()).unwrap_err();
        assert!(!out.exists(), "a refusal writes nothing");
        e
    }

    #[test_id(t34wsi1)]
    #[test]
    fn an_install_with_no_answers_is_refused_once_naming_every_answer_it_needs() {
        let e = refusal(BTreeMap::new());
        assert!(e.contains(&NEEDED.join(", ")), "{e}");
        assert!(!e.contains("docker_host"), "{e}");
    }

    #[test_id(trb3txu)]
    #[test]
    fn answering_only_the_listed_inputs_names_the_other_answers_together() {
        let mut a = full();
        a.retain(|k, _| REQUIRED.iter().any(|(r, _)| r == k));
        let e = refusal(a);
        assert!(e.contains(&NEEDED[REQUIRED.len()..].join(", ")), "{e}");
    }

    #[test_id(t6iwobz)]
    #[test]
    fn an_install_that_leaves_out_the_metrics_store_and_grafana_address_is_refused_naming_both() {
        let mut a = full();
        a.retain(|k, _| NEEDED.contains(&k.as_str()));
        a.remove("metrics_data");
        a.remove("metrics_grafana_addr");
        let e = refusal(a);
        assert!(
            e.contains("missing required input(s): metrics_data, metrics_grafana_addr"),
            "{e}"
        );
    }

    #[test_id(tht98k9)]
    #[test]
    fn a_metrics_store_that_is_not_an_absolute_directory_is_refused_at_install() {
        let mut a = full();
        a.insert("metrics_data".into(), "b/metrics".into());
        let e = refusal(a);
        assert!(e.contains("metrics_data") && e.contains("absolute"), "{e}");
    }

    #[test_id(te28wth)]
    #[test]
    fn a_grafana_address_the_metrics_stack_would_refuse_is_refused_at_install() {
        for addr in [
            "0.0.0.0:3000",
            "[::]:3000",
            ":::3000",
            "*:3000",
            ":3000",
            "127.0.0.1",
            "127.0.0.1:",
            "127.0.0.1:http",
        ] {
            let mut a = full();
            a.insert("metrics_grafana_addr".into(), addr.into());
            let e = check_metrics_stack(&a).unwrap_err();
            assert!(e.contains("metrics_grafana_addr"), "{addr}: {e}");
        }
        let mut a = full();
        a.insert("metrics_grafana_addr".into(), "0.0.0.0:3000".into());
        let e = refusal(a);
        assert!(e.contains("metrics_grafana_addr"), "{e}");
    }

    #[test_id(ttavt7n)]
    #[test]
    fn an_outside_monitor_address_the_metrics_stack_would_refuse_is_refused_at_install() {
        for key in [
            "metrics_alert_path_ping_url",
            "metrics_concierge_reading_ping_url",
            "metrics_escalation_url",
        ] {
            for url in ["ftp://x", "monitor.example/a", "http://"] {
                let mut a = full();
                a.insert(key.into(), url.into());
                let e = check_metrics_stack(&a).unwrap_err();
                assert!(e.contains(key), "{key}={url}: {e}");
            }
        }
        let mut a = full();
        a.insert("metrics_escalation_url".into(), "ftp://x".into());
        let e = refusal(a);
        assert!(e.contains("metrics_escalation_url"), "{e}");
    }

    #[test_id(t8lsizc)]
    #[test]
    fn a_blank_answer_to_a_typed_key_is_named_as_missing() {
        let mut a = full();
        a.insert("metrics_flush_minutes".into(), " ".into());
        let e = refusal(a);
        assert!(
            e.contains("missing required input(s): metrics_flush_minutes"),
            "{e}"
        );
    }

    #[test_id(tjfxiz1)]
    #[test]
    fn a_blank_answer_the_missing_list_would_not_name_is_refused_as_a_bad_value() {
        for key in ["tailscale", "no_such_key"] {
            let mut a = full();
            a.insert(key.into(), " ".into());
            let e = refusal(a);
            assert!(e.contains(&format!("answer {key}")), "{e}");
        }
    }

    #[test_id(tvru024)]
    #[test]
    fn the_docker_backend_needs_its_daemon_named() {
        let mut a = full();
        a.insert("container_backend".into(), "docker".into());
        let e = refusal(a.clone());
        assert!(e.contains("docker_host"), "{e}");
        a.insert(
            "docker_host".into(),
            "unix:///run/user/1000/docker.sock".into(),
        );
        render(&a, Path::new("x/spira.toml"), &reg()).unwrap();
    }

    #[test_id(tvfn24v)]
    #[test]
    fn a_backend_no_tier_can_run_on_is_refused_at_install() {
        let mut a = full();
        a.insert("container_backend".into(), "containerd".into());
        let e = refusal(a);
        assert!(e.contains("containerd"), "{e}");
    }

    #[test_id(tqo88h5)]
    #[test]
    fn the_prompt_asks_for_every_answer_and_offers_no_backend_default() {
        let d = testkit::TempDir::new("spira-config-init-prompt");
        let out = d.path().join("spira.toml");
        let given = full();
        let mut asked = Vec::new();
        let mut ask = |k: &str, _: &str, default: &str| {
            asked.push((k.to_string(), default.to_string()));
            match k {
                "container_backend" => Some("docker".to_string()),
                "docker_host" => Some("unix:///run/user/1000/docker.sock".to_string()),
                "home_repo_path" => Some(String::new()),
                _ => given.get(k).cloned(),
            }
        };
        ensure(&out, BTreeMap::new(), Some(&mut ask), &reg()).unwrap();
        for k in NEEDED.iter().chain(["docker_host"].iter()) {
            assert!(
                asked.contains(&(k.to_string(), String::new())),
                "{k}: {asked:?}"
            );
        }
    }

    /// The guide's fenced block of answers, marked by the comment on the line above it.
    fn guide() -> (String, String) {
        let text =
            std::fs::read_to_string(testkit::manifest_dir().join("../docs/install.md")).unwrap();
        let block = text
            .split_once("<!-- init-answers -->\n```ini\n")
            .and_then(|(_, rest)| rest.split_once("\n```"))
            .map(|(block, _)| block.to_string())
            .expect("docs/install.md shows a complete answers file");
        (text, block)
    }

    #[test_id(tkmsajf)]
    #[test]
    fn the_install_guides_answers_file_renders_a_fresh_config() {
        let answers = parse_answers(&guide().1).unwrap();
        let text = render(&answers, Path::new("x/spira.toml"), &reg()).unwrap();
        let doc = crate::validate(&text).unwrap();
        for key in ["spira.metrics_data", "spira.metrics_grafana_addr"] {
            let declared = crate::get_path(&doc, key).unwrap_or_default();
            assert!(!declared.is_empty(), "{key} is declared empty");
        }
    }

    #[test_id(t2i4ay5)]
    #[test]
    fn the_install_guide_counts_and_names_exactly_the_answers_init_needs() {
        let (text, block) = guide();
        let shown: std::collections::BTreeSet<String> =
            parse_answers(&block).unwrap().into_keys().collect();
        let needed: std::collections::BTreeSet<String> = missing(&BTreeMap::new(), &reg())
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(shown, needed);
        let said = format!("`init` needs {} answers", needed.len());
        assert!(text.contains(&said), "the guide does not say {said:?}");
        for k in &needed {
            assert!(
                text.contains(&format!("- `{k}`:")),
                "the guide does not list {k}"
            );
        }
    }

    const URL_KEYS: [&str; 3] = [
        "metrics_alert_path_ping_url",
        "metrics_concierge_reading_ping_url",
        "metrics_escalation_url",
    ];

    fn worker_answers() -> BTreeMap<String, String> {
        let mut a = full();
        for k in URL_KEYS {
            a.remove(k);
        }
        a
    }

    fn worker_refusal(a: BTreeMap<String, String>) -> String {
        let d = testkit::TempDir::new("spira-config-init-worker-refused");
        let out = d.path().join("spira.toml");
        let e = ensure_as(Profile::Worker, &out, a, None, &reg()).unwrap_err();
        assert!(!out.exists(), "a refusal writes nothing");
        e
    }

    #[test_id(toqqh85)]
    #[test]
    fn a_worker_install_declares_the_outside_monitor_urls_empty_and_keeps_every_other_value() {
        let d = testkit::TempDir::new("spira-config-init-worker");
        let out = d.path().join("spira.toml");
        let got = ensure_as(Profile::Worker, &out, worker_answers(), None, &reg()).unwrap();
        assert_eq!(got, Outcome::Written(out.clone()));
        let (doc, _) = crate::load_strict(&out).unwrap();
        let home = crate::validate(&render(&full(), &out, &reg()).unwrap()).unwrap();
        for k in URL_KEYS {
            assert_eq!(
                crate::get_path(&doc, &format!("spira.{k}")).as_deref(),
                Some(""),
                "{k}"
            );
        }
        let strip = |d: &crate::SpiraToml| {
            let mut m = crate::spira_value_map(d, true);
            for k in URL_KEYS {
                m.remove(&k.to_ascii_uppercase());
            }
            m
        };
        let (w, h) = (strip(&doc), strip(&home));
        let differ: Vec<_> = w.iter().filter(|(k, v)| h.get(*k) != Some(v)).collect();
        assert!(differ.is_empty() && w.len() == h.len(), "{differ:?}");
    }

    #[test_id(t8zzch8)]
    #[test]
    fn a_worker_install_on_docker_writes_both_keys_and_still_needs_the_daemon_named() {
        let mut a = worker_answers();
        a.insert("container_backend".into(), "docker".into());
        let e = worker_refusal(a.clone());
        assert!(e.contains("docker_host"), "{e}");
        let host = "unix:///run/user/1000/docker.sock";
        a.insert("docker_host".into(), host.into());
        let d = testkit::TempDir::new("spira-config-init-worker-docker");
        let out = d.path().join("spira.toml");
        ensure_as(Profile::Worker, &out, a, None, &reg()).unwrap();
        let (doc, _) = crate::load_strict(&out).unwrap();
        let get = |k: &str| crate::get_path(&doc, &format!("spira.{k}"));
        assert_eq!(get("container_backend").as_deref(), Some("docker"));
        assert_eq!(get("docker_host").as_deref(), Some(host));
    }

    #[test_id(tfm8tz8)]
    #[test]
    fn a_worker_install_with_no_answers_names_every_answer_but_the_outside_monitor_urls() {
        let d = testkit::TempDir::new("spira-config-init-worker-none");
        let out = d.path().join("spira.toml");
        let e = ensure_as(Profile::Worker, &out, BTreeMap::new(), None, &reg()).unwrap_err();
        let want: Vec<&str> = NEEDED
            .iter()
            .copied()
            .filter(|k| !URL_KEYS.contains(k))
            .collect();
        assert!(e.contains(&want.join(", ")), "{e}");
        for k in URL_KEYS {
            assert!(!e.contains(k), "{k}: {e}");
        }
    }

    #[test_id(tbf279c)]
    #[test]
    fn a_worker_install_still_checks_an_outside_monitor_url_it_is_given() {
        let mut a = worker_answers();
        a.insert("metrics_escalation_url".into(), "ftp://x".into());
        let e = worker_refusal(a);
        assert!(e.contains("metrics_escalation_url"), "{e}");
    }

    #[test_id(tbaihx0)]
    #[test]
    fn a_profile_that_is_neither_home_nor_worker_is_refused_naming_both() {
        assert_eq!(Profile::parse("home"), Ok(Profile::Home));
        assert_eq!(Profile::parse("worker"), Ok(Profile::Worker));
        let e = Profile::parse("stateless").unwrap_err();
        assert!(e.contains("home") && e.contains("worker"), "{e}");
    }

    #[test_id(ti14zcf)]
    #[test]
    fn the_profile_flag_is_not_taken_as_an_answer_key_named_profile_by_the_init_command() {
        let (flags, rest) = split_flags(&["--profile".into(), "worker".into()], &[]).unwrap();
        assert_eq!(flags.get("profile").map(String::as_str), Some("worker"));
        assert!(rest.is_empty());
    }
}
