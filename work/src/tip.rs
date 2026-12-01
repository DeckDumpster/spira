use std::path::Path;
use std::process::Command;

/// `submit` never takes a tip argument (design §3.5): it is read here, the only place the
/// `work` binary touches git — from the bead's own branch `spira/<id>`, which every worktree of
/// the repo shares, so the answer does not depend on `dir`. `HEAD` read from the wrong directory
/// recorded local/main as the tip and the bead could never certify.
pub fn read_tip(bead: &str, dir: &Path) -> Option<String> {
    let branch = format!("refs/heads/spira/{bead}");
    if let Ok(out) = Command::new("timeout").args(["5", "git", "rev-parse", "--verify", "-q", &branch]).current_dir(dir).output() {
        if out.status.success() {
            return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
    }
    let out = spira_config::bounded::bounded("git").args(["rev-parse", "HEAD"]).current_dir(dir).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
