#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use regex::Regex;
use std::io::Write as _;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const PLAYWRIGHT_VERSION: &str = "1.64.1";
const AUTHORIZE_JS: &str = include_str!("../authorize.mjs");
const URL_WAIT: Duration = Duration::from_secs(60);
const EXIT_WAIT: Duration = Duration::from_secs(90);
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// The whole browser step: a first run pulls the image.
const BROWSER_LIMIT: Duration = Duration::from_secs(900);
const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"pilgrim-login","version":"1"}}}"#;

/// How long a 502 or 503 is waited out: `tries` requests, `pause` apart. A deploy restarts a site.
#[derive(Clone, Copy)]
pub struct Retry {
    pub tries: u32,
    pub pause: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Retry {
            tries: 25,
            pause: Duration::from_secs(5),
        }
    }
}

pub struct Tools {
    pub broker: String,
    pub claude: String,
    pub podman: String,
    pub browser_limit: Duration,
    /// Where the client keeps its state.
    pub config_dir: Option<std::path::PathBuf>,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            broker: "broker".into(),
            claude: "claude".into(),
            podman: "podman".into(),
            browser_limit: BROWSER_LIMIT,
            config_dir: client_config_dir(
                std::env::var_os("CLAUDE_CONFIG_DIR").as_deref(),
                std::env::var_os("HOME").as_deref(),
            ),
        }
    }
}

pub fn login_url(base: &str, code: &str) -> Result<String, String> {
    let base = base.trim();
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return Err(format!("login URL base {base:?} is not an http(s) URL"));
    }
    Ok(format!("{base}{code}"))
}

fn origin(url: &str) -> Result<String, String> {
    let after = url.find("://").map(|i| i + 3).ok_or("no scheme")?;
    let end = url[after..].find('/').map_or(url.len(), |i| after + i);
    Ok(url[..end].to_string())
}

pub fn mask(text: &str) -> String {
    let esc = Regex::new(r"\x1b\][^\x07]*\x07|\x1b\[[0-9;?]*[A-Za-z]").unwrap();
    let long = Regex::new(r"[A-Za-z0-9_\-]{20,}").unwrap();
    long.replace_all(&esc.replace_all(text, ""), "<x>")
        .into_owned()
}

/// Sends the MCP server one `initialize`, again while it answers 502 or 503.
fn ask(url: &str, token: Option<&str>, retry: Retry) -> Result<ureq::Response, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(REQUEST_WAIT)
        // A redirect to a sign-in page answering 200 must not pass for the server's own 2xx.
        .redirects(0)
        .build();
    let mut tried = 0;
    loop {
        let mut request = agent
            .post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json, text/event-stream");
        if let Some(token) = token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let response = match request.send_string(INITIALIZE) {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(format!("cannot reach {url}: {e}")),
        };
        if !matches!(response.status(), 502 | 503) {
            return Ok(response);
        }
        tried += 1;
        if tried >= retry.tries {
            return Err(format!(
                "{url} still answered {} after {tried} tries",
                response.status()
            ));
        }
        std::thread::sleep(retry.pause);
    }
}

/// Returns once the server answers with something other than 502 or 503.
pub fn await_server(url: &str, retry: Retry) -> Result<(), String> {
    ask(url, None, retry).map(drop)
}

/// The server's own words for a refusal: its JSON message, else the body.
fn server_message(body: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    json["message"]
        .as_str()
        .or_else(|| json["error_description"].as_str())
        .map_or_else(|| body.trim().chars().take(300).collect(), str::to_string)
}

/// One authenticated call: a token the site will not serve is a failed sign-in.
pub fn check_sign_in(url: &str, token: &str, retry: Retry) -> Result<(), String> {
    let response = ask(url, Some(token), retry)?;
    let status = response.status();
    // A success body may be an open event stream, so only a refusal is read.
    if (200..300).contains(&status) {
        return Ok(());
    }
    let body = response.into_string().unwrap_or_default();
    let said = server_message(&body).replace(token, "<x>");
    Err(format!(
        "{url} refused the signed-in call ({status}): {}",
        mask(&said)
    ))
}

