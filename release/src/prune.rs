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
    spira_config::proc_table::exists_named(pid)
}

/// Releases named by a git hook in any worktree under `<run>/worktree`: a hook that points at
/// a deleted release fails every commit there, and the dwarf cannot rewrite it.
fn hook_referenced(cfg: &Config) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(run) = cfg.run.as_ref() else {
        return out;
    };
    let prefix = format!("{}/", cfg.releases.display());
    let Ok(rd) = fs::read_dir(run.join("worktree")) else {
        return out;
    };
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
        let Ok(dotgit) = fs::read_to_string(e.path().join(".git")) else {
            continue;
        };
        let Some(gitdir) = dotgit.trim().strip_prefix("gitdir:") else {
            continue;
        };
        let Ok(hooks) = fs::read_dir(Path::new(gitdir.trim()).join("hooks")) else {
            continue;
        };
        for h in hooks.flatten() {
            let Ok(text) = fs::read_to_string(h.path()) else {
                continue;
            };
            shas_after(&text, &prefix, &mut out);
        }
    }
    out
}

fn shas_after(text: &str, prefix: &str, out: &mut BTreeSet<String>) {
    for part in text.split(prefix).skip(1) {
        let sha: String = part
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if crate::is_sha(&sha) {
            out.insert(sha);
        }
    }
}

/// Releases some live process pinned when it started (`spira_config::pin`), and the pins that
/// could not be read: a pruned release switches a running session's guards off silently, so an
/// unreadable pin keeps its release and is reported.
fn pinned_releases(cfg: &Config) -> (BTreeSet<String>, Vec<String>) {
    let (mut kept, mut unreadable) = (BTreeSet::new(), Vec::new());
    let Ok(rd) = fs::read_dir(&cfg.releases) else {
        return (kept, unreadable);
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !crate::is_sha(&name) || !e.path().is_dir() {
            continue;
        }
        match spira_config::pin::pinned(&e.path()) {
            Ok(false) => {}
            Ok(true) => {
                kept.insert(name);
            }
            Err(err) => {
                unreadable.push(format!("{name}: cannot read its pin, so it is kept: {err}"));
                kept.insert(name);
            }
        }
    }
    (kept, unreadable)
}

