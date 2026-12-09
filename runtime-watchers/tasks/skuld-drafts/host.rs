use crate::Effects;
use runtime_watchers::skuld_drafts::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).skuld_drafts_snapshot(input)
    }
}
