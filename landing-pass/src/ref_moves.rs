//! Saying on `ref/<repo>/<refname>` what this pass moves.

use std::path::Path;

use spira_pub::refs::RefBus;

use crate::ports::Git;

/// `act`, which may move `branch`: its tip is read either side, and a moved one is said. A branch
/// is rebased or re-cut by a script, so the move is read rather than assumed from its exit.
pub(crate) fn rewriting<T>(git: &dyn Git, refs: &RefBus, repo: &str, path: &Path, branch: &str, act: impl FnOnce() -> T) -> T {
    let refname = format!("refs/heads/{branch}");
    let old = git.rev_parse(path, &refname);
    let out = act();
    if let Some(new) = git.rev_parse(path, &refname) {
        refs.moved(repo, &refname, old.as_deref(), &new);
    }
    out
}
