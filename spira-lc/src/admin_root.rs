//! `admin-close-root`: moves the Dolt `root` user onto the password in the admin credential file,
//! creating that file when absent. A root that already logs in with the file's password changes
//! nothing, and the later `admin-*` verbs log in with the file.

use crate::admin_login::Dolt;
use crate::admin_reader::{ensure_secret, literal_safe};
use crate::db::Conn;
use crate::{CANNOT_TELL, REFUSED};

/// Closes every `root` account on `open`'s server, which logs in with no password. `closed` says
/// whether root already logs in with the credential file's password.
fn close(open: &dyn Dolt, password: &str, closed: impl Fn() -> bool) -> Result<String, String> {
    if closed() {
        return Ok("root already requires the admin credential: nothing changed".to_string());
    }
    let hosts: Vec<String> = open
        .rows("SELECT `Host` AS name FROM mysql.user WHERE `User` = 'root'")?
        .iter()
        .filter_map(|r| r.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .collect();
    if hosts.is_empty() {
        return Err("the server has no root account".to_string());
    }
    for host in &hosts {
        open.execute(&format!(
            "ALTER USER 'root'@'{host}' IDENTIFIED BY '{password}'"
        ))
        .map_err(|e| e.replace(password, "<redacted>"))?;
    }
    Ok(format!(
        "root now requires the admin credential on {}",
        hosts.join(", ")
    ))
}

pub fn run(_args: &[String]) -> (i32, String) {
    let cannot = |why: String| (CANNOT_TELL, format!("admin-close-root: {why}"));
    let settings = match crate::content_sql::Settings::from_config() {
        Ok(s) => s,
        Err(e) => return cannot(e),
    };
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let file = match env.get("SPIRA_LC_ADMIN_PASSWORD_FILE") {
        Some(v) if !v.is_empty() => v.clone(),
        _ => spira_config::resolve::lc_admin_credential_default(&env),
    };
    let made = match ensure_secret(&file) {
        Ok(m) => m,
        Err(e) => return cannot(e),
    };
    let password = match std::fs::read_to_string(&file) {
        Ok(p) => p.trim().to_string(),
        Err(e) => return cannot(format!("reading {file}: {e}")),
    };
    if !literal_safe(&password) {
        return (REFUSED, format!("admin-close-root: the secret in {file} has a character that cannot sit in a SQL string"));
    }
    let closed = || {
        Conn::administrator(&settings.host, settings.port, "root", password.clone())
            .query("SELECT 1")
            .is_ok()
    };
    let open = Conn::administrator(&settings.host, settings.port, "root", String::new());
    match close(&open, &password, closed) {
        Ok(msg) => (
            0,
            format!(
                "admin-close-root: {msg}{}",
                if made {
                    format!("; wrote {file}")
                } else {
                    String::new()
                }
            ),
        ),
        Err(e) => cannot(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::cell::RefCell;

    struct Server {
        hosts: Vec<&'static str>,
        seen: RefCell<Vec<String>>,
    }

    impl Dolt for Server {
        fn rows(&self, _sql: &str) -> Result<Vec<Value>, String> {
            Ok(self.hosts.iter().map(|h| json!({ "name": h })).collect())
        }
        fn execute(&self, sql: &str) -> Result<(), String> {
            self.seen.borrow_mut().push(sql.to_string());
            Ok(())
        }
    }

    #[test_id(t68k83u)]
    #[test]
    fn a_passwordless_root_gets_the_password_on_every_host_it_is_defined_for() {
        let s = Server {
            hosts: vec!["localhost", "%"],
            seen: RefCell::new(vec![]),
        };
        close(&s, "s3cret", || false).unwrap();
        assert_eq!(
            *s.seen.borrow(),
            [
                "ALTER USER 'root'@'localhost' IDENTIFIED BY 's3cret'",
                "ALTER USER 'root'@'%' IDENTIFIED BY 's3cret'"
            ]
        );
    }

    #[test_id(tkuay7g)]
    #[test]
    fn a_root_that_already_logs_in_with_the_password_changes_nothing_and_a_server_without_root_is_refused(
    ) {
        let s = Server {
            hosts: vec!["localhost"],
            seen: RefCell::new(vec![]),
        };
        assert!(close(&s, "pw", || true)
            .unwrap()
            .contains("nothing changed"));
        assert!(s.seen.borrow().is_empty());
        let bare = Server {
            hosts: vec![],
            seen: RefCell::new(vec![]),
        };
        assert!(close(&bare, "pw", || false).is_err());
    }
}
