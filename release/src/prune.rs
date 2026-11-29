//! `release prune` (DESIGN.md "prune").

use crate::activate;
use crate::config::Config;
use crate::fsutil;
use crate::manifest::Manifest;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub removed: Vec<String>,
    pub kept: Vec<String>,
    /// What could not be removed, and why.
    pub failed: Vec<String>,
}

const STALE_WORKTREE_SECS: u64 = 3 * 24 * 3600;

fn pid_alive(pid: &str) -> bool {
    Path::new(system_paths::PROC).join(pid).exists()
}

/// Releases named by a git hook in any worktree under `<run>/worktree`: a hook that points at
/// a deleted release fails every commit there, and the dwarf cannot rewrite it.
fn hook_referenced(cfg: &Config) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(run) = cfg.run.as_ref() else { return out };
    let prefix = format!("{}/", cfg.releases.display());
    let Ok(rd) = fs::read_dir(run.join("worktree")) else { return out };
    for e in rd.flatten() {
        // Stale worktrees (untouched for STALE_WORKTREE_SECS) no longer pin releases (sp-doweq).
        let fresh = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs() < STALE_WORKTREE_SECS)
            .unwrap_or(true);
        if !fresh {
            continue;
        }
        let Ok(dotgit) = fs::read_to_string(e.path().join(".git")) else { continue };
        let Some(gitdir) = dotgit.trim().strip_prefix("gitdir:") else { continue };
        let Ok(hooks) = fs::read_dir(Path::new(gitdir.trim()).join("hooks")) else { continue };
        for h in hooks.flatten() {
            let Ok(text) = fs::read_to_string(h.path()) else { continue };
            shas_after(&text, &prefix, &mut out);
        }
    }
    out
}

fn shas_after(text: &str, prefix: &str, out: &mut BTreeSet<String>) {
    for part in text.split(prefix).skip(1) {
        let sha: String = part.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if crate::is_sha(&sha) {
            out.insert(sha);
        }
    }
}

/// Releases named on any live process's command line or in its environment. A session launched
/// with `--settings` hooks inside a release runs them from that path, and a pruned path fails
/// every hook as non-blocking, switching its guards off silently; a server activation left
/// running reads its registry from the release its environment names.
fn process_referenced_in(proc: &Path, releases: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let prefix = format!("{}/", releases.display());
    let Ok(rd) = fs::read_dir(proc) else { return out };
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        for part in ["cmdline", "environ"] {
            // Another user's `environ` is unreadable.
            let Ok(raw) = fs::read(e.path().join(part)) else { continue };
            shas_after(&String::from_utf8_lossy(&raw).replace('\0', " "), &prefix, &mut out);
        }
    }
    out
}

/// Keep the newest `cfg.keep` releases by MANIFEST `built` time, plus whatever `current`
/// names, the rollback target, a standing hotfix and any release a worktree git hook, or a live
/// process's command line or environment, names; remove the rest, and any stage or throw-away
/// target directory whose builder is gone.
pub fn prune(cfg: &Config) -> Result<Pruned, String> {
    let mut protected = BTreeSet::new();
    if let Some(c) = activate::current(cfg) {
        protected.insert(c);
    }
    if let Ok(state) = cfg.state_dir() {
        let h = activate::read_history(&state)?;
        if h.len() >= 2 {
            protected.insert(h[h.len() - 2].sha.clone());
        }
        if let Some(hf) = activate::read_hotfix(&state)? {
            protected.insert(hf.sha);
        }
    }
    protected.extend(hook_referenced(cfg));
    protected.extend(process_referenced_in(Path::new(system_paths::PROC), &cfg.releases));
    let rd = match fs::read_dir(&cfg.releases) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Pruned::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", cfg.releases.display())),
    };
    let mut releases = Vec::new();
    let mut out = Pruned::default();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if crate::is_sha(&name) && path.is_dir() && !e.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            let built = Manifest::load(&path).ok().and_then(|m| m.built).unwrap_or_default();
            releases.push((built, name));
        } else if let Some(rest) = name.strip_prefix(".stage-").or_else(|| name.strip_prefix(".target-")) {
            let pid = rest.rsplit('-').next().unwrap_or("");
            if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && !pid_alive(pid) {
                match fsutil::remove_tree(&path) {
                    Ok(()) => out.removed.push(name),
                    Err(e) => out.failed.push(e),
                }
            }
        }
    }
    // Newest first; an unreadable `built` sorts oldest.
    releases.sort_by(|a, b| b.cmp(a));
    for (i, (_, name)) in releases.into_iter().enumerate() {
        if i < cfg.keep || protected.contains(&name) {
            out.kept.push(name);
            continue;
        }
        match fsutil::remove_tree(&cfg.releases.join(&name)) {
            Ok(()) => out.removed.push(name),
            Err(e) => out.failed.push(e),
        }
    }
    Ok(out)
}

/// Activate `sha`, then prune; a prune failure is reported and never fails the activation.
pub fn activate_and_prune(ctx: &activate::Ctx, sha: &str, hotfix_reason: Option<&str>) -> Result<(activate::Switched, Pruned), String> {
    let switched = activate::activate(ctx, sha, hotfix_reason)?;
    let pruned = prune(ctx.cfg).unwrap_or_else(|e| Pruned { failed: vec![e], ..Pruned::default() });
    Ok((switched, pruned))
}

#[cfg(test)]
mod tests {
    use super::process_referenced_in;
    use std::fs;

    #[test_id(tnk7z3d)]
    #[test]
    fn a_release_named_only_in_a_live_processs_environment_is_referenced() {
        let t = testkit::TempDir::new("release-prune-environ");
        let (proc, releases) = (t.path().join("proc"), t.path().join("releases"));
        let sha = "e".repeat(40);
        let pid = proc.join("4242");
        fs::create_dir_all(&pid).unwrap();
        fs::write(pid.join("cmdline"), format!("{r}/current/bin/spira-lc\0serve\0", r = releases.display())).unwrap();
        fs::write(pid.join("environ"), format!("A=1\0SPIRA_HOME={r}/{sha}/spira\0", r = releases.display())).unwrap();
        fs::create_dir_all(proc.join("77")).unwrap();
        assert_eq!(process_referenced_in(&proc, &releases), [sha].into(), "a pid with nothing readable is skipped");
    }
}
