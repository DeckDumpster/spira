//! Every mode, run against a recorded world: programs, the unit manager, tmux and events are
//! stood in; the files are real and live in a scratch directory.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use super::conf::{Conf, SESSION_SCOPE};
use super::ports::*;
use super::record::{self, Outcome};
use super::rotate::{rotate, RotateArgs};
use super::status::status;
use super::up::{rotation_unit, up, UpArgs};
use super::{handoff, transcript};

type Hook = Box<dyn Fn(&mut State)>;
type Handler = Box<dyn Fn(&mut State, &str, &Cmd) -> Option<Out>>;

#[derive(Default)]
struct State {
    log: Vec<String>,
    cmds: Vec<(String, Vec<String>, Option<String>)>,
    units: BTreeMap<String, UnitState>,
    scope: Vec<UnitProcess>,
    rotation_ends: bool,
    on_wait_end: Option<Hook>,
    started: Vec<Detached>,
    concierge: Option<ConciergePane>,
    attached: Vec<bool>,
    attach_waits: u32,
    attach_calls: u32,
    old_gone: bool,
    handler: Option<Handler>,
}

#[derive(Clone)]
struct Shared(Rc<RefCell<State>>);

impl Cmds for Shared {
    fn run(&self, cmd: &Cmd) -> Out {
        let prog = cmd
            .program
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let handler = self.0.borrow_mut().handler.take();
        let out = {
            let mut s = self.0.borrow_mut();
            s.log.push(format!("{prog} {}", cmd.args.join(" ")));
            s.cmds
                .push((prog.clone(), cmd.args.clone(), cmd.stdin.clone()));
            handler.as_ref().and_then(|h| h(&mut s, &prog, cmd))
        };
        self.0.borrow_mut().handler = handler;
        out.unwrap_or(Out {
            code: Some(0),
            ..Out::default()
        })
    }
}

impl Sysd for Shared {
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        Ok(self
            .0
            .borrow()
            .units
            .get(unit)
            .copied()
            .unwrap_or(UnitState::Absent))
    }
    fn processes(&self, unit: &str) -> Result<Vec<UnitProcess>, String> {
        assert_eq!(unit, SESSION_SCOPE);
        Ok(self.0.borrow().scope.clone())
    }
    fn wait_end(&self, unit: &str, _max: Duration) -> Result<bool, String> {
        let mut s = self.0.borrow_mut();
        s.log.push(format!("wait {unit}"));
        if let Some(f) = s.on_wait_end.take() {
            f(&mut s);
        }
        Ok(s.rotation_ends)
    }
    fn main_process(&self, _unit: &str) -> Result<MainProcess, String> {
        Ok(MainProcess::Unnamed)
    }
    fn start_detached(&self, unit: &str, spec: &Detached) -> Result<(), String> {
        let mut s = self.0.borrow_mut();
        s.log.push(format!("start-unit {unit}"));
        s.started.push(spec.clone());
        Ok(())
    }
}

impl Panes for Shared {
    fn concierge(&self) -> Result<ConciergePane, String> {
        Ok(self
            .0
            .borrow()
            .concierge
            .clone()
            .unwrap_or(ConciergePane::Live))
    }
    fn session_pane_attached(&self) -> Result<bool, String> {
        let mut s = self.0.borrow_mut();
        Ok(if s.attached.len() > 1 {
            s.attached.remove(0)
        } else {
            s.attached.first().copied().unwrap_or(true)
        })
    }
    fn wait_attached(&self, _max: Duration) -> Result<bool, String> {
        self.0.borrow_mut().attach_waits += 1;
        self.session_pane_attached()
    }
    fn attach_operator(&self, _caller: Option<&str>) -> Result<(), String> {
        self.0.borrow_mut().attach_calls += 1;
        Ok(())
    }
}

impl Events for Shared {
    fn wait_until(&self, _dirs: &[PathBuf], _max: Duration, ready: &dyn Fn() -> bool) -> bool {
        ready()
    }
    fn wait_until_or_exit(
        &self,
        _dirs: &[PathBuf],
        _process: &dyn Fn() -> MainProcess,
        _max: Duration,
        ready: &dyn Fn() -> bool,
    ) -> Waited {
        if ready() {
            Waited::Ready
        } else {
            Waited::TimedOut
        }
    }
    fn pid_gone(&self, pid: u32, _max: Duration) -> bool {
        let mut s = self.0.borrow_mut();
        s.log.push(format!("pid-gone {pid}"));
        s.old_gone
    }
}

