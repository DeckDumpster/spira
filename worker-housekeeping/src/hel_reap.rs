//! The runners of `hel.reap_stale` and `hel.reap_terminal`: what each reads off the disk and git
//! for the decider, and the removals and prunes it asks for. The lifecycle rows a decision rests
//! on are the decider's facts; here they arrive in the request.

use std::collections::HashMap;

use deciders::hel_reap_stale as stale;
use deciders::hel_reap_terminal as terminal;

/// The hel world for this run: the pinned release, the store's socket and the registry the host built.
pub fn world_with(
    run: &std::path::Path,
    release: &str,
    lc: &spira_store::lc_call::LcClient,
    registry_under: impl FnOnce(&std::path::Path) -> spira_config::repos::Registry,
) -> Result<hel::real::Real, String> {
    let home = hel::locate_home(None, Some(release))
        .ok_or("SPIRA_RELEASE does not resolve to a release — refusing")?;
    let registry = registry_under(&home);
    Ok(hel::real::Real::minimal(home, run.to_path_buf(), None)
        .with_registry(registry)
        .with_reaplog(hel::real::reaplog_path_in(run))
        .with_lc(lc.clone()))
}

fn halted(real: &hel::real::Real) -> bool {
    real.run().join("world.halted").exists()
}

fn json<T: serde::Serialize>(answer: &T) -> Result<String, String> {
    serde_json::to_string(answer).map_err(|e| e.to_string())
}

/// The runner of [`stale::OBSERVE`]: with no rows, the ids of the trees no holder keeps; with the
/// rows of those, `hel::stale::scan` in-process, git asked whether a branch is merged only for an
/// undecided tree.
pub fn stale_observe(real: &hel::real::Real, input: &str) -> Result<String, String> {
    let asked: stale::ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("bad observe input: {e}"))?;
    if !halted(real) {
        hel::refused::settle(&real.run(), real);
    }
    let Some(rows) = asked.rows else {
        let stopped = halted(real);
        return json(&stale::Listing {
            halted: stopped,
            ids: if stopped {
                vec![]
            } else {
                hel::stale::candidate_ids(real, &real.repos())
            },
        });
    };
    if halted(real) {
        return json(&stale::Snapshot {
            halted: true,
            repos: vec![],
        });
    }
    let state_of = |id: &str| rows.get(id).cloned();
    let repos = hel::stale::scan(real, &real.repos(), &state_of)
        .into_iter()
        .map(|r| stale::Repo {
            name: r.name,
            root: r.root.display().to_string(),
            landrefs: r.landrefs,
            worktrees: r
                .trees
                .into_iter()
                .map(|t| stale::Worktree {
                    id: t.id.clone(),
                    path: t.path.display().to_string(),
                    branch: t.branch.unwrap_or_default(),
                    holder: t
                        .holder
                        .or_else(|| hel::refused::standing(&real.run(), &t.id)),
                    merged_into: t.merged_into,
                    idle_secs: t.idle_secs,
                })
                .collect(),
        })
        .collect();
    json(&stale::Snapshot {
        halted: false,
        repos,
    })
}

/// The runner of [`stale::DESTROY_WORKTREE`]: `reap::destroy_worktree` through the hel world (the
/// path fence, the holder witnesses and the salvage apply); answers with the id.
pub fn destroy(real: &hel::real::Real, effect: &str, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {effect}"), || reap(real, input))
}

/// A reaper's removal. A refusal is an answer, not a failure: it is recorded, so the scans leave
/// the tree alone until its reason changes.
fn reap(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let d: stale::Destroy = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let path = std::path::Path::new(&d.path);
    let refusal = hel::reap::refusal(&real.run(), &d.id, path, real, false);
    match destroy_unnamed(real, input) {
        Err(why) => match refusal {
            Some(refused) if why.contains(&refused) => {
                if path.parent() == Some(real.worktrees().as_path()) {
                    hel::refused::record(&real.run(), &d.id, &refused)?;
                }
                Ok(format!("{}{}{refused}", d.id, stale::REFUSED))
            }
            _ => Err(why),
        },
        removed => removed,
    }
}

pub fn destroy_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let d: stale::Destroy = serde_json::from_str(input).map_err(|e| e.to_string())?;
    match real.destroy_worktree(
        &d.id,
        std::path::Path::new(&d.path),
        std::path::Path::new(&d.root),
        &d.why,
    ) {
        Ok(()) => Ok(d.id),
        Err(why) => Err(format!(
            "{} not removed: {why} (see {})",
            d.id,
            real.reaplog_path().display()
        )),
    }
}

