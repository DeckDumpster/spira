//! What a round's steps say to the task that drives them: the exit codes and words `queue round` answers with.

use serde::{Deserialize, Serialize};

/// certify's exit when the corpus could not be judged (the VM, the wall, the install), as
/// opposed to FAIL, which is a red round.
pub const FAULT: i32 = 4;

/// round-vm's exit, and certify's, when the round VM died under the pass: no verdict, no member
/// at fault, the pass is run again.
pub const VM_LOST: i32 = 75;

/// round-vm's exit, and certify's, when the VM answered ssh and never started the round: no
/// verdict, no member at fault, and the driver runs the pass once more on a fresh VM.
pub const VM_NO_OUTPUT: i32 = 77;

/// round-vm's exit, and certify's, when the host round slot stayed taken past the run's wall: no
/// VM was leased, no verdict, no member at fault, and the pass is run again on the same head.
pub const HOST_SLOT_HELD: i32 = 78;

/// eject's and rebuild's exit when a pass of the round is still running: nothing changed, and the
/// caller issues the same verb again once no pass is running.
pub const PASS_RUNNING: i32 = 79;

/// certify's exit when another certify of the same round is running: nothing was started, and
/// the caller waits for that pass's verdict instead of judging anything.
pub const CERTIFY_BUSY: i32 = 80;

/// certify's exit when a mender of the last pass's red is still working on the same member tips:
/// no pass was started, and the caller waits for that mender.
pub const MENDER_LIVE: i32 = 81;

/// The stdout line that carries the slot's holder to the driver.
pub const HOST_SLOT_HOLDER_PREFIX: &str = "host-slot-holder=";

/// The abandon cause of a round whose red nobody judged: no member is charged.
pub const ROUND_UNJUDGED: &str = "round-unjudged";

pub const ROUND_FLIP_LIMIT: &str = "round-flip-limit";

/// The way past the refusal, in the words of the cut's line and of the queue's.
pub fn unjudged_exit(blocker: &str) -> String {
    format!("`queue round open` (or `round stage`) with `--carried {blocker} --evidence <text>` records who claims the running release carries {blocker}, and on what evidence")
}

/// The way past a wait on a release.
pub fn unjudged_wait_exit(commit: &str) -> String {
    format!("a release containing {commit} becoming active readmits it")
}

/// What a failed attempt would send, so a retry can send it again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub mailbox: String,
    pub subject: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
    pub body: String,
}

/// The command, run inside a checkout, that builds the image a round will ask for of it.
pub const HAND_BUILD: &str =
    "cargo run -q --locked --release -p testenv -- container image --tree .";

/// The close reason a landed member's bead carries (law-closed-is-not-landed).
pub fn land_close_reason(sha: &str) -> String {
    let shown = if sha.is_empty() { "unknown" } else { sha };
    format!("OUTCOME: landed\nClosed by the landing pass: work landed at {shown} (law-closed-is-not-landed).\n")
}
