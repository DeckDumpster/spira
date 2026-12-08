//! The `mail sendmail` verb is the subject (the binary-spawning exception): its stdout line is
//! printed by `main`, which no in-process call reaches.

#[macro_use]
extern crate spira_test_id;
use std::io::Write;
use std::process::{Command, Stdio};

#[test_id(tosutr0)]
#[test]
fn the_verb_prints_one_line_naming_the_mailbox_and_the_unmatched_id() {
    let t = testkit::TempDir::new("mail-sendmail-verb");
    let over = t.path().join("over.toml");
    std::fs::write(
        &over,
        format!(
            "[spira]\nmail = \"{0}/mail\"\nrun = \"{0}/run\"\nmail_mute = false\n",
            t.path().display()
        ),
    )
    .unwrap();
    let base = t.path().join("base.toml");
    std::fs::write(&base, spira_config::process::complete_fixture_text()).unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let mut child = Command::new(testkit::bin_exe("mail"))
        .arg("sendmail")
        .env_clear()
        .env("HOME", t.path())
        .env("PATH", system_paths::USR_BIN)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_RELEASE", home.parent().unwrap())
        .env(
            "SPIRA_TOML",
            format!("{}:{}", base.display(), over.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"From: A <a@spira>\nSubject: s\nIn-Reply-To: <nosuch@spira>\n\nb\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "delivered to concierge; In-Reply-To <nosuch@spira> matches no mail: no bead changes\n"
    );
    assert_eq!(
        std::fs::read_dir(t.path().join("mail/concierge/new"))
            .unwrap()
            .count(),
        1
    );
}
