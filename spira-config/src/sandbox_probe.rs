//! The one probe of whether the builders' sandbox starts here: testenv and doctor both ask it.

use crate::bounded::Counted as _;
use std::io::Read;
use std::process::{Command, Stdio};

/// Whether `bwrap` can make a sandbox here at all, with the reason when it cannot (a missing
/// binary, or user namespaces refused by the kernel or AppArmor).
pub fn usable(bwrap: &str) -> Result<(), String> {
    // batch-job: a one-shot probe, bounded by bwrap's own exit
    let seatbelt = cfg!(target_os = "macos") && bwrap == system_paths::USR_BIN_SANDBOX_EXEC;
    let probe: &[&str] = if seatbelt {
        &[
            "-p",
            "(version 1)(allow default)",
            system_paths::USR_BIN_TRUE,
        ]
    } else {
        &[
            "--die-with-parent",
            "--unshare-all",
            "--ro-bind",
            "/",
            "/",
            "--",
            "true",
        ]
    };
    let mut c = Command::new(bwrap)
        .args(probe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .counted()
        .spawn()
        .map_err(|e| format!("cannot start {bwrap}: {e}"))?;
    let mut msg = String::new();
    if let Some(mut e) = c.stderr.take() {
        let _ = e.read_to_string(&mut msg);
    }
    let st = c.wait().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else {
        Err(format!(
            "{bwrap} cannot make a sandbox here: {}",
            msg.trim()
        ))
    }
}
