//! `scheduler status|halt|resume` on the runtime's control socket. Status is the engine's own
//! picture as of its last turn, one JSON document; halt and resume are journaled events.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use runtime::engine::{LastOutcome, SchedulerStatus, StatusBoard};
use runtime::ports::Clock;
use runtime::{
    EventKind, Look, RuntimeError, HALT_STREAM, LOOK_STREAM, SCHEDULER_HALTED, SCHEDULER_RESUMED,
};

/// Bumped when a field changes meaning or goes away.
pub const SCHEMA: u64 = 1;

pub type SubmitFn = Arc<dyn Fn(&str, &str, EventKind) -> Result<(), String> + Send + Sync>;

/// What a task waits on outside the scheduler, decoded from its carried body: `None` for a task
/// with no waits reader.
pub type Waits = fn(&str, &str) -> Option<Vec<runtime::engine::Wait>>;

/// A control verb the deciders answer: `None` leaves the request to the host's own verbs.
pub type Verb = Arc<dyn Fn(&StatusBoard, &[&str]) -> Option<runtime::Result<String>> + Send + Sync>;

/// What a re-pin holds and answers on the control socket.
pub trait Repinning: Send + Sync {
    fn document(&self) -> serde_json::Value;
    fn request(&self, key: &str) -> Result<serde_json::Value, String>;
    fn held(&self, key: &str) -> Option<String>;
}

fn task_row(t: &runtime::engine::TaskStatus, waits: Waits) -> serde_json::Value {
    let mut row = serde_json::json!({
        "name": t.name,
        "mode": t.mode.as_str(),
        "plane": t.plane.as_str(),
        "effects": t.effects.iter().map(|(name, plane)| serde_json::json!({ "name": name, "plane": plane.as_str() })).collect::<Vec<_>>(),
        "state": t.state.as_ref().map(|c| serde_json::json!({ "stream": c.stream, "tag": c.tag, "body_len": c.body_len })),
        "last_fired_at": t.last_fired_at,
        "last_due_at": t.last_due_at,
        "lag_ms": t.lag_ms,
        "next_due_at": t.next_due_at,
        "observed_at": t.observed_at,
        "last_outcome": t.last_outcome.map(|o| match o {
            LastOutcome::Succeeded => "succeeded",
            LastOutcome::Failed => "failed",
            LastOutcome::TimedOut => "timed_out",
            LastOutcome::Deferred => "deferred",
            LastOutcome::Quiet => "quiet",
        }),
        "last_failure": t.last_failure.as_ref().map(|f| serde_json::json!({ "effect": f.effect, "detail": f.detail, "at": f.at })),
        "last_commands": t.last_commands,
        "in_flight": t.in_flight,
        "waits": waits(&t.name, t.state.as_ref().map_or("", |c| c.body.as_str())),
    });
    if let (Some(run), Some(row)) = (&t.facts_unavailable, row.as_object_mut()) {
        row.insert("facts_unavailable".into(), serde_json::json!(run));
    }
    row
}

pub fn document(s: &SchedulerStatus, waits: Waits) -> serde_json::Value {
    let tasks: Vec<_> = s.tasks.iter().map(|t| task_row(t, waits)).collect();
    let classes: Vec<_> = s
        .classes
        .iter()
        .map(|c| serde_json::json!({ "class": c.class, "depth": c.depth, "refusals": c.refusals }))
        .collect();
    let checks: Vec<_> = s
        .checks
        .iter()
        .map(|c| serde_json::json!({ "name": c.name, "last_run_at": c.last_run_at, "outcome": c.outcome, "next_due_at": c.next_due_at }))
        .collect();
    serde_json::json!({ "schema": SCHEMA, "at": s.at, "passed_at": s.passed_at, "halted": s.halted, "held": s.held, "store_views": s.store_views, "tasks": tasks, "checks": checks, "classes": classes })
}

/// [`document`] with only the rows of `names`, and no class rows.
fn tasks_document(s: &SchedulerStatus, names: &[&str], waits: Waits) -> serde_json::Value {
    let tasks: Vec<_> = s
        .tasks
        .iter()
        .filter(|t| names.contains(&t.name.as_str()))
        .map(|t| task_row(t, waits))
        .collect();
    serde_json::json!({ "schema": SCHEMA, "at": s.at, "passed_at": s.passed_at, "halted": s.halted, "held": s.held, "tasks": tasks })
}

/// What began each task's runs over the last `secs` seconds, and how much of that the record holds.
fn firings_document(secs: u64, f: &runtime::firings::Firings) -> serde_json::Value {
    let tasks: Vec<_> = f
        .tasks
        .iter()
        .map(|(name, t)| {
            let by_detail: Vec<_> = t.by_detail.iter().map(|((kind, detail), n)| serde_json::json!({ "kind": kind, "detail": detail, "runs": n })).collect();
            serde_json::json!({ "name": name, "runs": t.total, "by_kind": t.by_kind, "by_detail": by_detail })
        })
        .collect();
    serde_json::json!({ "schema": SCHEMA, "since_secs": secs, "held_secs": f.held_ms / 1000, "tasks": tasks })
}

