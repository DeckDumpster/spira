//! `resolve <bead-id> "<reason>"` — close a bead the agent established or did itself;
//! `resolve --ask … --chat-answer … --account …` records the operator's answer from chat.
//! See cockpit-ops's DESIGN.md and src/resolve.rs.

use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitCode};

use cockpit_ops::db;
use cockpit_ops::resolve::{
    answer_from_chat, parse, run, BdResult, Closer, Invocation, Outcome, HELP, USAGE,
};

struct RealBd;

impl Closer for RealBd {
    // Through the lifecycle machine (sp-3fue0j): the row's end is recorded, then the store
    // closed — a raw `bd close` here left resolved beads READY on their rows. `db` is the
    // store spira-lc itself resolves from config.
    fn close(&self, _db: &Path, id: &str, reason: &str) -> BdResult {
        match spira_store::lifecycle_row::close(id, reason, "claude", None) {
            Ok(()) => BdResult {
                success: true,
                combined: String::new(),
            },
            Err(e) => BdResult {
                success: false,
                combined: e,
            },
        }
    }

    /// Through the store's content door, in-process; empty when it does not answer.
    fn show_json(&self, _db: &Path, id: &str) -> Result<String, String> {
        cockpit_ops::lcio::client()?
            .answer(&["content", "show", id, "--json"])
            .map_err(|e| format!("content show {id}: {e}"))
    }

    fn has_lifecycle_row(&self, id: &str) -> Result<bool, String> {
        cockpit_ops::lcio::has_row(&cockpit_ops::lcio::client()?, id)
    }

    fn is_ask(&self, id: &str) -> Result<bool, String> {
        spira_store::lifecycle_row::is_ask(id)
    }

    fn withdraw_ask_row(&self, id: &str, reason: &str) -> (i32, String) {
        self.close_ask(&[
            "close-ask",
            id,
            "--exit",
            "withdrawn",
            "--quote",
            reason,
            "--actor",
            "claude",
        ])
    }

    fn close_ask(&self, argv: &[&str]) -> (i32, String) {
        // FORK-EDGE: unserved verb close-ask — LcClient runs its CLI for it (CLI_VERBS).
        match cockpit_ops::lcio::client() {
            Ok(c) => {
                cockpit_ops::lcio::code_and_text(&c.within(spira_store::lc_call::LC_TIMEOUT), argv)
            }
            Err(e) => (2, e),
        }
    }

    fn withdraw_ask(&self, work_bead: &str) -> (i32, String) {
        if let Ok(Some(row)) = spira_store::lc_state::row(work_bead) {
            if row.terminal() {
                return (3, String::new());
            }
        }
        // FORK-EDGE: unserved verb withdraw-ask (a callers.rs verb the socket does not serve).
        let mut c = match spira_store::lc_call::lc_bin() {
            Ok(b) => Command::new(b),
            Err(e) => return (2, e),
        };
        c.args(["withdraw-ask", work_bead, "claude"]);
        spira_store::lc_call::run_bounded(c, spira_store::lc_call::LC_TIMEOUT)
    }
}

/// `value`, or all of standard input when it is `-`.
fn text(value: String) -> Result<String, ExitCode> {
    if value != "-" {
        return Ok(value);
    }
    let mut read = String::new();
    match std::io::stdin().read_to_string(&mut read) {
        Ok(_) => Ok(read.trim_end().to_string()),
        Err(e) => {
            eprintln!("resolve: failed to read reason from stdin: {e}");
            Err(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let invocation = match parse(&args) {
        Ok(Invocation::Help) => {
            println!("{USAGE}\n{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(i) => i,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let cockpit_db = match db::cockpit_db() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };

    let outcome = match invocation {
        Invocation::Close { id, reason } => match text(reason) {
            Ok(reason) => run(&id, &reason, &cockpit_db, &RealBd),
            Err(code) => return code,
        },
        Invocation::ChatAnswer { id, words, account } => match (text(words), text(account)) {
            (Ok(words), Ok(account)) => {
                answer_from_chat(&id, &words, &account, &cockpit_db, &RealBd)
            }
            (Err(code), _) | (_, Err(code)) => return code,
        },
        Invocation::Help => return ExitCode::SUCCESS,
    };

    match outcome {
        Outcome::Closed(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Outcome::Failed(s) => {
            eprintln!("{s}");
            ExitCode::from(1)
        }
    }
}
