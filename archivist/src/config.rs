//! Resolve the run's configuration: every key below is registered in `spira/conf.d/` and
//! read exactly once, through the one door — `spira_config::process::cfg`/`cfg_parse`,
//! resolved from the file `$SPIRA_TOML` names. A key that fails to resolve is a refusal
//! naming the key; this file carries no default of its own (per Ryan 2026-10-05, one
//! source of config).

use std::path::PathBuf;

pub const RUNE: &str = "archivist";

/// The archivist's own sign-in directory (the least-full of a listed set, its pick logged to
/// stderr), or a refusal naming the key: never the default sign-in.
pub fn sign_in(run: &str) -> Result<Option<PathBuf>, String> {
    let run = PathBuf::from(run);
    let default_pause = match spira_config::process::cfg("SPIRA_CAPACITY_PAUSE") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => run.join("capacity-pause"),
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let signed = dwarf::restrict::sign_in_dir(RUNE, &spira_config::process::spec()?, &run, &default_pause, now)?;
    if let Some(line) = signed.as_ref().and_then(|s| s.pick_line.as_deref()) {
        eprintln!("archivist: {line}");
    }
    Ok(signed.map(|s| s.dir))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pub db: String,
    pub run: String,
    pub runes: String,
    pub token_projects: String,
    pub wiki: Option<String>,
    pub agent: String,
    pub tz: String,
    pub every: u64,
    pub idle: i64,
    pub ctx_warn: i64,
    pub ctx_high: i64,
    pub ctx_limit: i64,
    pub model: String,
    pub timeout: u64,
    pub per_pass: u32,
    pub timeout_retries: u32,
    pub fail_retries: u32,
    pub fail_backoff: u64,
    pub claude_config_dir: Option<PathBuf>,
}

impl Env {
    /// The meter's configuration, from the thresholds and directories this run resolved.
    pub fn meter(&self) -> ctx_meter::Config {
        ctx_meter::Config { warn: self.ctx_warn, high: self.ctx_high, limit: self.ctx_limit, projects: self.token_projects.clone().into(), run: self.run.clone().into(), scheduler_socket: Default::default(), status: Default::default(), idle: self.idle, hhmm: ctx_meter::fmt::local_hhmm }
    }
}

/// The binary's config struct constructor — called once, at the top of `main`'s dispatch.
/// `SPIRA_WIKI` is the one key whose own declared default is the empty string: empty IS
/// the configured meaning "no wiki configured", not a fallback this crate invents, so it
/// becomes `None` rather than `Some(String::new())`.
pub fn resolve() -> Result<Env, String> {
    let mut env = from_lookup(&|k| spira_config::process::cfg(k))?;
    env.claude_config_dir = sign_in(&env.run)?;
    Ok(env)
}

/// [`resolve`] over any lookup, with no sign-in directory: the scheduler's task hands in the
/// config it pinned at boot and fills the sign-in itself.
pub fn from_lookup(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Env, String> {
    let num = |k: &str| -> Result<u64, String> { get(k)?.trim().parse().map_err(|e| format!("{k}: {e}")) };
    let wiki = get("SPIRA_WIKI")?;
    Ok(Env {
        db: get("SPIRA_DB")?,
        run: get("SPIRA_RUN")?,
        runes: get("SPIRA_RUNES_DIR")?,
        token_projects: get("SPIRA_TOKEN_PROJECTS")?,
        wiki: if wiki.trim().is_empty() { None } else { Some(wiki) },
        agent: get("SPIRA_AGENT")?,
        tz: get("SPIRA_TZ")?,
        every: num("SPIRA_ARCHIVIST_EVERY")?,
        idle: num("SPIRA_ARCHIVIST_IDLE")? as i64,
        ctx_warn: num("SPIRA_CTX_WARN")? as i64,
        ctx_high: num("SPIRA_CTX_HIGH")? as i64,
        ctx_limit: num("SPIRA_CTX_LIMIT")? as i64,
        model: get("SPIRA_ARCHIVIST_MODEL")?,
        timeout: num("SPIRA_ARCHIVIST_TIMEOUT")?,
        per_pass: num("SPIRA_ARCHIVIST_PER_PASS")? as u32,
        timeout_retries: num("SPIRA_ARCHIVIST_TIMEOUT_RETRIES")? as u32,
        fail_retries: num("SPIRA_ARCHIVIST_FAIL_RETRIES")? as u32,
        fail_backoff: num("SPIRA_ARCHIVIST_FAIL_BACKOFF")?,
        claude_config_dir: None,
    })
}
