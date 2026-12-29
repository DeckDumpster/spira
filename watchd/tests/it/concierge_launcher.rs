//! The built `concierge` is the subject, under the environment `concierge.sh` gives it, with a
//! stub `spira-config` and `rule` (the config and statute-book seam): the real brief
//! composition, resume, holder detection and session recording run with no config layers, no
//! tmux server and no systemd. The SessionStart hook runs under `bash`.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `rune model <rune>` and `rune get <rune> <VAR> <default>`.
const CONFIG_STUB: &str = r#"#!/bin/sh
case "$2" in
model) m=${STUB_PERSONA_MODEL-claude-stub}; [ -n "$m" ] && printf '%s' "$m" || exit 1 ;;
get) eval "v=\${STUB_$4}"; printf '%s' "${v:-$5}" ;;
esac
"#;
const RULE_STUB: &str = "#!/bin/sh\nprintf '%s' \"$STUB_STATUTES\"\n";
const RULE_NAMING_ITSELF: &str = "#!/bin/sh\n[ -z \"$STUB_STATUTES\" ] || printf '%s\\n    %s\\n' \"$STUB_STATUTES\" \"$SPIRA_REPO/rule.sh show\"\n";
const STATUTES: &str = "## law-rm-alpha\n\nAlpha fixture statute body.\n";

fn repo() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().to_path_buf()
}

/// Where the system's programs are; macOS itself has no `timeout`.
fn tools() -> String {
    match cfg!(target_os = "macos") {
        true => std::env::var("PATH").unwrap(),
        false => [system_paths::USR, ""]
            .map(|r| format!("{r}/bin"))
            .join(":"),
    }
}

struct Fx {
    tmp: testkit::TempDir,
}

