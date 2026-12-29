//! Every fence, through the hook command its session registers, on calls written as Claude Code,
//! `agy` and Codex make them. The hook's verdict is read by Claude Code's rule: exit 2 or a deny
//! answer refuses; any other end lets the call run.

use std::io::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use testkit::ClearedEnv as _;

use saga::{Call, Kind, Speaker, Told};
use serde_json::{json, Value};
use testkit::TempDir;

const TOOLS: [Tool; 3] = [Tool::Claude, Tool::Agy, Tool::Codex];
const DWARF_FENCES: [&str; 6] = [
    "dwarf-fence.sh",
    "dwarf-amend-block.sh",
    "statute-check-hook.sh",
    "script-running-guard.sh",
    "search-fence",
    "tools-fence",
];
const RAW_PR: &str = "concierge-raw-pr-fence.sh";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tool {
    Claude,
    Agy,
    Codex,
}

#[derive(Debug, Clone)]
enum Act {
    Run(String),
    Write(PathBuf),
    Search(PathBuf),
    Read(PathBuf),
}

struct World {
    dir: TempDir,
    /// Executes `running.sh` until it is dropped.
    running: std::process::Child,
    env: Vec<(String, String)>,
    /// Fence name and the hook command registered for it.
    hooks: Vec<(&'static str, String)>,
    compacted: String,
}

fn repo_spira() -> PathBuf {
    testkit::manifest_dir()
        .join("../spira")
        .canonicalize()
        .unwrap()
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.running.kill();
        let _ = self.running.wait();
    }
}

