//! `gate check-crates` through the built binary, and `spira/build-fence.sh` run for real under
//! `bash` to see which crate scope it hands cargo.

#[macro_use]
extern crate spira_test_id;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use testkit::TempDir;

fn gate_bin() -> PathBuf {
    testkit::bin_exe("gate")
}

/// A workspace where `spira-otel` has a dependent and a dev-dependent, and `loner` has neither.
fn workspace(root: &Path) {
    let members = "[workspace]\nmembers = [\"spira-otel\", \"user\", \"tester\", \"loner\"]\n";
    std::fs::write(root.join("Cargo.toml"), members).unwrap();
    for (name, section) in [
        ("spira-otel", ""),
        ("user", "[dependencies]"),
        ("tester", "[dev-dependencies]"),
        ("loner", ""),
    ] {
        let dep = if section.is_empty() {
            String::new()
        } else {
            format!("{section}\nspira-otel = {{ path = \"../spira-otel\" }}\n")
        };
        std::fs::create_dir_all(root.join(name).join("src")).unwrap();
        std::fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\n{dep}"),
        )
        .unwrap();
    }
}

fn check_crates(repo: &Path, changed: &str) -> (i32, String, String) {
    let mut child = Command::new(gate_bin())
        .args(["check-crates", "--repo"])
        .arg(repo)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(changed.as_bytes())
        .unwrap();
    let o = child.wait_with_output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

#[test_id(tnwg87y)]
#[test]
fn check_crates_names_a_changed_crate_and_its_dependents_and_the_workspace_for_a_manifest() {
    let t = TempDir::new("gate-scope");
    workspace(&t);
    let (rc, out, err) = check_crates(&t, "M\tspira-otel/src/lib.rs\n");
    assert_eq!(
        (rc, out.as_str()),
        (0, "spira-otel\ntester\nuser\n"),
        "{err}"
    );
    let (rc, out, err) = check_crates(&t, "spira-otel/src/lib.rs\nCargo.toml\n");
    assert_eq!((rc, out.as_str()), (0, "--workspace\n"), "{err}");
}

#[test_id(to7yres)]
#[test]
fn check_crates_refuses_a_tree_with_no_workspace_and_an_unknown_argument() {
    let t = TempDir::new("gate-scope-none");
    let (rc, out, err) = check_crates(&t, "a/src/lib.rs\n");
    assert_eq!((rc, out.as_str()), (75, ""), "{err}");
    assert!(err.contains("no workspace manifest"), "{err}");
    let o = Command::new(gate_bin())
        .args(["check-crates", "--bogus"])
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

struct Fence {
    dir: TempDir,
    bin: PathBuf,
}

impl Fence {
    /// A tree carrying the real `build-fence.sh`, and a cargo that records what it was asked.
    fn new() -> Fence {
        let dir = TempDir::new("gate-build-fence");
        workspace(&dir);
        std::fs::create_dir_all(dir.join("spira")).unwrap();
        let script = testkit::manifest_dir().join("../spira/build-fence.sh");
        std::fs::copy(script, dir.join("spira/build-fence.sh")).unwrap();
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        testkit::write_exe(
            bin.join("cargo"),
            "#!/bin/bash\nprintf '%s\\n' \"$*\" > \"$CARGO_ARGS\"\n",
        );
        std::fs::write(dir.join("changed"), "M\tspira-otel/src/lib.rs\n").unwrap();
        Fence { dir, bin }
    }

    fn stub(&self, name: &str, body: &str) {
        testkit::write_exe(self.bin.join(name), &format!("#!/bin/bash\n{body}\n"));
    }

    /// The words of the cargo call, up to `--locked`.
    fn scope(&self) -> String {
        self.run_fence();
        let args = std::fs::read_to_string(self.dir.join("cargo.args")).unwrap();
        let words: Vec<&str> = args
            .split_whitespace()
            .skip(3)
            .take_while(|w| *w != "--locked")
            .collect();
        words.join(" ")
    }

    fn run_fence(&self) {
        let o = Command::new("bash")
            .arg(self.dir.join("spira/build-fence.sh"))
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}:{}",
                    self.bin.display(),
                    system_paths::USR_BIN,
                    system_paths::BIN
                ),
            )
            .env("HOME", &*self.dir)
            .env("CARGO", self.bin.join("cargo"))
            .env("CARGO_ARGS", self.dir.join("cargo.args"))
            .env("CARGO_TARGET_DIR", self.dir.join("target"))
            .env("SPIRA_GATE_FILES", self.dir.join("changed"))
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
}

#[test_id(tj5edtb)]
#[test]
fn build_fence_takes_its_scope_from_the_check_crates_verb_when_it_answers() {
    let f = Fence::new();
    std::os::unix::fs::symlink(gate_bin(), f.bin.join("gate")).unwrap();
    assert_eq!(f.scope(), "-p spira-otel -p tester -p user");
}

#[test_id(teu1wvy)]
#[test]
fn build_fence_never_hands_the_verb_to_a_gate_without_it() {
    let f = Fence::new();
    // A gate without the verb reads `check-crates` as a branch to judge.
    f.stub("gate", "[ \"$1\" = --help ] && { echo 'usage: gate <branch>'; exit 0; }\n: > \"$HOME/judged\"; echo not-a-crate");
    assert_eq!(f.scope(), "--workspace");
    assert!(
        !f.dir.join("judged").exists(),
        "the old gate was asked to judge a branch"
    );
}

#[test_id(t67btgo)]
#[test]
fn build_fence_checks_the_workspace_when_the_verb_does_not_answer() {
    let f = Fence::new();
    f.stub(
        "gate",
        "[ \"$1\" = --help ] && { echo '  gate check-crates'; exit 0; }\nexit 75",
    );
    assert_eq!(f.scope(), "--workspace");
}

#[test_id(t2hnpcg)]
#[test]
fn build_fence_checks_a_changed_list_past_the_pipe_buffer_whose_first_line_is_a_source_file() {
    let f = Fence::new();
    f.stub("gate", "exit 75");
    let changed: String = (0..4000)
        .map(|i| format!("M\tspira-otel/src/f{i:05}.rs\n"))
        .collect();
    assert!(changed.len() > 64 * 1024);
    std::fs::write(f.dir.join("changed"), changed).unwrap();
    f.run_fence();
    assert!(
        f.dir.join("cargo.args").exists(),
        "a build-surface diff past 64 KiB skipped cargo check"
    );
}

#[test_id(ta7sz48)]
#[test]
fn build_fence_checks_a_change_to_a_build_script_or_cargo_config_alone() {
    let f = Fence::new();
    f.stub("gate", "exit 75");
    for path in ["spira-otel/build.rs", ".cargo/config.toml"] {
        std::fs::write(f.dir.join("changed"), format!("M\t{path}\n")).unwrap();
        let _ = std::fs::remove_file(f.dir.join("cargo.args"));
        f.run_fence();
        assert!(f.dir.join("cargo.args").exists(), "{path} skipped cargo check");
    }
}
