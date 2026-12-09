use crate::Effects;
use runtime_watchers::steward_change::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn steward_change_observe(
        &self,
        asked: &runtime_watchers::steward_change::Asked,
    ) -> Result<String, String> {
        Watched(&self.world).steward_change_observe(asked)
    }

    fn steward_change_act(&self, input: &str) -> Result<String, String> {
        Watched(&self.world).steward_change_act(input)
    }
}