#[derive(Default)]
struct Cap {
    out: Vec<String>,
    err: Vec<String>,
}

impl Term for Cap {
    fn out(&mut self, l: &str) {
        self.out.push(l.into());
    }
    fn err(&mut self, l: &str) {
        self.err.push(l.into());
    }
}

impl Cap {
    fn all(&self) -> String {
        [self.out.clone(), self.err.clone()].concat().join("\n")
    }
}

struct Rig {
    _dir: testkit::TempDir,
    conf: Conf,
    world: Shared,
    host: Host,
    term: Cap,
}

const OLD_ID: &str = "old-session-id";
const NEW_ID: &str = "new-session-id";

impl Rig {
    fn new() -> Rig {
        let dir = testkit::TempDir::new("ensure");
        let (run, projects) = (dir.join("run"), dir.join("projects"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(run.join("concierge-session"), format!("{OLD_ID}\n/brain\n")).unwrap();
        let conf = Conf {
            release: dir.join("rel"),
            toml: dir.join("the-config").display().to_string(),
            reboot_marker: run.join("world.reboot-drain"),
            run,
            projects,
            brain: dir.join("brain"),
            mail_dir: dir.join(MAIL),
            overrides: dir.join("overrides"),
            queued_repos: vec!["alpha-repo".into(), "beta-repo".into()],
            dash_session: "dash".into(),
            socket: "sock".into(),
            session: "sess".into(),
            ..Conf::default()
        };
        let world = Shared(Rc::new(RefCell::new(State::default())));
        world.0.borrow_mut().rotation_ends = true;
        world.0.borrow_mut().old_gone = true;
        world.0.borrow_mut().scope = vec![UnitProcess {
            pid: 41,
            comm: "claude".into(),
        }];
        let w = world.clone();
        let host = Host {
            cmds: Box::new(w.clone()),
            sysd: Box::new(w.clone()),
            panes: Box::new(w.clone()),
            events: Box::new(w),
            now_unix: Box::new(|| 1_796_660_455),
        };
        Rig {
            _dir: dir,
            conf,
            world,
            host,
            term: Cap::default(),
        }
    }

    fn handler(&self, f: impl Fn(&mut State, &str, &Cmd) -> Option<Out> + 'static) {
        self.world.0.borrow_mut().handler = Some(Box::new(f));
    }

    fn ctx(&mut self) -> Ctx<'_> {
        Ctx {
            conf: &self.conf,
            host: &self.host,
            term: &mut self.term,
            deadlines: Deadlines::default(),
        }
    }

    fn calls(&self, prog: &str) -> Vec<Vec<String>> {
        self.world
            .0
            .borrow()
            .cmds
            .iter()
            .filter(|c| c.0 == prog)
            .map(|c| c.1.clone())
            .collect()
    }

    fn log(&self) -> Vec<String> {
        self.world.0.borrow().log.clone()
    }

    fn rotate(&mut self, args: RotateArgs) -> i32 {
        rotate(&mut self.ctx(), &args)
    }

    fn up(&mut self, args: UpArgs) -> i32 {
        up(&mut self.ctx(), &args, None)
    }

    fn outcome(&self) -> Option<(Outcome, String)> {
        record::last(&self.conf)
            .and_then(|l| l.ended)
            .map(|(_, o, d)| (o, d))
    }
}

const MAIL: &str = "mail";

fn in_unit() -> RotateArgs {
    RotateArgs {
        in_unit: true,
        ..RotateArgs::default()
    }
}

/// Starts record `id` as concierge.sh does: the session record, and a transcript under projects.
fn session_started(conf: &Conf, id: &str, transcript_rows: &[&str]) {
    std::fs::write(conf.session_record(), format!("{id}\n/brain\n")).unwrap();
    std::fs::write(
        conf.projects.join("p").join(format!("{id}.jsonl")),
        transcript_rows.join("\n"),
    )
    .unwrap();
}

fn said(text: &str) -> String {
    saga_claude::lines::assistant_text(text)
        .trim_end()
        .to_string()
}

/// A world whose fresh start works: concierge.sh start records the new id and, when the
/// transcript is to carry the confirmation, writes it.
fn fresh_start_works(rig: &Rig, confirms: bool) {
    let conf = rig.conf.clone();
    rig.handler(move |_, prog, cmd| {
        if prog != "concierge.sh" {
            return None;
        }
        match cmd.args.first().map(String::as_str) {
            Some("_session-model") => Some(Out {
                code: Some(0),
                stdout: "model-x\n".into(),
                ..Out::default()
            }),
            Some("start") if cmd.args.iter().any(|a| a == "--opening-prompt-file") => {
                let rows = if confirms {
                    vec![said("Handoff confirmed: new session up")]
                } else {
                    vec![]
                };
                session_started(
                    &conf,
                    NEW_ID,
                    &rows.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                None
            }
            _ => None,
        }
    });
}

fn alerts(rig: &Rig) -> Vec<String> {
    rig.world
        .0
        .borrow()
        .cmds
        .iter()
        .filter(|c| c.0 == "mail")
        .map(|c| c.2.clone().unwrap_or_default())
        .collect()
}

fn active(rig: &Rig, unit: &str) {
    rig.world
        .0
        .borrow_mut()
        .units
        .insert(unit.into(), UnitState::Active);
}

// ---- up -------------------------------------------------------------------------------------

// covers: UC-operator-launchers-08
#[test_id(t00u04g)]
#[test]
fn up_does_not_start_the_concierge_until_the_rotations_end_is_delivered() {
    let mut rig = Rig::new();
    active(&rig, &rotation_unit());
    rig.world.0.borrow_mut().on_wait_end = Some(Box::new(|s| s.log.push("rotation-ended".into())));
    assert_eq!(
        rig.up(UpArgs {
            no_attach: true,
            force: false
        }),
        0,
        "{}",
        rig.term.all()
    );
    let log = rig.log();
    let ended = log
        .iter()
        .position(|l| l == "rotation-ended")
        .expect("the rotation's end was waited for");
    let first_cockpit = log
        .iter()
        .position(|l| l.starts_with("cockpit.sh"))
        .expect("the cockpit was healed");
    let first_scope = log
        .iter()
        .position(|l| l.starts_with("concierge.sh"))
        .unwrap();
    assert!(ended < first_cockpit && ended < first_scope, "{log:?}");
    assert!(
        rig.term.all().contains(&rotation_unit()),
        "it says what it waits for: {}",
        rig.term.all()
    );
}

// covers: UC-operator-launchers-08
#[test_id(tvonyeu)]
#[test]
fn up_past_the_rotations_deadline_exits_nonzero_naming_the_rotation_and_starts_nothing() {
    let mut rig = Rig::new();
    active(&rig, &rotation_unit());
    rig.world.0.borrow_mut().rotation_ends = false;
    assert_eq!(rig.up(UpArgs::default()), 1);
    assert!(
        rig.term.err.join("\n").contains(&rotation_unit()),
        "{}",
        rig.term.all()
    );
    assert!(
        rig.calls("cockpit.sh").is_empty() && rig.calls("concierge.sh").is_empty(),
        "{:?}",
        rig.log()
    );
}

// covers: UC-operator-launchers-09
#[test_id(t78z1wd)]
#[test]
fn up_with_no_concierge_pane_exits_nonzero_and_says_why_for_each_case() {
    let cases = [
        (ConciergePane::Live, "did not attach to it"),
        (
            ConciergePane::Dead {
                printed: vec!["boom: no such model".into()],
            },
            "boom: no such model",
        ),
        (ConciergePane::NoSession, "no Concierge tmux session at all"),
    ];
    for (pane, reason) in cases {
        let mut rig = Rig::new();
        rig.world.0.borrow_mut().concierge = Some(pane.clone());
        rig.world.0.borrow_mut().attached = vec![false];
        assert_eq!(
            rig.up(UpArgs {
                no_attach: true,
                force: false
            }),
            1,
            "{pane:?}"
        );
        assert!(
            rig.term.err.join("\n").contains(reason),
            "{pane:?}: {}",
            rig.term.all()
        );
        assert!(
            !rig.term.all().contains("ready"),
            "a cockpit with no Concierge pane is never ready"
        );
        let waited = rig.world.0.borrow().attach_waits;
        assert_eq!(
            waited > 0,
            pane == ConciergePane::Live,
            "the healer's cooldown is waited out as an event only with a live session"
        );
        assert_eq!(rig.world.0.borrow().attach_calls, 0);
    }
}

// covers: UC-operator-launchers-09
#[test_id(t0jogg9)]
#[test]
fn up_frees_the_scope_resumes_a_rebooted_world_and_attaches_the_operator() {
    let mut rig = Rig::new();
    std::fs::write(&rig.conf.reboot_marker, "planned\n").unwrap();
    rig.world.0.borrow_mut().attached = vec![false, true];
    assert_eq!(
        rig.up(UpArgs {
            no_attach: false,
            force: true
        }),
        0,
        "{}",
        rig.term.all()
    );
    let cockpit = rig.calls("cockpit.sh");
    assert_eq!(
        cockpit.last().unwrap(),
        &["--no-attach", "resume", "--force"],
        "{cockpit:?}"
    );
    let log = rig.log();
    let freed = log
        .iter()
        .position(|l| l == "concierge.sh free-scope")
        .expect("the scope is freed");
    assert!(
        freed
            < log
                .iter()
                .position(|l| l.starts_with("cockpit.sh"))
                .unwrap()
    );
    assert_eq!(rig.world.0.borrow().attach_calls, 1);
}

// ---- rotate ---------------------------------------------------------------------------------

// covers: UC-operator-launchers-10
#[test_id(t7vupfh)]
#[test]
fn rotate_refuses_while_round_work_runs_in_the_session_and_names_force() {
    let mut rig = Rig::new();
    rig.world.0.borrow_mut().scope.push(UnitProcess {
        pid: 77,
        comm: "round-vm".into(),
    });
    assert_eq!(rig.rotate(RotateArgs::default()), 1);
    let err = rig.term.err.join("\n");
    assert!(
        err.contains("pid 77") && err.contains("round-vm") && err.contains("--force"),
        "{err}"
    );
    assert!(
        rig.world.0.borrow().started.is_empty(),
        "nothing was started"
    );
    assert!(
        !rig.conf.handoff().exists(),
        "a refused rotation writes nothing"
    );

    let mut rig = Rig::new();
    rig.world.0.borrow_mut().scope.push(UnitProcess {
        pid: 77,
        comm: "round-vm".into(),
    });
    assert_eq!(
        rig.rotate(RotateArgs {
            force: true,
            ..RotateArgs::default()
        }),
        0,
        "{}",
        rig.term.all()
    );
    let started = rig.world.0.borrow().started.clone();
    assert_eq!(started.len(), 1);
    assert!(
        started[0].argv.contains(&"--in-unit".to_string())
            && started[0].argv.contains(&"--force".to_string())
    );
}

// covers: UC-operator-launchers-10
#[test_id(twsc8a0)]
#[test]
fn a_session_that_is_live_outside_its_scope_is_not_rotated_around() {
    let mut rig = Rig::new();
    rig.world.0.borrow_mut().scope.clear();
    assert_eq!(rig.rotate(in_unit()), 1, "{}", rig.term.all());
    let (outcome, why) = rig.outcome().unwrap();
    assert_eq!(outcome, Outcome::Refused);
    assert!(why.contains("holds no claude"), "{why}");
    assert!(rig.conf.session_record().exists());
    let log = rig.log();
    assert!(
        !log.iter().any(|l| l.starts_with("concierge.sh start")),
        "{log:?}"
    );
}

// covers: UC-operator-launchers-10
#[test_id(txbfy5j)]
#[test]
fn rotate_returns_at_once_after_starting_the_rotation_as_a_unit_of_its_own() {
    let mut rig = Rig::new();
    assert_eq!(rig.rotate(RotateArgs::default()), 0, "{}", rig.term.all());
    let log = rig.log();
    assert!(
        log.contains(&format!("start-unit {}", rotation_unit())),
        "{log:?}"
    );
    assert!(
        rig.calls("concierge.sh").is_empty(),
        "the session is stopped from inside the unit, not here"
    );
    assert!(
        rig.conf.handoff().is_file(),
        "the handoff is written before the unit starts"
    );
}

// covers: UC-operator-launchers-10
#[test_id(tz1m1p2)]
#[test]
fn rotate_with_a_failing_handoff_refuses_and_leaves_the_session_running() {
    let mut rig = Rig::new();
    std::fs::write(rig.conf.notes(), "a file where the notes directory belongs").unwrap();
    assert_eq!(rig.rotate(RotateArgs::default()), 1);
    assert!(
        rig.term.err.join("\n").contains("REFUSED"),
        "{}",
        rig.term.all()
    );
    assert!(rig.world.0.borrow().started.is_empty());
    assert!(
        rig.calls("concierge.sh").is_empty(),
        "the session was not stopped"
    );
    assert!(rig.conf.session_record().is_file());
}

// covers: UC-operator-launchers-10
#[test_id(tzl6d7u)]
#[test]
fn rotate_dry_run_writes_the_handoff_and_changes_nothing_else() {
    let mut rig = Rig::new();
    fresh_start_works(&rig, true);
    assert_eq!(
        rig.rotate(RotateArgs {
            dry_run: true,
            ..RotateArgs::default()
        }),
        0,
        "{}",
        rig.term.all()
    );
    assert!(rig.conf.handoff().is_file());
    assert!(rig.world.0.borrow().started.is_empty());
    let changing: Vec<_> = rig
        .calls("concierge.sh")
        .into_iter()
        .filter(|a| a[0] != "_session-model")
        .collect();
    assert!(changing.is_empty(), "{changing:?}");
    assert!(rig.calls(MAIL).is_empty() && rig.calls("cockpit.sh").is_empty());
    assert!(!rig.conf.rotation_records().exists());
    assert_eq!(
        std::fs::read_to_string(rig.conf.session_record()).unwrap(),
        format!("{OLD_ID}\n/brain\n")
    );
    assert!(
        rig.term.all().contains("model-x"),
        "it says which model the new session would carry: {}",
        rig.term.all()
    );
}

// covers: UC-operator-launchers-11
#[test_id(t1code9)]
#[test]
fn the_rotation_archives_the_old_id_and_starts_the_new_session_with_the_opening_prompt_and_the_old_model(
) {
    let mut rig = Rig::new();
    fresh_start_works(&rig, true);
    assert_eq!(rig.rotate(in_unit()), 0, "{}", rig.term.all());
    let archived: Vec<_> = std::fs::read_dir(&rig.conf.run)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("concierge-session.retired.")
        })
        .collect();
    assert_eq!(archived.len(), 1, "the old id is archived once");
    assert_eq!(
        std::fs::read_to_string(archived[0].path()).unwrap(),
        format!("{OLD_ID}\n/brain\n"),
        "and not deleted"
    );
    let start = rig
        .calls("concierge.sh")
        .into_iter()
        .find(|a| a[0] == "start")
        .unwrap();
    let prompt = start
        .iter()
        .position(|a| a == "--opening-prompt-file")
        .map(|i| PathBuf::from(&start[i + 1]))
        .unwrap();
    assert_eq!(prompt, rig.conf.opening_prompt());
    let text = std::fs::read_to_string(&prompt).unwrap();
    assert!(
        text.contains(&rig.conf.handoff().display().to_string())
            && text.contains(transcript::CONFIRMED),
        "{text}"
    );
    assert_eq!(
        start
            .iter()
            .position(|a| a == "--model")
            .map(|i| start[i + 1].as_str()),
        Some("model-x")
    );
    let log = rig.log();
    let at = |needle: &str| {
        log.iter()
            .position(|l| l.starts_with(needle))
            .unwrap_or_else(|| panic!("{needle}: {log:?}"))
    };
    assert!(
        at("concierge.sh stop") < at("pid-gone 41") && at("pid-gone 41") < at("concierge.sh start"),
        "{log:?}"
    );
    assert_eq!(rig.outcome().map(|o| o.0), Some(Outcome::Confirmed));
    assert!(alerts(&rig).is_empty(), "routine steps alert no one");
    assert!(
        rig.calls("cockpit.sh")
            .iter()
            .any(|a| a[0] == "--no-attach"),
        "the cockpit is relaunched by the rotation itself"
    );
}

