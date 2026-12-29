//! The models a release ships ([`FILE`]): what a role runs on when spira.toml names none.

use std::path::Path;

use serde::Deserialize;

use crate::SpiraToml;

/// Beside the typed config's keys, so whatever carries the registry carries this too.
pub const FILE: &str = "conf.toml.d/models.toml";

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Models {
    #[serde(default)]
    pub builder: String,
    #[serde(default)]
    pub others: String,
}

impl Models {
    /// The file of the release whose `spira/` is `home`; one that ships none gives no model.
    pub fn load(home: &Path) -> Result<Models, String> {
        let path = home.join(FILE);
        match std::fs::read_to_string(&path) {
            Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Models::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn for_role(&self, role: &str) -> Option<&str> {
        let m = match role {
            "builder" => &self.builder,
            _ => &self.others,
        };
        Some(m.as_str()).filter(|m| !m.is_empty())
    }

    /// `persona.<role>.model` of `doc`, else the release's; neither is a refusal naming the key.
    pub fn of(&self, doc: Option<&SpiraToml>, role: &str) -> Result<String, String> {
        doc.and_then(|d| d.persona.get(role))
            .map(|p| p.model.as_str())
            .filter(|m| !m.is_empty())
            .or_else(|| self.for_role(role))
            .map(str::to_string)
            .ok_or_else(|| {
                format!("persona.{role}.model is not declared, and the release's {FILE} gives none")
            })
    }
}

/// [`Models::of`] for the config `spec` names, against this process's release.
pub fn persona_model(role: &str, spec: &str) -> Result<String, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    let doc = crate::load(Path::new(spec))?;
    crate::registry::for_process()?
        .models
        .of(Some(&doc), role)
        .map_err(|e| format!("{e} (config: {spec})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn shipped() -> Models {
        Models {
            builder: "model-b".into(),
            others: "model-o".into(),
        }
    }

    #[test_id(t12sytq)]
    #[test]
    fn a_role_runs_the_configs_model_else_the_releases_else_is_refused_by_name() {
        let doc: SpiraToml = toml::from_str("[persona.builder]\nmodel = \"mine\"\n").unwrap();
        assert_eq!(shipped().of(Some(&doc), "builder").unwrap(), "mine");
        assert_eq!(shipped().of(Some(&doc), "mender").unwrap(), "model-o");
        assert_eq!(shipped().of(None, "builder").unwrap(), "model-b");
        let e = Models::default().of(Some(&doc), "mender").unwrap_err();
        assert!(e.contains("persona.mender.model"), "{e}");
    }
}
