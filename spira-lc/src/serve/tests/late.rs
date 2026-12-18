use super::*;

use std::sync::mpsc;

/// Parks the thread that reaches `step` until released, having said it arrived.
struct Gate {
    step: &'static str,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Gate {
    fn pass(&self, step: &str) {
        if step == self.step {
            let _ = self.entered.send(());
            let _ = self.release.lock().unwrap().recv();
        }
    }
}

/// The shared content double, parked at its gate; a write answers the id a create would.
struct HeldContent(Arc<Gate>, super::Content);

impl crate::composed::Content for HeldContent {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        self.1.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.1.write(args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        self.0.pass("mutate");
        self.1.write_stdin(args, stdin).map(|_| "sp-new1\n".into())
    }
    fn mutate(
        &self,
        m: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        self.write_stdin(&m.argv, m.body.as_deref())
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.1.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.1.ask_label()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.1.registry()
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        self.0.pass("policy");
        self.1.policy()
    }
}

struct HeldMachine(Arc<Gate>);

impl Machine for HeldMachine {
    fn call(&mut self, _: &[String]) -> (i32, String) {
        self.0.pass("lifecycle");
        (0, String::new())
    }
}

/// `argv` served with `step` held past the request's deadline: the phases open at the cut, and
/// the line the abandoned work reported once released.
fn held_past_the_deadline(
    step: &'static str,
    argv: &[&str],
    stdin: Option<&str>,
) -> (Vec<&'static str>, String) {
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        step,
        entered,
        release: Mutex::new(release_rx),
    });
    let work: super::super::Work = Arc::new(move |req| {
        let world = World::new();
        let (mut m, mut bd) = (HeldMachine(Arc::clone(&gate)), &world);
        super::super::answer(
            req,
            &mut m,
            &mut bd,
            &HeldContent(Arc::clone(&gate), super::Content::default()),
            &|| Err("no run dir here".to_string()),
            crate::control::served::process().now(),
        )
    });
    let deadlines = super::super::Deadlines::of(Duration::from_millis(20));
    let door = super::super::Door {
        ledger: super::super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines,
        task_reads: None,
        host: crate::control::served::process(),
    };
    let req = super::super::Request {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        stdin: stdin.map(String::from),
        caller: Default::default(),
        task: None,
        request_id: None,
        because: None,
    };
    let lines = super::super::capture_late_lines();
    super::super::DEADLINE_HOLD.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the work reaches the held step")
        }));
    });
    let now = std::time::Instant::now();
    let called = super::super::call_request(
        req,
        super::super::Peer {
            pid: None,
            uid: None,
        },
        &door,
        now,
        now,
    );
    assert!(
        called.cut_at.is_some(),
        "the held request is cut at its deadline"
    );
    let open = called.cut_steps.iter().map(|(name, _)| *name).collect();
    release.send(()).unwrap();
    (
        open,
        lines
            .recv_timeout(Duration::from_secs(5))
            .expect("the abandoned work reports that it finished"),
    )
}

fn assert_names(
    step: &'static str,
    argv: &[&str],
    stdin: Option<&str>,
    who: &str,
    at_cut: &[&str],
    finished: &[&str],
) {
    let (open, line) = held_past_the_deadline(step, argv, stdin);
    assert_eq!(
        open, at_cut,
        "{step}: the phases open at the cut, outermost first"
    );
    assert!(
        line.starts_with(&format!("spira-lc serve: {who} finished ")),
        "{step}: {line}"
    );
    for phase in finished {
        assert!(
            line.contains(&format!(" {phase}_us=")),
            "{step}: {phase} is not named: {line}"
        );
    }
}

#[test_id(t08urkc)]
#[test]
fn a_note_held_in_its_policy_load_is_named_by_the_cut_and_the_finished_line() {
    let _env = testkit::env_read();
    assert_names(
        "policy",
        &["content", "note", "sp-a", "--stdin", "--writer", "bead.sh"],
        Some("a note"),
        "content note sp-a",
        &["content_guard", "policy_load"],
        &[
            "content_guard",
            "policy_load",
            "content_mutate",
            "content_after",
        ],
    );
}

#[test_id(tzg6ir3)]
#[test]
fn a_write_held_in_its_mutation_is_named_by_the_cut_and_the_finished_line() {
    let _env = testkit::env_read();
    assert_names(
        "mutate",
        &["content", "label", "add", "sp-a", "x"],
        None,
        "content label-add sp-a",
        &["content_mutate"],
        &["content_guard", "content_mutate", "content_after"],
    );
}

#[test_id(tvxt8vp)]
#[test]
fn a_create_held_in_a_lifecycle_call_is_named_without_its_title() {
    let _env = testkit::env_read();
    assert_names(
        "lifecycle",
        &[
            "content",
            "create",
            "secret-title",
            "--type",
            "task",
            "--silent",
        ],
        None,
        "content create",
        &["content_after", "lifecycle_call"],
        &["lifecycle_call", "content_after"],
    );
}

#[test_id(teo6jc4)]
#[test]
fn the_finished_line_names_a_bead_only_where_the_subverb_takes_one() {
    let _env = testkit::env_read();
    let who = |a: &[&str]| {
        super::super::late_name(
            "content",
            &a.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        who(&["content", "show", "--json", "sp-a.1"]),
        "content show sp-a.1"
    );
    assert_eq!(
        who(&["content", "state", "sp-a", "branch"]),
        "content state sp-a"
    );
    assert_eq!(
        who(&["content", "comments", "sp-a"]),
        "content comments sp-a"
    );
    assert_eq!(
        who(&["content", "comments", "list", "sp-a"]),
        "content comments-list sp-a"
    );
    assert_eq!(
        who(&["content", "dep", "add", "sp-a", "sp-b"]),
        "content dep-add sp-a"
    );
    assert_eq!(
        who(&["content", "comments", "add", "sp-a", "free text"]),
        "content comments-add sp-a"
    );
    assert_eq!(
        who(&["content", "kv", "set", "some-key", "value"]),
        "content kv-set"
    );
    assert_eq!(
        who(&["content", "remember", "--key", "some-key"]),
        "content remember"
    );
    assert_eq!(
        who(&["content", "note", "two words\nand a line"]),
        "content note"
    );
    assert_eq!(
        super::super::late_name("publish-section", &["publish-section".to_string()]),
        "publish-section"
    );
}
