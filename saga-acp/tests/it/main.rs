//! The shipped program on a stand-in agent: what only real processes can show.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use saga::{Body, Entry, Outcome, Told2Agent};
use saga_acp::HARNESS_EXIT;
use spira_test_id::test_id;
use testkit::TempDir;

struct World {
    dir: TempDir,
    args: Vec<String>,
}

impl World {
    fn new() -> World {
        let dir = TempDir::new("saga-acp");
        std::fs::create_dir_all(dir.join("tree")).unwrap();
        std::fs::create_dir_all(dir.join("mail/dwarf-sp-x/cur")).unwrap();
        std::fs::create_dir_all(dir.join("mail/dwarf-sp-x/new")).unwrap();
        std::fs::write(dir.join("task"), "work").unwrap();
        World {
            dir,
            args: Vec::new(),
        }
    }

    fn fence(mut self, command: &str) -> World {
        self.args.extend(["--fence".into(), command.into()]);
        self
    }

    fn spawn(&self, behaviour: &str, command: &str) -> std::process::Child {
        let stand_in: PathBuf = testkit::manifest_dir().join("tests/fixtures/stand-in-acp.py");
        // The stand-in says nothing while a command runs, so only the case about silence may
        // hold it to a lease a loaded host can outlast.
        let silence = if behaviour == "silent" { "2" } else { "60" };
        Command::new(testkit::bin_exe("saga-adapter"))
            .args(["acp", "--ask-mode", "ask", "--silence-secs", silence])
            .args([
                "--work-mail",
                &self.dir.join("work-mail").display().to_string(),
            ])
            .args(&self.args)
            .args(["--", "python3", "-I"])
            .arg(stand_in)
            .args([behaviour, command])
            .current_dir(self.dir.join("tree"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .env("HOME", self.dir.path())
            .env("SPIRA_MAIL", self.dir.join("mail"))
            .env("BEAD_ID", "sp-x")
            .stdin(std::fs::File::open(self.dir.join("task")).unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn run(&self, behaviour: &str, command: &str) -> (Output, Vec<Entry>) {
        read(self.spawn(behaviour, command).wait_with_output().unwrap())
    }
}

fn read(out: Output) -> (Output, Vec<Entry>) {
    let saga = saga::entries(&out.stdout, "").expect("a readable saga");
    (out, saga)
}

fn ended(saga: &[Entry]) -> Option<(Outcome, String)> {
    saga.iter().find_map(|e| match &e.body {
        Body::CallEnded {
            outcome, output, ..
        } => Some((*outcome, output.value().cloned().unwrap_or_default())),
        _ => None,
    })
}

// covers: UC-safety-fences-39
#[test_id(tacpx01)]
#[test]
fn a_fence_killed_while_it_judges_leaves_the_call_unrun() {
    let w = World::new();
    let pid = w.dir.join("fence.pid");
    let script = w.dir.join("fence.sh");
    std::fs::write(
        &script,
        format!(
            "echo $$ > {0}.tmp && mv {0}.tmp {0}\nsleep 20\n",
            pid.display()
        ),
    )
    .unwrap();
    let w = w.fence(&format!("bash {}", script.display()));
    let child = w.spawn("asks", "touch ran");
    for _ in 0..2000 {
        if pid.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(pid.exists(), "the fence never ran");
    let fence: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: the fence this test started, still sleeping.
    unsafe { libc::kill(fence, libc::SIGKILL) };
    let (out, saga) = read(child.wait_with_output().unwrap());
    assert!(out.status.success(), "{out:?}");
    assert!(!w.dir.join("tree/ran").exists(), "the command ran");
    assert_eq!(ended(&saga).map(|e| e.0), Some(Outcome::Refused));
    assert!(saga.iter().any(|e| matches!(
        e.body,
        Body::FromSpira {
            kind: Told2Agent::Refusal,
            ..
        }
    )));
}

// covers: UC-safety-fences-39
#[test_id(tacpx02)]
#[test]
fn a_command_runs_when_every_fence_allows_and_not_when_one_cannot_start() {
    let w = World::new().fence("true");
    w.run("asks", "touch ran");
    assert!(w.dir.join("tree/ran").exists());
    let w = World::new().fence("true").fence("no-such-fence");
    w.run("asks", "touch ran");
    assert!(!w.dir.join("tree/ran").exists());
}

// covers: UC-safety-fences-39
#[test_id(tacpx03)]
#[test]
fn a_tool_that_dies_hangs_or_talks_nonsense_ends_as_the_harness_failure() {
    for behaviour in ["exits", "silent", "nonsense"] {
        let (out, _) = World::new().run(behaviour, "");
        assert_eq!(
            out.status.code(),
            Some(i32::from(HARNESS_EXIT)),
            "{behaviour}"
        );
    }
}

// covers: UC-operator-channel-12
#[test_id(tacpx04)]
#[test]
fn mail_to_a_live_session_arrives_on_the_agents_next_work_command() {
    let w = World::new();
    std::fs::write(
        w.dir.join("mail/dwarf-sp-x/new/1"),
        "From: Operator\nSubject: s\n\nAlso the empty case.",
    )
    .unwrap();
    let work = testkit::bin_exe("work").display().to_string();
    // The agent waits for the hand-over before it runs `work`, as a long turn would.
    // The wait ends inside the lease, so mail never handed over fails on what was printed.
    let command = format!(
        "until ls \"$WORK_MAIL_DIR\"/*.msg >/dev/null 2>&1 || [ $SECONDS -ge 30 ]; \
         do sleep 0.05; done; '{work}' help"
    );
    let (out, saga) = w.run("works", &command);
    assert!(out.status.success(), "{out:?}");
    let (_, printed) = ended(&saga).expect("the command ended");
    assert!(
        printed.contains("Also the empty case."),
        "the mail did not reach `work`: {printed}"
    );
    let mail: Vec<&Entry> = saga
        .iter()
        .filter(|e| {
            matches!(
                e.body,
                Body::FromSpira {
                    kind: Told2Agent::Mail,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(mail.len(), 1, "told once: {saga:?}");
}

#[test_id(tsi0005)]
#[test]
fn the_saga_and_the_sessions_commits_name_the_declared_tool() {
    let mut w = World::new();
    w.args.extend(["--tool".into(), "declared".into()]);
    let (out, saga) = w.run("works", "true");
    assert!(out.status.success(), "{out:?}");
    let Some(Body::SessionOpened { tool, model, .. }) = saga.first().map(|e| &e.body) else {
        panic!("{saga:?}");
    };
    assert_eq!(tool, "declared");
    let left = std::fs::read_to_string(w.dir.join("work-mail/spira-ran")).unwrap();
    assert_eq!(left, saga::ran(tool, model.value().map(String::as_str)));
}