// covers: UC-operator-launchers-11
#[test_id(tkph13x)]
#[test]
fn nothing_is_typed_into_a_pane_whatever_the_rotation_does() {
    for confirms in [true, false] {
        let mut rig = Rig::new();
        fresh_start_works(&rig, confirms);
        rig.rotate(in_unit());
        let typed: Vec<_> = rig
            .world
            .0
            .borrow()
            .cmds
            .iter()
            .filter(|c| c.1.iter().any(|a| a == "wake" || a == "send-keys"))
            .cloned()
            .collect();
        assert!(typed.is_empty(), "{typed:?}");
    }
}

// covers: UC-operator-launchers-11
#[test_id(t511n9j)]
#[test]
fn a_failed_fresh_start_is_recorded_failed_alerts_the_operator_and_resumes_the_old_session() {
    let mut rig = Rig::new();
    rig.handler(|_, prog, cmd| {
        (prog == "concierge.sh" && cmd.args.iter().any(|a| a == "--opening-prompt-file")).then(
            || Out {
                code: Some(1),
                stderr: "Text file busy".into(),
                ..Out::default()
            },
        )
    });
    assert_eq!(rig.rotate(in_unit()), 1);
    let (outcome, detail) = rig.outcome().expect("the rotation is recorded");
    assert_eq!(outcome, Outcome::Failed);
    assert!(detail.contains("Text file busy"), "{detail}");
    assert_eq!(
        std::fs::read_to_string(rig.conf.session_record()).unwrap(),
        format!("{OLD_ID}\n/brain\n"),
        "the old id is back"
    );
    let resumed: Vec<_> = rig
        .calls("concierge.sh")
        .into_iter()
        .filter(|a| a == &["start"])
        .collect();
    assert_eq!(
        resumed.len(),
        1,
        "the operator is not left without a session"
    );
    let mail = alerts(&rig);
    assert_eq!(mail.len(), 1, "{mail:?}");
    assert!(mail[0].contains("no rotation happened"), "{mail:?}");
    assert!(
        !rig.term.all().contains("confirmed its handoff"),
        "a resumed old session is never reported as a rotation"
    );
}