struct Out {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Fx {
    fn new() -> Fx {
        let fx = Fx {
            tmp: testkit::TempDir::new("concierge-launcher"),
        };
        let d = fx.path();
        for sub in ["home/runes", "bin", "run", "projects/proj", "brain"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::copy(
            repo().join("spira/runes/concierge.md"),
            d.join("home/runes/concierge.md"),
        )
        .unwrap();
        testkit::write_exe(d.join("bin/spira-config"), CONFIG_STUB);
        testkit::write_exe(d.join("bin/rule"), RULE_STUB);
        testkit::write_exe(d.join("bin/tmux"), "#!/bin/sh\nexit 1\n");
        testkit::write_exe(d.join("bin/release"), "#!/bin/sh\nexit 0\n");
        testkit::write_exe(d.join("bin/systemctl"), "#!/bin/sh\necho inactive\n");
        testkit::write_exe(d.join("bin/claude"), "#!/bin/sh\necho STUB_CLAUDE_RAN\n");
        let log = d.join("mail.log").display().to_string();
        let fail = d.join("mail.fail").display().to_string();
        testkit::write_exe(
            d.join("bin/mail"),
            &format!(
                "#!/bin/sh\nprintf 'CALL %s\\n' \"$*\" >> '{log}'\ncat >> '{log}'\n[ -f '{fail}' ] && {{ cat '{fail}' >&2; exit 1; }}\nexit 0\n"
            ),
        );
        fx
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    /// Each fixture's own: a client of that name anywhere on the machine is a stray.
    fn session(&self) -> String {
        let dir = self.path().file_name().unwrap();
        format!("fixture-{}", dir.to_str().unwrap())
    }

    fn concierge(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        self.verb(None, &self.path().join("home"), args, env)
    }

    fn run_script(&self, script: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut cmd = Command::new("bash");
        cmd.arg(script).args(args);
        self.run(cmd, env)
    }

    /// `concierge.sh <args>` where the script stands in `root`.
    fn verb(&self, umask: Option<&str>, root: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
        let program = testkit::bin_exe("concierge");
        let mut cmd = match umask {
            None => Command::new(program),
            Some(umask) => {
                let mut c = Command::new("sh");
                c.args(["-c", "umask \"$0\" && exec \"$@\"", umask])
                    .arg(program);
                c
            }
        };
        cmd.arg("--root").arg(root);
        cmd.arg("--home").arg(self.path().join("home"));
        cmd.arg("--repo").arg(self.brain()).args(args);
        self.run(cmd, env)
    }

    fn concierge_under_umask(&self, umask: &str, args: &[&str], env: &[(&str, &str)]) -> Out {
        self.verb(Some(umask), &self.path().join("home"), args, env)
    }

    fn run(&self, mut cmd: Command, env: &[(&str, &str)]) -> Out {
        let d = self.path();
        cmd.env_clear();
        cmd.env("PATH", format!("{}:{}", d.join("bin").display(), tools()))
            .env("SPIRA_HOME", d.join("home"))
            .env("SPIRA_REPO", d.join("brain"))
            .env("SPIRA_RUN", d.join("run"))
            .env("SPIRA_COCKPIT", "cockpit")
            .env("SPIRA_DB", "db")
            .env("SPIRA_RELEASE", d.join("home"))
            .env("SPIRA_TOKEN_PROJECTS", d.join("projects"))
            .env("CONCIERGE_SOCKET", "fixture-socket")
            .env("CONCIERGE_SESSION", self.session())
            .env("STUB_STATUTES", STATUTES);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let o = cmd.stdin(Stdio::null()).output().unwrap();
        Out {
            code: o.status.code(),
            out: String::from_utf8_lossy(&o.stdout).into(),
            err: String::from_utf8_lossy(&o.stderr).into(),
        }
    }

    fn brain(&self) -> String {
        self.path().join("brain").display().to_string()
    }
}

// covers: UC-operator-channel-41
#[test_id(tprrvfn)]
#[test]
fn brief_composes_the_shipped_persona_with_every_placeholder_filled() {
    let fx = Fx::new();
    let o = fx.concierge(&["brief"], &[]);
    assert_eq!(o.code, Some(0), "{}", o.err);
    let brief = std::fs::read_to_string(o.out.trim()).unwrap();
    assert!(!brief.contains("{{"), "a placeholder survived rendering");
    for needle in [
        "mail send operator",
        "bead.sh file",
        "# Memories in force",
        "## law-rm-alpha",
        "Alpha fixture statute body",
    ] {
        assert!(brief.contains(needle), "brief lacks {needle:?}");
    }
    assert!(
        !brief.contains(".claude/bead.sh"),
        "a no-wiki brief named a wiki-relative tool"
    );
    assert!(
        !brief.contains("brain wiki"),
        "a no-wiki brief carries the wiki clause"
    );

    let wiki = fx.concierge(&["brief"], &[("SPIRA_WIKI", &fx.brain())]);
    let with_wiki = std::fs::read_to_string(wiki.out.trim()).unwrap();
    assert!(
        with_wiki.contains("brain wiki"),
        "a wiki install lost its wiki clause"
    );
}

// covers: UC-operator-channel-41
#[test_id(t7x1rcp)]
#[test]
fn brief_refuses_a_missing_persona_a_typo_core_and_a_stray_placeholder() {
    let fx = Fx::new();
    let missing = fx.concierge(&["brief"], &[("CONCIERGE_RUNE", "no-such-persona")]);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.err.contains("no-such-persona.md"),
        "{}",
        missing.err
    );

    let typo = fx.concierge(
        &["brief"],
        &[
            ("STUB_RUNE_STATUTE_CORE", "law-slug-that-does-not-exist"),
            ("STUB_STATUTES", "# Statute index\n- law-rm-alpha\n"),
        ],
    );
    assert_eq!(typo.code, Some(1));
    assert!(
        typo.err.contains("no statute rendered in full"),
        "{}",
        typo.err
    );

    let md = fx.path().join("home/runes/stray.md");
    std::fs::write(&md, "Run {{NO_SUCH_PLACEHOLDER}} now.\n").unwrap();
    let stray = fx.concierge(&["brief"], &[("CONCIERGE_RUNE", "stray")]);
    assert_eq!(stray.code, Some(1));
    assert!(
        stray.err.contains("{{NO_SUCH_PLACEHOLDER}}"),
        "{}",
        stray.err
    );

    let args = fx.concierge(&["brief", "--resume"], &[]);
    assert_eq!(args.code, Some(2));
    assert!(
        args.err.contains("append-system-prompt-file"),
        "{}",
        args.err
    );
}

// covers: UC-operator-channel-41
#[test_id(tnh6pjq)]
#[test]
fn brief_with_no_statutes_tells_an_unreachable_book_from_an_empty_one() {
    let fx = Fx::new();
    let lc = fx.path().join("bin/spira-lc");
    testkit::write_exe(&lc, "#!/bin/sh\n[ \"$*\" = 'content memories --json' ] || exit 9\necho 'store not running' >&2\nexit 2\n");
    let down = fx.concierge(&["brief"], &[("STUB_STATUTES", "")]);
    assert_eq!(down.code, Some(1));
    assert!(
        down.err
            .contains("cannot reach the statute book: store not running"),
        "{}",
        down.err
    );
    assert!(!down.err.contains("rendered empty"), "{}", down.err);

    std::fs::remove_file(&lc).unwrap();
    testkit::write_exe(
        &lc,
        "#!/bin/sh\n[ \"$*\" = 'content memories --json' ] || exit 9\necho '{}'\n",
    );
    let empty = fx.concierge(&["brief"], &[("STUB_STATUTES", "")]);
    assert_eq!(empty.code, Some(1));
    assert!(
        empty.err.contains("the statute book rendered empty"),
        "{}",
        empty.err
    );
    assert!(!empty.err.contains("cannot reach"), "{}", empty.err);
}

/// The shape a unit runs: `ExecStart` goes through `releases/current`, while conf.sh resolves
/// `SPIRA_HOME` to the release directory behind it.
struct Released {
    fx: Fx,
    current: PathBuf,
    home: PathBuf,
}

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

impl Released {
    fn new() -> Released {
        let fx = Fx::new();
        let releases = fx.path().join("releases");
        let release = releases.join(SHA);
        let home = release.join("spira");
        std::fs::create_dir_all(home.join("runes")).unwrap();
        std::fs::copy(
            repo().join("spira/runes/concierge.md"),
            home.join("runes/concierge.md"),
        )
        .unwrap();
        testkit::write_exe(fx.path().join("bin/rule"), RULE_NAMING_ITSELF);
        let current = releases.join("current");
        std::os::unix::fs::symlink(SHA, &current).unwrap();
        Released { fx, current, home }
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> Out {
        let mut env = vec![
            ("SPIRA_RELEASE", self.current.to_str().unwrap()),
            ("SPIRA_HOME", self.home.to_str().unwrap()),
        ];
        env.extend_from_slice(extra);
        self.fx.verb(None, &self.current, args, &env)
    }
}

// covers: UC-operator-channel-41
#[test_id(tqb86kz)]
#[test]
fn brief_names_every_tool_through_the_release_link_never_the_release_behind_it() {
    let r = Released::new();
    let o = r.run(&["brief"], &[]);
    assert_eq!(o.code, Some(0), "{}", o.err);
    let brief = std::fs::read_to_string(o.out.trim()).unwrap();
    let current = r.current.display();
    for needle in [
        format!("{current}/rule.sh enact"),
        format!("{current}/spira/../bin/reply"),
        format!("{current}/rule.sh show"),
    ] {
        assert!(brief.contains(&needle), "brief lacks {needle:?}");
    }
    let pinned: Vec<&str> = brief.lines().filter(|l| l.contains(SHA)).collect();
    assert!(pinned.is_empty(), "the brief pins the release: {pinned:?}");
}

// covers: UC-operator-channel-41
#[test_id(tohkrc9)]
#[test]
fn brief_refusals_point_at_the_rule_tool_through_the_release_link() {
    let r = Released::new();
    testkit::write_exe(r.fx.path().join("bin/spira-lc"), "#!/bin/sh\necho '{}'\n");
    let empty: &[(&str, &str)] = &[("STUB_STATUTES", "")];
    let typo: &[(&str, &str)] = &[
        ("STUB_RUNE_STATUTE_CORE", "law-no-such-slug"),
        ("STUB_STATUTES", "- law-rm-alpha"),
    ];
    for (env, refusal) in [
        (empty, "rendered empty"),
        (typo, "no statute rendered in full"),
    ] {
        let o = r.run(&["brief"], env);
        assert_eq!(o.code, Some(1), "{}", o.err);
        assert!(o.err.contains(refusal), "{}", o.err);
        assert!(
            o.err
                .contains(&format!("{}/rule.sh list", r.current.display())),
            "{}",
            o.err
        );
        assert!(!o.err.contains(SHA), "{}", o.err);
    }
}

// covers: UC-operator-channel-49
#[test_id(t49o584)]
#[test]
fn session_hooks_are_registered_through_the_release_link() {
    let r = Released::new();
    let o = r.run(&["_settings"], &[]);
    assert_eq!(o.code, Some(0), "{}", o.err);
    let hooks = format!("{}/spira/hooks", r.current.display());
    for hook in ["concierge-raw-pr-fence.sh", "statute-check-hook.sh"] {
        assert!(
            o.out.contains(&format!("\"command\":\"{hooks}/{hook}\"")),
            "{hook}: {}",
            o.out
        );
    }
    let settings: serde_json::Value = serde_json::from_str(&o.out).unwrap();
    assert_eq!(
        settings["hooks"]
            .to_string()
            .matches("\"command\":")
            .count(),
        4,
        "{}",
        o.out
    );
}

// covers: UC-operator-channel-41
#[test_id(tgyoe0w)]
#[test]
fn brief_refuses_without_a_release_and_names_the_key() {
    let fx = Fx::new();
    let o = fx.concierge(&["brief"], &[("SPIRA_RELEASE", "")]);
    assert_eq!(o.code, Some(1), "{}", o.out);
    assert!(o.err.contains("SPIRA_RELEASE is not set"), "{}", o.err);
}

// covers: UC-operator-channel-40
#[test_id(twv8rha)]
#[test]
fn resume_id_is_used_only_when_the_recorded_cwd_is_the_brain_dir() {
    let fx = Fx::new();
    let record = fx.path().join("run/concierge-session");
    let none = fx.concierge(&["_resume-id"], &[]);
    assert_eq!(
        (none.out.as_str(), none.err.contains("no session file")),
        ("", true)
    );

    std::fs::write(&record, format!("sess-1\n{}\n", fx.brain())).unwrap();
    assert_eq!(fx.concierge(&["_resume-id"], &[]).out, "sess-1");

    std::fs::write(&record, "sess-1\n/somewhere/else\n").unwrap();
    let moved = fx.concierge(&["_resume-id"], &[]);
    assert_eq!(moved.out, "");
    assert!(moved.err.contains("starting empty"), "{}", moved.err);
}

/// A process whose argv0 is `argv0` and which holds `transcript` open on fd 0; returns once
/// the exec has happened (its cmdline names `argv0`).
struct Holder(std::process::Child);

impl Holder {
    fn id(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The transcript is open before the process reads as the fake name; sleep is never exec'd under it (a multicall coreutils dispatches on argv[0]).
fn holder(argv0: &str, transcript: &Path, detached: bool) -> Holder {
    let mut cmd = Command::new("bash");
    cmd.args([
        "-c",
        "exec 3< \"$2\"; exec -a \"$1\" sh -c 'sleep 60; :'",
        "bash",
        argv0,
    ])
    .arg(transcript)
    .stdout(Stdio::null());
    if detached {
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() >= 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    let child = Holder(cmd.spawn().unwrap());
    use spira_config::proc_table;
    let transcript = transcript.canonicalize().unwrap();
    let named = |c: Vec<u8>| c.starts_with(argv0.as_bytes());
    let holds = |f: Vec<PathBuf>| f.contains(&transcript);
    while !proc_table::cmdline(child.id()).is_ok_and(named)
        || !proc_table::open_files(child.id()).is_ok_and(holds)
    {
        std::thread::yield_now();
    }
    child
}

// covers: UC-operator-channel-40
#[test_id(tt8llsj)]
#[test]
fn a_session_is_held_by_the_claude_process_that_has_its_transcript_open() {
    let fx = Fx::new();
    let transcript = fx.path().join("projects/proj/live-sid.jsonl");
    std::fs::write(&transcript, "").unwrap();
    assert_eq!(
        fx.concierge(&["_live-pid", "live-sid"], &[]).out,
        "",
        "no holder yet"
    );

    let claude = holder("claude", &transcript, false);
    assert_eq!(
        fx.concierge(&["_live-pid", "live-sid"], &[]).out,
        claude.id().to_string()
    );

    let unrelated = fx.path().join("projects/proj/unrelated.jsonl");
    std::fs::write(&unrelated, "").unwrap();
    let _mention = holder("claude", &unrelated, false);
    assert_eq!(
        fx.concierge(&["_live-pid", "mentioned-sid"], &[]).out,
        "",
        "a claude process that never opened the session counted"
    );
    let other = fx.path().join("projects/proj/other-sid.jsonl");
    std::fs::write(&other, "").unwrap();
    let _tail = holder("tail", &other, false);
    assert_eq!(
        fx.concierge(&["_live-pid", "other-sid"], &[]).out,
        "",
        "a non-claude holder counted"
    );
}

// covers: UC-operator-channel-40
#[test_id(tadb4cv)]
#[test]
fn start_exits_3_headless_when_a_live_holder_has_no_tmux_session_or_tty() {
    let fx = Fx::new();
    let transcript = fx.path().join("projects/proj/headless-sid.jsonl");
    std::fs::write(&transcript, "").unwrap();
    std::fs::write(
        fx.path().join("run/concierge-session"),
        format!("headless-sid\n{}\n", fx.brain()),
    )
    .unwrap();
    let claude = holder("claude", &transcript, true);

    let o = fx.concierge(&["start"], &[]);
    assert_eq!(o.code, Some(3), "{}", o.err);
    assert!(
        o.err.contains("HEADLESS") && o.err.contains("headless-sid"),
        "{}",
        o.err
    );
    assert!(!o.out.contains("STUB_CLAUDE_RAN"));
    assert!(
        spira_config::proc_table::info(claude.id()).is_some_and(|i| !i.ended),
        "the holder was killed without recovery"
    );
    drop(claude);

    let free = fx.concierge(&["start"], &[("CONCIERGE_RUNE", "no-such-persona")]);
    assert_eq!(free.code, Some(1), "{}", free.err);
    assert!(
        free.err.contains("no brief at"),
        "without a holder start must proceed to the brief: {}",
        free.err
    );
}

// covers: UC-operator-channel-40
#[test_id(twowbda)]
#[test]
fn the_session_start_hook_records_nothing_and_reports_a_session_the_record_does_not_name() {
    let fx = Fx::new();
    let d = fx.path();
    std::fs::create_dir_all(d.join("hooks")).unwrap();
    std::fs::copy(
        repo().join("spira/hooks/session.sh"),
        d.join("hooks/session.sh"),
    )
    .unwrap();
    std::fs::write(d.join("conf.sh"), "").unwrap();
    testkit::write_exe(
        d.join("bin/watchd"),
        "#!/bin/sh\necho 'manifest unreadable' >&2\nexit 1\n",
    );
    testkit::write_exe(
        d.join("bin/spira-sub"),
        &format!(
            "#!/bin/sh\nexec '{}' \"$@\"\n",
            testkit::bin_exe("spira-sub").display()
        ),
    );
    let run = |concierge: Option<&str>, prod: &Path, payload: &str| {
        let mut cmd = Command::new("bash");
        cmd.arg(d.join("hooks/session.sh"))
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        cmd.env("PATH", format!("{}:{}", d.join("bin").display(), tools()))
            .env("SPIRA_HOME", d)
            .env("SPIRA_PROD", prod)
            .env("SPIRA_RUN", d.join("run"))
            .env("SPIRA_SESSION_HOOK_CALL_SECS", "3600");
        if let Some(c) = concierge {
            cmd.env("SPIRA_CONCIERGE", c);
        }
        let mut child = cmd.spawn().unwrap();
        // A hook that declines exits before reading its payload, so the write may race its exit.
        match std::io::Write::write_all(&mut child.stdin.take().unwrap(), payload.as_bytes()) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            r => r.unwrap(),
        }
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let record = d.join("run/concierge-session");
    let read = || std::fs::read_to_string(&record).unwrap_or_default();
    let mails = || std::fs::read_to_string(d.join("mail.log")).unwrap_or_default();

    run(None, d, r#"{"session_id":"s1","cwd":"/brain"}"#);
    assert_eq!(read(), "", "recorded outside the Concierge");

    std::fs::write(&record, "s1\n/brain\n").unwrap();
    let said = run(Some("1"), d, r#"{"session_id":"s2","cwd":"/brain"}"#);
    assert_eq!(read(), "s1\n/brain\n", "another session was recorded");
    assert_eq!(
        mails().matches("CALL send operator").count(),
        1,
        "hook said: {said}"
    );

    let elsewhere = d.join("other-harness");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let link = d.join("prod-link");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let said = run(Some("1"), &link, r#"{"session_id":"s3","cwd":"/brain"}"#);
    assert_eq!(
        read(),
        "s1\n/brain\n",
        "a harness that is not in force recorded"
    );
    assert_eq!(
        mails().matches("CALL send operator").count(),
        1,
        "a harness that is not in force reported: {said}"
    );
}

struct Launched {
    text: String,
    argv: Vec<String>,
    started: Out,
}

impl Launched {
    fn flag(&self, name: &str) -> Option<&str> {
        let at = self.argv.iter().position(|a| a == name)?;
        self.argv.get(at + 1).map(String::as_str)
    }
}

impl Fx {
    /// The UUID after `--session-id`, which must be one.
    fn fresh_id(&self, argv: &[String]) -> String {
        let at = argv
            .iter()
            .position(|a| a == "--session-id")
            .unwrap_or_else(|| panic!("no --session-id in {argv:?}"));
        let id = argv[at + 1].clone();
        let groups: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12], "not a UUID: {id}");
        id
    }

    fn record_at_launch(&self) -> String {
        std::fs::read_to_string(self.path().join("run/record-at-launch")).unwrap_or_default()
    }

    /// `start` as far as the launcher it writes, then that launcher with a `claude` that keeps
    /// its argv. `resume` is the recorded session id and its transcript's contents.
    fn launched(
        &self,
        resume: Option<(&str, &str)>,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Launched {
        let d = self.path();
        // The pane never comes up: what is under test is written before it is asked for.
        testkit::write_exe(
            d.join("bin/systemd-run"),
            "#!/bin/sh\ncp \"$SPIRA_RUN/concierge-session\" \"$SPIRA_RUN/record-at-launch\" 2>/dev/null\nexit 0\n",
        );
        testkit::write_exe(d.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
        if let Some((id, transcript)) = resume {
            std::fs::write(
                d.join("run/concierge-session"),
                format!("{id}\n{}\n", self.brain()),
            )
            .unwrap();
            std::fs::write(d.join(format!("projects/proj/{id}.jsonl")), transcript).unwrap();
        }
        let prompt = d.join("opening");
        std::fs::write(&prompt, "the opening prompt").unwrap();
        let mut start = vec!["start", "--opening-prompt-file", prompt.to_str().unwrap()];
        start.extend_from_slice(args);
        let base = start_env(self);
        let mut vars: Vec<(&str, &str)> =
            base.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        vars.extend_from_slice(env);
        let started = self.concierge(&start, &vars);
        let launcher = d.join("run/concierge-launch.sh");
        let text = std::fs::read_to_string(&launcher)
            .unwrap_or_else(|e| panic!("no launcher: {e}; {}", started.err));
        testkit::write_exe(
            d.join("bin/claude"),
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$SPIRA_RUN/claude-argv\"\n",
        );
        testkit::write_exe(
            d.join("bin/systemd-run"),
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        );
        let ran = self.run_script(&launcher, &[], &[]);
        assert_eq!(ran.code, Some(0), "{}", ran.err);
        let argv = std::fs::read_to_string(d.join("run/claude-argv")).unwrap();
        Launched {
            text,
            argv: argv.split_terminator('\0').map(String::from).collect(),
            started,
        }
    }
}

#[test_id(ttm9o42)]
#[test]
fn the_launcher_registers_the_channel_without_swallowing_the_opening_prompt() {
    for resume in [None, Some("sess-1")] {
        let fx = Fx::new();
        let Launched { text, argv, .. } = fx.launched(resume.map(|id| (id, "")), &[], &[]);
        let at = argv
            .iter()
            .position(|a| a == "--channels")
            .unwrap_or_else(|| panic!("{resume:?}: no --channels in {argv:?}"));
        assert_eq!(argv[at + 1], "plugin:spira-sub@spira", "{resume:?}");
        assert!(
            argv[at + 2].starts_with("--"),
            "{resume:?}: --channels takes a list, so a flag must end it: {:?}",
            argv[at + 2]
        );
        assert!(
            !text.contains("dangerously-load-development-channels"),
            "{resume:?}"
        );
        match resume {
            None => {
                assert_eq!(argv.last().unwrap(), "the opening prompt");
                let minted = fx.fresh_id(&argv);
                let record =
                    std::fs::read_to_string(fx.path().join("run/concierge-session")).unwrap();
                assert_eq!(record.lines().next(), Some(minted.as_str()));
            }
            Some(id) => {
                assert!(!argv.iter().any(|a| a == "--session-id"), "{argv:?}");
                assert!(argv.windows(2).any(|w| w == ["--resume", id]), "{argv:?}");
                assert_eq!(
                    argv[argv.len() - 2],
                    "--append-system-prompt",
                    "a resume carries no opening prompt"
                );
            }
        }
    }
}

#[test_id(t70s77w)]
#[test]
fn the_launcher_starts_claude_in_the_concierge_session_scope() {
    let fx = Fx::new();
    let launched = fx.launched(None, &[], &[]);
    let line = launched
        .text
        .lines()
        .find(|l| l.starts_with("exec "))
        .unwrap();
    let scope = line
        .find("systemd-run --user --scope")
        .unwrap_or_else(|| panic!("{line}"));
    let unit = line
        .find("--unit=spira-concierge-session ")
        .unwrap_or_else(|| panic!("{line}"));
    let claude = line.find(" claude ").unwrap();
    assert!(scope < unit && unit < claude, "{line}");
}

/// A unit manager whose `spira-concierge-session.scope` is active and holds `leftover` (a
/// non-`claude` pid): it refuses a new scope of that name while the name is held, frees the name
/// when its members are moved to another scope, and logs every call it gets.
#[cfg(not(target_os = "macos"))]
fn hold_scope_with_leftover(fx: &Fx, leftover: u32) {
    let d = fx.path();
    let program = testkit::bin_exe("concierge");
    testkit::write_exe(
        d.join("home/concierge.sh"),
        &format!(
            "#!/bin/sh\nexec '{}' --home . --repo . \"$@\"\n",
            program.display()
        ),
    );
    std::fs::write(d.join("scope-state"), "active\n").unwrap();
    std::fs::write(d.join("scope-pid"), format!("{leftover}\n")).unwrap();
    let sh = |body: &str| format!("#!/bin/sh\nD={}\n{body}", d.display());
    testkit::write_exe(d.join("bin/systemctl"), &sh("echo \"systemctl $*\" >> $D/calls\ncase \"$*\" in *show*) cat $D/scope-state ;; esac\n"));
    testkit::write_exe(
        d.join("bin/busctl"),
        &sh("echo \"busctl $*\" >> $D/calls
case \"$*\" in
*GetUnitProcesses*) echo \"a(sus) 1 \\\"/user.slice/spira-concierge-session.scope\\\" $(cat $D/scope-pid) \\\"conmon --api-version 1\\\"\" ;;
*StartTransientUnit*) echo inactive > $D/scope-state ;;
*monitor*) echo signal ;;
esac
"),
    );
    testkit::write_exe(
        d.join("bin/systemd-run"),
        &sh("if grep -qx active $D/scope-state; then echo 'Failed to start transient scope unit: Unit spira-concierge-session.scope was already loaded.' >&2; exit 1; fi
while [ \"$1\" != -- ]; do shift; done
shift
exec \"$@\"
"),
    );
    testkit::write_exe(
        d.join("bin/claude"),
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$SPIRA_RUN/claude-argv\"\n",
    );
}

#[cfg(not(target_os = "macos"))]
#[test_id(tl3q8vd)]
#[test]
fn a_scope_held_only_by_leftovers_is_moved_aside_and_claude_still_launches() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    let mut leftover = Command::new("sleep").arg("60").spawn().unwrap();
    hold_scope_with_leftover(&fx, leftover.id());
    let prompt = d.join("opening");
    std::fs::write(&prompt, "the opening prompt").unwrap();
    let started = fx.concierge(
        &["start", "--opening-prompt-file", prompt.to_str().unwrap()],
        &[("SPIRA_TOML", "fixture.toml")],
    );
    assert!(
        d.join("run/concierge-launch.sh").exists(),
        "{}",
        started.err
    );
    // No tmux server comes up here: the launcher is what its pane would run.
    let ran = fx.run_script(&d.join("run/concierge-launch.sh"), &[], &[]);
    let alive = leftover.try_wait().unwrap().is_none();
    let _ = leftover.kill();
    let _ = leftover.wait();
    assert_eq!(
        ran.code,
        Some(0),
        "{} calls: {:?}",
        ran.err,
        std::fs::read_to_string(d.join("calls"))
    );
    assert!(!ran.err.contains("already loaded"), "{}", ran.err);
    let argv = std::fs::read_to_string(d.join("run/claude-argv")).unwrap();
    assert!(
        argv.contains(&format!(
            "--remote-control\0{}\0--dangerously-skip-permissions",
            fx.session()
        )),
        "{argv:?}"
    );
    assert!(alive, "the leftover process was killed");
    let calls = std::fs::read_to_string(d.join("calls")).unwrap();
    assert!(
        calls.contains("StartTransientUnit")
            && calls.contains(&format!("PIDs au 1 {}", leftover.id())),
        "{calls}"
    );
    assert!(
        !calls.contains("stop spira-concierge-session.scope") && !calls.contains("kill"),
        "{calls}"
    );
}

#[cfg(not(target_os = "macos"))]
#[test_id(tz8w2mf)]
#[test]
fn a_scope_that_never_frees_fails_at_the_deadline_without_signalling_the_leftover() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    let mut leftover = Command::new("sleep").arg("60").spawn().unwrap();
    hold_scope_with_leftover(&fx, leftover.id());
    let busctl = std::fs::read_to_string(d.join("bin/busctl"))
        .unwrap()
        .replace(
            "*StartTransientUnit*) echo inactive > $D/scope-state ;;",
            "*StartTransientUnit*) ;;",
        )
        .replace("*monitor*) echo signal ;;", "*monitor*) exec sleep 30 ;;");
    testkit::write_exe(d.join("bin/busctl"), &busctl);
    let o = fx.concierge(&["free-scope"], &[("CONCIERGE_SCOPE_FREE_DEADLINE", "1")]);
    let alive = leftover.try_wait().unwrap().is_none();
    let _ = leftover.kill();
    let _ = leftover.wait();
    assert_eq!(o.code, Some(1), "{}", o.err);
    assert!(o.err.contains("still held after 1 seconds"), "{}", o.err);
    assert!(alive, "the leftover process was killed");
}

#[test_id(tk4r7cy)]
#[test]
fn start_installs_the_pane_died_hook_that_touches_the_claude_exit_marker() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    testkit::write_exe(
        d.join("bin/tmux"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}/tmux-calls\nexit 1\n",
            d.display()
        ),
    );
    testkit::write_exe(
        d.join("bin/systemd-run"),
        "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
    );
    testkit::write_exe(d.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
    let prompt = d.join("opening");
    std::fs::write(&prompt, "the opening prompt").unwrap();
    let home = d.display().to_string();
    let o = fx.concierge(
        &["start", "--opening-prompt-file", prompt.to_str().unwrap()],
        &[("SPIRA_TOML", "fixture.toml"), ("HOME", &home)],
    );
    let calls = std::fs::read_to_string(d.join("tmux-calls")).unwrap();
    let marker = d.join("run/concierge-claude-exited");
    assert!(
        calls.contains(&format!(
            "set-hook -g pane-died run-shell \"touch '{}'\"",
            marker.display()
        )),
        "{calls}\n{}",
        o.err
    );
}

const PERSONA: &[(&str, &str)] = &[("STUB_PERSONA_MODEL", "claude-opus-5-5")];

fn assistant_row(model: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"model\":\"{model}\"}}}}\n"
    )
}

const USER_ROW: &str =
    "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n";

#[test_id(tn49nii)]
#[test]
fn a_fresh_start_with_a_model_launches_and_reports_that_model_over_the_personas() {
    let l = Fx::new().launched(None, &["--model", "claude-fable-5-2"], PERSONA);
    assert_eq!(l.flag("--model"), Some("claude-fable-5-2"), "{:?}", l.argv);
    assert!(
        !l.argv.iter().any(|a| a == "claude-opus-5-5"),
        "{:?}",
        l.argv
    );
    let summary = l
        .started
        .out
        .lines()
        .find(|x| x.contains("statutes in full"))
        .unwrap();
    assert!(summary.ends_with(", claude-fable-5-2"), "{summary}");
}

#[test_id(t1cpjad)]
#[test]
fn a_fresh_start_without_a_model_launches_the_personas() {
    let l = Fx::new().launched(None, &[], PERSONA);
    assert_eq!(l.flag("--model"), Some("claude-opus-5-5"), "{:?}", l.argv);
}

#[test_id(tqm4v7c)]
#[test]
fn a_fresh_start_with_no_model_anywhere_is_refused_naming_the_persona() {
    let o = Fx::new().concierge(&["start"], &[("STUB_PERSONA_MODEL", "")]);
    assert_eq!(o.code, Some(1), "{}", o.err);
    assert!(
        o.err.contains("no model for persona concierge"),
        "{}",
        o.err
    );
}

#[test_id(t0x622o)]
#[test]
fn a_resume_keeps_the_model_the_session_was_last_running() {
    let transcript = [
        assistant_row("claude-older-x"),
        assistant_row("claude-fable-5-2"),
        assistant_row("<synthetic>"),
        USER_ROW.to_string(),
        "{\"type\":\"assistant\",\"mess".to_string(),
    ]
    .concat();
    let l = Fx::new().launched(Some(("sess-1", &transcript)), &[], PERSONA);
    assert_eq!(l.flag("--resume"), Some("sess-1"), "{:?}", l.argv);
    assert_eq!(l.flag("--model"), Some("claude-fable-5-2"), "{:?}", l.argv);
    assert!(
        l.started.out.contains(", claude-fable-5-2\n"),
        "{}",
        l.started.out
    );
}

#[test_id(tmp58h4)]
#[test]
fn an_explicit_model_wins_over_the_resumed_transcripts() {
    let transcript = assistant_row("claude-fable-5-2");
    let l = Fx::new().launched(
        Some(("sess-1", &transcript)),
        &["--model", "claude-haiku-x"],
        PERSONA,
    );
    assert_eq!(l.flag("--resume"), Some("sess-1"), "{:?}", l.argv);
    assert_eq!(l.flag("--model"), Some("claude-haiku-x"), "{:?}", l.argv);
}

#[test_id(t4mba3d)]
#[test]
fn a_resume_of_a_session_that_never_answered_launches_the_personas_model() {
    let l = Fx::new().launched(Some(("sess-1", USER_ROW)), &[], PERSONA);
    assert_eq!(l.flag("--resume"), Some("sess-1"), "{:?}", l.argv);
    assert_eq!(l.flag("--model"), Some("claude-opus-5-5"), "{:?}", l.argv);
}

#[test_id(tvll4e9)]
#[test]
fn start_refuses_a_model_flag_without_a_model_id() {
    let fx = Fx::new();
    for args in [&["start", "--model"][..], &["start", "--model", ""][..]] {
        let o = fx.concierge(args, &[]);
        assert_eq!(o.code, Some(2), "{args:?}: {}", o.err);
        assert!(
            o.err.contains("concierge: --model needs a model id"),
            "{args:?}: {}",
            o.err
        );
    }
}

// covers: UC-operator-channel-40
#[test_id(tbxuuy0)]
#[test]
fn every_failed_start_reports_the_first_line_the_dead_pane_printed() {
    let cause = "Unit spira-concierge-session.scope was already loaded";
    let cases: [(Option<(&str, &str)>, i32); 3] = [
        (Some(("sess-1", "")), 5),
        (Some(("gone", "")), 1),
        (None, 1),
    ];
    for (resume, code) in cases {
        let fx = Fx::new();
        let d = fx.path();
        let pane = d.join("pane");
        std::fs::write(&pane, format!("{cause}\n{}", "\n".repeat(30))).unwrap();
        testkit::write_exe(d.join("bin/systemd-run"), "#!/bin/sh\nexit 0\n");
        testkit::write_exe(d.join("bin/sleep"), "#!/bin/sh\nexit 0\n");
        testkit::write_exe(
            d.join("bin/tmux"),
            "#!/bin/sh\nfor a; do case $a in has-session) exit 0;; list-panes) echo 1; exit 0;; capture-pane) cat \"$PANE\"; exit 0;; esac; done\nexit 0\n",
        );
        if let Some((id, _)) = resume {
            std::fs::write(
                d.join("run/concierge-session"),
                format!("{id}\n{}\n", fx.brain()),
            )
            .unwrap();
            if id != "gone" {
                std::fs::write(d.join(format!("projects/proj/{id}.jsonl")), "").unwrap();
            }
        }
        std::fs::create_dir_all(d.join("home/cockpit")).unwrap();
        std::fs::write(d.join("home/cockpit/tmux-env.sh"), "").unwrap();
        let o = fx.concierge(
            &["start"],
            &[
                ("HOME", d.to_str().unwrap()),
                ("PANE", pane.to_str().unwrap()),
                ("SPIRA_TOML", "fixture.toml"),
            ],
        );
        assert_eq!(o.code, Some(code), "{resume:?}: {}", o.err);
        assert!(o.err.contains(cause), "{resume:?}: {}", o.err);
    }
}

fn start_env(fx: &Fx) -> Vec<(String, String)> {
    let d = fx.path();
    std::fs::create_dir_all(d.join("home/cockpit")).unwrap();
    std::fs::write(d.join("home/cockpit/tmux-env.sh"), "").unwrap();
    vec![
        ("HOME".into(), d.display().to_string()),
        ("SPIRA_TOML".into(), "fixture.toml".into()),
    ]
}

fn stub_systemd_run_and_fast_sleep(fx: &Fx) {
    let d = fx.path();
    testkit::write_exe(
        d.join("bin/systemd-run"),
        "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
    );
    testkit::write_exe(d.join("bin/sleep"), "#!/bin/sh\nexec /bin/sleep 0.2\n");
}

#[test_id(tgd1m3k)]
#[test]
fn two_overlapping_starts_launch_claude_once_and_the_second_finds_it_running() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    testkit::write_exe(
        d.join("bin/tmux"),
        "#!/bin/sh\nfor a; do case $a in\n  has-session) /bin/sleep 0.3; [ -e \"$SPIRA_RUN/tmux-session\" ]; exit $?;;\n  list-panes) echo 0; exit 0;;\n  new-session) echo launch >> \"$SPIRA_RUN/launches\"; : > \"$SPIRA_RUN/tmux-session\"; exit 0;;\nesac; done\nexit 0\n",
    );
    let env = start_env(&fx);
    let envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| fx.concierge(&["start"], &envr));
        let b = s.spawn(|| fx.concierge(&["start"], &envr));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a.code, Some(0), "{}", a.err);
    assert_eq!(b.code, Some(0), "{}", b.err);
    let launches = std::fs::read_to_string(d.join("run/launches")).unwrap();
    assert_eq!(launches.lines().count(), 1, "{launches}");
    let outs = format!("{}{}", a.out, b.out);
    assert_eq!(outs.matches("already running").count(), 1, "{outs}");
    assert_eq!(
        outs.matches("started as Remote Control").count(),
        1,
        "{outs}"
    );
}

#[test_id(tr5e8zq)]
#[test]
fn a_start_replaces_the_launcher_whole_and_never_writes_one_a_pane_holds_open() {
    replaced_launcher_mode("022");
}

#[test_id(tk7mq2e)]
#[test]
fn under_umask_077_a_start_leaves_a_launcher_private_and_owner_executable() {
    assert_eq!(replaced_launcher_mode("077"), 0o700);
}

#[test_id(t2oj02j)]
#[test]
fn under_umask_022_a_start_leaves_a_launcher_executable_by_all() {
    assert_eq!(replaced_launcher_mode("022"), 0o755);
}

fn replaced_launcher_mode(umask: &str) -> u32 {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    let env = start_env(&fx);
    let envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let start = |model: &str| fx.concierge_under_umask(umask, &["start", "--model", model], &envr);
    let launcher = d.join("run/concierge-launch.sh");
    start("model-first");
    let mut held = std::fs::File::open(&launcher).unwrap();
    let first = std::fs::read_to_string(&launcher).unwrap();
    assert!(first.contains("model-first"), "{first}");
    start("model-second");
    let mut seen = String::new();
    held.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, first, "the file a pane holds changed under it");
    let now = std::fs::read_to_string(&launcher).unwrap();
    assert!(now.contains("model-second") && now.ends_with('\n'), "{now}");
    let mode = std::fs::metadata(&launcher).unwrap().permissions().mode() & 0o777;
    assert!(mode & 0o100 != 0, "launcher lacks owner execute: {mode:o}");
    mode
}

#[test_id(tw2n6hu)]
#[test]
fn a_start_that_cannot_get_the_start_lock_by_the_deadline_says_what_it_waited_for() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    let env = start_env(&fx);
    let mut envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    envr.push(("CONCIERGE_START_LOCK_WAIT", "1"));
    let mut holder = Command::new("flock")
        .arg(d.join("run/concierge-start.lock"))
        .args(["sleep", "30"])
        .process_group(0)
        .spawn()
        .unwrap();
    let lock = d.join("run/concierge-start.lock");
    let o = loop {
        // clock-safe: the holder takes the lock within a moment; the cap is the test's own
        let probe = Command::new("flock")
            .args(["-n", lock.to_str().unwrap(), "true"])
            .status();
        if lock.exists() && probe.map(|s| !s.success()).unwrap_or(false) {
            break fx.concierge(&["start"], &envr);
        }
        std::thread::yield_now();
    };
    let _ = Command::new("kill")
        .arg("--")
        .arg(format!("-{}", holder.id()))
        .status();
    let _ = holder.wait();
    assert_eq!(o.code, Some(1), "{}", o.err);
    assert!(
        o.err.contains("concierge-start.lock after 1 seconds"),
        "{}",
        o.err
    );
}

