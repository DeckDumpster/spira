//! A registered Concierge provider: a program Spira runs with one typed verb, which answers with
//! one JSON object on stdout. Spira owns the layout and the rotation; the provider owns the
//! session behind its display pane.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::conf::Profile;
use super::ports::{Cmd, Ctx};

#[derive(Debug, Deserialize)]
pub struct Identity {
    /// The durable id of the current conversation; none before the first one.
    #[serde(default)]
    pub session: Option<String>,
    /// The shell command a pane runs to show it.
    pub attach: String,
}

#[derive(Debug, Deserialize)]
pub struct Status {
    pub ready: bool,
    /// What is running inside the session that a rotation would kill; empty when idle.
    #[serde(default)]
    pub busy: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Confirmation {
    pub confirmed: bool,
    #[serde(default)]
    pub detail: String,
}

pub struct Provider<'a> {
    pub profile: &'a Profile,
}

impl Provider<'_> {
    fn call<T: for<'de> Deserialize<'de>>(
        &self,
        x: &Ctx,
        verb: &str,
        args: &[&str],
    ) -> Result<T, String> {
        self.call_within(x, verb, args, x.deadlines.program)
    }

    fn call_within<T: for<'de> Deserialize<'de>>(
        &self,
        x: &Ctx,
        verb: &str,
        args: &[&str],
        deadline: Duration,
    ) -> Result<T, String> {
        let (program, fixed) = self
            .profile
            .provider
            .split_first()
            .ok_or_else(|| format!("profile {} names no provider", self.profile.name))?;
        let mut cmd = Cmd::new(program, &[], deadline);
        cmd.args = fixed.iter().map(String::to_string).collect();
        cmd.args.push(verb.to_string());
        cmd.args.extend(args.iter().map(|a| a.to_string()));
        let out = x.host.cmds.run(&cmd);
        if !out.ok() {
            return Err(format!(
                "provider {} {verb} failed: {}",
                self.profile.name,
                out.text().trim()
            ));
        }
        serde_json::from_str::<Value>(out.stdout.trim())
            .and_then(serde_json::from_value)
            .map_err(|e| {
                format!(
                    "provider {} {verb} answered no usable JSON: {e}",
                    self.profile.name
                )
            })
    }

    pub fn identity(&self, x: &Ctx) -> Result<Identity, String> {
        self.call(x, "identity", &[])
    }

    pub fn status(&self, x: &Ctx) -> Result<Status, String> {
        self.call(x, "status", &[])
    }

    pub fn inspect(&self, x: &Ctx, session: &str) -> Result<bool, String> {
        #[derive(Deserialize)]
        struct Found {
            exists: bool,
        }
        Ok(self.call::<Found>(x, "inspect", &[session])?.exists)
    }

    /// Brings the conversation `session` back, or a fresh one when none is named; returns its id.
    pub fn resume(&self, x: &Ctx, session: Option<&str>) -> Result<String, String> {
        self.session_of(x, "resume", session.as_slice())
    }

    pub fn start_with_handoff(&self, x: &Ctx, handoff: &Path) -> Result<String, String> {
        self.session_of(x, "start-with-handoff", &[&handoff.display().to_string()])
    }

    fn session_of(&self, x: &Ctx, verb: &str, args: &[impl AsRef<str>]) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Started {
            session: String,
        }
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        Ok(self.call::<Started>(x, verb, &args)?.session)
    }

    /// Waits up to `wait_secs` for the new conversation to show it read the handoff.
    pub fn confirm(&self, x: &Ctx, session: &str, wait_secs: &str) -> Result<Confirmation, String> {
        self.call_within(
            x,
            "confirm",
            &[session, wait_secs],
            x.deadlines.confirmation + x.deadlines.program,
        )
    }

    pub fn stop(&self, x: &Ctx) -> Result<(), String> {
        self.call::<Value>(x, "stop", &[]).map(|_| ())
    }
}