/// Keep the newest `cfg.keep` releases by MANIFEST `built` time, plus whatever `current`
/// names, the rollback target, a standing hotfix and any release a worktree git hook names or a live
/// process pinned; remove the rest, and any stage or throw-away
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
    let (pinned, unreadable) = pinned_releases(cfg);
    protected.extend(pinned);
    let rd = match fs::read_dir(&cfg.releases) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Pruned::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", cfg.releases.display())),
    };
    let mut releases = Vec::new();
    let mut out = Pruned {
        failed: unreadable,
        ..Pruned::default()
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if crate::is_sha(&name)
            && path.is_dir()
            && !e.file_type().map(|t| t.is_symlink()).unwrap_or(true)
        {
            let built = Manifest::load(&path)
                .ok()
                .and_then(|m| m.built)
                .unwrap_or_default();
            releases.push((built, name));
        } else if let Some(rest) = name
            .strip_prefix(".stage-")
            .or_else(|| name.strip_prefix(".target-"))
        {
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

/// `release activate`: activate `sha`, then prune, all under the exclusion; a prune failure is
/// reported and never fails the activation.
pub fn activate_and_prune(
    ctx: &activate::Ctx,
    sha: &str,
    hotfix_reason: Option<&str>,
) -> Result<(activate::Switched, Pruned), activate::Refusal> {
    let state = ctx.cfg.state_dir()?;
    let mut run = activate::exclusive(&state)?;
    run.start(sha)?;
    activate::settle_record(ctx.cfg, &state, sha)?;
    let switched = activate::activate(ctx, sha, hotfix_reason)?;
    let pruned = prune(ctx.cfg).unwrap_or_else(|e| Pruned {
        failed: vec![e],
        ..Pruned::default()
    });
    Ok((switched, pruned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Flags, Registered};
    use std::collections::BTreeMap;

    fn fixture(tag: &str, keep: usize, n: usize) -> (testkit::TempDir, Config, Vec<String>) {
        let t = testkit::TempDir::new(tag);
        let releases = t.path().join("releases");
        let shas: Vec<String> = (0..n).map(|i| format!("{i:x}").repeat(40)).collect();
        for (i, sha) in shas.iter().enumerate() {
            fs::create_dir_all(releases.join(sha)).unwrap();
            fs::write(
                releases.join(sha).join("MANIFEST"),
                format!("commit {sha}\nbuilt 2026-01-0{}T00:00:00Z\n", i + 1),
            )
            .unwrap();
        }
        let mut env = BTreeMap::new();
        env.insert("HOME".to_string(), t.path().display().to_string());
        let reg = Registered {
            releases: releases.display().to_string(),
            releases_keep: keep.to_string(),
            ..Default::default()
        };
        let cfg = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
        (t, cfg, shas)
    }

    #[test_id(tk27lkq)]
    #[test]
    fn a_release_a_live_process_pinned_survives_prune_past_keep_and_goes_when_the_pin_drops() {
        let (_t, cfg, shas) = fixture("release-prune-pin", 1, 3);
        let oldest = cfg.releases.join(&shas[0]);
        let guard = spira_config::pin::pin(&oldest).unwrap();
        let out = prune(&cfg).unwrap();
        assert!(oldest.is_dir() && out.kept.contains(&shas[0]), "{out:?}");
        assert!(
            out.removed.contains(&shas[1]),
            "an unpinned release past keep is removed: {out:?}"
        );
        drop(guard);
        let out = prune(&cfg).unwrap();
        assert!(
            !oldest.exists() && out.removed.contains(&shas[0]),
            "{out:?}"
        );
    }

    #[test_id(tquits2)]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "counts read calls, which only Linux reports for a thread"
    )]
    #[test]
    fn prune_reads_no_more_than_the_fixtures_own_files() {
        let (_t, cfg, _) = fixture("release-prune-reads", 1, 3);
        let before = runtime::ports::thread_read_calls().expect("syscr is readable");
        prune(&cfg).unwrap();
        let reads = runtime::ports::read_calls_since(before).unwrap();
        assert!(
            reads <= 6,
            "three MANIFESTs at two read calls each, and nothing from /proc: {reads}"
        );
    }

    #[test_id(tmdsuzl)]
    #[test]
    fn a_pin_taken_on_an_installed_read_only_release_holds_it_and_one_without_a_pin_file_is_prunable(
    ) {
        let (_t, cfg, shas) = fixture("release-prune-readonly", 1, 3);
        let (pinned_dir, bare_dir) = (cfg.releases.join(&shas[0]), cfg.releases.join(&shas[1]));
        spira_config::pin::create(&pinned_dir).unwrap();
        crate::fsutil::set_readonly(&pinned_dir).unwrap();
        crate::fsutil::set_readonly(&bare_dir).unwrap();
        assert!(
            spira_config::pin::pin(&bare_dir).is_err(),
            "a read-only release without a pin file cannot be pinned"
        );
        let guard = spira_config::pin::pin(&pinned_dir).unwrap();
        let out = prune(&cfg).unwrap();
        assert!(
            out.kept.contains(&shas[0]) && out.removed.contains(&shas[1]),
            "{out:?}"
        );
        drop(guard);
        crate::fsutil::make_writable(&pinned_dir);
    }

    #[test_id(tz1fcls)]
    #[test]
    fn a_release_whose_pin_cannot_be_read_is_kept_and_named() {
        let (_t, cfg, shas) = fixture("release-prune-unreadable", 1, 3);
        let pin = cfg
            .releases
            .join(&shas[0])
            .join(spira_config::pin::PIN_FILE);
        std::os::unix::fs::symlink("loop", &pin).unwrap();
        std::fs::remove_file(&pin).unwrap();
        std::os::unix::fs::symlink(pin.file_name().unwrap(), &pin).unwrap();
        let out = prune(&cfg).unwrap();
        assert!(out.kept.contains(&shas[0]), "{out:?}");
        assert!(
            out.failed
                .iter()
                .any(|f| f.contains(&shas[0]) && f.contains("cannot read its pin")),
            "{out:?}"
        );
    }
}