#[test_id(tyb4c9e)]
#[test]
fn a_process_the_start_left_running_does_not_keep_the_start_lock() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    testkit::write_exe(
        d.join("bin/tmux"),
        "#!/bin/sh\nfor a; do case $a in\n  has-session) exit 1;;\n  new-session) /bin/sleep 30 >/dev/null 2>&1 & echo $! > \"$SPIRA_RUN/server-pid\"; exit 0;;\nesac; done\nexit 0\n",
    );
    let env = start_env(&fx);
    let mut envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    envr.push(("CONCIERGE_START_LOCK_WAIT", "1"));
    fx.concierge(&["start"], &envr);
    let pid = std::fs::read_to_string(d.join("run/server-pid")).unwrap();
    let free = Command::new("flock")
        .args([
            "-n",
            d.join("run/concierge-start.lock").to_str().unwrap(),
            "true",
        ])
        .status()
        .unwrap();
    let _ = Command::new("kill").arg(pid.trim()).status();
    assert!(free.success(), "a surviving child holds the start lock");
}

/// The units a start stops when `run/server` holds the server's pid before it and `after` is
/// the pid once the session is there. `old` is the unit of the start before.
fn units_stopped(after: &str) -> (Vec<String>, String) {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    std::fs::write(d.join("run/server"), "41").unwrap();
    std::fs::write(d.join("run/concierge-tmux.unit"), "old\n").unwrap();
    testkit::write_exe(
        d.join("bin/tmux"),
        &format!("#!/bin/sh\nfor a; do case $a in\n  has-session) [ -e \"$SPIRA_RUN/up\" ]; exit $?;;\n  list-panes) echo 0; exit 0;;\n  list-sessions) echo other; exit 0;;\n  display-message) cat \"$SPIRA_RUN/server\"; exit 0;;\n  new-session) printf {after} > \"$SPIRA_RUN/server\"; : > \"$SPIRA_RUN/up\"; exit 0;;\nesac; done\nexit 0\n"),
    );
    testkit::write_exe(
        d.join("bin/systemctl"),
        "#!/bin/sh\n[ \"$2\" != stop ] || echo \"$3\" >> \"$SPIRA_RUN/stopped\"\n",
    );
    let env = start_env(&fx);
    let envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let o = fx.concierge(&["start"], &envr);
    assert_eq!(o.code, Some(0), "{}", o.err);
    let read = |f: &str| std::fs::read_to_string(d.join("run").join(f)).unwrap();
    let stopped = read("stopped").lines().map(String::from).collect();
    (stopped, read("concierge-tmux.unit").trim().to_string())
}

