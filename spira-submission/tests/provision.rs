#[macro_use]
extern crate spira_test_id;
use spira_submission::clock;
use spira_submission::provision::*;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use testkit::TempDir;

const FIXTURE_CERT: &str = include_str!("fixtures/test-cert.pem");
const NOT_AFTER: i64 = 4_945_546_720;
const DAY: i64 = 86400;
const HASH: &str = "{SHA512-CRYPT}$6$abcdefgh$yIZAF3gQPvtKZO/9qOJKffAKKbtS3ef3qmwyugk4uWVjX8YZf/GV3A8SkFxEPY0T56CcilGrHKLffBsp6dLMG.";
const STATUS_JSON: &str = r#"{"Self":{"DNSName":"box.tail1234.ts.net."}}"#;
const IP_ADDR: &str = "1: lo    inet 127.0.0.1/8 scope host lo\n4: tailscale0    inet 100.64.0.9/32 scope global tailscale0\n";

struct Fake {
    now: i64,
    tailscale_up: bool,
    ufw_status: Result<String, String>,
}

impl Host for Fake {
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        let mut named: Vec<&str> = argv.to_vec();
        named[0] = named[0].rsplit('/').next().unwrap_or(named[0]);
        let argv = &named[..];
        match argv {
            ["tailscale", "ip", "-4"] if self.tailscale_up => Ok("100.64.0.9\n".into()),
            ["tailscale", "status", "--json"] if self.tailscale_up => Ok(STATUS_JSON.into()),
            ["tailscale", ..] => Err("tailscale is not running".into()),
            ["ip", ..] => Ok(IP_ADDR.into()),
            ["sudo", "-n", "ufw", "status"] => self.ufw_status.clone(),
            _ => Err(format!("unexpected {argv:?}")),
        }
    }
    fn now(&self) -> i64 {
        self.now
    }
}

fn fake(now: i64) -> Fake {
    Fake {
        now,
        tailscale_up: true,
        ufw_status: Ok("Status: active\n".into()),
    }
}

struct Box {
    _d: TempDir,
    plan: Plan,
}

fn plan(configured: bool) -> Box {
    let d = TempDir::new("provision");
    let dir = d.join("submission");
    std::fs::create_dir_all(&dir).unwrap();
    let users = d.join("users");
    std::fs::write(
        &users,
        format!("operator:{HASH}:1000:1000::/home/op\nother:{{PLAIN}}x:1:1\n"),
    )
    .unwrap();
    let ufw_conf = d.join("ufw.conf");
    std::fs::write(&ufw_conf, "ENABLED=yes\n").unwrap();
    let p = |n: &str| {
        if configured {
            dir.join(n).display().to_string()
        } else {
            String::new()
        }
    };
    let plan = Plan {
        addr: if configured {
            "100.64.0.9".into()
        } else {
            String::new()
        },
        cert: p("cert.pem"),
        password_file: p("password"),
        user: "operator".into(),
        port: 2587,
        users_file: users.display().to_string(),
        ufw_conf,
    };
    Box { _d: d, plan }
}

fn seed_cert(b: &Box, pem: &str) {
    std::fs::write(&b.plan.cert, pem).unwrap();
}

#[test_id(tg74h53)]
#[test]
fn the_certificate_expiry_is_read_from_the_der() {
    let _env = testkit::env_read();
    let b = plan(true);
    seed_cert(&b, FIXTURE_CERT);
    assert_eq!(
        cert_days(Path::new(&b.plan.cert), NOT_AFTER - 10 * DAY),
        Some(10)
    );
    assert_eq!(
        cert_days(Path::new(&b.plan.cert), NOT_AFTER + DAY),
        Some(-1)
    );
    assert_eq!(cert_days(Path::new(system_paths::NONEXISTENT), 0), None);
    assert_eq!(clock::iso(NOT_AFTER), "2126-09-20T02:58:40Z");
}

