//! Content-on-base evidence: an ancestry check, then a merge-tree fallback — the algorithm
//! lib.sh's bash content check (now retired) used. A commit-subject match is not evidence:
//! in production the subject has matched neither `"spira: land <id>"` nor `"<id>:..."` on work that
//! was demonstrably on base by ancestry or by merge-tree content.

use std::path::Path;

pub(crate) fn git_in(repo: &Path) -> std::io::Result<spira_config::bounded::Bounded> {
    let mut c = crate::proc::bounded("git").map_err(std::io::Error::other)?;
    c.arg("-C").arg(repo);
    Ok(c)
}

pub(crate) fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let out = state_store::phases::child("git", || git_in(repo)?.args(args).output()).ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// A git command's exit code and stdout, whatever the exit; a failure that printed nothing
/// answers its stderr, and `-1` and the error text when git did not run.
pub(crate) fn git_code_output(repo: &Path, args: &[&str]) -> (i32, String) {
    match state_store::phases::child("git", || git_in(repo)?.args(args).output()) {
        Ok(out) => {
            let said = if !out.status.success() && out.stdout.is_empty() {
                out.stderr
            } else {
                out.stdout
            };
            (
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&said).to_string(),
            )
        }
        Err(e) => (-1, e.to_string()),
    }
}

/// Whether a commit message names `bead_id` as a whole id, not as the prefix of a longer one
/// (`sp-x` inside `sp-x2` or the child `sp-x.1`).
pub fn message_names_bead(message: &str, bead_id: &str) -> bool {
    let mut from = 0;
    while let Some(at) = message[from..].find(bead_id) {
        let start = from + at;
        let rest = &message[start + bead_id.len()..];
        let before_ok = message[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'));
        let mut after = rest.chars();
        let after_ok = match after.next() {
            None => true,
            Some('.') => !after.next().is_some_and(|c| c.is_ascii_alphanumeric()),
            Some(c) => !(c.is_ascii_alphanumeric() || c == '-'),
        };
        if before_ok && after_ok {
            return true;
        }
        from = start + bead_id.len();
    }
    false
}

/// `git merge-base --is-ancestor <candidate> <base>` — the fast path in [`content_on_base`] below.
pub fn is_ancestor(repo: &Path, candidate: &str, base: &str) -> bool {
    state_store::phases::child("git", || {
        git_in(repo)?
            .args(["merge-base", "--is-ancestor", candidate, base])
            .status()
    })
    .map(|s| s.success())
    .unwrap_or(false)
}

pub fn ref_resolves(repo: &Path, name: &str) -> bool {
    git_output(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
    .is_some()
}

/// Ports lib.sh's old bash content check's two-step proof: ancestor first (cheap, and correct whenever
/// the exact commit is still reachable), then `merge-tree --write-tree` compared against
/// base's own tree — the check that survives a squash merge or a rebase that rewrote every
/// hash, because it asks "would merging this change anything?" instead of "is this exact
/// commit reachable?" Never inspects a commit subject or message.
pub fn content_on_base(repo: &Path, branch_or_tip: &str, base: &str) -> bool {
    if is_ancestor(repo, branch_or_tip, base) {
        return true;
    }
    let ahead: u64 = git_output(
        repo,
        &["rev-list", "--count", &format!("{base}..{branch_or_tip}")],
    )
    .and_then(|s| s.trim().parse().ok())
    .unwrap_or(0);
    if ahead == 0 {
        return false;
    }
    let Some(merged) = git_output(
        repo,
        &[
            "-c",
            &format!("attr.tree={base}"),
            "merge-tree",
            "--write-tree",
            base,
            branch_or_tip,
        ],
    ) else {
        return false;
    };
    let merged_tree = merged.lines().next().unwrap_or("").trim();
    if merged_tree.is_empty() {
        return false;
    }
    let Some(base_tree) = git_output(repo, &["rev-parse", &format!("{base}^{{tree}}")]) else {
        return false;
    };
    merged_tree == base_tree.trim()
}

/// [`content_on_base`] that also asks whether the change is still in `base`'s tree: a branch
/// that reached `base` and was later reverted is an ancestor, or merges clean, yet its change is
/// gone. The branch's own patch must reverse-apply to `base`'s tree.
pub fn change_in_force(repo: &Path, branch: &str, base: &str) -> bool {
    if !content_on_base(repo, branch, base) {
        return false;
    }
    let fork = if is_ancestor(repo, branch, base) {
        fork_of_merged(repo, branch, base)
    } else {
        git_output(repo, &["merge-base", branch, base]).map(|s| s.trim().to_string())
    };
    let Some(fork) = fork.filter(|f| !f.is_empty()) else {
        return false;
    };
    let Some(patch) = git_output(repo, &["diff", "--binary", &fork, branch]) else {
        return false;
    };
    if patch.trim().is_empty() {
        return true;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let index =
        std::env::temp_dir().join(format!("spira-lc-in-force-{}-{seq}", std::process::id()));
    let with_index = |args: &[&str]| {
        let mut c = git_in(repo)?;
        c.env("GIT_INDEX_FILE", &index).args(args);
        Ok::<_, std::io::Error>(c)
    };
    let read = state_store::phases::child("git", || with_index(&["read-tree", base])?.status())
        .map(|s| s.success())
        .unwrap_or(false);
    let ok = read
        && state_store::phases::child("git", || {
            with_index(&["apply", "-R", "--check", "--cached"])?
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .and_then(|mut ch| {
                    use std::io::Write;
                    if let Some(mut si) = ch.stdin.take() {
                        let _ = si.write_all(patch.as_bytes());
                    }
                    ch.wait()
                })
        })
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&index);
    ok
}

/// Where an already-merged `branch` forked: the merge-base of the merge commit that took it and
/// that merge's first parent; a fast-forward or rebase merge has no such commit, so its tip's parent.
fn fork_of_merged(repo: &Path, branch: &str, base: &str) -> Option<String> {
    let merges = git_output(
        repo,
        &[
            "rev-list",
            "--merges",
            "--reverse",
            "--ancestry-path",
            &format!("{branch}..{base}"),
        ],
    )?;
    for m in merges.lines() {
        let parents = git_output(repo, &["rev-list", "--parents", "-n1", m])?;
        let p: Vec<&str> = parents.split_whitespace().collect();
        if p.len() >= 3 && is_ancestor(repo, branch, p[2]) {
            return git_output(repo, &["merge-base", p[1], branch]).map(|s| s.trim().to_string());
        }
    }
    git_output(repo, &["rev-parse", &format!("{branch}^")]).map(|s| s.trim().to_string())
}
