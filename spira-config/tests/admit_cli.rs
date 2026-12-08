#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::{Command, Output};

fn admit(run: &Path, args: &[&str]) -> Output {
    Command::new(testkit::bin_exe("spira-admit"))
        .env_clear()
        .env("SPIRA_RUN", run)
        .args(args)
        .output()
        .unwrap()
}

#[test_id(twjd2oc)]
#[test]
fn help_and_no_argument_print_usage_and_exit_2() {
    let run = testkit::TempDir::new("admit-cli-usage");
    for args in [&[][..], &["help"][..], &["--help"][..]] {
        let out = admit(run.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("usage: spira-admit status"),
            "{args:?}"
        );
    }
}
