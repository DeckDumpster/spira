use std::path::Path;
use std::process::Command;

/// `submit` never takes a tip argument (design §3.5): it is read here, the only place the
/// `work` binary touches git — from the bead's own branch `spira/<id>`, which every worktree of
/// the repo shares, so the answer does not depend on `dir`. `HEAD` read from the wrong directory
/// recorded local/main as the tip and the bead could never certify.
pub fn read_tip(bead: &str, dir: &Path) -> Option<String> {
    let branch = format!("refs/heads/spira/{bead}");
    if let Ok(out) = Command::new("timeout")
        .args(["5", "git", "rev-parse", "--verify", "-q", &branch])
        .current_dir(dir)
        .output()
    {
        if out.status.success() {
            return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
    }
    let out = spira_config::bounded::bounded("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Merges a sibling's fixed `tip` into the bead's own branch, which `dir` must have checked out: the
/// only ref `work` moves. A merge that does not go through is aborted, so the tree is left as it was.
pub fn merge_sibling_tip(bead: &str, sibling: &str, tip: &str, dir: &Path) -> Result<(), String> {
    let git = |args: &[&str]| {
        spira_config::bounded::bounded("git")
            .args(args)
            .current_dir(dir)
            .output()
            .map_err(|e| format!("git {}: {e}", args[0]))
    };
    let own = format!("spira/{bead}");
    let head = git(&["symbolic-ref", "--short", "-q", "HEAD"])?;
    let on = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if on != own {
        return Err(format!(
            "this checkout is on {:?}, not {own}; run it from your bead's worktree",
            if on.is_empty() {
                "a detached HEAD"
            } else {
                on.as_str()
            }
        ));
    }
    let message = format!(
        "{bead}: stack on {sibling} at {}",
        &tip[..tip.len().min(12)]
    );
    let merged = git(&["merge", "--no-edit", "-m", &message, tip])?;
    if merged.status.success() {
        return Ok(());
    }
    let _ = git(&["merge", "--abort"]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&merged.stdout),
        String::from_utf8_lossy(&merged.stderr)
    );
    Err(format!(
        "{tip} does not merge into {own}; the merge was aborted:\n{}",
        said.trim()
    ))
}
