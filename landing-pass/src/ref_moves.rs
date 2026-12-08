//! Saying on `ref/<repo>/<refname>` what this pass moves.

use std::path::Path;

use spira_pub::refs::RefBus;

use crate::ports::Git;

/// `act`, which may move `branch`. A branch is rebased or re-cut by a script, so the move is read
/// rather than assumed from its exit.
pub(crate) fn rewriting<T>(
    git: &dyn Git,
    refs: &RefBus,
    repo: &str,
    path: &Path,
    branch: &str,
    act: impl FnOnce() -> T,
) -> T {
    let refname = format!("refs/heads/{branch}");
    refs.around(repo, &refname, || git.rev_parse(path, &refname), act)
}

/// `git fetch <remote>`, which is how a merge made on the forge reaches `base_branch` here.
pub(crate) fn fetching(
    git: &dyn Git,
    refs: &RefBus,
    repo: &str,
    path: &Path,
    remote: &str,
    base_branch: &str,
) {
    let refname = format!("refs/remotes/{remote}/{base_branch}");
    refs.around(
        repo,
        &refname,
        || git.rev_parse(path, &refname),
        || git.fetch(path, remote),
    );
}