// covers: UC-operator-launchers-11
#[test_id(tgbk41p)]
#[test]
fn an_unconfirmed_handoff_alerts_the_operator_and_is_recorded() {
    let mut rig = Rig::new();
    fresh_start_works(&rig, false);
    assert_eq!(rig.rotate(in_unit()), 1);
    assert_eq!(rig.outcome().map(|o| o.0), Some(Outcome::Unconfirmed));
    assert_eq!(alerts(&rig).len(), 1);
}

// covers: UC-operator-launchers-11
#[test_id(t0ol1fe)]
#[test]
fn an_old_session_that_outlives_its_deadline_is_never_followed_by_a_second_start() {
    let mut rig = Rig::new();
    fresh_start_works(&rig, true);
    rig.world.0.borrow_mut().old_gone = false;
    assert_eq!(rig.rotate(in_unit()), 1);
    assert!(!rig.calls("concierge.sh").iter().any(|a| a[0] == "start"));
    assert_eq!(rig.outcome().map(|o| o.0), Some(Outcome::Failed));
    assert_eq!(
        std::fs::read_to_string(rig.conf.session_record()).unwrap(),
        format!("{OLD_ID}\n/brain\n")
    );
    assert_eq!(alerts(&rig).len(), 1);
}

// ---- status ---------------------------------------------------------------------------------

