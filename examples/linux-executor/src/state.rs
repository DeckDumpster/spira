//! What the adapter keeps between verbs, one directory per attempt: the verbs that follow a
//! `run` (`status`, `tip`, `stop`) are asked with no bead and after dwarf may be gone.

use std::fs;
use std::path::PathBuf;

use spira_provider_sdk::compile_clock::{process_start, process_stat_fields};

pub struct State(PathBuf);

/// A process, named so that a recycled pid is not taken for it.
pub struct Proc {
    pub pid: u32,
    pub start: u64,
}

impl Proc {
    pub fn this() -> Option<Proc> {
        let pid = std::process::id();
        Some(Proc {
            pid,
            start: process_start(pid)?,
        })
    }

    pub fn running(&self) -> bool {
        process_stat_fields(self.pid).is_some_and(|f| {
            f.first().map(String::as_str) != Some("Z")
                && f.get(19).and_then(|t| t.parse().ok()) == Some(self.start)
        })
    }
}

impl State {
    pub fn new(root: PathBuf) -> State {
        State(root)
    }

    pub fn attempt(&self, key: &str) -> Attempt {
        Attempt(self.0.join("attempts").join(key))
    }
}

pub struct Attempt(PathBuf);

impl Attempt {
    pub fn make(&self) -> Result<(), String> {
        fs::create_dir_all(&self.0).map_err(|e| format!("{}: {e}", self.0.display()))
    }

    pub fn exists(&self) -> bool {
        self.0.is_dir()
    }

    pub fn write(&self, name: &str, text: &str) -> Result<(), String> {
        fs::write(self.0.join(name), text).map_err(|e| format!("{}/{name}: {e}", self.0.display()))
    }

    pub fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.0.join(name))
            .ok()
            .map(|s| s.trim().to_string())
    }

    pub fn set_runner(&self, p: &Proc) -> Result<(), String> {
        self.write("runner", &format!("{} {}", p.pid, p.start))
    }

    pub fn runner(&self) -> Option<Proc> {
        let text = self.read("runner")?;
        let (pid, start) = text.split_once(' ')?;
        Some(Proc {
            pid: pid.parse().ok()?,
            start: start.parse().ok()?,
        })
    }

    pub fn set_session(&self, p: &Proc) -> Result<(), String> {
        self.write("session", &format!("{} {}", p.pid, p.start))
    }

    /// The session's own process, which leads its process group.
    pub fn session(&self) -> Option<Proc> {
        let text = self.read("session")?;
        let (pid, start) = text.split_once(' ')?;
        Some(Proc {
            pid: pid.parse().ok()?,
            start: start.parse().ok()?,
        })
    }

    /// Whether the invocation has terminated: it wrote its end, or the process that ran it is
    /// gone without having written one. An attempt that never began here has nothing running.
    pub fn ended(&self) -> bool {
        if !self.exists() || self.read("ended").is_some() {
            return true;
        }
        self.runner().is_some_and(|r| !r.running())
    }
}
