//! What `ensure-cockpit` reads from the configuration, resolved once from the login environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The scope `concierge.sh` starts the session's `claude` in.
pub const SESSION_SCOPE: &str = "spira-concierge-session.scope";

/// A registered Concierge session: its name and the argv of the provider that runs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub provider: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Conf {
    /// The registered profile this is the configuration for; empty is the built-in Claude one.
    pub profile: String,
    pub profiles: Vec<Profile>,
    pub release: PathBuf,
    pub toml: String,
    pub run: PathBuf,
    pub collector: String,
    pub reboot_marker: PathBuf,
    pub projects: PathBuf,
    pub brain: PathBuf,
    pub mail_dir: PathBuf,
    pub overrides: PathBuf,
    pub forge_repo: String,
    pub queued_repos: Vec<String>,
    pub dash_session: String,
    pub socket: String,
    pub session: String,
    /// Seconds a follower waits for a rotation's end, as configured; judged by the follower.
    pub rotate_wait: String,
}

fn named(env: &BTreeMap<String, String>, key: &str) -> Result<String, String> {
    env.get(key)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{key} is not set — it comes from the operator's login environment; there is no fallback"))
}

const QUEUE_LAND: &str = "queue";

impl Conf {
    pub fn from_env(env: &BTreeMap<String, String>) -> Result<Conf, String> {
        let toml = named(env, spira_config::process::TOML_ENV)?;
        let release = spira_config::release_env::release_root(
            env.get(spira_config::RELEASE_ENV).map(String::as_str),
        )?;
        let home = release.join("spira");
        let repo = spira_config::resolve::derive_home_repo(&home, env);
        let r = spira_config::resolve::resolve_for_process(&home, &repo, env)?;
        let need = |key: &str| {
            Some(r.get(key))
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("{key} resolves to nothing from {toml}"))
        };
        let run = PathBuf::from(need("SPIRA_RUN")?);
        let doc = spira_config::load(Path::new(&toml))?;
        let queued_repos = spira_config::repos::rows_from_toml(&doc)
            .into_iter()
            .filter(|row| row.land.starts_with(QUEUE_LAND))
            .map(|row| row.name)
            .collect();
        let profiles = doc
            .concierge
            .iter()
            .map(|(name, c)| Profile {
                name: name.clone(),
                provider: c.provider.clone(),
            })
            .collect();
        let sessions = need("COCKPIT_SESSIONS")?;
        let brain = Some(r.get("SPIRA_WIKI"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(repo);
        Ok(Conf {
            profile: String::new(),
            profiles,
            release,
            toml,
            collector: r.get("SPIRA_OTEL_COLLECTOR_ENDPOINT").to_string(),
            reboot_marker: run.join("world.reboot-drain"),
            run,
            projects: PathBuf::from(r.get("SPIRA_TOKEN_PROJECTS")),
            brain,
            mail_dir: PathBuf::from(r.get("SPIRA_MAIL")),
            overrides: PathBuf::from(r.get("SPIRA_OVERRIDES")),
            forge_repo: r.get("SPIRA_FORGE_REPO").to_string(),
            queued_repos,
            dash_session: sessions
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string(),
            socket: env
                .get("CONCIERGE_SOCKET")
                .cloned()
                .unwrap_or_else(|| "concierge".into()),
            session: env
                .get("CONCIERGE_SESSION")
                .cloned()
                .unwrap_or_else(|| "concierge".into()),
            rotate_wait: r.get(super::follow::WAIT_KEY).to_string(),
        })
    }

    /// This configuration as the registered profile `name` sees it.
    pub fn for_profile(&self, name: &str) -> Conf {
        Conf {
            profile: name.to_string(),
            ..self.clone()
        }
    }

    pub fn registered(&self) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == self.profile)
    }

    pub fn notes(&self) -> PathBuf {
        if self.profile.is_empty() {
            self.run.join("concierge-notes")
        } else {
            self.run.join(format!("concierge-profile-{}", self.profile))
        }
    }

    pub fn rotation_unit(&self) -> String {
        if self.profile.is_empty() {
            return super::up::rotation_unit();
        }
        runtime::units::unit_name(
            super::up::ROTATION_TASK,
            &format!("profile-{}", self.profile),
        )
        .expect("a fixed task and a configured name name a unit")
    }

    pub fn rotation_lock(&self) -> PathBuf {
        self.notes().join("rotation.lock")
    }
    pub fn session_record(&self) -> PathBuf {
        self.run.join("concierge-session")
    }
    pub fn handoff(&self) -> PathBuf {
        self.notes().join("handoff.md")
    }
    pub fn opening_prompt(&self) -> PathBuf {
        self.notes().join("opening-prompt.md")
    }
    pub fn rotation_log(&self) -> PathBuf {
        self.notes().join("detached").join("rotate.log")
    }
    pub fn rotation_records(&self) -> PathBuf {
        self.notes().join("rotations.jsonl")
    }
    pub fn bin(&self, name: &str) -> PathBuf {
        self.release.join("bin").join(name)
    }
    pub fn script(&self, name: &str) -> PathBuf {
        self.release.join(name)
    }

    /// The recorded session id and the directory it ran in.
    pub fn recorded_session(&self) -> Option<(String, String)> {
        let text = std::fs::read_to_string(self.session_record()).ok()?;
        let mut l = text.lines();
        let id = l.next()?.trim().to_string();
        (!id.is_empty()).then(|| (id, l.next().unwrap_or("").trim().to_string()))
    }

    /// The transcript of session `id`, found by id under the projects directory.
    pub fn transcript(&self, id: &str) -> Option<PathBuf> {
        std::fs::read_dir(&self.projects)
            .ok()?
            .flatten()
            .map(|d| d.path().join(format!("{id}.jsonl")))
            .find(|p| p.is_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declares(script: &str, line: &str) -> bool {
        script.lines().any(|l| l.trim() == line)
    }

    // covers: UC-operator-launchers-12
    #[test_id(tglouh4)]
    #[test]
    fn the_names_shared_with_concierge_sh_are_the_ones_it_declares() {
        assert!(
            !declares(
                "SCOPE_UNIT=\"another\"\n",
                "SCOPE_UNIT=\"spira-concierge-session\""
            ),
            "the matcher must say no to a script that declares something else"
        );
        let script =
            std::fs::read_to_string(testkit::manifest_dir().join("../../concierge.sh")).unwrap();
        let scope = SESSION_SCOPE.strip_suffix(".scope").unwrap();
        for line in [
            format!("SCOPE_UNIT=\"{scope}\""),
            "SESSION=\"${CONCIERGE_SESSION:-concierge}\"".to_string(),
            "SOCKET=\"${CONCIERGE_SOCKET:-concierge}\"".to_string(),
        ] {
            assert!(
                declares(&script, &line),
                "concierge.sh no longer declares {line}"
            );
        }
    }
}