// covers: UC-operator-launchers-12
#[test_id(tznd3bs)]
#[test]
fn status_names_the_release_the_scope_and_the_last_rotation_and_changes_nothing() {
    let mut rig = Rig::new();
    fresh_start_works(&rig, true);
    rig.rotate(in_unit());
    rig.world.0.borrow_mut().cmds.clear();
    rig.world
        .0
        .borrow_mut()
        .units
        .insert(SESSION_SCOPE.into(), UnitState::Active);
    rig.world.0.borrow_mut().scope = vec![UnitProcess {
        pid: 9,
        comm: "conmon".into(),
    }];
    rig.world.0.borrow_mut().concierge = Some(ConciergePane::Dead {
        printed: vec!["last words".into()],
    });
    let before = std::fs::read_to_string(rig.conf.rotation_records()).unwrap();
    rig.term = Cap::default();
    assert_eq!(status(&mut rig.ctx()), 0);
    let all = rig.term.all();
    assert!(
        all.contains(&rig.conf.release.display().to_string()),
        "{all}"
    );
    assert!(
        all.contains("HELD by a dead session") && all.contains("pid 9  conmon"),
        "{all}"
    );
    assert!(
        all.contains("last words")
            && all.contains("confirmed")
            && all.contains("2026-12-07T16:20:55Z"),
        "{all}"
    );
    assert_eq!(
        std::fs::read_to_string(rig.conf.rotation_records()).unwrap(),
        before
    );
    let changing: Vec<_> = rig
        .world
        .0
        .borrow()
        .cmds
        .iter()
        .filter(|c| !matches!(c.1.first().map(String::as_str), Some("status")))
        .cloned()
        .collect();
    assert!(changing.is_empty(), "{changing:?}");
}

