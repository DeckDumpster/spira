//! A session that writes no first line: what is kept of it, the sign-in it is started again on,
//! and what its round is told.

use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

use spira_config::SignInEntry;

use crate::ports::{s, Exec};
use crate::restrict;
use crate::run::Run;
use crate::session::{FirstLine, Silent};
use crate::util;

/// The first launch and the two that may replace it.
pub const STARTS: usize = 3;

/// The rune whose item answers a round's failure.
const MENDER: &str = "mender";

const STDERR_KEPT: usize = 4000;

/// The WAITING failure the item `bead` was filed to mend, as the flags that name it.
fn waiting_row(exec: &dyn Exec, bead: &str) -> Result<Option<Vec<String>>, String> {
    let o = exec.exec("spira-lc", &s(&["mending", "list", "--live"]), None, None);
    if !o.success() {
        return Err(format!("mending list: {}", o.first_err_line()));
    }
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&o.stdout).map_err(|e| format!("mending list: {e}"))?;
    Ok(rows
        .iter()
        .find(|r| r["mender"] == bead && r["state"] == "WAITING")
        .and_then(|r| {
            Some(vec![
                r["batch_id"].as_str()?.to_string(),
                "--pass".into(),
                r["pass"].as_u64()?.to_string(),
                "--suite".into(),
                r["suite"].as_str()?.to_string(),
            ])
        }))
}

fn mending(exec: &dyn Exec, verb: &str, row: &[String], rest: &[&str]) -> Result<(), String> {
    let mut args = s(&["mending", verb]);
    args.extend_from_slice(row);
    args.extend(s(rest));
    args.extend(s(&["--actor", MENDER]));
    let o = exec.exec("spira-lc", &args, None, None);
    match o.success() {
        true => Ok(()),
        false => Err(format!("mending {verb}: {}", o.first_err_line())),
    }
}

impl Run<'_> {
    /// Runs `launch`; for a mender, its failure is picked up at the agent's first line, which is
    /// where the deadline of the work starts.
    pub(crate) fn picking_up<T>(&self, watch: &FirstLine, launch: impl FnOnce() -> T) -> T {
        if self.rune.name != MENDER {
            return launch();
        }
        let (exec, bead) = (self.d.exec, self.s.bead.clone());
        let secs = self.conf.s("SPIRA_MENDER_DEADLINE_SECS");
        std::thread::scope(|sc| {
            let (running, exited) = channel::<()>();
            let picked = sc.spawn(move || loop {
                let last = !matches!(
                    exited.recv_timeout(Duration::from_millis(200)),
                    Err(RecvTimeoutError::Timeout)
                );
                if watch.spoken() {
                    return match waiting_row(exec, &bead)? {
                        Some(row) => mending(exec, "pickup", &row, &["--deadline-secs", &secs]),
                        None => Ok(()),
                    };
                }
                if last {
                    return Ok(());
                }
            });
            let out = launch();
            drop(running);
            if let Ok(Err(why)) = picked.join() {
                self.log(&format!("{}: {}: {why}", self.f(), self.s.bead));
            }
            out
        })
    }

    /// Keeps what the silent launch was waiting on with the item: the process that is gone
    /// leaves nothing else.
    pub(crate) fn record_silent(&self, start: usize, quiet: &Silent, trace: &FirstLine) {
        let said = String::from_utf8_lossy(&trace.written())
            .lines()
            .map(spira_config::redact::redact_line)
            .collect::<Vec<_>>()
            .join("\n");
        let mut cut = said.len().saturating_sub(STDERR_KEPT);
        while !said.is_char_boundary(cut) {
            cut += 1;
        }
        let sign_in = self
            .running_sign_in()
            .map_or("the default sign-in".to_string(), |e| e.to_string());
        let procs = match quiet.procs.is_empty() {
            true => "none".to_string(),
            false => quiet.procs.join("\n"),
        };
        self.note(&format!(
            "Silent start {start} of {STARTS}: no first line in {}s on {sign_in}; ended, no attempt charged.\nProcesses still alive when it was ended:\n{procs}\nIts stderr and the harness's own lines:\n{}",
            quiet.waited_s,
            &said[cut..]
        ));
        self.log(&format!(
            "{}: {} silent start {start} of {STARTS} on {sign_in} ({}s)",
            self.f(),
            self.s.bead,
            quiet.waited_s
        ));
    }

    /// Moves the next launch to a sign-in not yet `tried`; with none free it stays where it is.
    /// Answers whether it moved.
    pub(crate) fn change_sign_in(&mut self, tried: &[SignInEntry]) -> bool {
        let allowed = match self.allowed_sign_ins(&self.s.bead) {
            Ok((allowed, _)) => allowed,
            Err(e) => {
                self.log(&format!("{}: {e}", self.f()));
                return false;
            }
        };
        let registered = self.s.executor.is_some();
        let free: Vec<SignInEntry> = allowed
            .into_iter()
            .filter(|e| !tried.contains(e) && !(registered && e.is_claude()))
            .collect();
        if free.is_empty() {
            return false;
        }
        let params = match self.account_params() {
            Ok(p) => p,
            Err(e) => {
                self.log(&format!("{}: {e}", self.f()));
                return false;
            }
        };
        let signed = restrict::sign_in_checked(
            self.f(),
            &self.conf.s(spira_config::process::TOML_ENV),
            &free,
            self.run_dir(),
            &self.conf.capacity_pause(),
            self.now(),
            Some(self.d.exec),
            !registered && self.s.controller_checked,
            self.d.readers,
            &params,
        );
        match signed {
            Ok(Some(signed)) => {
                self.adopt_sign_in(Some(signed));
                if !self.s.controller_checked {
                    self.s.claude_config_dir = None;
                }
                return true;
            }
            Ok(None) => {}
            Err(e) => self.log(&format!(
                "{}: no other sign-in is free: {}",
                self.f(),
                e.text
            )),
        }
        false
    }

    /// After the last silent start a mender's round is told when its failure was taken.
    pub(crate) fn give_up_silent(&self) {
        if self.rune.name != MENDER {
            return;
        }
        let exec = self.d.exec;
        let taken = util::iso_utc(self.s.claimed_at.unwrap_or(self.t0));
        let said = serde_json::json!({"Diagnosis": {"text":
            format!("taken at {taken}, {}", lifecycle::mending::SILENT_SINCE)}})
        .to_string();
        let secs = self.conf.s("SPIRA_MENDER_DEADLINE_SECS");
        let told = waiting_row(exec, &self.s.bead).and_then(|row| match row {
            None => Ok(()),
            Some(row) => {
                mending(exec, "pickup", &row, &["--deadline-secs", &secs])?;
                mending(exec, "event", &row, &["--kind", &said])?;
                mending(exec, "event", &row, &["--kind", r#"{"Unsure":{"at":0}}"#])
            }
        });
        if let Err(why) = told {
            self.log(&format!("{}: {}: {why}", self.f(), self.s.bead));
        }
    }
}
