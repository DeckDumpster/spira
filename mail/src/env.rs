//! The environment `mail` reads. Every default here matches conf.sh's own `:
//! "${VAR:=default}"` so a caller that has not sourced conf.sh (a unit test, a suite
//! fixture) still gets the same behaviour a real install would after conf.sh ran — the
//! same contract every other crate in this workspace holds with conf.sh (dwarf, landing-pass,
//! queue read `std::env::var` directly; conf.sh has already exported these into the process
//! tree by the time a bare-named binary runs).

use std::env;
use std::path::PathBuf;

/// The variable a caller sets to say why it may mail the operator.
pub const OPERATOR_CONSIDERED_ENV: &str = "SPIRA_MAIL_OPERATOR_CONSIDERED";

#[derive(Debug, Clone)]
pub struct Env {
    pub mail_root: PathBuf,
    pub kinds_dir: PathBuf,
    pub index_file: PathBuf,
    pub mute: bool,
    pub loom_budget_ms: u64,
    pub repeat_window_s: u64,
    pub tidy_fresh_s: u64,
    pub id_prefix: String,
    pub ask_label: String,
    pub db: String,
    pub bd_conn_retries: u32,
    pub operator_actor: String,
    pub run_dir: PathBuf,
    pub home: PathBuf,
    pub mail_from: Option<String>,
    pub lint_considered: Option<String>,
    pub repeat_considered: Option<String>,
    pub operator_considered: Option<String>,
    pub statute_guards: String,
    pub statute_dir: PathBuf,
    pub statute_considered: Option<String>,
    pub allow_blocking: bool,
    pub bead_id: Option<String>,
    pub lock_timeout_ms: u64,
    /// `X-Spira-Condition` for an alarm: the key its sender can later be asked about.
    pub condition: Option<String>,
}

fn var(k: &str) -> Option<String> {
    env::var(k).ok().filter(|v| !v.is_empty())
}

fn var_u64(k: &str, default: u64) -> u64 {
    var(k).and_then(|v| v.parse().ok()).unwrap_or(default)
}

impl Env {
    /// The environment operator alerts are sent under: no bd (an alert needs no tracking bead, and an empty db keeps the mailer from launching one), the operator override a deploy verdict's alerts are admitted by, and the repeat guard overridden because consecutive merges normalise to one subject.
    pub fn for_operator(mut self) -> Env {
        self.db.clear();
        self.repeat_considered = Some(
            "deploy.verdict deduplicates by merge sha; subjects differ only in PR number and sha"
                .into(),
        );
        self.operator_considered =
            Some("deploy.verdict reports a deploy that failed or never went live".into());
        self
    }

    /// The environment the Concierge's alerts are sent under: no bd, as for a note.
    pub fn for_concierge(mut self) -> Env {
        self.db.clear();
        self
    }

    /// Declared config, the one source (per Ryan 2026-10-05): every REGISTERED key comes from
    /// the config file `$SPIRA_TOML` names, through spira_config — never the environment, never
    /// a built-in default. A key that does not resolve refuses, named. Only per-call facts
    /// (`--from`-style overrides, the bead in hand, `*_CONSIDERED` acknowledgements) and the two
    /// knobs not yet registered are read from the environment.
    pub fn load() -> Result<Env, String> {
        let fail = |e: String| format!("FATAL: {e}");
        let home = spira_config::resolve::locate_home_for_process().map_err(fail)?;
        Self::from_config(home, &spira_config::process::cfg)
    }