#[test_id(tioh68n)]
#[test]
fn a_session_opened_in_the_server_that_was_there_keeps_that_servers_unit() {
    let (stopped, kept) = units_stopped("41");
    assert_eq!(kept, "old");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(
        stopped[0].starts_with("spira-concierge-tmux-"),
        "{stopped:?}"
    );
}

#[test_id(tckt4rc)]
#[test]
fn a_session_that_brought_its_own_server_keeps_its_own_unit() {
    let (stopped, kept) = units_stopped("42");
    assert!(kept.starts_with("spira-concierge-tmux-"), "{kept}");
    assert_eq!(stopped, ["old.service"]);
}

#[test_id(tdxrfht)]
#[test]
fn a_client_its_pane_started_is_no_stray_and_one_of_no_pane_is() {
    use std::io::BufRead as _;
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    // The client reads its input until this test lets it go.
    // The client says its own pid, so it is the client by the time the pid is read.
    let script = "exec 3<&0; sh -c 'echo $$; read x' x --remote-control \"$1\" <&3 & wait";
    let mut pane = Command::new("sh")
        .args(["-c", script, "sh"])
        .arg(fx.session())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = String::new();
    std::io::BufReader::new(pane.stdout.take().unwrap())
        .read_line(&mut client)
        .unwrap();
    let stray = fx.concierge(&["_stray-holders"], &[]);
    testkit::write_exe(
        d.join("bin/tmux"),
        &format!("#!/bin/sh\necho {}\n", pane.id()),
    );
    let managed = fx.concierge(&["_stray-holders"], &[]);
    drop(pane.stdin.take());
    let _ = pane.wait();
    assert_eq!(stray.out, client, "{}", stray.err);
    assert_eq!(managed.out, "", "{}", managed.err);
}

