//! The processes the runtime launches, each under a deadline: git on the wiki checkout (not store
//! state, so spira-lc has no verb over it), `overrides.sh apply` on the
//! overrides tick, and the bead-stage exporter on a reconciler-flow pass. Effects run on the offload
//! pool, never on the event loop.

use ports::Keep;
use spira_config::bounded::Counted as _;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GIT_DEADLINE: Duration = Duration::from_secs(4);

/// Runs git in `dir`; the exit code and stdout, or an error when git could not start or outlived
/// `GIT_DEADLINE`. Stdout is drained while git runs so a large listing cannot fill the pipe and
/// stall it into the deadline.
pub fn git(dir: &Path, args: &[&str]) -> Result<(Option<i32>, Vec<u8>), String> {
    let cmd = reading(Path::new("git"), dir, args);
    bounded(cmd, GIT_DEADLINE).map(|(code, out, _)| (code, out))
}

/// Runs git in `dir` and returns stdout on exit 0; otherwise the cause in git's own words: the
/// exit code with its stderr, death by signal with its stderr, or the spawn or timeout error.
pub fn git_ok(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_ok_with(Path::new("git"), dir, args)
}

/// [`git_ok`] through the git program `program`.
pub fn git_ok_with(program: &Path, dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    ok_or_cause(reading(program, dir, args), GIT_DEADLINE)
}

/// For reads only. No optional lock: the deadline's SIGKILL would leave `index.lock` behind.
fn reading(program: &Path, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(dir)
        .args(args);
    cmd
}

fn ok_or_cause(cmd: Command, deadline: Duration) -> Result<Vec<u8>, String> {
    match bounded(cmd, deadline)? {
        (Some(0), out, _) => Ok(out),
        (Some(code), _, err) => Err(format!(
            "exit {code}: {}",
            String::from_utf8_lossy(&err).trim()
        )),
        (None, _, err) => Err(format!(
            "killed by signal: {}",
            String::from_utf8_lossy(&err).trim()
        )),
    }
}

/// `gh auth token` under `config_dir` (when set); the exit code and stdout.
pub fn gh_auth_token(
    gh: &str,
    config_dir: &str,
    deadline: Duration,
) -> Result<(Option<i32>, Vec<u8>), String> {
    let mut cmd = Command::new(gh);
    cmd.args(["auth", "token"]);
    if !config_dir.is_empty() {
        cmd.env("GH_CONFIG_DIR", config_dir);
    }
    bounded(cmd, deadline).map(|(code, out, _)| (code, out))
}

/// What the last successful `overrides.sh apply` pass read.
pub type Held = std::sync::Mutex<Option<String>>;

/// One `overrides.sh apply` pass under `timeout`; a failed override fails the pass, and its
/// stdout and stderr together say which. With none declared in `dir` nothing runs, and no child
/// starts while nothing the pass reads has changed since the last success.
pub fn overrides_apply(dir: &Path, held: &Held) -> Result<String, String> {
    apply_with(Path::new("overrides.sh"), dir, held)
}

fn apply_with(program: &Path, dir: &Path, held: &Held) -> Result<String, String> {
    if !spira_config::overrides::declared(dir)? {
        return Ok(String::new());
    }
    // Read before the child: what changes while it runs must differ at the next look.
    let inputs = inputs_key(dir);
    let key = inputs.clone().zip(layers_key()).map(|(i, l)| i + &l);
    if key.is_some() && *held.lock().unwrap_or_else(|e| e.into_inner()) == key {
        return Ok(String::new());
    }
    let read = layers_text();
    // FORK-EDGE: overrides.sh is 223 lines of shell (over the ~100-line port bound).
    let ran = spira_config::bounded::bounded(program)
        .arg("apply")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("overrides.sh: {e}"));
    let out = match ran {
        Ok(out) => out,
        Err(e) => {
            *held.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(e);
        }
    };
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // apply() may touch a layer, so the new stamps are held; new content, whoever wrote it, is
    // not, and gets one more pass.
    *held.lock().unwrap_or_else(|e| e.into_inner()) = inputs
        .zip(layers_key())
        .filter(|_| out.status.success() && layers_text() == read)
        .map(|(i, l)| i + &l);
    if out.status.success() {
        Ok(said.trim().to_string())
    } else {
        Err(apply_failure(out.status.code(), said.trim()))
    }
}

