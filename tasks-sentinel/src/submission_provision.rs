//! The runners of `submission-provision`, run by `worker-surfaces`: what the task decides is in
//! `deciders::submission_provision`.

pub use deciders::submission_provision::{
    ConfigSet, Firewall, FirewallOpen, Password, PasswordWrite, Plan, Renewal, Snapshot, CERT_RENEW,
    CONFIG_SET, FIREWALL_OPEN, NAME, OBSERVE, PASSWORD_WRITE, SUBMISSION_SOURCE, UNIT_RESTART,
};

// ---------------------------------------------------------------------------------------------
// Runners, run by the surfaces program. Host reads (`tailscale`, `ip`, `ufw`) go through the
// process port of [`Ports`]; the config write is `spira_config` in that process.

/// What the runners read and run on the host through.
pub struct Ports<'a> {
    pub proc: &'a dyn runtime::ports::Proc,
    /// The pinned config.
    pub cfg: &'a dyn Fn(&str) -> Result<String, String>,
    /// `$HOME`, the root of the submission directory; none refuses what needs it.
    pub home: Option<std::path::PathBuf>,
    /// Epoch seconds.
    pub now: i64,
    /// The system configuration directory `ufw.conf` is read under.
    pub etc: &'a std::path::Path,
}

struct ProcHost<'a>(&'a Ports<'a>);

