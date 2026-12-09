use crate::Effects;
use runtime_watchers::design_asks::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn design_asks_snapshot(&self) -> Result<String, String> {
        Watched(&self.world).design_asks_snapshot()
    }
}
