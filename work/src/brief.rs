//! The submit fence on a repository's product brief: a builder's branch never changes it. The steward
//! corrects Surfaces after a change lands; every other section changes by a ruling.

pub use steward::BRIEF_PATH;

/// Judges the branch at `root` against `land`: any change to the brief, creating or deleting it included, refuses.
pub fn gate(root: &std::path::Path, land: &str) -> Result<(), String> {
    let out = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(root)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            &format!("{land}...HEAD"),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success());
    refusal(out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()))
}

/// `changed`: the paths the branch changes against its landing ref, `None` when they cannot be read.
pub fn refusal(changed: Option<String>) -> Result<(), String> {
    let Some(changed) = changed else {
        return Err("cannot read the branch's diff against its landing ref to look for a change to the product brief".into());
    };
    if changed.lines().any(|p| p == BRIEF_PATH) {
        return Err(format!("the branch changes {BRIEF_PATH}, and a builder's branch never changes the product brief"));
    }
    Ok(())
}