// ---- the handoff ----------------------------------------------------------------------------

// covers: UC-operator-launchers-12
#[test_id(tglrg81)]
#[test]
fn the_handoff_lists_each_configured_repository_and_no_name_that_is_not_configured() {
    let mut rig = Rig::new();
    rig.conf.forge_repo = "someowner/gamma-forge".into();
    rig.handler(
        |_, prog, cmd| match (prog, cmd.args.first().map(String::as_str)) {
            ("queue", Some("round")) => Some(Out {
                code: Some(0),
                stdout: format!(
                    "round=r1\nphase=p\nnoise\nrepo-asked={}\n",
                    cmd.args.last().unwrap()
                ),
                ..Out::default()
            }),
            ("gh", _) => Some(Out {
                code: Some(0),
                stdout: r#"[{"number":7,"title":"a pull"}]"#.into(),
                ..Out::default()
            }),
            _ => None,
        },
    );
    let text = handoff::render(&rig.ctx());
    for name in ["alpha-repo", "beta-repo", "someowner/gamma-forge"] {
        assert!(text.contains(name), "{name} missing:\n{text}");
    }
    for stranger in ["remarkable", "dumpstar", "DeckDumpster", "pokedumpster"] {
        assert!(
            !text.contains(stranger),
            "{stranger} is in no config:\n{text}"
        );
    }
    assert!(
        !text.contains("noise"),
        "only the round's own keys are carried"
    );
}

