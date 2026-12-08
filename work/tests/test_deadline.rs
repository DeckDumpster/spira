#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::Command;

const SLEEP_SECS: u64 = 600;

fn workspace() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

struct Fixture {
    dir: testkit::TempDir,
}

struct Ran {
    code: i32,
    out: String,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = testkit::TempDir::new("work-test-deadline");
        let p = dir.path();
        for d in ["src", "tests", "tools/test-sandbox", "marks", "target"] {
            std::fs::create_dir_all(p.join(d)).unwrap();
        }
        for f in ["runner", "cargo-config.toml"] {
            std::fs::copy(
                workspace().join("tools/test-sandbox").join(f),
                p.join("tools/test-sandbox").join(f),
            )
            .unwrap();
        }
        std::fs::write(p.join("Cargo.toml"), "[package]\nname = \"fx\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nintegration = []\n[workspace]\n").unwrap();
        let body = format!(
            "fn sleeper(name: &str) {{\n    let marks = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/marks/\");\n    std::fs::write(format!(\"{{marks}}{{name}}.pid\"), std::process::id().to_string()).unwrap();\n    std::thread::sleep(std::time::Duration::from_secs({SLEEP_SECS}));\n}}\nfn mark(name: &str) {{\n    std::fs::write(format!(\"{{}}/marks/{{name}}.ran\", env!(\"CARGO_MANIFEST_DIR\")), \"\").unwrap();\n}}\n"
        );
        std::fs::write(p.join("src/lib.rs"), format!("#[cfg(test)]\nmod t {{\n{body}\n    #[test] fn unit_sleeper() {{ sleeper(\"unit\") }}\n    #[test] fn unit_quick() {{ mark(\"unit_quick\") }}\n}}\n")).unwrap();
        std::fs::write(p.join("tests/it.rs"), format!("{body}\n#[test] fn it_sleeper() {{ sleeper(\"it\") }}\n#[test] fn it_quick() {{ mark(\"it_quick\") }}\n")).unwrap();
        let git = |a: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(p)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        Fixture { dir }
    }

    fn marked(&self, name: &str) -> bool {
        self.dir.path().join("marks").join(name).exists()
    }

    fn pid_of(&self, name: &str) -> u32 {
        std::fs::read_to_string(self.dir.path().join("marks").join(format!("{name}.pid")))
            .expect("the sleeping test started")
            .parse()
            .unwrap()
    }

    /// `work test -p fx <args>` with the four deadline keys as `(unit secs, periods, integration secs, periods)`.
    fn work_test(&self, keys: (u64, u64, u64, u64), args: &[&str]) -> Ran {
        let secs = [keys.0, keys.1, keys.2, keys.3].map(|n| n.to_string());
        let toml = spira_config::process::fixture_toml(
            self.dir.path(),
            &[
                ("SPIRA_UNIT_TEST_DEADLINE_SECS", &secs[0]),
                ("SPIRA_UNIT_TEST_DEADLINE_PERIODS", &secs[1]),
                ("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", &secs[2]),
                ("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS", &secs[3]),
            ],
        );
        let o = Command::new(testkit::bin_exe("work"))
            .args(["test", "-p", "fx"])
            .args(args)
            .current_dir(self.dir.path())
            .env(spira_config::process::TOML_ENV, &toml)
            .env("SPIRA_HOME", spira_config::process::fixture_home())
            .env("CARGO_TARGET_DIR", self.dir.path().join("target"))
            .output()
            .unwrap();
        Ran {
            code: o.status.code().unwrap_or(-1),
            out: format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        }
    }
}

fn gone(pid: u32) -> bool {
    !Path::new(system_paths::PROC).join(pid.to_string()).exists()
}

#[test_id(tcbwupc)]
#[test]
fn a_unit_test_past_the_unit_deadline_is_ended_and_named_with_the_seconds() {
    let f = Fixture::new();
    let r = f.work_test((1, 2, 100, 1), &["--lib"]);
    assert_ne!(r.code, 0, "{}", r.out);
    assert!(
        r.out.contains("unit_sleeper") && r.out.contains("was ended at the deadline of 2 seconds"),
        "{}",
        r.out
    );
    assert!(gone(f.pid_of("unit")), "the sleeping test is still running");
}

#[test_id(tt0hkzm)]
#[test]
fn a_tests_target_test_past_the_integration_deadline_is_ended_and_named_with_the_seconds() {
    let f = Fixture::new();
    let r = f.work_test((100, 1, 1, 3), &["--test", "it"]);
    assert_ne!(r.code, 0, "{}", r.out);
    assert!(
        r.out.contains("it_sleeper") && r.out.contains("was ended at the deadline of 3 seconds"),
        "{}",
        r.out
    );
    assert!(gone(f.pid_of("it")), "the sleeping test is still running");
}

#[test_id(tyu9ecs)]
#[test]
fn a_zero_deadline_key_is_refused_by_name_and_no_test_runs() {
    let f = Fixture::new();
    for (keys, key) in [
        ((0, 1, 5, 1), "SPIRA_UNIT_TEST_DEADLINE_SECS"),
        ((5, 1, 5, 0), "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS"),
    ] {
        let r = f.work_test(keys, &["--lib", "--test", "it"]);
        assert_ne!(r.code, 0, "{}", r.out);
        assert!(r.out.contains(key), "{}", r.out);
        assert!(
            !f.marked("unit_quick.ran") && !f.marked("it_quick.ran"),
            "a test ran under {key} = 0"
        );
    }
}

#[test_id(t6w2a7e)]
#[test]
fn a_filter_after_the_double_dash_runs_only_the_matching_tests() {
    let f = Fixture::new();
    let r = f.work_test(
        (30, 1, 30, 1),
        &["--lib", "--test", "it", "--", "unit_quick"],
    );
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(f.marked("unit_quick.ran"), "{}", r.out);
    assert!(
        !f.marked("it_quick.ran") && !f.marked("unit.pid") && !f.marked("it.pid"),
        "{}",
        r.out
    );
}
