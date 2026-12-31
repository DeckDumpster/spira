//! The sign-in a pilgrim session needs when its repository has a site: the site's MCP server,
//! attached and signed in as the pilgrim's own account before the session, released after it.

use std::path::Path;

use crate::ports::{s, Exec};

pub const RUNE: &str = "pilgrim";
pub const MCP_SERVERS_KEY: &str = "SPIRA_PILGRIM_MCP_SERVERS";
const SIGN_IN_KEYS: [&str; 4] = [
    "SPIRA_PILGRIM_ACCOUNT",
    "SPIRA_IDENTITY_LOGIN_HOST",
    "SPIRA_IDENTITY_LOGIN_CMD",
    "SPIRA_IDENTITY_LOGIN_URL",
];

/// `repo`'s MCP server as `(name, url)`, from space-separated `repo=url` pairs.
pub fn mcp_server(map: &str, repo: &str) -> Option<(String, String)> {
    map.split_whitespace()
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, url)| *name == repo && !url.is_empty())
        .map(|(name, url)| (name.to_string(), url.to_string()))
}

/// What signing a session in to one site takes.
pub struct SignIn<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub agent: &'a str,
    pub login: &'a str,
    pub bead: &'a str,
    pub work: &'a Path,
    pub config_dir: Option<&'a Path>,
}

fn configured(cfg: &dyn Fn(&str) -> String) -> Result<(), String> {
    let empty: Vec<String> = SIGN_IN_KEYS
        .iter()
        .filter(|k| cfg(k).trim().is_empty())
        .map(|k| k.trim_start_matches("SPIRA_").to_lowercase())
        .collect();
    if empty.is_empty() {
        return Ok(());
    }
    let exits: Vec<String> = empty
        .iter()
        .map(|k| format!("`spira-config set spira.{k} <value>`"))
        .collect();
    Err(format!(
        "pilgrim sign-in is not configured: {} empty — set with {}",
        empty.join(", "),
        exits.join(", ")
    ))
}

fn run_in(
    exec: &dyn Exec,
    prog: &str,
    args: &[&str],
    work: &Path,
    what: &str,
) -> Result<String, String> {
    let out = exec.exec(prog, &s(args), None, Some(work));
    if out.code != 0 {
        return Err(format!(
            "pilgrim sign-in: {what} failed (rc {}): {}",
            out.code,
            out.stderr.trim()
        ));
    }
    Ok(out.stdout)
}

/// Attaches the site's server and signs it in; returns what the sign-in printed (masked by it).
fn sign_in(exec: &dyn Exec, to: &SignIn) -> Result<String, String> {
    under_config_dir(
        exec,
        to,
        to.agent,
        &[
            "mcp",
            "add",
            "--transport",
            "http",
            "--scope",
            "local",
            to.name,
            to.url,
        ],
        "mcp add",
    )?;
    // The broker mints a code only for rune pilgrim bound to a bead; `Exec` carries no environment.
    let rune = format!("SPIRA_RUNE={RUNE}");
    let bead = format!("SPIRA_WORK_BEAD_ID={}", to.bead);
    let work = to.work.display().to_string();
    under_config_dir(
        exec,
        to,
        "env",
        &[&rune, &bead, to.login, to.name, &work, to.url],
        "pilgrim-login",
    )
}

/// Runs `prog args` under the sign-in's named config directory, through `env`, when it has one.
fn under_config_dir(
    exec: &dyn Exec,
    to: &SignIn,
    prog: &str,
    args: &[&str],
    what: &str,
) -> Result<String, String> {
    let Some(dir) = to.config_dir else {
        return run_in(exec, prog, args, to.work, what);
    };
    let (var, val) = crate::restrict::sign_in_pair(dir);
    let pair = format!("{var}={val}");
    let mut full = vec![pair.as_str(), prog];
    full.extend_from_slice(args);
    run_in(exec, "env", &full, to.work, what)
}

fn release(exec: &dyn Exec, from: &SignIn) {
    let _ = under_config_dir(
        exec,
        from,
        from.agent,
        &["mcp", "remove", "--scope", "local", from.name],
        "mcp remove",
    );
}

/// Signs the session in when the repository has a site, and returns what the sign-in printed.
/// Unset sign-in config is refused before anything runs; a failure leaves no server attached.
pub fn open(
    exec: &dyn Exec,
    signin: Option<&SignIn>,
    cfg: &dyn Fn(&str) -> String,
) -> Result<String, String> {
    let Some(to) = signin else {
        return Ok(String::new());
    };
    configured(cfg)?;
    // The release also clears a server left behind by a session that died, which `mcp add` refuses.
    sign_in(exec, to).inspect_err(|_| release(exec, to))
}

pub fn close(exec: &dyn Exec, signin: Option<&SignIn>) {
    if let Some(from) = signin {
        release(exec, from);
    }
}

