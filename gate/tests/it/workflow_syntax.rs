//! The `workflow-syntax` fence, run as `gate.steps` runs it, on a tree of workflow files.

use std::path::{Path, PathBuf};
use std::process::Command;
use testkit::TempDir;

const SCRIPT: &str = "spira/workflow-syntax.sh";
const JOB_ENV_RUNNER: &str =
    "    runs-on: ubuntu-latest\n    env:\n      SPIRA_TOML: ${{ runner.temp }}/ci-config.toml\n";

fn repo() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn step() -> String {
    let steps = std::fs::read_to_string(repo().join("gate.steps")).unwrap();
    let line = steps
        .lines()
        .find(|l| l.starts_with("step ") && l.contains(SCRIPT))
        .expect("gate.steps has no step running the workflow-syntax fence");
    line["step ".len()..].to_string()
}

fn shipped(tree: &Path) {
    let wf = tree.join(".github/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    for e in std::fs::read_dir(repo().join(".github/workflows")).unwrap() {
        let p = e.unwrap().path();
        std::fs::copy(&p, wf.join(p.file_name().unwrap())).unwrap();
    }
    std::fs::create_dir_all(tree.join("spira")).unwrap();
    std::fs::copy(repo().join(SCRIPT), tree.join(SCRIPT)).unwrap();
}

fn put(tree: &Path, name: &str, text: &str) {
    std::fs::write(tree.join(".github/workflows").join(name), text).unwrap();
}

