#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use testkit::gone;

const SLEEP_SECS: u64 = 600;
const HANG_SECS_UNUSED: u64 = 3333;
const KEY: &str = "SPIRA_TESTENV_BUILD_HANG_SECS";

fn workspace() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

struct Fixture {
    persona: Option<&'static str>,
    path: Option<std::ffi::OsString>,
    dir: testkit::TempDir,
}

struct Ran {
    pid: u32,
    code: i32,
    out: String,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = testkit::TempDir::new("work-test-deadline");
        let p = dir.path();
        for d in [
            "src",
            "tests",
            "tools/test-sandbox",
            "marks",
            "marks/compiling",
            "target",
        ] {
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
        Fixture {
            dir,
            persona: None,
            path: None,
        }
    }

    fn marks_dir(&self) -> PathBuf {
        self.dir.path().join("marks/compiling")
    }

    fn compile_marks(&self) -> usize {
        std::fs::read_dir(self.marks_dir()).unwrap().count()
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

    /// A build script, with a child of its own in another process group, that never finishes once
    /// `marks/hang` exists. The warm-up compiles it first, so no guarded run has to.
    fn hang_the_compile(&self) {
        let script = format!(
            "use std::os::unix::process::CommandExt;\nfn main() {{\n    let marks = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/marks/\");\n    println!(\"cargo:rerun-if-changed={{marks}}hang\");\n    if !std::path::Path::new(&format!(\"{{marks}}hang\")).exists() {{\n        return;\n    }}\n    let child = std::process::Command::new(\"sleep\").arg(\"{SLEEP_SECS}\").process_group(0).spawn().unwrap();\n    std::fs::write(format!(\"{{marks}}build_child.pid\"), child.id().to_string()).unwrap();\n    std::fs::write(format!(\"{{marks}}build.pid\"), std::process::id().to_string()).unwrap();\n    std::thread::sleep(std::time::Duration::from_secs({SLEEP_SECS}));\n}}\n"
        );
        std::fs::write(self.dir.path().join("build.rs"), script).unwrap();
        self.warm_up();
        std::fs::write(self.dir.path().join("marks/hang"), "").unwrap();
        std::fs::remove_file(self.dir.path().join("marks/unit_quick.ran")).unwrap();
    }

    fn warm_up(&self) {
        let warm = self.work_test((30, 1, 30, 1), &["--lib", "--", "unit_quick"]);
        assert_eq!(warm.code, 0, "{}", warm.out);
    }

    /// `work test -p fx <args>` with the four deadline keys as `(unit secs, periods, integration secs, periods)`.
    fn work_test(&self, keys: (u64, u64, u64, u64), args: &[&str]) -> Ran {
        self.work_test_guarded(HANG_SECS_UNUSED, keys, args)
    }

    fn work_test_guarded(&self, hang: u64, keys: (u64, u64, u64, u64), args: &[&str]) -> Ran {
        self.work(hang, keys, &[&["test", "-p", "fx"], args].concat())
    }

    fn work(&self, hang: u64, keys: (u64, u64, u64, u64), args: &[&str]) -> Ran {
        let hang = hang.to_string();
        let secs = [keys.0, keys.1, keys.2, keys.3].map(|n| n.to_string());
        let mut keys = vec![
            ("SPIRA_TESTENV_BUILD_HANG_SECS", hang.as_str()),
            ("SPIRA_UNIT_TEST_DEADLINE_SECS", &secs[0]),
            ("SPIRA_UNIT_TEST_DEADLINE_PERIODS", &secs[1]),
            ("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", &secs[2]),
            ("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS", &secs[3]),
        ];
        let socket = self.dir.path().join("lc.sock");
        keys.push(("SPIRA_LC_SOCKET", socket.to_str().unwrap()));
        let toml = spira_config::process::fixture_toml(self.dir.path(), &keys);
        let mut c = Command::new(testkit::bin_exe("work"));
        for ambient in ["SPIRA_RUNE", "SPIRA_WORK_ACTOR", "SPIRA_WORK_BEAD_ID"] {
            c.env_remove(ambient);
        }
        if let Some(persona) = self.persona {
            c.env("SPIRA_RUNE", persona)
                .env("SPIRA_WORK_BEAD_ID", "sp-calls");
        }
        if let Some(path) = &self.path {
            c.env("PATH", path);
        }
        let child = c
            .args(args)
            .current_dir(self.dir.path())
            .env(spira_config::process::TOML_ENV, &toml)
            .env("SPIRA_HOME", spira_config::process::fixture_home())
            .env("CARGO_TARGET_DIR", self.dir.path().join("target"))
            .env(spira_config::compile_clock::DIR_ENV, self.marks_dir())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let o = child.wait_with_output().unwrap();
        Ran {
            pid,
            code: o.status.code().unwrap_or(-1),
            out: format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        }
    }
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

#[test_id(t3qflsy)]
#[test]
fn a_compile_still_running_at_the_hang_guard_is_ended_with_its_tree_and_no_test_runs() {
    let f = Fixture::new();
    f.hang_the_compile();
    let r = f.work_test_guarded(10, (30, 1, 30, 1), &["--lib"]);
    assert_eq!(r.code, 124, "{}", r.out);
    let line = r
        .out
        .lines()
        .find(|l| l.contains(KEY))
        .unwrap_or_else(|| panic!("no line names the key: {}", r.out));
    assert!(
        line.starts_with("work test: test compile was still running after ")
            && line.contains(" seconds")
            && line.contains(&format!("{KEY} = 10")),
        "{line}"
    );
    assert!(!f.marked("unit_quick.ran"), "{}", r.out);
    for name in ["build", "build_child"] {
        assert!(gone(f.pid_of(name)), "{name} is still running");
    }
}

#[test_id(tr3doit)]
#[test]
fn a_test_bins_build_at_the_hang_guard_is_named_as_such_and_nextest_never_starts() {
    let f = Fixture::new();
    f.hang_the_compile();
    let manifest = f.dir.path().join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!("{text}[package.metadata.spira]\ntest-bins = [\"fx\"]\n"),
    )
    .unwrap();
    std::fs::write(f.dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    let r = f.work_test_guarded(10, (30, 1, 30, 1), &["--lib"]);
    assert_eq!(r.code, 124, "{}", r.out);
    assert!(
        r.out
            .contains("work test: test-bins build was still running after ")
            && r.out.contains(&format!("{KEY} = 10")),
        "{}",
        r.out
    );
    assert!(!r.out.contains("nextest run"), "{}", r.out);
    assert!(gone(f.pid_of("build")), "the build script is still running");
}

#[test_id(tc0yebm)]
#[test]
fn a_zero_compile_guard_is_refused_by_name_before_any_cargo_command_runs() {
    let f = Fixture::new();
    std::fs::write(f.dir.path().join("Cargo.toml"), "not a manifest").unwrap();
    let r = f.work_test_guarded(0, (30, 1, 30, 1), &["--lib"]);
    assert_ne!(r.code, 0, "{}", r.out);
    assert!(r.out.contains(KEY), "{}", r.out);
}

#[test_id(t8ysvfq)]
#[test]
fn a_test_run_longer_than_the_compile_guard_is_left_to_its_own_deadline() {
    let f = Fixture::new();
    f.warm_up();
    let r = f.work_test_guarded(20, (25, 1, 30, 1), &["--color", "always", "--lib"]);
    assert!(
        r.out.contains("was ended at the deadline of 25 seconds") && !r.out.contains(KEY),
        "{}",
        r.out
    );
}

#[test_id(tyzqc00)]
#[test]
fn a_compile_is_marked_for_the_session_clock_while_it_runs_and_not_while_tests_do() {
    let f = Fixture::new();
    let count = |into: &str| {
        format!("let marks = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/marks/\"); let n = std::fs::read_dir(format!(\"{{marks}}compiling\")).unwrap().count(); std::fs::write(format!(\"{{marks}}{into}\"), n.to_string()).unwrap();")
    };
    std::fs::write(
        f.dir.path().join("build.rs"),
        format!("fn main() {{ {} }}\n", count("during_compile")),
    )
    .unwrap();
    std::fs::write(
        f.dir.path().join("src/lib.rs"),
        format!(
            "#[cfg(test)]\nmod t {{\n    #[test] fn looks() {{ {} }}\n}}\n",
            count("during_test")
        ),
    )
    .unwrap();
    let r = f.work_test((30, 1, 30, 1), &["--lib"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let seen = |name: &str| std::fs::read_to_string(f.dir.path().join("marks").join(name)).unwrap();
    assert_eq!(seen("during_compile"), "1", "{}", r.out);
    assert_eq!(seen("during_test"), "0", "{}", r.out);
    assert_eq!(f.compile_marks(), 0);
}

/// Refuses the requests numbered in `refused`, answers "ok" to the rest and keeps each argv; a
/// connection that sends nothing ends it.
fn store_at(
    sock: &std::path::Path,
    refused: &'static [usize],
) -> std::thread::JoinHandle<Vec<Vec<String>>> {
    let listener = UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        let mut sent = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 {
                break;
            }
            let head: serde_json::Value = serde_json::from_str(&line).unwrap();
            let argv = if head.is_array() {
                head.clone()
            } else {
                head["argv"].clone()
            };
            sent.push(serde_json::from_value(argv).unwrap());
            let code = u8::from(refused.contains(&(sent.len() - 1)));
            let reply = format!("{{\"exit_code\":{code},\"len\":2}}\nok");
            stream.write_all(reply.as_bytes()).unwrap();
        }
        sent
    })
}

#[test_id(tspxmc3)]
#[test]
fn a_menders_compile_is_reported_when_it_starts_and_when_it_ends() {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    let sock = f.dir.path().join("lc.sock");
    let store = store_at(&sock, &[]);
    let r = f.work_test((30, 1, 30, 1), &["--lib", "--", "unit_quick"]);
    assert_eq!(r.code, 0, "{}", r.out);
    drop(UnixStream::connect(&sock).unwrap());
    let sent = store.join().unwrap();
    assert_eq!(sent.len(), 2, "{sent:?} {}", r.out);
    let pid = r.pid.to_string();
    for (call, edge) in sent.iter().zip(["begin", "end"]) {
        assert_eq!(
            call[..6],
            ["work", "sp-calls", "compile", edge, "--pid", &pid],
            "{sent:?}"
        );
        assert_eq!(call[6], "--start", "{sent:?}");
        assert_eq!(call[8..], ["--actor", "mender"], "{sent:?}");
    }
}

impl Fixture {
    fn git(&self, args: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// Drops the sleeping tests, so a whole-crate run ends green, and commits the result.
    fn quick_tests_only(&self) {
        let p = self.dir.path();
        std::fs::write(
            p.join("src/lib.rs"),
            "#[cfg(test)]\nmod t {\n    #[test] fn unit_quick() {}\n}\n",
        )
        .unwrap();
        std::fs::write(p.join("tests/it.rs"), "#[test] fn it_quick() {}\n").unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "quick"]);
    }

