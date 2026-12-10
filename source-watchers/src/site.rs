//! A manifest directory on disk, as the program reads it: for the tests of what decides from the
//! rows it publishes, which need a real manifest, overlays and logs to read them from.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runtime::programs::{Message, Programs, Reply};
use runtime::units::{ScriptedUnits, UnitFacts, UnitState};
use watchd::context::Context;
use watcher_pure::facts::{Attempt, MailFacts, MailInputs, Started};

pub struct Site {
    root: PathBuf,
}

impl Site {
    /// The site under `root`, which holds nothing yet.
    pub fn at(root: &Path) -> Site {
        Site { root: root.into() }
    }

    fn put(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the site's directory");
        }
        std::fs::write(&path, text).expect("the site's file");
        path
    }

    /// The harness manifest; `@DIR@` in a row is the site's root.
    pub fn manifest(&self, rows: &str) {
        self.put(
            "watchers",
            &rows.replace("@DIR@", &self.root.display().to_string()),
        );
    }

    /// An overlay file, which adds rows to the manifest; `@DIR@` is the site's root.
    pub fn overlay(&self, file: &str, rows: &str) {
        self.put(
            &format!("overlay/{file}.watchers"),
            &rows.replace("@DIR@", &self.root.display().to_string()),
        );
    }

    /// A log a `log` row names, with `text` as its whole content.
    pub fn log(&self, name: &str, text: &str) -> PathBuf {
        self.put(&format!("{name}.log"), text)
    }

    /// The halt marker the world leaves.
    pub fn halt(&self) {
        self.put("run/world.halted", "");
    }

    /// Takes the manifest away.
    pub fn without_manifest(&self) {
        let _ = std::fs::remove_file(self.root.join("watchers"));
    }

    /// What the program reads the site through: the actionable pattern is `ERROR`.
    pub fn context(&self) -> Context {
        Context {
            run: self.root.join("run").display().to_string(),
            watchers: self.root.join("watchers").display().to_string(),
            watchers_overlay: self.root.join("overlay").display().to_string(),
            conf_file: String::new(),
            actionable: "ERROR".into(),
            health_timeout: "1".into(),
            notify_age: "1800".into(),
            id_prefix: String::new(),
            placeholders: HashMap::new(),
            systemctl: "systemctl".into(),
            systemctl_override: None,
            instance: String::new(),
            now: 0,
        }
    }
}

/// The program as the scheduler's tests see it: it answers each fact from a site's real manifest
/// and logs, the units and mail a test scripts, and keeps every message it was sent.
pub struct Program {
    ctx: Context,
    units: ScriptedUnits,
    mail: Mutex<Option<MailInputs>>,
    ask: Mutex<Result<String, String>>,
    check: Mutex<Result<String, String>>,
    attempts: Mutex<VecDeque<Attempt>>,
    asked: Mutex<Vec<Message>>,
    answers: Mutex<Vec<(String, String)>>,
}

impl Program {
    pub fn over(site: &Site) -> Arc<Program> {
        Arc::new(Program {
            ctx: site.context(),
            units: ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0))),
            mail: Mutex::default(),
            ask: Mutex::new(Ok("asked".into())),
            check: Mutex::new(Ok("0".into())),
            attempts: Mutex::default(),
            asked: Mutex::default(),
            answers: Mutex::default(),
        })
    }

    /// A unit the manager reports, named as the extern row's target makes it.
    pub fn unit(&self, name: &str, state: UnitState) {
        self.units.install(
            name,
            UnitFacts {
                state,
                main_pid: None,
                exit: None,
                since_ms: None,
            },
        );
    }

    pub fn mail_inputs(&self, inputs: Option<MailInputs>) {
        *self.mail.lock().unwrap_or_else(|e| e.into_inner()) = inputs;
    }

    /// What the operator's mail answers the ask with.
    pub fn mail_answers(&self, answer: Result<String, String>) {
        *self.ask.lock().unwrap_or_else(|e| e.into_inner()) = answer;
    }

    pub fn check_answers(&self, answer: Result<String, String>) {
        *self.check.lock().unwrap_or_else(|e| e.into_inner()) = answer;
    }

    /// How the SOP attempt stands at each read of it, in order; the last stands thereafter.
    pub fn attempt_stands(&self, script: Vec<Attempt>) {
        *self.attempts.lock().unwrap_or_else(|e| e.into_inner()) = script.into();
    }

    pub fn context(&self) -> &Context {
        &self.ctx
    }

    /// The messages sent for `name` (`source-watchers.<fact>`), in order.
    pub fn sent(&self, name: &str) -> Vec<Message> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|m| format!("{}.{}", m.program, m.fact) == name)
            .cloned()
            .collect()
    }

    /// What the program answered each message for `name` with, in order.
    pub fn answered(&self, name: &str) -> Vec<String> {
        let fact = name.strip_prefix("source-watchers.").unwrap_or(name);
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(f, _)| f == fact)
            .map(|(_, body)| body.clone())
            .collect()
    }

    fn answer(&self, message: &Message) -> Result<String, String> {
        match message.fact.as_str() {
            "rows" => crate::rows(&self.ctx),
            "health" => crate::health(&self.ctx, &self.units),
            "mail" => {
                let inputs = self.mail.lock().unwrap_or_else(|e| e.into_inner()).clone();
                json(&MailFacts { inputs })
            }
            "ask" => self.ask.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            "mail_check" => self.check.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            "sop_match" => json(&Started { id: 1 }),
            "sop_result" => {
                let mut script = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
                let now = if script.len() > 1 {
                    script.pop_front()
                } else {
                    script.front().cloned()
                };
                json(&now.unwrap_or(Attempt::Done(vec![])))
            }
            other => Err(format!("no fact {other}")),
        }
    }
}

fn json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

impl Programs for Program {
    fn names(&self) -> Vec<String> {
        vec![watcher_pure::facts::PROGRAM.into()]
    }

    fn ask(&self, message: &Message) -> Reply {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(message.clone());
        match self.answer(message) {
            Ok(body) => {
                self.answers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((message.fact.clone(), body.clone()));
                Reply::Answered(body)
            }
            Err(why) => Reply::Failed(why),
        }
    }
}