fn run_with(tree: &Path, path: &std::ffi::OsStr, release: Option<&Path>) -> (bool, String) {
    let mut c = Command::new(on_path("bash").unwrap());
    c.args(["-c", &step()])
        .current_dir(tree)
        .env_clear()
        .env("PATH", path);
    if let Some(r) = release {
        c.env("SPIRA_RELEASE", r);
    }
    let out = c.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn run(tree: &Path) -> (bool, String) {
    run_with(tree, &std::env::var_os("PATH").unwrap(), None)
}

fn tree_with(file: &str, text: &str) -> TempDir {
    let t = TempDir::new("workflow-syntax");
    shipped(&t);
    put(&t, file, text);
    t
}

const HEAD: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n";

#[test_id(t1jspyu)]
#[test]
fn the_shipped_workflows_pass_and_the_fence_counts_them() {
    let t = TempDir::new("workflow-syntax");
    shipped(&t);
    let (ok, out) = run(&t);
    assert!(ok, "{out}");
    assert!(
        out.contains("fence: workflow-syntax checked 6 workflow files"),
        "{out}"
    );
}

#[test_id(t2hu0y2)]
#[test]
fn a_job_level_env_reading_the_runner_context_is_refused_with_file_line_and_context() {
    let gate = std::fs::read_to_string(repo().join(".github/workflows/gate.yml")).unwrap();
    let line = gate
        .lines()
        .position(|l| l == "    runs-on: ubuntu-latest")
        .unwrap()
        + 1;
    let broken = gate.replacen("    runs-on: ubuntu-latest\n", JOB_ENV_RUNNER, 1);
    let t = tree_with("gate.yml", &broken);
    let (ok, out) = run(&t);
    assert!(!ok, "{out}");
    let want = format!(".github/workflows/gate.yml:{}:", line + 2);
    assert!(out.contains(&want) && out.contains("runner"), "{out}");
}

#[test_id(t7vvmqb)]
#[test]
fn a_secrets_context_in_a_job_level_if_is_refused_in_a_yml_and_in_a_yaml_file() {
    let text =
        format!("{HEAD}    if: ${{{{ secrets.X == 'a' }}}}\n    steps:\n      - run: echo\n");
    for name in ["extra.yml", "extra.yaml"] {
        let t = tree_with(name, &text);
        let (ok, out) = run(&t);
        assert!(!ok, "{name}: {out}");
        assert!(
            out.contains(&format!(".github/workflows/{name}:5:")) && out.contains("secrets"),
            "{name}: {out}"
        );
    }
}

#[test_id(tjpxmee)]
#[test]
fn an_unknown_context_and_an_expression_that_does_not_close_are_refused_with_their_line() {
    let steps = "    steps:\n      - run: echo\n        env:\n          A: ";
    let unknown = format!("{HEAD}{steps}${{{{ nonesuch.x }}}}\n");
    let t = tree_with("extra.yml", &unknown);
    let (ok, out) = run(&t);
    assert!(
        !ok && out.contains("extra.yml:8:") && out.contains("nonesuch"),
        "{out}"
    );

    let open = format!("{HEAD}{steps}${{{{ github.sha\n");
    let t = tree_with("extra.yml", &open);
    let (ok, out) = run(&t);
    assert!(!ok && out.contains("extra.yml:8:"), "{out}");
}

#[test_id(t2nekfd)]
#[test]
fn the_runner_context_in_a_steps_env_and_with_passes() {
    let text = format!(
        "{HEAD}    steps:\n      - run: echo\n        env:\n          T: ${{{{ runner.temp }}}}/x\n      - uses: actions/checkout@v4\n        with:\n          path: ${{{{ runner.temp }}}}\n"
    );
    let t = tree_with("extra.yml", &text);
    let (ok, out) = run(&t);
    assert!(ok, "{out}");
}

#[test_id(tj8aj9g)]
#[test]
fn an_unknown_job_key_is_refused_with_its_line() {
    let text = format!("{HEAD}    bogus-key: 1\n    steps:\n      - run: echo\n");
    let t = tree_with("extra.yml", &text);
    let (ok, out) = run(&t);
    assert!(
        !ok && out.contains("extra.yml:5:") && out.contains("bogus-key"),
        "{out}"
    );
}

#[test_id(twbknx0)]
#[test]
fn style_advice_and_shell_lint_of_run_bodies_are_not_red() {
    let text = "on: push\njobs:\n  a:\n    runs-on: no-such-label\n    steps:\n      - run: |\n          echo ${{ github.event.head_commit.message }}\n          cat $UNQUOTED | grep x\n";
    let t = tree_with("extra.yml", text);
    let (ok, out) = run(&t);
    assert!(ok, "{out}");
}

#[test_id(t30utav)]
#[test]
fn without_actionlint_the_fence_refuses_and_names_it_whatever_the_release_holds() {
    let t = TempDir::new("workflow-syntax");
    shipped(&t);
    let bin = TempDir::new("workflow-syntax-bin");
    std::os::unix::fs::symlink(on_path("bash").unwrap(), bin.join("bash")).unwrap();
    let path = std::ffi::OsString::from(bin.path());

    let release = TempDir::new("workflow-syntax-release");
    std::fs::create_dir_all(release.join("spira")).unwrap();
    for deps in [None, Some("git"), Some("actionlint")] {
        if let Some(name) = deps {
            let text = format!("[[dep]]\nname = \"{name}\"\n");
            std::fs::write(release.join("spira/deps.toml"), text).unwrap();
        }
        for r in [None, Some(release.path())] {
            let (ok, out) = run_with(&t, &path, r);
            assert!(
                !ok && out.contains("actionlint") && !out.contains("fence: workflow-syntax"),
                "{deps:?} {r:?}: {out}"
            );
        }
    }
}

#[test_id(tbmqnrt)]
#[test]
fn the_step_run_under_the_path_the_gate_composes_finds_the_pinned_actionlint_and_names_file_and_line(
) {
    let home = TempDir::new("workflow-syntax-home");
    let env_bin = PathBuf::from(spira_config::spira_env_bin(home.path().to_str().unwrap()));
    std::fs::create_dir_all(&env_bin).unwrap();
    std::os::unix::fs::symlink(on_path("actionlint").unwrap(), env_bin.join("actionlint")).unwrap();
    let release = TempDir::new("workflow-syntax-release");
    let path =
        spira_config::release_env::launcher_path(release.path().to_str(), home.path().to_str(), "")
            .unwrap();
    assert!(
        !path
            .split(':')
            .any(|d| Path::new(d).join("actionlint").exists() && Path::new(d) != env_bin),
        "the system dirs must not supply actionlint: {path}"
    );
    let t = tree_with(
        "broken.yml",
        &format!("{HEAD}    steps:\n      - run: echo\n    bogus: 1\n"),
    );
    let (ok, out) = run_with(&t, std::ffi::OsStr::new(&path), None);
    assert!(!ok, "{out}");
    assert!(out.contains("broken.yml:"), "{out}");
}