/// The runner of [`stale::PRUNE`]: `git worktree prune` on every registered repository.
pub fn stale_prune(real: &hel::real::Real) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {}", stale::PRUNE), || {
        use hel::ports::World;
        let roots: Vec<std::path::PathBuf> =
            real.repos().into_iter().filter_map(|r| r.root).collect();
        for root in &roots {
            real.prune(root);
        }
        Ok(format!("pruned {} repositor(ies)", roots.len()))
    })
}

/// The runner of [`terminal::OBSERVE`]: with no rows, the names under the worktree root; with the
/// rows of those, `hel::terminal::scan` in-process.
pub fn terminal_observe(real: &hel::real::Real, input: &str) -> Result<String, String> {
    let asked: terminal::ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("bad observe input: {e}"))?;
    if halted(real) {
        return json(&terminal::Listing {
            halted: true,
            names: vec![],
        });
    }
    hel::refused::settle(&real.run(), real);
    let Some(rows) = asked.rows else {
        return json(&terminal::Listing {
            halted: false,
            names: hel::terminal::names(real)?,
        });
    };
    let states: HashMap<String, String> = rows.into_iter().collect();
    let entries = hel::terminal::scan(real, &states)?
        .into_iter()
        .map(|e| terminal::Entry {
            held: e
                .held
                .map(str::to_string)
                .or_else(|| hel::refused::standing(&real.run(), &e.name)),
            name: e.name,
            is_dir: e.is_dir,
            is_git: e.is_git,
            repo: e.repo.map(|r| r.display().to_string()),
            unsaved: match e.unsaved {
                hel::terminal::Unsaved::No => terminal::Unsaved::No,
                hel::terminal::Unsaved::Yes => terminal::Unsaved::Yes,
                hel::terminal::Unsaved::Unknown => terminal::Unsaved::Unknown,
            },
            age_secs: e.age.as_secs(),
        })
        .collect();
    json(&terminal::Snapshot { entries })
}

/// The runner of [`terminal::DESTROY_WORKTREE`]: `reap::destroy_worktree` on `<run>/worktree/<name>`.
pub fn terminal_destroy(real: &hel::real::Real, input: &str) -> Result<String, String> {
    hel::reap::with_actor(
        &format!("spira-runtime {}", terminal::DESTROY_WORKTREE),
        || terminal_destroy_unnamed(real, input),
    )
}

fn terminal_destroy_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let mut d: stale::Destroy = serde_json::from_str(input).map_err(|e| e.to_string())?;
    if d.id.is_empty() || d.id.contains('/') || d.id.starts_with('.') {
        return Err(format!("{:?} is not an entry name — refusing", d.id));
    }
    d.path = real.worktrees().join(&d.id).display().to_string();
    reap(real, &json(&d)?)
}

/// The runner of [`terminal::REMOVE_SCRATCH`]: a non-git entry directly under the worktree root.
pub fn remove_scratch(real: &hel::real::Real, name: &str) -> Result<String, String> {
    use hel::ports::World;
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(format!("{name:?} is not an entry name — refusing"));
    }
    let root = real.worktrees();
    let path = root.join(name);
    if path.join(".git").exists() {
        return Err(format!(
            "{name} is a git checkout — refusing to remove it as scratch"
        ));
    }
    hel::terminal::remove_scratch(&root, &path)
        .map(|()| name.to_string())
        .map_err(|why| format!("{name}: {why}"))
}

/// The runner of [`terminal::PRUNE`]: `git worktree prune` on one repository.
pub fn terminal_prune(real: &hel::real::Real, root: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {}", terminal::PRUNE), || {
        use hel::ports::World;
        real.prune(std::path::Path::new(root.trim()));
        Ok(format!("pruned {root}"))
    })
}

#[cfg(test)]
mod tests {

    #[test_id(tr8hv2n)]
    #[test]
    fn the_stale_reaper_wakes_on_the_records_a_holder_is_read_from() {
        assert_eq!(
            deciders::hel_reap_stale::HOLDER_RECORDS,
            hel::reap::HOLDER_RECORDS,
            "a record that holds a tree must wake the row, and no other record may"
        );
    }
}
