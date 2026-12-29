//! `forge webhook`: the webhook secret in its credential file, and the GitHub App's webhook URL and
//! secret set through `PATCH /app/hook/config` with the App's JWT. The secret and the JWT travel only in
//! the file and the request: never in argv, a line printed or an error.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};

const SECRET_BYTES: usize = 32;

/// The App's webhook API and this host's Tailscale identity.
pub trait Hook {
    /// `tailscale status --json`.
    fn tailnet_status(&self) -> Result<Value, String>;
    /// `GET /app/hook/config`: its secret is always masked.
    fn config(&self) -> Result<Value, String>;
    /// `PATCH /app/hook/config`.
    fn set(&self, body: &Value) -> Result<(), String>;
}

pub struct Settings {
    pub secret_file: PathBuf,
    pub funnel_port: u16,
    pub tailscale: bool,
}

/// What a run says on each stream, none of it holding the secret.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub out: Vec<String>,
    pub err: Vec<String>,
}

/// Writes what a run said to the streams `forge webhook` has: errors first, as every verb does.
pub fn emit(said: &Said, out: &mut dyn Write, err: &mut dyn Write) {
    said.err.iter().for_each(|l| drop(writeln!(err, "{l}")));
    said.out.iter().for_each(|l| drop(writeln!(out, "{l}")));
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn fingerprint(secret: &str) -> String {
    hex(digest::digest(&digest::SHA256, secret.as_bytes()).as_ref())
}

fn sent_file(secret_file: &Path) -> PathBuf {
    let mut name = secret_file.as_os_str().to_owned();
    name.push(".sent");
    PathBuf::from(name)
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let wrote = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path));
    wrote.map_err(|e| format!("{}: {e}", path.display()))
}

