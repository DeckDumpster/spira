//! The submit-time fence on a repository's landing contract files.

/// The files whose edit can break the contract; a repository's product branches meet no gate but
/// `work submit`, so this is where an edit to one is judged.
pub const CONTRACT_PATHS: [&str; 5] = [
    "flake.nix",
    "flake.lock",
    ".spira/checks.toml",
    ".spira/testenv.toml",
    ".spira/deploy.toml",
];

/// The clauses that read the branch's own tree; only landing, which reads registry config and
/// the landing ref, is not judged at submit.
pub const FENCE_CLAUSES: &str = "environment,submit-checks,test-tiers,deploy";

pub fn touches_contract(changed: &[String]) -> bool {
    changed.iter().any(|p| CONTRACT_PATHS.contains(&p.as_str()))
}

/// The refusal for `repo-contract`'s exit and output: its `not met` lines on exit 1; nothing
/// otherwise (a checker that cannot tell is reported, not enforced).
pub fn refusal(code: Option<i32>, stdout: &str) -> Option<String> {
    if code != Some(1) {
        return None;
    }
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with("not met "))
        .collect();
    Some(if lines.is_empty() {
        "repo-contract reports a clause not met".to_string()
    } else {
        lines.join("\n")
    })
}

