use crate::Effects;
use runtime_watchers::flow_watch::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).flow_snapshot(input)
    }

    fn flow_status(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).flow_status(input)
    }
}
