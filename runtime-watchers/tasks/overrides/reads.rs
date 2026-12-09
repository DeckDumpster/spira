use crate::wiki_git::overrides_apply;
use crate::world::Watched;

impl Watched<'_> {
    /// One `overrides.sh apply` pass; a failed override fails the pass, and its stdout and stderr say which.
    pub fn overrides_apply(&self, held: &crate::wiki_git::Held) -> Result<String, String> {
        overrides_apply(&self.overrides_dir, held)
    }
}