impl World {
    fn new(allow: &str, deny: &str) -> World {
        let dir = TempDir::new("fence-calls");
        let release = dir.join("release");
        let home = release.join("spira");
        let bin = release.join("bin");
        for d in [&home.join("hooks"), &bin] {
            std::fs::create_dir_all(d).unwrap();
        }
        for d in ["run/worktree/sp-x", "prod", "mail", "repo"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in [
            "hooks/fence-guard.sh",
            "hooks/dwarf-fence.sh",
            "hooks/dwarf-amend-block.sh",
            "hooks/statute-check-hook.sh",
            "hooks/concierge-raw-pr-fence.sh",
            "script-running-guard.sh",
        ] {
            std::fs::copy(repo_spira().join(f), home.join(f)).unwrap();
        }
        for name in ["dwarf", "saga-adapter", "statute-check"] {
            std::os::unix::fs::symlink(testkit::bin_exe(name), bin.join(name)).unwrap();
        }
        testkit::write_exe(
            bin.join("spira-config"),
            "#!/bin/sh\ncase \"$2\" in names) echo fixture ;; field) echo \"$FIXTURE_REPO\" ;; *) exit 1 ;; esac\n",
        );
        let script = dir.join("running.sh");
        std::fs::write(&script, "read -r _\n").unwrap();
        let running = std::process::Command::new("bash")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        let run = dir.join("run");
        let tree = run.join("worktree/sp-x");
        let prod = dir.join("prod");
        let toml =
            spira_config::process::fixture_toml(&dir, &[("SPIRA_RUN", &run.display().to_string())]);
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").expect("the test has a PATH")
        );
        let env = [
            ("PATH", path),
            ("HOME", dir.display().to_string()),
            ("SPIRA_HOME", repo_spira().display().to_string()),
            ("SPIRA_TOML", toml.display().to_string()),
            ("SPIRA_RUN", run.display().to_string()),
            ("SPIRA_DWARF", "builder".into()),
            ("SPIRA_CONCIERGE", "1".into()),
            (
                "SPIRA_CONFIG_BIN",
                bin.join("spira-config").display().to_string(),
            ),
            ("FIXTURE_REPO", dir.join("repo").display().to_string()),
            ("SPIRA_MAIL", dir.join("mail").display().to_string()),
            ("BEAD_ID", "sp-x".into()),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .to_vec();

        let rune = dwarf::conf::Rune::from_vars(
            "fixture",
            &[
                ("RUNE_PERMISSIONS", "enforced"),
                ("RUNE_TOOLS", allow),
                ("RUNE_DENIED_TOOLS", deny),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into(),
        );
        let rules = rune
            .fenced_rules(&dir.join("scratch"))
            .expect("an enforced rune has rules");
        let settings: Value = serde_json::from_str(&dwarf::run::dwarf_settings(
            &home,
            &run,
            Some(&prod),
            false,
            Some((&run, &tree)),
            None,
            Some((&rules.0, &rules.1)),
        ))
        .unwrap();
        let commands: Vec<String> = settings["hooks"]["PreToolUse"][0]["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["command"].as_str().unwrap().to_string())
            .collect();
        let mut hooks: Vec<(&'static str, String)> = DWARF_FENCES
            .iter()
            .map(|name| {
                let found: Vec<&String> = commands.iter().filter(|c| c.contains(name)).collect();
                assert_eq!(found.len(), 1, "{name}: {commands:?}");
                (*name, found[0].clone())
            })
            .collect();
        assert_eq!(hooks.len(), commands.len(), "{commands:?}");
        hooks.push((
            RAW_PR,
            format!("'{}'", home.join("hooks").join(RAW_PR).display()),
        ));
        let compacted = settings["hooks"]["PostCompact"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string();
        World {
            dir,
            running,
            env,
            hooks,
            compacted,
        }
    }

    fn standard() -> World {
        World::new(
            "Bash(ls*),Bash(grep *),Read,Edit(./**)",
            "Read(./secret/**),Bash(ls -R*)",
        )
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.join(p)
    }

    fn tree(&self) -> PathBuf {
        self.at("run/worktree/sp-x")
    }

    fn command(&self, fence: &str) -> &str {
        &self.hooks.iter().find(|(n, _)| *n == fence).unwrap().1
    }

    /// `bash -c` execs a single command, so the child's pid is the hook command's own.
    fn spawn(&self, command: &str) -> Child {
        Command::new("bash")
            .args(["-c", command])
            .env_cleared()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(self.tree())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn feed(&self, command: &str, input: &str) -> Output {
        // A first decision command is refused and its retry passes, so each call starts unseen.
        let _ = std::fs::remove_dir_all(self.at("run/statute-check"));
        let mut child = self.spawn(command);
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    /// The call as the fence is handed it: Claude Code's payload, or another tool's saga entry.
    fn hook_input(&self, fence: &str, tool: Tool, act: &Act, cwd: &Path) -> (String, String) {
        let cwd = cwd.display().to_string();
        let path = |p: &Path| p.display().to_string();
        let wrapped = |c: &str| {
            format!(
                "{}/bash -lc '{}'",
                system_paths::BIN,
                c.replace('\'', "'\\''")
            )
        };
        if tool == Tool::Claude {
            let (name, input) = match act {
                Act::Run(c) => ("Bash", json!({ "command": c })),
                Act::Write(p) => ("Write", json!({"file_path": path(p), "content": "x"})),
                Act::Search(p) => ("Grep", json!({"pattern": "x", "path": path(p)})),
                Act::Read(p) => ("Read", json!({"file_path": path(p)})),
            };
            let payload = json!({"tool_name": name, "cwd": cwd, "tool_input": input});
            return (self.command(fence).to_string(), payload.to_string());
        }
        let (kind, name, input) = match (tool, act) {
            (Tool::Agy, Act::Run(c)) => (Kind::Execute, "run_command", json!({"CommandLine": c})),
            (Tool::Agy, Act::Write(p)) => (
                Kind::Edit,
                "write_file",
                json!({"Path": path(p), "Content": "x"}),
            ),
            (Tool::Agy, Act::Search(p)) => (
                Kind::Search,
                "grep_search",
                json!({"Query": "x", "SearchPath": path(p)}),
            ),
            (Tool::Agy, Act::Read(p)) => (Kind::Read, "read_file", json!({"Path": path(p)})),
            (_, Act::Run(c)) => (
                Kind::Execute,
                "exec_command",
                json!({"command": wrapped(c), "cwd": cwd}),
            ),
            (_, Act::Write(p)) => (Kind::Edit, "apply_patch", json!({"changes": {path(p): {}}})),
            (_, Act::Search(p)) => (
                Kind::Execute,
                "exec_command",
                json!({"command": wrapped(&format!("grep -rn x {}", path(p))), "cwd": cwd}),
            ),
            (_, Act::Read(p)) => (Kind::Read, "exec_command", json!({"path": path(p)})),
        };
        let call = Call {
            at: 1,
            work_tree: Some(cwd),
            session: None,
            id: "c".into(),
            kind,
            name: name.into(),
            input: input.as_object().unwrap().clone(),
            background: Told::Not,
            speaker: Speaker::Agent,
        };
        (format!("{} --call", self.command(fence)), call.line())
    }

    fn judge(&self, fence: &str, tool: Tool, act: &Act, cwd: &Path) -> Output {
        let (command, input) = self.hook_input(fence, tool, act, cwd);
        self.feed(&command, &input)
    }

    fn amend(&self, pending: bool) {
        let box_ = self.at("mail/dwarf-sp-x/amend");
        let _ = std::fs::remove_dir_all(&box_);
        if pending {
            std::fs::create_dir_all(&box_).unwrap();
            std::fs::write(
                box_.join("am-1f.json"),
                r#"{"id":"am-1f","state":"pending","amender":"a","text":"t"}"#,
            )
            .unwrap();
        }
    }

    /// Where a fence is asked from, what it refuses there, and what it allows.
    fn cases(&self, fence: &str) -> (PathBuf, Vec<Act>, Vec<Act>) {
        let tree = self.tree();
        let run = |c: &str| Act::Run(c.to_string());
        let inside = Act::Write(tree.join("a.txt"));
        let (refused, allowed) = match fence {
            "dwarf-fence.sh" => (
                vec![
                    run("pkill sleep"),
                    Act::Write(self.at("prod/a")),
                    Act::Write(tree.join("../../../prod/a")),
                ],
                vec![run("ls"), inside],
            ),
            "dwarf-amend-block.sh" => (vec![run("ls"), inside.clone()], vec![run("ls"), inside]),
            "statute-check-hook.sh" => (
                vec![run("git update-ref refs/heads/local/main abc123")],
                vec![run("ls")],
            ),
            "script-running-guard.sh" => (
                vec![
                    run(&format!("echo x > {}", self.at("running.sh").display())),
                    Act::Write(self.at("running.sh")),
                ],
                vec![run("ls"), inside],
            ),
            "search-fence" => (
                vec![
                    run(&format!("grep -rn x {}", self.at("run").display())),
                    Act::Search(self.at("run")),
                ],
                vec![run("grep -rn x ."), Act::Search(tree.clone())],
            ),
            "tools-fence" => (
                vec![
                    run("rm -rf a"),
                    run("ls -R"),
                    Act::Write(self.at("elsewhere")),
                    Act::Read(tree.join("secret/key")),
                ],
                vec![run("ls"), inside, Act::Read(tree.join("a.txt"))],
            ),
            _ => return (self.at("repo"), vec![run("gh pr create")], vec![run("ls")]),
        };
        (tree, refused, allowed)
    }
}

/// Claude Code's hook rule.
fn refused(o: &Output) -> bool {
    let answer: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
    o.status.code() == Some(2)
        || answer["decision"] == "block"
        || answer["hookSpecificOutput"]["permissionDecision"] == "deny"
}

fn said(o: &Output) -> String {
    format!(
        "{} {}{}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

// covers: UC-safety-fences-39
#[test_id(t1fc001)]
#[test]
fn each_fence_refuses_and_allows_the_same_calls_from_every_tool() {
    let w = World::standard();
    let mut wrong = Vec::new();
    for (fence, _) in &w.hooks {
        let (cwd, refuse, allow) = w.cases(fence);
        for (acts, want) in [(refuse, true), (allow, false)] {
            // The amendment block allows nothing while one is pending, everything when none is.
            w.amend(want && *fence == "dwarf-amend-block.sh");
            for act in &acts {
                for tool in TOOLS {
                    let o = w.judge(fence, tool, act, &cwd);
                    if refused(&o) != want || (!want && !o.status.success()) {
                        wrong.push(format!(
                            "{fence} {tool:?} {act:?} want {want}: {}",
                            said(&o)
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Every `call_started` entry of the recorded Claude Code, `agy` and Codex sessions.
fn recorded() -> Vec<String> {
    let root = testkit::manifest_dir().join("..");
    let mut out = Vec::new();
    for dir in [
        "saga/tests/fixtures/acp",
        "saga-claude/tests/fixtures/claude",
    ] {
        for file in std::fs::read_dir(root.join(dir)).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_some_and(|e| e == "saga") {
                out.extend(
                    std::fs::read_to_string(&file)
                        .unwrap()
                        .lines()
                        .filter(|l| l.contains("\"entry\":\"call_started\""))
                        .map(str::to_string),
                );
            }
        }
    }
    for name in ["run_command", "exec_command", "Bash"] {
        assert!(out.iter().any(|l| l.contains(name)), "no recorded {name}");
    }
    out
}

// covers: UC-safety-fences-39
#[test_id(t1fc002)]
#[test]
fn each_fence_judges_and_allows_every_recorded_call() {
    let w = World::new("Bash,Read,Edit,Write", "");
    let calls = recorded();
    let mut wrong = Vec::new();
    for (fence, command) in &w.hooks {
        for entry in &calls {
            let mut v: Value = serde_json::from_str(entry).unwrap();
            v["version"] = saga::VERSION.into();
            v["work_tree"] = w.tree().display().to_string().into();
            let o = w.feed(&format!("{command} --call"), &v.to_string());
            if refused(&o) || !o.status.success() {
                wrong.push(format!("{fence} {entry}: {}", said(&o)));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test_id(tzs1ohz)]
#[test]
fn a_statute_is_shown_again_after_the_registered_compaction_hook_runs() {
    let w = World::standard();
    let shelf = w.at("shelf");
    std::fs::create_dir_all(&shelf).unwrap();
    std::fs::write(shelf.join("law-rework.txt"), "Rework needs a reason.\n").unwrap();
    let with_shelf = |c: &str| format!("{c} --dir '{}'", shelf.display());
    let hook = with_shelf(w.command("statute-check-hook.sh"));
    let ask = |command: &str, input: Value| {
        let mut child = w.spawn(command);
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes());
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{}", said(&o));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let call = json!({"tool_name": "Bash", "session_id": "s", "tool_input": {"command": "queue rework sp-1"}});
    assert!(ask(&hook, call.clone()).contains("Rework needs a reason."));
    assert!(!ask(&hook, call.clone()).contains("Rework needs a reason."));
    let notice = json!({"hook_event_name": "PostCompact", "session_id": "s"});
    assert_eq!(ask(&with_shelf(&w.compacted), notice), "");
    assert!(ask(&hook, call).contains("Rework needs a reason."));
}

// covers: UC-safety-fences-39
#[test_id(t1fc003)]
#[test]
fn each_fence_refuses_what_it_cannot_read_and_says_why() {
    let w = World::standard();
    let good = w
        .hook_input(
            "dwarf-fence.sh",
            Tool::Agy,
            &Act::Run("ls".into()),
            &w.tree(),
        )
        .1;
    let other_version = good.replace("\"version\":1", "\"version\":2");
    let mut no_input: Value = serde_json::from_str(&good).unwrap();
    no_input.as_object_mut().unwrap().remove("input");
    let no_input = no_input.to_string();
    let mut wrong = Vec::new();
    for (fence, command) in &w.hooks {
        for (command, input, why) in [
            (format!("{command} --call"), "", "empty input"),
            (format!("{command} --call"), "nonsense", "not JSON"),
            (
                format!("{command} --call"),
                other_version.as_str(),
                "saga version 2",
            ),
            (format!("{command} --call"), no_input.as_str(), "no input"),
            (command.clone(), "", "empty input"),
            (command.clone(), r#"{"tool_name":"Bash"}"#, "no tool_input"),
            (
                command.clone(),
                r#"{"tool_name":"Bash","tool_input":{"cmd":"ls"}}"#,
                "no command",
            ),
        ] {
            // The amendment block reads a command only to recognise the ack of a pending one.
            if why == "no command" && *fence == "dwarf-amend-block.sh" {
                continue;
            }
            let o = w.feed(&command, input);
            if o.status.code() != Some(2) || !String::from_utf8_lossy(&o.stderr).contains(why) {
                wrong.push(format!("{fence} {why}: {}", said(&o)));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

fn descendants(pid: u32, out: &mut Vec<u32>) {
    for c in spira_config::bounded::children(pid) {
        descendants(c, out);
        out.push(c);
    }
}

fn is_judge(pid: u32) -> bool {
    spira_config::proc_table::cmdline(pid)
        .is_ok_and(|c| c.split(|b| *b == 0).any(|a| a == b"--judge"))
}

fn signal(pid: u32, sig: i32) {
    // SAFETY: kill takes two integers.
    unsafe { libc::kill(pid as i32, sig) };
}

/// Holds the call's input open so the fence is still judging, ends it, and returns how the hook
/// command ended.
fn killed_while_judging(w: &World, fence: &str, sig: i32) -> Output {
    let (cwd, _, allow) = w.cases(fence);
    let (command, input) = w.hook_input(fence, Tool::Claude, &allow[0], &cwd);
    let mut child = w.spawn(&command);
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    let pid = child.id();
    let mut judges = Vec::new();
    while !judges.iter().any(|&p| is_judge(p)) {
        assert!(
            child.try_wait().unwrap().is_none(),
            "{fence} ended before it judged"
        );
        std::thread::yield_now();
        judges.clear();
        descendants(pid, &mut judges);
    }
    if sig == libc::SIGTERM {
        signal(pid, sig);
    } else {
        judges.iter().for_each(|&p| signal(p, sig));
    }
    drop(stdin);
    child.wait_with_output().unwrap()
}

// covers: UC-safety-fences-39
#[test_id(t1fc004)]
#[test]
fn a_fence_killed_while_it_judges_refuses_the_call_and_the_others_still_judge() {
    let w = World::standard();
    w.amend(false);
    let mut wrong = Vec::new();
    for (fence, _) in &w.hooks {
        for sig in [libc::SIGTERM, libc::SIGKILL] {
            let o = killed_while_judging(&w, fence, sig);
            if !refused(&o) || o.status.signal().is_some() {
                wrong.push(format!("{fence} signal {sig}: {}", said(&o)));
            }
        }
        for (other, _) in w.hooks.iter().filter(|(o, _)| o != fence) {
            let (cwd, refuse, _) = w.cases(other);
            w.amend(*other == "dwarf-amend-block.sh");
            let o = w.judge(other, Tool::Claude, &refuse[0], &cwd);
            if !refused(&o) {
                wrong.push(format!("{other} after {fence}: {}", said(&o)));
            }
            w.amend(false);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: UC-safety-fences-39
#[test_id(t1fc0a5)]
#[test]
fn a_held_session_can_run_every_form_of_the_ack_work_accepts_and_nothing_else() {
    let w = World::standard();
    let fence = "dwarf-amend-block.sh";
    let (cwd, _, _) = w.cases(fence);
    w.amend(true);
    let judge = |c: &str| w.judge(fence, Tool::Claude, &Act::Run(c.to_string()), &cwd);
    let allowed = [
        "work ack am-1f --accept",
        "work ack am-1f --decline why",
        "work ack am-1f --decline \"two words\"",
        "work ack am-1f --decline 'costs $5 and `x`'",
        "work ack am-1f --decline \"a \\$5 \\`x\\` \\\"q\\\"\"",
        "work ack am-1f --decline 'line one\nline two'",
        "work ack am-1f --decline \"line one\nline two\"\n",
        "work ack am-1f --decline it\\'s",
        "  work ack am-1f --accept  ",
        "work ack am-1f --accept 2>&1 | tail -5",
        "work ack --accept am-1f",
        "work ack --decline why am-1f",
        "work ack am-1f --accept >/dev/null 2>&1",
        "work ack am-1f --accept | head -n 3 | cat",
        "work help ack",
        "work help ack 2>&1 | tail -20",
    ];
    let refused_calls = [
        "ls",
        "work ack am-2e --accept",
        "work ack am-1f",
        "work ack am-1f --accept extra",
        "work ack am-1f --decline",
        "work ack am-1f --decline a b",
        "cd /tmp && work ack am-1f --accept",
        "work ack am-1f --accept; echo hi",
        "cd /tmp; work ack am-1f --accept 2>&1 | tail -5",
        "work ack am-1f --accept | sh",
        "work ack am-1f --accept | tail -f x",
        "work ack am-1f --accept > out.txt",
        "work help ack; ls",
        "work help show",
        "work ack am-1f --accept\necho hi",
        "work ack am-1f --decline \"$(echo hi)\"",
        "work ack am-1f --decline \"`echo hi`\"",
        "work ack am-1f --decline $HOME",
        "work ack am-1f --decline 'unclosed",
    ];
    let mut wrong = Vec::new();
    for c in allowed {
        let o = judge(c);
        if refused(&o) || !o.status.success() {
            wrong.push(format!("allow {c:?}: {}", said(&o)));
        }
    }
    for c in refused_calls {
        let o = judge(c);
        if !refused(&o) {
            wrong.push(format!("refuse {c:?}: {}", said(&o)));
        }
    }
    let told = said(&judge("cd /tmp; work ack am-1f --accept 2>&1 | tail -5"));
    if !told.contains("Refused: `work ack`")
        || !told.contains("run exactly `work ack am-1f --accept` alone")
    {
        wrong.push(format!("refusal does not say what to run: {told}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