#[test_id(tuemkxc)]
#[test]
fn a_stop_returns_once_the_client_has_ended() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    let mut client = Command::new("sleep").arg("60").spawn().unwrap();
    testkit::write_exe(
        d.join("bin/tmux"),
        &format!(
            "#!/bin/sh\nfor a; do case $a in\n  list-panes) echo {pid}; exit 0;;\n  kill-session) (/bin/sleep 0.5; kill {pid}) >/dev/null 2>&1 & exit 0;;\nesac; done\nexit 0\n",
            pid = client.id()
        ),
    );
    let o = fx.concierge(&["stop"], &[]);
    let ended = client.try_wait().unwrap().is_some();
    let _ = client.kill();
    let _ = client.wait();
    assert_eq!(o.code, Some(0), "{}", o.err);
    assert!(ended, "stop returned while the client still ran");
}

#[test_id(tk8d3pa)]
#[test]
fn an_overlapping_start_clears_a_dead_pane_the_first_left_and_starts_again() {
    let fx = Fx::new();
    let d = fx.path().to_path_buf();
    stub_systemd_run_and_fast_sleep(&fx);
    std::fs::write(d.join("run/tmux-session"), "").unwrap();
    testkit::write_exe(
        d.join("bin/tmux"),
        "#!/bin/sh\nfor a; do case $a in\n  has-session) [ -e \"$SPIRA_RUN/tmux-session\" ]; exit $?;;\n  list-panes) [ -e \"$SPIRA_RUN/cleared\" ] && echo 0 || echo 1; exit 0;;\n  kill-session) : > \"$SPIRA_RUN/cleared\"; exit 0;;\n  new-session) echo launch >> \"$SPIRA_RUN/launches\"; exit 0;;\nesac; done\nexit 0\n",
    );
    let env = start_env(&fx);
    let envr: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let o = fx.concierge(&["start"], &envr);
    assert_eq!(o.code, Some(0), "{}", o.err);
    assert!(o.out.contains("started as Remote Control"), "{}", o.out);
    assert!(o.err.contains("pane is dead") || o.out.contains("pane is dead"));
    let launches = std::fs::read_to_string(d.join("run/launches")).unwrap();
    assert_eq!(launches.lines().count(), 1, "{launches}");
}

