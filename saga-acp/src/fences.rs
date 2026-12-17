//! The fences' verdict on a call. Every fence is asked; anything but an answered allow refuses.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use saga::Call;
use serde_json::Value;

/// Over each fence's own deadline.
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    Refuse(String),
}

pub trait Fences {
    fn judge(&self, call: &Call) -> Verdict;
}

/// The hook commands a session registers, each asked with `--call` and the call-started line.
pub struct HookFences {
    pub commands: Vec<String>,
    pub cwd: PathBuf,
}

impl Fences for HookFences {
    fn judge(&self, call: &Call) -> Verdict {
        if self.commands.is_empty() {
            return Verdict::Refuse("no fence is registered to judge the call".into());
        }
        let line = call.line();
        for command in &self.commands {
            let said = self.ask(command, &line);
            if said != Verdict::Allow {
                return said;
            }
        }
        Verdict::Allow
    }
}

impl HookFences {
    fn ask(&self, command: &str, line: &str) -> Verdict {
        let refuse = |why: String| Verdict::Refuse(format!("the fence `{command}` {why}"));
        let spawned = Command::new("sh")
            .arg("-c")
            .arg(format!("{command} --call"))
            .current_dir(&self.cwd)
            .envs(spira_config::release_env::child_path_env_for_process().unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return refuse(format!("cannot be started: {e}")),
        };
        if let Some(mut stdin) = child.stdin.take() {
            // A fence may answer without reading; its verdict is what counts.
            let _ = stdin.write_all(line.as_bytes());
        }
        let drain = |mut from: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = from.read_to_string(&mut text);
                text
            })
        };
        let out = drain(Box::new(child.stdout.take().expect("piped")));
        let err = drain(Box::new(child.stderr.take().expect("piped")));
        let group = child.id() as libc::pid_t;
        let began = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if began.elapsed() < DEADLINE => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    // SAFETY: the child is unreaped, so its group is still its own.
                    unsafe { libc::kill(-group, libc::SIGKILL) };
                    let _ = child.wait();
                    return refuse("did not answer in time".into());
                }
            }
        };
        // What a dead fence left running must not hold its pipes open.
        // SAFETY: a negative pid names only the group this fence led.
        unsafe { libc::kill(-group, libc::SIGKILL) };
        let (out, err) = (
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
        );
        match status.code() {
            Some(0) => answered(out.trim()).unwrap_or_else(refuse),
            Some(2) => Verdict::Refuse(err.trim().to_string()),
            _ => refuse(format!("ended without a verdict ({status})")),
        }
    }
}

/// What a fence that exited 0 said.
fn answered(out: &str) -> Result<Verdict, String> {
    if out.is_empty() {
        return Ok(Verdict::Allow);
    }
    let said: Value = serde_json::from_str(out)
        .map_err(|_| format!("said something that is no verdict: {out}"))?;
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    if text(&said, "decision").as_deref() == Some("block") {
        return Ok(Verdict::Refuse(text(&said, "reason").unwrap_or_default()));
    }
    let hook = &said["hookSpecificOutput"];
    if text(hook, "permissionDecision").as_deref() == Some("deny") {
        return Ok(Verdict::Refuse(
            text(hook, "permissionDecisionReason").unwrap_or_default(),
        ));
    }
    Ok(Verdict::Allow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    // covers: UC-safety-fences-39
    #[test_id(tacpf01)]
    #[test]
    fn only_an_allow_is_an_allow() {
        assert_eq!(answered(""), Ok(Verdict::Allow));
        let block = r#"{"decision":"block","reason":"no"}"#;
        assert_eq!(answered(block), Ok(Verdict::Refuse("no".into())));
        let deny = r#"{"hookSpecificOutput":{"permissionDecision":"deny"}}"#;
        assert_eq!(answered(deny), Ok(Verdict::Refuse(String::new())));
        assert!(answered("sure").is_err());
    }
}