/// The secret in `file`, generated into it (mode 600) when there is none.
fn secret_in(file: &Path) -> Result<(String, bool), String> {
    match std::fs::read_to_string(file) {
        Ok(text) if !text.trim().is_empty() => {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", file.display()))?;
            Ok((text.trim().to_string(), false))
        }
        Ok(_) => generate(file),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => generate(file),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

fn generate(file: &Path) -> Result<(String, bool), String> {
    let mut bytes = [0u8; SECRET_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no secure random bytes".to_string())?;
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let secret = hex(&bytes);
    write_private(file, &secret)?;
    Ok((secret, true))
}

/// Brings the App's webhook URL and secret to the Funnel address and the file's secret; changes nothing already so.
pub fn run(hook: &dyn Hook, settings: &Settings) -> (i32, Said) {
    let mut said = Said::default();
    match apply(hook, settings, &mut said) {
        Ok(()) => (0, said),
        Err(e) => {
            said.err.push(format!("forge: webhook: {e}"));
            (1, said)
        }
    }
}

fn apply(hook: &dyn Hook, settings: &Settings, said: &mut Said) -> Result<(), String> {
    if settings.secret_file.as_os_str().is_empty() {
        return Err("SPIRA_FORGE_HOOK_SECRET_FILE is empty: name the credential file first".into());
    }
    if !settings.tailscale {
        return Err(
            "spira.tailscale is false: the webhook URL is built from this host's tailnet name, so none is set"
                .into(),
        );
    }
    let url = spira_config::funnel::url(&hook.tailnet_status()?, settings.funnel_port)
        .ok_or("tailscale reports no name for this host")?;
    let (secret, created) = secret_in(&settings.secret_file)?;
    if created {
        said.out.push(format!(
            "webhook: wrote a new secret to {}",
            settings.secret_file.display()
        ));
    }
    let (sent, print) = (sent_file(&settings.secret_file), fingerprint(&secret));
    let current = hook.config()?;
    let matches = current["url"] == url.as_str()
        && current["content_type"] == "json"
        && std::fs::read_to_string(&sent).is_ok_and(|s| s.trim() == print);
    if matches {
        said.out.push(format!("webhook: unchanged: {url}"));
        return Ok(());
    }
    hook.set(&json!({"url": url, "content_type": "json", "insecure_ssl": "0", "secret": secret}))?;
    write_private(&sent, &print)?;
    said.out.push(format!("webhook: set to {url}"));
    Ok(())
}

/// Production: `tailscale status --json`, and the App's REST endpoint under its JWT.
pub struct RealHook {
    pub api: String,
    pub app_id: String,
    pub key_file: PathBuf,
    pub timeout: std::time::Duration,
}

impl RealHook {
    pub fn configured() -> Result<Self, String> {
        let cfg = |k: &str| spira_config::process::cfg(k).map(|v| v.trim().to_string());
        Ok(RealHook {
            api: cfg("SPIRA_GH_API")?,
            app_id: cfg("SPIRA_GH_APP_ID")?,
            key_file: cfg("SPIRA_GH_APP_KEY")?.into(),
            timeout: std::time::Duration::from_secs(spira_config::process::cfg_parse(
                "SPIRA_GH_TIMEOUT",
            )?),
        })
    }

    fn jwt(&self) -> Result<String, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        crate::app_jwt::sign(&self.app_id, &self.key_file, now)
    }

    fn call(
        &self,
        method: &str,
        body: Option<&Value>,
        limit: std::time::Duration,
    ) -> Result<Value, String> {
        let url = format!("{}/app/hook/config", self.api.trim_end_matches('/'));
        let request = ureq::AgentBuilder::new()
            .timeout(limit)
            .build()
            .request(method, &url)
            .set("Accept", "application/vnd.github+json")
            .set("User-Agent", "forge")
            .set("Authorization", &format!("Bearer {}", self.jwt()?));
        let reply = match body {
            Some(b) => request
                .set("Content-Type", "application/json")
                .send_string(&b.to_string()),
            None => request.call(),
        };
        match reply {
            Ok(r) => serde_json::from_str(
                &r.into_string()
                    .map_err(|e| format!("{method} /app/hook/config: {e}"))?,
            )
            .map_err(|e| format!("{method} /app/hook/config: {e}")),
            Err(ureq::Error::Status(code, _)) => {
                Err(format!("{method} /app/hook/config: status code {code}"))
            }
            Err(_) => Err(format!("{method} /app/hook/config: the request failed")),
        }
    }
}

impl Hook for RealHook {
    fn tailnet_status(&self) -> Result<Value, String> {
        // EXTERNAL: tailscale, under the bounded runner
        let out = spira_config::bounded::bounded("tailscale")
            .args(["status", "--json"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("tailscale: {e}"))?;
        if !out.status.success() {
            return Err("tailscale status failed: is tailscaled running?".into());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("tailscale status --json: {e}"))
    }

    fn config(&self) -> Result<Value, String> {
        self.call("GET", None, self.timeout)
    }

    fn set(&self, body: &Value) -> Result<(), String> {
        let what = "PATCH the GitHub webhook";
        spira_config::outside::within(what, self.timeout, |t| self.call("PATCH", Some(body), t))
            .map_err(|e| e.to_string())?
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A fake App API that remembers what it was last set to, and answers the way GitHub does: the secret masked.
    struct FakeApp {
        url: RefCell<String>,
        patches: RefCell<Vec<Value>>,
    }

    impl FakeApp {
        fn new(url: &str) -> Self {
            FakeApp {
                url: RefCell::new(url.into()),
                patches: RefCell::default(),
            }
        }
    }

    impl Hook for FakeApp {
        fn tailnet_status(&self) -> Result<Value, String> {
            Ok(json!({"BackendState": "Running", "Self": {"DNSName": "box.tail.ts.net."}}))
        }

        fn config(&self) -> Result<Value, String> {
            let content_type = if self.patches.borrow().is_empty() {
                "form"
            } else {
                "json"
            };
            Ok(
                json!({"url": *self.url.borrow(), "content_type": content_type, "insecure_ssl": "0", "secret": "********"}),
            )
        }

        fn set(&self, body: &Value) -> Result<(), String> {
            *self.url.borrow_mut() = body["url"].as_str().unwrap().to_string();
            self.patches.borrow_mut().push(body.clone());
            Ok(())
        }
    }

    fn settings(dir: &Path) -> Settings {
        Settings {
            secret_file: dir.join("creds").join("hook-secret"),
            funnel_port: 8443,
            tailscale: true,
        }
    }

    fn everything_said(said: &Said) -> String {
        [said.out.join("\n"), said.err.join("\n")].join("\n")
    }

    #[test_id(txrkj2g)]
    #[test]
    fn the_first_run_writes_the_secret_at_mode_600_and_sends_the_funnel_url_and_that_secret_in_one_patch_without_saying_it(
    ) {
        let dir = testkit::TempDir::new("forge-webhook");
        let (app, s) = (FakeApp::new(""), settings(dir.path()));
        let (code, said) = run(&app, &s);
        assert_eq!(code, 0, "{said:?}");
        let secret = std::fs::read_to_string(&s.secret_file).unwrap();
        assert_eq!(
            std::fs::metadata(&s.secret_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(secret.len(), SECRET_BYTES * 2);
        let [patch] = &app.patches.borrow()[..] else {
            panic!("one patch")
        };
        assert_eq!(
            (
                patch["url"].as_str(),
                patch["secret"].as_str(),
                patch["content_type"].as_str()
            ),
            (
                Some("https://box.tail.ts.net:8443/github"),
                Some(secret.as_str()),
                Some("json")
            )
        );
        assert!(!everything_said(&said).contains(&secret), "{said:?}");
        assert_eq!(
            std::fs::metadata(sent_file(&s.secret_file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test_id(tsed2xa)]
    #[test]
    fn what_the_command_prints_to_stdout_and_stderr_holds_neither_the_secret_nor_its_fingerprint() {
        let dir = testkit::TempDir::new("forge-webhook-streams");
        let (app, s) = (FakeApp::new(""), settings(dir.path()));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        for _ in 0..2 {
            let (code, said) = run(&app, &s);
            assert_eq!(code, 0);
            emit(&said, &mut out, &mut err);
        }
        let secret = std::fs::read_to_string(&s.secret_file).unwrap();
        let printed = format!(
            "{}{}",
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap()
        );
        assert!(
            printed.contains("webhook: set to") && printed.contains("webhook: unchanged"),
            "{printed}"
        );
        assert!(
            !printed.contains(&secret) && !printed.contains(&fingerprint(&secret)),
            "{printed}"
        );
    }

    #[test_id(tppcydp)]
    #[test]
    fn a_second_run_with_matching_settings_sends_no_change_and_keeps_the_secret() {
        let dir = testkit::TempDir::new("forge-webhook-again");
        let (app, s) = (FakeApp::new(""), settings(dir.path()));
        run(&app, &s);
        let secret = std::fs::read_to_string(&s.secret_file).unwrap();
        let (code, said) = run(&app, &s);
        assert_eq!(
            (
                code,
                app.patches.borrow().len(),
                std::fs::read_to_string(&s.secret_file).unwrap()
            ),
            (0, 1, secret.clone())
        );
        assert!(
            said.out.iter().any(|l| l.contains("unchanged"))
                && !everything_said(&said).contains(&secret),
            "{said:?}"
        );
    }

    #[test_id(tdhdu5x)]
    #[test]
    fn a_url_changed_at_the_app_or_a_secret_changed_in_the_file_is_sent_again() {
        let dir = testkit::TempDir::new("forge-webhook-drift");
        let (app, s) = (FakeApp::new(""), settings(dir.path()));
        run(&app, &s);
        *app.url.borrow_mut() = "https://elsewhere.example/github".into();
        run(&app, &s);
        assert_eq!(app.patches.borrow().len(), 2);
        std::fs::write(&s.secret_file, "operator-chosen\n").unwrap();
        run(&app, &s);
        let patches = app.patches.borrow();
        assert_eq!(
            (patches.len(), patches[2]["secret"].as_str()),
            (3, Some("operator-chosen"))
        );
        assert_eq!(
            std::fs::metadata(&s.secret_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test_id(t97ri77)]
    #[test]
    fn an_app_that_refuses_leaves_no_record_that_it_was_set_and_says_neither_secret_nor_token() {
        struct Refusing;
        impl Hook for Refusing {
            fn tailnet_status(&self) -> Result<Value, String> {
                FakeApp::new("").tailnet_status()
            }
            fn config(&self) -> Result<Value, String> {
                Ok(json!({"url": "", "content_type": "form"}))
            }
            fn set(&self, _: &Value) -> Result<(), String> {
                Err("PATCH /app/hook/config: status code 401".into())
            }
        }
        let dir = testkit::TempDir::new("forge-webhook-refused");
        let s = settings(dir.path());
        let (code, said) = run(&Refusing, &s);
        assert_eq!(code, 1);
        assert!(
            said.err.iter().any(|l| l.contains("status code 401")),
            "{said:?}"
        );
        assert!(!sent_file(&s.secret_file).exists());
        assert!(!everything_said(&said).contains(&std::fs::read_to_string(&s.secret_file).unwrap()));
    }

    #[test_id(t0oufxd)]
    #[test]
    fn with_tailscale_off_the_webhook_is_refused_without_asking_tailscale_or_the_app() {
        struct Untouched;
        impl Hook for Untouched {
            fn tailnet_status(&self) -> Result<Value, String> {
                panic!("tailscale was run")
            }
            fn config(&self) -> Result<Value, String> {
                panic!("the app was read")
            }
            fn set(&self, _: &Value) -> Result<(), String> {
                panic!("the app was written")
            }
        }
        let dir = testkit::TempDir::new("webhook-off");
        let off = Settings {
            tailscale: false,
            ..settings(dir.path())
        };
        let (code, said) = run(&Untouched, &off);
        assert_eq!(code, 1);
        assert!(said.err[0].contains("spira.tailscale"), "{said:?}");
    }

    #[test_id(tfldk3t)]
    #[test]
    fn an_empty_secret_file_setting_is_refused_before_anything_is_written_or_sent() {
        let app = FakeApp::new("");
        let (code, said) = run(
            &app,
            &Settings {
                secret_file: PathBuf::new(),
                funnel_port: 8443,
                tailscale: true,
            },
        );
        assert_eq!((code, app.patches.borrow().len()), (1, 0));
        assert!(
            said.err[0].contains("SPIRA_FORGE_HOOK_SECRET_FILE"),
            "{said:?}"
        );
    }

    /// Answers each scripted `(status, body)` in turn on a loopback port, returning the base URL and the requests as they arrived.
    fn app_api(script: Vec<(u16, &'static str)>) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in script {
                let (mut conn, _) = listener.accept().unwrap();
                let mut got = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = conn.read(&mut chunk).unwrap();
                    got.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    let Some((head, rest)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if rest.len() >= length {
                        break;
                    }
                }
                seen.send(String::from_utf8_lossy(&got).into_owned())
                    .unwrap();
                write!(conn, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (base, requests)
    }

    fn real(api: String) -> RealHook {
        RealHook {
            api,
            app_id: "123".into(),
            key_file: crate::app_jwt::tests::fixture_key(),
            timeout: std::time::Duration::from_secs(10),
        }
    }

    #[test_id(t3676pt)]
    #[test]
    fn the_real_app_call_signs_with_the_app_key_sends_the_secret_in_the_body_only_and_an_error_names_neither(
    ) {
        let (api, requests) = app_api(vec![
            (
                200,
                r#"{"url":"https://x/github","content_type":"json","secret":"********"}"#,
            ),
            (200, "{}"),
            (
                401,
                r#"{"message":"A JSON web token could not be decoded"}"#,
            ),
        ]);
        let hook = real(api);
        assert_eq!(hook.config().unwrap()["url"], "https://x/github");
        hook.set(&json!({"url": "https://x/github", "secret": "s3cr3t-value"}))
            .unwrap();
        let (get, patch) = (requests.recv().unwrap(), requests.recv().unwrap());
        assert!(
            get.starts_with("GET /app/hook/config ")
                && patch.starts_with("PATCH /app/hook/config "),
            "{get}\n{patch}"
        );
        let bearer = |req: &str| {
            req.lines()
                .find_map(|l| {
                    l.strip_prefix("authorization: Bearer ")
                        .or_else(|| l.strip_prefix("Authorization: Bearer "))
                })
                .map(str::to_string)
                .unwrap()
        };
        let jwt = bearer(&patch);
        assert_eq!(jwt.split('.').count(), 3);
        assert!(patch.contains("s3cr3t-value"), "{patch}");
        assert!(
            !patch
                .lines()
                .take_while(|l| !l.is_empty())
                .any(|l| l.contains("s3cr3t-value")),
            "the secret rides the body, not a header"
        );
        let err = hook.set(&json!({"secret": "s3cr3t-value"})).unwrap_err();
        let jwt = bearer(&requests.recv().unwrap());
        assert!(
            err.contains("status code 401") && !err.contains("s3cr3t-value") && !err.contains(&jwt),
            "{err}"
        );
    }
}