#[test_id(t6c1vgn)]
#[test]
fn a_fresh_start_names_its_session_in_the_record_before_the_client_starts() {
    let fx = Fx::new();
    // A is a session whose SessionEnd never ran, recorded in another directory.
    std::fs::write(fx.path().join("run/concierge-session"), "A\n/elsewhere\n").unwrap();
    let launched = fx.launched(None, &[], &[]);
    let minted = fx.fresh_id(&launched.argv);
    assert_ne!(minted, "A");
    assert_eq!(
        fx.record_at_launch(),
        format!("{minted}\n{}\nprevious:A\n", fx.brain()),
        "{}",
        launched.started.err
    );
}

#[test_id(t0d8fhz)]
#[test]
fn a_resume_keeps_the_recorded_id_and_the_fresh_retry_names_a_new_one() {
    let fx = Fx::new();
    let launched = fx.launched(Some(("sess-1", "")), &[], &[]);
    assert!(!launched.argv.iter().any(|a| a == "--session-id"));
    assert_eq!(fx.record_at_launch(), format!("sess-1\n{}\n", fx.brain()));

    let fx = Fx::new();
    // Recorded, but its transcript is gone: the resume cannot be, so the start goes fresh.
    std::fs::write(
        fx.path().join("run/concierge-session"),
        format!("gone-1\n{}\n", fx.brain()),
    )
    .unwrap();
    let launched = fx.launched(None, &[], &[]);
    let minted = fx.fresh_id(&launched.argv);
    assert!(
        !launched.argv.iter().any(|a| a == "--resume"),
        "{:?}",
        launched.argv
    );
    assert_eq!(
        fx.record_at_launch(),
        format!("{minted}\n{}\nprevious:gone-1\n", fx.brain())
    );
}

