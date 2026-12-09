//! The files and directories a row names for what wakes it, resolved from the registry of repositories.

use crate::Settings;

/// Every directory under `root`, `root` first, outside any `.git`; empty when `root` is not a directory.
pub fn dirs_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.file_name() != ".git" && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
        out.push(dir);
    }
    out.sort();
    out
}

/// The repository map, which decides whose refs a row reads.
pub fn repo_map_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    vec![s.repo_map().to_path_buf()]
}

/// Each registered repository's `<common>/worktrees`: an entry made or removed there is a tree made or gone.
pub fn worktree_dirs<S>(_: &S) -> Vec<std::path::PathBuf> {
    let Ok(home) = spira_config::resolve::locate_home_for_process() else {
        return vec![];
    };
    worktree_dirs_in(&spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

pub fn worktree_dirs_in(reg: &spira_config::repos::Registry) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for root in reg.all().into_iter().filter_map(|name| reg.root(&name)) {
        let Some((_, common)) = spira_config::git_refs::git_dirs(std::path::Path::new(&root))
        else {
            continue;
        };
        let dir = common.join("worktrees");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// One path per registered repository, `dir` of its name. Read when the row is built, like [`topic_filters`].
pub fn repo_dirs(dir: impl Fn(&str) -> std::path::PathBuf) -> Vec<std::path::PathBuf> {
    crate::topics::registry()
        .map(|reg| reg.all().iter().map(|n| dir(n)).collect())
        .unwrap_or_default()
}

pub fn repo_roots() -> Vec<std::path::PathBuf> {
    let Some(reg) = crate::topics::registry() else {
        return vec![];
    };
    reg.all()
        .iter()
        .filter_map(|n| reg.root(n))
        .map(std::path::PathBuf::from)
        .collect()
}

/// The object directory and its `pack` directory of each registered repository and of the wiki checkout.
pub fn object_dirs(s: &impl Settings) -> Vec<std::path::PathBuf> {
    let wiki = Some(s.wiki().to_path_buf()).filter(|w| !w.as_os_str().is_empty());
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for root in repo_roots().into_iter().chain(wiki) {
        let Some((_, common)) = spira_config::git_refs::git_dirs(&root) else {
            continue;
        };
        for dir in [common.join("objects"), common.join("objects/pack")] {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// `root` and every directory below it down to `depth` levels.
pub fn dirs_to_depth(root: &std::path::Path, depth: usize) -> Vec<std::path::PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        level = level.iter().flat_map(|d| subdirs(d)).collect();
        out.extend(level.iter().cloned());
    }
    out
}

pub fn subdirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

/// The directory holding the running release, where the `current` link is renamed over on a release.
pub fn release_dirs<S>(_: &S) -> Vec<std::path::PathBuf> {
    let Some(own) = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty())
    else {
        return vec![];
    };
    let own = std::path::PathBuf::from(own);
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    for path in [Some(own.clone()), std::fs::canonicalize(&own).ok()]
        .into_iter()
        .flatten()
    {
        if let Some(parent) = path
            .parent()
            .map(std::path::Path::to_path_buf)
            .filter(|p| !dirs.contains(p))
        {
            dirs.push(parent);
        }
    }
    dirs
}

/// What a task under `$SPIRA_RUN` reads that no store key reports: the run directory (each marker and pid file directly in it) and the two subdirectories that hold more.
pub fn run_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    vec![
        run.to_path_buf(),
        run.join(spira_config::stack_conflict::DIR),
    ]
}