    /// What a mender's whole-crate `work test` sent the store.
    fn whole_crate_calls(&self) -> Vec<Vec<String>> {
        let sock = self.dir.path().join("lc.sock");
        let store = store_at(&sock, &[]);
        self.work_test((1, 1, 1, 1), &["--features", "integration"]);
        drop(UnixStream::connect(&sock).unwrap());
        store.join().unwrap()
    }
}

#[test_id(tuz2siu)]
#[test]
fn a_menders_green_whole_crate_run_is_one_check_that_ends_green_on_the_commit_it_ran() {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    f.quick_tests_only();
    let sent = f.whole_crate_calls();
    let head = f.git(&["rev-parse", "HEAD"]);
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (begin, end) = (&sent[0], &sent[1]);
    assert_eq!(begin[3], "begin", "{sent:?}");
    assert!(
        begin.windows(2).any(|w| w == ["--head", head.as_str()])
            && begin.contains(&"--check".into()),
        "{begin:?}"
    );
    assert_eq!(end[3], "end", "{sent:?}");
    assert!(end.contains(&"--green".into()), "{end:?}");
}

#[test_id(thyq6i5)]
#[test]
fn a_menders_whole_crate_run_with_a_failing_test_ends_without_green() {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    let sent = f.whole_crate_calls();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].contains(&"--check".into()), "{sent:?}");
    assert!(!sent[1].contains(&"--green".into()), "{sent:?}");
}

