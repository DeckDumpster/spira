//! The repo map as the sweeps read it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use task_kernel::world::World;

use crate::sweep_reclaim::Repo;

/// Every checkout of the repo map, as the registry resolves it. An unreadable map is one
/// row carrying the error, so a caller's other work goes on and the failure is still reported.
pub fn repos(world: &World) -> Vec<Repo> {
    let map = match fs::read_to_string(&world.repo_map) {
        Ok(m) => m,
        Err(e) => {
            return vec![Repo {
                name: "repo map".into(),
                error: format!("{}: {e}", world.repo_map.display()),
                ..Repo::default()
            }]
        }
    };
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), world.home_repo.clone())]);
    let reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
    reg.names()
        .into_iter()
        .map(|name| Repo {
            path: reg.root(&name).unwrap_or_default(),
            name,
            ..Repo::default()
        })
        .collect()
}