#[test_id(tp5mcb5)]
#[test]
fn the_password_file_follows_the_users_file_and_drift_is_seen() {
    let _env = testkit::env_read();
    let b = plan(true);
    seed_cert(&b, FIXTURE_CERT);
    let pw = b.plan.password_file.clone();
    assert_eq!(password_state(&b.plan, &pw), Password::Missing);

    let mend = || write_password(&b.plan.users_file, &b.plan.user, &pw).unwrap();
    mend();
    assert_eq!(password_state(&b.plan, &pw), Password::Ok);
    assert_eq!(
        std::fs::metadata(&pw).unwrap().permissions().mode() & 0o777,
        0o600
    );

    std::fs::write(
        &b.plan.users_file,
        "operator:{SHA512-CRYPT}$6$zzzzzzzz$rotated:1000:1000::/h\n",
    )
    .unwrap();
    assert_eq!(password_state(&b.plan, &pw), Password::Drifted);
    mend();
    assert_eq!(password_state(&b.plan, &pw), Password::Ok);

    std::fs::set_permissions(&pw, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(password_state(&b.plan, &pw), Password::Mode);
    mend();
    assert_eq!(password_state(&b.plan, &pw), Password::Ok);

    std::fs::write(&b.plan.users_file, "other:x:1:1\n").unwrap();
    assert!(matches!(
        password_state(&b.plan, &pw),
        Password::NoSource(_)
    ));
}

#[test_id(thnw7z6)]
#[test]
fn the_derived_line_is_a_credential_the_server_accepts() {
    let _env = testkit::env_read();
    let line = derive_line(&format!("operator:{HASH}:1000:1000::/h\n"), "operator").unwrap();
    let c = spira_submission::credential::Credential::parse(&line, "operator").unwrap();
    assert_eq!(
        c,
        spira_submission::credential::Credential::parse(HASH, "operator").unwrap()
    );
    assert_eq!(derive_line("operator::1:1\n", "operator"), None);
}

#[test_id(tipq3i6)]
#[test]
fn ufw_rules_are_matched_by_port_and_interface() {
    let _env = testkit::env_read();
    let st = "To  Action  From\n2587/tcp on tailscale0  ALLOW  Anywhere\n22/tcp  ALLOW  Anywhere\n";
    assert!(ufw_allows(st, 2587, "tailscale0"));
    assert!(!ufw_allows(st, 2587, "eth0"));
    assert!(!ufw_allows(st, 2588, "tailscale0"));
    assert!(ufw_allows(st, 22, "tailscale0"));
    assert!(!ufw_allows(
        "2587/tcp on tailscale0  DENY  Anywhere\n",
        2587,
        "tailscale0"
    ));
}

#[test_id(t5oibl9)]
#[test]
fn the_firewall_state_distinguishes_absent_closed_open_and_unreadable() {
    let _env = testkit::env_read();
    let b = plan(true);
    let f = fake(0);
    assert_eq!(firewall_state(&f, &b.plan, "tailscale0"), Firewall::Closed);
    let mut unreadable = fake(0);
    unreadable.ufw_status = Err("denied".into());
    assert!(matches!(
        firewall_state(&unreadable, &b.plan, "tailscale0"),
        Firewall::Unknown(_)
    ));
    std::fs::write(&b.plan.ufw_conf, "ENABLED=no\n").unwrap();
    assert_eq!(firewall_state(&f, &b.plan, "tailscale0"), Firewall::Absent);
    let mut open = fake(0);
    std::fs::write(&b.plan.ufw_conf, "ENABLED=yes\n").unwrap();
    open.ufw_status = Ok("2587/tcp on tailscale0 ALLOW Anywhere\n".into());
    assert_eq!(firewall_state(&open, &b.plan, "tailscale0"), Firewall::Open);
}

struct NoOperator<'a>(&'a Fake);

impl Host for NoOperator<'_> {
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        if argv.starts_with(&["tailscale", "cert"]) {
            return Err("tailscale cert exited 1: Use 'sudo tailscale cert ...'. To not require root, use 'sudo tailscale set --operator=$USER' once.".into());
        }
        if argv.starts_with(&["tailscale", "debug", "prefs"]) {
            return Ok(r#"{"OperatorUser":""}"#.into());
        }
        self.0.run(argv)
    }
    fn now(&self) -> i64 {
        self.0.now
    }
}

#[test_id(ttpnu29)]
#[test]
fn status_reports_a_missing_operator_grant() {
    let b = plan(false);
    let f = fake(0);
    let _env = testkit::env(&[("USER", Some("someone"))]);
    let s = status(&NoOperator(&f), &b.plan, true);
    assert!(s.lines().any(|l| l == "operator=missing"), "{s}");
}

struct Recording<'a>(&'a Fake, std::cell::RefCell<Vec<String>>);

impl Host for Recording<'_> {
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        self.1.borrow_mut().push(argv.join(" "));
        self.0.run(argv)
    }
    fn now(&self) -> i64 {
        self.0.now
    }
}

#[test_id(trfzvq9)]
#[test]
fn status_with_tailscale_off_runs_no_tailscale_and_still_reports_the_configured_plan() {
    let _env = testkit::env_read();
    let b = plan(true);
    seed_cert(&b, FIXTURE_CERT);
    let f = fake(NOT_AFTER - 10 * DAY);
    let host = Recording(&f, Default::default());
    let s = status(&host, &b.plan, false);
    let ran = host.1.borrow().join("\n");
    assert!(!ran.contains("tailscale"), "{ran}");
    for key in ["listening=", "firewall=", "cert_days=10", "password="] {
        assert!(s.lines().any(|l| l.starts_with(key)), "{key} in {s}");
    }
    assert!(!s.contains("tailnet"), "{s}");
}