    /// [`Env::load`] over any source of registered keys.
    pub fn from_config(
        home: PathBuf,
        source: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Env, String> {
        let fail = |e: String| format!("FATAL: {e}");
        let cfg = |k: &str| source(k).map_err(fail);
        let cfg_u64 = |k: &str| {
            source(k)
                .and_then(|v| spira_config::process::parse_declared::<u64>(k, &v))
                .map_err(fail)
        };
        let path = |k: &str| cfg(k).map(PathBuf::from);
        Ok(Env {
            mail_root: path("SPIRA_MAIL")?,
            kinds_dir: path("SPIRA_MAIL_KINDS")?,
            index_file: path("SPIRA_MAIL_INDEX")?,
            mute: matches!(cfg("SPIRA_MAIL_MUTE")?.as_str(), "1" | "true"),
            loom_budget_ms: cfg_u64("SPIRA_LOOM_BUDGET_MS")?,
            repeat_window_s: cfg_u64("SPIRA_MAIL_REPEAT_WINDOW")?,
            tidy_fresh_s: cfg_u64("SPIRA_MAIL_TIDY_FRESH")?,
            id_prefix: cfg("SPIRA_ID_PREFIX")?,
            ask_label: cfg("SPIRA_ASK_LABEL")?,
            db: cfg("SPIRA_DB")?,
            // Not registered yet: read as before until the registration round declares them.
            bd_conn_retries: var_u64("SPIRA_BDQ_CONN_RETRIES", 2) as u32,
            operator_actor: cfg("SPIRA_OPERATOR_ACTOR")?,
            run_dir: path("SPIRA_RUN")?,
            home,
            mail_from: var("SPIRA_MAIL_FROM"),
            lint_considered: var("SPIRA_MAIL_LINT_CONSIDERED"),
            repeat_considered: var("SPIRA_MAIL_REPEAT_CONSIDERED"),
            operator_considered: var(OPERATOR_CONSIDERED_ENV),
            statute_guards: cfg("SPIRA_STATUTE_GUARDS")?,
            statute_dir: source("SPIRA_STATUTE_DIR")
                .map(PathBuf::from)
                .unwrap_or_default(),
            statute_considered: var(::bead::statute::OVERRIDE_ENV),
            allow_blocking: var("SPIRA_MAIL_ALLOW_BLOCKING").is_some(),
            bead_id: var("BEAD_ID"),
            lock_timeout_ms: var_u64("SPIRA_MAIL_LOCK_TIMEOUT_MS", 30_000),
            condition: None,
        })
    }

    /// The bead-id pattern, `<prefix>-[a-z0-9]{4,}` — `_bead_id_re` in mail.sh, prefix
    /// defaulting to "sp" only as mail.sh's own shell-parameter fallback does (`${SPIRA_ID_PREFIX:-sp}`).
    pub fn id_prefix_for_regex(&self) -> &str {
        if self.id_prefix.is_empty() {
            "sp"
        } else {
            &self.id_prefix
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-operator-launchers-01
    #[test_id(t0tm5mb)]
    #[test]
    fn sendmail_config_loads_from_the_operators_config_alone_and_refuses_without_it() {
        use std::collections::BTreeMap;
        let t = testkit::TempDir::new("mail-bare-login");
        let toml = t.path().join("login.toml");
        std::fs::write(&toml, spira_config::process::complete_fixture_text()).unwrap();
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let repo = home.parent().unwrap().to_path_buf();
        let login = |with_toml: bool| -> BTreeMap<String, String> {
            let mut e: BTreeMap<String, String> = [
                ("HOME", system_paths::NONEXISTENT),
                ("PATH", system_paths::USR_BIN),
                ("SPIRA_RELEASE", repo.to_str().unwrap()),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
            if with_toml {
                e.insert("SPIRA_TOML".into(), toml.display().to_string());
            }
            e
        };
        let resolved = spira_config::resolve::resolve_for_process(&home, &repo, &login(true))
            .expect("a bare login environment with SPIRA_TOML resolves");
        let loaded = Env::from_config(home.clone(), &|k| {
            resolved
                .values
                .get(k)
                .cloned()
                .ok_or_else(|| format!("{k} unresolved"))
        });
        let env = loaded.expect("the outgoing command's config loads from the toml alone");
        assert!(!env.mail_root.as_os_str().is_empty() && !env.run_dir.as_os_str().is_empty());
        let refused = spira_config::resolve::resolve_for_process(&home, &repo, &login(false))
            .expect_err("positive control: the same environment without SPIRA_TOML refuses");
        assert!(refused.contains("SPIRA_TOML"), "{refused}");
    }
}
