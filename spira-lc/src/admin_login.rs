//! The administrator's credential and the connection seam the `admin-*` verbs share. The
//! credential is read here, from the environment or the file install provisioned, and never
//! arrives on argv.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::db::{Conn, DbError};

/// The administrator: `SPIRA_LC_ADMIN_USER` with the password in `SPIRA_LC_ADMIN_PASSWORD_FILE` (or
/// `SPIRA_LC_ADMIN_PASSWORD`), else the user install provisioned.
pub(crate) fn administrator(
    get: impl Fn(&str) -> Option<String>,
    provisioned: impl Fn() -> Result<Option<(String, String)>, String>,
) -> Result<(String, String), String> {
    if let Some(user) = get("SPIRA_LC_ADMIN_USER").filter(|u| !u.is_empty()) {
        let password = crate::db::password_from(
            get("SPIRA_LC_ADMIN_PASSWORD_FILE"),
            get("SPIRA_LC_ADMIN_PASSWORD"),
            |p| std::fs::read_to_string(p),
        )?;
        return Ok((user, password));
    }
    provisioned()?.ok_or_else(|| {
        "no administrator credential: set SPIRA_LC_ADMIN_USER and SPIRA_LC_ADMIN_PASSWORD_FILE"
            .to_string()
    })
}

pub(crate) fn provisioned() -> Result<Option<(String, String)>, String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let Some(path) = spira_config::resolve::lc_admin_password_file(&env) else {
        return Ok(None);
    };
    let password = std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))?;
    Ok(Some(("root".to_string(), password.trim().to_string())))
}

/// [`administrator`] from this process's environment, else root with the password in the admin
/// credential file, or none where there is no file: what a verb on the local beads server logs in as.
pub(crate) fn local_administrator() -> Result<(String, String), String> {
    administrator(
        |k| std::env::var(k).ok(),
        || {
            Ok(Some(
                provisioned()?.unwrap_or_else(|| ("root".to_string(), String::new())),
            ))
        },
    )
}

/// The server as an administrator verb sees it.
pub(crate) trait Dolt {
    fn rows(&self, sql: &str) -> Result<Vec<Value>, String>;
    fn execute(&self, sql: &str) -> Result<(), String>;
}

impl Dolt for Conn {
    fn rows(&self, sql: &str) -> Result<Vec<Value>, String> {
        self.query(sql).map_err(|DbError::CannotTell(m)| m)
    }

    fn execute(&self, sql: &str) -> Result<(), String> {
        Conn::execute(self, sql).map_err(|DbError::CannotTell(m)| m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tw0c2s4)]
    #[test]
    fn the_administrator_is_the_environments_or_what_install_provisioned_and_never_a_guess() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            administrator(
                env(&[
                    ("SPIRA_LC_ADMIN_USER", "root"),
                    ("SPIRA_LC_ADMIN_PASSWORD", "pw")
                ]),
                || Ok(None)
            )
            .unwrap(),
            ("root".into(), "pw".into())
        );
        assert_eq!(
            administrator(env(&[]), || Ok(Some((
                "root".into(),
                "from-install".into()
            ))))
            .unwrap()
            .1,
            "from-install"
        );
        assert!(
            administrator(env(&[("SPIRA_LC_ADMIN_USER", "")]), || Ok(None))
                .unwrap_err()
                .contains("SPIRA_LC_ADMIN_USER")
        );
    }
}