/// Never empty: a killed or unstartable call prints nothing, so the exit code carries the cause.
fn apply_failure(code: Option<i32>, said: &str) -> String {
    let what = match code {
        Some(124) => format!(
            "overrides.sh apply killed at its {}s deadline",
            spira_config::bounded::CALL_TIMEOUT_SECS
        ),
        Some(126) => "overrides.sh apply could not start (exit 126: not executable)".to_string(),
        Some(127) => "overrides.sh apply could not start (exit 127: not found)".to_string(),
        code => format!("overrides.sh apply exited {}", code.unwrap_or(-1)),
    };
    if said.is_empty() {
        what
    } else {
        format!("{what}: {said}")
    }
}

fn stamp(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    let ns = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{ns}:{}", m.len()))
}

/// The config layers: what wakes the row and what keys its pass.
pub(crate) fn layers() -> Option<Vec<String>> {
    let spec = spira_config::process::spec().ok()?;
    Some(
        spec.split(':')
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
    )
}

/// Each config layer's stamp. `None` when one cannot be read, so the pass runs.
fn layers_key() -> Option<String> {
    use std::fmt::Write;
    let mut key = String::new();
    for layer in layers()? {
        write!(key, "{layer}={};", stamp(Path::new(&layer))?).ok()?;
    }
    Some(key)
}

fn layers_text() -> Option<Vec<Vec<u8>>> {
    layers()?.iter().map(|l| std::fs::read(l).ok()).collect()
}

/// What else an apply pass depends on: each declared spec, the landing ref's sha and the resolved
/// release. `None` when any part cannot be read, so the pass runs.
fn inputs_key(dir: &Path) -> Option<String> {
    use std::fmt::Write;
    let mut specs: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && n.ends_with(".override"))
        })
        .collect();
    specs.sort();
    let mut key = String::new();
    for spec in &specs {
        write!(key, "{}={};", spec.display(), stamp(spec)?).ok()?;
    }
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    let repo = reg.root(reg.home_repo())?;
    let landref = if spira_config::git_refs::sha_of(Path::new(&repo), "local/main").is_some() {
        "local/main".to_string()
    } else {
        spira_config::repos::landref(&reg, &repo)?
    };
    write!(
        key,
        "{landref}={};",
        spira_config::git_refs::sha_of(Path::new(&repo), &landref)?
    )
    .ok()?;
    let release = spira_config::process::fresh(&["SPIRA_RELEASE".to_string()])
        .ok()?
        .remove("SPIRA_RELEASE")
        .filter(|r| !r.is_empty())?;
    write!(key, "{};", std::fs::canonicalize(release).ok()?.display()).ok()?;
    Some(key)
}

