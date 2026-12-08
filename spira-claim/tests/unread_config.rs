//! The binary's stdout when it cannot read its own config.

#[macro_use]
extern crate spira_test_id;

#[test_id(tyb55pf)]
#[test]
fn a_ready_read_with_no_readable_config_prints_the_cause_as_json_and_no_number_as_text() {
    for verb in ["ready-count", "rune-ready"] {
        for json in [false, true] {
            let out = std::process::Command::new(testkit::bin_exe("spira-claim"))
                .args([verb, "plan"])
                .args(json.then_some("--json"))
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("SPIRA_TOML", "nonexistent/unread-config")
                .output()
                .unwrap();
            let (said, err) = (
                String::from_utf8(out.stdout).unwrap(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            );
            assert_eq!(out.status.code(), Some(1), "{verb} {err}");
            assert!(err.contains("spira-claim: config: "), "{verb} {err}");
            if json {
                let said: serde_json::Value =
                    serde_json::from_str(&said).unwrap_or_else(|e| panic!("{verb}: {e}: {said:?}"));
                assert!(
                    said["error"]
                        .as_str()
                        .is_some_and(|e| e.starts_with("config: ")),
                    "{verb} {said}"
                );
            } else {
                assert_eq!(said, "", "{verb}");
            }
        }
    }
}
