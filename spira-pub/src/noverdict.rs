//! The lift of a branch's no-verdict streak: its counters under `<run>/noverdict` removed and the
//! bead's [`crate::topics::NOVERDICTS`] value cleared in one act.

use std::path::Path;

use crate::report::Reporter;
use crate::topics;

/// Removes `branch`'s counters and returns their names. Nothing removed says nothing, and `repo`
/// is asked for the repository's name only when there is something to say.
pub fn clear(
    to: &Reporter,
    run: &Path,
    repo: impl FnOnce() -> Option<String>,
    branch: &str,
) -> Vec<String> {
    let removed = spira_config::branch_key::clear_noverdict(run, branch);
    if !removed.is_empty() {
        let bead = branch.rsplit('/').next().unwrap_or(branch);
        match repo() {
            Some(repo) => to.say(&topics::noverdict(&repo, bead), None),
            None => eprintln!(
                "{}: {bead}'s repository has no name; its no-verdict topic stands",
                to.name
            ),
        }
    }
    removed
}