/// The programs the scheduler hosts, each with its kind and the state it was last seen in.
pub fn programs_document(rows: &[crate::programs::Row], observed_at: u64) -> serde_json::Value {
    use crate::programs::State;
    rows.iter()
        .map(|r| {
            let (state, requests, how, since) = match &r.state {
                State::Waiting => ("waiting", 0, None, None),
                State::Running(n) => ("running", *n, None, None),
                State::Stopped(s) => ("stopped", 0, Some(s.how.as_str()), Some(s.at_ms)),
            };
            serde_json::json!({ "name": r.program, "kind": r.kind, "state": state, "requests": requests, "how": how, "since": since, "observed_at": observed_at })
        })
        .collect()
}

pub struct Control {
    pub board: Arc<StatusBoard>,
    /// Journals one event; the host's submission channel.
    pub submit: SubmitFn,
    pub clock: Arc<dyn Clock>,
    repin: Option<Arc<dyn Repinning>>,
    waits: Waits,
    verbs: Vec<Verb>,
    forge_catchup: Option<Arc<crate::sources::forge_catchup::CatchUpStatus>>,
    programs: Option<Arc<crate::programs::Hosted>>,
    seq: AtomicU64,
}

impl Control {
    pub fn new(board: Arc<StatusBoard>, submit: SubmitFn, clock: Arc<dyn Clock>) -> Self {
        Control {
            board,
            submit,
            clock,
            repin: None,
            waits: |_, _| None,
            verbs: Vec::new(),
            forge_catchup: None,
            programs: None,
            seq: AtomicU64::new(0),
        }
    }

    pub fn with_repin(mut self, repin: Arc<dyn Repinning>) -> Self {
        self.repin = Some(repin);
        self
    }

    pub fn with_waits(mut self, waits: Waits) -> Self {
        self.waits = waits;
        self
    }

    /// Adds the verbs a decider answers on this socket, asked before the host's own refusal.
    pub fn with_verb(mut self, verb: Verb) -> Self {
        self.verbs.push(verb);
        self
    }

    pub fn with_forge_catchup(
        mut self,
        status: Arc<crate::sources::forge_catchup::CatchUpStatus>,
    ) -> Self {
        self.forge_catchup = Some(status);
        self
    }

    pub fn with_programs(mut self, programs: Option<Arc<crate::programs::Hosted>>) -> Self {
        self.programs = programs;
        self
    }

    fn programs_rows(&self) -> serde_json::Value {
        let rows = self.programs.as_ref().map(|p| p.rows()).unwrap_or_default();
        programs_document(&rows, self.clock.now_ms())
    }