impl spira_submission::provision::Host for ProcHost<'_> {
    // batch-job: tailscale cert blocks on certificate issuance (spira-submission's provision carried the same mark)
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        let (prog, args) = argv.split_first().ok_or("empty command")?;
        let spec = runtime::ports::ProcSpec {
            prog: prog.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: vec![],
            deadline: std::time::Duration::from_secs(110),
        };
        let out = self.0.proc.run(&spec)?;
        match out.code {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            code => Err(format!(
                "{} exited {}: {}",
                argv.join(" "),
                code.map_or("signal".into(), |c| c.to_string()),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    fn now(&self) -> i64 {
        self.0.now
    }
}

impl Ports<'_> {
    fn home(&self) -> Result<std::path::PathBuf, String> {
        self.home
            .clone()
            .filter(|h| !h.as_os_str().is_empty())
            .ok_or_else(|| "HOME is unset: the submission directory has no root".to_string())
    }

    fn expand(&self, p: &str) -> Result<String, String> {
        Ok(match p.strip_prefix("~/") {
            Some(rest) => self.home()?.join(rest).display().to_string(),
            None => p.to_string(),
        })
    }
}

/// The configured values, the tailnet, the certificate, the password file, the interface and
/// the firewall, read on the host.
pub fn observe(ports: &Ports) -> Result<String, String> {
    use spira_submission::provision as p;
    let get = |k: &str| (ports.cfg)(k).map(|v| v.trim().to_string());
    let plan = Plan {
        port: get("SPIRA_SUBMISSION_PORT")?,
        addr: get("SPIRA_SUBMISSION_ADDR")?,
        cert: get("SPIRA_SUBMISSION_CERT")?,
        key: get("SPIRA_SUBMISSION_KEY")?,
        password_file: get("SPIRA_SUBMISSION_PASSWORD_FILE")?,
        from: get("SPIRA_SUBMISSION_FROM")?,
        user: get("SPIRA_SUBMISSION_USER")?,
        rcpt_domain: get("SPIRA_SUBMISSION_RCPT_DOMAIN")?,
        users_file: get("SPIRA_SUBMISSION_USERS_FILE")?,
        unit: SUBMISSION_SOURCE.to_string(),
    };
    let host = ProcHost(ports);
    let now = p::Host::now(&host);
    let tailnet_ip = p::Host::run(&host, &["tailscale", "ip", "-4"])
        .ok()
        .and_then(|o| p::tailnet_ip(&o));
    let dns_name = p::Host::run(&host, &["tailscale", "status", "--json"])
        .ok()
        .and_then(|o| p::dns_name(&o));
    let dir = p::dir_under(&ports.home()?);
    let cert = if plan.cert.is_empty() {
        dir.join("cert.pem")
    } else {
        plan.cert.clone().into()
    };
    let key = if plan.key.is_empty() {
        dir.join("key.pem")
    } else {
        plan.key.clone().into()
    };
    let cert_days = if cert.is_file() && key.is_file() {
        p::cert_days(&cert, now).map(|d| d.clamp(0, i64::from(u32::MAX)) as u32)
    } else {
        None
    };
    let password_file = if plan.password_file.is_empty() {
        dir.join("password").display().to_string()
    } else {
        plan.password_file.clone()
    };
    let password = match p::password_state_of(&plan.users_file, &plan.user, &password_file) {
        p::Password::Ok => Password::Ok,
        p::Password::Missing => Password::Missing,
        p::Password::Mode => Password::Mode,
        p::Password::Drifted => Password::Drifted,
        p::Password::NoSource(_) => Password::NoSource,
    };
    let iface = tailnet_ip.as_ref().and_then(|ip| {
        p::Host::run(&host, &["ip", "-o", "-4", "addr", "show"])
            .ok()
            .and_then(|o| p::iface_for(ip, &o))
    });
    let firewall = match &iface {
        None => Firewall::Absent,
        Some(i) => {
            let lib_plan = p::Plan {
                addr: plan.addr.clone(),
                cert: String::new(),
                password_file: String::new(),
                user: plan.user.clone(),
                port: plan
                    .port
                    .parse()
                    .map_err(|e| format!("SPIRA_SUBMISSION_PORT does not parse: {e}"))?,
                users_file: String::new(),
                ufw_conf: ports.etc.join("ufw").join("ufw.conf"),
            };
            match p::firewall_state(&host, &lib_plan, i) {
                p::Firewall::Closed => Firewall::Closed,
                p::Firewall::Open => Firewall::Open,
                p::Firewall::Absent => Firewall::Absent,
                p::Firewall::Unknown(e) => return Err(format!("cannot read the firewall: {e}")),
            }
        }
    };
    serde_json::to_string(&Snapshot {
        plan,
        tailnet_ip,
        dns_name,
        cert_days,
        password,
        iface,
        firewall,
        day: deciders::submission_provision::the_day(now),
    })
    .map_err(|e| e.to_string())
}

/// `tailscale cert` into the submission directory. Operator-needed is an answer, not an error.
pub fn cert_renew(ports: &Ports, input: &str) -> Result<String, String> {
    use spira_submission::provision as p;
    let snap: Snapshot =
        serde_json::from_str(input).map_err(|e| format!("{CERT_RENEW}: bad input: {e}"))?;
    let name = snap
        .dns_name
        .clone()
        .ok_or_else(|| format!("{CERT_RENEW}: no tailnet name — refused"))?;
    let dir = p::dir_under(&ports.home()?);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let cert = if snap.plan.cert.is_empty() {
        dir.join("cert.pem").display().to_string()
    } else {
        snap.plan.cert.clone()
    };
    let key = if snap.plan.key.is_empty() {
        dir.join("key.pem").display().to_string()
    } else {
        snap.plan.key.clone()
    };
    let before = (std::fs::read(&cert).ok(), std::fs::read(&key).ok());
    let out = match p::Host::run(
        &ProcHost(ports),
        &[
            "tailscale",
            "cert",
            "--cert-file",
            &cert,
            "--key-file",
            &key,
            &name,
        ],
    ) {
        Err(e) if p::needs_operator(&e) => Renewal {
            renewed: false,
            note: Some(format!("{} (tailscale cert {name}: {e})", p::OPERATOR_NOTE)),
        },
        Err(e) => return Err(format!("tailscale cert {name}: {e}")),
        Ok(_) => {
            let _ =
                std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600));
            Renewal {
                renewed: (std::fs::read(&cert).ok(), std::fs::read(&key).ok()) != before,
                note: None,
            }
        }
    };
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// `spira-config set spira.<key> <value> <layer>`, as `spira_config::set_paths_in_file` on the
/// spec's last layer. Only an empty value is set.
pub fn config_set(ports: &Ports, input: &str) -> Result<String, String> {
    let c: ConfigSet =
        serde_json::from_str(input).map_err(|e| format!("{CONFIG_SET}: bad input: {e}"))?;
    let env_key = format!(
        "SPIRA_{}",
        c.key.trim_start_matches("spira.").to_ascii_uppercase()
    );
    if (ports.cfg)(&env_key).is_ok_and(|v| !v.trim().is_empty()) {
        return Err(format!("{CONFIG_SET}: {} is already set — refused", c.key));
    }
    let spec = spira_config::process::spec()?;
    let layer = spec.rsplit(':').next().unwrap_or("").to_string();
    let value = ports.expand(&c.value)?;
    spira_config::set_paths_in_file(std::path::Path::new(&layer), &[(&c.key, &value)])?;
    Ok(format!("set {} = {value}", c.key))
}

