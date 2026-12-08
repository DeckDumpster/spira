//! `spira-runtime serve` opens the unit backend the config names, not the one its environment
//! does. Both values here are unknown ones, so whichever it reads, it refuses and names it.

use std::os::unix::net::UnixListener;
use std::process::Command;

#[test_id(txblovi)]
#[test]
fn serve_opens_the_backend_the_config_names_whatever_spira_units_exports() {
    let dir = testkit::TempDir::new("runtime-serve-units");
    let socket = dir.join("lc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            Ok(
                match argv.iter().map(String::as_str).take(2).collect::<Vec<_>>()[..] {
                    ["journal", "state"] => r#"{"rows":[],"next":null}"#,
                    ["journal", "open-effects" | "due"] => "[]",
                    ["journal", "poisoned"] if argv.iter().any(|a| a == "--all") => "[]",
                    ["journal", "poisoned"] => "null",
                    _ => "",
                }
                .to_string(),
            )
        })
    });
    let at = |sub: &str| dir.join(sub).display().to_string();
    let (socket, run, control) = (socket.display().to_string(), at("run"), at("rt.sock"));
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_SOCKET", &socket),
            ("SPIRA_RUN", &run),
            ("SPIRA_RUNTIME_SOCKET", &control),
            ("SPIRA_UNITS", "from-the-config"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    // batch-job: refuses at the unit manager and exits, before it serves anything
    let out = Command::new(testkit::bin_exe("spira-runtime"))
        .arg("serve")
        .env_remove("NOTIFY_SOCKET")
        .env("SPIRA_UNITS", "from-the-environment")
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &home)
        .env("HOME", dir.path())
        .env("XDG_RUNTIME_DIR", dir.path())
        .output()
        .expect("spira-runtime runs");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && said.contains("unit manager:")
            && said.contains("SPIRA_UNITS=from-the-config"),
        "{said}"
    );
}
