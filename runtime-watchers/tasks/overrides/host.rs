use crate::Effects;
use runtime_watchers::overrides::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn overrides_apply(&self) -> Result<String, String> {
        Watched(&self.world).overrides_apply(&self.overrides_held)
    }
}
