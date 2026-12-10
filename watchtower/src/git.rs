//! The handful of read-only git calls the checks need. Each mirrors one bash line exactly
//! (`git [-C repo] rev-parse --verify --quiet <ref>`, `merge-base --is-ancestor`) — no repo library, because the bash never used one either.

fn git(repo: Option<&str>, args: &[&str]) -> std::process::Output {
    let mut cmd = spira_config::bounded::bounded("git");
    if let Some(r) = repo {
        cmd.arg("-C").arg(r);
    }
    cmd.args(args);
    cmd.output().unwrap_or_else(|_| std::process::Output {
        status: std::process::ExitStatus::default(),
        stdout: Vec::new(),
        stderr: Vec::new(),
    })
}

/// `git [-C repo] rev-parse --verify --quiet <ref>` — exit 0 means the ref exists.
pub fn ref_exists(repo: Option<&str>, refname: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", refname])
        .status
        .success()
}

/// `git [-C repo] rev-parse --verify --quiet <ref>`'s answer: the sha the ref names, none when it names nothing.
pub fn ref_sha(repo: Option<&str>, refname: &str) -> Option<String> {
    let out = git(repo, &["rev-parse", "--verify", "--quiet", refname]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `git [-C repo] merge-base --is-ancestor <tip> <onto>` — exit 0 means `tip` is already an
/// ancestor of (already merged into) `onto`.
pub fn is_ancestor(repo: Option<&str>, tip: &str, onto: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", tip, onto])
        .status
        .success()
}

/// `spira_landref "$repo"` — the base ref `repo` lands on. In-process via
/// [`crate::seams::registry`] (sp-k6lku, "wave 4.13") and `spira_config::repos::landref`;
/// was `. "$SPIRA_HOME/lib.sh"; spira_landref "$repo"`.
pub fn spira_landref(repo: &str) -> Option<String> {
    let reg = crate::seams::registry()
        .map_err(|e| crate::log::log(&format!("watchtower: no landing ref for {repo} — {e}")))
        .ok()?;
    spira_config::repos::landref(&reg, repo)
}
