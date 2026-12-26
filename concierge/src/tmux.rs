//! The session's own tmux server.

use std::process::Output;

use crate::{call, Site};

const WITHIN: u32 = 20;

pub struct Tmux<'a> {
    socket: &'a str,
    session: &'a str,
}

impl<'a> Tmux<'a> {
    pub fn of(s: &'a Site) -> Tmux<'a> {
        Tmux {
            socket: &s.socket,
            session: &s.session,
        }
    }

    pub fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        let mut all = vec!["-L", self.socket];
        all.extend_from_slice(args);
        call("tmux", &all, WITHIN)
    }

    fn said(&self, args: &[&str]) -> Option<String> {
        let o = self.run(args).ok()?;
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        o.status.success().then_some(said)
    }

    pub fn has_session(&self) -> bool {
        self.said(&["has-session", "-t", self.session]).is_some()
    }

    pub fn kill_session(&self) {
        let _ = self.run(&["kill-session", "-t", self.session]);
    }

    pub fn panes(&self, format: &str) -> Vec<String> {
        let said = self.said(&["list-panes", "-t", self.session, "-F", format]);
        said.unwrap_or_default().lines().map(String::from).collect()
    }

    /// A pane outlives its client, so a session there is does not say one that runs.
    pub fn pane_dead(&self) -> bool {
        self.panes("#{pane_dead}").first().is_some_and(|d| d == "1")
    }

    /// The pane's lines that are not blank.
    pub fn capture(&self, more: &[&str]) -> Vec<String> {
        let mut args = vec!["capture-pane", "-p", "-t", self.session];
        args.extend_from_slice(more);
        let said = self.said(&args).unwrap_or_default();
        let lines = said.lines().filter(|l| !l.trim().is_empty());
        lines.map(String::from).collect()
    }

    /// The pane as it stands, colours included, then the cursor's column and row in it.
    pub fn look(&self) -> Option<(String, String)> {
        let said = self.said(&[
            "capture-pane",
            "-e",
            "-p",
            "-t",
            self.session,
            ";",
            "display-message",
            "-p",
            "-t",
            self.session,
            "#{cursor_x}.#{cursor_y}",
        ])?;
        let (pane, cursor) = said.trim_end_matches('\n').rsplit_once('\n')?;
        Some((pane.to_string(), cursor.to_string()))
    }

    pub fn type_line(&self, text: &str) -> bool {
        // A prompt sent mid-turn is queued whole only when Enter is a key of its own.
        let t = self.session;
        self.said(&["send-keys", "-t", t, "-l", "--", text])
            .is_some()
            && self.said(&["send-keys", "-t", t, "Enter"]).is_some()
    }

    /// The server's own process.
    pub fn server(&self) -> Option<u32> {
        let said = self.said(&["display-message", "-p", "#{pid}"])?;
        said.trim().parse().ok()
    }

    /// A server whose last session has just gone answers for a moment longer.
    pub fn is_leaving(&self) -> bool {
        self.server().is_some()
            && self
                .said(&["list-sessions"])
                .is_some_and(|l| l.trim().is_empty())
    }
}