#[test_id(tu0ia38)]
#[test]
fn a_whole_crate_run_on_a_tree_with_uncommitted_changes_is_not_a_check() {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    f.quick_tests_only();
    let lib = f.dir.path().join("src/lib.rs");
    std::fs::write(
        &lib,
        format!("{}// edited\n", std::fs::read_to_string(&lib).unwrap()),
    )
    .unwrap();
    let sent = f.whole_crate_calls();
    assert!(!sent.is_empty(), "{sent:?}");
    assert!(
        sent.iter()
            .all(|c| !c.contains(&"--check".into()) && !c.contains(&"--green".into())),
        "{sent:?}"
    );
}

#[test_id(tn11c0t)]
#[test]
fn a_filtered_run_is_not_a_check() {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    f.quick_tests_only();
    let sock = f.dir.path().join("lc.sock");
    let store = store_at(&sock, &[]);
    let r = f.work_test(
        (30, 1, 30, 1),
        &["--features", "integration", "--", "it_quick"],
    );
    assert_eq!(r.code, 0, "{}", r.out);
    drop(UnixStream::connect(&sock).unwrap());
    let sent = store.join().unwrap();
    assert!(
        !sent.is_empty() && sent.iter().all(|c| !c.contains(&"--check".into())),
        "{sent:?}"
    );
}