/// The access token `claude mcp login` stored for this server.
pub fn stored_token(config_dir: &Path, name: &str, url: &str) -> Result<String, String> {
    let file = config_dir.join(".credentials.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| format!("{}: not JSON", file.display()))?;
    v["mcpOAuth"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, entry)| entry)
        .filter(|e| e["serverName"] == name && e["serverUrl"] == url)
        .find_map(|e| e["accessToken"].as_str().filter(|t| !t.is_empty()))
        .map(str::to_string)
        .ok_or_else(|| format!("{} holds no token for {name} at {url}", file.display()))
}

// batch-job: one interactive sign-in; the broker call returns when the verb does.
fn mint_code(t: &Tools) -> Result<String, String> {
    let out = Command::new(&t.broker)
        .arg("identity-login-code")
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", t.broker))?;
    if !out.status.success() {
        return Err(format!(
            "{} identity-login-code refused ({})",
            t.broker, out.status
        ));
    }
    let code = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if code.is_empty() || code.contains(char::is_whitespace) {
        return Err("the broker returned no single-token login code".into());
    }
    Ok(code)
}

struct Pty {
    master: OwnedFd,
}

impl Pty {
    fn spawn(mut cmd: Command) -> Result<(Pty, std::process::Child), String> {
        let (mut m, mut s) = (0, 0);
        if unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null::<libc::termios>().cast_mut().cast(),
                std::ptr::null::<libc::winsize>().cast_mut().cast(),
            )
        } != 0
        {
            return Err(format!("openpty: {}", std::io::Error::last_os_error()));
        }
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let dup = |fd: &OwnedFd| fd.try_clone().map_err(|e| format!("dup: {e}"));
        cmd.stdin(Stdio::from(dup(&slave)?))
            .stdout(Stdio::from(dup(&slave)?))
            .stderr(Stdio::from(slave));
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
        Ok((Pty { master }, child))
    }

    fn read_until(&self, buf: &mut String, wait: Duration, until: Option<&Regex>) {
        let end = Instant::now() + wait;
        while Instant::now() < end {
            let mut p = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut p, 1, 500) } <= 0 {
                continue;
            }
            let mut chunk = [0u8; 4096];
            let n = unsafe {
                libc::read(
                    self.master.as_raw_fd(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len(),
                )
            };
            if n <= 0 {
                return;
            }
            buf.push_str(&String::from_utf8_lossy(&chunk[..n as usize]));
            if until.is_some_and(|re| re.is_match(buf)) {
                return;
            }
        }
    }

    fn send(&self, line: &str) {
        let bytes = format!("{line}\r");
        unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    }
}

/// The browser step's program and arguments: podman under `timeout`, with `dir` mounted.
fn browser_command(
    t: &Tools,
    dir: &Path,
    id_origin: &str,
    site_login: &str,
) -> (&'static str, Vec<String>) {
    let retry = Retry::default();
    let v = PLAYWRIGHT_VERSION;
    let inner = format!(
        "cd /tmp && npm install --no-audit --no-fund --silent playwright@{v} >&2 && node /w/authorize.mjs"
    );
    // Killing the podman client can leave its container running, so podman is given the limit too.
    let limit = t.browser_limit.as_secs_f64();
    let args = [
        "-k",
        "10",
        &limit.to_string(),
        &t.podman,
        "run",
        "--rm",
        "-i",
        "--network",
        "host",
        "--timeout",
        &(limit.ceil() as u64).to_string(),
        "-v",
        &format!("{}:/w:ro", dir.display()),
        "-e",
        "PLAYWRIGHT_MODULE=/tmp/node_modules/playwright",
        "-e",
        &format!("ID_ORIGIN={id_origin}"),
        "-e",
        &format!("SITE_LOGIN_URL={site_login}"),
        "-e",
        &format!("RETRIES={}", retry.tries - 1),
        "-e",
        &format!("RETRY_PAUSE_MS={}", retry.pause.as_millis()),
        &format!("mcr.microsoft.com/playwright:v{v}-noble"),
        "sh",
        "-c",
        &inner,
    ]
    .map(str::to_string);
    ("timeout", args.to_vec())
}