/// A `/proc` of this test's ancestors: `chain` is each ancestor's pid and argv0, parent first,
/// the last one a child of pid 1.
fn proc_of(fx: &Fx, chain: &[(u32, &str)]) -> PathBuf {
    let root = fx.path().join("proc");
    let mut child = std::process::id();
    let write = |pid: u32, argv0: &str, parent: u32| {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("stat"),
            format!("{pid} ({argv0} x) S {parent} 0 0\n"),
        )
        .unwrap();
        std::fs::write(dir.join("cmdline"), format!("{argv0}\0--flag\0")).unwrap();
    };
    for (i, (pid, argv0)) in chain.iter().enumerate() {
        let parent = chain.get(i + 1).map_or(1, |(p, _)| *p);
        if i == 0 {
            write(child, "cargo-test", *pid);
        }
        write(*pid, argv0, parent);
        child = *pid;
    }
    root
}

fn designate(fx: &Fx, id: &str, chain: &[(u32, &str)]) -> Out {
    let proc_root = proc_of(fx, chain);
    fx.concierge(
        &["designate", id],
        &[("CONCIERGE_PROC", proc_root.to_str().unwrap())],
    )
}

fn seed_record_a(fx: &Fx) {
    std::fs::write(fx.path().join("run/concierge-session"), "A\n/old\n").unwrap();
}