    pub fn respond(&self, argv: &[String]) -> runtime::Result<String> {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        match argv.as_slice() {
            ["scheduler", "status"] => {
                let s = self
                    .board
                    .get()
                    .ok_or_else(|| RuntimeError::new("cannot tell: no turn has run yet"))?;
                let mut doc = document(&s, self.waits);
                if let Some(r) = &self.repin {
                    doc["repin"] = r.document();
                }
                if let Some(c) = &self.forge_catchup {
                    doc["forge_catchup"] = c.document();
                }
                doc["programs"] = self.programs_rows();
                Ok(doc.to_string())
            }
            ["scheduler", "programs"] => Ok(self.programs_rows().to_string()),
            ["scheduler", "firings", secs] => {
                let secs: u64 = secs.parse().map_err(|_| {
                    RuntimeError::refused(format!("{secs:?} is not a number of seconds"))
                })?;
                let f = self
                    .board
                    .firings(secs.saturating_mul(1000), self.clock.now_ms());
                Ok(firings_document(secs, &f).to_string())
            }
            ["scheduler", "tasks", names @ ..] => {
                let mut doc = self
                    .board
                    .with(|s| tasks_document(s, names, self.waits))
                    .ok_or_else(|| RuntimeError::new("cannot tell: no turn has run yet"))?;
                if let Some(r) = &self.repin {
                    doc["repin"] = r.document();
                }
                Ok(doc.to_string())
            }
            ["scheduler", "repin", key] => {
                let r = self
                    .repin
                    .as_ref()
                    .ok_or_else(|| RuntimeError::refused("this scheduler re-pins nothing"))?;
                let answer = r.request(key).map_err(RuntimeError::refused)?;
                // A pinned key told unchanged needs its turn too: the tasks that read it are woken.
                if answer["state"] == "pending"
                    || (answer["state"] == "unchanged" && r.held(key).is_some())
                {
                    let id = format!(
                        "{}/{}/{}/{key}",
                        crate::repin::WANTED,
                        self.clock.now_ms(),
                        self.seq.fetch_add(1, Ordering::SeqCst)
                    );
                    (self.submit)(
                        &id,
                        crate::repin::STREAM,
                        EventKind::new(crate::repin::WANTED, key),
                    )
                    .map_err(RuntimeError::new)?;
                }
                Ok(answer.to_string())
            }
            ["scheduler", "running", key] => {
                let r = self
                    .repin
                    .as_ref()
                    .ok_or_else(|| RuntimeError::refused("this scheduler re-pins nothing"))?;
                r.held(key).ok_or_else(|| {
                    RuntimeError::refused(format!("{key} is not a key the scheduler pins per task"))
                })
            }
            ["scheduler", "state", task] => {
                let no_state = || RuntimeError::refused(format!("{task} carries no state yet"));
                let row = self
                    .board
                    .with(|s| {
                        s.tasks
                            .iter()
                            .find(|t| t.name == *task)
                            .map(|t| t.state.as_ref().map(|c| c.body.clone()))
                    })
                    .ok_or_else(no_state)?;
                row.ok_or_else(|| RuntimeError::refused(format!("no task {task}")))?
                    .ok_or_else(no_state)
            }
            ["scheduler", "look", args @ ..] => self.look(args),
            ["scheduler", "halt", reason @ ..] => self.gate(SCHEDULER_HALTED, &reason.join(" ")),
            ["scheduler", "resume"] => self.gate(SCHEDULER_RESUMED, ""),
            _ => {
                if let Some(answer) = self.verbs.iter().find_map(|v| v(&self.board, &argv)) {
                    return answer;
                }
                Err(RuntimeError::refused(format!("unknown request {argv:?} (scheduler status|halt [reason]|resume|programs|look (--task <name>|--all) --actor <who> --reason <why>|firings <secs>|repin <key>|running <key>|bound|holds|uncalled|fleet|state <task>|tasks <name>…)")))
            }
        }
    }

    fn look(&self, args: &[&str]) -> runtime::Result<String> {
        let (mut task, mut all, mut actor, mut reason) = (None, false, None, None);
        let mut it = args.iter();
        while let Some(&arg) = it.next() {
            let mut value = |flag: &str| {
                it.next().map(|v| v.to_string()).ok_or_else(|| {
                    RuntimeError::refused(format!(
                        "{flag} takes a value: scheduler look {flag} <value>"
                    ))
                })
            };
            match arg {
                "--all" => all = true,
                "--task" => task = Some(value(arg)?),
                "--actor" => actor = Some(value(arg)?),
                "--reason" => reason = Some(value(arg)?),
                bare if !bare.starts_with("--") => return Err(RuntimeError::refused(format!("{bare:?} is a bare word; name it: --task {bare}"))),
                flag => return Err(RuntimeError::refused(format!("unknown flag {flag}; scheduler look takes --task <name> or --all, with --actor and --reason"))),
            }
        }
        let given = |v: Option<String>, flag: &str| {
            v.filter(|v| !v.trim().is_empty()).ok_or_else(|| {
                RuntimeError::refused(format!(
                    "a look needs {flag} <text>: who looked and why is recorded with the run"
                ))
            })
        };
        let (actor, reason) = (given(actor, "--actor")?, given(reason, "--reason")?);
        if task.is_some() == all {
            return Err(RuntimeError::refused(
                "a look names exactly one of --task <name> or --all",
            ));
        }
        if let Some(name) = &task {
            let known = self
                .board
                .with(|s| s.tasks.iter().map(|t| t.name.clone()).collect::<Vec<_>>())
                .ok_or_else(|| RuntimeError::new("cannot tell: no turn has run yet"))?;
            if !known.contains(name) {
                return Err(RuntimeError::refused(format!(
                    "no task {name}; the tasks are: {}",
                    known.join(", ")
                )));
            }
        }
        let id = format!(
            "{}/{}/{}",
            runtime::SCHEDULER_LOOK,
            self.clock.now_ms(),
            self.seq.fetch_add(1, Ordering::SeqCst)
        );
        (self.submit)(
            &id,
            LOOK_STREAM,
            Look {
                task: task.clone(),
                actor,
                reason,
            }
            .kind(),
        )
        .map_err(RuntimeError::new)?;
        Ok(format!("{} {id}", runtime::SCHEDULER_LOOK))
    }

    fn gate(&self, tag: &str, reason: &str) -> runtime::Result<String> {
        let id = format!(
            "{tag}/{}/{}",
            self.clock.now_ms(),
            self.seq.fetch_add(1, Ordering::SeqCst)
        );
        (self.submit)(&id, HALT_STREAM, EventKind::new(tag, reason)).map_err(RuntimeError::new)?;
        Ok(format!("{tag} {id}"))
    }
}

