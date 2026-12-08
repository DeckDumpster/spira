//! The submit fence on a repository's product brief: it changes by a ruling, never by a builder's branch.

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
        return Err(format!("the branch changes {BRIEF_PATH}, and the product brief changes only by a commit that cites a ruling of the operator's"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(to0zvgm)]
    #[test]
    fn a_change_to_the_brief_refuses_and_any_other_diff_passes() {
        assert!(refusal(Some("src/a.rs\n.spira/product.md\n".into())).is_err());
        assert_eq!(
            refusal(Some(
                "src/a.rs\n.spira/checks.toml\nsub/.spira/product.md\n".into()
            )),
            Ok(())
        );
        assert_eq!(refusal(Some(String::new())), Ok(()));
    }

    #[test_id(tsvuqis)]
    #[test]
    fn an_unreadable_diff_refuses() {
        assert!(refusal(None).is_err());
    }
}