/// Names the server on `argv`, which loads no other, and allows its tools.
pub fn attach_server(argv: &mut Vec<String>, name: &str, url: &str) {
    if let Some(i) = argv.iter().position(|a| a == "--allowedTools") {
        if let Some(tools) = argv.get_mut(i + 1) {
            tools.push_str(&format!(",mcp__{name}"));
        }
    }
    // The type and URL `mcp add` registered: the client finds the sign-in's token by them.
    let servers = serde_json::json!({"mcpServers": {name: {"type": "http", "url": url}}});
    argv.extend(["--mcp-config".to_string(), servers.to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Out;
    use std::sync::Mutex;

    /// Records every call as `<what> @<cwd>`; `fail` names the call that exits 1.
    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
        fail: &'static str,
    }
    impl Exec for Recorder {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, cwd: Option<&Path>) -> Out {
            let call = format!("{prog} {}", args.join(" "));
            let at = cwd
                .map(|c| format!(" @{}", c.display()))
                .unwrap_or_default();
            self.calls.lock().unwrap().push(format!("{call}{at}"));
            if !self.fail.is_empty() && call.contains(self.fail) {
                return Out {
                    code: 1,
                    stdout: String::new(),
                    stderr: "the sign-in broke".into(),
                };
            }
            Out::ok("")
        }
    }
    const MAP: &str = "other=https://o.test/mcp dumpstar=https://x.test/mcp";

    fn signed_in<'a>(site: &'a (String, String), work: &'a Path) -> SignIn<'a> {
        SignIn {
            name: &site.0,
            url: &site.1,
            agent: "claude",
            login: "pilgrim-login",
            bead: "sp-walk",
            work,
            config_dir: None,
        }
    }

    fn all_set(k: &str) -> String {
        format!("set-{k}")
    }

    #[test_id(t1x6glb)]
    #[test]
    fn a_repo_with_a_site_is_signed_in_and_released_after() {
        let exec = Recorder::default();
        let site = mcp_server(MAP, "dumpstar");
        let work = Path::new("wt");
        let signin = site.as_ref().map(|s| signed_in(s, work));
        open(&exec, signin.as_ref(), &all_set).unwrap();
        assert_eq!(
            *exec.calls.lock().unwrap(),
            [
                "claude mcp add --transport http --scope local dumpstar https://x.test/mcp @wt",
                "env SPIRA_RUNE=pilgrim SPIRA_WORK_BEAD_ID=sp-walk pilgrim-login dumpstar wt https://x.test/mcp @wt",
            ]
        );
        exec.calls.lock().unwrap().clear();
        close(&exec, signin.as_ref());
        assert_eq!(
            *exec.calls.lock().unwrap(),
            ["claude mcp remove --scope local dumpstar @wt"]
        );
    }

    #[test_id(tsnbp5w)]
    #[test]
    fn a_named_config_dir_prefixes_every_call_through_env_including_the_release() {
        let exec = Recorder::default();
        let site = mcp_server(MAP, "dumpstar");
        let work = Path::new("wt");
        let dir = Path::new("acct");
        let signin = site.as_ref().map(|s| SignIn {
            config_dir: Some(dir),
            ..signed_in(s, work)
        });
        open(&exec, signin.as_ref(), &all_set).unwrap();
        close(&exec, signin.as_ref());
        assert_eq!(
            *exec.calls.lock().unwrap(),
            [
                "env CLAUDE_CONFIG_DIR=acct claude mcp add --transport http --scope local dumpstar https://x.test/mcp @wt",
                "env CLAUDE_CONFIG_DIR=acct env SPIRA_RUNE=pilgrim SPIRA_WORK_BEAD_ID=sp-walk pilgrim-login dumpstar wt https://x.test/mcp @wt",
                "env CLAUDE_CONFIG_DIR=acct claude mcp remove --scope local dumpstar @wt",
            ]
        );
    }

    #[test_id(t5sba6a)]
    #[test]
    fn empty_sign_in_config_is_refused_naming_every_empty_key_before_anything_runs() {
        let exec = Recorder::default();
        let site = mcp_server(MAP, "dumpstar").unwrap_or_default();
        let signin = signed_in(&site, Path::new("wt"));
        let cfg = |k: &str| {
            if k == "SPIRA_IDENTITY_LOGIN_URL" || k == "SPIRA_PILGRIM_ACCOUNT" {
                String::new()
            } else {
                all_set(k)
            }
        };
        let e = open(&exec, Some(&signin), &cfg)
            .map(|_| ())
            .expect_err(&format!(
                "not refused; calls {:?}",
                exec.calls.lock().unwrap()
            ));
        assert!(
            e.contains("spira-config set spira.identity_login_url <value>")
                && e.contains("spira-config set spira.pilgrim_account <value>"),
            "{e}"
        );
        assert!(
            !e.contains("identity_login_host") && !e.contains("identity_login_cmd"),
            "{e}"
        );
        assert!(
            exec.calls.lock().unwrap().is_empty(),
            "{:?}",
            exec.calls.lock().unwrap()
        );
    }

    #[test_id(tccth7e)]
    #[test]
    fn a_failed_sign_in_carries_its_stderr_and_releases_the_server() {
        let exec = Recorder {
            fail: "pilgrim-login",
            ..Default::default()
        };
        let site = mcp_server(MAP, "dumpstar").unwrap_or_default();
        let signin = signed_in(&site, Path::new("wt"));
        let e = open(&exec, Some(&signin), &all_set)
            .map(|_| ())
            .expect_err(&format!("no error; calls {:?}", exec.calls.lock().unwrap()));
        assert!(e.contains("the sign-in broke"), "{e}");
        let calls = exec.calls.lock().unwrap();
        assert!(
            calls
                .last()
                .is_some_and(|c| c.starts_with("claude mcp remove")),
            "{calls:?}"
        );
    }

    #[test_id(t00hw3l)]
    #[test]
    fn a_repo_with_no_site_runs_nothing_before_its_session() {
        let exec = Recorder::default();
        assert_eq!(mcp_server(MAP, "spira"), None);
        open(&exec, None, &|_| String::new()).unwrap();
        assert!(
            exec.calls.lock().unwrap().is_empty(),
            "{:?}",
            exec.calls.lock().unwrap()
        );
    }
}