/// One `<exporter> <mode>` run under `timeout` (`lifecycle` brings the `bead-stage` family up to the
/// lifecycle log); a failed run names its exit code and what it said on stderr.
pub fn exporter_run(bin: &str, mode: &str) -> Result<(), String> {
    // FORK-EDGE: sibling binary tsd-lifecycle-export (the bead-stage exporter).
    let out = spira_config::bounded::bounded(bin)
        .arg(mode)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{bin} {mode}: exit {}: {}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Exit code (none when killed by a signal), stdout, stderr.
type Ran = (Option<i32>, Vec<u8>, Vec<u8>);

trait Running {
    /// Outer `None` while running; inner the exit code, `None` for a signal.
    fn try_wait(&mut self) -> std::io::Result<Option<Option<i32>>>;
    fn kill_and_reap(&mut self);
}

impl Running for std::process::Child {
    fn try_wait(&mut self) -> std::io::Result<Option<Option<i32>>> {
        std::process::Child::try_wait(self).map(|s| s.map(|s| s.code()))
    }
    fn kill_and_reap(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}

fn bounded(mut cmd: Command, deadline: Duration) -> Result<Ran, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .counted()
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let out = child.stdout.take().ok_or("no stdout pipe")?;
    let err = child.stderr.take().ok_or("no stderr pipe")?;
    collect(child, out, err, deadline)
}

fn collect<C: Running>(
    mut child: C,
    out: impl Read + Send + 'static,
    err: impl Read + Send + 'static,
    deadline: Duration,
) -> Result<Ran, String> {
    let drains = ports::drain("spira-runtime-stdout", out, Keep::All)
        .and_then(|o| Ok((o, ports::drain("spira-runtime-stderr", err, Keep::All)?)));
    let (out, err) = match drains {
        Ok(d) => d,
        Err(e) => {
            child.kill_and_reap();
            return Err(format!("output reader: {e}"));
        }
    };
    let started = Instant::now();
    let code = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(code) => break code,
            None if started.elapsed() >= deadline => {
                child.kill_and_reap();
                return Err(format!(
                    "timed out after {} ms (deadline {deadline:?})",
                    started.elapsed().as_millis()
                ));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    Ok((code, out.join(), err.join()))
}

#[cfg(test)]
mod exporter_tests {
    use super::exporter_run;

    fn exporter(dir: &std::path::Path, body: &str) -> String {
        let p = dir.join("fake-export");
        testkit::write_exe(&p, &format!("#!/bin/sh\n{body}\n"));
        p.display().to_string()
    }

    #[test_id(tqq2s2q)]
    #[test]
    fn the_exporter_is_run_in_the_mode_asked_and_its_refusal_is_carried() {
        let d = testkit::TempDir::new("exporter-run");
        let bin = exporter(
            d.path(),
            "[ \"$1\" = check ] && { echo 'trails the log' >&2; exit 1; }; exit 0",
        );
        assert!(exporter_run(&bin, "lifecycle").is_ok());
        let e = exporter_run(&bin, "check").unwrap_err();
        assert!(
            e.contains("check: exit 1") && e.contains("trails the log"),
            "{e}"
        );
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::{bounded, collect};
    use std::io::Write;
    use std::process::Command;
    use std::time::Duration;

    fn script(dir: &std::path::Path, body: &str) -> Command {
        let p = dir.join("fake");
        testkit::write_exe(&p, &format!("#!/bin/sh\n{body}\n"));
        Command::new(p)
    }

    #[test_id(teq48wa)]
    #[test]
    fn a_process_past_its_deadline_is_reported_with_the_elapsed_milliseconds() {
        let d = testkit::TempDir::new("bounded-timeout");
        let e = bounded(script(d.path(), "sleep 1"), Duration::from_millis(50)).unwrap_err();
        assert!(
            e.starts_with("timed out after ") && e.contains(" ms (deadline 50ms)"),
            "{e}"
        );
        assert!(
            e.trim_start_matches("timed out after ")
                .chars()
                .next()
                .unwrap()
                .is_ascii_digit(),
            "{e}"
        );
    }

    #[test_id(tv7i2y3)]
    #[test]
    fn a_program_that_cannot_start_is_reported_as_a_spawn_error() {
        let d = testkit::TempDir::new("bounded-spawn");
        let e = bounded(
            Command::new(d.path().join("spira-no-such-program")),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(e.starts_with("spawn:"), "{e}");
    }

    struct Writer(Option<std::thread::JoinHandle<()>>);

    impl super::Running for Writer {
        fn try_wait(&mut self) -> std::io::Result<Option<Option<i32>>> {
            self.0
                .take()
                .expect("polled after exit")
                .join()
                .expect("writer thread");
            Ok(Some(Some(3)))
        }
        fn kill_and_reap(&mut self) {}
    }

    #[test_id(ttos16a)]
    #[test]
    fn a_chatty_stderr_is_drained_while_the_child_runs_and_is_returned() {
        let (r, mut w) = std::io::pipe().unwrap();
        let writer = std::thread::spawn(move || w.write_all(&[b'x'; 204800]).unwrap());
        let (code, _, err) = collect(
            Writer(Some(writer)),
            std::io::empty(),
            r,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(code, Some(3));
        assert_eq!(err.len(), 204800);
    }

    #[test_id(tvh3zn3)]
    #[test]
    fn git_ok_carries_gits_stderr_in_its_exit_message() {
        let d = testkit::TempDir::new("git-ok-exit");
        testkit::git(d.path(), &["init", "-q"]);
        let e = super::super::git_ok(d.path(), &["log", "no-such-ref"]).unwrap_err();
        assert!(
            e.starts_with("exit 128: ") && e.contains("unknown revision"),
            "{e}"
        );
    }

    #[test_id(t4qkwt8)]
    #[test]
    fn a_process_killed_by_a_signal_is_named_with_its_stderr_by_git_ok_s_cause_by_a_signal() {
        let d = testkit::TempDir::new("git-ok-signal");
        let e = super::super::ok_or_cause(
            script(d.path(), "echo cut short >&2; kill -9 $$"),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(e, "killed by signal: cut short");
    }
}

#[cfg(test)]
pub(crate) mod overrides_tests {
    use super::overrides_apply as apply;

    fn overrides_apply(dir: &std::path::Path) -> Result<String, String> {
        apply(dir, &Default::default())
    }

    #[test_id(tkr604h)]
    #[test]
    fn a_silent_failed_apply_names_its_exit_code() {
        let d = testkit::TempDir::new("overrides-silent");
        std::fs::write(d.join("a.override"), "").unwrap();
        let bin = d.join("overrides-stub");
        testkit::write_exe(&bin, "#!/bin/sh\nexit 3\n");
        let e = super::super::apply_with(&bin, d.path(), &Default::default()).unwrap_err();
        assert!(e.starts_with("overrides.sh apply exited 3"), "{e:?}");
    }

    /// A home repository, config and release a pass can be held against, with one override declared
    /// and an `overrides.sh` stub that logs each start.
    pub(crate) struct Holdable {
        tree: testkit::TempDir,
        _env: testkit::EnvGuard,
    }

    impl Holdable {
        pub(crate) fn new(also: &str) -> Self {
            let tree = testkit::TempDir::new("overrides-held");
            let repo = tree.join("repo");
            std::fs::create_dir_all(tree.join("release")).unwrap();
            std::fs::create_dir_all(tree.join("declared")).unwrap();
            std::fs::create_dir_all(repo.join(".git/refs/heads/local")).unwrap();
            std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/local/main\n").unwrap();
            let sha = format!("{}\n", "a".repeat(40));
            std::fs::write(repo.join(".git/refs/heads/local/main"), sha).unwrap();
            let map = tree.join("repos.map");
            std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
            let toml = spira_config::process::fixture_toml(
                tree.path(),
                &[
                    ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                    ("SPIRA_HOME_REPO", "planted"),
                    ("SPIRA_RELEASE", tree.join("release").to_str().unwrap()),
                ],
            );
            let env = testkit::env(&[
                ("SPIRA_REPO_MAP", map.to_str()),
                ("SPIRA_TOML", toml.to_str()),
                ("SPIRA_REPO", Some("")),
                ("SPIRA_HOME_REPO", Some("planted")),
            ]);
            std::fs::write(tree.join("declared/a.override"), "BEAD=a").unwrap();
            let starts = tree.join("starts");
            testkit::write_exe(
                tree.join("overrides-stub"),
                &format!(
                    "#!/bin/sh\necho x >> {}\n{also}\necho applied\n",
                    starts.display()
                ),
            );
            Self { tree, _env: env }
        }

        pub(crate) fn pass(&self, held: &crate::wiki_git::Held) -> String {
            crate::wiki_git::apply_with(
                &self.tree.join("overrides-stub"),
                &self.tree.join("declared"),
                held,
            )
            .unwrap()
        }

        fn starts(&self) -> usize {
            std::fs::read_to_string(self.tree.join("starts")).map_or(0, |s| s.lines().count())
        }
    }

    #[test_id(t8w9pk3)]
    #[test]
    fn a_held_pass_answers_with_what_overrides_sh_said_alone() {
        let fx = Holdable::new("");
        let held = Default::default();
        assert_eq!(fx.pass(&held), "applied");
        assert!(held.lock().unwrap().is_some(), "the pass was held");
    }

    #[test_id(t36zcrz)]
    #[test]
    fn a_held_pass_is_not_run_again_however_old_until_a_declared_file_changes() {
        let fx = Holdable::new("");
        let held = Default::default();
        fx.pass(&held);
        assert_eq!(fx.starts(), 1);
        assert_eq!(fx.pass(&held), "");
        assert_eq!(fx.starts(), 1);
        std::fs::write(fx.tree.join("declared/a.override"), "BEAD=changed").unwrap();
        fx.pass(&held);
        assert_eq!(fx.starts(), 2);
    }

    #[test_id(tuzkrxv)]
    #[test]
    fn a_declared_file_changed_while_a_pass_ran_is_applied_by_the_next_one() {
        let fx = Holdable::new(
            "f=\"$(dirname \"$0\")/declared/a.override\"\n\
             grep -q edited \"$f\" || echo edited >> \"$f\"",
        );
        let held = Default::default();
        fx.pass(&held);
        fx.pass(&held);
        assert_eq!(
            fx.starts(),
            2,
            "the edit was not in what the first pass read"
        );
        fx.pass(&held);
        assert_eq!(fx.starts(), 2);
    }

    #[test_id(twrd962)]
    #[test]
    fn a_pass_that_only_touches_a_config_layer_is_not_run_again() {
        let fx = Holdable::new("touch -d 2001-01-01 \"$SPIRA_TOML\"");
        let held = Default::default();
        fx.pass(&held);
        fx.pass(&held);
        assert_eq!(fx.starts(), 1);
    }

    #[test_id(tgakzbc)]
    #[test]
    fn a_config_layer_whose_content_changed_while_a_pass_ran_gets_one_more_pass() {
        let fx = Holdable::new(
            "grep -q '# edited' \"$SPIRA_TOML\" || echo '# edited' >> \"$SPIRA_TOML\"",
        );
        let held = Default::default();
        fx.pass(&held);
        fx.pass(&held);
        assert_eq!(fx.starts(), 2);
        fx.pass(&held);
        assert_eq!(fx.starts(), 2);
    }

    #[test_id(ttjuehz)]
    #[test]
    fn a_pass_whose_key_cannot_be_read_is_run_every_time() {
        let fx = Holdable::new("");
        std::fs::remove_dir(fx.tree.join("release")).unwrap();
        let held = Default::default();
        fx.pass(&held);
        fx.pass(&held);
        assert_eq!(fx.starts(), 2);
    }

    #[test_id(tqg0eom)]
    #[test]
    fn a_killed_or_unstartable_apply_names_the_cause_and_keeps_what_it_said() {
        use super::super::apply_failure;
        let deadline = format!(
            "overrides.sh apply killed at its {}s deadline",
            spira_config::bounded::CALL_TIMEOUT_SECS
        );
        assert_eq!(apply_failure(Some(124), ""), deadline);
        assert_eq!(
            apply_failure(Some(126), ""),
            "overrides.sh apply could not start (exit 126: not executable)"
        );
        assert_eq!(
            apply_failure(Some(127), "sh: jq: not found"),
            "overrides.sh apply could not start (exit 127: not found): sh: jq: not found"
        );
        assert_eq!(
            apply_failure(Some(1), "override x failed"),
            "overrides.sh apply exited 1: override x failed"
        );
    }

    #[test_id(tuwwq3n)]
    #[test]
    fn an_unreadable_overrides_directory_fails_the_pass_and_a_missing_one_declares_none() {
        let d = testkit::TempDir::new("overrides-apply");
        std::fs::write(d.join("plain"), "").unwrap();
        let e = overrides_apply(&d.join("plain")).unwrap_err();
        assert!(e.contains("overrides: cannot read"), "{e}");
        assert_eq!(overrides_apply(&d.join("absent")), Ok(String::new()));
    }
}