fn record(fx: &Fx) -> String {
    std::fs::read_to_string(fx.path().join("run/concierge-session")).unwrap_or_default()
}

#[test_id(tg4k2ye)]
#[test]
fn designate_records_an_id_that_has_a_transcript_once_and_refuses_one_that_has_none() {
    let fx = Fx::new();
    seed_record_a(&fx);
    let chain = [(4001, "bash"), (4002, "tmux")];
    std::fs::write(fx.path().join("projects/proj/C.jsonl"), "").unwrap();

    let first = designate(&fx, "C", &chain);
    assert_eq!(first.code, Some(0), "{}", first.err);
    assert_eq!(record(&fx), format!("C\n{}\nprevious:A\n", fx.brain()));
    assert!(first.out.contains('C'), "{}", first.out);

    let again = designate(&fx, "C", &chain);
    assert_eq!(again.code, Some(0), "{}", again.err);
    assert!(again.out.contains("already recorded"), "{}", again.out);
    assert_eq!(record(&fx), format!("C\n{}\nprevious:A\n", fx.brain()));

    let none = designate(&fx, "D", &chain);
    assert_ne!(none.code, Some(0));
    assert_eq!(record(&fx), format!("C\n{}\nprevious:A\n", fx.brain()));
    assert!(
        none.err.contains('D') && none.err.contains("exit:"),
        "{}",
        none.err
    );
}

#[test_id(tz2p9ws)]
#[test]
fn designate_is_refused_under_a_claude_ancestor_and_the_operator_is_told() {
    for chain in [
        vec![(4001, "usr/local/bin/claude"), (4002, "tmux")],
        vec![(4001, "bash"), (4002, "claude"), (4003, "tmux")],
    ] {
        let fx = Fx::new();
        seed_record_a(&fx);
        std::fs::write(fx.path().join("projects/proj/C.jsonl"), "").unwrap();
        let out = designate(&fx, "C", &chain);
        assert_ne!(out.code, Some(0), "{chain:?}");
        assert_eq!(record(&fx), "A\n/old\n", "{chain:?}");
        let claude = chain.iter().find(|(_, a)| a.ends_with("claude")).unwrap();
        assert!(out.err.contains(&claude.0.to_string()), "{}", out.err);
        assert!(out.err.contains(claude.1), "{}", out.err);
        assert!(out.err.contains("exit:"), "{}", out.err);
        let mail = std::fs::read_to_string(fx.path().join("mail.log")).unwrap();
        assert_eq!(mail.matches("CALL send operator").count(), 1, "{mail}");
        assert!(
            mail.contains("--kind alert") && mail.contains('C'),
            "{mail}"
        );
        assert!(
            mail.contains(&claude.0.to_string()) && mail.contains(claude.1),
            "{mail}"
        );
    }

    let fx = Fx::new();
    seed_record_a(&fx);
    std::fs::write(fx.path().join("mail.fail"), "mail: broker down\nsecond\n").unwrap();
    let out = designate(&fx, "C", &[(4001, "claude")]);
    assert_ne!(out.code, Some(0));
    assert!(out.err.contains("could not be sent"), "{}", out.err);
    assert!(out.err.contains("mail: broker down"), "{}", out.err);
}