/// The password file, mode 0600, derived from the users file.
pub fn password_write(ports: &Ports, input: &str) -> Result<String, String> {
    let w: PasswordWrite =
        serde_json::from_str(input).map_err(|e| format!("{PASSWORD_WRITE}: bad input: {e}"))?;
    let file = ports.expand(&w.password_file)?;
    spira_submission::provision::write_password(&w.users_file, &w.user, &file)?;
    Ok(format!("wrote {file} from {}", w.users_file))
}

/// `sudo -n ufw allow in on <iface> to any port <port> proto tcp`.
pub fn firewall_open(ports: &Ports, input: &str) -> Result<String, String> {
    let f: FirewallOpen =
        serde_json::from_str(input).map_err(|e| format!("{FIREWALL_OPEN}: bad input: {e}"))?;
    let port: u16 = f
        .port
        .parse()
        .map_err(|e| format!("{FIREWALL_OPEN}: port {}: {e}", f.port))?;
    let cmd = spira_submission::provision::allow_command(&f.iface, port);
    let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
    spira_submission::provision::Host::run(&ProcHost(ports), &argv)
        .map(|_| format!("opened {port}/tcp on {}", f.iface))
}

/// Asks the scheduler's `submission` source to reload, which reads its config anew: a stamp in the
/// directory the source watches. Only that source reloads; any other name is refused.
pub fn unit_restart(run_dir: &std::path::Path, at_ms: u64, input: &str) -> Result<String, String> {
    task_kernel::submission::request_reload(run_dir, input.trim(), at_ms)
}

#[cfg(test)]
mod tests {
    use deciders::submission_provision as decider;
    use spira_submission::provision as library;

    #[test_id(tcrnjwm)]
    #[test]
    fn the_deciders_copies_of_the_renewal_and_default_rules_agree_with_the_librarys() {
        for obtained in [false, true] {
            for days in [None, Some(-1), Some(0), Some(29), Some(30), Some(31)] {
                assert_eq!(
                    decider::renew_due(obtained, days),
                    library::renew_due(obtained, days),
                    "{obtained} {days:?}"
                );
            }
        }
        for (cert, key, addr) in [("", "", ""), ("c.pem", "k.pem", "1.2.3.4"), ("", "k.pem", "1.2.3.4")] {
            assert_eq!(
                decider::defaults(cert, key, "u", "x", addr),
                library::defaults(std::path::Path::new(decider::DIR), cert, key, "u", "x", addr)
            );
        }
        assert_eq!(decider::DIR, format!("~/{}", library::DIR));
    }

    #[test_id(tyjggrz)]
    #[test]
    fn a_restart_asked_of_the_program_leaves_a_stamp_for_the_source_and_refuses_another_source() {
        let run = testkit::TempDir::new("provision-restart");
        crate::submission_provision::unit_restart(run.path(), 5, "submission\n").unwrap();
        assert!(task_kernel::submission::reload_dir(run.path()).join("5").is_file());
        let refused = crate::submission_provision::unit_restart(run.path(), 6, "mail.arrived").unwrap_err();
        assert!(refused.contains("refused"), "{refused}");
    }
}