/// What a mender's one-step run sent to a store that refused the requests numbered in `refused`.
fn edges_sent(refused: &'static [usize]) -> Vec<String> {
    let mut f = Fixture::new();
    f.persona = Some("mender");
    let sock = f.dir.path().join("lc.sock");
    let store = store_at(&sock, refused);
    let r = f.work_test((30, 1, 30, 1), &["--lib", "--", "unit_quick"]);
    assert_eq!(r.code, 0, "{}", r.out);
    drop(UnixStream::connect(&sock).unwrap());
    store.join().unwrap().iter().map(|c| c[3].clone()).collect()
}

#[test_id(tt8ygjr)]
#[test]
fn an_end_the_store_did_not_take_is_sent_again() {
    assert_eq!(edges_sent(&[1]), ["begin", "end", "end"]);
}

#[test_id(tozpx9k)]
#[test]
fn a_refused_begin_sends_no_end() {
    assert_eq!(edges_sent(&[0]), ["begin"]);
}

/// A manifest cargo rejects, and what cargo itself says of it in that directory.
fn break_manifest(f: &Fixture) -> String {
    std::fs::write(f.dir.path().join("Cargo.toml"), "not a manifest").unwrap();
    let o = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(f.dir.path())
        .output()
        .unwrap();
    let said = String::from_utf8(o.stderr).unwrap();
    assert!(!o.status.success() && said.contains("error"), "{said}");
    said
}

fn assert_cargo_refusal(r: &Ran, verb: &str, cargo_said: &str) {
    assert_eq!(r.code, work::REFUSED, "{}", r.out);
    assert!(
        r.out.starts_with(&format!(
            "work {verb}: cargo metadata failed with exit status 101"
        )),
        "{}",
        r.out
    );
    assert!(r.out.contains("fix the `Cargo.toml`"), "{}", r.out);
    assert!(r.out.contains(cargo_said), "{}", r.out);
}

#[test_id(tafzf92)]
#[test]
fn work_test_on_a_broken_manifest_carries_cargos_status_and_stderr() {
    let f = Fixture::new();
    let said = break_manifest(&f);
    let r = f.work_test((30, 1, 30, 1), &["--lib"]);
    assert_cargo_refusal(&r, "test", &said);
}

#[test_id(tgy6a9j)]
#[test]
fn work_crates_on_a_broken_manifest_carries_cargos_status_and_stderr() {
    let f = Fixture::new();
    testkit::git(f.dir.path(), &["branch", "local/main"]);
    let crates = || f.work(HANG_SECS_UNUSED, (30, 1, 30, 1), &["crates"]);
    let sound = crates();
    assert_eq!((sound.code, sound.out.as_str()), (0, "\n"));
    let said = break_manifest(&f);
    assert_cargo_refusal(&crates(), "crates", &said);
}

#[test_id(tf47mbu)]
#[test]
fn a_cargo_metadata_cut_at_its_deadline_is_named_as_cut_with_the_seconds() {
    let mut f = Fixture::new();
    let bin = f.dir.path().join("fake-bin");
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("cargo"),
        "#!/bin/sh\necho 'waiting for a lock' >&2\nexec sleep 600\n",
    );
    let rest = std::env::var_os("PATH").unwrap();
    let dirs = std::iter::once(bin).chain(std::env::split_paths(&rest));
    f.path = Some(std::env::join_paths(dirs).unwrap());
    let r = f.work_test((30, 1, 30, 1), &["--lib"]);
    assert_eq!(r.code, work::REFUSED, "{}", r.out);
    assert!(
        r.out
            .contains("cargo metadata was cut at its deadline of 5 seconds (exit status 124)")
            && r.out.contains("did not answer within the bound")
            && r.out
                .contains("`cargo metadata --format-version 1 --no-deps` by hand")
            && r.out.contains("waiting for a lock"),
        "{}",
        r.out
    );
}

#[test_id(ta7vkt8)]
#[test]
fn a_cargo_that_cannot_run_is_said_to_be_not_runnable() {
    let mut f = Fixture::new();
    let bin = f.dir.path().join("only-git");
    std::fs::create_dir(&bin).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|g| g.is_file())
        .unwrap();
    std::os::unix::fs::symlink(git, bin.join("git")).unwrap();
    f.path = Some(bin.into_os_string());
    let r = f.work_test((30, 1, 30, 1), &["--lib"]);
    assert_eq!(r.code, work::REFUSED, "{}", r.out);
    assert!(
        r.out.contains("cargo is not runnable") && r.out.contains("exit status 127"),
        "{}",
        r.out
    );
}