// covers: UC-operator-launchers-11
#[test_id(tn2m10y)]
#[test]
fn a_session_that_will_not_stop_alerts_the_operator_and_starts_nothing() {
    let mut rig = Rig::new();
    rig.handler(|_, prog, cmd| {
        (prog == "concierge.sh" && cmd.args.first().map(String::as_str) == Some("stop")).then(
            || Out {
                code: Some(1),
                stderr: "no server".into(),
                ..Out::default()
            },
        )
    });
    assert_eq!(rig.rotate(in_unit()), 1);
    assert_eq!(rig.outcome().map(|o| o.0), Some(Outcome::Refused));
    assert_eq!(alerts(&rig).len(), 1);
    assert!(!rig.calls("concierge.sh").iter().any(|a| a[0] == "start"));
}

// covers: UC-operator-launchers-11
#[test_id(t9xqtht)]
#[test]
fn an_old_session_that_cannot_be_resumed_is_said_so_in_the_alert() {
    let mut rig = Rig::new();
    rig.handler(|_, prog, cmd| {
        (prog == "concierge.sh" && cmd.args.first().map(String::as_str) == Some("start")).then(
            || Out {
                code: Some(1),
                stderr: "boom".into(),
                ..Out::default()
            },
        )
    });
    assert_eq!(rig.rotate(in_unit()), 1);
    let mail = alerts(&rig);
    assert!(mail[0].contains("could NOT be resumed"), "{mail:?}");
}