// batch-job: image pull, install and browser, all ended by `timeout` at `Tools::browser_limit`.
fn browser_step(
    t: &Tools,
    login: &str,
    auth: &str,
    id_origin: &str,
    site_login: &str,
) -> Result<String, String> {
    // Numbered as well: two steps in one process must not remove each other's directory.
    static STEP: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pilgrim-login-{}-{}",
        std::process::id(),
        STEP.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let guard = Cleanup(dir.clone());
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    std::fs::write(dir.join("authorize.mjs"), AUTHORIZE_JS).map_err(|e| e.to_string())?;
    let (program, args) = browser_command(t, &dir, id_origin, site_login);
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", t.podman))?;
    let fed = child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{login}\n{auth}\n").as_bytes());
    // A step that ended before reading is judged by its exit status, not by the broken pipe.
    if let Err(e) = fed {
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(e.to_string());
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    drop(guard);
    let said = mask(&String::from_utf8_lossy(&out.stderr));
    eprint!("{said}");
    // 124: ended by the term signal; no code: `timeout` had to kill, and died with its group.
    if matches!(out.status.code(), Some(124 | 137) | None) {
        let limit = t.browser_limit.as_secs_f64();
        return Err(format!("the browser step was ended, its limit is {limit}s"));
    }
    let redirect = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || redirect.is_empty() {
        return Err(format!(
            "the browser step did not return a redirect: {}",
            said.trim_end()
                .lines()
                .last()
                .unwrap_or("it printed nothing")
        ));
    }
    Ok(redirect)
}

struct Cleanup(std::path::PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The directory the client reads its state from: the named one, else `$HOME/.claude`.
pub fn client_config_dir(
    named: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    named
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| home.map(|h| Path::new(h).join(".claude")))
}

pub fn clear_needs_auth(config_dir: &Path, name: &str) -> bool {
    let cache = config_dir.join("mcp-needs-auth-cache.json");
    let Ok(text) = std::fs::read_to_string(&cache) else {
        return false;
    };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let Some(obj) = v.as_object_mut() else {
        return false;
    };
    if obj.remove(name).is_none() {
        return false;
    }
    std::fs::write(&cache, v.to_string()).is_ok()
}

// batch-job: waits on claude's own exit after the approval, bounded at 30 s.
pub fn run(t: &Tools, name: &str, project: &Path, server: &str, base: &str) -> Result<(), String> {
    let site_login = format!("{}/auth/login", origin(server)?);
    await_server(server, Retry::default())?;
    let code = mint_code(t)?;
    let login = login_url(base, &code)?;
    let id_origin = origin(base)?;
    println!("pilgrim-login: login code minted from the broker");

    let mut cmd = Command::new(&t.claude);
    cmd.args(["mcp", "login", "--no-browser", name])
        .current_dir(project);
    let (pty, mut child) = Pty::spawn(cmd)?;
    let url_re = Regex::new(r"https?://[^\s\x07\x1b]+/authorize[^\s\x07\x1b]*").unwrap();
    let mut buf = String::new();
    pty.read_until(&mut buf, URL_WAIT, Some(&url_re));
    let Some(auth) = url_re.find(&buf).map(|m| m.as_str().to_string()) else {
        let _ = child.kill();
        return Err(format!(
            "claude printed no authorization URL:\n{}",
            mask(&buf[buf.len().saturating_sub(800)..])
        ));
    };
    println!("pilgrim-login: authorization URL received");

    let redirect = match browser_step(t, &login, &auth, &id_origin, &site_login) {
        Ok(r) => r,
        Err(e) => {
            let _ = child.kill();
            return Err(e);
        }
    };
    pty.send(&redirect);
    pty.read_until(&mut buf, EXIT_WAIT, None);
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            _ if Instant::now() > deadline => {
                let _ = child.kill();
                break None;
            }
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    let tail = mask(&buf[buf.len().saturating_sub(700)..]);
    match status {
        Some(s) if s.success() => {
            println!("pilgrim-login: claude mcp login succeeded\n{tail}");
            let dir = t
                .config_dir
                .as_deref()
                .ok_or("neither CLAUDE_CONFIG_DIR nor HOME is set")?;
            check_sign_in(server, &stored_token(dir, name, server)?, Retry::default())?;
            println!("pilgrim-login: {name} accepted an authenticated call");
            if clear_needs_auth(dir, name) {
                println!("pilgrim-login: cleared the cached needs-auth for {name}");
            }
            Ok(())
        }
        other => Err(format!(
            "claude mcp login did not succeed ({other:?})\n{tail}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read as _};

    const UNKNOWN: &str = r#"{"error":"unknown_subject","message":"sign in once at https://site.test/auth/login, then reconnect"}"#;
    const AT_ONCE: Retry = Retry {
        tries: 3,
        pause: Duration::ZERO,
    };

    /// Answers one request per status, in order; returns the URL and each request's Authorization.
    fn stand_in(
        replies: &'static [(u16, &'static str)],
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind(testkit::own_loopback()).unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            replies
                .iter()
                .map(|(status, body)| {
                    let (stream, _) = listener.accept().unwrap();
                    let mut from = BufReader::new(stream);
                    let (mut auth, mut length, mut line) = (String::new(), 0, String::new());
                    while from.read_line(&mut line).unwrap() > 2 {
                        let lower = line.to_lowercase();
                        if let Some(n) = lower.strip_prefix("content-length:") {
                            length = n.trim().parse().unwrap();
                        }
                        if lower.starts_with("authorization:") {
                            auth = line.trim().to_string();
                        }
                        line.clear();
                    }
                    from.read_exact(&mut vec![0; length]).unwrap();
                    write!(
                        from.get_mut(),
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    auth
                })
                .collect()
        });
        (url, served)
    }

    #[test_id(tgbxr99)]
    #[test]
    fn a_502_and_a_503_are_waited_out_and_the_call_carries_the_token() {
        let (url, served) = stand_in(&[(502, ""), (503, ""), (200, "{}")]);
        check_sign_in(&url, "tok", AT_ONCE).unwrap();
        assert_eq!(served.join().unwrap(), ["Authorization: Bearer tok"; 3]);
    }

    #[test_id(tqh79qc)]
    #[test]
    fn a_server_still_restarting_when_the_tries_end_fails_naming_the_status() {
        let (url, served) = stand_in(&[(502, ""), (502, ""), (502, "")]);
        let e = await_server(&url, AT_ONCE).unwrap_err();
        assert!(e.contains("still answered 502"), "{e}");
        served.join().unwrap();
    }

    #[test_id(tntu0xa)]
    #[test]
    fn a_refusal_fails_with_the_servers_message_and_without_the_token() {
        let (url, served) = stand_in(&[(403, UNKNOWN), (401, "no good: s3cret")]);
        let e = check_sign_in(&url, "s3cret", AT_ONCE).unwrap_err();
        assert!(
            e.ends_with("(403): sign in once at https://site.test/auth/login, then reconnect"),
            "{e}"
        );
        let e = check_sign_in(&url, "s3cret", AT_ONCE).unwrap_err();
        assert!(e.ends_with("(401): no good: <x>"), "{e}");
        served.join().unwrap();
    }

    #[test_id(tzcx50q)]
    #[test]
    fn the_token_is_the_one_stored_for_this_server_and_url() {
        let dir = testkit::TempDir::new("pilgrim-token");
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"mcpOAuth":{"a|1":{"serverName":"a","serverUrl":"u","accessToken":""},
                "a|2":{"serverName":"a","serverUrl":"other","accessToken":"no"},
                "a|3":{"serverName":"a","serverUrl":"u","accessToken":"yes"}}}"#,
        )
        .unwrap();
        assert_eq!(stored_token(dir.path(), "a", "u").unwrap(), "yes");
        let e = stored_token(dir.path(), "b", "u").unwrap_err();
        assert!(e.contains("holds no token for b"), "{e}");
    }

    #[test_id(tzwmhir)]
    #[test]
    fn the_browser_step_runs_podman_under_timeout_and_gives_podman_the_limit_too() {
        assert_eq!(Tools::default().browser_limit, Duration::from_secs(900));
        let t = Tools {
            browser_limit: Duration::from_secs(1234),
            ..Tools::default()
        };
        let (program, args) = browser_command(&t, Path::new("d"), "id", "site");
        assert_eq!(program, "timeout");
        assert_eq!(args[..5], ["-k", "10", "1234", "podman", "run"]);
        assert!(
            args.windows(2).any(|w| w == ["--timeout", "1234"]),
            "{args:?}"
        );
    }

    /// What `browser_step` says of a podman that runs `script` and never reads its input.
    fn podman_that(script: &str) -> String {
        let dir = testkit::TempDir::new("pilgrim-podman");
        let podman = dir.path().join("podman");
        testkit::write_exe(&podman, &format!("#!/bin/sh\n{script}\n"));
        let t = Tools {
            podman: podman.display().to_string(),
            ..Tools::default()
        };
        // More than a pipe holds, so the write always breaks and the exit status must still judge.
        let login = "x".repeat(1 << 20);
        browser_step(&t, &login, "auth", "id", "site").unwrap_err()
    }

    #[test_id(tttuzp0)]
    #[test]
    fn a_browser_step_ended_at_its_limit_says_so() {
        for status in [124, 137] {
            assert_eq!(
                podman_that(&format!("exit {status}")),
                "the browser step was ended, its limit is 900s",
                "exit {status}"
            );
        }
    }

    #[test_id(tbrn8ix)]
    #[test]
    fn a_browser_step_that_fails_says_its_last_line() {
        assert_eq!(
            podman_that("echo no such image >&2; exit 1"),
            "the browser step did not return a redirect: no such image"
        );
    }

    #[test_id(tovt48o)]
    #[test]
    fn a_login_the_site_then_refuses_fails_the_run_with_the_sites_message() {
        let (url, served) = stand_in(&[(401, ""), (403, UNKNOWN)]);
        let dir = testkit::TempDir::new("pilgrim-run");
        let at = |name: &str| dir.path().join(name);
        testkit::write_exe(at("broker"), "#!/bin/sh\necho code\n");
        testkit::write_exe(
            at("claude"),
            "#!/bin/sh\necho https://id.test/authorize?x=1\nread -r redirect\n",
        );
        testkit::write_exe(
            at("podman"),
            "#!/bin/sh\necho \"$@\" >\"$0.args\"\ncat >/dev/null\necho http://localhost/cb\n",
        );
        std::fs::write(
            at(".credentials.json"),
            format!(r#"{{"mcpOAuth":{{"a":{{"serverName":"a","serverUrl":"{url}","accessToken":"tok"}}}}}}"#),
        )
        .unwrap();
        let t = Tools {
            broker: at("broker").display().to_string(),
            claude: at("claude").display().to_string(),
            podman: at("podman").display().to_string(),
            config_dir: Some(dir.path().to_path_buf()),
            ..Tools::default()
        };
        let e = run(&t, "a", dir.path(), &url, "https://id.test/login?code=").unwrap_err();
        assert!(e.contains("refused the signed-in call (403)"), "{e}");
        assert_eq!(served.join().unwrap(), ["", "Authorization: Bearer tok"]);
        let args = std::fs::read_to_string(at("podman.args")).unwrap();
        let site = format!("SITE_LOGIN_URL={}/auth/login", origin(&url).unwrap());
        assert!(args.contains(&site), "{args}");
    }
}
