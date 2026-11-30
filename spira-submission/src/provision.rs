//! Provisioning for spira-submission: the tailnet address, a renewed tailscale certificate, the
//! password file derived from the IMAP users file, and the firewall rule. Every effect on the
//! host goes through [`Host`], so the decisions here are testable without tailscale or root.

use spira_config::bounded::Counted as _;
use crate::clock;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const RENEW_DAYS: i64 = 30;
pub const WARN_DAYS: i64 = 21;

/// Where provisioning keeps the certificate, key and password file, under `$HOME`.
pub const DIR: &str = ".config/spira/submission";

/// [`DIR`] under `home`.
pub fn dir_under(home: &Path) -> PathBuf {
    home.join(DIR)
}

/// Whether the certificate is due: none obtained yet, its expiry unreadable, or under
/// [`RENEW_DAYS`] left.
pub fn renew_due(obtained: bool, days: Option<i64>) -> bool {
    !obtained || days.is_none_or(|d| d < RENEW_DAYS)
}

/// The five values provisioning sets when they are empty, in the order it sets them, each with
/// the value it would set: `(config key, default)`.
pub fn defaults(dir: &Path, cert: &str, key: &str, user: &str, rcpt_domain: &str, addr: &str) -> [(&'static str, String); 5] {
    let d = dir.display();
    let pick = |cur: &str, default: String| if cur.is_empty() { default } else { cur.to_string() };
    [
        ("submission_cert", pick(cert, format!("{d}/cert.pem"))),
        ("submission_key", pick(key, format!("{d}/key.pem"))),
        ("submission_password_file", format!("{d}/password")),
        ("submission_from", format!("{user}@{rcpt_domain}")),
        ("submission_addr", addr.to_string()),
    ]
}

/// What a provisioning run that changed the listener's inputs says instead of restarting it.
pub const SOURCE_PICKS_UP: &str = "the scheduler's submission source picks this up: the certificate, key and password on its next connection, a first configuration on its next config read";

pub const OPERATOR_NOTE: &str = "tailscale will not issue a certificate to this user; run once: sudo tailscale set --operator=$USER";

pub fn needs_operator(err: &str) -> bool {
    err.contains("tailscale set --operator")
}

pub trait Host {
    fn run(&self, argv: &[&str]) -> Result<String, String>;
    fn now(&self) -> i64;
}

pub struct RealHost;

impl Host for RealHost {
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        let (prog, args) = argv.split_first().ok_or("empty command")?;
        // batch-job: tailscale cert blocks on certificate issuance
        let out = Command::new(prog).args(args).stdin(Stdio::null()).counted().output().map_err(|e| format!("{prog}: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("{} exited {}: {}", argv.join(" "), out.status.code().map_or("signal".into(), |c| c.to_string()), err.trim()))
        }
    }

    fn now(&self) -> i64 {
        clock::now()
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub toml_spec: String,
    pub addr: String,
    pub cert: String,
    pub key: String,
    pub password_file: String,
    pub from: String,
    pub user: String,
    pub port: u16,
    pub rcpt_domain: String,
    pub users_file: String,
    pub dir: PathBuf,
    pub ufw_conf: PathBuf,
    /// The `spira-config` that writes the provisioned values: the declared release's.
    pub spira_config: String,
}

impl Plan {
    pub fn from_spira(dir: PathBuf, ufw_conf: PathBuf) -> Result<Plan, String> {
        let get = spira_config::process::cfg;
        let port: u16 = get("SPIRA_SUBMISSION_PORT")?.trim().parse().map_err(|e| format!("SPIRA_SUBMISSION_PORT does not parse: {e}"))?;
        let s = |k: &str| get(k).map(|v| v.trim().to_string());
        Ok(Plan {
            toml_spec: spira_config::process::spec()?,
            addr: s("SPIRA_SUBMISSION_ADDR")?,
            cert: s("SPIRA_SUBMISSION_CERT")?,
            key: s("SPIRA_SUBMISSION_KEY")?,
            password_file: s("SPIRA_SUBMISSION_PASSWORD_FILE")?,
            from: s("SPIRA_SUBMISSION_FROM")?,
            user: s("SPIRA_SUBMISSION_USER")?,
            port,
            rcpt_domain: s("SPIRA_SUBMISSION_RCPT_DOMAIN")?,
            users_file: s("SPIRA_SUBMISSION_USERS_FILE")?,
            dir,
            ufw_conf,
            spira_config: spira_config::release_env::tool("spira-config")?,
        })
    }
}

pub fn tailnet_ip(out: &str) -> Option<String> {
    let l = out.lines().map(str::trim).find(|l| !l.is_empty())?;
    l.parse::<std::net::Ipv4Addr>().ok().map(|_| l.to_string())
}

pub fn dns_name(status_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(status_json).ok()?;
    let n = v.get("Self")?.get("DNSName")?.as_str()?.trim_end_matches('.');
    (!n.is_empty()).then(|| n.to_string())
}

/// The interface owning `ip` in `ip -o -4 addr show` output.
pub fn iface_for(ip: &str, ip_output: &str) -> Option<String> {
    ip_output.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        let _index = w.next()?;
        let iface = w.next()?;
        let mut rest = w;
        while let Some(t) = rest.next() {
            if t == "inet" {
                let cidr = rest.next()?;
                return (cidr.split('/').next() == Some(ip)).then(|| iface.trim_end_matches(':').to_string());
            }
        }
        None
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Firewall {
    /// No host firewall is active, so nothing can be closed.
    Absent,
    Open,
    Closed,
    Unknown(String),
}

impl Firewall {
    pub fn word(&self) -> &'static str {
        match self {
            Firewall::Absent => "none",
            Firewall::Open => "open",
            Firewall::Closed => "closed",
            Firewall::Unknown(_) => "unknown",
        }
    }
}

pub fn ufw_allows(status: &str, port: u16, iface: &str) -> bool {
    status.lines().any(|l| {
        let t: Vec<&str> = l.split_whitespace().collect();
        let Some(first) = t.first() else { return false };
        let on_port = *first == format!("{port}/tcp") || *first == port.to_string();
        let on_iface = match t.iter().position(|w| *w == "on") {
            Some(i) => t.get(i + 1) == Some(&iface),
            None => true,
        };
        on_port && on_iface && t.contains(&"ALLOW")
    })
}

pub fn allow_command(iface: &str, port: u16) -> Vec<String> {
    ["sudo", "-n", "ufw", "allow", "in", "on", iface, "to", "any", "port", &port.to_string(), "proto", "tcp"].iter().map(|s| s.to_string()).collect()
}

pub fn firewall_state(host: &dyn Host, plan: &Plan, iface: &str) -> Firewall {
    let enabled = std::fs::read_to_string(&plan.ufw_conf).is_ok_and(|t| t.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")));
    if !enabled {
        return Firewall::Absent;
    }
    match host.run(&["sudo", "-n", "ufw", "status"]) {
        Ok(s) if ufw_allows(&s, plan.port, iface) => Firewall::Open,
        Ok(_) => Firewall::Closed,
        Err(e) => Firewall::Unknown(e),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Password {
    Ok,
    Missing,
    /// Group or other bits set: the server refuses the file.
    Mode,
    Drifted,
    NoSource(String),
}

impl Password {
    pub fn word(&self) -> &'static str {
        match self {
            Password::Ok => "ok",
            Password::Missing => "missing",
            Password::Mode => "mode",
            Password::Drifted => "drifted",
            Password::NoSource(_) => "nosource",
        }
    }
}

/// `user:<hash>` from a dovecot-style users file: the same credential, minus the fields the
/// submission server has no use for.
pub fn derive_line(users: &str, user: &str) -> Option<String> {
    let prefix = format!("{user}:");
    users.lines().map(str::trim).find_map(|l| {
        let rest = l.strip_prefix(&prefix)?;
        let hash = rest.split(':').next().unwrap_or("");
        (!hash.is_empty()).then(|| format!("{user}:{hash}"))
    })
}

fn derived(plan: &Plan) -> Result<String, Password> {
    derived_of(&plan.users_file, &plan.user)
}

fn derived_of(users_file: &str, user: &str) -> Result<String, Password> {
    let text = std::fs::read_to_string(users_file).map_err(|e| Password::NoSource(format!("{users_file}: {e}")))?;
    derive_line(&text, user).ok_or_else(|| Password::NoSource(format!("{users_file} has no entry for {user}")))
}

/// Write `password_file`, mode 0600, with `user`'s line derived from `users_file`. A users file
/// that cannot give one is refused, naming why; nothing is written.
pub fn write_password(users_file: &str, user: &str, password_file: &str) -> Result<(), String> {
    let line = derived_of(users_file, user).map_err(|p| match p {
        Password::NoSource(e) => format!("password source unusable: {e}"),
        other => other.word().to_string(),
    })?;
    write_private(Path::new(password_file), format!("{line}\n").as_bytes())
}

pub fn password_state(plan: &Plan, password_file: &str) -> Password {
    password_state_of(&plan.users_file, &plan.user, password_file)
}

/// [`password_state`] from the users file, the user and the password file alone.
pub fn password_state_of(users_file: &str, user: &str, password_file: &str) -> Password {
    let want = match derived_of(users_file, user) {
        Ok(l) => l,
        Err(p) => return p,
    };
    let path = Path::new(password_file);
    let Ok(meta) = std::fs::metadata(path) else { return Password::Missing };
    if meta.permissions().mode() & 0o077 != 0 {
        return Password::Mode;
    }
    match std::fs::read_to_string(path) {
        Ok(have) if have.trim() == want => Password::Ok,
        _ => Password::Drifted,
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let w = || -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    w().map_err(|e| format!("{}: {e}", path.display()))
}

pub fn cert_days(cert: &Path, now: i64) -> Option<i64> {
    let f = std::fs::File::open(cert).ok()?;
    let der = rustls_pemfile::certs(&mut std::io::BufReader::new(f)).next()?.ok()?;
    Some((clock::not_after(&der)? - now).div_euclid(86400))
}

#[derive(Debug, Default)]
pub struct Report {
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

pub fn provision(host: &dyn Host, plan: &Plan) -> Report {
    let mut r = Report::default();
    // Whether a value the listener reads changed: said once, never a restart. The listener is the
    // scheduler's `submission` source; it reads the certificate, key and password per
    // connection and re-reads its config while dormant, so nothing here restarts anything.
    let mut changed = false;
    let layer = plan.toml_spec.rsplit(':').next().unwrap_or("").to_string();
    let mut eff = plan.clone();

    let ip = host.run(&["tailscale", "ip", "-4"]).ok().and_then(|o| tailnet_ip(&o));
    let name = host.run(&["tailscale", "status", "--json"]).ok().and_then(|o| dns_name(&o));
    if ip.is_none() {
        r.notes.push("tailscale is not up: no tailnet address, certificate or firewall rule to provision".into());
    }

    let set = |r: &mut Report, key: &str, value: &str, changed: &mut bool| -> bool {
        match host.run(&[&plan.spira_config, "set", &format!("spira.{key}"), value, &layer]) {
            Ok(_) => {
                r.notes.push(format!("set spira.{key} = {value}"));
                *changed = true;
                true
            }
            Err(e) => {
                r.errors.push(format!("cannot set spira.{key}: {e}"));
                false
            }
        }
    };
    let want_addr = if eff.addr.is_empty() { ip.clone().unwrap_or_default() } else { eff.addr.clone() };
    if !want_addr.is_empty() {
        let [(_, cert), (_, key), password, from, addr] = defaults(&plan.dir, &eff.cert, &eff.key, &plan.user, &plan.rcpt_domain, &want_addr);
        if let Err(e) = std::fs::create_dir_all(&plan.dir).and_then(|_| std::fs::set_permissions(&plan.dir, std::fs::Permissions::from_mode(0o700))) {
            r.errors.push(format!("{}: {e}", plan.dir.display()));
        }

        let mut obtained = Path::new(&cert).is_file() && Path::new(&key).is_file();
        if let Some(name) = &name {
            let now = host.now();
            let days = cert_days(Path::new(&cert), now);
            if renew_due(obtained, days) {
                let before = (std::fs::read(&cert).ok(), std::fs::read(&key).ok());
                match host.run(&["tailscale", "cert", "--cert-file", &cert, "--key-file", &key, name]) {
                    Err(e) if needs_operator(&e) => r.notes.push(format!("{OPERATOR_NOTE} (tailscale cert {name}: {e})")),
                    Err(e) => r.errors.push(format!("tailscale cert {name}: {e}")),
                    Ok(_) => {
                        let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
                        let after = (std::fs::read(&cert).ok(), std::fs::read(&key).ok());
                        if after != before {
                            r.notes.push(format!("renewed the certificate for {name}"));
                            changed = true;
                        } else {
                            r.notes.push(format!("tailscale cert left the certificate unchanged ({} days left)", cert_days(Path::new(&cert), now).map_or("?".into(), |d| d.to_string())));
                        }
                    }
                }
                obtained = Path::new(&cert).is_file() && Path::new(&key).is_file();
            } else {
                r.notes.push(format!("certificate for {name} has {} days left", days.unwrap_or(0)));
            }
        }

        if obtained {
            for ((k, default), cur) in [("submission_cert", cert), ("submission_key", key), password, from, addr].into_iter().zip([&mut eff.cert, &mut eff.key, &mut eff.password_file, &mut eff.from, &mut eff.addr]) {
                if cur.is_empty() && set(&mut r, k, &default, &mut changed) {
                    *cur = default;
                }
            }
        } else if eff.addr.is_empty() {
            r.notes.push("no certificate yet: spira.submission_* left unset, submission stays not configured".into());
        }
    }

    if !plan.users_file.is_empty() && !eff.password_file.is_empty() && !eff.addr.is_empty() {
        match password_state(&eff, &eff.password_file) {
            Password::Ok => {}
            Password::NoSource(e) => r.errors.push(format!("password source unusable: {e}")),
            _ => match derived(&eff) {
                Ok(line) => match write_private(Path::new(&eff.password_file), format!("{line}\n").as_bytes()) {
                    Ok(()) => r.notes.push(format!("wrote {} from {}", eff.password_file, plan.users_file)),
                    Err(e) => r.errors.push(e),
                },
                Err(Password::NoSource(e)) => r.errors.push(format!("password source unusable: {e}")),
                Err(_) => {}
            },
        }
    }

    if let (Some(ip), false) = (&ip, eff.addr.is_empty()) {
        match host.run(&["ip", "-o", "-4", "addr", "show"]).ok().and_then(|o| iface_for(ip, &o)) {
            None => r.errors.push(format!("no interface owns {ip}: cannot place the firewall rule")),
            Some(iface) => match firewall_state(host, &eff, &iface) {
                Firewall::Closed => {
                    let cmd = allow_command(&iface, eff.port);
                    let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
                    match host.run(&argv) {
                        Ok(_) => r.notes.push(format!("opened {}/tcp on {iface}", eff.port)),
                        Err(e) => r.errors.push(format!("cannot open {}/tcp on {iface} ({e}); as root: {}", eff.port, cmd[2..].join(" "))),
                    }
                }
                Firewall::Unknown(e) => r.errors.push(format!("cannot read the firewall ({e}); as root: {}", allow_command(&iface, eff.port)[2..].join(" "))),
                Firewall::Open | Firewall::Absent => {}
            },
        }
    }

    if changed {
        r.notes.push(SOURCE_PICKS_UP.into());
    }
    r
}

fn operator_granted(host: &dyn Host) -> Option<bool> {
    let prefs: serde_json::Value = serde_json::from_str(&host.run(&["tailscale", "debug", "prefs"]).ok()?).ok()?;
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty())?;
    Some(user == "root" || prefs.get("OperatorUser")?.as_str() == Some(user.as_str()))
}

/// What `doctor` reads: one `key=value` per line.
pub fn status(host: &dyn Host, plan: &Plan) -> String {
    let mut out = Vec::new();
    let configured = !plan.addr.is_empty();
    let ip = host.run(&["tailscale", "ip", "-4"]).ok().and_then(|o| tailnet_ip(&o));
    out.push(format!("configured={}", u8::from(configured)));
    out.push(format!("tailnet={}", u8::from(ip.is_some())));
    if ip.is_some() && operator_granted(host) == Some(false) {
        out.push("operator=missing".into());
    }
    if !configured {
        return out.join("\n") + "\n";
    }
    let listening = plan.addr.parse().map(|a| crate::health(std::net::SocketAddr::new(a, plan.port)).is_ok()).unwrap_or(false);
    out.push(format!("listening={}", u8::from(listening)));
    out.push(format!("addr={}:{}", plan.addr, plan.port));
    let iface = host.run(&["ip", "-o", "-4", "addr", "show"]).ok().and_then(|o| iface_for(&plan.addr, &o));
    out.push(format!("iface={}", iface.clone().unwrap_or_default()));
    let fw = match &iface {
        Some(i) => firewall_state(host, plan, i),
        None => Firewall::Unknown("no interface owns the address".into()),
    };
    out.push(format!("firewall={}", fw.word()));
    out.push(format!("cert_days={}", cert_days(Path::new(&plan.cert), host.now()).map_or("none".into(), |d| d.to_string())));
    let pw = if plan.users_file.is_empty() { None } else { Some(password_state(plan, &plan.password_file)) };
    out.push(format!("password={}", pw.as_ref().map_or("n/a", Password::word)));
    out.join("\n") + "\n"
}