/// The control socket's submit: one `Submit` on the host's channel, answered once the host has
/// queued it or refused it.
pub fn control_submit(tx: tokio::sync::mpsc::Sender<runtime::host::Submit>) -> SubmitFn {
    Arc::new(move |id: &str, stream: &str, kind: runtime::EventKind| {
        let (sub, reply) = runtime::host::Submit::with_reply(id, stream, kind);
        tx.blocking_send(sub)
            .map_err(|_| "the scheduler is not taking submissions".to_string())?;
        reply
            .blocking_recv()
            .map_err(|_| "the scheduler dropped the submission".to_string())?
    })
}

/// Answers `scheduler status|halt|resume` on `path` from its own thread, replacing a socket a
/// previous process left behind.
pub fn spawn_control(
    path: &std::path::Path,
    control: Control,
) -> Result<std::thread::JoinHandle<()>, String> {
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|e| format!("control socket {}: {e}", path.display()))?;
    }
    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|e| format!("control socket {}: {e}", path.display()))?;
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            if let Err(e) = runtime::socket::answer(&listener, &|argv| control.respond(argv)) {
                eprintln!("spira-runtime: control socket stopped: {e}");
            }
        })
        .map_err(|e| format!("control thread: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::{Binaries, Hosted};

    #[test_id(tqfjuv7)]
    #[test]
    fn the_status_document_reports_store_views_absent_with_the_cause_and_present_without_one() {
        let doc = |engine: runtime::Engine| document(&engine.status(), |_, _| None);
        let open = || {
            runtime::Engine::open(
                runtime::journal::MemJournal::new(),
                Arc::new(runtime::ports::VirtualClock::new(0)),
                vec![],
                1,
            )
            .unwrap()
        };
        let absent = doc(open().without_store_views("socket refused"));
        assert_eq!(
            absent["store_views"],
            serde_json::json!({ "installed": false, "error": "socket refused" })
        );
        let present = doc(open().with_sweep(
            60_000,
            Arc::new(runtime::changes::ScriptedChanges::default()),
        ));
        assert_eq!(
            present["store_views"],
            serde_json::json!({ "installed": true, "error": null })
        );
    }

    #[test_id(ti7y7zu)]
    #[test]
    fn the_programs_verb_and_the_status_document_list_a_program_whose_binary_is_absent_as_stopped()
    {
        let bin = testkit::TempDir::new("status-programs");
        let host = Hosted::new(
            ["source-fixture".to_string(), "worker-fixture".to_string()],
            Arc::new(Binaries(bin.path().to_path_buf())),
        );
        assert_eq!(host.start().len(), 2);
        let control = Control::new(
            Arc::new(StatusBoard::default()),
            Arc::new(|_, _, _| Ok(())),
            Arc::new(runtime::ports::WallClock),
        )
        .with_programs(Some(Arc::new(host)));
        let said = control
            .respond(&["scheduler".into(), "programs".into()])
            .unwrap();
        let rows: serde_json::Value = serde_json::from_str(&said).unwrap();
        let kinds: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap(),
                    r["kind"].as_str().unwrap(),
                    r["state"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ("source-fixture", "source", "stopped"),
                ("worker-fixture", "worker", "stopped")
            ]
        );
        assert!(
            rows[0]["how"]
                .as_str()
                .unwrap()
                .contains("could not be started"),
            "{said}"
        );
        assert!(
            rows[0]["since"].as_u64().unwrap() > 0 && rows[0]["observed_at"].as_u64().unwrap() > 0
        );
    }

    #[test_id(tf8u4ra)]
    #[test]
    fn the_task_row_carries_the_facts_run_only_while_there_is_one() {
        struct Idle;
        impl runtime::Handler for Idle {
            fn interests(&self) -> &[runtime::EventKindTag] {
                &[]
            }
            fn handle(
                &self,
                _: &runtime::Ctx,
                _: &runtime::Projection,
                _: &runtime::Event,
            ) -> Vec<runtime::Command> {
                vec![]
            }
        }
        let rig = runtime::taskrig::TaskRig::new(1, runtime::Registration::new("t", Idle)).unwrap();
        let mut t = rig.engine().status().tasks.remove(0);
        let waits: Waits = |_, _| None;
        assert!(task_row(&t, waits).get("facts_unavailable").is_none());
        t.facts_unavailable = Some(runtime::engine::FactsRun {
            since: 5,
            at: 9,
            turns: 3,
            why: "seq: store unavailable".into(),
        });
        let row = task_row(&t, waits);
        assert_eq!(row["facts_unavailable"]["since"], 5);
        assert_eq!(row["facts_unavailable"]["turns"], 3);
        assert_eq!(row["facts_unavailable"]["why"], "seq: store unavailable");
    }
}
