//! What a round's steps say to the task that drives them: the exit codes and words `queue round` answers with.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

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

/// round-vm's exit, and certify's pass judgement's input, when the head's release was refused
/// only by executables this worker has and a clean worker of its executor lacks: no verdict, no
/// member at fault, and the same head is placed again. It is `release`'s own exit for it.
pub const RELEASE_HOST_CONFLICT: i32 = 83;

/// eject's and rebuild's exit when a pass of the round is still running: nothing changed, and the
/// caller issues the same verb again once no pass is running.
pub const PASS_RUNNING: i32 = 79;

/// certify's exit when another certify of the same round is running: nothing was started, and
/// the caller waits for that pass's verdict instead of judging anything.
pub const CERTIFY_BUSY: i32 = 80;

/// certify's exit when a mender of the last pass's red is still working on the same member tips:
/// no pass was started, and the caller waits for that mender.
pub const MENDER_LIVE: i32 = 81;

/// certify's exit when the pass faulted in its own setup before any suite or test phase ran
/// (see [`setup_fault_line`]): no verdict, no member at fault, and the round is certified again
/// once, then parked open.
pub const SETUP_FAULT: i32 = 82;

/// The phases of a round's script that only need the host's container backend and the mirror:
/// a fault in one of them says nothing about any member's diff.
pub const SETUP_PHASES: [&str; 3] = ["preflight", "pull", "image"];

/// The file in a pass's results where round-vm writes the fault it named.
pub const ROUND_FAULT_FILE: &str = "round-fault.out";

/// The files whose presence in a pass's results says the pass got past its setup: a test phase's
/// result, the repository's own CI entry starting or ending, or the workspace build's output.
pub const RAN_PAST_SETUP: [&str; 5] = [
    "unit.json",
    "integration.json",
    "ci.started",
    "ci.result",
    "workspace-build.out",
];

#[macro_export]
macro_rules! test_daemon_unready_file {
    () => {
        "test-daemon-unready"
    };
}

/// A file in a pass's results whose presence says the pass was refused because its test-only
/// Docker daemon was not ready: it holds the probe's line. No member is at fault.
pub const TEST_DAEMON_UNREADY_FILE: &str = test_daemon_unready_file!();

/// The first line of a `round-fault.out`, `ROUND-FAULT: FAULT ... phase=<name> rc=<n>: ...`.
pub const ROUND_FAULT_PREFIX: &str = "ROUND-FAULT: ";

/// The whole `ROUND-FAULT:` line of `round_fault_out` when it names a [`SETUP_PHASES`] phase.
/// The caller still requires that the pass left no suite or phase result.
pub fn setup_fault_line(round_fault_out: &str) -> Option<&str> {
    let line = round_fault_out.lines().next()?.trim_end();
    let cause = line.strip_prefix(ROUND_FAULT_PREFIX)?;
    let phase = cause
        .split_whitespace()
        .find_map(|w| w.strip_prefix("phase="))?;
    SETUP_PHASES.contains(&phase).then_some(line)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(th5c40h)]
    #[test]
    fn only_a_fault_in_a_setup_phase_is_a_setup_fault_and_it_is_quoted_whole() {
        let image = "ROUND-FAULT: FAULT phase=image rc=2: round-vm: CONTAINER-BACKEND: container backend podman: the daemon does not answer ()";
        let text = format!("{image}\n--- the last 40 lines of the VM's script log ---\nx\n");
        assert_eq!(setup_fault_line(&text), Some(image));
        for not in [
            "ROUND-FAULT: FAULT phase=release rc=2: cannot apply the head's config delta",
            "ROUND-FAULT: FAULT settings-refused phase=suites rc=2: x",
            "ROUND-FAULT: FAULT with no phase marker (read from the launcher's stderr)",
            "FAULT phase=image rc=2: no prefix",
            "",
        ] {
            assert_eq!(setup_fault_line(not), None, "{not}");
        }
    }
}
