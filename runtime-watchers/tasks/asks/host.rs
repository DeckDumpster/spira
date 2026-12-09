use crate::Effects;
use runtime_watchers::asks::HostBinding;
use runtime_watchers::world::Watched;

impl HostBinding for Effects {
    fn asks_snapshot(&self) -> Result<String, String> {
        Watched(&self.world).asks_snapshot()
    }
}
